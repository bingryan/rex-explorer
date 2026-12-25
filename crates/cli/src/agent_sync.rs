//! Transcript witness scan, resolution, and SQLite persistence for
//! agent-aware Git. No hook, no repository writes: attribution comes only
//! from transcripts the agents already write outside the repository.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use rex_explorer_core::agent::{
    CommitWitness, PaneLink, attribution_for, attribution_for as _resolve,
};
use rex_explorer_core::git::exec::{GitCommand, TIMEOUT_PROBE, TIMEOUT_QUERY};
use rex_explorer_core::git::repo::{Oid, locate_worktree};
use rex_explorer_storage::{AgentCommit, AgentPane, Database};
use serde::{Deserialize, Serialize};

use crate::history::{
    HistoryRoots, ScanLimits, TranscriptScanState, scan_transcript_commits_with_limits,
};
use crate::panel::PanelSession;

/// `agent_meta` key holding the last prune time (unix seconds).
pub const LAST_PRUNE_KEY: &str = "last_prune";
/// `agent_meta` key holding the persisted transcript cursor state.
pub const SCAN_STATE_KEY: &str = "transcript_scan_state";
/// `agent_meta` key holding the persisted sync fingerprint.
pub const FINGERPRINT_KEY: &str = "agent_sync_fingerprint";
/// Cap for in-memory witnessed commits, mirroring the DB cap.
pub const MAX_MEMORY_WITNESSES: usize = 5000;
/// Minimum seconds between prunes.
pub const PRUNE_INTERVAL_SECS: i64 = 3600;
/// `agent_meta` key prefix for the per-repository reconciliation marker.
const RECONCILE_HEAD_KEY_PREFIX: &str = "reconcile_head:";
/// `agent_meta` key prefix for resumable per-repository reconciliation state.
const RECONCILE_PROGRESS_KEY_PREFIX: &str = "reconcile_progress:";
/// Cap on reachable commits inspected per repository reconciliation.
const RECONCILE_MAX_REACHABLE: usize = 5000;
/// Cap on one `git log -p` batch fed to `git patch-id`.
const RECONCILE_MAX_LOG_BYTES: usize = 4 * 1024 * 1024;
/// Maximum reachable shas per `git log --no-walk` batch.
const RECONCILE_BATCH_SIZE: usize = 32;
/// Maximum witnessed shas per `git log --no-walk` batch.
const RECONCILE_WITNESS_BATCH_SIZE: usize = 128;
/// Wall-clock budget for one reconciliation pass.
const RECONCILE_DEADLINE: Duration = Duration::from_secs(5);
/// Minimum slice of the pass budget reserved for one repository.
const RECONCILE_MIN_SLICE: Duration = Duration::from_secs(1);
/// Minimum time allowed for one reachable batch when the pass budget permits.
const RECONCILE_MIN_BATCH: Duration = Duration::from_secs(2);

#[cfg(test)]
thread_local! {
    static PATCH_ID_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn note_patch_id_call() {
    #[cfg(test)]
    PATCH_ID_CALLS.with(|calls| calls.set(calls.get() + 1));
}

#[cfg(test)]
fn patch_id_call_count() -> usize {
    PATCH_ID_CALLS.with(|calls| calls.get())
}

#[cfg(test)]
fn reset_patch_id_call_count() {
    PATCH_ID_CALLS.with(|calls| calls.set(0));
}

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

/// Outcome of one sync call (possibly several internal scan passes bounded
/// by the CLI deadline/pass cap).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncOutcome {
    /// The DB was written (fingerprint changed or attribution filled rows).
    pub written: bool,
    /// Commit witnesses discovered in this call (not accumulated rows).
    pub witnesses: usize,
    pub attributed: usize,
    /// Patch-id alias rows inserted in this call.
    pub aliased: usize,
    pub pruned: bool,
    /// The scanner still has unread transcript work after this call.
    pub remaining: bool,
    /// Bytes read from transcript files during this call.
    pub scanned_bytes: usize,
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

struct ScanStep {
    added: usize,
    more: bool,
    bytes_read: usize,
}

fn scan_new_witnesses(
    state: &mut AgentSyncState,
    roots: &HistoryRoots,
    limits: ScanLimits,
) -> ScanStep {
    let outcome = scan_transcript_commits_with_limits(roots, &mut state.scan, limits);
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
    ScanStep {
        added,
        more: outcome.more,
        bytes_read: outcome.bytes_read,
    }
}

fn hash_feed(hash: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    *hash ^= 0xff;
    *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CommitFp {
    repo_root: String,
    sha: String,
    agent: String,
    session_id: String,
    cwd: String,
    branch: Option<String>,
    recorded_at: i64,
    line_ordinal: i64,
}

impl CommitFp {
    fn from_row(row: &AgentCommit) -> Self {
        Self {
            repo_root: row.repo_root.clone(),
            sha: row.sha.clone(),
            agent: row.agent.clone(),
            session_id: row.session_id.clone(),
            cwd: row.cwd.clone(),
            branch: row.branch.clone(),
            recorded_at: row.recorded_at,
            line_ordinal: row.line_ordinal,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PaneFp {
    block_id: String,
    session_id: Option<String>,
    agent: String,
    cwd: Option<String>,
    worktree_path: String,
    repo_root: String,
    status: Option<String>,
    closed: bool,
}

impl PaneFp {
    fn from_pane(pane: &AgentPane, closed: bool) -> Self {
        Self {
            block_id: pane.block_id.clone(),
            session_id: pane.session_id.clone(),
            agent: pane.agent.clone(),
            cwd: pane.cwd.clone(),
            worktree_path: pane.worktree_path.clone(),
            repo_root: pane.repo_root.clone(),
            status: pane.status.clone(),
            closed,
        }
    }
}

fn compute_fingerprint(commits: &[CommitFp], panes: &[PaneFp], panel: bool) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    hash_feed(&mut hash, if panel { b"panel" } else { b"cli" });
    for commit in commits {
        hash_feed(&mut hash, commit.repo_root.as_bytes());
        hash_feed(&mut hash, commit.sha.as_bytes());
        hash_feed(&mut hash, commit.agent.as_bytes());
        hash_feed(&mut hash, commit.session_id.as_bytes());
        hash_feed(&mut hash, commit.cwd.as_bytes());
        hash_feed(&mut hash, commit.branch.as_deref().unwrap_or("").as_bytes());
        hash_feed(&mut hash, &commit.recorded_at.to_le_bytes());
        hash_feed(&mut hash, &commit.line_ordinal.to_le_bytes());
    }
    for pane in panes {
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
        hash_feed(&mut hash, if pane.closed { b"closed" } else { b"live" });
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
        alias_of: None,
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

fn head_oid_at(root: &Path) -> Option<Oid> {
    let out = GitCommand::read(root, ["rev-parse", "--verify", "--quiet", "HEAD"])
        .timeout(TIMEOUT_PROBE)
        .run()
        .ok()?;
    if out.truncated {
        return None;
    }
    Oid::new(String::from_utf8_lossy(&out.stdout).trim()).ok()
}

/// Reachable commits from HEAD, newest first, capped so reconciliation stays
/// bounded.
fn reachable_commits(root: &Path) -> Option<Vec<String>> {
    let out = GitCommand::read(root, ["rev-list", "--max-count=5001", "HEAD"])
        .timeout(TIMEOUT_QUERY)
        .max_stdout(RECONCILE_MAX_LOG_BYTES)
        .run()
        .ok()?;
    if out.truncated {
        return None;
    }
    let mut reachable = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let oid = Oid::new(line).ok()?;
        if reachable.len() >= RECONCILE_MAX_REACHABLE {
            return None;
        }
        reachable.push(oid.as_str().to_string());
    }
    Some(reachable)
}

fn parse_patch_ids(stdout: &[u8]) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for line in String::from_utf8_lossy(stdout).lines() {
        let mut fields = line.split_whitespace();
        let (Some(patch_id), Some(sha)) = (fields.next(), fields.next()) else {
            continue;
        };
        if patch_id.len() != 40
            || !patch_id.bytes().all(|byte| byte.is_ascii_hexdigit())
            || patch_id.bytes().all(|byte| byte == b'0')
        {
            continue;
        }
        let Ok(oid) = Oid::new(sha) else {
            continue;
        };
        map.entry(patch_id.to_ascii_lowercase())
            .or_default()
            .push(oid.as_str().to_string());
    }
    map
}

enum PatchLogResult {
    Ids(HashMap<String, Vec<String>>),
    Truncated,
    Failed,
}

/// `git log --no-merges -p` for `extra` piped into `git patch-id --stable`.
fn patch_ids_for_log(root: &Path, extra: &[String]) -> PatchLogResult {
    let out = match GitCommand::read(root, ["log", "--no-merges", "-p", "--format=commit %H"])
        .args(extra.iter().map(String::as_str))
        .timeout(TIMEOUT_QUERY)
        .max_stdout(RECONCILE_MAX_LOG_BYTES)
        .run()
    {
        Ok(out) => out,
        Err(_) => return PatchLogResult::Failed,
    };
    if out.truncated {
        return PatchLogResult::Truncated;
    }
    note_patch_id_call();
    let patch = match GitCommand::read(root, ["patch-id", "--stable"])
        .stdin(out.stdout)
        .timeout(TIMEOUT_QUERY)
        .max_stdout(RECONCILE_MAX_LOG_BYTES)
        .run()
    {
        Ok(patch) => patch,
        Err(_) => return PatchLogResult::Failed,
    };
    if patch.truncated {
        return PatchLogResult::Truncated;
    }
    PatchLogResult::Ids(parse_patch_ids(&patch.stdout))
}

struct CollectedPatchIds {
    ids: HashMap<String, Vec<String>>,
    complete: bool,
    processed: HashSet<String>,
    calls: usize,
}

fn push_split(queue: &mut VecDeque<Vec<String>>, chunk: Vec<String>) {
    let mid = chunk.len() / 2;
    queue.push_front(chunk[mid..].to_vec());
    queue.push_front(chunk[..mid].to_vec());
}

/// Walk `shas` through `--no-walk` log batches, halving any batch whose log
/// output exceeds the cap. A single commit over the cap is skipped; a command
/// failure for a single reachable commit leaves the map incomplete.
fn collect_patch_ids(
    root: &Path,
    shas: &[String],
    deadline: Instant,
    strict_failures: bool,
    batch_size: usize,
    max_calls: Option<usize>,
) -> CollectedPatchIds {
    let mut queue: VecDeque<Vec<String>> = shas
        .chunks(batch_size)
        .map(|chunk| chunk.to_vec())
        .collect();
    let mut ids: HashMap<String, Vec<String>> = HashMap::new();
    let mut processed: HashSet<String> = HashSet::new();
    let mut calls = 0usize;
    while let Some(chunk) = queue.pop_front() {
        if Instant::now() >= deadline || max_calls.is_some_and(|limit| calls >= limit) {
            return CollectedPatchIds {
                ids,
                complete: false,
                processed,
                calls,
            };
        }
        calls += 1;
        let mut extra = Vec::with_capacity(chunk.len() + 1);
        extra.push("--no-walk".to_string());
        extra.extend(chunk.iter().cloned());
        match patch_ids_for_log(root, &extra) {
            PatchLogResult::Ids(part) => {
                processed.extend(chunk.iter().cloned());
                for (patch_id, shas) in part {
                    ids.entry(patch_id).or_default().extend(shas);
                }
            }
            PatchLogResult::Truncated if chunk.len() > 1 => push_split(&mut queue, chunk),
            PatchLogResult::Failed if strict_failures => {
                return CollectedPatchIds {
                    ids,
                    complete: false,
                    processed,
                    calls,
                };
            }
            PatchLogResult::Failed if chunk.len() > 1 => push_split(&mut queue, chunk),
            PatchLogResult::Truncated | PatchLogResult::Failed => {
                processed.extend(chunk.iter().cloned());
            }
        }
    }
    CollectedPatchIds {
        ids,
        complete: Instant::now() < deadline,
        processed,
        calls,
    }
}

/// Resolve every stored row that has no `block_id` yet against known panes.
fn resolve_unattributed(db: &Database, state: &AgentSyncState, links: &[PaneLink]) -> Result<bool> {
    let repo = db.agent_repo();
    let unresolved = repo
        .all_commits()?
        .into_iter()
        .filter(|row| row.block_id.is_none())
        .collect::<Vec<_>>();
    let mut resolved_any = false;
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
            let cwd = Path::new(&row.cwd);
            let worktree_path = locate_worktree(cwd)
                .map(|location| location.root)
                .unwrap_or_else(|| PathBuf::from(&row.cwd));
            witnesses.push(CommitWitness {
                agent: row.agent.clone(),
                session_id: row.session_id.clone(),
                cwd: PathBuf::from(&row.cwd),
                repo_root: PathBuf::from(&row.repo_root),
                worktree_path,
                sha: oid.clone(),
                branch: row.branch.clone(),
                recorded_at: row.recorded_at.max(0) as u64,
                line_ordinal: row.line_ordinal.max(0) as u64,
            });
        }
        if let Some(attribution) = attribution_for(&oid, &witnesses, links)
            && repo.resolve_pane(&row.repo_root, &row.sha, &attribution.block_id)?
        {
            resolved_any = true;
        }
    }
    Ok(resolved_any)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ReconcileProgress {
    head: String,
    next_index: usize,
    matched: BTreeMap<String, Vec<String>>,
    /// Witnessed sha -> patch-id (or empty when no patch-id was available).
    #[serde(default)]
    witness_by_sha: BTreeMap<String, String>,
}

impl ReconcileProgress {
    fn new(head: &Oid) -> Self {
        Self {
            head: head.as_str().to_string(),
            next_index: 0,
            matched: BTreeMap::new(),
            witness_by_sha: BTreeMap::new(),
        }
    }
}

struct ReconcilePlan {
    repo_root: String,
    head: Oid,
    marker_key: String,
    progress_key: String,
    reachable: Vec<String>,
    unmatched: Vec<AgentCommit>,
}

fn reconcile_aliases_with_budget(
    db: &Database,
    deadline: Instant,
    min_slice: Duration,
    max_batches: Option<usize>,
    max_patch_calls: Option<usize>,
) -> Result<usize> {
    if Instant::now() >= deadline {
        return Ok(0);
    }
    let repo = db.agent_repo();
    let rows = repo.all_commits()?;
    if rows.is_empty() {
        return Ok(0);
    }
    let mut by_repo: BTreeMap<String, Vec<AgentCommit>> = BTreeMap::new();
    for row in rows {
        if row.alias_of.is_none() {
            by_repo.entry(row.repo_root.clone()).or_default().push(row);
        }
    }
    let mut plans: Vec<ReconcilePlan> = Vec::new();
    for (repo_root, source_rows) in by_repo {
        let root = Path::new(&repo_root);
        let Some(head) = head_oid_at(root) else {
            continue;
        };
        let marker_key = format!("{RECONCILE_HEAD_KEY_PREFIX}{repo_root}");
        if repo.meta_get(&marker_key)?.as_deref() == Some(head.as_str()) {
            continue;
        }
        let progress_key = format!("{RECONCILE_PROGRESS_KEY_PREFIX}{repo_root}");
        let Some(reachable) = reachable_commits(root) else {
            continue;
        };
        let reachable_set: HashSet<&str> = reachable.iter().map(String::as_str).collect();
        let unmatched: Vec<AgentCommit> = source_rows
            .into_iter()
            .filter(|row| !reachable_set.contains(row.sha.as_str()) && Oid::new(&row.sha).is_ok())
            .collect();
        if unmatched.is_empty() {
            repo.meta_delete(&progress_key)?;
            repo.meta_set(&marker_key, head.as_str())?;
            continue;
        }
        plans.push(ReconcilePlan {
            repo_root,
            head,
            marker_key,
            progress_key,
            reachable,
            unmatched,
        });
    }
    plans.sort_by(|left, right| {
        left.unmatched
            .len()
            .cmp(&right.unmatched.len())
            .then_with(|| left.repo_root.cmp(&right.repo_root))
    });
    let total_repos = plans.len();
    let mut aliased = 0usize;
    for (index, plan) in plans.iter().enumerate() {
        let remaining_repos = total_repos - index;
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        let slice = (remaining / remaining_repos as u32).max(min_slice);
        let repo_deadline = now + slice;
        let root = Path::new(&plan.repo_root);
        let mut source_by_sha: HashMap<&str, &AgentCommit> = HashMap::new();
        for row in &plan.unmatched {
            source_by_sha.insert(row.sha.as_str(), row);
        }
        let mut witness_shas: Vec<String> =
            source_by_sha.keys().map(|sha| (*sha).to_string()).collect();
        witness_shas.sort();

        let mut progress = match repo.meta_get(&plan.progress_key)? {
            Some(raw) => match serde_json::from_str::<ReconcileProgress>(&raw) {
                Ok(saved) if saved.head == plan.head.as_str() => saved,
                _ => {
                    repo.meta_delete(&plan.progress_key)?;
                    ReconcileProgress::new(&plan.head)
                }
            },
            None => ReconcileProgress::new(&plan.head),
        };
        if progress.next_index > 0 || !progress.matched.is_empty() {
            let witness_changed = witness_shas
                .iter()
                .any(|sha| !progress.witness_by_sha.contains_key(sha));
            if witness_changed {
                repo.meta_delete(&plan.progress_key)?;
                progress = ReconcileProgress::new(&plan.head);
            }
        }

        let missing_witnesses: Vec<String> = witness_shas
            .iter()
            .filter(|sha| !progress.witness_by_sha.contains_key(*sha))
            .cloned()
            .collect();
        if !missing_witnesses.is_empty() {
            let collected = collect_patch_ids(
                root,
                &missing_witnesses,
                repo_deadline,
                false,
                RECONCILE_WITNESS_BATCH_SIZE,
                None,
            );
            let mut patch_by_sha: HashMap<String, String> = HashMap::new();
            for (patch_id, shas) in &collected.ids {
                for sha in shas {
                    patch_by_sha.insert(sha.clone(), patch_id.clone());
                }
            }
            let mut changed = false;
            for sha in collected.processed {
                let patch_id = patch_by_sha.get(&sha).cloned().unwrap_or_default();
                if progress.witness_by_sha.insert(sha, patch_id).is_none() {
                    changed = true;
                }
            }
            if changed {
                let raw = serde_json::to_string(&progress)?;
                repo.meta_set(&plan.progress_key, &raw)?;
            }
            if !collected.complete {
                continue;
            }
        }

        let mut patch_witness_shas: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for sha in &witness_shas {
            if let Some(patch_id) = progress.witness_by_sha.get(sha)
                && !patch_id.is_empty()
            {
                patch_witness_shas
                    .entry(patch_id.clone())
                    .or_default()
                    .push(sha.clone());
            }
        }
        let witness_by_patch: BTreeMap<String, String> = patch_witness_shas
            .into_iter()
            .filter(|(_, shas)| shas.len() == 1)
            .map(|(patch_id, shas)| (patch_id, shas[0].clone()))
            .collect();
        let target_map: BTreeMap<String, Vec<String>> = witness_by_patch
            .keys()
            .map(|patch_id| (patch_id.clone(), Vec::new()))
            .collect();
        if target_map.is_empty() {
            repo.meta_delete(&plan.progress_key)?;
            repo.meta_set(&plan.marker_key, plan.head.as_str())?;
            continue;
        }
        let targets_changed = progress.matched.len() != target_map.len()
            || progress
                .matched
                .keys()
                .any(|patch_id| !target_map.contains_key(patch_id))
            || progress.next_index > plan.reachable.len();
        if targets_changed {
            progress.matched = target_map;
            progress.next_index = 0;
        }
        let raw = serde_json::to_string(&progress)?;
        repo.meta_set(&plan.progress_key, &raw)?;

        let mut batches = 0usize;
        let mut patch_calls = 0usize;
        let mut incomplete = false;
        while progress.next_index < plan.reachable.len() {
            if Instant::now() >= repo_deadline
                || max_batches.is_some_and(|limit| batches >= limit)
                || max_patch_calls.is_some_and(|limit| patch_calls >= limit)
            {
                incomplete = true;
                break;
            }
            let start = progress.next_index;
            let end = (start + RECONCILE_BATCH_SIZE).min(plan.reachable.len());
            let batch_floor = (Instant::now() + RECONCILE_MIN_BATCH).min(deadline);
            let batch_deadline = repo_deadline.max(batch_floor);
            let batch_call_limit = max_patch_calls.map(|limit| limit.saturating_sub(patch_calls));
            let collected = collect_patch_ids(
                root,
                &plan.reachable[start..end],
                batch_deadline,
                true,
                RECONCILE_BATCH_SIZE,
                batch_call_limit,
            );
            patch_calls += collected.calls;
            let mut next = start;
            for sha in &plan.reachable[start..end] {
                if collected.processed.contains(sha) {
                    next += 1;
                } else {
                    break;
                }
            }
            let prefix: HashSet<&str> = plan.reachable[start..next]
                .iter()
                .map(String::as_str)
                .collect();
            let mut changed = false;
            for (patch_id, shas) in collected.ids {
                if let Some(entry) = progress.matched.get_mut(&patch_id) {
                    let retained: Vec<String> = shas
                        .into_iter()
                        .filter(|sha| prefix.contains(sha.as_str()))
                        .collect();
                    if !retained.is_empty() {
                        entry.extend(retained);
                        changed = true;
                    }
                }
            }
            if next > progress.next_index {
                progress.next_index = next;
                changed = true;
            }
            if changed {
                let raw = serde_json::to_string(&progress)?;
                repo.meta_set(&plan.progress_key, &raw)?;
            }
            if !collected.complete || next < end {
                incomplete = true;
                break;
            }
            batches += 1;
        }
        if incomplete {
            continue;
        }
        for (patch_id, reach_shas) in &progress.matched {
            if reach_shas.len() != 1 {
                continue;
            }
            let Some(witness_sha) = witness_by_patch.get(patch_id) else {
                continue;
            };
            let Some(source) = source_by_sha.get(witness_sha.as_str()) else {
                continue;
            };
            let alias = AgentCommit {
                repo_root: source.repo_root.clone(),
                sha: reach_shas[0].clone(),
                agent: source.agent.clone(),
                session_id: source.session_id.clone(),
                block_id: None,
                cwd: source.cwd.clone(),
                branch: source.branch.clone(),
                recorded_at: source.recorded_at,
                line_ordinal: source.line_ordinal,
                alias_of: Some(source.sha.clone()),
            };
            if repo.record_alias(&alias)? {
                aliased += 1;
            }
        }
        repo.meta_delete(&plan.progress_key)?;
        repo.meta_set(&plan.marker_key, plan.head.as_str())?;
    }
    Ok(aliased)
}

fn reconcile_aliases_with_deadline(db: &Database, deadline: Instant) -> Result<usize> {
    reconcile_aliases_with_budget(db, deadline, RECONCILE_MIN_SLICE, None, None)
}

fn reconcile_aliases(db: &Database) -> Result<usize> {
    reconcile_aliases_with_deadline(db, Instant::now() + RECONCILE_DEADLINE)
}

/// Scan transcripts (one bounded scan pass), record observed panes, insert
/// new witnesses, resolve unattributed rows against known panes, and prune
/// hourly. Writes when the persisted witness/pane fingerprint changed or
/// resolution filled at least one row.
pub fn sync_transcripts(
    db: &Database,
    roots: &HistoryRoots,
    state: &mut AgentSyncState,
    panes: Option<&[ObservedPane]>,
    now: i64,
) -> Result<SyncOutcome> {
    sync_transcripts_with_limits(
        db,
        roots,
        state,
        panes,
        now,
        ScanLimits::bytes(crate::history::SCAN_BUDGET_BYTES),
    )
}

#[cfg(test)]
fn sync_transcripts_with_budget(
    db: &Database,
    roots: &HistoryRoots,
    state: &mut AgentSyncState,
    panes: Option<&[ObservedPane]>,
    now: i64,
    budget_bytes: usize,
) -> Result<SyncOutcome> {
    sync_transcripts_with_limits(
        db,
        roots,
        state,
        panes,
        now,
        ScanLimits::bytes(budget_bytes),
    )
}

fn sync_transcripts_with_limits(
    db: &Database,
    roots: &HistoryRoots,
    state: &mut AgentSyncState,
    panes: Option<&[ObservedPane]>,
    now: i64,
    limits: ScanLimits,
) -> Result<SyncOutcome> {
    let repo = db.agent_repo();
    if state.scan.is_empty()
        && let Some(raw) = repo.meta_get(SCAN_STATE_KEY)?
        && let Some(restored) = TranscriptScanState::from_json(&raw)
    {
        state.scan = restored;
        state.saved_scan = Some(raw);
    }
    if state.fingerprint.is_none()
        && let Some(raw) = repo.meta_get(FINGERPRINT_KEY)?
        && let Ok(saved) = raw.parse::<u64>()
    {
        state.fingerprint = Some(saved);
    }
    let scan_before = state.scan.to_json();
    let step = scan_new_witnesses(state, roots, limits);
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
    let pruned = prune_if_due(db, now)?;
    let db_rows = repo.all_commits()?;
    let db_panes = repo.all_panes()?;
    let mut commit_map: HashMap<(String, String), CommitFp> = db_rows
        .iter()
        .map(|row| {
            (
                (row.repo_root.clone(), row.sha.clone()),
                CommitFp::from_row(row),
            )
        })
        .collect();
    for key in &state.pending {
        if let Some(witness) = state.witnesses.get(key) {
            let row = witness_commit(witness);
            commit_map.insert(
                (row.repo_root.clone(), row.sha.clone()),
                CommitFp::from_row(&row),
            );
        }
    }
    let mut commit_fps: Vec<CommitFp> = commit_map.into_values().collect();
    commit_fps.sort();
    let mut pane_fps: Vec<PaneFp> = match panes_ref {
        Some(observed) => {
            let observed_ids: HashSet<&str> =
                observed.iter().map(|pane| pane.block_id.as_str()).collect();
            let mut fps: Vec<PaneFp> = observed
                .iter()
                .map(|pane| PaneFp {
                    block_id: pane.block_id.clone(),
                    session_id: pane.session_id.clone(),
                    agent: pane.agent.clone(),
                    cwd: pane.cwd.clone(),
                    worktree_path: pane.worktree_path.clone(),
                    repo_root: pane.repo_root.clone(),
                    status: pane.status.clone(),
                    closed: false,
                })
                .collect();
            for existing in &db_panes {
                if !observed_ids.contains(existing.block_id.as_str()) {
                    fps.push(PaneFp::from_pane(existing, true));
                }
            }
            fps
        }
        None => db_panes
            .iter()
            .map(|pane| PaneFp::from_pane(pane, pane.closed_at.is_some()))
            .collect(),
    };
    pane_fps.sort();
    let fingerprint = compute_fingerprint(&commit_fps, &pane_fps, panes_ref.is_some());
    let mut written = false;
    if state.fingerprint != Some(fingerprint) {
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
            for existing in &db_panes {
                if existing.closed_at.is_none() && !seen.contains(existing.block_id.as_str()) {
                    repo.mark_closed(&existing.block_id, now)?;
                }
            }
        }
        let mut pending: Vec<CommitWitness> = state
            .pending
            .drain()
            .filter_map(|key| state.witnesses.get(&key).cloned())
            .collect();
        pending.sort_by(|left, right| {
            (
                left.recorded_at,
                left.line_ordinal,
                left.agent.as_str(),
                left.session_id.as_str(),
            )
                .cmp(&(
                    right.recorded_at,
                    right.line_ordinal,
                    right.agent.as_str(),
                    right.session_id.as_str(),
                ))
        });
        for witness in &pending {
            repo.record_commit(&witness_commit(witness))?;
        }
        state.fingerprint = Some(fingerprint);
        repo.meta_set(FINGERPRINT_KEY, &fingerprint.to_string())?;
        written = true;
    } else {
        state.pending.clear();
    }
    let links = pane_links(db)?;
    let mut resolved_any = resolve_unattributed(db, state, &links)?;
    let aliased = reconcile_aliases(db)?;
    if aliased > 0 && resolve_unattributed(db, state, &links)? {
        resolved_any = true;
    }
    if resolved_any || aliased > 0 {
        written = true;
        if aliased > 0 {
            let mut current: Vec<CommitFp> = db
                .agent_repo()
                .all_commits()?
                .iter()
                .map(CommitFp::from_row)
                .collect();
            current.sort();
            let current_fingerprint = compute_fingerprint(&current, &pane_fps, panes_ref.is_some());
            state.fingerprint = Some(current_fingerprint);
            repo.meta_set(FINGERPRINT_KEY, &current_fingerprint.to_string())?;
        } else {
            state.fingerprint = Some(fingerprint);
            repo.meta_set(FINGERPRINT_KEY, &fingerprint.to_string())?;
        }
    }
    let rows = db.agent_repo().all_commits()?;
    Ok(SyncOutcome {
        written,
        witnesses: step.added,
        attributed: rows.iter().filter(|row| row.block_id.is_some()).count(),
        aliased,
        pruned,
        remaining: step.more,
        scanned_bytes: step.bytes_read,
    })
}

/// Keep calling bounded sync passes until the scan reports no more work,
/// bounded by a wall-clock deadline and a pass cap.
pub fn sync_until_done(
    db: &Database,
    roots: &HistoryRoots,
    state: &mut AgentSyncState,
    now: i64,
    max_duration: std::time::Duration,
    max_passes: usize,
) -> Result<SyncOutcome> {
    sync_until_done_with_budget(
        db,
        roots,
        state,
        now,
        max_duration,
        max_passes,
        crate::history::SCAN_BUDGET_BYTES,
    )
}

fn sync_until_done_with_budget(
    db: &Database,
    roots: &HistoryRoots,
    state: &mut AgentSyncState,
    now: i64,
    max_duration: std::time::Duration,
    max_passes: usize,
    budget_bytes: usize,
) -> Result<SyncOutcome> {
    let deadline = std::time::Instant::now()
        .checked_add(max_duration)
        .unwrap_or_else(std::time::Instant::now);
    let mut total = SyncOutcome::default();
    let mut passes = 0usize;
    let mut used_bytes = 0usize;
    loop {
        let remaining_budget = budget_bytes.saturating_sub(used_bytes);
        let outcome = sync_transcripts_with_limits(
            db,
            roots,
            state,
            None,
            now,
            ScanLimits {
                max_bytes: remaining_budget,
                deadline: Some(deadline),
            },
        )?;
        used_bytes = used_bytes.saturating_add(outcome.scanned_bytes);
        total.written |= outcome.written;
        total.witnesses += outcome.witnesses;
        total.attributed = outcome.attributed;
        total.aliased += outcome.aliased;
        total.pruned |= outcome.pruned;
        total.remaining = outcome.remaining;
        total.scanned_bytes = used_bytes;
        passes += 1;
        if !outcome.remaining
            || used_bytes >= budget_bytes
            || passes >= max_passes
            || std::time::Instant::now() >= deadline
        {
            break;
        }
    }
    Ok(total)
}

/// Wall-clock budget for `agent sync --until-done`.
pub const UNTIL_DONE_BUDGET: std::time::Duration = std::time::Duration::from_secs(300);

/// Loop whole `agent sync` calls until caught up, bounded by a 5 minute
/// outer wall-clock budget. Each call keeps its own 10 s / 256 MiB limits.
pub fn sync_until_caught_up(db: &Database, now: i64) -> Result<SyncOutcome> {
    let roots = HistoryRoots::default_roots();
    let mut state = AgentSyncState::new();
    sync_outer(
        db,
        &roots,
        &mut state,
        now,
        UNTIL_DONE_BUDGET,
        64,
        std::time::Duration::from_secs(10),
        64,
        crate::history::SCAN_BUDGET_BYTES,
    )
}

#[allow(clippy::too_many_arguments)]
fn sync_outer(
    db: &Database,
    roots: &HistoryRoots,
    state: &mut AgentSyncState,
    now: i64,
    outer_budget: std::time::Duration,
    max_calls: usize,
    call_duration: std::time::Duration,
    call_passes: usize,
    call_budget: usize,
) -> Result<SyncOutcome> {
    let started = std::time::Instant::now();
    let mut total = SyncOutcome::default();
    let mut calls = 0usize;
    loop {
        let remaining_outer = outer_budget.saturating_sub(started.elapsed());
        let call_deadline = call_duration.min(remaining_outer);
        let call = sync_until_done_with_budget(
            db,
            roots,
            state,
            now,
            call_deadline,
            call_passes,
            call_budget,
        )?;
        total.written |= call.written;
        total.witnesses += call.witnesses;
        total.attributed = call.attributed;
        total.aliased += call.aliased;
        total.pruned |= call.pruned;
        total.remaining = call.remaining;
        total.scanned_bytes += call.scanned_bytes;
        calls += 1;
        if !call.remaining || calls >= max_calls || started.elapsed() >= outer_budget {
            break;
        }
    }
    Ok(total)
}

/// One-shot sync into the database with default transcript roots, looping
/// bounded passes until caught up or the 10 s / 64-pass limit.
pub fn sync_default(db: &Database, now: i64) -> Result<SyncOutcome> {
    let roots = HistoryRoots::default_roots();
    let mut state = AgentSyncState::new();
    sync_until_done(
        db,
        &roots,
        &mut state,
        now,
        std::time::Duration::from_secs(10),
        64,
    )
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
    use crate::history::{scan_transcript_commits, scan_transcript_commits_with_budget};
    use crate::icons::WindowLogo;
    use crate::panel::{PanelBlock, PanelSession, PanelTab};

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

    fn open_test_db(dir: &Path) -> Database {
        let db_path = dir.join("data/database.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let mut db = Database::open(&db_path).unwrap();
        db.migrate().unwrap();
        db
    }

    fn observed_pane_for(block_id: &str, session_id: &str, repo: &Path) -> ObservedPane {
        let location = locate_worktree(repo).unwrap();
        ObservedPane {
            block_id: block_id.to_string(),
            session_id: Some(session_id.to_string()),
            agent: "claude".to_string(),
            cwd: Some(repo.display().to_string()),
            worktree_path: location.root.display().to_string(),
            repo_root: location.common_dir.display().to_string(),
            status: Some("working".to_string()),
        }
    }

    fn write_claude_witness(dir: &Path, name: &str, cwd: &str, sha: &str) {
        let short = &sha[..7];
        let path = dir.join("claude/proj").join(name);
        write(
            &path,
            &format!(
                "{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"content\":\"[main {short}] first\\n\"}}]}}}}\n"
            ),
        );
    }

    fn test_repo(dir: &Path) -> (PathBuf, String) {
        let repo = dir.join("repo");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        let sha = commit(&repo, "first");
        (repo, sha)
    }

    /// Seed a stored pane and an unattributed row whose fingerprint matches
    /// the persisted one, as left behind by a prior quiet sync.
    fn seed_attributable_row(dir: &Path) -> (Database, String, String, i64) {
        let (repo, sha) = test_repo(dir);
        let location = locate_worktree(&repo).unwrap();
        let now = 1_700_000_000i64;
        let cwd = repo.display().to_string();
        let repo_root = location.common_dir.display().to_string();
        let pane = AgentPane {
            block_id: "block-a".to_string(),
            session_id: Some("sess-a".to_string()),
            agent: "claude".to_string(),
            cwd: Some(cwd.clone()),
            worktree_path: location.root.display().to_string(),
            repo_root: repo_root.clone(),
            status: Some("working".to_string()),
            first_seen: now,
            last_seen: now,
            closed_at: None,
        };
        let row = AgentCommit {
            repo_root: repo_root.clone(),
            sha: sha.clone(),
            agent: "claude".to_string(),
            session_id: "sess-a".to_string(),
            block_id: None,
            cwd,
            branch: Some("main".to_string()),
            recorded_at: now,
            line_ordinal: 0,
            alias_of: None,
        };
        let db = open_test_db(dir);
        db.agent_repo().upsert_pane(&pane).unwrap();
        db.agent_repo().record_commit(&row).unwrap();
        let fingerprint = compute_fingerprint(
            &[CommitFp::from_row(&row)],
            &[PaneFp::from_pane(&pane, false)],
            false,
        );
        db.agent_repo()
            .meta_set(FINGERPRINT_KEY, &fingerprint.to_string())
            .unwrap();
        (db, repo_root, sha, now)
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
        let rerun = sync_transcripts(&db, &roots, &mut fresh, Some(&changed), now + 2).unwrap();
        assert!(
            !rerun.written,
            "persisted fingerprint skips an unchanged rerun"
        );
        assert!(!rerun.remaining);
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
    fn repeated_syncs_keep_the_first_witness_without_flipping() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let (repo, sha) = test_repo(dir.path());
        let cwd = repo.display().to_string();
        let location = locate_worktree(&repo).unwrap();
        let repo_root = location.common_dir.display().to_string();
        let db = open_test_db(dir.path());
        let now = 1_700_000_000i64;

        write_claude_witness(dir.path(), "sess-a.jsonl", &cwd, &sha);
        let mut first_state = AgentSyncState::new();
        let first = sync_transcripts(&db, &roots, &mut first_state, None, now).unwrap();
        assert!(first.written);
        assert_eq!(first.witnesses, 1);
        let first_row = db
            .agent_repo()
            .attribution(&repo_root, &sha)
            .unwrap()
            .unwrap();
        assert_eq!(first_row.session_id, "sess-a");

        // A second session later witnesses the same commit; the stored row
        // must stay with the first witness instead of flipping.
        write_claude_witness(dir.path(), "sess-b.jsonl", &cwd, &sha);
        let mut second_state = AgentSyncState::new();
        let second = sync_transcripts(&db, &roots, &mut second_state, None, now + 10).unwrap();
        assert!(second.written);
        assert_eq!(second.witnesses, 1);
        let second_row = db
            .agent_repo()
            .attribution(&repo_root, &sha)
            .unwrap()
            .unwrap();
        assert_eq!(second_row, first_row);
    }

    #[test]
    fn pending_witnesses_record_earliest_transcript_first() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let (repo, sha) = test_repo(dir.path());
        let cwd = repo.display().to_string();
        let location = locate_worktree(&repo).unwrap();
        let repo_root = location.common_dir.display().to_string();
        let db = open_test_db(dir.path());
        let now = 1_700_000_000i64;

        let older = dir.path().join("claude/proj/sess-old.jsonl");
        let newer = dir.path().join("claude/proj/sess-new.jsonl");
        let line = format!(
            "{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"content\":\"[main {}] first\\n\"}}]}}}}\n",
            &sha[..7]
        );
        write(&older, &line);
        write(&newer, &line);
        let recent = std::time::SystemTime::now();
        std::fs::File::options()
            .write(true)
            .open(&older)
            .unwrap()
            .set_modified(recent - std::time::Duration::from_secs(2 * 86_400))
            .unwrap();
        std::fs::File::options()
            .write(true)
            .open(&newer)
            .unwrap()
            .set_modified(recent - std::time::Duration::from_secs(86_400))
            .unwrap();

        let mut state = AgentSyncState::new();
        let outcome = sync_transcripts(&db, &roots, &mut state, None, now).unwrap();
        assert!(outcome.written);
        assert_eq!(outcome.witnesses, 2);
        let row = db
            .agent_repo()
            .attribution(&repo_root, &sha)
            .unwrap()
            .unwrap();
        assert_eq!(row.session_id, "sess-old");
    }

    #[test]
    fn backfill_resolves_stored_row_against_matching_pane() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let (repo, sha) = test_repo(dir.path());
        let cwd = repo.display().to_string();
        write_claude_witness(dir.path(), "sess-a.jsonl", &cwd, &sha);
        let location = locate_worktree(&repo).unwrap();
        let repo_root = location.common_dir.display().to_string();
        let db = open_test_db(dir.path());
        let now = 1_000_000_000i64;

        let mut witness_state = AgentSyncState::new();
        let seen = sync_transcripts(&db, &roots, &mut witness_state, None, now).unwrap();
        assert!(seen.written);
        assert_eq!(seen.witnesses, 1);
        assert_eq!(seen.attributed, 0);
        let stored = db
            .agent_repo()
            .attribution(&repo_root, &sha)
            .unwrap()
            .unwrap();
        assert_eq!(stored.block_id, None);

        let observed = vec![observed_pane_for("block-a", "sess-a", &repo)];
        let mut fresh = AgentSyncState::new();
        let backfilled =
            sync_transcripts(&db, &roots, &mut fresh, Some(&observed), now + 1).unwrap();
        assert!(backfilled.written);
        assert_eq!(backfilled.witnesses, 0);
        assert_eq!(backfilled.attributed, 1);
        let stored = db
            .agent_repo()
            .attribution(&repo_root, &sha)
            .unwrap()
            .unwrap();
        assert_eq!(stored.block_id.as_deref(), Some("block-a"));
    }

    #[test]
    fn quiet_call_attributes_unresolved_row_and_reports_written_once() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let (db, repo_root, sha, now) = seed_attributable_row(dir.path());
        let mut state = AgentSyncState::new();
        let outcome = sync_transcripts(&db, &roots, &mut state, None, now).unwrap();
        assert!(outcome.written);
        assert_eq!(outcome.attributed, 1);
        assert_eq!(outcome.scanned_bytes, 0);
        let stored = db
            .agent_repo()
            .attribution(&repo_root, &sha)
            .unwrap()
            .unwrap();
        assert_eq!(stored.block_id.as_deref(), Some("block-a"));
    }

    #[test]
    fn steady_state_after_resolution_reports_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let (db, repo_root, sha, now) = seed_attributable_row(dir.path());
        let mut state = AgentSyncState::new();
        let resolved = sync_transcripts(&db, &roots, &mut state, None, now).unwrap();
        assert!(resolved.written);
        assert_eq!(resolved.attributed, 1);
        let steady = sync_transcripts(&db, &roots, &mut state, None, now + 1).unwrap();
        assert!(!steady.written);
        assert_eq!(steady.attributed, 1);
        assert_eq!(steady.witnesses, 0);
        assert_eq!(steady.scanned_bytes, 0);
        let stored = db
            .agent_repo()
            .attribution(&repo_root, &sha)
            .unwrap()
            .unwrap();
        assert_eq!(stored.block_id.as_deref(), Some("block-a"));
    }

    #[test]
    fn no_matching_pane_leaves_row_unattributed() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let (repo, sha) = test_repo(dir.path());
        let cwd = repo.display().to_string();
        write_claude_witness(dir.path(), "sess-a.jsonl", &cwd, &sha);
        let location = locate_worktree(&repo).unwrap();
        let repo_root = location.common_dir.display().to_string();
        let db = open_test_db(dir.path());
        let now = 1_000_000_000i64;

        let mut state = AgentSyncState::new();
        let seen = sync_transcripts(&db, &roots, &mut state, None, now).unwrap();
        assert!(seen.written);
        assert_eq!(seen.witnesses, 1);
        assert_eq!(seen.attributed, 0);
        let stored = db
            .agent_repo()
            .attribution(&repo_root, &sha)
            .unwrap()
            .unwrap();
        assert_eq!(stored.block_id, None);

        let mut quiet_state = AgentSyncState::new();
        let quiet = sync_transcripts(&db, &roots, &mut quiet_state, None, now + 1).unwrap();
        assert!(!quiet.written);
        assert_eq!(quiet.attributed, 0);
        let stored = db
            .agent_repo()
            .attribution(&repo_root, &sha)
            .unwrap()
            .unwrap();
        assert_eq!(stored.block_id, None);

        let observed = vec![observed_pane_for("block-a", "sess-a", &repo)];
        let mut backfill_state = AgentSyncState::new();
        let backfilled =
            sync_transcripts(&db, &roots, &mut backfill_state, Some(&observed), now + 2).unwrap();
        assert!(backfilled.written);
        assert_eq!(backfilled.attributed, 1);
        let stored = db
            .agent_repo()
            .attribution(&repo_root, &sha)
            .unwrap()
            .unwrap();
        assert_eq!(stored.block_id.as_deref(), Some("block-a"));
    }

    #[test]
    fn pane_in_linked_worktree_never_attributes_main_worktree_commit() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let (repo, sha) = test_repo(dir.path());
        let linked = dir.path().join("linked");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "topic",
                &linked.display().to_string(),
            ],
        );
        let main_location = locate_worktree(&repo).unwrap();
        let repo_root = main_location.common_dir.display().to_string();
        let cwd = repo.display().to_string();
        write_claude_witness(dir.path(), "sess-a.jsonl", &cwd, &sha);
        let db = open_test_db(dir.path());
        let now = 1_000_000_000i64;

        let mut witness_state = AgentSyncState::new();
        let seen = sync_transcripts(&db, &roots, &mut witness_state, None, now).unwrap();
        assert!(seen.written);
        assert_eq!(seen.attributed, 0);

        let linked_pane = vec![observed_pane_for("block-linked", "sess-a", &linked)];
        let mut linked_state = AgentSyncState::new();
        let linked_sync =
            sync_transcripts(&db, &roots, &mut linked_state, Some(&linked_pane), now + 1).unwrap();
        assert!(linked_sync.written);
        assert_eq!(linked_sync.attributed, 0);
        let stored = db
            .agent_repo()
            .attribution(&repo_root, &sha)
            .unwrap()
            .unwrap();
        assert_eq!(stored.block_id, None);

        let main_pane = vec![observed_pane_for("block-main", "sess-a", &repo)];
        let mut main_state = AgentSyncState::new();
        let main_sync =
            sync_transcripts(&db, &roots, &mut main_state, Some(&main_pane), now + 2).unwrap();
        assert!(main_sync.written);
        assert_eq!(main_sync.attributed, 1);
        let stored = db
            .agent_repo()
            .attribution(&repo_root, &sha)
            .unwrap()
            .unwrap();
        assert_eq!(stored.block_id.as_deref(), Some("block-main"));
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
        assert_eq!(
            scan_new_witnesses(
                &mut state,
                &roots,
                ScanLimits::bytes(crate::history::SCAN_BUDGET_BYTES),
            )
            .added,
            1
        );
        assert_eq!(
            scan_new_witnesses(
                &mut state,
                &roots,
                ScanLimits::bytes(crate::history::SCAN_BUDGET_BYTES),
            )
            .added,
            0
        );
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

    fn commit_file_line(cwd: &str, short: &str) -> String {
        format!(
            "{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"content\":\"[main {short}] subject\\n\"}}]}}}}\n"
        )
    }

    #[test]
    fn repeated_bounded_sync_calls_converge_across_files() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let repo = dir.path().join("repo");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        let cwd = repo.display().to_string();
        let mut lines = Vec::new();
        for index in 0..4 {
            let sha = commit(&repo, &format!("commit {index}"));
            lines.push(commit_file_line(&cwd, &sha[..7]));
        }
        for (index, line) in lines.iter().enumerate() {
            let path = dir.path().join(format!("claude/proj/file-{index}.jsonl"));
            write(&path, line);
        }
        let line_len = lines[0].len();
        let budget = line_len + 16;
        assert!(line_len * 4 > budget);
        let db_path = dir.path().join("data/database.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let mut db = Database::open(&db_path).unwrap();
        db.migrate().unwrap();
        let mut state = AgentSyncState::new();
        let mut calls = 0usize;
        let mut saw_remaining = false;
        loop {
            calls += 1;
            assert!(calls <= 16, "sync did not converge");
            let outcome =
                sync_transcripts_with_budget(&db, &roots, &mut state, None, 1_000_000, budget)
                    .unwrap();
            assert!(outcome.scanned_bytes <= budget);
            saw_remaining |= outcome.remaining;
            if !outcome.remaining {
                break;
            }
        }
        assert!(saw_remaining);
        assert!(calls > 1);
        let rows_before = db.agent_repo().all_commits().unwrap();
        assert_eq!(rows_before.len(), 4);
        let done =
            sync_transcripts_with_budget(&db, &roots, &mut state, None, 1_000_000, budget).unwrap();
        assert!(!done.written);
        assert_eq!(done.witnesses, 0);
        assert!(!done.remaining);
        // A fresh process state over the same database is also stable.
        let mut fresh = AgentSyncState::new();
        let fresh_done = sync_until_done_with_budget(
            &db,
            &roots,
            &mut fresh,
            1_000_000,
            std::time::Duration::from_secs(10),
            64,
            budget,
        )
        .unwrap();
        assert!(!fresh_done.written);
        assert_eq!(fresh_done.witnesses, 0);
        assert!(!fresh_done.remaining);
        let rows_after = db.agent_repo().all_commits().unwrap();
        assert_eq!(rows_after.len(), rows_before.len());
    }

    #[test]
    fn sync_until_done_honors_pass_cap_and_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let repo = dir.path().join("repo");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        let cwd = repo.display().to_string();
        let mut lines = Vec::new();
        for index in 0..3 {
            let sha = commit(&repo, &format!("c{index}"));
            lines.push(commit_file_line(&cwd, &sha[..7]));
        }
        for (index, line) in lines.iter().enumerate() {
            write(
                &dir.path().join(format!("claude/proj/p-{index}.jsonl")),
                line,
            );
        }
        let budget = lines[0].len() + 8;
        let db_path = dir.path().join("data/database.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let mut db = Database::open(&db_path).unwrap();
        db.migrate().unwrap();

        let mut state = AgentSyncState::new();
        let one_pass = sync_until_done_with_budget(
            &db,
            &roots,
            &mut state,
            1_000_000,
            std::time::Duration::from_secs(10),
            1,
            budget,
        )
        .unwrap();
        assert!(one_pass.remaining, "one pass must leave work remaining");
        let generous = lines.iter().map(String::len).sum::<usize>() + 1024;
        let deadlined = sync_until_done_with_budget(
            &db,
            &roots,
            &mut state,
            1_000_000,
            std::time::Duration::ZERO,
            64,
            generous,
        )
        .unwrap();
        assert!(deadlined.remaining, "zero deadline stops early");
        assert_eq!(deadlined.scanned_bytes, 0);
        let finished = sync_until_done_with_budget(
            &db,
            &roots,
            &mut state,
            1_000_000,
            std::time::Duration::from_secs(10),
            64,
            generous,
        )
        .unwrap();
        assert!(!finished.remaining);
        assert_eq!(db.agent_repo().all_commits().unwrap().len(), 3);
    }

    #[test]
    fn budget_expiry_mid_file_resumes_at_next_line_without_rereading() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let repo = dir.path().join("repo");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        let cwd = repo.display().to_string();
        let first = commit(&repo, "first");
        let second = commit(&repo, "second");
        let line1 = commit_file_line(&cwd, &first[..7]);
        let line2 = commit_file_line(&cwd, &second[..7]);
        let path = dir.path().join("claude/proj/boundary.jsonl");
        write(&path, &format!("{line1}{line2}"));
        let db_path = dir.path().join("data/database.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let mut db = Database::open(&db_path).unwrap();
        db.migrate().unwrap();
        let mut state = AgentSyncState::new();
        let budget = line1.len() + 10;
        let first_call =
            sync_transcripts_with_budget(&db, &roots, &mut state, None, 1_000_000, budget).unwrap();
        assert_eq!(first_call.witnesses, 1);
        assert!(first_call.remaining);
        assert_eq!(first_call.scanned_bytes, budget);
        assert_eq!(state.scan.file_bytes_read(&path), budget);
        assert_eq!(db.agent_repo().all_commits().unwrap().len(), 1);

        let second_budget = line2.len() + 32;
        let second_call =
            sync_transcripts_with_budget(&db, &roots, &mut state, None, 1_000_001, second_budget)
                .unwrap();
        assert_eq!(second_call.witnesses, 1);
        assert!(!second_call.remaining);
        assert_eq!(
            second_call.scanned_bytes,
            line2.len(),
            "must resume at the next line, not re-read the file"
        );
        assert_eq!(
            state.scan.file_bytes_read(&path),
            budget + line2.len(),
            "round-2 partial bytes plus the exact next line only"
        );
        assert_eq!(db.agent_repo().all_commits().unwrap().len(), 2);
    }

    fn sparse_sized(path: &std::path::Path, size: u64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = std::fs::File::create(path).unwrap();
        file.set_len(size).unwrap();
    }

    #[test]
    fn deadline_inside_pass_stops_early_and_next_call_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let db_path = dir.path().join("data/database.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let mut db = Database::open(&db_path).unwrap();
        db.migrate().unwrap();
        let file_size = crate::history::TRANSCRIPT_SCAN_CAP as u64;
        for index in 0..16 {
            sparse_sized(
                &dir.path().join(format!("claude/proj/wide-{index}.jsonl")),
                file_size,
            );
        }
        let mut state = AgentSyncState::new();
        let first = sync_until_done_with_budget(
            &db,
            &roots,
            &mut state,
            1_000_000,
            std::time::Duration::from_millis(1),
            64,
            crate::history::SCAN_BUDGET_BYTES,
        )
        .unwrap();
        assert!(
            first.remaining,
            "deadline must stop before the corpus drains"
        );
        assert!(
            first.scanned_bytes < crate::history::SCAN_BUDGET_BYTES / 4,
            "read {} bytes with a 1ms deadline",
            first.scanned_bytes
        );
        assert!(first.scanned_bytes < 16 * file_size as usize);
        let second = sync_until_done_with_budget(
            &db,
            &roots,
            &mut state,
            1_000_000,
            std::time::Duration::from_secs(30),
            64,
            crate::history::SCAN_BUDGET_BYTES,
        )
        .unwrap();
        assert!(!second.remaining);
        assert!(second.scanned_bytes <= crate::history::SCAN_BUDGET_BYTES);
    }

    #[test]
    fn production_call_budget_caps_scanned_bytes_across_passes() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let db_path = dir.path().join("data/database.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let mut db = Database::open(&db_path).unwrap();
        db.migrate().unwrap();
        let huge = dir.path().join("claude/proj/huge.jsonl");
        sparse_sized(
            &huge,
            crate::history::SCAN_BUDGET_BYTES as u64 + crate::history::TRANSCRIPT_SCAN_CAP as u64,
        );
        let mut state = AgentSyncState::new();
        let outcome = sync_until_done_with_budget(
            &db,
            &roots,
            &mut state,
            1_000_000,
            std::time::Duration::from_secs(60),
            64,
            crate::history::SCAN_BUDGET_BYTES,
        )
        .unwrap();
        assert!(outcome.scanned_bytes <= crate::history::SCAN_BUDGET_BYTES);
        assert_eq!(outcome.scanned_bytes, crate::history::SCAN_BUDGET_BYTES);
        assert!(outcome.remaining);
    }

    #[test]
    fn outer_until_done_drains_corpus_needing_multiple_calls() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let repo = dir.path().join("repo");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        let cwd = repo.display().to_string();
        let mut lines = Vec::new();
        for index in 0..4 {
            let sha = commit(&repo, &format!("outer {index}"));
            lines.push(commit_file_line(&cwd, &sha[..7]));
        }
        for (index, line) in lines.iter().enumerate() {
            write(
                &dir.path().join(format!("claude/proj/o-{index}.jsonl")),
                line,
            );
        }
        let db_path = dir.path().join("data/database.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let mut db = Database::open(&db_path).unwrap();
        db.migrate().unwrap();
        let mut state = AgentSyncState::new();
        let call_budget = lines[0].len();
        let outcome = sync_outer(
            &db,
            &roots,
            &mut state,
            1_000_000,
            std::time::Duration::from_secs(10),
            64,
            std::time::Duration::from_secs(10),
            64,
            call_budget,
        )
        .unwrap();
        assert!(!outcome.remaining);
        assert_eq!(outcome.witnesses, 4);
        assert_eq!(db.agent_repo().all_commits().unwrap().len(), 4);
        let mut fresh = AgentSyncState::new();
        let again = sync_outer(
            &db,
            &roots,
            &mut fresh,
            1_000_000,
            std::time::Duration::from_secs(10),
            64,
            std::time::Duration::from_secs(10),
            64,
            call_budget,
        )
        .unwrap();
        assert!(!again.written);
        assert!(!again.remaining);
    }

    fn panel_block(
        block_id: &str,
        history_agent: Option<&str>,
        cwd: Option<&str>,
        session_id: Option<&str>,
        status: Option<&str>,
    ) -> PanelBlock {
        PanelBlock {
            block_id: block_id.to_string(),
            label: "shell".to_string(),
            title: None,
            status: status.map(str::to_string),
            logo: WindowLogo::Terminal,
            first_seen: None,
            parent_block_id: None,
            history_agent: history_agent.map(str::to_string),
            cwd: cwd.map(str::to_string),
            session_id: session_id.map(str::to_string),
        }
    }

    fn panel_session(label: &str, blocks: Vec<PanelBlock>) -> PanelSession {
        PanelSession {
            label: label.to_string(),
            session_id: format!("session-{label}"),
            current: false,
            tabs: vec![PanelTab {
                label: "tab".to_string(),
                title: None,
                window_id: format!("window-{label}"),
                active: true,
                status: None,
                logo: WindowLogo::Terminal,
                first_seen: None,
                blocks,
            }],
        }
    }

    fn init_test_repo(path: &Path) {
        git_init(path);
        git(path, &["config", "user.email", "a@b"]);
        git(path, &["config", "user.name", "A"]);
        commit(path, "first");
    }

    #[test]
    fn observed_pane_from_attributed_block_uses_worktree_and_common_dir() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_test_repo(&repo);
        let location = locate_worktree(&repo).unwrap();
        let cwd = repo.display().to_string();
        let sessions = vec![panel_session(
            "one",
            vec![panel_block(
                "block-a",
                Some("claude"),
                Some(&cwd),
                Some("sess-a"),
                Some("working"),
            )],
        )];
        let panes = observed_panes_from_sessions(&sessions);
        assert_eq!(panes.len(), 1);
        let pane = &panes[0];
        assert_eq!(pane.block_id, "block-a");
        assert_eq!(pane.agent, "claude");
        assert_eq!(pane.session_id.as_deref(), Some("sess-a"));
        assert_eq!(pane.cwd.as_deref(), Some(cwd.as_str()));
        assert_eq!(pane.worktree_path, location.root.to_string_lossy());
        assert_eq!(pane.repo_root, location.common_dir.to_string_lossy());
        assert_eq!(pane.status.as_deref(), Some("working"));
    }

    #[test]
    fn observed_pane_in_linked_worktree_shares_repository_common_dir() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_test_repo(&repo);
        let linked = dir.path().join("linked");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "topic",
                &linked.display().to_string(),
            ],
        );
        let main = locate_worktree(&repo).unwrap();
        let linked_location = locate_worktree(&linked).unwrap();
        assert_eq!(linked_location.common_dir, main.common_dir);
        assert_ne!(linked_location.root, main.root);
        let cwd = linked.display().to_string();
        let sessions = vec![panel_session(
            "linked",
            vec![panel_block(
                "block-linked",
                Some("claude"),
                Some(&cwd),
                Some("sess-linked"),
                None,
            )],
        )];
        let panes = observed_panes_from_sessions(&sessions);
        assert_eq!(panes.len(), 1);
        assert_eq!(
            panes[0].worktree_path,
            linked_location.root.to_string_lossy()
        );
        assert_eq!(panes[0].repo_root, main.common_dir.to_string_lossy());
    }

    #[test]
    fn observed_panes_skip_missing_agent_cwd_and_non_git_cwds() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_test_repo(&repo);
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let repo_cwd = repo.display().to_string();
        let outside_cwd = outside.display().to_string();
        let sessions = vec![panel_session(
            "skip",
            vec![
                panel_block("no-agent", None, Some(&repo_cwd), Some("s1"), None),
                panel_block("no-cwd", Some("claude"), None, Some("s2"), None),
                panel_block("empty-cwd", Some("claude"), Some("  "), Some("s3"), None),
                panel_block(
                    "non-git",
                    Some("claude"),
                    Some(&outside_cwd),
                    Some("s4"),
                    None,
                ),
            ],
        )];
        assert!(observed_panes_from_sessions(&sessions).is_empty());
    }

    #[test]
    fn observed_pane_without_session_id_is_still_emitted() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_test_repo(&repo);
        let location = locate_worktree(&repo).unwrap();
        let cwd = repo.display().to_string();
        let sessions = vec![panel_session(
            "nosession",
            vec![panel_block(
                "block-no-session",
                Some("codex"),
                Some(&cwd),
                None,
                Some("idle"),
            )],
        )];
        let panes = observed_panes_from_sessions(&sessions);
        assert_eq!(panes.len(), 1);
        assert_eq!(panes[0].block_id, "block-no-session");
        assert_eq!(panes[0].agent, "codex");
        assert_eq!(panes[0].session_id, None);
        assert_eq!(panes[0].worktree_path, location.root.to_string_lossy());
    }

    #[test]
    fn observed_panes_span_sessions_and_ignore_shell_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_test_repo(&repo);
        let cwd = repo.display().to_string();
        let sessions = vec![
            panel_session(
                "alpha",
                vec![
                    panel_block("block-alpha", Some("claude"), Some(&cwd), Some("sa"), None),
                    panel_block("shell-a", None, None, None, None),
                ],
            ),
            panel_session(
                "beta",
                vec![
                    panel_block("shell-b", Some("  "), Some(&cwd), None, None),
                    panel_block("block-beta", Some("omp"), Some(&cwd), Some("sb"), None),
                ],
            ),
        ];
        let panes = observed_panes_from_sessions(&sessions);
        assert_eq!(panes.len(), 2);
        assert_eq!(
            panes
                .iter()
                .map(|pane| (pane.block_id.as_str(), pane.agent.as_str()))
                .collect::<Vec<_>>(),
            vec![("block-alpha", "claude"), ("block-beta", "omp")]
        );
    }

    fn commit_file(cwd: &Path, name: &str, content: &str, message: &str) -> String {
        std::fs::write(cwd.join(name), content).unwrap();
        git(cwd, &["add", name]);
        git(cwd, &["commit", "-qm", message]);
        let out = std::process::Command::new("git")
            .args(["-C", &cwd.display().to_string(), "rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn current_branch(cwd: &Path) -> String {
        let out = std::process::Command::new("git")
            .args([
                "-C",
                &cwd.display().to_string(),
                "rev-parse",
                "--abbrev-ref",
                "HEAD",
            ])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    struct SquashFixture {
        repo: PathBuf,
        base_branch: String,
        base_sha: String,
        branch_sha: String,
        main_sha: String,
        repo_root: String,
    }

    fn squash_fixture(dir: &Path) -> SquashFixture {
        let repo = dir.join("repo");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        let base_sha = commit_file(&repo, "base.txt", "base\n", "base");
        let base_branch = current_branch(&repo);
        git(&repo, &["checkout", "-q", "-b", "topic"]);
        let branch_sha = commit_file(&repo, "feature.txt", "feature\n", "branch feature");
        git(&repo, &["checkout", "-q", &base_branch]);
        let main_sha = commit_file(&repo, "feature.txt", "feature\n", "squash feature");
        let repo_root = locate_worktree(&repo)
            .unwrap()
            .common_dir
            .display()
            .to_string();
        SquashFixture {
            repo,
            base_branch,
            base_sha,
            branch_sha,
            main_sha,
            repo_root,
        }
    }

    fn record_source(
        db: &Database,
        repo_root: &str,
        repo: &Path,
        sha: &str,
        session: &str,
        branch: &str,
        at: i64,
    ) {
        db.agent_repo()
            .record_commit(&AgentCommit {
                repo_root: repo_root.to_string(),
                sha: sha.to_string(),
                agent: "claude".to_string(),
                session_id: session.to_string(),
                block_id: None,
                cwd: repo.display().to_string(),
                branch: Some(branch.to_string()),
                recorded_at: at,
                line_ordinal: 0,
                alias_of: None,
            })
            .unwrap();
    }

    #[test]
    fn reconciliation_aliases_branch_commit_to_reachable_patch_id() {
        let dir = tempfile::tempdir().unwrap();
        let fx = squash_fixture(dir.path());
        let roots = roots(dir.path());
        let db = open_test_db(dir.path());
        let now = 1_700_000_000i64;
        record_source(
            &db,
            &fx.repo_root,
            &fx.repo,
            &fx.branch_sha,
            "sess-branch",
            "topic",
            now,
        );
        let observed = vec![observed_pane_for("block-a", "sess-branch", &fx.repo)];
        reset_patch_id_call_count();
        let mut state = AgentSyncState::new();
        let outcome = sync_transcripts(&db, &roots, &mut state, Some(&observed), now + 1).unwrap();
        assert_eq!(outcome.aliased, 1);
        assert!(patch_id_call_count() > 0);
        let alias = db
            .agent_repo()
            .attribution(&fx.repo_root, &fx.main_sha)
            .unwrap()
            .unwrap();
        assert_eq!(alias.alias_of.as_deref(), Some(fx.branch_sha.as_str()));
        assert_eq!(alias.agent, "claude");
        assert_eq!(alias.session_id, "sess-branch");
        assert_eq!(alias.cwd, fx.repo.display().to_string());
        assert_eq!(alias.branch.as_deref(), Some("topic"));
        assert_eq!(alias.recorded_at, now);
        assert_eq!(alias.line_ordinal, 0);
        assert_eq!(alias.block_id.as_deref(), Some("block-a"));
        let source = db
            .agent_repo()
            .attribution(&fx.repo_root, &fx.branch_sha)
            .unwrap()
            .unwrap();
        assert_eq!(source.alias_of, None);
    }

    #[test]
    fn ambiguous_reachable_patch_id_produces_no_alias() {
        let dir = tempfile::tempdir().unwrap();
        let fx = squash_fixture(dir.path());
        let roots = roots(dir.path());
        let db = open_test_db(dir.path());
        git(&fx.repo, &["rm", "-q", "feature.txt"]);
        git(&fx.repo, &["commit", "-qm", "revert feature"]);
        let main_again = commit_file(&fx.repo, "feature.txt", "feature\n", "reapply feature");
        record_source(
            &db,
            &fx.repo_root,
            &fx.repo,
            &fx.branch_sha,
            "sess-branch",
            "topic",
            100,
        );
        let mut state = AgentSyncState::new();
        let outcome = sync_transcripts(&db, &roots, &mut state, None, 100).unwrap();
        assert_eq!(outcome.aliased, 0);
        assert!(
            db.agent_repo()
                .attribution(&fx.repo_root, &fx.main_sha)
                .unwrap()
                .is_none()
        );
        assert!(
            db.agent_repo()
                .attribution(&fx.repo_root, &main_again)
                .unwrap()
                .is_none()
        );
        let source = db
            .agent_repo()
            .attribution(&fx.repo_root, &fx.branch_sha)
            .unwrap()
            .unwrap();
        assert_eq!(source.alias_of, None);
        assert_eq!(source.block_id, None);
    }

    #[test]
    fn second_sync_at_same_head_skips_patch_id_work() {
        let dir = tempfile::tempdir().unwrap();
        let fx = squash_fixture(dir.path());
        let roots = roots(dir.path());
        let db = open_test_db(dir.path());
        record_source(
            &db,
            &fx.repo_root,
            &fx.repo,
            &fx.branch_sha,
            "sess-branch",
            "topic",
            100,
        );
        let mut first_state = AgentSyncState::new();
        let first = sync_transcripts(&db, &roots, &mut first_state, None, 100).unwrap();
        assert_eq!(first.aliased, 1);
        let fingerprint = db.agent_repo().meta_get(FINGERPRINT_KEY).unwrap();
        reset_patch_id_call_count();
        let mut second_state = AgentSyncState::new();
        let second = sync_transcripts(&db, &roots, &mut second_state, None, 110).unwrap();
        assert_eq!(second.aliased, 0);
        assert!(!second.written);
        assert_eq!(patch_id_call_count(), 0);
        assert_eq!(
            db.agent_repo().meta_get(FINGERPRINT_KEY).unwrap(),
            fingerprint
        );
    }

    #[test]
    fn head_move_reconciles_again_and_aliases_new_squash() {
        let dir = tempfile::tempdir().unwrap();
        let fx = squash_fixture(dir.path());
        let roots = roots(dir.path());
        let db = open_test_db(dir.path());
        record_source(
            &db,
            &fx.repo_root,
            &fx.repo,
            &fx.branch_sha,
            "sess-branch",
            "topic",
            100,
        );
        let mut first_state = AgentSyncState::new();
        let first = sync_transcripts(&db, &roots, &mut first_state, None, 100).unwrap();
        assert_eq!(first.aliased, 1);

        git(
            &fx.repo,
            &["checkout", "-q", "-b", "topic2", fx.base_sha.as_str()],
        );
        let branch2 = commit_file(&fx.repo, "other.txt", "other\n", "other");
        git(&fx.repo, &["checkout", "-q", &fx.base_branch]);
        let main2 = commit_file(&fx.repo, "other.txt", "other\n", "other");
        record_source(
            &db,
            &fx.repo_root,
            &fx.repo,
            &branch2,
            "sess-branch2",
            "topic2",
            101,
        );
        reset_patch_id_call_count();
        let mut second_state = AgentSyncState::new();
        let second = sync_transcripts(&db, &roots, &mut second_state, None, 110).unwrap();
        assert!(patch_id_call_count() > 0);
        assert_eq!(second.aliased, 1);
        let alias = db
            .agent_repo()
            .attribution(&fx.repo_root, &main2)
            .unwrap()
            .unwrap();
        assert_eq!(alias.alias_of.as_deref(), Some(branch2.as_str()));
        assert_eq!(alias.session_id, "sess-branch2");
    }

    #[test]
    fn real_witness_after_alias_replaces_alias_row() {
        let dir = tempfile::tempdir().unwrap();
        let fx = squash_fixture(dir.path());
        let roots = roots(dir.path());
        let db = open_test_db(dir.path());
        let now = 1_700_000_000i64;
        record_source(
            &db,
            &fx.repo_root,
            &fx.repo,
            &fx.branch_sha,
            "sess-branch",
            "topic",
            now,
        );
        let mut first_state = AgentSyncState::new();
        let first = sync_transcripts(&db, &roots, &mut first_state, None, now).unwrap();
        assert_eq!(first.aliased, 1);
        let cwd = fx.repo.display().to_string();
        write_claude_witness(dir.path(), "main-real.jsonl", &cwd, &fx.main_sha);
        let mut witness_state = AgentSyncState::new();
        let outcome = sync_transcripts(&db, &roots, &mut witness_state, None, now + 1).unwrap();
        assert_eq!(outcome.witnesses, 1);
        let row = db
            .agent_repo()
            .attribution(&fx.repo_root, &fx.main_sha)
            .unwrap()
            .unwrap();
        assert_eq!(row.alias_of, None);
        assert_eq!(row.agent, "claude");
        assert_eq!(row.session_id, "main-real");
        assert_eq!(row.branch.as_deref(), Some("main"));
    }

    fn commit_large_file(cwd: &Path, name: &str, index: usize, message: &str) -> String {
        let line = format!("{index:04} {}\n", "x".repeat(120));
        let content = line.repeat(5_600);
        std::fs::write(cwd.join(name), content).unwrap();
        git(cwd, &["add", name]);
        git(cwd, &["commit", "-qm", message]);
        let out = std::process::Command::new("git")
            .args(["-C", &cwd.display().to_string(), "rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn reachable_log_over_batch_cap_is_halved_and_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        commit_file(&repo, "base.txt", "base\n", "base");
        let base_branch = current_branch(&repo);
        git(&repo, &["checkout", "-q", "-b", "topic"]);
        let branch_sha = commit_file(&repo, "feature.txt", "feature\n", "branch feature");
        git(&repo, &["checkout", "-q", &base_branch]);
        for index in 0..8 {
            commit_large_file(
                &repo,
                &format!("big-{index}.txt"),
                index,
                &format!("big {index}"),
            );
        }
        let main_sha = commit_file(&repo, "feature.txt", "feature\n", "squash feature");

        let raw = std::process::Command::new("git")
            .args([
                "-C",
                &repo.display().to_string(),
                "log",
                "--no-merges",
                "-p",
                "--format=commit %H",
                "HEAD",
            ])
            .output()
            .unwrap();
        assert!(raw.status.success());
        assert!(
            raw.stdout.len() > RECONCILE_MAX_LOG_BYTES,
            "fixture reachable log is {} bytes, must exceed cap {}",
            raw.stdout.len(),
            RECONCILE_MAX_LOG_BYTES
        );

        let repo_root = locate_worktree(&repo)
            .unwrap()
            .common_dir
            .display()
            .to_string();
        let roots = roots(dir.path());
        let db = open_test_db(dir.path());
        record_source(
            &db,
            &repo_root,
            &repo,
            &branch_sha,
            "sess-branch",
            "topic",
            100,
        );
        reset_patch_id_call_count();
        let mut state = AgentSyncState::new();
        let outcome = sync_transcripts(&db, &roots, &mut state, None, 100).unwrap();
        assert!(
            patch_id_call_count() > 1,
            "reachable batches must be halved before patch-id"
        );
        assert_eq!(outcome.aliased, 1);
        let alias = db
            .agent_repo()
            .attribution(&repo_root, &main_sha)
            .unwrap()
            .unwrap();
        assert_eq!(alias.alias_of.as_deref(), Some(branch_sha.as_str()));
        let marker_key = format!("{RECONCILE_HEAD_KEY_PREFIX}{repo_root}");
        assert_eq!(
            db.agent_repo().meta_get(&marker_key).unwrap().as_deref(),
            Some(main_sha.as_str())
        );
    }

    #[test]
    fn incomplete_reconciliation_leaves_no_head_marker() {
        let dir = tempfile::tempdir().unwrap();
        let fx = squash_fixture(dir.path());
        let db = open_test_db(dir.path());
        record_source(
            &db,
            &fx.repo_root,
            &fx.repo,
            &fx.branch_sha,
            "sess-branch",
            "topic",
            100,
        );
        let marker_key = format!("{RECONCILE_HEAD_KEY_PREFIX}{}", fx.repo_root);
        let incomplete = reconcile_aliases_with_deadline(&db, Instant::now()).unwrap();
        assert_eq!(incomplete, 0);
        assert_eq!(db.agent_repo().meta_get(&marker_key).unwrap(), None);
        assert!(
            db.agent_repo()
                .attribution(&fx.repo_root, &fx.main_sha)
                .unwrap()
                .is_none()
        );

        let complete = reconcile_aliases(&db).unwrap();
        assert_eq!(complete, 1);
        assert_eq!(
            db.agent_repo().meta_get(&marker_key).unwrap().as_deref(),
            Some(fx.main_sha.as_str())
        );
    }

    fn batched_fixture(dir: &Path) -> SquashFixture {
        let repo = dir.join("batched");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        let base_sha = commit_file(&repo, "base.txt", "base\n", "base");
        let base_branch = current_branch(&repo);
        git(&repo, &["checkout", "-q", "-b", "topic"]);
        let branch_sha = commit_file(&repo, "feature.txt", "feature\n", "branch feature");
        git(&repo, &["checkout", "-q", &base_branch]);
        for index in 0..40 {
            commit_file(
                &repo,
                "grow.txt",
                &format!("grow {index}\n"),
                &format!("grow {index}"),
            );
        }
        let main_sha = commit_file(&repo, "feature.txt", "feature\n", "squash feature");
        let repo_root = locate_worktree(&repo)
            .unwrap()
            .common_dir
            .display()
            .to_string();
        SquashFixture {
            repo,
            base_branch,
            base_sha,
            branch_sha,
            main_sha,
            repo_root,
        }
    }

    #[test]
    fn reachable_scan_resumes_and_completes_at_same_head() {
        let dir = tempfile::tempdir().unwrap();
        let fx = batched_fixture(dir.path());
        let db = open_test_db(dir.path());
        record_source(
            &db,
            &fx.repo_root,
            &fx.repo,
            &fx.branch_sha,
            "sess-branch",
            "topic",
            100,
        );
        let progress_key = format!("{RECONCILE_PROGRESS_KEY_PREFIX}{}", fx.repo_root);
        let marker_key = format!("{RECONCILE_HEAD_KEY_PREFIX}{}", fx.repo_root);
        let first = reconcile_aliases_with_budget(
            &db,
            Instant::now() + Duration::from_secs(30),
            Duration::from_secs(1),
            Some(1),
            None,
        )
        .unwrap();
        assert_eq!(first, 0);
        let raw = db.agent_repo().meta_get(&progress_key).unwrap().unwrap();
        let progress: ReconcileProgress = serde_json::from_str(&raw).unwrap();
        assert_eq!(progress.head, fx.main_sha);
        assert_eq!(progress.next_index, RECONCILE_BATCH_SIZE);
        assert_eq!(db.agent_repo().meta_get(&marker_key).unwrap(), None);
        assert!(
            db.agent_repo()
                .attribution(&fx.repo_root, &fx.main_sha)
                .unwrap()
                .is_none()
        );

        let second = reconcile_aliases_with_budget(
            &db,
            Instant::now() + Duration::from_secs(30),
            Duration::from_secs(1),
            None,
            None,
        )
        .unwrap();
        assert_eq!(second, 1);
        assert_eq!(db.agent_repo().meta_get(&progress_key).unwrap(), None);
        assert_eq!(
            db.agent_repo().meta_get(&marker_key).unwrap().as_deref(),
            Some(fx.main_sha.as_str())
        );
        let alias = db
            .agent_repo()
            .attribution(&fx.repo_root, &fx.main_sha)
            .unwrap()
            .unwrap();
        assert_eq!(alias.alias_of.as_deref(), Some(fx.branch_sha.as_str()));
    }

    #[test]
    fn resumed_progress_at_different_head_is_discarded() {
        let dir = tempfile::tempdir().unwrap();
        let fx = batched_fixture(dir.path());
        let db = open_test_db(dir.path());
        record_source(
            &db,
            &fx.repo_root,
            &fx.repo,
            &fx.branch_sha,
            "sess-branch",
            "topic",
            100,
        );
        let progress_key = format!("{RECONCILE_PROGRESS_KEY_PREFIX}{}", fx.repo_root);
        let marker_key = format!("{RECONCILE_HEAD_KEY_PREFIX}{}", fx.repo_root);
        let first = reconcile_aliases_with_budget(
            &db,
            Instant::now() + Duration::from_secs(30),
            Duration::from_secs(1),
            Some(1),
            None,
        )
        .unwrap();
        assert_eq!(first, 0);
        let raw = db.agent_repo().meta_get(&progress_key).unwrap().unwrap();
        let progress: ReconcileProgress = serde_json::from_str(&raw).unwrap();
        assert_eq!(progress.head, fx.main_sha);

        let moved = commit_file(&fx.repo, "grow.txt", "moved head\n", "move head");
        let second = reconcile_aliases_with_budget(
            &db,
            Instant::now() + Duration::from_secs(30),
            Duration::from_secs(1),
            Some(1),
            None,
        )
        .unwrap();
        assert_eq!(second, 0);
        let raw = db.agent_repo().meta_get(&progress_key).unwrap().unwrap();
        let progress: ReconcileProgress = serde_json::from_str(&raw).unwrap();
        assert_eq!(progress.head, moved);
        assert_eq!(progress.next_index, RECONCILE_BATCH_SIZE);
        assert_eq!(db.agent_repo().meta_get(&marker_key).unwrap(), None);
        assert!(
            db.agent_repo()
                .attribution(&fx.repo_root, &fx.main_sha)
                .unwrap()
                .is_none()
        );

        let third = reconcile_aliases_with_budget(
            &db,
            Instant::now() + Duration::from_secs(30),
            Duration::from_secs(1),
            None,
            None,
        )
        .unwrap();
        assert_eq!(third, 1);
        assert_eq!(db.agent_repo().meta_get(&progress_key).unwrap(), None);
        assert_eq!(
            db.agent_repo().meta_get(&marker_key).unwrap().as_deref(),
            Some(moved.as_str())
        );
        let alias = db
            .agent_repo()
            .attribution(&fx.repo_root, &fx.main_sha)
            .unwrap()
            .unwrap();
        assert_eq!(alias.alias_of.as_deref(), Some(fx.branch_sha.as_str()));
    }

    struct CheapTwoAliasFixture {
        repo: PathBuf,
        repo_root: String,
        branch_shas: Vec<String>,
        main_shas: Vec<String>,
    }

    fn cheap_two_alias_fixture(dir: &Path) -> CheapTwoAliasFixture {
        let repo = dir.join("cheap");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        commit_file(&repo, "base.txt", "base\n", "base");
        let base_branch = current_branch(&repo);
        git(&repo, &["checkout", "-q", "-b", "topic"]);
        let branch_one = commit_file(&repo, "one.txt", "one\n", "branch one");
        let branch_two = commit_file(&repo, "two.txt", "two\n", "branch two");
        git(&repo, &["checkout", "-q", &base_branch]);
        let main_one = commit_file(&repo, "one.txt", "one\n", "main one");
        let main_two = commit_file(&repo, "two.txt", "two\n", "main two");
        let repo_root = locate_worktree(&repo)
            .unwrap()
            .common_dir
            .display()
            .to_string();
        CheapTwoAliasFixture {
            repo,
            repo_root,
            branch_shas: vec![branch_one, branch_two],
            main_shas: vec![main_one, main_two],
        }
    }

    #[test]
    fn cheap_repo_after_expensive_one_still_reconciles_in_same_budget() {
        let dir = tempfile::tempdir().unwrap();
        let expensive = dir.path().join("expensive");
        git_init(&expensive);
        git(&expensive, &["config", "user.email", "a@b"]);
        git(&expensive, &["config", "user.name", "A"]);
        commit_file(&expensive, "base.txt", "base\n", "base");
        let expensive_base = current_branch(&expensive);
        git(&expensive, &["checkout", "-q", "-b", "topic"]);
        let expensive_branch = commit_file(
            &expensive,
            "feature.txt",
            "feature\n",
            "expensive branch feature",
        );
        git(&expensive, &["checkout", "-q", &expensive_base]);
        for index in 0..8 {
            commit_large_file(
                &expensive,
                &format!("big-{index}.txt"),
                index,
                &format!("big {index}"),
            );
        }
        let expensive_root = locate_worktree(&expensive)
            .unwrap()
            .common_dir
            .display()
            .to_string();

        let cheap = cheap_two_alias_fixture(dir.path());
        let db = open_test_db(dir.path());
        record_source(
            &db,
            &expensive_root,
            &expensive,
            &expensive_branch,
            "sess-expensive",
            "topic",
            100,
        );
        for (index, branch_sha) in cheap.branch_shas.iter().enumerate() {
            record_source(
                &db,
                &cheap.repo_root,
                &cheap.repo,
                branch_sha,
                &format!("sess-{index}"),
                "topic",
                100 + index as i64,
            );
        }

        // The expensive repo exhausts a one-batch budget; the cheap repo
        // visited after it still gets its own tiny slice and completes.
        let outcome = reconcile_aliases_with_budget(
            &db,
            Instant::now() + Duration::from_secs(30),
            Duration::from_millis(1),
            None,
            Some(1),
        )
        .unwrap();
        assert_eq!(outcome, 2);
        let expensive_marker = format!("{RECONCILE_HEAD_KEY_PREFIX}{expensive_root}");
        assert_eq!(db.agent_repo().meta_get(&expensive_marker).unwrap(), None);
        for (branch_sha, main_sha) in cheap.branch_shas.iter().zip(cheap.main_shas.iter()) {
            let alias = db
                .agent_repo()
                .attribution(&cheap.repo_root, main_sha)
                .unwrap()
                .unwrap();
            assert_eq!(alias.alias_of.as_deref(), Some(branch_sha.as_str()));
        }
        let cheap_marker = format!("{RECONCILE_HEAD_KEY_PREFIX}{}", cheap.repo_root);
        let cheap_head = cheap.main_shas.last().unwrap();
        assert_eq!(
            db.agent_repo().meta_get(&cheap_marker).unwrap().as_deref(),
            Some(cheap_head.as_str())
        );
    }

    fn commit_huge_file(cwd: &Path, name: &str, index: usize, message: &str) -> String {
        let line = format!("{index:04} {}\n", "x".repeat(120));
        let content = line.repeat(18_000);
        std::fs::write(cwd.join(name), content).unwrap();
        git(cwd, &["add", name]);
        git(cwd, &["commit", "-qm", message]);
        let out = std::process::Command::new("git")
            .args(["-C", &cwd.display().to_string(), "rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn timed_out_bisect_persists_commits_without_repeating_work() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("huge");
        git_init(&repo);
        git(&repo, &["config", "user.email", "a@b"]);
        git(&repo, &["config", "user.name", "A"]);
        commit_file(&repo, "base.txt", "base\n", "base");
        let base_branch = current_branch(&repo);
        git(&repo, &["checkout", "-q", "-b", "topic"]);
        let branch_sha = commit_file(&repo, "feature.txt", "feature\n", "branch feature");
        git(&repo, &["checkout", "-q", &base_branch]);
        for index in 0..2 {
            commit_huge_file(
                &repo,
                &format!("big-{index}.txt"),
                index,
                &format!("big {index}"),
            );
        }
        let main_sha = commit_file(&repo, "feature.txt", "feature\n", "squash feature");
        let repo_root = locate_worktree(&repo)
            .unwrap()
            .common_dir
            .display()
            .to_string();
        let db = open_test_db(dir.path());
        record_source(
            &db,
            &repo_root,
            &repo,
            &branch_sha,
            "sess-huge",
            "topic",
            100,
        );
        let progress_key = format!("{RECONCILE_PROGRESS_KEY_PREFIX}{repo_root}");
        let marker_key = format!("{RECONCILE_HEAD_KEY_PREFIX}{repo_root}");
        reset_patch_id_call_count();
        // Two huge commits make the single top-level batch exceed the 4 MiB
        // cap and bisect; allow only two git-log attempts in the first slice.
        let first = reconcile_aliases_with_budget(
            &db,
            Instant::now() + Duration::from_secs(30),
            Duration::from_millis(1),
            None,
            Some(2),
        )
        .unwrap();
        assert_eq!(first, 0);
        let raw = db.agent_repo().meta_get(&progress_key).unwrap().unwrap();
        let progress: ReconcileProgress = serde_json::from_str(&raw).unwrap();
        assert_eq!(progress.next_index, 2);
        assert_eq!(db.agent_repo().meta_get(&marker_key).unwrap(), None);

        let second = reconcile_aliases_with_budget(
            &db,
            Instant::now() + Duration::from_secs(30),
            Duration::from_secs(1),
            None,
            None,
        )
        .unwrap();
        assert_eq!(second, 1);
        assert_eq!(
            patch_id_call_count(),
            3,
            "one witness call plus one patch-id call per completed half, no repeats"
        );
        assert_eq!(db.agent_repo().meta_get(&progress_key).unwrap(), None);
        let alias = db
            .agent_repo()
            .attribution(&repo_root, &main_sha)
            .unwrap()
            .unwrap();
        assert_eq!(alias.alias_of.as_deref(), Some(branch_sha.as_str()));
    }
}
