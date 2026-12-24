use super::*;

/// Name of the file that carries the panel's selected project across the
/// palette action and the running panel process. One file per session, in
/// the CLI's data directory: the panel re-reads it every refresh tick, so a
/// selection change reaches a live pane without restarting it (and without
/// losing its scrollback).
pub const SELECTION_FILE: &str = "panel-selection";

/// Where the panel's selection lives for a session: `<data_dir>/<session
/// fingerprint>`. The fingerprint is a readable sanitization of the Rex
/// session id (`session:01a2…` → `session-01a2…`), not a hash, so the file
/// is findable by hand when debugging. `None` when no session is known
/// (a bare `panel --refresh` outside the adapter).
pub(crate) fn safe_id(id: &str) -> Option<String> {
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    let mut name = String::new();
    // Anything outside the safe set (the `:` in `session:…`, slashes from
    // an unexpected id shape) becomes `-`; the name must stay a single
    // path component.
    for ch in id.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            name.push(ch);
        } else {
            name.push('-');
        }
    }
    Some(name)
}

pub fn selection_path(
    data_dir: &std::path::Path,
    session_id: Option<&str>,
) -> Option<std::path::PathBuf> {
    let session = safe_id(session_id?)?;
    Some(data_dir.join(format!("{SELECTION_FILE}-{session}")))
}

/// One shared snapshot of every live Rex session, written by one panel
/// (the per-session leader) and read by the other panels in the same
/// session. Keeping one process responsible for the expensive Rex query is
/// the same shape rex-agent uses for its list: one poller, many readers.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct SessionSnapshot {
    pub(crate) version: u8,
    /// Monotonic write counter used by followers to notice a new snapshot
    /// without relying on filesystem mtime granularity.
    #[serde(default)]
    pub(crate) generation: u64,
    /// `None` means the leader asked Rex and the listing failed: followers
    /// drop the SESSIONS block rather than showing a stale snapshot.
    pub(crate) sessions: Option<Vec<PanelSession>>,
    /// Per-session focus state carried between leader polls so a newly
    /// created block can be linked to the pane or tab it came from. Optional
    /// for caches written before parent inference existed.
    #[serde(default, skip_serializing_if = "LineageState::is_empty")]
    pub(crate) lineage: LineageState,
}

/// The small amount of previous-poll context parent inference needs: which
/// window was active in each session and which block each window had focused.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct LineageState {
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub(crate) active_windows: HashMap<String, String>,
    /// `session_id` -> `window_id` -> focused block id.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub(crate) focused_blocks: HashMap<String, HashMap<String, String>>,
}

impl LineageState {
    pub(crate) fn is_empty(&self) -> bool {
        self.active_windows.is_empty() && self.focused_blocks.is_empty()
    }
}

/// Layout-derived links for one session, kept only for the duration of a
/// poll: a split places a newly created block beside the block it split from.
#[derive(Debug, Clone, Default)]
pub(crate) struct SessionGeometry {
    pub(crate) active_window_id: Option<String>,
    pub(crate) focused_blocks: HashMap<String, String>,
    /// block id -> leaves on the sibling side of its lowest split in the
    /// tiled layout tree.
    pub(crate) parent_candidates: HashMap<String, Vec<String>>,
}

/// File name prefix for the shared live-session snapshot, one per Rex
/// session, in the CLI data directory.
pub const SESSION_CACHE_FILE: &str = "panel-sessions-cache";

/// Where one session's shared live-session snapshot lives.
pub fn session_cache_path(
    data_dir: &std::path::Path,
    session_id: &str,
) -> Option<std::path::PathBuf> {
    let session = safe_id(session_id)?;
    Some(data_dir.join(format!("{SESSION_CACHE_FILE}-{session}.json")))
}

pub(crate) fn read_session_snapshot_struct(
    data_dir: &std::path::Path,
    session_id: &str,
) -> Option<SessionSnapshot> {
    let path = session_cache_path(data_dir, session_id)?;
    let text = std::fs::read_to_string(path).ok()?;
    let snapshot: SessionSnapshot = serde_json::from_str(&text).ok()?;
    (snapshot.version == 1).then_some(snapshot)
}

pub(crate) fn read_session_snapshot(
    data_dir: &std::path::Path,
    session_id: &str,
) -> Option<Option<Vec<PanelSession>>> {
    read_session_snapshot_struct(data_dir, session_id).map(|snapshot| snapshot.sessions)
}

/// Read the last snapshot another panel wrote for this session. A missing,
/// truncated, or wrong-version file is `None`, never an empty list: an
/// unreadable cache must not make the panel claim the server has no
/// sessions.
pub fn read_session_cache(
    data_dir: &std::path::Path,
    session_id: &str,
) -> Option<Vec<PanelSession>> {
    read_session_snapshot(data_dir, session_id)?
}

pub(crate) fn write_session_snapshot(
    data_dir: &std::path::Path,
    session_id: &str,
    sessions: Option<Vec<PanelSession>>,
) -> std::io::Result<()> {
    write_session_snapshot_with_lineage(data_dir, session_id, sessions, LineageState::default())
}

pub(crate) fn write_session_snapshot_with_lineage(
    data_dir: &std::path::Path,
    session_id: &str,
    sessions: Option<Vec<PanelSession>>,
    lineage: LineageState,
) -> std::io::Result<()> {
    let path = session_cache_path(data_dir, session_id)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "bad session id"))?;
    std::fs::create_dir_all(data_dir)?;
    let previous = cache_generation(data_dir, session_id)
        .or_else(|| read_session_snapshot_struct(data_dir, session_id).map(|s| s.generation))
        .unwrap_or(0);
    let generation = previous.wrapping_add(1);
    let snapshot = SessionSnapshot {
        version: 1,
        generation,
        sessions,
        lineage,
    };
    let text = serde_json::to_string(&snapshot)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    write_atomic(&path, &text)?;
    // The stamp is the follower's wake signal; the snapshot is already
    // published, so a stamp failure costs latency, never correctness.
    let stamp = path.with_extension("stamp");
    let _ = write_atomic(&stamp, &generation.to_string());
    Ok(())
}

fn write_atomic(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, text)?;
    let result = std::fs::rename(&tmp, path);
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Publish a snapshot atomically so a reader never sees half a JSON file.
pub fn write_session_cache(
    data_dir: &std::path::Path,
    session_id: &str,
    sessions: &[PanelSession],
) -> std::io::Result<()> {
    write_session_snapshot(data_dir, session_id, Some(sessions.to_vec()))
}

pub(crate) fn cache_generation(data_dir: &std::path::Path, session_id: &str) -> Option<u64> {
    let path = session_cache_path(data_dir, session_id)?.with_extension("stamp");
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Unix seconds now, used for the first-seen age on rows and snapshots.
pub fn unix_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Format an age in seconds the way the list reads (`now`, `2m`, `1h`).
pub fn format_age(seconds: u64) -> String {
    if seconds < 60 {
        "now".to_string()
    } else if seconds < 3_600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86_400 {
        format!("{}h", seconds / 3_600)
    } else {
        format!("{}d", seconds / 86_400)
    }
}

pub(crate) fn preserve_first_seen(
    sessions: &mut [PanelSession],
    previous: Option<&[PanelSession]>,
    now: u64,
) {
    let mut seen: HashMap<(String, String), u64> = HashMap::new();
    let mut seen_blocks: HashMap<(String, String, String), u64> = HashMap::new();
    if let Some(previous) = previous {
        for session in previous {
            for tab in &session.tabs {
                if let Some(first_seen) = tab.first_seen {
                    seen.insert(
                        (session.session_id.clone(), tab.window_id.clone()),
                        first_seen,
                    );
                }
                for block in &tab.blocks {
                    if let Some(first_seen) = block.first_seen {
                        seen_blocks.insert(
                            (
                                session.session_id.clone(),
                                tab.window_id.clone(),
                                block.block_id.clone(),
                            ),
                            first_seen,
                        );
                    }
                }
            }
        }
    }
    for session in sessions {
        for tab in &mut session.tabs {
            if tab.first_seen.is_none() {
                tab.first_seen = Some(
                    seen.get(&(session.session_id.clone(), tab.window_id.clone()))
                        .copied()
                        .unwrap_or(now),
                );
            }
            for block in &mut tab.blocks {
                if block.first_seen.is_none() {
                    block.first_seen = Some(
                        seen_blocks
                            .get(&(
                                session.session_id.clone(),
                                tab.window_id.clone(),
                                block.block_id.clone(),
                            ))
                            .copied()
                            .unwrap_or(now),
                    );
                }
            }
        }
    }
}

/// Carry inferred/explicit parent links across polls and infer links for new
/// blocks from the layout tree (a split's source pane) or from the previous
/// active tab (a newly opened single-pane tab). Rex does not record creator
/// block provenance yet, so this is the closest read-only equivalent of
/// `rex-extensions/sshtab`'s source-pane inference.
pub(crate) fn reconcile_parent_links(
    sessions: &mut [PanelSession],
    previous: Option<&[PanelSession]>,
    previous_lineage: Option<&LineageState>,
    geometry: &HashMap<String, SessionGeometry>,
) {
    let mut previous_blocks: HashSet<(String, String)> = HashSet::new();
    let mut previous_windows: HashSet<(String, String)> = HashSet::new();
    let mut previous_parents: HashMap<(String, String), String> = HashMap::new();
    if let Some(previous) = previous {
        for session in previous {
            for tab in &session.tabs {
                previous_windows.insert((session.session_id.clone(), tab.window_id.clone()));
                for block in &tab.blocks {
                    let key = (session.session_id.clone(), block.block_id.clone());
                    previous_blocks.insert(key.clone());
                    if let Some(parent) = &block.parent_block_id {
                        previous_parents.insert(key, parent.clone());
                    }
                }
            }
        }
    }

    for session in sessions.iter_mut() {
        let session_id = session.session_id.clone();
        let session_geometry = geometry.get(&session_id);
        for tab in &mut session.tabs {
            let window_id = tab.window_id.clone();
            let window_is_new =
                !previous_windows.contains(&(session_id.clone(), window_id.clone()));
            for block in &mut tab.blocks {
                let key = (session_id.clone(), block.block_id.clone());
                if block.parent_block_id.is_some() {
                    continue;
                }
                if let Some(parent) = previous_parents.get(&key) {
                    if parent != &block.block_id {
                        block.parent_block_id = Some(parent.clone());
                    }
                    continue;
                }
                let is_previous = previous_blocks.contains(&key);
                let candidates = session_geometry
                    .and_then(|g| g.parent_candidates.get(&block.block_id))
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let mut chosen = choose_parent_candidate(
                    candidates,
                    &block.block_id,
                    &session_id,
                    is_previous,
                    &previous_blocks,
                );
                if chosen.is_none() && !is_previous && window_is_new {
                    chosen = previous_lineage.and_then(|lineage| {
                        let source_window = lineage.active_windows.get(&session_id)?;
                        let focused = lineage
                            .focused_blocks
                            .get(&session_id)?
                            .get(source_window)?;
                        (focused != &block.block_id).then(|| focused.clone())
                    });
                }
                if chosen.as_deref() != Some(block.block_id.as_str()) {
                    block.parent_block_id = chosen;
                }
            }
        }
    }
}

/// Pick the best source pane among a split's sibling-side leaves. A block
/// that existed before the poll is the strongest source; otherwise the most
/// recently created older block (block ids are time-sortable UUIDv7 strings)
/// wins, so a chain of splits settles into parent -> child order.
pub(crate) fn choose_parent_candidate(
    candidates: &[String],
    block_id: &str,
    session_id: &str,
    is_previous: bool,
    previous_blocks: &HashSet<(String, String)>,
) -> Option<String> {
    let valid: Vec<&String> = candidates
        .iter()
        .filter(|candidate| candidate.as_str() != block_id)
        .collect();
    if valid.is_empty() {
        return None;
    }
    if !is_previous {
        let mut old: Vec<&String> = valid
            .iter()
            .copied()
            .filter(|candidate| {
                previous_blocks.contains(&(session_id.to_string(), (*candidate).clone()))
            })
            .collect();
        old.sort();
        if let Some(parent) = old.last() {
            return Some((*parent).clone());
        }
    }
    let mut older: Vec<&String> = valid
        .into_iter()
        .filter(|candidate| candidate.as_str() < block_id)
        .collect();
    older.sort();
    older.last().map(|parent| (*parent).clone())
}

pub(crate) fn lineage_from_geometry(
    previous: Option<&LineageState>,
    geometry: &HashMap<String, SessionGeometry>,
) -> LineageState {
    let mut state = previous.cloned().unwrap_or_default();
    for (session_id, info) in geometry {
        // Focus on chrome (our panel/viewer) is not a source agent. Keep the
        // previous active window and source pane in that case, and merge the
        // remaining non-chrome focus updates per window.
        match &info.active_window_id {
            Some(active)
                if info.focused_blocks.contains_key(active)
                    || !state.active_windows.contains_key(session_id) =>
            {
                state
                    .active_windows
                    .insert(session_id.clone(), active.clone());
            }
            Some(_) => {}
            None => {
                state.active_windows.remove(session_id);
            }
        }
        if !info.focused_blocks.is_empty() {
            let focused = state.focused_blocks.entry(session_id.clone()).or_default();
            for (window_id, block_id) in &info.focused_blocks {
                focused.insert(window_id.clone(), block_id.clone());
            }
        }
    }
    state
}

pub(crate) fn session_leader_lock_path(session_id: &str) -> Option<std::path::PathBuf> {
    let dir = prepare_lock_dir().ok()?;
    let session = safe_id(session_id)?;
    Some(dir.join(format!("panel-leader-{session}.lock")))
}

/// One live-session query per Rex session: the leader polls Rex and writes
/// the shared snapshot, followers read it. A follower that finds no leader
/// lock takes over. Best effort: the leader's own failed listing is not
/// cached over a good older snapshot.
pub(crate) struct SessionRefresh {
    leader: Option<crate::lock::LockGuard>,
    last_generation: Option<u64>,
    /// Background writer for transcript witnesses and observed panes.
    agent_writer: crate::agent_sync::AgentWriter,
    /// Bounded TTL cache for (agent, cwd) -> transcript session id.
    pane_sessions: crate::history::PaneSessionCache,
}

impl SessionRefresh {
    pub(crate) fn new() -> Self {
        Self {
            leader: None,
            last_generation: None,
            agent_writer: crate::agent_sync::AgentWriter::spawn(),
            pane_sessions: crate::history::PaneSessionCache::new(),
        }
    }

    pub(crate) fn is_leader(&self) -> bool {
        self.leader.is_some()
    }

    fn ensure_leader(&mut self, session_id: &str) -> bool {
        if self.leader.is_some() {
            return true;
        }
        let Some(path) = session_leader_lock_path(session_id) else {
            return false;
        };
        match crate::lock::acquire(&path, std::time::Duration::ZERO) {
            Ok(guard) => {
                self.leader = Some(guard);
                true
            }
            Err(_) => false,
        }
    }

    /// One frame's session list. The leader polls Rex and writes the shared
    /// snapshot; a follower reads it, falling back to one direct query only
    /// when no readable snapshot exists.
    pub(crate) fn sessions(
        &mut self,
        session_id: Option<&str>,
        data_dir: &std::path::Path,
    ) -> Option<Vec<PanelSession>> {
        let Some(sid) = session_id else {
            return list_sessions(None);
        };
        self.ensure_leader(sid);
        if self.is_leader() {
            let mut geometry = HashMap::new();
            let mut live =
                list_sessions_with_geometry(Some(sid), &mut geometry, &mut self.pane_sessions);
            let previous_snapshot = read_session_snapshot_struct(data_dir, sid);
            let previous_sessions = previous_snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.sessions.as_deref());
            let previous_lineage = previous_snapshot.as_ref().map(|snapshot| &snapshot.lineage);
            let mut lineage = previous_lineage.cloned().unwrap_or_default();
            if let Some(rows) = live.as_mut() {
                preserve_first_seen(rows, previous_sessions, unix_now_secs());
                reconcile_parent_links(rows, previous_sessions, previous_lineage, &geometry);
                lineage = lineage_from_geometry(previous_lineage, &geometry);
            }
            let _ = write_session_snapshot_with_lineage(data_dir, sid, live.clone(), lineage);
            if let Some(rows) = &live {
                self.agent_writer.submit(data_dir, rows.clone());
            }
            live
        } else {
            let before = cache_generation(data_dir, sid);
            let rows = match read_session_snapshot(data_dir, sid) {
                Some(rows) => rows,
                None => list_sessions(Some(sid)),
            };
            self.last_generation = before;
            rows
        }
    }

    /// Wait-loop poll for a follower. Returns true when this panel acquired
    /// the leader lock or the snapshot generation changed since the last
    /// frame.
    pub(crate) fn poll(&mut self, session_id: Option<&str>, data_dir: &std::path::Path) -> bool {
        if self.is_leader() {
            return false;
        }
        let Some(sid) = session_id else {
            return false;
        };
        if self.ensure_leader(sid) {
            return true;
        }
        let now = cache_generation(data_dir, sid);
        if now.is_some() && now != self.last_generation {
            self.last_generation = now;
            return true;
        }
        false
    }
}

/// Directory holding, per Rex window, the id of the panel block that was
/// deliberately hidden there. `--ensure-tabs` reads it so hiding a panel
/// does not make the tab look like a new tab in need of a backfill.
pub const HIDDEN_FILE: &str = "panel-hidden";

pub(crate) fn hidden_dir(
    data_dir: &std::path::Path,
    session_id: &str,
) -> Option<std::path::PathBuf> {
    let session = safe_id(session_id)?;
    Some(data_dir.join(format!("{HIDDEN_FILE}-{session}")))
}

pub(crate) fn hidden_window_path(
    data_dir: &std::path::Path,
    session_id: &str,
    window_id: &str,
) -> Option<std::path::PathBuf> {
    let window = safe_id(window_id)?;
    Some(hidden_dir(data_dir, session_id)?.join(window))
}

/// The panel block remembered as hidden in `window_id` for this session.
pub fn read_hidden_block(
    data_dir: &std::path::Path,
    session_id: &str,
    window_id: &str,
) -> Option<String> {
    let path = hidden_window_path(data_dir, session_id, window_id)?;
    let text = std::fs::read_to_string(path).ok()?;
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// Remembers that `block_id` was hidden in `window_id` for this session, so
/// `--ensure-tabs` leaves that tab alone.
pub fn write_hidden_block(
    data_dir: &std::path::Path,
    session_id: &str,
    window_id: &str,
    block_id: &str,
) -> anyhow::Result<()> {
    let path = hidden_window_path(data_dir, session_id, window_id)
        .ok_or_else(|| anyhow::anyhow!("a session, window and block id are required"))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(
        &path,
        format!(
            "{}
",
            block_id.trim()
        ),
    )?;
    Ok(())
}

/// Clears the hidden mark for `block_id` once its panel is shown again.
/// Missing markers and a missing directory are not errors.
pub fn clear_hidden_block(
    data_dir: &std::path::Path,
    session_id: &str,
    block_id: &str,
) -> anyhow::Result<()> {
    let block_id = block_id.trim();
    if block_id.is_empty() {
        return Ok(());
    }
    let Some(dir) = hidden_dir(data_dir, session_id) else {
        return Ok(());
    };
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let marked = std::fs::read_to_string(&path)
            .map(|text| text.trim() == block_id)
            .unwrap_or(false);
        if marked {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    let _ = std::fs::remove_dir(&dir);
    Ok(())
}

/// Per-session panel side chosen from the interactive sidebar menu. Running
/// panels re-read it every tick, so switching side reaches them without a
/// restart; a missing file leaves the launch-time `--side` in effect.
pub const SIDE_FILE: &str = "panel-side";

pub(crate) fn side_path(
    data_dir: &std::path::Path,
    session_id: &str,
) -> Option<std::path::PathBuf> {
    let session = safe_id(session_id)?;
    Some(data_dir.join(format!("{SIDE_FILE}-{session}")))
}

pub fn read_panel_side(data_dir: &std::path::Path, session_id: Option<&str>) -> Option<PanelSide> {
    let path = side_path(data_dir, session_id?)?;
    let text = std::fs::read_to_string(path).ok()?;
    PanelSide::parse(&text)
}

pub fn write_panel_side(
    data_dir: &std::path::Path,
    session_id: &str,
    side: PanelSide,
) -> anyhow::Result<()> {
    let path = side_path(data_dir, session_id)
        .ok_or_else(|| anyhow::anyhow!("a session id is required to set the panel side"))?;
    std::fs::create_dir_all(data_dir)?;
    std::fs::write(path, format!("{}\n", side.as_str()))?;
    Ok(())
}

/// The project reference the panel last selected for a session, if any.
/// A missing file, an unreadable one, or an empty value all mean "no
/// stored selection" — the caller falls back to recency, exactly as before
/// this feature existed. Read-only: never creates the file.
pub fn read_selection(data_dir: &std::path::Path, session_id: Option<&str>) -> Option<String> {
    let path = selection_path(data_dir, session_id)?;
    let text = std::fs::read_to_string(path).ok()?;
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// Records the panel's selected project for a session. `None` or an empty
/// reference clears the stored selection (back to the recency default).
/// Creates the data directory when needed.
pub fn write_selection(
    data_dir: &std::path::Path,
    session_id: &str,
    project_ref: Option<&str>,
) -> anyhow::Result<()> {
    let path = selection_path(data_dir, Some(session_id))
        .ok_or_else(|| anyhow::anyhow!("a session id is required to select a panel project"))?;
    match project_ref.map(str::trim).filter(|s| !s.is_empty()) {
        Some(reference) => {
            std::fs::create_dir_all(data_dir)?;
            std::fs::write(&path, format!("{reference}\n"))?;
        }
        None => match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        },
    }
    Ok(())
}

/// Every live Rex session, in Rex's own order, or `None` when Rex could not
/// be asked (no `rex` binary, no running server, a failed call). Read-only
/// and best-effort: a session listing is context beside the projects, so its
/// absence must never fail a frame. `--autostart=false` matters — without it
/// a piped `panel` run outside Rex would start a server just to ask.
pub fn list_sessions(current: Option<&str>) -> Option<Vec<PanelSession>> {
    let mut geometry = HashMap::new();
    let mut cache = crate::history::PaneSessionCache::new();
    let mut sessions = list_sessions_with_geometry(current, &mut geometry, &mut cache)?;
    // Direct callers (columns, one-shot snapshot) have no previous poll to
    // compare against, but the tiled layout still exposes split provenance:
    // a newer block beside an older sibling came from that sibling.
    reconcile_parent_links(&mut sessions, None, None, &geometry);
    Some(sessions)
}

pub(crate) fn list_sessions_with_geometry(
    current: Option<&str>,
    geometry: &mut HashMap<String, SessionGeometry>,
    cache: &mut crate::history::PaneSessionCache,
) -> Option<Vec<PanelSession>> {
    let program = resolve_rex_bin();
    let out = std::process::Command::new(&program)
        .args(["ls", "--json", "--autostart=false"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_sessions_with_geometry(
        &String::from_utf8_lossy(&out.stdout),
        current,
        geometry,
        cache,
    )
}

/// Parse `rex ls --json`: `{"sessions":[{"session_id":"…","label":"…"}]}`.
/// Split from the call so the shape is testable without a server. A label
/// that is missing is not fabricated — the session id's short tail stands
/// in, the same way `rex ls` itself names an unlabelled session.
pub fn parse_sessions(json: &str, current: Option<&str>) -> Option<Vec<PanelSession>> {
    let mut geometry = HashMap::new();
    let mut cache = crate::history::PaneSessionCache::new();
    parse_sessions_with_geometry(json, current, &mut geometry, &mut cache)
}

pub(crate) fn parse_sessions_with_geometry(
    json: &str,
    current: Option<&str>,
    geometry: &mut HashMap<String, SessionGeometry>,
    cache: &mut crate::history::PaneSessionCache,
) -> Option<Vec<PanelSession>> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let rows = value.get("sessions")?.as_array()?;
    let mut sessions = Vec::with_capacity(rows.len());
    for row in rows {
        let session_id = row.get("session_id")?.as_str()?.to_string();
        let label = row
            .get("label")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .filter(|l| !l.trim().is_empty())
            .unwrap_or_else(|| short_session_id(&session_id));
        sessions.push(PanelSession {
            current: current.is_some_and(|c| c == session_id),
            tabs: tabs_for(&session_id, geometry),
            label,
            session_id,
        });
    }
    resolve_block_sessions(&mut sessions, cache);
    Some(sessions)
}

/// Fill each agent block's transcript session id from one batch resolution,
/// so panes sharing an `(agent, cwd)` never claim the same session.
fn resolve_block_sessions(
    sessions: &mut [PanelSession],
    cache: &mut crate::history::PaneSessionCache,
) {
    let mut queries = Vec::new();
    let mut slots = Vec::new();
    for (session_index, session) in sessions.iter().enumerate() {
        for (tab_index, tab) in session.tabs.iter().enumerate() {
            for (block_index, block) in tab.blocks.iter().enumerate() {
                if is_chrome_label(Some(&block.label)) {
                    continue;
                }
                if let (Some(agent), Some(cwd)) = (&block.history_agent, &block.cwd) {
                    queries.push(crate::history::PaneSessionQuery {
                        agent: agent.clone(),
                        cwd: cwd.clone(),
                        block_id: block.block_id.clone(),
                    });
                    slots.push((session_index, tab_index, block_index));
                }
            }
        }
    }
    if queries.is_empty() {
        return;
    }
    let resolved = cache.resolve(&queries);
    for (slot, session_id) in slots.into_iter().zip(resolved) {
        sessions[slot.0].tabs[slot.1].blocks[slot.2].session_id = session_id;
    }
}

/// The tabs of one session, or an empty list when `rex window ls` cannot be
/// read. One call per session: `rex window ls --json` refuses to run without
/// a session, so there is no batch form. Best effort, like `list_sessions` —
/// a tab listing that fails costs the tab rows, never the session row.
pub(crate) fn tabs_for(
    session_id: &str,
    geometry: &mut HashMap<String, SessionGeometry>,
) -> Vec<PanelTab> {
    let program = resolve_rex_bin();
    let out = std::process::Command::new(&program)
        .args([
            "window",
            "ls",
            "--json",
            "--autostart=false",
            "-s",
            session_id,
        ])
        .output();
    match out {
        Ok(out) if out.status.success() => {
            let json = String::from_utf8_lossy(&out.stdout);
            let Some((mut tabs, focus, session_geometry)) = parse_tabs_with_geometry(&json) else {
                return Vec::new();
            };
            geometry.insert(session_id.to_string(), session_geometry);
            for (tab, focused) in tabs.iter_mut().zip(focus) {
                // Every non-chrome block in the window is an AGENTS-list
                // candidate; the focused block also keeps the tab's legacy
                // logo/status/title fields in sync for SPACES and snapshots.
                for block in tab.blocks.iter_mut() {
                    if is_chrome_label(Some(&block.label)) {
                        continue;
                    }
                    let detected = detect_block(session_id, &block.block_id);
                    block.logo = detected.logo;
                    block.status = detected.status;
                    block.title = detected.title;
                    block.cwd = detected.cwd;
                    block.history_agent = detected.history_agent;
                }
                if let Some(block) = focused {
                    if let Some(entry) = tab
                        .blocks
                        .iter()
                        .find(|b| b.block_id == block && !is_chrome_label(Some(&b.label)))
                    {
                        tab.logo = entry.logo;
                        tab.status = entry.status.clone();
                        tab.title = entry.title.clone();
                    } else if let Some(entry) = tab_summary_block(&tab.blocks) {
                        // The focused block is our own chrome (or missing
                        // from the block records): keep the window summary
                        // from its non-chrome panes instead of showing the
                        // bare window label whenever the user clicks the
                        // panel.
                        tab.logo = entry.logo;
                        tab.status = entry.status.clone();
                        tab.title = entry.title.clone();
                    } else {
                        // Older replies had no block records: ask about the
                        // focused block directly so the tab keeps its state.
                        // A tab-only fallback has no block row to carry cwd or
                        // history_agent, so it renders no sub-row.
                        let detected = detect_block(session_id, &block);
                        tab.logo = detected.logo;
                        tab.status = detected.status;
                        tab.title = detected.title;
                    }
                }
            }
            tabs
        }
        _ => Vec::new(),
    }
}

/// A non-chrome pane that represents a window in SPACES when the focused
/// pane is panel/viewer chrome: prefer a reported agent, then the first
/// ordinary terminal.
pub(crate) fn tab_summary_block(blocks: &[PanelBlock]) -> Option<&PanelBlock> {
    let mut first_with_status = None;
    let mut first_non_chrome = None;
    for block in blocks {
        if is_chrome_label(Some(&block.label)) {
            continue;
        }
        if block.logo.label().is_some() {
            return Some(block);
        }
        if block.status.is_some() && first_with_status.is_none() {
            first_with_status = Some(block);
        }
        if first_non_chrome.is_none() {
            first_non_chrome = Some(block);
        }
    }
    first_with_status.or(first_non_chrome)
}

/// Parse `rex window ls --json` — the `session.view` shape:
/// `{"active_window_id":"…","windows":[{"window_id":"…","label":"…","layers":[{"blocks":[…]}]}]}`.
/// Split from the call so the shape is testable without a server.
pub fn parse_tabs(json: &str) -> Option<Vec<PanelTab>> {
    parse_tabs_with_geometry(json).map(|(tabs, _, _)| tabs)
}

/// Parse the window listing together with the per-window layout facts parent
/// inference uses: the active window, each window's focused block, and the
/// split sibling candidates for every block. Split from the call so the shape
/// is testable without a server.
pub(crate) fn parse_tabs_with_geometry(
    json: &str,
) -> Option<(Vec<PanelTab>, Vec<Option<String>>, SessionGeometry)> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let windows = value.get("windows")?.as_array()?;
    let active = value.get("active_window_id").and_then(|v| v.as_str());
    let mut tabs = Vec::with_capacity(windows.len());
    let mut focus = Vec::with_capacity(windows.len());
    let mut geometry = SessionGeometry {
        active_window_id: active.map(str::to_string),
        ..SessionGeometry::default()
    };
    for window in windows {
        let window_id = window.get("window_id")?.as_str()?.to_string();
        let label = window
            .get("label")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .filter(|l| !l.trim().is_empty())
            .unwrap_or_else(|| short_window_id(&window_id));
        let focused = window
            .get("focused_block_id")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let records = parse_window_block_records(window);
        if let Some(block_id) = &focused {
            // Panel/viewer chrome is not a parent agent. Keeping the last
            // non-chrome focus lets a new window created by a background
            // agent still link to it after the user clicks the panel.
            let focused_label = records
                .iter()
                .find(|(id, _, _)| id == block_id)
                .and_then(|(_, label, _)| label.as_deref());
            if !is_chrome_label(focused_label) {
                geometry
                    .focused_blocks
                    .insert(window_id.clone(), block_id.clone());
            }
        }
        focus.push(focused);
        for (block_id, _, _) in &records {
            let candidates = window_parent_candidates(window, block_id);
            if !candidates.is_empty() {
                geometry
                    .parent_candidates
                    .insert(block_id.clone(), candidates);
            }
        }
        let blocks = records
            .into_iter()
            .map(|(block_id, label, parent_block_id)| PanelBlock {
                block_id,
                label: label.unwrap_or_default(),
                title: None,
                status: None,
                logo: WindowLogo::default(),
                first_seen: None,
                parent_block_id,
                history_agent: None,
                cwd: None,
                session_id: None,
            })
            .collect();
        tabs.push(PanelTab {
            active: active.is_some_and(|a| a == window_id),
            label,
            title: None,
            window_id,
            status: None,
            logo: WindowLogo::default(),
            first_seen: None,
            blocks,
        });
    }
    Some((tabs, focus, geometry))
}

/// The leaves on the sibling side of a block's lowest tiled split.
pub(crate) fn window_parent_candidates(window: &serde_json::Value, block_id: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Some(layers) = window.get("layers").and_then(|v| v.as_array()) else {
        return out;
    };
    for layer in layers {
        if layer
            .get("kind")
            .and_then(|v| v.as_str())
            .is_some_and(|kind| kind != "tiled")
        {
            continue;
        }
        let Some(layout) = layer.get("layout") else {
            continue;
        };
        let Some(mut candidates) = layout_parent_candidates(layout, block_id) else {
            continue;
        };
        for candidate in candidates.drain(..) {
            if candidate != block_id && !out.contains(&candidate) {
                out.push(candidate);
            }
        }
    }
    out
}

pub(crate) fn layout_parent_candidates(
    node: &serde_json::Value,
    target: &str,
) -> Option<Vec<String>> {
    if let Some(split) = node.get("split") {
        let keys = ["before", "after", "first", "second", "child"];
        for key in keys {
            let Some(child) = split.get(key) else {
                continue;
            };
            if !layout_has(child, target) {
                continue;
            }
            if let Some(candidates) = layout_parent_candidates(child, target)
                && !candidates.is_empty()
            {
                return Some(candidates);
            }
            let mut siblings = Vec::new();
            for other in keys {
                if other == key {
                    continue;
                }
                if let Some(other_child) = split.get(other) {
                    let mut ids = Vec::new();
                    collect_layout(other_child, &mut ids);
                    for id in ids {
                        if id != target && !siblings.contains(&id) {
                            siblings.push(id);
                        }
                    }
                }
            }
            return (!siblings.is_empty()).then_some(siblings);
        }
        return None;
    }
    node.get("layout")
        .and_then(|inner| layout_parent_candidates(inner, target))
}

/// The blocks placed in one `session.view` window: `block_id`, optional
/// label and optional parent block id. Reads the flat `layers[].blocks[]`
/// entries first (they carry labels and provenance), then walks the layout
/// tree for ids the flat list missed. Duplicates are dropped in order.
pub(crate) fn parse_window_block_records(
    window: &serde_json::Value,
) -> Vec<(String, Option<String>, Option<String>)> {
    let mut out: Vec<(String, Option<String>, Option<String>)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push = |id: String, label: Option<String>, parent: Option<String>| {
        if seen.insert(id.clone()) {
            out.push((id, label, parent));
        }
    };
    let mut layout_ids: Vec<String> = Vec::new();
    if let Some(layers) = window.get("layers").and_then(|v| v.as_array()) {
        for layer in layers {
            if let Some(blocks) = layer.get("blocks").and_then(|v| v.as_array()) {
                for block in blocks {
                    let Some(id) = block.get("block_id").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let label = block
                        .get("label")
                        .and_then(|v| v.as_str())
                        .filter(|l| !l.is_empty())
                        .map(str::to_string);
                    let parent = block
                        .get("parent_block_id")
                        .and_then(|v| v.as_str())
                        .or_else(|| block.get("parent").and_then(|v| v.as_str()))
                        .filter(|p| !p.is_empty())
                        .map(str::to_string);
                    push(id.to_string(), label, parent);
                }
            }
            if let Some(layout) = layer.get("layout") {
                collect_layout(layout, &mut layout_ids);
            }
        }
    }
    for id in layout_ids {
        push(id, None, None);
    }
    out
}

/// Chrome blocks the panel itself placed are never agents.
pub(crate) fn is_chrome_label(label: Option<&str>) -> bool {
    label == Some(PANEL_LABEL) || label == Some(crate::viewer::VIEWER_LABEL)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DetectedBlock {
    pub logo: WindowLogo,
    pub status: Option<String>,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub history_agent: Option<String>,
}

/// Detect a block's program logo, status, title, history agent key and cwd.
/// Program Status is asked first because agents like omp report `app=omp`
/// even though the OS foreground process is `bun`; the foreground process is
/// the fallback. The process reply supplies cwd via `parse_process_cwd` only
/// for history-backed agents. Best effort: failed lookups degrade to None.
pub(crate) fn detect_block(session_id: &str, block_id: &str) -> DetectedBlock {
    let rex = resolve_rex_bin();
    let title = block_title(&rex, session_id, block_id);
    let info = block_program_status(&rex, session_id, block_id);
    let status = info.as_ref().and_then(|info| info.state.clone());
    let app = info.as_ref().and_then(|info| info.app.as_deref());
    let app_logo = app.map(window_logo_for_program);
    let app_agent = app.and_then(crate::history::history_agent_for_program);
    let app_has_logo = app_logo.is_some_and(|logo| logo != WindowLogo::Terminal);
    let need_process = !app_has_logo || app_agent.is_some();
    let process = need_process
        .then(|| block_process_info(&rex, session_id, block_id))
        .flatten();
    let (logo, program) = if app_has_logo {
        (app_logo.unwrap_or(WindowLogo::Terminal), app)
    } else if app_agent.is_some() {
        (WindowLogo::Terminal, app)
    } else if let Some(name) = process.as_ref().and_then(|info| info.name.as_deref()) {
        (window_logo_for_program(name), Some(name))
    } else {
        (WindowLogo::Terminal, app)
    };
    let history_agent = program
        .and_then(crate::history::history_agent_for_program)
        .map(str::to_string);
    let cwd = history_agent
        .as_ref()
        .and_then(|_| process.as_ref().and_then(|info| info.cwd.as_ref()).cloned());
    DetectedBlock {
        logo,
        status,
        title,
        cwd,
        history_agent,
    }
}

pub(crate) fn block_title(rex: &str, session_id: &str, block_id: &str) -> Option<String> {
    let out = std::process::Command::new(rex)
        .args([
            "--autostart=false",
            "-s",
            session_id,
            "block",
            "call",
            "-b",
            block_id,
            "title",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_terminal_title(&String::from_utf8_lossy(&out.stdout))
}

/// The terminal title from a `block title` reply, ignoring an empty title
/// (a program has not set one, or it was reset).
pub fn parse_terminal_title(json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let title = value.get("title")?.as_str()?.trim();
    (!title.is_empty()).then(|| title.to_string())
}

pub(crate) fn block_program_status(
    rex: &str,
    session_id: &str,
    block_id: &str,
) -> Option<ProgramStatusInfo> {
    let out = std::process::Command::new(rex)
        .args([
            "--autostart=false",
            "-s",
            session_id,
            "api",
            "call",
            "com.superlogical.terminal.program_status",
        ])
        .arg(serde_json::json!({ "block_id": block_id }).to_string())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_program_status(&String::from_utf8_lossy(&out.stdout))
}
