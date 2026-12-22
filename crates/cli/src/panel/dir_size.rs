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

#[derive(Debug)]
struct CacheSlot {
    path: PathBuf,
    size: DirSize,
    computed_at: Instant,
    prev: Option<usize>,
    next: Option<usize>,
    linked: bool,
}

/// Bounded O(1) LRU cache of directory sizes, owned by the size worker.
/// Pinned entries (visible rows) live outside the LRU list and are never
/// evicted.
#[derive(Debug)]
pub struct DirSizeCache {
    capacity: usize,
    index: HashMap<PathBuf, usize>,
    slots: Vec<CacheSlot>,
    free: Vec<usize>,
    head: Option<usize>,
    tail: Option<usize>,
    /// Directories currently visible in the tree; never evicted.
    pinned: HashSet<PathBuf>,
    work: u64,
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
            index: HashMap::new(),
            slots: Vec::new(),
            free: Vec::new(),
            head: None,
            tail: None,
            pinned: HashSet::new(),
            work: 0,
        }
    }

    /// The cached value for `path`, marking it most recently used.
    pub fn get(&mut self, path: &Path) -> Option<DirSize> {
        let index = *self.index.get(path)?;
        if self.slots[index].linked {
            self.move_to_front(index);
        }
        Some(self.slots[index].size)
    }

    pub fn peek(&self, path: &Path) -> Option<DirSize> {
        self.index.get(path).map(|index| self.slots[*index].size)
    }

    /// Whether `path` has a value younger than [`DIR_SIZE_TTL`]. An expired
    /// value still renders (stale-while-revalidate) and is refreshed.
    pub fn is_fresh(&self, path: &Path, now: Instant) -> bool {
        self.index.get(path).is_some_and(|index| {
            now.saturating_duration_since(self.slots[*index].computed_at) < DIR_SIZE_TTL
        })
    }

    fn unlink(&mut self, index: usize) {
        let slot = &mut self.slots[index];
        if !slot.linked {
            return;
        }
        self.work = self.work.wrapping_add(1);
        let prev = slot.prev;
        let next = slot.next;
        slot.prev = None;
        slot.next = None;
        slot.linked = false;
        match prev {
            Some(prev) => self.slots[prev].next = next,
            None => self.head = next,
        }
        match next {
            Some(next) => self.slots[next].prev = prev,
            None => self.tail = prev,
        }
    }

    fn link_front(&mut self, index: usize) {
        self.work = self.work.wrapping_add(1);
        let old_head = self.head;
        {
            let slot = &mut self.slots[index];
            slot.prev = None;
            slot.next = old_head;
            slot.linked = true;
        }
        if let Some(old_head) = old_head {
            self.slots[old_head].prev = Some(index);
        }
        self.head = Some(index);
        if self.tail.is_none() {
            self.tail = Some(index);
        }
    }

    fn move_to_front(&mut self, index: usize) {
        if self.head == Some(index) {
            return;
        }
        self.unlink(index);
        self.link_front(index);
    }

    fn remove_index(&mut self, index: usize) {
        self.unlink(index);
        let path = self.slots[index].path.clone();
        self.index.remove(&path);
        self.free.push(index);
        self.work = self.work.wrapping_add(1);
    }

    /// Pin the directories currently visible in the tree. Pinned entries are
    /// never evicted, so a large walk cannot push visible rows out.
    pub fn set_pinned(&mut self, pinned: &HashSet<PathBuf>) {
        let old = std::mem::replace(&mut self.pinned, pinned.clone());
        for path in old.difference(pinned) {
            if let Some(&index) = self.index.get(path)
                && !self.slots[index].linked
            {
                self.link_front(index);
            }
        }
        for path in pinned.difference(&old) {
            if let Some(&index) = self.index.get(path)
                && self.slots[index].linked
            {
                self.unlink(index);
            }
        }
    }

    pub fn insert(&mut self, path: PathBuf, size: DirSize, now: Instant) {
        let is_pinned = self.pinned.contains(&path);
        if let Some(&index) = self.index.get(&path) {
            let slot = &mut self.slots[index];
            slot.size = size;
            slot.computed_at = now;
            if is_pinned {
                self.unlink(index);
            } else {
                self.move_to_front(index);
            }
            return;
        }
        if !is_pinned {
            while self.index.len() >= self.capacity {
                let Some(tail) = self.tail else {
                    return;
                };
                self.remove_index(tail);
            }
        }
        let index = if let Some(index) = self.free.pop() {
            let slot = &mut self.slots[index];
            slot.path = path.clone();
            slot.size = size;
            slot.computed_at = now;
            slot.prev = None;
            slot.next = None;
            slot.linked = false;
            index
        } else {
            let index = self.slots.len();
            self.slots.push(CacheSlot {
                path: path.clone(),
                size,
                computed_at: now,
                prev: None,
                next: None,
                linked: false,
            });
            index
        };
        self.index.insert(path, index);
        if !is_pinned {
            self.link_front(index);
        }
        self.work = self.work.wrapping_add(1);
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

    /// A ready snapshot of the cached sizes for the render loop.
    pub fn snapshot(&self) -> Arc<HashMap<PathBuf, DirSize>> {
        Arc::new(
            self.index
                .iter()
                .map(|(path, &index)| (path.clone(), self.slots[index].size))
                .collect(),
        )
    }

    /// Drops every cached directory at or below `root` (manual refresh).
    pub fn invalidate_under(&mut self, root: &Path) {
        let stale: Vec<usize> = self
            .index
            .iter()
            .filter(|(path, _)| *path == root || path.starts_with(root))
            .map(|(_, &index)| index)
            .collect();
        for index in stale {
            self.remove_index(index);
        }
    }

    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    #[cfg(test)]
    fn work(&self) -> u64 {
        self.work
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

/// Per-row cache of [`dir_key`] results, so the render loop does not
/// canonicalize symlinked rows on every tick. Clear it on re-root.
#[derive(Debug, Default)]
pub struct DirKeyCache {
    keys: HashMap<PathBuf, PathBuf>,
}

impl DirKeyCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.keys.clear();
    }

    pub fn key(&mut self, canonical_root: &Path, row: &super::FileRow) -> PathBuf {
        if let Some(key) = self.keys.get(&row.path) {
            return key.clone();
        }
        let key = dir_key(canonical_root, row);
        self.keys.insert(row.path.clone(), key.clone());
        key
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
///
/// Each directory's own allocated blocks are included in its total. A
/// hard-linked file is counted once per walk, at the first path reached, so
/// a child directory's total can differ from `du` on that child alone while
/// the walked root matches `du`.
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
                        let bytes = entry
                            .metadata()
                            .map(|meta| allocated_bytes(&meta))
                            .unwrap_or(0);
                        acc.dirs.insert(path.clone());
                        acc.totals.entry(path.clone()).or_insert(bytes);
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
                        let bytes = match entry.metadata() {
                            Ok(meta) => allocated_bytes(&meta),
                            Err(_) => {
                                shared.partial.store(true, Ordering::Relaxed);
                                0
                            }
                        };
                        acc.dirs.insert(path.clone());
                        *acc.totals.entry(path.clone()).or_insert(0) += bytes;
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
    Observe {
        generation: u64,
        root: PathBuf,
        visible: Vec<PathBuf>,
        expanded: Vec<PathBuf>,
    },
    Invalidate {
        root: PathBuf,
    },
}

/// A ready map snapshot handed to the render loop by the worker.
pub struct DirSizeUpdate {
    pub generation: u64,
    pub root: PathBuf,
    pub sizes: Arc<HashMap<PathBuf, DirSize>>,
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

struct WorkerState {
    cache: DirSizeCache,
    generation: u64,
    root: Option<PathBuf>,
    queue: WalkQueue,
    queued: HashSet<PathBuf>,
    in_flight: Option<PathBuf>,
    visible: HashSet<PathBuf>,
    expanded: HashSet<PathBuf>,
    snapshot_key: Option<(u64, PathBuf)>,
    results: mpsc::Sender<DirSizeUpdate>,
    wake: mpsc::Sender<PanelInput>,
}

impl WorkerState {
    fn send_snapshot(&mut self, generation: u64, root: &Path) -> bool {
        let sizes = self.cache.snapshot();
        self.snapshot_key = Some((generation, root.to_path_buf()));
        if self
            .results
            .send(DirSizeUpdate {
                generation,
                root: root.to_path_buf(),
                sizes,
            })
            .is_err()
        {
            return false;
        }
        let _ = self.wake.send(PanelInput::Wake);
        true
    }

    fn handle(&mut self, command: DirSizeCommand) -> bool {
        match command {
            DirSizeCommand::SetRoot { generation, root } => {
                if generation >= self.generation {
                    self.generation = generation;
                    self.root = root;
                    self.queue.clear();
                    self.queued.clear();
                    self.visible.clear();
                    self.expanded.clear();
                    self.cache.set_pinned(&HashSet::new());
                    self.snapshot_key = None;
                }
                true
            }
            DirSizeCommand::Invalidate { root } => {
                self.cache.invalidate_under(&root);
                if let Some(active) = self.root.clone() {
                    return self.send_snapshot(self.generation, &active);
                }
                true
            }
            DirSizeCommand::Observe {
                generation,
                root,
                visible,
                expanded,
            } => {
                if generation == self.generation && self.root.as_ref() == Some(&root) {
                    self.visible = visible.iter().cloned().collect();
                    self.expanded = expanded.into_iter().collect();
                    let pinned = self.visible.clone();
                    self.cache.set_pinned(&pinned);
                    let now = Instant::now();
                    for dir in plan_requests(&self.cache, now, &visible) {
                        enqueue_walk(
                            &mut self.queue,
                            &mut self.queued,
                            self.in_flight.as_ref(),
                            generation,
                            root.clone(),
                            dir,
                        );
                    }
                    if self.snapshot_key.as_ref() != Some(&(generation, root.clone())) {
                        return self.send_snapshot(generation, &root);
                    }
                }
                true
            }
        }
    }
}

/// Background worker for directory sizes. The render loop only sends the
/// visible rows and swaps in the ready map snapshots; all cache inserts and
/// evictions happen here.
pub struct DirSizeWorker {
    commands: mpsc::Sender<DirSizeCommand>,
    results: mpsc::Receiver<DirSizeUpdate>,
    generation: Arc<AtomicU64>,
    walks_started: Arc<AtomicUsize>,
}

impl DirSizeWorker {
    pub fn spawn(wake: mpsc::Sender<PanelInput>, stop: Arc<AtomicBool>) -> Self {
        let (command_tx, command_rx) = mpsc::channel::<DirSizeCommand>();
        let (result_tx, result_rx) = mpsc::channel::<DirSizeUpdate>();
        let generation = Arc::new(AtomicU64::new(0));
        let walks_started = Arc::new(AtomicUsize::new(0));
        let thread_generation = Arc::clone(&generation);
        let thread_walks = Arc::clone(&walks_started);
        std::thread::spawn(move || {
            let mut state = WorkerState {
                cache: DirSizeCache::new(),
                generation: 0,
                root: None,
                queue: VecDeque::new(),
                queued: HashSet::new(),
                in_flight: None,
                visible: HashSet::new(),
                expanded: HashSet::new(),
                snapshot_key: None,
                results: result_tx,
                wake,
            };
            loop {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let mut disconnected = false;
                loop {
                    match command_rx.try_recv() {
                        Ok(command) => {
                            if !state.handle(command) {
                                return;
                            }
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
                if disconnected && state.queue.is_empty() {
                    return;
                }
                if state.queue.is_empty() {
                    state.in_flight = None;
                }
                if let Some((generation, root, dir)) = state.queue.pop_front() {
                    state.queued.remove(&dir);
                    if generation != state.generation
                        || state.root.as_ref() != Some(&root)
                        || thread_generation.load(Ordering::Relaxed) != generation
                    {
                        continue;
                    }
                    state.in_flight = Some(dir.clone());
                    thread_walks.fetch_add(1, Ordering::Relaxed);
                    let walk = walk_dir_sizes_until(&dir, DirSizeWalkOptions::default(), &|| {
                        stop.load(Ordering::Relaxed)
                            || thread_generation.load(Ordering::Relaxed) != generation
                    });
                    if walk.cancelled {
                        state.in_flight = None;
                        continue;
                    }
                    let now = Instant::now();
                    state
                        .cache
                        .insert_walk(&dir, &walk, &state.visible, &state.expanded, now);
                    if !state.send_snapshot(generation, &root) {
                        return;
                    }
                    continue;
                }
                match command_rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(command) => {
                        if !state.handle(command) {
                            return;
                        }
                    }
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

    /// Report the directories currently shown (and expanded) so the worker
    /// can pin them and plan the next walks.
    pub fn observe(
        &self,
        generation: u64,
        root: PathBuf,
        visible: Vec<PathBuf>,
        expanded: Vec<PathBuf>,
    ) {
        if self.generation.load(Ordering::Relaxed) != generation {
            return;
        }
        let _ = self.commands.send(DirSizeCommand::Observe {
            generation,
            root,
            visible,
            expanded,
        });
    }

    /// Drop every cached directory at or below `root` (manual refresh).
    pub fn invalidate(&self, root: PathBuf) {
        let _ = self.commands.send(DirSizeCommand::Invalidate { root });
    }

    pub fn try_recv(&self) -> Option<DirSizeUpdate> {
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

        // Hard link counted once: root total matches files' and
        // directories' allocated blocks with one copy of the duplicated
        // inode.
        let a = allocated_bytes(&std::fs::metadata(root.join("a.bin")).unwrap());
        let hidden = allocated_bytes(&std::fs::metadata(root.join(".hidden")).unwrap());
        let b = allocated_bytes(&std::fs::metadata(root.join("sub").join("b.bin")).unwrap());
        let c = allocated_bytes(
            &std::fs::metadata(root.join("sub").join("nested").join("c.bin")).unwrap(),
        );
        let link = allocated_bytes(&std::fs::symlink_metadata(root.join("link")).unwrap());
        let root_dir = allocated_bytes(&std::fs::metadata(&root).unwrap());
        let sub_dir = allocated_bytes(&std::fs::metadata(root.join("sub")).unwrap());
        let nested_dir =
            allocated_bytes(&std::fs::metadata(root.join("sub").join("nested")).unwrap());
        assert_eq!(
            root_size.total,
            a + hidden + b + c + link + root_dir + sub_dir + nested_dir
        );
    }

    #[cfg(unix)]
    #[test]
    fn dir_key_cache_reuses_the_canonical_path_until_cleared() {
        use std::os::unix::fs::symlink;
        let outer = tempfile::tempdir().unwrap();
        let first = outer.path().join("first");
        let second = outer.path().join("second");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let link = outer.path().join("link");
        symlink(&first, &link).unwrap();
        let canonical_root = std::fs::canonicalize(outer.path()).unwrap();
        let row = crate::panel::FileRow {
            rel: "link".to_string(),
            path: link.clone(),
            is_dir: true,
            depth: 0,
            open: false,
            is_symlink: true,
            executable: false,
            size: None,
            dir_size: None,
            ignored: false,
        };
        let mut cache = DirKeyCache::new();
        let first_key = std::fs::canonicalize(&first).unwrap();
        let second_key = std::fs::canonicalize(&second).unwrap();
        assert_eq!(cache.key(&canonical_root, &row), first_key);
        std::fs::remove_file(&link).unwrap();
        symlink(&second, &link).unwrap();
        assert_eq!(
            cache.key(&canonical_root, &row),
            first_key,
            "cached until re-root"
        );
        cache.clear();
        assert_eq!(cache.key(&canonical_root, &row), second_key);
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
        worker.observe(1, canonical.clone(), vec![canonical.clone()], Vec::new());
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
    fn full_cache_inserts_do_constant_work() {
        let mut cache = DirSizeCache::new();
        let now = Instant::now();
        let size = DirSize {
            total: 1,
            entries: 1,
            capped: false,
            partial: false,
        };
        for index in 0..DIR_SIZE_CACHE_CAPACITY {
            cache.insert(PathBuf::from(format!("/fill/{index}")), size, now);
        }
        assert_eq!(cache.len(), DIR_SIZE_CACHE_CAPACITY);
        let before = cache.work();
        for index in 0..10_000 {
            cache.insert(PathBuf::from(format!("/new/{index}")), size, now);
        }
        let work = cache.work() - before;
        assert!(
            work <= 10_000 * 8,
            "inserts into a full cache must be O(1), did {work} units of work"
        );
        assert_eq!(cache.len(), DIR_SIZE_CACHE_CAPACITY);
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
        worker.observe(1, canonical.clone(), vec![canonical.clone()], Vec::new());
        let result = loop {
            if let Some(result) = worker.try_recv()
                && result.sizes.contains_key(&canonical)
            {
                break result;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(result.generation, 1);
        assert_eq!(worker.walks_started(), 1);
        assert!(result.sizes.contains_key(&canonical));
        assert!(result.sizes.keys().any(|path| path.ends_with("sub")));

        // One walk fills the child too: expanding `sub` needs no second walk.
        let child = canonical.join("sub");
        worker.observe(1, canonical.clone(), vec![child], Vec::new());
        std::thread::sleep(Duration::from_millis(100));
        stop.store(true, Ordering::Relaxed);
        assert_eq!(worker.walks_started(), 1);
    }
}
