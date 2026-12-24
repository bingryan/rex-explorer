//! Transcript witness scan, resolution, and SQLite persistence for
//! agent-aware Git. No hook, no repository writes: attribution comes only
//! from transcripts the agents already write outside the repository.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use rex_explorer_core::agent::{
    CommitWitness, PaneLink, attribution_for, attribution_for as _resolve,
};
use rex_explorer_core::git::exec::{GitCommand, TIMEOUT_PROBE};
use rex_explorer_core::git::repo::{Oid, locate_worktree};
use rex_explorer_storage::{AgentCommit, AgentPane, Database};

use crate::history::{HistoryRoots, TranscriptScanState, scan_transcript_commits};
use crate::panel::PanelSession;

/// `agent_meta` key holding the last prune time (unix seconds).
pub const LAST_PRUNE_KEY: &str = "last_prune";
/// `agent_meta` key holding the persisted transcript cursor state.
pub const SCAN_STATE_KEY: &str = "transcript_scan_state";
/// Cap for in-memory witnessed commits, mirroring the DB cap.
pub const MAX_MEMORY_WITNESSES: usize = 5000;
/// Minimum seconds between prunes.
pub const PRUNE_INTERVAL_SECS: i64 = 3600;

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// One live pane observed by the panel poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedPane {
    pub block_id: String,
    pub session_id: Option<String>,
    pub agent: String,
    pub cwd: Option<String>,
    pub worktree_path: String,
    pub repo_root: String,
    pub status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct WitnessKey {
    agent: String,
    session_id: String,
    repo_root: PathBuf,
    sha: Oid,
    branch: Option<String>,
    cwd: PathBuf,
    worktree_path: PathBuf,
    line_ordinal: u64,
}

impl WitnessKey {
    fn from_witness(witness: &CommitWitness) -> Self {
        Self {
            agent: witness.agent.clone(),
            session_id: witness.session_id.clone(),
            repo_root: witness.repo_root.clone(),
            sha: witness.sha.clone(),
            branch: witness.branch.clone(),
            cwd: witness.cwd.clone(),
            worktree_path: witness.worktree_path.clone(),
            line_ordinal: witness.line_ordinal,
        }
    }
}

/// Per-process scan/resolution state shared across panel polls and one-shot
/// CLI syncs.
#[derive(Debug, Default)]
pub struct AgentSyncState {
    scan: TranscriptScanState,
    resolved: HashMap<(PathBuf, String), Option<Oid>>,
    witnesses: HashMap<WitnessKey, CommitWitness>,
    witness_order: VecDeque<WitnessKey>,
    pending: HashSet<WitnessKey>,
    fingerprint: Option<u64>,
    saved_scan: Option<String>,
}

impl AgentSyncState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn witness_count(&self) -> usize {
        self.witnesses.len()
    }

    pub fn witnesses(&self) -> Vec<CommitWitness> {
        self.witnesses.values().cloned().collect()
    }
}

/// Outcome of one sync pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncOutcome {
    /// The DB was written (fingerprint changed).
    pub written: bool,
    pub witnesses: usize,
    pub attributed: usize,
    pub pruned: bool,
}

fn resolve_oid(root: &Path, raw: &str) -> Option<Oid> {
    let raw = raw.trim().to_ascii_lowercase();
    let spec = format!("{raw}^{{commit}}");
    let out = GitCommand::read(root, ["rev-parse", "--verify", "--quiet", spec.as_str()])
        .timeout(TIMEOUT_PROBE)
        .run()
        .ok()?;
    if out.truncated {
        return None;
    }
    let oid = Oid::new(String::from_utf8_lossy(&out.stdout).trim()).ok()?;
    // `rev-parse` resolves refs before abbreviated object names; a branch or
    // tag named like a short sha must not steal the witness.
    if !oid.as_str().starts_with(&raw) {
        return None;
    }
    Some(oid)
}

fn resolve_commit(
    raw: &crate::history::TranscriptCommit,
    cache: &mut HashMap<(PathBuf, String), Option<Oid>>,
) -> Option<CommitWitness> {
    let cwd = raw.cwd.as_deref()?.trim();
    if cwd.is_empty() || raw.session_id.is_empty() || raw.agent.is_empty() {
        return None;
    }
    let location = locate_worktree(Path::new(cwd))?;
    let worktree_root = location.root;
    let cache_key = (worktree_root.clone(), raw.sha.clone());
    let sha = cache
        .entry(cache_key)
        .or_insert_with(|| resolve_oid(&worktree_root, &raw.sha))
        .clone()?;
    Some(CommitWitness {
        agent: raw.agent.clone(),
        session_id: raw.session_id.clone(),
        cwd: PathBuf::from(cwd),
        repo_root: location.common_dir,
        worktree_path: worktree_root,
        sha,
        branch: raw.branch.clone(),
        recorded_at: raw.recorded_at,
        line_ordinal: raw.line_ordinal,
    })
}

fn scan_new_witnesses(state: &mut AgentSyncState, roots: &HistoryRoots) -> usize {
    let outcome = scan_transcript_commits(roots, &mut state.scan);
    let mut added = 0usize;
    for raw in &outcome.commits {
        let Some(witness) = resolve_commit(raw, &mut state.resolved) else {
            continue;
        };
        let key = WitnessKey::from_witness(&witness);
        if state.witnesses.contains_key(&key) {
            continue;
        }
        state.witnesses.insert(key.clone(), witness);
        state.witness_order.push_back(key.clone());
        state.pending.insert(key);
        added += 1;
        while state.witness_order.len() > MAX_MEMORY_WITNESSES {
            if let Some(oldest) = state.witness_order.pop_front() {
                state.witnesses.remove(&oldest);
                state.pending.remove(&oldest);
            }
        }
    }
    added
}

fn hash_feed(hash: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    *hash ^= 0xff;
    *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
}

fn compute_fingerprint(state: &AgentSyncState, panes: Option<&[ObservedPane]>) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    hash_feed(&mut hash, if panes.is_some() { b"panel" } else { b"cli" });
    let mut witnesses: Vec<&WitnessKey> = state.witnesses.keys().collect();
    witnesses.sort_by(|a, b| {
        (
            &a.agent,
            &a.session_id,
            &a.repo_root,
            a.sha.as_str(),
            &a.branch,
            &a.cwd,
            &a.worktree_path,
            a.line_ordinal,
        )
            .cmp(&(
                &b.agent,
                &b.session_id,
                &b.repo_root,
                b.sha.as_str(),
                &b.branch,
                &b.cwd,
                &b.worktree_path,
                b.line_ordinal,
            ))
    });
    for key in witnesses {
        hash_feed(&mut hash, key.agent.as_bytes());
        hash_feed(&mut hash, key.session_id.as_bytes());
        hash_feed(&mut hash, key.repo_root.to_string_lossy().as_bytes());
        hash_feed(&mut hash, key.sha.as_str().as_bytes());
        hash_feed(&mut hash, key.branch.as_deref().unwrap_or("").as_bytes());
        hash_feed(&mut hash, key.cwd.to_string_lossy().as_bytes());
        hash_feed(&mut hash, key.worktree_path.to_string_lossy().as_bytes());
        hash_feed(&mut hash, &key.line_ordinal.to_le_bytes());
    }
    if let Some(panes) = panes {
        let mut sorted: Vec<&ObservedPane> = panes.iter().collect();
        sorted.sort_by(|a, b| a.block_id.cmp(&b.block_id));
        for pane in sorted {
            hash_feed(&mut hash, pane.block_id.as_bytes());
            hash_feed(
                &mut hash,
                pane.session_id.as_deref().unwrap_or("").as_bytes(),
            );
            hash_feed(&mut hash, pane.agent.as_bytes());
            hash_feed(&mut hash, pane.cwd.as_deref().unwrap_or("").as_bytes());
            hash_feed(&mut hash, pane.worktree_path.as_bytes());
            hash_feed(&mut hash, pane.repo_root.as_bytes());
            hash_feed(&mut hash, pane.status.as_deref().unwrap_or("").as_bytes());
        }
    }
    hash
}

fn pane_links(db: &Database) -> Result<Vec<PaneLink>> {
    let panes = db.agent_repo().all_panes()?;
    Ok(panes
        .into_iter()
        .map(|pane| PaneLink {
            block_id: pane.block_id,
            agent: pane.agent,
            session_id: pane.session_id,
            live: pane.closed_at.is_none(),
            worktree_path: PathBuf::from(pane.worktree_path),
        })
        .collect())
}

fn witness_commit(witness: &CommitWitness) -> AgentCommit {
    AgentCommit {
        repo_root: witness.repo_root.to_string_lossy().into_owned(),
        sha: witness.sha.as_str().to_string(),
        agent: witness.agent.clone(),
        session_id: witness.session_id.clone(),
        block_id: None,
        cwd: witness.cwd.to_string_lossy().into_owned(),
        branch: witness.branch.clone(),
        recorded_at: witness.recorded_at.min(i64::MAX as u64) as i64,
        line_ordinal: witness.line_ordinal.min(i64::MAX as u64) as i64,
    }
}

/// Prune old rows at most once per hour (via `agent_meta.last_prune`).
pub fn prune_if_due(db: &Database, now: i64) -> Result<bool> {
    let repo = db.agent_repo();
    let last = repo
        .meta_get(LAST_PRUNE_KEY)?
        .and_then(|value| value.parse::<i64>().ok());
    if last.is_some_and(|last| now.saturating_sub(last) < PRUNE_INTERVAL_SECS) {
        return Ok(false);
    }
    repo.prune(now)?;
    repo.meta_set(LAST_PRUNE_KEY, &now.to_string())?;
    Ok(true)
}

/// Scan transcripts (up to `max_passes` per file), record observed panes,
/// insert new witnesses, resolve unattributed rows against known panes, and
/// prune hourly. Writes only when the witness/pane fingerprint changed.
pub fn sync_transcripts(
    db: &Database,
    roots: &HistoryRoots,
    state: &mut AgentSyncState,
    panes: Option<&[ObservedPane]>,
    now: i64,
) -> Result<SyncOutcome> {
    let repo = db.agent_repo();
    if state.scan.is_empty()
        && let Some(raw) = repo.meta_get(SCAN_STATE_KEY)?
        && let Some(restored) = TranscriptScanState::from_json(&raw)
    {
        state.scan = restored;
        state.saved_scan = Some(raw);
    }
    let scan_before = state.scan.to_json();
    scan_new_witnesses(state, roots);
    let scan_after = state.scan.to_json();
    if !state.scan.is_empty()
        && (state.saved_scan.as_deref() != Some(scan_after.as_str()) || scan_after != scan_before)
    {
        repo.meta_set(SCAN_STATE_KEY, &scan_after)?;
        state.saved_scan = Some(scan_after);
    }
    let adjusted: Vec<ObservedPane>;
    let panes_ref: Option<&[ObservedPane]> = match panes {
        Some(list) => {
            let mut collected = list.to_vec();
            for pane in &mut collected {
                if pane.session_id.is_none() {
                    pane.session_id = state
                        .witnesses
                        .values()
                        .filter(|witness| {
                            witness.agent == pane.agent
                                && witness.worktree_path.to_string_lossy() == pane.worktree_path
                        })
                        .max_by_key(|witness| {
                            (
                                witness.recorded_at,
                                witness.line_ordinal,
                                witness.session_id.clone(),
                            )
                        })
                        .map(|witness| witness.session_id.clone());
                }
            }
            adjusted = collected;
            Some(adjusted.as_slice())
        }
        None => None,
    };
    let fingerprint = compute_fingerprint(state, panes_ref);
    let mut written = false;
    if state.fingerprint != Some(fingerprint) {
        let repo = db.agent_repo();
        if let Some(observed) = panes_ref {
            let mut seen: HashSet<&str> = HashSet::new();
            for pane in observed {
                seen.insert(pane.block_id.as_str());
                repo.upsert_pane(&AgentPane {
                    block_id: pane.block_id.clone(),
                    session_id: pane.session_id.clone(),
                    agent: pane.agent.clone(),
                    cwd: pane.cwd.clone(),
                    worktree_path: pane.worktree_path.clone(),
                    repo_root: pane.repo_root.clone(),
                    status: pane.status.clone(),
                    first_seen: now,
                    last_seen: now,
                    closed_at: None,
                })?;
            }
            for existing in repo.all_panes()? {
                if existing.closed_at.is_none() && !seen.contains(existing.block_id.as_str()) {
                    repo.mark_closed(&existing.block_id, now)?;
                }
            }
        }
        let pending: Vec<WitnessKey> = state.pending.drain().collect();
        for key in pending {
            if let Some(witness) = state.witnesses.get(&key) {
                repo.record_commit(&witness_commit(witness))?;
            }
        }
        let links = pane_links(db)?;
        let unresolved = repo
            .all_commits()?
            .into_iter()
            .filter(|row| row.block_id.is_none())
            .collect::<Vec<_>>();
        for row in unresolved {
            let Some(oid) = Oid::new(&row.sha).ok() else {
                continue;
            };
            let mut witnesses: Vec<CommitWitness> = state
                .witnesses
                .values()
                .filter(|witness| {
                    witness.sha == oid && witness.repo_root.to_string_lossy() == row.repo_root
                })
                .cloned()
                .collect();
            if witnesses.is_empty() {
                witnesses.push(CommitWitness {
                    agent: row.agent.clone(),
                    session_id: row.session_id.clone(),
                    cwd: PathBuf::from(&row.cwd),
                    repo_root: PathBuf::from(&row.repo_root),
                    worktree_path: PathBuf::from(&row.repo_root),
                    sha: oid.clone(),
                    branch: row.branch.clone(),
                    recorded_at: row.recorded_at.max(0) as u64,
                    line_ordinal: row.line_ordinal.max(0) as u64,
                });
            }
            if let Some(attribution) = attribution_for(&oid, &witnesses, &links) {
                repo.resolve_pane(&row.repo_root, &row.sha, &attribution.block_id)?;
            }
        }
        state.fingerprint = Some(fingerprint);
        written = true;
    }
    let pruned = prune_if_due(db, now)?;
    let rows = db.agent_repo().all_commits()?;
    Ok(SyncOutcome {
        written,
        witnesses: state.witnesses.len(),
        attributed: rows.iter().filter(|row| row.block_id.is_some()).count(),
        pruned,
    })
}

/// One-shot sync into the database with default transcript roots.
pub fn sync_default(db: &Database, now: i64) -> Result<SyncOutcome> {
    let roots = HistoryRoots::default_roots();
    let mut state = AgentSyncState::new();
    sync_transcripts(db, &roots, &mut state, None, now)
}

/// Current unix seconds.
pub fn now_secs() -> i64 {
    unix_now()
}

/// Format a unix timestamp for CLI table output.
pub fn time_label(seconds: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(seconds, 0)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default()
}

// Silence an unused-import lint when only one alias is used.
const _: fn(&Oid, &[CommitWitness], &[PaneLink]) -> Option<rex_explorer_core::agent::Attribution> =
    _resolve;

fn observed_panes_from_sessions(sessions: &[PanelSession]) -> Vec<ObservedPane> {
    let mut panes = Vec::new();
    for session in sessions {
        for tab in &session.tabs {
            for block in &tab.blocks {
                let Some(agent) = block
                    .history_agent
                    .as_deref()
                    .map(str::trim)
                    .filter(|agent| !agent.is_empty())
                else {
                    continue;
                };
                let Some(cwd) = block
                    .cwd
                    .as_deref()
                    .map(str::trim)
                    .filter(|cwd| !cwd.is_empty())
                else {
                    continue;
                };
                let Some(location) = locate_worktree(Path::new(cwd)) else {
                    continue;
                };
                let worktree_path = location.root.to_string_lossy().into_owned();
                let repo_root = location.common_dir.to_string_lossy().into_owned();
                panes.push(ObservedPane {
                    block_id: block.block_id.clone(),
                    session_id: block.session_id.clone(),
                    agent: agent.to_string(),
                    cwd: Some(cwd.to_string()),
                    worktree_path,
                    repo_root,
                    status: block.status.clone(),
                });
            }
        }
    }
    panes
}

/// Background writer owned by the panel leader; never runs on the render
/// thread. Errors are logged and swallowed so tracking cannot break the
/// panel.
pub(crate) struct AgentWriter {
    tx: SyncSender<Option<(PathBuf, Vec<PanelSession>)>>,
}

impl AgentWriter {
    pub(crate) fn spawn() -> Self {
        let (tx, rx) = sync_channel::<Option<(PathBuf, Vec<PanelSession>)>>(1);
        let _ = std::thread::Builder::new()
            .name("agent-sync".to_string())
            .spawn(move || {
                let roots = HistoryRoots::default_roots();
                let mut state = AgentSyncState::new();
                while let Ok(Some((data_dir, sessions))) = rx.recv() {
                    let panes = observed_panes_from_sessions(&sessions);
                    let result: Result<()> = (|| {
                        let db_path = data_dir.join("database.sqlite");
                        let mut db = Database::open(&db_path)?;
                        db.migrate()?;
                        let now = now_secs();
                        sync_transcripts(&db, &roots, &mut state, Some(&panes), now)?;
                        Ok(())
                    })();
                    if let Err(error) = result {
                        tracing::warn!("agent transcript writer failed: {error:#}");
                    }
                }
            });
        Self { tx }
    }

    /// Queue the leader's live session snapshot; when the writer is busy the
    /// intermediate snapshot is dropped and the next poll resubmits.
    pub(crate) fn submit(&self, data_dir: &Path, sessions: Vec<PanelSession>) {
        let _ = self.tx.try_send(Some((data_dir.to_path_buf(), sessions)));
    }
}

impl Drop for AgentWriter {
    fn drop(&mut self) {
        let _ = self.tx.try_send(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::scan_transcript_commits_with_budget;

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    fn roots(dir: &Path) -> HistoryRoots {
        HistoryRoots::new(
            dir.join("claude"),
            dir.join("codex"),
            dir.join("omp"),
            dir.join("goose.db"),
            dir.join("grok"),
            dir.join("droid"),
            dir.join("opencode.db"),
            dir.join("cline.db"),
            dir.join("usage.jsonl"),
        )
    }

    fn git_init(path: &Path) {
        std::fs::create_dir_all(path).unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn commit(cwd: &Path, message: &str) -> String {
        let add = std::process::Command::new("git")
            .args([
                "-C",
                &cwd.display().to_string(),
                "commit",
                "--allow-empty",
                "-qm",
                message,
            ])
            .status()
            .unwrap();
        assert!(add.success());
        let out = std::process::Command::new("git")
            .args(["-C", &cwd.display().to_string(), "rev-parse", "HEAD"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn git(cwd: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(["-C", &cwd.display().to_string()])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn scans_claude_omp_and_codex_transcript_fixtures() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let repo = dir.path().join("repo");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        let sha1 = commit(&repo, "first");
        let short = &sha1[..7];
        let cwd = repo.display().to_string();
        let claude = dir.path().join("claude/proj/claude-sess.jsonl");
        write(
            &claude,
            &format!(
                "{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"content\":\"[main {short}] first\\n\"}}]}}}}\n"
            ),
        );
        let omp = dir.path().join("omp/agent/sessions/omp-sess.jsonl");
        write(
            &omp,
            &format!(
                "{{\"type\":\"session\",\"cwd\":\"{cwd}\"}}\n{{\"type\":\"message\",\"message\":{{\"role\":\"toolResult\",\"toolName\":\"bash\",\"content\":[{{\"type\":\"text\",\"text\":\"[main {short}] first\\n\"}}]}}}}\n"
            ),
        );
        let codex = dir.path().join(
            "codex/sessions/rollout-2026-12-24T00-00-00-11111111-2222-3333-4444-555555555555.jsonl",
        );
        write(
            &codex,
            &format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"codex-sess\",\"cwd\":\"{cwd}\"}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"function_call_output\",\"output\":\"[main {short}] first\\n\"}}}}\n"
            ),
        );
        let mut state = TranscriptScanState::default();
        let outcome = scan_transcript_commits(&roots, &mut state);
        assert!(!outcome.more);
        let agents: HashSet<&str> = outcome.commits.iter().map(|c| c.agent.as_str()).collect();
        assert_eq!(agents.len(), 3, "{:?}", outcome.commits);
        for commit in &outcome.commits {
            assert_eq!(commit.cwd.as_deref(), Some(cwd.as_str()));
            assert_eq!(commit.sha, short);
            assert_eq!(commit.branch.as_deref(), Some("main"));
        }
        // A second pass from the stored offsets reads nothing new.
        let again = scan_transcript_commits(&roots, &mut state);
        assert!(again.commits.is_empty());
    }

    #[test]
    fn transcript_without_commit_lines_yields_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let claude = dir.path().join("claude/proj/no-commits.jsonl");
        write(
            &claude,
            "{\"type\":\"user\",\"cwd\":\"/tmp/repo\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"content\":\"nothing committed here\\n\"}]}}\n",
        );
        let mut state = TranscriptScanState::default();
        assert!(
            scan_transcript_commits(&roots, &mut state)
                .commits
                .is_empty()
        );
    }

    #[test]
    fn sync_resolves_pane_once_and_is_stable_across_runs() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let repo = dir.path().join("repo");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        let sha = commit(&repo, "first");
        let short = &sha[..7];
        let cwd = repo.display().to_string();
        let claude = dir.path().join("claude/proj/sess-a.jsonl");
        write(
            &claude,
            &format!(
                "{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"content\":\"[main {short}] first\\n\"}}]}}}}\n"
            ),
        );
        let db_path = dir.path().join("data/database.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let mut db = Database::open(&db_path).unwrap();
        db.migrate().unwrap();
        let location = locate_worktree(&repo).unwrap();
        let observed = vec![ObservedPane {
            block_id: "block-a".to_string(),
            session_id: Some("sess-a".to_string()),
            agent: "claude".to_string(),
            cwd: Some(cwd.clone()),
            worktree_path: location.root.display().to_string(),
            repo_root: location.common_dir.display().to_string(),
            status: Some("working".to_string()),
        }];
        let now = 1_000_000_000i64;
        let mut state = AgentSyncState::new();
        let first = sync_transcripts(&db, &roots, &mut state, Some(&observed), now).unwrap();
        assert!(first.written);
        assert_eq!(first.witnesses, 1);
        assert_eq!(first.attributed, 1);
        let row = db
            .agent_repo()
            .attribution(&observed[0].repo_root, &sha)
            .unwrap()
            .unwrap();
        assert_eq!(row.block_id.as_deref(), Some("block-a"));
        assert_eq!(row.session_id, "sess-a");

        // Same transcript and panes: fingerprint unchanged, no write.
        let again = sync_transcripts(&db, &roots, &mut state, Some(&observed), now + 1).unwrap();
        assert!(!again.written);
        assert_eq!(again.attributed, 1);

        // A pane status change changes the pane fingerprint and rewrites.
        let mut changed = observed.clone();
        changed[0].status = Some("idle".to_string());
        let status_write =
            sync_transcripts(&db, &roots, &mut state, Some(&changed), now + 3).unwrap();
        assert!(status_write.written);

        // A fresh state (new CLI run) is stable: same attribution, no move.
        let mut fresh = AgentSyncState::new();
        let rerun = sync_transcripts(&db, &roots, &mut fresh, Some(&observed), now + 2).unwrap();
        assert!(rerun.written);
        assert_eq!(
            rerun.witnesses, 0,
            "persisted offsets skip already-scanned lines"
        );
        let row = db
            .agent_repo()
            .attribution(&observed[0].repo_root, &sha)
            .unwrap()
            .unwrap();
        assert_eq!(row.block_id.as_deref(), Some("block-a"));
    }

    #[test]
    fn second_incremental_scan_of_same_state_adds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let repo = dir.path().join("repo");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        let sha = commit(&repo, "first");
        let cwd = repo.display().to_string();
        let claude = dir.path().join("claude/proj/sess-a.jsonl");
        write(
            &claude,
            &format!(
                "{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"content\":\"[main {}] first\\n\"}}]}}}}\n",
                &sha[..7]
            ),
        );
        let mut state = AgentSyncState::new();
        assert_eq!(scan_new_witnesses(&mut state, &roots), 1);
        assert_eq!(scan_new_witnesses(&mut state, &roots), 0);
    }

    fn one_line(cwd: &str, short: &str) -> String {
        format!(
            "{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"content\":\"[main {short}] subject\\n\"}}]}}}}\n"
        )
    }

    #[test]
    fn scan_budget_reads_newest_first_and_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let repo = dir.path().join("repo");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        let sha = commit(&repo, "one");
        let short = &sha[..7];
        let cwd = repo.display().to_string();
        let line = one_line(&cwd, short);
        let older = dir.path().join("claude/proj/older.jsonl");
        let newer = dir.path().join("claude/proj/newer.jsonl");
        write(&older, &line);
        write(&newer, &line);
        let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&older)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
        let budget = line.len() + 16;
        let mut state = TranscriptScanState::default();
        let first = scan_transcript_commits_with_budget(&roots, &mut state, budget);
        assert!(first.bytes_read <= budget);
        assert!(first.more);
        assert_eq!(first.commits.len(), 1);
        assert_eq!(
            first.commits[0].transcript.file_name().unwrap(),
            "newer.jsonl"
        );
        let second = scan_transcript_commits_with_budget(&roots, &mut state, line.len() * 2);
        assert!(second.bytes_read <= line.len() * 2);
        assert_eq!(second.commits.len(), 1);
        assert_eq!(
            second.commits[0].transcript.file_name().unwrap(),
            "older.jsonl"
        );
    }

    #[test]
    fn seven_megabyte_transcript_scans_in_bounded_passes() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let repo = dir.path().join("repo");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        let sha = commit(&repo, "one");
        let cwd = repo.display().to_string();
        let path = dir.path().join("claude/proj/big.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        {
            use std::io::Write as _;
            let mut file = std::fs::File::create(&path).unwrap();
            let filler = "x".repeat(180);
            let mut written = 0usize;
            let target = 7 * 1024 * 1024;
            while written < target {
                let line = format!(
                    "{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"content\":\"{filler}\"}}}}\n"
                );
                file.write_all(line.as_bytes()).unwrap();
                written += line.len();
            }
            file.write_all(one_line(&cwd, &sha[..7]).as_bytes())
                .unwrap();
        }
        let mut state = TranscriptScanState::default();
        let started = std::time::Instant::now();
        let first = scan_transcript_commits(&roots, &mut state);
        assert!(first.bytes_read <= crate::history::TRANSCRIPT_SCAN_CAP);
        assert!(first.commits.is_empty());
        assert!(first.more);
        let second = scan_transcript_commits(&roots, &mut state);
        assert_eq!(second.commits.len(), 1);
        assert_eq!(second.commits[0].sha, &sha[..7]);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "7MB scan took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn irrelevant_lines_skip_json_parsing() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let path = dir.path().join("claude/proj/noisy.jsonl");
        let mut body = String::new();
        body.push_str(
            "{\"type\":\"user\",\"cwd\":\"/tmp/repo\",\"message\":{\"content\":\"start\"}}\n",
        );
        for index in 0..500 {
            body.push_str(&format!(
                "{{\"type\":\"user\",\"message\":{{\"content\":\"filler line {index}\"}}}}\n"
            ));
        }
        write(&path, &body);
        let mut state = TranscriptScanState::default();
        let outcome = scan_transcript_commits(&roots, &mut state);
        assert!(outcome.commits.is_empty());
        assert!(
            state.parsed_lines() <= 2,
            "parsed {} lines",
            state.parsed_lines()
        );
    }

    #[test]
    fn transcripts_older_than_ninety_days_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let repo = dir.path().join("repo");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        let sha = commit(&repo, "one");
        let path = dir.path().join("claude/proj/old.jsonl");
        write(&path, &one_line(&repo.display().to_string(), &sha[..7]));
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(100 * 24 * 3600);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let mut state = TranscriptScanState::default();
        assert!(
            scan_transcript_commits(&roots, &mut state)
                .commits
                .is_empty()
        );
    }

    #[test]
    fn chronological_ordinal_beats_reversed_sha_order() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let repo = dir.path().join("repo");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        let sha_a = commit(&repo, "first");
        let sha_b = commit(&repo, "second");
        assert_ne!(sha_a, sha_b);
        // Line order is chronological; pick the larger sha first so SHA
        // ordering would disagree with it.
        let (c1, c2) = if sha_a > sha_b {
            (sha_a, sha_b)
        } else {
            (sha_b, sha_a)
        };
        let cwd = repo.display().to_string();
        let path = dir.path().join("claude/proj/sess-ord.jsonl");
        write(
            &path,
            &format!(
                "{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"content\":\"[main {}] first\\n\"}}]}}}}\n{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"content\":\"[main {}] second\\n\"}}]}}}}\n",
                &c1[..7],
                &c2[..7]
            ),
        );
        let db_path = dir.path().join("data/database.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let mut db = Database::open(&db_path).unwrap();
        db.migrate().unwrap();
        let location = locate_worktree(&repo).unwrap();
        let observed = vec![ObservedPane {
            block_id: "block-ord".to_string(),
            session_id: Some("sess-ord".to_string()),
            agent: "claude".to_string(),
            cwd: Some(cwd.clone()),
            worktree_path: location.root.display().to_string(),
            repo_root: location.common_dir.display().to_string(),
            status: Some("working".to_string()),
        }];
        let mut state = AgentSyncState::new();
        sync_transcripts(&db, &roots, &mut state, Some(&observed), 1_000_000).unwrap();
        let rows = db.agent_repo().commits_for_session("sess-ord").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].sha, c1,
            "chronologically first commit must be earliest"
        );
        assert_eq!(rows[1].sha, c2);
        assert!(rows[0].line_ordinal < rows[1].line_ordinal);
    }

    #[test]
    fn resolve_oid_rejects_branch_named_after_another_short_sha() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        let first = commit(&repo, "first");
        let second = commit(&repo, "second");
        let short_second = &second[..7];
        git(&repo, &["branch", short_second, &first[..12]]);
        let root = locate_worktree(&repo).unwrap().root;
        assert_eq!(resolve_oid(&root, short_second), None);
        assert_eq!(
            resolve_oid(&root, &first[..7]).map(|oid| oid.as_str().to_string()),
            Some(first)
        );
        assert_eq!(
            resolve_oid(&root, &second[..7]).map(|oid| oid.as_str().to_string()),
            None,
            "a branch with the second commit's short name steals rev-parse"
        );
    }
}
