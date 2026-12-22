//! Background directory sizes for the Files view (Tab2).
//!
//! One worker thread walks directories with the `ignore` crate's parallel
//! walker, counting hidden files and applying no ignore rules (so the total
//! matches `du`), while the render loop only reads its cache and never waits.
//! Results wake the panel through the input channel, like the history
//! scanner. A re-rooted tree bumps a generation counter that the walker checks
//! on every entry, so a stale walk aborts quickly and its result is dropped.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ignore::{WalkBuilder, WalkState};

use crate::mouse::PanelInput;

/// Entry cap for one directory walk.
pub const DIR_SIZE_MAX_ENTRIES: usize = 100_000;
/// Time cap for one directory walk.
pub const DIR_SIZE_TIME_LIMIT: Duration = Duration::from_secs(2);
/// Cache freshness window (stale-while-revalidate).
pub const DIR_SIZE_TTL: Duration = Duration::from_secs(60);
/// Upper bound on cached directories so long sessions do not grow forever.
pub const DIR_SIZE_CACHE_CAPACITY: usize = 4096;

/// One directory's total, with the walk's bounds flags. `total` is a lower
/// bound when `capped` is true.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirSize {
    pub total: u64,
    pub entries: usize,
    pub capped: bool,
    pub partial: bool,
}

/// Bounds for one walk; tests inject smaller caps and thread counts.
#[derive(Debug, Clone, Copy)]
pub struct DirSizeWalkOptions {
    pub max_entries: usize,
    pub time_limit: Duration,
    pub threads: usize,
}

impl Default for DirSizeWalkOptions {
    fn default() -> Self {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(4);
        Self {
            max_entries: DIR_SIZE_MAX_ENTRIES,
            time_limit: DIR_SIZE_TIME_LIMIT,
            threads,
        }
    }
}

/// Result of one walk: every directory visited, keyed by canonical path.
#[derive(Debug, Default)]
pub struct DirSizeWalk {
    pub sizes: HashMap<PathBuf, DirSize>,
    pub entries: usize,
    pub capped: bool,
    pub partial: bool,
    pub cancelled: bool,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    size: DirSize,
    computed_at: Instant,
    last_used: u64,
}

/// Bounded LRU cache of directory sizes, owned by the render loop. It lives
/// across ticks, view switches, folds, scrolling and re-roots.
#[derive(Debug)]
pub struct DirSizeCache {
    capacity: usize,
    entries: HashMap<PathBuf, CacheEntry>,
    clock: u64,
    /// Directories currently visible in the tree; never evicted.
    pinned: HashSet<PathBuf>,
}

impl Default for DirSizeCache {
    fn default() -> Self {
        Self::with_capacity(DIR_SIZE_CACHE_CAPACITY)
    }
}

impl DirSizeCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: HashMap::new(),
            clock: 0,
            pinned: HashSet::new(),
        }
    }

    /// The cached value for `path`, marking it most recently used.
    pub fn get(&mut self, path: &Path) -> Option<DirSize> {
        self.clock = self.clock.wrapping_add(1);
        let clock = self.clock;
        let entry = self.entries.get_mut(path)?;
        entry.last_used = clock;
        Some(entry.size)
    }

    pub fn peek(&self, path: &Path) -> Option<DirSize> {
        self.entries.get(path).map(|entry| entry.size)
    }

    /// Whether `path` has a value younger than [`DIR_SIZE_TTL`]. An expired
    /// value still renders (stale-while-revalidate) and is refreshed.
    pub fn is_fresh(&self, path: &Path, now: Instant) -> bool {
        self.entries
            .get(path)
            .is_some_and(|entry| now.saturating_duration_since(entry.computed_at) < DIR_SIZE_TTL)
    }

    /// Pin the directories currently visible in the tree. Pinned entries are
    /// never evicted, so a large walk cannot push visible rows out.
    pub fn set_pinned(&mut self, pinned: &HashSet<PathBuf>) {
        self.pinned = pinned.clone();
    }

    pub fn insert(&mut self, path: PathBuf, size: DirSize, now: Instant) {
        self.clock = self.clock.wrapping_add(1);
        let last_used = self.clock;
        if !self.entries.contains_key(&path) {
            while self.entries.len() >= self.capacity {
                let Some(oldest) = self
                    .entries
                    .iter()
                    .filter(|(candidate, _)| !self.pinned.contains(*candidate))
                    .min_by_key(|(_, entry)| entry.last_used)
                    .map(|(path, _)| path.clone())
                else {
                    if self.pinned.contains(&path) {
                        break;
                    }
                    return;
                };
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(
            path,
            CacheEntry {
                size,
                computed_at: now,
                last_used,
            },
        );
    }

    /// Insert the parts of one walk the tree can show or is likely to show
    /// next: the walked directory, its immediate children, currently visible
    /// rows, and descendants down to the deepest expanded level under it.
    pub fn insert_walk(
        &mut self,
        walked: &Path,
        walk: &DirSizeWalk,
        visible: &HashSet<PathBuf>,
        expanded: &HashSet<PathBuf>,
        now: Instant,
    ) {
        let mut max_depth = 1usize;
        for dir in expanded {
            if dir.starts_with(walked) {
                let depth = dir
                    .strip_prefix(walked)
                    .map(|rel| rel.components().count())
                    .unwrap_or(0);
                max_depth = max_depth.max(depth + 1);
            }
        }
        let walked_depth = walked.components().count();
        for (path, size) in &walk.sizes {
            let depth = path.components().count().saturating_sub(walked_depth);
            let keep = path == walked
                || visible.contains(path)
                || (path.starts_with(walked) && depth <= max_depth);
            if keep {
                self.insert(path.clone(), *size, now);
            }
        }
    }

    /// Drops every cached directory at or below `root` (manual refresh).
    pub fn invalidate_under(&mut self, root: &Path) {
        self.entries
            .retain(|path, _| !(path == root || path.starts_with(root)));
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Chooses which visible directories need a walk, topmost first. A fresh
/// entry needs nothing; an expired entry keeps rendering its old value while
/// its refresh is requested; a walk of a parent satisfies its children.
pub fn plan_requests(cache: &DirSizeCache, now: Instant, dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut requests: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        if cache.is_fresh(dir, now) {
            continue;
        }
        if requests.iter().any(|parent| dir.starts_with(parent)) {
            continue;
        }
        requests.retain(|child| !child.starts_with(dir));
        requests.push(dir.clone());
    }
    requests
}

/// Canonical key for a directory row: normal rows join the canonical tree
/// root, symlinked directories resolve to their target.
pub(crate) fn dir_key(canonical_root: &Path, row: &super::FileRow) -> PathBuf {
    if row.is_symlink {
        std::fs::canonicalize(&row.path).unwrap_or_else(|_| canonical_root.join(&row.rel))
    } else {
        canonical_root.join(&row.rel)
    }
}

#[cfg(unix)]
fn allocated_bytes(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.blocks().saturating_mul(512)
}

#[cfg(not(unix))]
fn allocated_bytes(meta: &std::fs::Metadata) -> u64 {
    meta.len()
}

#[derive(Debug, Default)]
struct Accum {
    totals: HashMap<PathBuf, u64>,
    counts: HashMap<PathBuf, usize>,
    dirs: HashSet<PathBuf>,
}

struct ThreadAccum {
    accum: Accum,
    sink: mpsc::Sender<Accum>,
}

impl Drop for ThreadAccum {
    fn drop(&mut self) {
        let _ = self.sink.send(std::mem::take(&mut self.accum));
    }
}

struct WalkShared {
    max_entries: usize,
    time_limit: Duration,
    start: Instant,
    entries_seen: AtomicUsize,
    capped: AtomicBool,
    cancelled: AtomicBool,
    partial: AtomicBool,
    hardlinks: Mutex<HashSet<(u64, u64)>>,
}

/// Walk one directory tree with the default bounds.
pub fn walk_dir_sizes(dir: &Path) -> DirSizeWalk {
    walk_dir_sizes_until(dir, DirSizeWalkOptions::default(), &|| false)
}

/// Walk one directory tree, accumulating every subdirectory's total
/// bottom-up in the same pass. `cancel` is checked on every entry.
pub fn walk_dir_sizes_until<C: Fn() -> bool + Sync>(
    dir: &Path,
    options: DirSizeWalkOptions,
    cancel: &C,
) -> DirSizeWalk {
    let root = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !root.is_dir() {
        return DirSizeWalk::default();
    }
    let shared = Arc::new(WalkShared {
        max_entries: options.max_entries.max(1),
        time_limit: options.time_limit,
        start: Instant::now(),
        entries_seen: AtomicUsize::new(0),
        capped: AtomicBool::new(false),
        cancelled: AtomicBool::new(false),
        partial: AtomicBool::new(false),
        hardlinks: Mutex::new(HashSet::new()),
    });
    let (sink, rx) = mpsc::channel::<Accum>();
    let mut builder = WalkBuilder::new(&root);
    builder
        .hidden(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .ignore(false)
        .parents(false)
        .follow_links(false)
        .same_file_system(true)
        .threads(options.threads.max(1));
    let factory_shared = Arc::clone(&shared);
    let factory_sink = sink.clone();
    builder.build_parallel().run(move || {
        let shared = Arc::clone(&factory_shared);
        let mut thread = ThreadAccum {
            accum: Accum::default(),
            sink: factory_sink.clone(),
        };
        Box::new(move |result: Result<ignore::DirEntry, ignore::Error>| {
            if cancel() || shared.cancelled.load(Ordering::Relaxed) {
                shared.cancelled.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }
            if shared.capped.load(Ordering::Relaxed) {
                return WalkState::Quit;
            }
            let acc = &mut thread.accum;
            match result {
                Err(_) => {
                    shared.partial.store(true, Ordering::Relaxed);
                    WalkState::Continue
                }
                Ok(entry) => {
                    let path = entry.path().to_path_buf();
                    if entry.depth() == 0 {
                        acc.dirs.insert(path.clone());
                        acc.totals.entry(path.clone()).or_insert(0);
                        acc.counts.entry(path.clone()).or_insert(0);
                        return WalkState::Continue;
                    }
                    if shared.start.elapsed() >= shared.time_limit {
                        shared.capped.store(true, Ordering::Relaxed);
                        return WalkState::Quit;
                    }
                    let seen = shared.entries_seen.fetch_add(1, Ordering::Relaxed) + 1;
                    if seen > shared.max_entries {
                        shared.entries_seen.fetch_sub(1, Ordering::Relaxed);
                        shared.capped.store(true, Ordering::Relaxed);
                        return WalkState::Quit;
                    }
                    let parent = path.parent().map(Path::to_path_buf);
                    if entry.file_type().is_some_and(|kind| kind.is_dir()) {
                        acc.dirs.insert(path.clone());
                        acc.totals.entry(path.clone()).or_insert(0);
                        acc.counts.entry(path.clone()).or_insert(0);
                        if let Some(parent) = parent {
                            *acc.counts.entry(parent).or_default() += 1;
                        }
                        return WalkState::Continue;
                    }
                    let meta = match entry.metadata() {
                        Ok(meta) => meta,
                        Err(_) => {
                            shared.partial.store(true, Ordering::Relaxed);
                            return WalkState::Continue;
                        }
                    };
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        if meta.nlink() > 1 {
                            let key = (meta.dev(), meta.ino());
                            let mut seen_links = shared
                                .hardlinks
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            if !seen_links.insert(key) {
                                return WalkState::Continue;
                            }
                        }
                    }
                    let bytes = allocated_bytes(&meta);
                    if let Some(parent) = parent {
                        *acc.totals.entry(parent.clone()).or_default() += bytes;
                        *acc.counts.entry(parent).or_default() += 1;
                    }
                    WalkState::Continue
                }
            }
        })
    });
    drop(sink);
    if shared.cancelled.load(Ordering::Relaxed) {
        return DirSizeWalk {
            cancelled: true,
            ..Default::default()
        };
    }
    let mut totals: HashMap<PathBuf, u64> = HashMap::new();
    let mut counts: HashMap<PathBuf, usize> = HashMap::new();
    let mut dirs: HashSet<PathBuf> = HashSet::new();
    for acc in rx.try_iter() {
        for (path, bytes) in acc.totals {
            *totals.entry(path).or_default() += bytes;
        }
        for (path, count) in acc.counts {
            *counts.entry(path).or_default() += count;
        }
        dirs.extend(acc.dirs);
    }
    dirs.insert(root.clone());
    totals.entry(root.clone()).or_insert(0);
    counts.entry(root.clone()).or_insert(0);
    let mut ordered: Vec<PathBuf> = dirs.into_iter().collect();
    ordered.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for dir in &ordered {
        if dir == &root {
            continue;
        }
        if let Some(parent) = dir.parent()
            && parent.starts_with(&root)
        {
            let total = totals.get(dir).copied().unwrap_or(0);
            let count = counts.get(dir).copied().unwrap_or(0);
            *totals.entry(parent.to_path_buf()).or_default() += total;
            *counts.entry(parent.to_path_buf()).or_default() += count;
        }
    }
    let capped = shared.capped.load(Ordering::Relaxed);
    let partial = shared.partial.load(Ordering::Relaxed);
    let sizes = ordered
        .into_iter()
        .map(|path| {
            let size = DirSize {
                total: totals.get(&path).copied().unwrap_or(0),
                entries: counts.get(&path).copied().unwrap_or(0),
                capped,
                partial,
            };
            (path, size)
        })
        .collect();
    DirSizeWalk {
        sizes,
        entries: shared.entries_seen.load(Ordering::Relaxed),
        capped,
        partial,
        cancelled: false,
    }
}

enum DirSizeCommand {
    SetRoot {
        generation: u64,
        root: Option<PathBuf>,
    },
    Request {
        generation: u64,
        root: PathBuf,
        dir: PathBuf,
    },
}

/// One finished walk, tagged with the tree root/generation it was for.
pub struct DirSizeResult {
    pub generation: u64,
    pub root: PathBuf,
    pub walked: PathBuf,
    pub walk: DirSizeWalk,
}

type WalkQueue = VecDeque<(u64, PathBuf, PathBuf)>;

fn enqueue_walk(
    queue: &mut WalkQueue,
    queued: &mut HashSet<PathBuf>,
    in_flight: Option<&PathBuf>,
    generation: u64,
    root: PathBuf,
    dir: PathBuf,
) {
    if in_flight.is_some_and(|active| dir.starts_with(active)) {
        return;
    }
    if queued.contains(&dir) {
        return;
    }
    if queued.iter().any(|queued_dir| dir.starts_with(queued_dir)) {
        return;
    }
    // A parent walk satisfies its queued children; drop them.
    queue.retain(|(_, _, queued_dir)| {
        if queued_dir.starts_with(&dir) {
            queued.remove(queued_dir);
            false
        } else {
            true
        }
    });
    queued.insert(dir.clone());
    queue.push_back((generation, root, dir));
}

fn apply_command(
    command: DirSizeCommand,
    current_generation: &mut u64,
    active_root: &mut Option<PathBuf>,
    queue: &mut WalkQueue,
    queued: &mut HashSet<PathBuf>,
    in_flight: Option<&PathBuf>,
) {
    match command {
        DirSizeCommand::SetRoot { generation, root } => {
            if generation >= *current_generation {
                *current_generation = generation;
                *active_root = root;
                queue.clear();
                queued.clear();
            }
        }
        DirSizeCommand::Request {
            generation,
            root,
            dir,
        } => {
            if generation == *current_generation && active_root.as_ref() == Some(&root) {
                enqueue_walk(queue, queued, in_flight, generation, root, dir);
            }
        }
    }
}

/// Background worker for directory sizes. The render loop sends requests and
/// reads finished walks without ever waiting on the thread.
pub struct DirSizeWorker {
    commands: mpsc::Sender<DirSizeCommand>,
    results: mpsc::Receiver<DirSizeResult>,
    generation: Arc<AtomicU64>,
    walks_started: Arc<AtomicUsize>,
}

impl DirSizeWorker {
    pub fn spawn(wake: mpsc::Sender<PanelInput>, stop: Arc<AtomicBool>) -> Self {
        let (command_tx, command_rx) = mpsc::channel::<DirSizeCommand>();
        let (result_tx, result_rx) = mpsc::channel::<DirSizeResult>();
        let generation = Arc::new(AtomicU64::new(0));
        let walks_started = Arc::new(AtomicUsize::new(0));
        let thread_generation = Arc::clone(&generation);
        let thread_walks = Arc::clone(&walks_started);
        std::thread::spawn(move || {
            let mut current_generation = 0u64;
            let mut active_root: Option<PathBuf> = None;
            let mut queue: WalkQueue = VecDeque::new();
            let mut queued: HashSet<PathBuf> = HashSet::new();
            let mut in_flight: Option<PathBuf> = None;
            loop {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let mut disconnected = false;
                loop {
                    match command_rx.try_recv() {
                        Ok(command) => apply_command(
                            command,
                            &mut current_generation,
                            &mut active_root,
                            &mut queue,
                            &mut queued,
                            in_flight.as_ref(),
                        ),
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
                if disconnected && queue.is_empty() {
                    return;
                }
                if queue.is_empty() {
                    in_flight = None;
                }
                if let Some((generation, root, dir)) = queue.pop_front() {
                    queued.remove(&dir);
                    if generation != current_generation
                        || active_root.as_ref() != Some(&root)
                        || thread_generation.load(Ordering::Relaxed) != generation
                    {
                        continue;
                    }
                    in_flight = Some(dir.clone());
                    thread_walks.fetch_add(1, Ordering::Relaxed);
                    let walk = walk_dir_sizes_until(&dir, DirSizeWalkOptions::default(), &|| {
                        stop.load(Ordering::Relaxed)
                            || thread_generation.load(Ordering::Relaxed) != generation
                    });
                    if walk.cancelled {
                        in_flight = None;
                        continue;
                    }
                    if result_tx
                        .send(DirSizeResult {
                            generation,
                            root,
                            walked: dir,
                            walk,
                        })
                        .is_err()
                    {
                        return;
                    }
                    let _ = wake.send(PanelInput::Wake);
                    continue;
                }
                match command_rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(command) => apply_command(
                        command,
                        &mut current_generation,
                        &mut active_root,
                        &mut queue,
                        &mut queued,
                        in_flight.as_ref(),
                    ),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        Self {
            commands: command_tx,
            results: result_rx,
            generation,
            walks_started,
        }
    }

    /// Tell the worker the tree's canonical root changed (or vanished).
    /// Bumping the generation aborts an in-flight walk and clears queued ones.
    pub fn set_root(&self, generation: u64, root: Option<PathBuf>) {
        self.generation.store(generation, Ordering::Relaxed);
        let _ = self
            .commands
            .send(DirSizeCommand::SetRoot { generation, root });
    }

    pub fn request(&self, generation: u64, root: PathBuf, dir: PathBuf) {
        if self.generation.load(Ordering::Relaxed) != generation {
            return;
        }
        let _ = self.commands.send(DirSizeCommand::Request {
            generation,
            root,
            dir,
        });
    }

    pub fn try_recv(&self) -> Option<DirSizeResult> {
        self.results.try_recv().ok()
    }

    /// Walks actually started (a test hook for "no second walk when
    /// expanding a child the parent walk already filled").
    pub fn walks_started(&self) -> usize {
        self.walks_started.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn walk_counts_hidden_and_hardlinks_once_and_does_not_follow_symlinks() {
        use std::os::unix::fs::symlink;
        let outer = tempfile::tempdir().unwrap();
        let root = outer.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir_all(root.join("sub").join("nested")).unwrap();
        std::fs::write(root.join(".hidden"), vec![7u8; 4096]).unwrap();
        std::fs::write(root.join("a.bin"), vec![1u8; 8192]).unwrap();
        std::fs::hard_link(root.join("a.bin"), root.join("hard.bin")).unwrap();
        std::fs::write(root.join("sub").join("b.bin"), vec![2u8; 4096]).unwrap();
        std::fs::write(
            root.join("sub").join("nested").join("c.bin"),
            vec![3u8; 2048],
        )
        .unwrap();
        // A big file outside the tree: the symlink must not pull its blocks in.
        let outside = outer.path().join("outside.bin");
        std::fs::write(&outside, vec![9u8; 1024 * 1024]).unwrap();
        symlink(&outside, root.join("link")).unwrap();

        let walk = walk_dir_sizes(&root);
        let canonical = std::fs::canonicalize(&root).unwrap();
        let root_size = walk.sizes.get(&canonical).expect("root total");
        let outside_bytes = allocated_bytes(&std::fs::metadata(&outside).unwrap());
        assert!(
            root_size.total < outside_bytes,
            "symlink target was followed: {} >= {outside_bytes}",
            root_size.total
        );
        assert_eq!(
            root_size.entries, 7,
            "hidden, files, dirs and symlink counted"
        );

        // Directories are filled by the same walk.
        let sub = std::fs::canonicalize(root.join("sub")).unwrap();
        let nested = std::fs::canonicalize(root.join("sub").join("nested")).unwrap();
        let sub_size = walk.sizes.get(&sub).expect("sub size");
        let nested_size = walk.sizes.get(&nested).expect("nested size");
        assert!(sub_size.total > nested_size.total);
        assert_eq!(sub_size.entries, 3, "nested dir, b.bin and c.bin");
        assert_eq!(nested_size.entries, 1);

        // Hard link counted once: root total matches files' allocated blocks
        // with one copy of the duplicated inode.
        let a = allocated_bytes(&std::fs::metadata(root.join("a.bin")).unwrap());
        let hidden = allocated_bytes(&std::fs::metadata(root.join(".hidden")).unwrap());
        let b = allocated_bytes(&std::fs::metadata(root.join("sub").join("b.bin")).unwrap());
        let c = allocated_bytes(
            &std::fs::metadata(root.join("sub").join("nested").join("c.bin")).unwrap(),
        );
        let link = allocated_bytes(&std::fs::symlink_metadata(root.join("link")).unwrap());
        assert_eq!(root_size.total, a + hidden + b + c + link);
    }

    #[test]
    fn entry_and_time_caps_mark_the_result_capped() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..5 {
            std::fs::write(dir.path().join(format!("f{index}.txt")), "x").unwrap();
        }
        let capped = walk_dir_sizes_until(
            dir.path(),
            DirSizeWalkOptions {
                max_entries: 2,
                time_limit: Duration::from_secs(10),
                threads: 1,
            },
            &|| false,
        );
        assert!(capped.capped);
        assert!(
            capped.entries <= 2,
            "stopped at the cap: {}",
            capped.entries
        );
        let canonical = std::fs::canonicalize(dir.path()).unwrap();
        assert!(capped.sizes[&canonical].capped);

        let timed = walk_dir_sizes_until(
            dir.path(),
            DirSizeWalkOptions {
                max_entries: 100,
                time_limit: Duration::ZERO,
                threads: 1,
            },
            &|| false,
        );
        assert!(timed.capped, "zero time budget stops capped");
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_subdirectory_marks_the_walk_partial() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("secret.txt"), "x").unwrap();
        let mut perms = std::fs::metadata(&locked).unwrap().permissions();
        perms.set_mode(0o000);
        std::fs::set_permissions(&locked, perms).unwrap();
        let walk = walk_dir_sizes(dir.path());
        let mut perms = std::fs::metadata(&locked).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&locked, perms).unwrap();
        assert!(walk.partial, "unreadable entry marks partial");
    }

    #[test]
    fn cancellation_aborts_the_walk() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f.txt"), "x").unwrap();
        let cancelled = walk_dir_sizes_until(dir.path(), DirSizeWalkOptions::default(), &|| true);
        assert!(cancelled.cancelled);
        assert!(cancelled.sizes.is_empty());
    }

    #[test]
    fn cache_ttl_keeps_the_old_value_and_requests_one_refresh() {
        let mut cache = DirSizeCache::new();
        let now = Instant::now();
        let dir = PathBuf::from("/repo/src");
        cache.insert(
            dir.clone(),
            DirSize {
                total: 100,
                entries: 1,
                capped: false,
                partial: false,
            },
            now,
        );
        assert_eq!(cache.get(&dir).unwrap().total, 100);
        assert!(plan_requests(&cache, now, std::slice::from_ref(&dir)).is_empty());

        let later = now + DIR_SIZE_TTL + Duration::from_secs(1);
        assert!(!cache.is_fresh(&dir, later));
        assert_eq!(
            cache.peek(&dir).unwrap().total,
            100,
            "stale value keeps rendering"
        );
        assert_eq!(
            plan_requests(&cache, later, &[dir.clone(), dir.clone()]),
            vec![dir.clone()],
            "one refresh per expired visible directory"
        );

        cache.invalidate_under(Path::new("/repo"));
        assert!(
            cache.is_empty(),
            "manual refresh drops entries under the root"
        );
    }

    #[test]
    fn plan_requests_prefers_the_topmost_parent_and_skips_fresh_entries() {
        let mut cache = DirSizeCache::new();
        let now = Instant::now();
        let root = PathBuf::from("/repo");
        let parent = root.join("src");
        let child = parent.join("nested");
        let other = root.join("docs");
        cache.insert(
            other.clone(),
            DirSize {
                total: 1,
                entries: 1,
                capped: false,
                partial: false,
            },
            now,
        );
        assert_eq!(
            plan_requests(&cache, now, &[parent.clone(), child.clone(), other.clone()]),
            vec![parent],
            "a parent walk satisfies its children; fresh entries need nothing"
        );
    }

    #[test]
    fn cache_is_bounded_lru() {
        let mut cache = DirSizeCache::with_capacity(2);
        let now = Instant::now();
        let size = DirSize {
            total: 1,
            entries: 1,
            capped: false,
            partial: false,
        };
        let a = PathBuf::from("/a");
        let b = PathBuf::from("/b");
        let c = PathBuf::from("/c");
        cache.insert(a.clone(), size, now);
        cache.insert(b.clone(), size, now);
        cache.get(&a);
        cache.insert(c.clone(), size, now);
        assert_eq!(cache.len(), 2);
        assert!(cache.peek(&a).is_some(), "recently used survives");
        assert!(cache.peek(&b).is_none(), "least recently used evicted");
        assert!(cache.peek(&c).is_some());
    }

    #[test]
    fn queue_coalesces_duplicates_and_parent_walks() {
        let mut queue: WalkQueue = VecDeque::new();
        let mut queued: HashSet<PathBuf> = HashSet::new();
        let root = PathBuf::from("/r");
        let parent = root.join("src");
        let child = parent.join("nested");
        enqueue_walk(
            &mut queue,
            &mut queued,
            None,
            1,
            root.clone(),
            parent.clone(),
        );
        enqueue_walk(
            &mut queue,
            &mut queued,
            None,
            1,
            root.clone(),
            parent.clone(),
        );
        enqueue_walk(
            &mut queue,
            &mut queued,
            None,
            1,
            root.clone(),
            child.clone(),
        );
        assert_eq!(
            queue.len(),
            1,
            "duplicates and children coalesce into one walk"
        );
        let in_flight = parent.clone();
        enqueue_walk(
            &mut queue,
            &mut queued,
            Some(&in_flight),
            1,
            root.clone(),
            parent.clone(),
        );
        assert_eq!(queue.len(), 1, "in-flight duplicates are skipped");
    }

    #[test]
    fn worker_rejects_old_root_requests_after_reroot() {
        let dir = tempfile::tempdir().unwrap();
        let (wake, _wake_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let worker = DirSizeWorker::spawn(wake, Arc::clone(&stop));
        let canonical = std::fs::canonicalize(dir.path()).unwrap();
        worker.set_root(1, Some(canonical.clone()));
        worker.set_root(2, None);
        worker.request(1, canonical.clone(), canonical.clone());
        std::thread::sleep(Duration::from_millis(50));
        stop.store(true, Ordering::Relaxed);
        assert_eq!(worker.walks_started(), 0, "old-root request was dropped");
    }

    #[test]
    fn a_big_walk_does_not_evict_the_visible_directory() {
        let mut cache = DirSizeCache::new();
        let now = Instant::now();
        let root = PathBuf::from("/repo");
        let size = DirSize {
            total: 1,
            entries: 1,
            capped: false,
            partial: false,
        };
        let visible: HashSet<PathBuf> = [root.clone()].into();
        cache.set_pinned(&visible);
        let mut walk = DirSizeWalk::default();
        walk.sizes.insert(root.clone(), size);
        for index in 0..10_000 {
            walk.sizes.insert(root.join(format!("c{index}")), size);
        }
        cache.insert_walk(&root, &walk, &visible, &HashSet::new(), now);
        for _ in 0..5 {
            assert!(
                cache.peek(&root).is_some(),
                "visible walked directory was evicted by its own walk"
            );
            assert!(
                plan_requests(&cache, now, std::slice::from_ref(&root)).is_empty(),
                "the visible directory stays fresh: one walk across ticks"
            );
        }
    }

    #[test]
    fn walk_filter_keeps_visible_children_and_drops_unexpanded_descendants() {
        let mut cache = DirSizeCache::new();
        let now = Instant::now();
        let root = PathBuf::from("/repo");
        let size = DirSize {
            total: 1,
            entries: 1,
            capped: false,
            partial: false,
        };
        let mut walk = DirSizeWalk::default();
        walk.sizes.insert(root.clone(), size);
        let mut visible = HashSet::new();
        visible.insert(root.clone());
        for child in 0..10 {
            let child_path = root.join(format!("child{child}"));
            walk.sizes.insert(child_path.clone(), size);
            visible.insert(child_path.clone());
            for grandchild in 0..1_000 {
                walk.sizes
                    .insert(child_path.join(format!("g{grandchild}")), size);
            }
        }
        let expanded: HashSet<PathBuf> = [root.clone()].into();
        cache.set_pinned(&visible);
        cache.insert_walk(&root, &walk, &visible, &expanded, now);
        for path in &visible {
            assert!(
                cache.peek(path).is_some(),
                "visible entry {} was evicted by one walk",
                path.display()
            );
        }
        assert_eq!(
            cache.len(),
            11,
            "only the root and its immediate children are cached"
        );
    }

    #[test]
    fn worker_walks_once_and_reports_results() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub").join("file.txt"), "hello").unwrap();
        let (wake, _wake_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let worker = DirSizeWorker::spawn(wake, Arc::clone(&stop));
        let canonical = std::fs::canonicalize(dir.path()).unwrap();
        worker.set_root(1, Some(canonical.clone()));
        worker.request(1, canonical.clone(), canonical.clone());
        let result = loop {
            if let Some(result) = worker.try_recv() {
                break result;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        stop.store(true, Ordering::Relaxed);
        assert_eq!(result.generation, 1);
        assert_eq!(worker.walks_started(), 1);
        assert!(result.walk.sizes.contains_key(&canonical));
        assert!(result.walk.sizes.keys().any(|path| path.ends_with("sub")));

        // One walk fills the child too: expanding `sub` needs no second walk.
        let now = Instant::now();
        let mut cache = DirSizeCache::new();
        for (path, size) in result.walk.sizes {
            cache.insert(path, size, now);
        }
        let child = canonical.join("sub");
        assert!(plan_requests(&cache, now, &[child]).is_empty());
        assert_eq!(worker.walks_started(), 1);
    }
}
