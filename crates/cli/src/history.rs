//! Local agent transcript history.
//!
//! Read-only scan of the transcript files and usage databases the agents
//! already write: `~/.claude/projects`, `~/.codex/{sessions,archived_sessions}`,
//! `~/.omp/stats.db` plus `~/.omp/agent/sessions` for omp sessions the
//! rollup has not landed yet, and
//! `~/.local/share/goose/sessions/sessions.db`. Only
//! the head of each transcript is read for the session title, working
//! directory and metadata; usage is read from each source's own store. Nothing
//! is copied or modified.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{BufRead, BufReader, Read as _, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Local;
use serde::{Deserialize, Serialize};

use crate::history_sources::{
    ClaudeUsageState, ClineSession, ClineToday, GooseSession, GooseToday, MagpieUsageState,
    OmpSession, OmpToday, OpenCodeSession, OpenCodeToday, cline_rows, codex_usage, goose_rows,
    omp_rows, opencode_rows, read_omp_head,
};
use crate::render::sanitize_terminal_text;

/// The agents whose transcripts and usage stores the history scan reads.
///
/// Internal dispatch uses this enum so adding a source is a
/// compiler-checked change: every `match` must name the new variant.
/// The serialized/public `HistorySession::agent` field stays a string
/// (it crosses the JSON boundary to the panel), produced via `as_str`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentKind {
    Claude,
    Codex,
    Omp,
    Goose,
    Grok,
    Droid,
    OpenCode,
    Cline,
}

impl AgentKind {
    /// The stable key used in `HistorySession::agent`, logo tables, and
    /// cross-process matching against live panes.
    pub fn as_str(self) -> &'static str {
        match self {
            AgentKind::Claude => "claude",
            AgentKind::Codex => "codex",
            AgentKind::Omp => "omp",
            AgentKind::Goose => "goose",
            AgentKind::Grok => "grok",
            AgentKind::Droid => "droid",
            AgentKind::OpenCode => "opencode",
            AgentKind::Cline => "cline",
        }
    }

    /// Parse a stored agent key. Unknown keys (a cache or feed written by a
    /// newer release) map to `None` so callers skip them instead of
    /// mis-dispatching to a default.
    pub fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "claude" => AgentKind::Claude,
            "codex" => AgentKind::Codex,
            "omp" => AgentKind::Omp,
            "goose" => AgentKind::Goose,
            "grok" => AgentKind::Grok,
            "droid" => AgentKind::Droid,
            "opencode" => AgentKind::OpenCode,
            "cline" => AgentKind::Cline,
            _ => return None,
        })
    }
}

/// One earlier agent session found on disk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistorySession {
    /// Transcript session id (file stem, Codex meta id, omp session path, or
    /// goose session id).
    pub id: String,
    /// `claude`, `codex`, `omp`, or `goose`.
    pub agent: String,
    /// Working directory recorded in the transcript, when available.
    pub cwd: Option<String>,
    /// The first user prompt, cleaned and shortened for a list row.
    pub title: String,
    /// File modification time as Unix seconds.
    pub last_active: u64,
    /// Total tokens used by the session when the source records usage.
    #[serde(default)]
    pub tokens: u64,
    /// Real recorded cost in dollars when the source records it (omp only).
    #[serde(default)]
    pub cost: Option<f64>,
    /// Model label for display: the agent's own recorded model, or the one
    /// served by the magpie gateway when its usage log covers the session.
    #[serde(default)]
    pub model: Option<String>,
}

/// One agent's today usage with per-session costs already priority-resolved.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentUsageToday {
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub tokens: u64,
    #[serde(default)]
    pub cost: f64,
}

/// Aggregate usage over all of today's sessions across every source.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TodaySummary {
    #[serde(default)]
    pub sessions: usize,
    #[serde(default)]
    pub tokens: u64,
    #[serde(default)]
    pub cost: Option<f64>,
    /// Magpie gateway credits spent today, when any were recorded.
    #[serde(default)]
    pub magpie_credits: Option<f64>,
    #[serde(default)]
    pub agents: usize,
    /// Per-agent today usage, sorted by cost then tokens, zero rows dropped.
    #[serde(default)]
    pub per_agent: Vec<AgentUsageToday>,
}

/// The displayed rows together with the today summary.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryFeed {
    #[serde(default)]
    pub rows: Vec<HistorySession>,
    #[serde(default)]
    pub today: TodaySummary,
}

/// Explicit roots for one scan, so tests never touch the real home directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRoots {
    pub claude_projects: PathBuf,
    pub codex_home: PathBuf,
    /// Directory containing `stats.db`.
    pub omp_home: PathBuf,
    /// Full path to the goose sessions database.
    pub goose_db: PathBuf,
    /// Directory containing grok session directories.
    pub grok_sessions: PathBuf,
    /// Directory containing droid transcript files.
    pub droid_sessions: PathBuf,
    /// Full path to the opencode sessions database.
    pub opencode_db: PathBuf,
    /// Full path to the cline sessions database.
    pub cline_db: PathBuf,
    /// Full path to the magpie gateway request log.
    pub magpie_usage: PathBuf,
}

impl HistoryRoots {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        claude_projects: PathBuf,
        codex_home: PathBuf,
        omp_home: PathBuf,
        goose_db: PathBuf,
        grok_sessions: PathBuf,
        droid_sessions: PathBuf,
        opencode_db: PathBuf,
        cline_db: PathBuf,
        magpie_usage: PathBuf,
    ) -> Self {
        Self {
            claude_projects,
            codex_home,
            omp_home,
            goose_db,
            grok_sessions,
            droid_sessions,
            opencode_db,
            cline_db,
            magpie_usage,
        }
    }

    pub fn default_roots() -> Self {
        let home = home_dir();
        Self {
            claude_projects: claude_projects_dir(&home),
            codex_home: codex_home(&home),
            omp_home: home.join(".omp"),
            goose_db: home
                .join(".local")
                .join("share")
                .join("goose")
                .join("sessions")
                .join("sessions.db"),
            grok_sessions: home.join(".grok").join("sessions"),
            droid_sessions: home.join(".factory").join("sessions"),
            opencode_db: home
                .join(".local")
                .join("share")
                .join("opencode")
                .join("opencode.db"),
            cline_db: home
                .join(".cline")
                .join("data")
                .join("db")
                .join("sessions.db"),
            magpie_usage: home.join(".config").join("magpie").join("usage.jsonl"),
        }
    }
}

const TITLE_LIMIT: usize = 160;
/// Head-scan window. Must clear early attachment/api-request-blob lines,
/// which can push the first `ai-title` entry past the first few hundred
/// KiB of a transcript.
const HEAD_BYTES: usize = 2 * 1024 * 1024;
const HEAD_LINES: usize = 600;
/// A single transcript line over this size is an attachment or
/// api-request-blob, never a title/cwd/model source; skip parsing it.
const HEAD_LINE_SKIP: usize = 128 * 1024;

type FileCandidate = (PathBuf, String, u64, u64);

/// Recent Claude Code, Codex, omp, and Goose transcripts, newest first.
pub fn recent_sessions(limit: usize) -> Vec<HistorySession> {
    recent_history(limit).rows
}

/// Recent sessions plus today's aggregate usage.
///
/// The one-shot CLI path: load the persisted incremental state (magpie
/// offset, claude transcript positions, parsed heads), scan, and save it
/// back — a cold invocation reads only what changed since the last one
/// instead of re-parsing a 200+ MB usage log from byte zero.
pub fn recent_history(limit: usize) -> HistoryFeed {
    let dir = crate::data_dir();
    let mut cache = HistoryCache::load(&dir);
    let feed = cache.history_in(&HistoryRoots::default_roots(), limit, today_start_secs());
    cache.save(&dir);
    feed
}

/// Testable form: scan explicit roots with a caller-supplied local-day start.
pub fn history_in(roots: &HistoryRoots, limit: usize, today_start: u64) -> HistoryFeed {
    HistoryCache::new().history_in(roots, limit, today_start)
}

/// Per-file and per-database cache for repeated background scans. Transcript
/// heads are parsed once and reused until `(path, mtime, size)` changes;
/// usage parsers are only run for changed files/databases.
type UsageDbKey = (u64, u64, u64);
type OmpCacheEntry = (UsageDbKey, (Vec<OmpSession>, OmpToday));
type GooseCacheEntry = (UsageDbKey, (Vec<GooseSession>, GooseToday));
type OpenCodeCacheEntry = (UsageDbKey, (Vec<OpenCodeSession>, OpenCodeToday));
type ClineCacheEntry = (UsageDbKey, (Vec<ClineSession>, ClineToday));

/// One usage-database source's contribution to a scan: rows already shaped
/// as `HistorySession`s, plus its own today totals.
///
/// `cost` is `None` when the source does not record native cost at all
/// (goose, cline), `Some(0.0)` when it records cost but today's is zero —
/// `TodaySummary::cost` distinguishes the two.
struct SourceScan {
    rows: Vec<HistorySession>,
    today: SourceToday,
}

struct SourceToday {
    sessions: usize,
    tokens: u64,
    /// Some(cost) when the source records native cost, else None.
    cost: Option<f64>,
}

#[derive(Default)]
pub struct HistoryCache {
    parsed: HashMap<(PathBuf, u64, u64), Option<HistorySession>>,
    codex_tokens: HashMap<(PathBuf, u64, u64), Option<u64>>,
    claude_usage: HashMap<PathBuf, ClaudeUsageState>,
    omp_cache: Option<OmpCacheEntry>,
    goose_cache: Option<GooseCacheEntry>,
    opencode_cache: Option<OpenCodeCacheEntry>,
    cline_cache: Option<ClineCacheEntry>,
    magpie: MagpieUsageState,
}

/// What one cold CLI invocation persists for the next one: the incremental
/// positions that make a from-scratch scan expensive. The magpie state holds
/// its own (mtime, size, offset) identity and re-validates on update, as
/// does each claude transcript state; the parsed heads are keyed by
/// (path, mtime, size) exactly like the in-memory map. The SQLite-driven
/// sources (omp, goose, opencode, cline) stay out — their rebuild is cheap
/// and drift-tolerant already.
#[derive(Serialize, Deserialize, Default)]
struct DiskHistoryCache {
    magpie: MagpieUsageState,
    claude_usage: HashMap<PathBuf, ClaudeUsageState>,
    heads: Vec<((PathBuf, u64, u64), Option<HistorySession>)>,
}

impl HistoryCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Load the persisted incremental state, or default when there is none
    /// a caller can trust (missing, unreadable, or a shape this release
    /// does not understand — one skipped cache never breaks a scan).
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("history-cache.json");
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        let Ok(disk) = serde_json::from_str::<DiskHistoryCache>(&text) else {
            return Self::default();
        };
        Self {
            parsed: disk.heads.into_iter().collect(),
            claude_usage: disk.claude_usage,
            magpie: disk.magpie,
            ..Self::default()
        }
    }

    /// Persist the incremental state for the next cold scan. Best effort:
    /// a write that cannot happen prints nothing and loses only speed —
    /// the next invocation re-reads from byte zero, exactly like today.
    pub fn save(&self, dir: &Path) {
        let path = dir.join("history-cache.json");
        let Some(parent) = path.parent() else {
            return;
        };
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
        let disk = DiskHistoryCache {
            magpie: self.magpie.clone(),
            claude_usage: self.claude_usage.clone(),
            heads: self
                .parsed
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        };
        let Ok(text) = serde_json::to_string(&disk) else {
            return;
        };
        // Same-file rename: a concurrent panel scanner writing the same
        // cache never leaves a half-written JSON behind.
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, &text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    /// Scan the default roots.
    pub fn recent_history(&mut self, limit: usize) -> HistoryFeed {
        let roots = HistoryRoots::default_roots();
        self.history_in(&roots, limit, today_start_secs())
    }

    /// Scan explicit roots with a caller-supplied day boundary.
    pub fn history_in(
        &mut self,
        roots: &HistoryRoots,
        limit: usize,
        today_start: u64,
    ) -> HistoryFeed {
        let files = candidate_files(roots);
        self.history_with_files(roots, files, limit, today_start)
    }

    fn history_with_files(
        &mut self,
        roots: &HistoryRoots,
        files: Vec<FileCandidate>,
        limit: usize,
        today_start: u64,
    ) -> HistoryFeed {
        self.retain_files(&files);
        let scans = self.scan_sources(roots, today_start);
        let (magpie_mtime, magpie_size) = meta_stats(&roots.magpie_usage);
        self.magpie
            .update(&roots.magpie_usage, magpie_mtime, magpie_size);
        let magpie_credits = self.magpie.credits_on_day(today_start);
        let magpie_agent_credits = self.magpie.credits_on_day_by_agent(today_start);
        let today = self.today_summary(
            &files,
            &scans,
            magpie_credits,
            &magpie_agent_credits,
            today_start,
        );
        let mut rows = self.select_rows(files, &scans, limit);
        for row in &mut rows {
            apply_magpie_usage(row, &self.magpie);
        }
        HistoryFeed { rows, today }
    }

    /// Scan every usage-database source once. Each source folds into the
    /// shared `SourceScan` shape: ready rows plus a today usage summary.
    /// Transcript-file sources are handled through `files`/`parse_head`.
    fn scan_sources(&mut self, roots: &HistoryRoots, today_start: u64) -> Vec<SourceScan> {
        vec![
            self.scan_omp(roots, today_start),
            self.scan_goose(roots, today_start),
            self.scan_opencode(roots, today_start),
            self.scan_cline(roots, today_start),
        ]
    }

    fn retain_files(&mut self, files: &[FileCandidate]) {
        let live: HashSet<(PathBuf, u64, u64)> = files
            .iter()
            .map(|(path, _, modified, size)| (path.clone(), *modified, *size))
            .collect();
        self.parsed.retain(|key, _| live.contains(key));
        self.codex_tokens.retain(|key, _| live.contains(key));
        let live_paths: HashSet<PathBuf> =
            files.iter().map(|(path, _, _, _)| path.clone()).collect();
        self.claude_usage
            .retain(|path, _| live_paths.contains(path));
    }

    fn omp_data(&mut self, roots: &HistoryRoots, today_start: u64) -> (Vec<OmpSession>, OmpToday) {
        let db_path = roots.omp_home.join("stats.db");
        let key = db_key(&db_path, today_start);
        if let Some((cached_key, value)) = &self.omp_cache
            && *cached_key == key
        {
            return value.clone();
        }
        let value = omp_rows(&db_path, today_start);
        self.omp_cache = Some((key, value.clone()));
        value
    }

    fn goose_data(
        &mut self,
        roots: &HistoryRoots,
        today_start: u64,
    ) -> (Vec<GooseSession>, GooseToday) {
        let key = db_key(&roots.goose_db, today_start);
        if let Some((cached_key, value)) = &self.goose_cache
            && *cached_key == key
        {
            return value.clone();
        }
        let value = goose_rows(&roots.goose_db, today_start);
        self.goose_cache = Some((key, value.clone()));
        value
    }

    fn opencode_data(
        &mut self,
        roots: &HistoryRoots,
        today_start: u64,
    ) -> (Vec<OpenCodeSession>, OpenCodeToday) {
        let key = db_key(&roots.opencode_db, today_start);
        if let Some((cached_key, value)) = &self.opencode_cache
            && *cached_key == key
        {
            return value.clone();
        }
        let value = opencode_rows(&roots.opencode_db, today_start);
        self.opencode_cache = Some((key, value.clone()));
        value
    }

    fn cline_data(
        &mut self,
        roots: &HistoryRoots,
        today_start: u64,
    ) -> (Vec<ClineSession>, ClineToday) {
        let key = db_key(&roots.cline_db, today_start);
        if let Some((cached_key, value)) = &self.cline_cache
            && *cached_key == key
        {
            return value.clone();
        }
        let value = cline_rows(&roots.cline_db, today_start);
        self.cline_cache = Some((key, value.clone()));
        value
    }

    /// omp rollup rows plus live sessions the rollup has not landed yet (omp
    /// writes the rollup when a session ends, so without this the panel
    /// shows no HISTORY row — and no model sub-row — for a running agent).
    fn scan_omp(&mut self, roots: &HistoryRoots, today_start: u64) -> SourceScan {
        let (data, today) = self.omp_data(roots, today_start);
        let mut rows: Vec<HistorySession> = data
            .iter()
            .map(|row| {
                let head = read_omp_head(Path::new(&row.session_file));
                let title = head
                    .title
                    .unwrap_or_else(|| omp_fallback_title(&row.session_file));
                HistorySession {
                    id: row.session_file.clone(),
                    agent: AgentKind::Omp.as_str().to_string(),
                    cwd: head.cwd,
                    title,
                    last_active: row.last_active,
                    tokens: row.tokens,
                    cost: Some(row.cost),
                    model: row.models.as_deref().and_then(omp_model),
                }
            })
            .collect();
        rows.extend(omp_live_transcripts(&roots.omp_home, &data));
        SourceScan {
            rows,
            today: SourceToday {
                sessions: today.sessions,
                tokens: today.tokens,
                // omp always records cost; a zero is real, not absent.
                cost: Some(today.cost),
            },
        }
    }

    fn scan_goose(&mut self, roots: &HistoryRoots, today_start: u64) -> SourceScan {
        let (data, today) = self.goose_data(roots, today_start);
        let rows: Vec<HistorySession> = data
            .iter()
            .map(|row| HistorySession {
                id: row.id.clone(),
                agent: AgentKind::Goose.as_str().to_string(),
                cwd: row.cwd.clone(),
                title: row.title.clone(),
                last_active: row.last_active,
                tokens: row.tokens,
                cost: None,
                model: row.model.as_deref().and_then(clean_model),
            })
            .collect();
        SourceScan {
            rows,
            today: SourceToday {
                sessions: today.sessions,
                tokens: today.tokens,
                cost: None,
            },
        }
    }

    fn scan_opencode(&mut self, roots: &HistoryRoots, today_start: u64) -> SourceScan {
        let (data, today) = self.opencode_data(roots, today_start);
        let rows: Vec<HistorySession> = data
            .iter()
            .map(|row| HistorySession {
                id: row.id.clone(),
                agent: AgentKind::OpenCode.as_str().to_string(),
                cwd: row.cwd.clone(),
                title: row.title.clone(),
                last_active: row.last_active,
                tokens: row.tokens,
                cost: row.cost,
                model: row.model.as_deref().and_then(clean_model),
            })
            .collect();
        SourceScan {
            rows,
            today: SourceToday {
                sessions: today.sessions,
                tokens: today.tokens,
                cost: Some(today.cost),
            },
        }
    }

    fn scan_cline(&mut self, roots: &HistoryRoots, today_start: u64) -> SourceScan {
        let (data, today) = self.cline_data(roots, today_start);
        let rows: Vec<HistorySession> = data
            .iter()
            .map(|row| HistorySession {
                id: row.id.clone(),
                agent: AgentKind::Cline.as_str().to_string(),
                cwd: row.cwd.clone(),
                title: row.title.clone(),
                last_active: row.last_active,
                tokens: 0,
                cost: None,
                model: row.model.as_deref().and_then(clean_model),
            })
            .collect();
        SourceScan {
            rows,
            today: SourceToday {
                sessions: today.sessions,
                tokens: 0,
                cost: None,
            },
        }
    }

    fn file_tokens(&mut self, agent: &str, path: &Path, modified: u64, size: u64) -> Option<u64> {
        match AgentKind::from_key(agent)? {
            AgentKind::Codex => {
                let key = (path.to_path_buf(), modified, size);
                if let Some(value) = self.codex_tokens.get(&key) {
                    return *value;
                }
                let value = codex_usage(path);
                self.codex_tokens.insert(key, value);
                value
            }
            AgentKind::Claude => {
                let state = self.claude_usage.entry(path.to_path_buf()).or_default();
                Some(state.update(path, modified, size))
            }
            // These sources report usage through their own rows, not the
            // transcript files themselves.
            AgentKind::Omp
            | AgentKind::Goose
            | AgentKind::Grok
            | AgentKind::Droid
            | AgentKind::OpenCode
            | AgentKind::Cline => None,
        }
    }

    fn today_summary(
        &mut self,
        files: &[FileCandidate],
        scans: &[SourceScan],
        magpie_credits: f64,
        magpie_agent_credits: &HashMap<String, f64>,
        today_start: u64,
    ) -> TodaySummary {
        let mut agents: HashSet<String> = HashSet::new();
        let mut sessions = 0usize;
        let mut tokens = 0u64;
        let mut agent_tokens: HashMap<String, u64> = HashMap::new();
        let mut agent_native_cost: HashMap<String, f64> = HashMap::new();
        for (path, agent, modified, size) in files {
            if modified / 1_000_000_000 < today_start {
                continue;
            }
            sessions += 1;
            agents.insert(agent.clone());
            let file_tokens = self.file_tokens(agent, path, *modified, *size).unwrap_or(0);
            tokens = tokens.saturating_add(file_tokens);
            let entry = agent_tokens.entry(agent.clone()).or_default();
            *entry = entry.saturating_add(file_tokens);
        }
        let mut cost_total = 0.0;
        let mut cost_seen = false;
        for scan in scans {
            let today = &scan.today;
            if today.sessions == 0 {
                continue;
            }
            sessions += today.sessions;
            tokens = tokens.saturating_add(today.tokens);
            // All rows of one scan share the scan's agent key.
            if let Some(agent) = scan.rows.first().map(|row| row.agent.clone()) {
                agents.insert(agent.clone());
                let entry = agent_tokens.entry(agent.clone()).or_default();
                *entry = entry.saturating_add(today.tokens);
                if let Some(cost) = today.cost {
                    // The source records native cost: today's total is
                    // present even at 0.0 (omp writes a real zero, unlike
                    // goose/cline which never record cost).
                    *agent_native_cost.entry(agent).or_default() += cost;
                    cost_total += cost;
                    cost_seen = true;
                }
            }
        }
        TodaySummary {
            sessions,
            tokens,
            cost: cost_seen.then_some(cost_total),
            magpie_credits: (magpie_credits > 0.0).then_some(magpie_credits),
            agents: agents.len(),
            per_agent: per_agent_usage(&agent_tokens, &agent_native_cost, magpie_agent_credits),
        }
    }

    fn select_rows(
        &mut self,
        files: Vec<FileCandidate>,
        scans: &[SourceScan],
        limit: usize,
    ) -> Vec<HistorySession> {
        let mut entries: Vec<Entry> = files
            .into_iter()
            .map(|(path, agent, modified, size)| Entry::File {
                path,
                agent,
                modified,
                size,
            })
            .collect();
        for scan in scans {
            for session in &scan.rows {
                entries.push(Entry::Ready {
                    session: session.clone(),
                    sort_nanos: session.last_active.saturating_mul(1_000_000_000),
                });
            }
        }
        entries.sort_by(|a, b| {
            b.sort_nanos()
                .cmp(&a.sort_nanos())
                .then_with(|| a.sort_id().cmp(&b.sort_id()))
        });
        let agents_present: HashSet<String> = entries
            .iter()
            .map(|entry| entry.agent().to_string())
            .collect();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        let mut found_agents: HashSet<String> = HashSet::new();
        let mut parsed: Vec<HistorySession> = Vec::new();
        for entry in entries {
            if parsed.len() >= limit
                && agents_present
                    .iter()
                    .all(|agent| found_agents.contains(agent))
            {
                break;
            }
            let mut session = match entry {
                Entry::File {
                    path,
                    agent,
                    modified,
                    size,
                } => {
                    let key = (path.clone(), modified, size);
                    let stored = {
                        let entry = self
                            .parsed
                            .entry(key)
                            .or_insert_with(|| parse_head(&path, &agent, modified));
                        entry.clone()
                    };
                    let Some(mut session) = stored else {
                        continue;
                    };
                    session.tokens = self.file_tokens(&agent, &path, modified, size).unwrap_or(0);
                    session.cost = None;
                    session
                }
                Entry::Ready { session, .. } => session,
            };
            if !seen.insert((session.agent.clone(), session.id.clone())) {
                continue;
            }
            if session.title.is_empty() {
                session.title = sanitize_terminal_text(&session.id);
            }
            found_agents.insert(session.agent.clone());
            parsed.push(session);
        }
        let mut chosen: Vec<usize> = (0..parsed.len().min(limit)).collect();
        for index in limit..parsed.len() {
            let agent = parsed[index].agent.as_str();
            if chosen.iter().any(|&i| parsed[i].agent.as_str() == agent) {
                continue;
            }
            let Some(pos) = chosen.iter().rposition(|&i| {
                chosen
                    .iter()
                    .filter(|&&j| parsed[j].agent == parsed[i].agent)
                    .count()
                    > 1
            }) else {
                continue;
            };
            chosen.remove(pos);
            chosen.push(index);
        }
        chosen.sort_unstable();
        chosen
            .into_iter()
            .map(|index| parsed[index].clone())
            .collect()
    }
}

enum Entry {
    File {
        path: PathBuf,
        agent: String,
        modified: u64,
        size: u64,
    },
    Ready {
        session: HistorySession,
        sort_nanos: u64,
    },
}

impl Entry {
    fn sort_nanos(&self) -> u64 {
        match self {
            Entry::File { modified, .. } => *modified,
            Entry::Ready { sort_nanos, .. } => *sort_nanos,
        }
    }

    fn sort_id(&self) -> String {
        match self {
            Entry::File { path, .. } => path.to_string_lossy().to_string(),
            Entry::Ready { session, .. } => session.id.clone(),
        }
    }

    fn agent(&self) -> &str {
        match self {
            Entry::File { agent, .. } => agent,
            Entry::Ready { session, .. } => &session.agent,
        }
    }
}

fn omp_fallback_title(session_file: &str) -> String {
    let stem = Path::new(session_file)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .unwrap_or(session_file);
    clip_title(&clean_text(stem))
}

fn db_key(db_path: &Path, today_start: u64) -> (u64, u64, u64) {
    let (mtime_nanos, size) = meta_stats(db_path);
    (mtime_nanos, size, today_start)
}

fn meta_stats(path: &Path) -> (u64, u64) {
    let Ok(meta) = std::fs::metadata(path) else {
        return (0, 0);
    };
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    (modified, meta.len())
}

fn candidate_files(roots: &HistoryRoots) -> Vec<FileCandidate> {
    let mut candidates = Vec::new();
    collect_files(
        &roots.claude_projects,
        &mut candidates,
        &|name| name.ends_with(".jsonl") && !name.ends_with(".part"),
        AgentKind::Claude,
    );
    for folder in ["sessions", "archived_sessions"] {
        collect_files(
            &roots.codex_home.join(folder),
            &mut candidates,
            &|name| name.starts_with("rollout-") && name.ends_with(".jsonl"),
            AgentKind::Codex,
        );
    }
    collect_files(
        &roots.grok_sessions,
        &mut candidates,
        &|name| name == "summary.json",
        AgentKind::Grok,
    );
    collect_files(
        &roots.droid_sessions,
        &mut candidates,
        &|name| name.ends_with(".jsonl"),
        AgentKind::Droid,
    );
    candidates
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HistoryFingerprint {
    files: u64,
    max_modified_nanos: u64,
    sum_modified_nanos: u64,
    sum_sizes: u64,
    omp_mtime_nanos: u64,
    omp_size: u64,
    goose_mtime_nanos: u64,
    goose_size: u64,
    opencode_mtime_nanos: u64,
    opencode_size: u64,
    cline_mtime_nanos: u64,
    cline_size: u64,
    magpie_mtime_nanos: u64,
    magpie_size: u64,
    today_start: u64,
}

fn history_fingerprint(
    candidates: &[FileCandidate],
    roots: &HistoryRoots,
    today_start: u64,
) -> HistoryFingerprint {
    let mut fingerprint = HistoryFingerprint {
        files: 0,
        max_modified_nanos: 0,
        sum_modified_nanos: 0,
        sum_sizes: 0,
        omp_mtime_nanos: 0,
        omp_size: 0,
        goose_mtime_nanos: 0,
        goose_size: 0,
        opencode_mtime_nanos: 0,
        opencode_size: 0,
        cline_mtime_nanos: 0,
        cline_size: 0,
        magpie_mtime_nanos: 0,
        magpie_size: 0,
        today_start,
    };
    for (_, _, modified, size) in candidates {
        fingerprint.files += 1;
        fingerprint.max_modified_nanos = fingerprint.max_modified_nanos.max(*modified);
        fingerprint.sum_modified_nanos = fingerprint.sum_modified_nanos.wrapping_add(*modified);
        fingerprint.sum_sizes = fingerprint.sum_sizes.wrapping_add(*size);
    }
    let omp_path = roots.omp_home.join("stats.db");
    (fingerprint.omp_mtime_nanos, fingerprint.omp_size) = meta_stats(&omp_path);
    (fingerprint.goose_mtime_nanos, fingerprint.goose_size) = meta_stats(&roots.goose_db);
    (fingerprint.opencode_mtime_nanos, fingerprint.opencode_size) = meta_stats(&roots.opencode_db);
    (fingerprint.cline_mtime_nanos, fingerprint.cline_size) = meta_stats(&roots.cline_db);
    (fingerprint.magpie_mtime_nanos, fingerprint.magpie_size) = meta_stats(&roots.magpie_usage);
    fingerprint
}

/// Background scanner that only reparses transcripts when their metadata
/// changed, with a 60-second fallback for filesystems with coarse mtimes.
#[derive(Default)]
pub struct HistoryScanner {
    cache: HistoryCache,
    last_fingerprint: Option<HistoryFingerprint>,
    last_scan: Option<Instant>,
}

impl HistoryScanner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Scan the default roots when the fingerprint changed or 60 seconds have
    /// elapsed since the last scan. Returns `None` when no scan ran.
    pub fn recent_history(&mut self, limit: usize) -> Option<HistoryFeed> {
        let roots = HistoryRoots::default_roots();
        let now = Instant::now();
        let force = self
            .last_scan
            .is_none_or(|last| now.duration_since(last) >= std::time::Duration::from_secs(60));
        self.scan_in(&roots, limit, now, today_start_secs(), force)
    }

    fn scan_in(
        &mut self,
        roots: &HistoryRoots,
        limit: usize,
        now: Instant,
        today_start: u64,
        force: bool,
    ) -> Option<HistoryFeed> {
        let files = candidate_files(roots);
        let fingerprint = history_fingerprint(&files, roots, today_start);
        if !force && self.last_fingerprint == Some(fingerprint) {
            return None;
        }
        let feed = self
            .cache
            .history_with_files(roots, files, limit, today_start);
        self.last_fingerprint = Some(fingerprint);
        self.last_scan = Some(now);
        Some(feed)
    }
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_default()
}

fn claude_projects_dir(home: &Path) -> PathBuf {
    let base = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"));
    base.join("projects")
}

fn codex_home(home: &Path) -> PathBuf {
    if let Some(dir) = std::env::var_os("CODEX_HOME") {
        return PathBuf::from(dir);
    }
    home.join(".codex")
}

/// Local midnight of today as Unix seconds, for the `today` summary.
pub(crate) fn today_start_secs() -> u64 {
    crate::history_sources::local_day_start_secs(Local::now().timestamp()).unwrap_or(0)
}

/// Session key for joining a history row to the magpie gateway log: the last
/// UUID embedded in the row id, or the id itself when it has none. omp rows
/// carry the session file path, whose file or directory name embeds the
/// native session UUID.
fn magpie_key(id: &str) -> &str {
    let bytes = id.as_bytes();
    if bytes.len() >= 36 {
        for start in (0..=bytes.len() - 36).rev() {
            let candidate = &bytes[start..start + 36];
            let is_uuid = candidate
                .iter()
                .enumerate()
                .all(|(index, byte)| match index {
                    8 | 13 | 18 | 23 => *byte == b'-',
                    _ => byte.is_ascii_hexdigit(),
                });
            if is_uuid {
                return &id[start..start + 36];
            }
        }
    }
    id
}

fn per_agent_usage(
    tokens: &HashMap<String, u64>,
    native_cost: &HashMap<String, f64>,
    magpie_credits: &HashMap<String, f64>,
) -> Vec<AgentUsageToday> {
    let mut agents: HashSet<&str> = tokens.keys().map(String::as_str).collect();
    agents.extend(native_cost.keys().map(String::as_str));
    for (agent, credits) in magpie_credits {
        if *credits > 0.0 {
            agents.insert(agent);
        }
    }
    let mut rows: Vec<AgentUsageToday> = agents
        .into_iter()
        .filter_map(|agent| {
            let tokens = tokens.get(agent).copied().unwrap_or(0);
            let native = native_cost.get(agent).copied().unwrap_or(0.0);
            let cost = magpie_credits
                .get(agent)
                .copied()
                .filter(|credits| *credits > 0.0)
                .unwrap_or(native);
            (tokens > 0 || cost > 0.0).then_some(AgentUsageToday {
                agent: agent.to_string(),
                tokens,
                cost,
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        b.cost
            .total_cmp(&a.cost)
            .then_with(|| b.tokens.cmp(&a.tokens))
            .then_with(|| a.agent.cmp(&b.agent))
    });
    rows
}

/// omp sessions whose transcript is not in the rollup yet. omp writes its
/// `session_rollup` row when a session ends, so a live omp pane has no
/// rollup row at all — the transcript's own head carries the title, cwd
/// and current model instead, and usage stays zero until the rollup lands.
/// Newest 200 transcripts by mtime; already-rolled-up files are skipped so
/// the rollup row (with tokens and cost) always wins.
fn omp_live_transcripts(omp_home: &Path, rollup: &[OmpSession]) -> Vec<HistorySession> {
    let sessions_dir = omp_home.join("agent").join("sessions");
    if !sessions_dir.is_dir() {
        return Vec::new();
    }
    let mut files: Vec<FileCandidate> = Vec::new();
    collect_files(
        &sessions_dir,
        &mut files,
        &|name: &str| name.ends_with(".jsonl"),
        AgentKind::Omp,
    );
    files.sort_by_key(|file| std::cmp::Reverse(file.2));
    files.truncate(200);
    let rolled_up: HashSet<&str> = rollup.iter().map(|row| row.session_file.as_str()).collect();
    let mut out = Vec::new();
    for (path, _, modified, _) in files {
        let Some(path_str) = path.to_str() else {
            continue;
        };
        if rolled_up.contains(path_str) {
            continue;
        }
        let head = read_omp_head(&path);
        let title = head.title.unwrap_or_else(|| omp_fallback_title(path_str));
        out.push(HistorySession {
            id: path_str.to_string(),
            agent: AgentKind::Omp.as_str().to_string(),
            cwd: head.cwd,
            title,
            last_active: modified / 1_000_000_000,
            tokens: 0,
            cost: None,
            model: head.model.as_deref().and_then(clean_model),
        });
    }
    out
}

fn apply_magpie_usage(row: &mut HistorySession, magpie: &MagpieUsageState) {
    let Some(usage) = magpie.session(magpie_key(&row.id)) else {
        return;
    };
    if row.tokens == 0 {
        row.tokens = usage.tokens;
    }
    if usage.credits > 0.0 {
        row.cost = Some(usage.credits);
    }
    if let Some(model) = &usage.served_model {
        row.model = Some(model.clone());
    }
}

fn collect_files(
    root: &Path,
    out: &mut Vec<FileCandidate>,
    keep: &dyn Fn(&str) -> bool,
    agent: AgentKind,
) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && (name == "node_modules" || name == ".git")
            {
                continue;
            }
            collect_files(&path, out, keep, agent);
        } else if meta.is_file() {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if keep(name) {
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0);
                out.push((path, agent.as_str().to_string(), modified, meta.len()));
            }
        }
    }
}

/// Read one newline-terminated line, copying at most `max` bytes of it.
///
/// Transcript heads are full of attachment and api-request-blob lines that
/// can dwarf the whole head window; `read_line` would copy every one of
/// them into memory before the caller could skip it. This reads from the
/// BufReader's internal buffer and accumulates only until the line is
/// known to exceed `max` — from there the rest of the line is consumed
/// without storing. `bytes` is cleared per call and holds the full line
/// (newline included) when it fit; a skipped line leaves it empty. The
/// byte count returned is the line's full length either way, and a line
/// cut short by EOF is returned like `read_line` returns it.
fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    bytes: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<usize> {
    bytes.clear();
    let mut consumed = 0usize;
    loop {
        let chunk = match reader.fill_buf() {
            Ok(chunk) => chunk,
            // A line cut short by an error keeps what it read; a line cut
            // by EOF the same. The byte count says how much of the line
            // was seen either way.
            Err(_) if consumed > 0 => return Ok(consumed),
            Err(e) => return Err(e),
        };
        if chunk.is_empty() {
            return Ok(consumed);
        }
        // Copy inside the borrow; consume only after it ends.
        let (advance, end_of_line) = match chunk.iter().position(|byte| *byte == b'\n') {
            Some(pos) => {
                if consumed + pos < max {
                    bytes.extend_from_slice(&chunk[..pos + 1]);
                } else {
                    bytes.clear();
                }
                (pos + 1, true)
            }
            None => {
                if consumed + chunk.len() > max {
                    bytes.clear();
                } else {
                    bytes.extend_from_slice(chunk);
                }
                (chunk.len(), false)
            }
        };
        reader.consume(advance);
        consumed += advance;
        if end_of_line {
            return Ok(consumed);
        }
    }
}

fn parse_head(path: &Path, agent: &str, modified_nanos: u64) -> Option<HistorySession> {
    let kind = AgentKind::from_key(agent)?;
    if kind == AgentKind::Grok {
        return parse_grok_head(path, modified_nanos);
    }
    if kind == AgentKind::Droid {
        return parse_droid_head(path, modified_nanos);
    }
    // The remaining file-head sources are jsonl transcripts with
    // per-agent key layouts.
    debug_assert!(matches!(kind, AgentKind::Claude | AgentKind::Codex));
    let file = std::fs::File::open(path).ok()?;
    let mut reader = BufReader::new(file.take(HEAD_BYTES as u64));
    let stem = path.file_stem()?.to_string_lossy().to_string();
    let mut id = if kind == AgentKind::Claude {
        stem
    } else {
        codex_session_id(&stem)
    };
    let mut cwd: Option<String> = None;
    let mut title = String::new();
    let mut custom_title: Option<String> = None;
    let mut model: Option<String> = None;
    let mut codex_subagent = false;
    let is_claude = kind == AgentKind::Claude;
    let mut lines = 0usize;
    let mut line_bytes: Vec<u8> = Vec::new();
    loop {
        let n = read_line_bounded(&mut reader, &mut line_bytes, HEAD_LINE_SKIP).ok()?;
        if n == 0 {
            break;
        }
        lines += 1;
        if lines > HEAD_LINES {
            break;
        }
        if line_bytes.is_empty() {
            // A blob line over the copy limit: consumed, never stored.
            continue;
        }
        let line = String::from_utf8_lossy(&line_bytes);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        let kind = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if is_claude {
            if let Some(c) = value.get("cwd").and_then(|v| v.as_str())
                && cwd.is_none()
                && !c.is_empty()
            {
                cwd = Some(c.to_string());
            }
            match kind {
                "custom-title" => {
                    if let Some(t) = value.get("customTitle").and_then(|v| v.as_str())
                        && !t.trim().is_empty()
                    {
                        custom_title = Some(clean_text(t));
                    }
                }
                "ai-title" => {
                    if custom_title.is_none()
                        && let Some(t) = value.get("aiTitle").and_then(|v| v.as_str())
                        && !t.trim().is_empty()
                    {
                        custom_title = Some(clean_text(t));
                    }
                }
                "user" => {
                    if value.get("isSidechain").and_then(|v| v.as_bool()) == Some(true)
                        || value.get("isMeta").and_then(|v| v.as_bool()) == Some(true)
                        || value.get("isCompactSummary").and_then(|v| v.as_bool()) == Some(true)
                    {
                        continue;
                    }
                    if title.is_empty() {
                        let text = value
                            .get("message")
                            .and_then(|m| m.get("content"))
                            .map(content_text)
                            .unwrap_or_default();
                        let text = clean_text(&text);
                        if usable_prompt(&text) {
                            title = clip_title(&text);
                        }
                    }
                }
                "assistant" => {
                    // The transcript records the served model on every
                    // assistant message; the first one is enough.
                    if model.is_none()
                        && let Some(raw) = value.pointer("/message/model").and_then(|v| v.as_str())
                    {
                        model = clean_model(raw);
                    }
                }
                _ => {}
            }
        } else {
            if codex_subagent {
                continue;
            }
            if kind == "session_meta" {
                if let Some(payload) = value.get("payload") {
                    if let Some(c) = payload.get("cwd").and_then(|v| v.as_str())
                        && !c.is_empty()
                    {
                        cwd = Some(c.to_string());
                    }
                    if let Some(payload_id) = payload.get("id").and_then(|v| v.as_str())
                        && !payload_id.is_empty()
                    {
                        id = payload_id.to_string();
                    }
                    if payload
                        .get("source")
                        .map(|s| s.get("subagent").is_some())
                        .unwrap_or(false)
                    {
                        codex_subagent = true;
                    }
                }
                continue;
            }
            if kind == "turn_context" {
                // The rollout records the model per turn context; the first
                // one is the session's model.
                if model.is_none()
                    && let Some(raw) = value.pointer("/payload/model").and_then(|v| v.as_str())
                {
                    model = clean_model(raw);
                }
                continue;
            }
            if kind == "response_item" {
                let payload = value.get("payload");
                let item_type = payload.and_then(|p| p.get("type")).and_then(|v| v.as_str());
                let role = payload.and_then(|p| p.get("role")).and_then(|v| v.as_str());
                if item_type == Some("message") && role == Some("user") && title.is_empty() {
                    let text = payload
                        .and_then(|p| p.get("content"))
                        .map(content_text)
                        .unwrap_or_default();
                    let text = clean_text(&text);
                    if usable_prompt(&text) {
                        title = clip_title(&text);
                    }
                }
            }
        }
        if !title.is_empty() && cwd.is_some() && custom_title.is_some() && model.is_some() {
            break;
        }
    }
    if codex_subagent {
        return None;
    }
    let title = custom_title.filter(|t| !t.is_empty()).unwrap_or(title);
    if title.is_empty() {
        return None;
    }
    Some(HistorySession {
        id,
        agent: agent.to_string(),
        cwd,
        title,
        last_active: modified_nanos / 1_000_000_000,
        tokens: 0,
        cost: None,
        model,
    })
}

fn codex_session_id(stem: &str) -> String {
    // rollout-2026-12-17T...-<uuid>; the UUID tail is the session id.
    stem.rsplit('-')
        .next()
        .map(str::to_string)
        .unwrap_or_else(|| stem.to_string())
}

fn parse_grok_head(summary_path: &Path, modified_nanos: u64) -> Option<HistorySession> {
    let file = std::fs::File::open(summary_path).ok()?;
    let mut raw = String::new();
    file.take(HEAD_BYTES as u64).read_to_string(&mut raw).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let session_dir = summary_path.parent()?;
    let id = value
        .pointer("/info/id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .or_else(|| {
            session_dir
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_string)
        })?;
    let cwd = value
        .pointer("/info/cwd")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .or_else(|| {
            session_dir
                .parent()
                .and_then(|dir| dir.file_name())
                .and_then(|name| name.to_str())
                .and_then(percent_decode_path)
                .filter(|text| !text.is_empty())
        });
    let title = ["generated_title", "session_summary"]
        .iter()
        .find_map(|key| {
            value
                .get(*key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(|text| clip_title(&clean_text(text)))
                .filter(|text| !text.is_empty())
        })
        .or_else(|| grok_chat_title(&session_dir.join("chat_history.jsonl")))
        .unwrap_or_else(|| clip_title(&clean_text(&id)));
    let last_active = value
        .get("updated_at")
        .and_then(|v| v.as_str())
        .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        .map(|time| time.timestamp().max(0) as u64)
        .unwrap_or(modified_nanos / 1_000_000_000);
    let model = value
        .get("current_model_id")
        .and_then(|v| v.as_str())
        .and_then(clean_model);
    Some(HistorySession {
        id,
        agent: "grok".to_string(),
        cwd,
        title,
        last_active,
        tokens: 0,
        cost: None,
        model,
    })
}

fn grok_chat_title(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = BufReader::new(file.take(HEAD_BYTES as u64));
    let mut line = String::new();
    for _ in 0..HEAD_LINES {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        if value.get("type").and_then(|v| v.as_str()) != Some("user") {
            continue;
        }
        let text = value.get("content").map(content_text).unwrap_or_default();
        let candidate = if let Some(start) = text.find("<user_query>") {
            let rest = &text[start + "<user_query>".len()..];
            rest.split_once("</user_query>")
                .map(|(inner, _)| inner)
                .unwrap_or(rest)
        } else {
            text.as_str()
        };
        let cleaned = clean_text(candidate);
        if usable_prompt(&cleaned) {
            return Some(clip_title(&cleaned));
        }
    }
    None
}

fn parse_droid_head(path: &Path, modified_nanos: u64) -> Option<HistorySession> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = BufReader::new(file.take(HEAD_BYTES as u64));
    let id = path.file_stem()?.to_string_lossy().to_string();
    let mut cwd: Option<String> = None;
    let mut start_title: Option<String> = None;
    let mut title = String::new();
    let mut line = String::new();
    let mut lines = 0usize;
    loop {
        line.clear();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 {
            break;
        }
        lines += 1;
        if lines > HEAD_LINES {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        match value.get("type").and_then(|v| v.as_str()) {
            Some("session_start") => {
                if cwd.is_none()
                    && let Some(dir) = value.get("cwd").and_then(|v| v.as_str())
                    && !dir.trim().is_empty()
                {
                    cwd = Some(dir.to_string());
                }
                if start_title.is_none()
                    && let Some(raw_title) = value.get("title").and_then(|v| v.as_str())
                {
                    let trimmed_title = raw_title.trim();
                    if !trimmed_title.is_empty() && trimmed_title != "New Session" {
                        let cleaned = clean_text(trimmed_title);
                        if !cleaned.is_empty() {
                            start_title = Some(clip_title(&cleaned));
                        }
                    }
                }
            }
            Some("message")
                if title.is_empty()
                    && value.pointer("/message/role").and_then(|v| v.as_str()) == Some("user") =>
            {
                let text = value
                    .pointer("/message/content")
                    .map(content_text)
                    .unwrap_or_default();
                let cleaned = clean_text(&text);
                if usable_prompt(&cleaned) {
                    title = clip_title(&cleaned);
                }
            }
            _ => {}
        }
        if cwd.is_some() && (start_title.is_some() || !title.is_empty()) {
            break;
        }
    }
    let title = start_title
        .filter(|text| !text.is_empty())
        .or_else(|| (!title.is_empty()).then_some(title))
        .unwrap_or_else(|| clip_title(&clean_text(&id)));
    Some(HistorySession {
        id,
        agent: "droid".to_string(),
        cwd,
        title,
        last_active: modified_nanos / 1_000_000_000,
        tokens: 0,
        cost: None,
        model: None,
    })
}

fn percent_decode_path(raw: &str) -> Option<String> {
    if !raw.contains('%') {
        return Some(raw.to_string());
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = hex_digit(*bytes.get(index + 1)?)?;
            let low = hex_digit(*bytes.get(index + 2)?)?;
            out.push((high << 4) | low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn content_text(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(parts) => parts
            .iter()
            .filter_map(|part| {
                let kind = part.get("type").and_then(|v| v.as_str());
                if matches!(kind, Some("text" | "input_text" | "output_text") | None) {
                    part.get("text").and_then(|v| v.as_str())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Sanitized model label for display rows: trimmed, control-character free,
/// and non-empty, or `None` to omit the field.
fn clean_model(raw: &str) -> Option<String> {
    let text = sanitize_terminal_text(raw.trim());
    (!text.is_empty()).then_some(text)
}

/// The omp rollup records every model used in a session as a comma-separated
/// list; the last entry is the one still in use, so that is the one shown.
fn omp_model(raw: &str) -> Option<String> {
    raw.rsplit(',').find_map(clean_model)
}

pub(crate) fn clean_text(raw: &str) -> String {
    let mut text = raw.to_string();
    while let Some(start) = text.find("<system-reminder") {
        let Some(rel_end) = text[start..].find("</system-reminder>") else {
            break;
        };
        let end = start + rel_end + "</system-reminder>".len();
        text.replace_range(start..end, " ");
    }
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    sanitize_terminal_text(&joined)
}

fn usable_prompt(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with('<')
        && !text.starts_with("[Request interrupted")
        && !text.starts_with("# AGENTS.md")
}

pub(crate) fn clip_title(text: &str) -> String {
    let text = sanitize_terminal_text(text);
    if text.chars().count() <= TITLE_LIMIT {
        return text;
    }
    let mut out: String = text.chars().take(TITLE_LIMIT.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Human age of a history row, matching the panel's tab ages.
pub fn last_active_age(session: &HistorySession, now: u64) -> String {
    crate::panel::format_age(now.saturating_sub(session.last_active))
}

/// History-backed agents and their logos. One table drives both the
/// HistoryFeed-to-logo mapping and the live-program reverse lookup.
const HISTORY_AGENT_LOGOS: &[(AgentKind, crate::icons::WindowLogo)] = &[
    (AgentKind::Claude, crate::icons::WindowLogo::ClaudeCode),
    (AgentKind::Codex, crate::icons::WindowLogo::Codex),
    (AgentKind::Omp, crate::icons::WindowLogo::Omp),
    (AgentKind::Goose, crate::icons::WindowLogo::Goose),
    (AgentKind::Grok, crate::icons::WindowLogo::Grok),
    (AgentKind::Droid, crate::icons::WindowLogo::Droid),
    (AgentKind::OpenCode, crate::icons::WindowLogo::OpenCode),
];

/// Logo/agent label for an agent key.
pub fn history_logo_for_agent(agent: &str) -> crate::icons::WindowLogo {
    AgentKind::from_key(agent)
        .and_then(|kind| {
            HISTORY_AGENT_LOGOS
                .iter()
                .find(|(candidate, _)| *candidate == kind)
                .map(|(_, logo)| *logo)
        })
        .unwrap_or(crate::icons::WindowLogo::Terminal)
}

/// HistoryFeed agent key for a live Program Status app id or process name.
/// Cline has no WindowLogo asset (`history_logo_for_agent("cline")` is the
/// Terminal fallback), so its normalized program name is the only signal.
pub(crate) fn history_agent_for_program(program: &str) -> Option<&'static str> {
    let logo = crate::icons::WindowLogo::from_program(program);
    if logo != crate::icons::WindowLogo::Terminal {
        return HISTORY_AGENT_LOGOS
            .iter()
            .find(|(_, candidate)| *candidate == logo)
            .map(|(kind, _)| kind.as_str());
    }
    (crate::icons::normalized_program_name(program) == "cline").then_some("cline")
}

/// Logo/agent label for a history row.
pub fn history_logo(session: &HistorySession) -> crate::icons::WindowLogo {
    history_logo_for_agent(&session.agent)
}

/// Current wall clock seconds, exposed for callers formatting ages.
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Transcript commit witnesses (agent-aware Git, spec §12)
// ---------------------------------------------------------------------------

/// Per-pass byte cap for one transcript file in the witness scanner.
pub const TRANSCRIPT_SCAN_CAP: usize = 4 * 1024 * 1024;
/// Global read budget for one transcript scan call.
pub const SCAN_BUDGET_BYTES: usize = 256 * 1024 * 1024;
/// Only transcripts modified within this many seconds are scanned; matches
/// the 90-day commit retention window.
pub const TRANSCRIPT_MAX_AGE_SECS: i64 = 90 * 24 * 60 * 60;
/// Lines longer than this are never JSON-parsed.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;
/// How many bytes at the start of a file may be parsed to find its cwd and
/// session id before the commit prefilter takes over.
const FACTSCAN_BYTES: usize = 64 * 1024;

/// One `[<branch> <sha>]` commit result found in an agent transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptCommit {
    pub agent: String,
    pub session_id: String,
    pub cwd: Option<String>,
    pub sha: String,
    pub branch: Option<String>,
    pub transcript: PathBuf,
    pub recorded_at: u64,
    /// Byte offset of the transcript line that produced this witness.
    pub line_ordinal: u64,
}

#[derive(Debug, Clone)]
struct TranscriptCursor {
    agent: AgentKind,
    offset: u64,
    skip_line: bool,
    cwd: Option<String>,
    session_id: Option<String>,
    factscan_bytes: usize,
    factscan_done: bool,
}

/// Per-process incremental scan state (byte offset and head facts per file).
#[derive(Debug, Default)]
pub struct TranscriptScanState {
    files: HashMap<PathBuf, TranscriptCursor>,
    parsed_lines: usize,
    #[cfg(test)]
    file_reads: HashMap<PathBuf, usize>,
}

impl TranscriptScanState {
    /// Whether no file cursors have been recorded yet.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Number of lines JSON-parsed since this state was created.
    pub fn parsed_lines(&self) -> usize {
        self.parsed_lines
    }

    #[cfg(test)]
    pub(crate) fn file_bytes_read(&self, path: &Path) -> usize {
        self.file_reads.get(path).copied().unwrap_or(0)
    }

    /// Serialize cursors for `agent_meta` persistence across CLI runs.
    pub fn to_json(&self) -> String {
        #[derive(Serialize)]
        struct Record<'a> {
            path: &'a Path,
            agent: &'static str,
            offset: u64,
            skip_line: bool,
            cwd: Option<&'a str>,
            session_id: Option<&'a str>,
            factscan_bytes: usize,
            factscan_done: bool,
        }
        #[derive(Serialize)]
        struct StateRecord<'a> {
            files: Vec<Record<'a>>,
        }
        let mut files: Vec<Record<'_>> = self
            .files
            .iter()
            .map(|(path, cursor)| Record {
                path,
                agent: cursor.agent.as_str(),
                offset: cursor.offset,
                skip_line: cursor.skip_line,
                cwd: cursor.cwd.as_deref(),
                session_id: cursor.session_id.as_deref(),
                factscan_bytes: cursor.factscan_bytes,
                factscan_done: cursor.factscan_done,
            })
            .collect();
        files.sort_by(|a, b| a.path.cmp(b.path));
        serde_json::to_string(&StateRecord { files }).unwrap_or_default()
    }

    /// Restore cursors persisted by [`Self::to_json`].
    pub fn from_json(raw: &str) -> Option<Self> {
        #[derive(Deserialize)]
        struct Record {
            path: PathBuf,
            agent: String,
            offset: u64,
            skip_line: bool,
            cwd: Option<String>,
            session_id: Option<String>,
            #[serde(default)]
            factscan_bytes: usize,
            #[serde(default)]
            factscan_done: bool,
        }
        #[derive(Deserialize)]
        struct StateRecord {
            files: Vec<Record>,
        }
        let record: StateRecord = serde_json::from_str(raw).ok()?;
        let mut state = Self::default();
        for entry in record.files {
            let Some(agent) = AgentKind::from_key(&entry.agent) else {
                continue;
            };
            state.files.insert(
                entry.path,
                TranscriptCursor {
                    agent,
                    offset: entry.offset,
                    skip_line: entry.skip_line,
                    cwd: entry.cwd,
                    session_id: entry.session_id,
                    factscan_bytes: entry.factscan_bytes,
                    factscan_done: entry.factscan_done,
                },
            );
        }
        Some(state)
    }
}

/// Commits found in one pass plus whether files still have unread bytes.
#[derive(Debug, Default)]
pub struct TranscriptScanOutcome {
    pub commits: Vec<TranscriptCommit>,
    pub more: bool,
    pub bytes_read: usize,
}

fn transcript_files_for_kind(
    roots: &HistoryRoots,
    kind: AgentKind,
) -> Vec<(PathBuf, AgentKind, u64, u64)> {
    let mut raw: Vec<FileCandidate> = Vec::new();
    match kind {
        AgentKind::Claude => collect_files(
            &roots.claude_projects,
            &mut raw,
            &|name| name.ends_with(".jsonl") && !name.ends_with(".part"),
            AgentKind::Claude,
        ),
        AgentKind::Codex => {
            for folder in ["sessions", "archived_sessions"] {
                collect_files(
                    &roots.codex_home.join(folder),
                    &mut raw,
                    &|name| name.starts_with("rollout-") && name.ends_with(".jsonl"),
                    AgentKind::Codex,
                );
            }
        }
        AgentKind::Droid => collect_files(
            &roots.droid_sessions,
            &mut raw,
            &|name| name.ends_with(".jsonl"),
            AgentKind::Droid,
        ),
        AgentKind::Omp => collect_files(
            &roots.omp_home.join("agent").join("sessions"),
            &mut raw,
            &|name| name.ends_with(".jsonl"),
            AgentKind::Omp,
        ),
        // SQLite/summary-backed agents have no JSONL transcript source to walk.
        AgentKind::Goose | AgentKind::Grok | AgentKind::OpenCode | AgentKind::Cline => {}
    }
    raw.into_iter()
        .filter_map(|(path, agent, modified, size)| {
            AgentKind::from_key(&agent).map(|kind| (path, kind, modified, size))
        })
        .collect()
}

fn transcript_files(roots: &HistoryRoots) -> Vec<(PathBuf, AgentKind, u64, u64)> {
    let mut files = Vec::new();
    for kind in [
        AgentKind::Claude,
        AgentKind::Codex,
        AgentKind::Droid,
        AgentKind::Omp,
    ] {
        files.extend(transcript_files_for_kind(roots, kind));
    }
    // Newest modified first so recent transcripts win under a bounded budget.
    files.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    files
}

fn agent_transcript_files(roots: &HistoryRoots, kind: AgentKind) -> Vec<(PathBuf, u64, u64)> {
    let mut files: Vec<(PathBuf, u64, u64)> = transcript_files_for_kind(roots, kind)
        .into_iter()
        .map(|(path, _, modified, size)| (path, modified, size))
        .collect();
    files.sort_by_key(|(_, modified, _)| std::cmp::Reverse(*modified));
    files
}

fn transcript_session_id(agent: AgentKind, path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    match agent {
        AgentKind::Codex => codex_session_id(&stem),
        _ => stem,
    }
}

fn transcript_line_facts(
    agent: AgentKind,
    value: &serde_json::Value,
    cwd: &mut Option<String>,
    session_id: &mut Option<String>,
) {
    if cwd.is_none()
        && let Some(dir) = value
            .get("cwd")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
    {
        *cwd = Some(dir.to_string());
    }
    if agent == AgentKind::Codex
        && value.get("type").and_then(|v| v.as_str()) == Some("session_meta")
        && let Some(payload) = value.get("payload")
    {
        if cwd.is_none()
            && let Some(dir) = payload
                .get("cwd")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|dir| !dir.is_empty())
        {
            *cwd = Some(dir.to_string());
        }
        if let Some(id) = payload
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            *session_id = Some(id.to_string());
        }
    }
}

/// Strings from one transcript line that are tool-result output for `agent`.
/// Prose, reasoning, and tool inputs are never included: a false witness is
/// worse than skipping an unknown shape.
fn tool_output_texts(agent: AgentKind, value: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    match agent {
        AgentKind::Claude => claude_tool_output(value, &mut out),
        AgentKind::Omp => omp_tool_output(value, &mut out),
        AgentKind::Codex => codex_tool_output(value, &mut out),
        AgentKind::Droid => droid_tool_output(value, &mut out),
        AgentKind::Goose | AgentKind::Grok | AgentKind::OpenCode | AgentKind::Cline => {}
    }
    out
}

fn claude_tool_output(value: &serde_json::Value, out: &mut Vec<String>) {
    match value.get("toolUseResult") {
        Some(serde_json::Value::String(text)) => out.push(text.clone()),
        Some(serde_json::Value::Object(map)) => {
            for key in ["stdout", "stderr"] {
                if let Some(text) = map.get(key).and_then(|field| field.as_str()) {
                    out.push(text.to_string());
                }
            }
            // A Write/Edit result echoes the file body and edit strings in
            // `toolUseResult`; those are tool input, never output.
            let file_echo = ["filePath", "file", "oldString", "newString", "originalFile"]
                .iter()
                .any(|key| map.contains_key(*key))
                || map.get("type").and_then(|field| field.as_str()) == Some("create");
            if !file_echo {
                for key in ["content", "result"] {
                    if let Some(text) = map.get(key).and_then(|field| field.as_str()) {
                        out.push(text.to_string());
                    }
                }
            }
        }
        _ => {}
    }
    let Some(parts) = value
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(|content| content.as_array())
    else {
        return;
    };
    for part in parts {
        if part.get("type").and_then(|kind| kind.as_str()) != Some("tool_result") {
            continue;
        }
        match part.get("content") {
            Some(serde_json::Value::String(text)) => out.push(text.clone()),
            Some(serde_json::Value::Array(items)) => {
                for item in items {
                    if item.get("type").and_then(|kind| kind.as_str()) == Some("text")
                        && let Some(text) = item.get("text").and_then(|field| field.as_str())
                    {
                        out.push(text.to_string());
                    }
                }
            }
            _ => {}
        }
    }
}

fn omp_tool_output(value: &serde_json::Value, out: &mut Vec<String>) {
    if let Some(message) = value.get("message") {
        if message.get("role").and_then(|role| role.as_str()) == Some("toolResult")
            && let Some(parts) = message
                .get("content")
                .and_then(|content| content.as_array())
        {
            for part in parts {
                if let Some(text) = part.get("text").and_then(|field| field.as_str()) {
                    out.push(text.to_string());
                }
            }
        }
        if let Some(details) = message.get("details") {
            if let Some(cells) = details.get("cells").and_then(|cells| cells.as_array()) {
                for cell in cells {
                    if let Some(text) = cell.get("output").and_then(|field| field.as_str()) {
                        out.push(text.to_string());
                    }
                }
            }
            if let Some(jobs) = details.get("jobs").and_then(|jobs| jobs.as_array()) {
                for job in jobs {
                    if let Some(text) = job.get("resultText").and_then(|field| field.as_str()) {
                        out.push(text.to_string());
                    }
                }
            }
        }
    }
    if let Some(result) = value.get("data").and_then(|data| data.get("result")) {
        if let Some(parts) = result.get("content").and_then(|content| content.as_array()) {
            for part in parts {
                if let Some(text) = part.get("text").and_then(|field| field.as_str()) {
                    out.push(text.to_string());
                }
            }
        }
        if let Some(cells) = result
            .get("details")
            .and_then(|details| details.get("cells"))
            .and_then(|cells| cells.as_array())
        {
            for cell in cells {
                if let Some(text) = cell.get("output").and_then(|field| field.as_str()) {
                    out.push(text.to_string());
                }
            }
        }
    }
}

fn codex_tool_output(value: &serde_json::Value, out: &mut Vec<String>) {
    let Some(kind) = value.get("type").and_then(|kind| kind.as_str()) else {
        return;
    };
    let Some(payload) = value.get("payload") else {
        return;
    };
    match kind {
        "response_item" => {
            if payload.get("type").and_then(|kind| kind.as_str()) == Some("function_call_output") {
                match payload.get("output") {
                    Some(serde_json::Value::String(text)) => out.push(text.clone()),
                    Some(serde_json::Value::Array(items)) => {
                        for item in items {
                            if let Some(text) = item.get("text").and_then(|field| field.as_str()) {
                                out.push(text.to_string());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        "event_msg" => {
            if payload.get("type").and_then(|kind| kind.as_str()) == Some("item_completed")
                && let Some(item) = payload.get("item")
                && item.get("type").and_then(|kind| kind.as_str()) == Some("CommandExecution")
            {
                for key in ["stdout", "aggregated_output", "formatted_output"] {
                    if let Some(text) = item.get(key).and_then(|field| field.as_str()) {
                        out.push(text.to_string());
                    }
                }
            }
        }
        _ => {}
    }
}

fn droid_tool_output(value: &serde_json::Value, out: &mut Vec<String>) {
    let Some(parts) = value
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(|content| content.as_array())
    else {
        return;
    };
    for part in parts {
        if part.get("type").and_then(|kind| kind.as_str()) != Some("tool_result") {
            continue;
        }
        match part.get("content") {
            Some(serde_json::Value::String(text)) => out.push(text.clone()),
            Some(serde_json::Value::Array(items)) => {
                for item in items {
                    if item.get("type").and_then(|kind| kind.as_str()) == Some("text")
                        && let Some(text) = item.get("text").and_then(|field| field.as_str())
                    {
                        out.push(text.to_string());
                    }
                }
            }
            _ => {}
        }
    }
}

/// Cheap byte-level prefilter: a git commit line has `[` early and a `] `
/// pair; anything else cannot contain one.
fn looks_like_commit_line(line: &[u8]) -> bool {
    if line.len() < 4 {
        return false;
    }
    if !line.windows(2).any(|pair| pair == b"] ") {
        return false;
    }
    let head = &line[..line.len().min(64)];
    if head.contains(&b'[') {
        return true;
    }
    // JSON-encoded tool output starts a string with `"[` or puts a later
    // line after `\n[`, which may sit past the first 64 bytes after a long
    // cwd or session id.
    line.windows(2).any(|pair| pair == b"\"[" || pair == b"\\n")
        && (line.windows(2).any(|pair| pair == b"\"[")
            || line.windows(3).any(|triple| triple == b"\\n["))
}

/// Scan transcript files from their stored offsets, newest modified first,
/// with a global read budget and a cheap prefilter before JSON parsing.
pub fn scan_transcript_commits(
    roots: &HistoryRoots,
    state: &mut TranscriptScanState,
) -> TranscriptScanOutcome {
    scan_transcript_commits_with_budget(roots, state, SCAN_BUDGET_BYTES)
}

/// Limits for one transcript scan pass: total bytes read and an optional
/// wall-clock deadline checked inside the file loop.
#[derive(Debug, Clone, Copy)]
pub struct ScanLimits {
    pub max_bytes: usize,
    pub deadline: Option<std::time::Instant>,
}

impl ScanLimits {
    pub fn bytes(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            deadline: None,
        }
    }

    fn expired(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
    }
}

/// Like [`scan_transcript_commits`] with an explicit global read budget in
/// bytes. When the budget stops the pass, offsets keep unread data for the
/// next call.
pub fn scan_transcript_commits_with_budget(
    roots: &HistoryRoots,
    state: &mut TranscriptScanState,
    budget_bytes: usize,
) -> TranscriptScanOutcome {
    scan_transcript_commits_with_limits(roots, state, ScanLimits::bytes(budget_bytes))
}

/// Like [`scan_transcript_commits_with_budget`] with a byte budget and an
/// optional wall-clock deadline. Whichever limit fires first ends the pass
/// with `more: true`; offsets keep unread data for the next call.
pub fn scan_transcript_commits_with_limits(
    roots: &HistoryRoots,
    state: &mut TranscriptScanState,
    limits: ScanLimits,
) -> TranscriptScanOutcome {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let files: Vec<(PathBuf, AgentKind, u64, u64)> = transcript_files(roots)
        .into_iter()
        .filter(|(_, _, modified, _)| {
            let modified_secs = (*modified / 1_000_000_000) as i64;
            now_secs.saturating_sub(modified_secs) <= TRANSCRIPT_MAX_AGE_SECS
        })
        .collect();
    let live_paths: HashSet<PathBuf> = files.iter().map(|file| file.0.clone()).collect();
    state.files.retain(|path, _| live_paths.contains(path));
    let mut outcome = TranscriptScanOutcome::default();
    let mut remaining = limits.max_bytes;
    'files: for (path, agent, modified, size) in files {
        let cursor = state
            .files
            .entry(path.clone())
            .or_insert_with(|| TranscriptCursor {
                agent,
                offset: 0,
                skip_line: false,
                cwd: None,
                session_id: Some(transcript_session_id(agent, &path)),
                factscan_bytes: 0,
                factscan_done: false,
            });
        if cursor.agent != agent {
            cursor.agent = agent;
            cursor.offset = 0;
            cursor.skip_line = false;
            cursor.cwd = None;
            cursor.session_id = Some(transcript_session_id(agent, &path));
            cursor.factscan_bytes = 0;
            cursor.factscan_done = false;
        }
        if size < cursor.offset {
            cursor.offset = 0;
            cursor.skip_line = false;
            cursor.cwd = None;
            cursor.session_id = Some(transcript_session_id(agent, &path));
            cursor.factscan_bytes = 0;
            cursor.factscan_done = false;
        }
        if cursor.offset >= size {
            continue;
        }
        if remaining == 0 {
            outcome.more = true;
            break;
        }
        if limits.expired() {
            outcome.more = true;
            break;
        }
        let Ok(mut file) = File::open(&path) else {
            continue;
        };
        if file.seek(SeekFrom::Start(cursor.offset)).is_err() {
            continue;
        }
        let read_cap = TRANSCRIPT_SCAN_CAP.min(remaining);
        if read_cap == 0 {
            outcome.more = true;
            break;
        }
        if limits.expired() {
            outcome.more = true;
            break;
        }
        let mut chunk = vec![0u8; read_cap];
        let mut read_total = 0usize;
        let mut expired = false;
        while read_total < read_cap {
            if limits.expired() {
                expired = true;
                break;
            }
            match file.read(&mut chunk[read_total..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => read_total += n,
            }
        }
        if expired {
            if read_total > 0 {
                outcome.bytes_read += read_total;
                #[cfg(test)]
                {
                    *state.file_reads.entry(path.clone()).or_default() += read_total;
                }
            }
            outcome.more = true;
            break 'files;
        }
        if read_total == 0 {
            continue;
        }
        remaining -= read_total;
        outcome.bytes_read += read_total;
        #[cfg(test)]
        {
            *state.file_reads.entry(path.clone()).or_default() += read_total;
        }
        if cursor.skip_line {
            if let Some(pos) = chunk[..read_total].iter().position(|byte| *byte == b'\n') {
                cursor.offset += (pos + 1) as u64;
                cursor.skip_line = false;
            } else {
                cursor.offset += read_total as u64;
                cursor.skip_line = true;
            }
            if cursor.offset < size {
                outcome.more = true;
            }
            continue;
        }
        let Some(complete) = chunk[..read_total]
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map(|index| index + 1)
        else {
            if read_total == TRANSCRIPT_SCAN_CAP {
                cursor.offset += read_total as u64;
                cursor.skip_line = true;
                if cursor.offset < size {
                    outcome.more = true;
                }
            } else if remaining == 0 {
                outcome.more = true;
            }
            continue;
        };
        let modified_secs = modified / 1_000_000_000;
        let mut line_offset = 0usize;
        while line_offset < complete {
            let Some(rel_end) = chunk[line_offset..complete]
                .iter()
                .position(|byte| *byte == b'\n')
            else {
                break;
            };
            let line_end = line_offset + rel_end;
            let raw_line = &chunk[line_offset..line_end];
            let line_len = raw_line.len();
            let line_ordinal = cursor.offset + line_offset as u64;
            line_offset = line_end + 1;
            if line_len == 0 || line_len > MAX_LINE_BYTES {
                continue;
            }
            let looks_commit = looks_like_commit_line(raw_line);
            if cursor.cwd.is_none() && cursor.factscan_bytes >= FACTSCAN_BYTES {
                cursor.factscan_done = true;
            }
            let parse_for_facts = cursor.cwd.is_none() && !cursor.factscan_done;
            if !parse_for_facts && !looks_commit {
                continue;
            }
            if parse_for_facts {
                cursor.factscan_bytes += line_len;
            }
            let line = String::from_utf8_lossy(raw_line);
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            state.parsed_lines += 1;
            let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
                continue;
            };
            transcript_line_facts(agent, &value, &mut cursor.cwd, &mut cursor.session_id);
            if !looks_commit {
                continue;
            }
            for text in tool_output_texts(agent, &value) {
                for (branch, sha) in rex_explorer_core::agent::parse_commit_lines(&text) {
                    outcome.commits.push(TranscriptCommit {
                        agent: agent.as_str().to_string(),
                        session_id: cursor.session_id.clone().unwrap_or_default(),
                        cwd: cursor.cwd.clone(),
                        sha,
                        branch: branch.clone(),
                        transcript: path.clone(),
                        recorded_at: modified_secs,
                        line_ordinal,
                    });
                }
            }
        }
        cursor.offset += complete as u64;
        if cursor.offset < size {
            outcome.more = true;
        }
    }
    outcome
}

fn transcript_head_facts(agent: AgentKind, path: &Path) -> (Option<String>, String) {
    let mut cwd = None;
    let initial_session = transcript_session_id(agent, path);
    let mut session_id = Some(initial_session.clone());
    if agent == AgentKind::Omp {
        let head = read_omp_head(path);
        return (head.cwd, initial_session);
    }
    let Ok(file) = File::open(path) else {
        return (cwd, initial_session);
    };
    let mut reader = BufReader::new(file.take(HEAD_BYTES as u64));
    let mut line = String::new();
    for _ in 0..HEAD_LINES {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        transcript_line_facts(agent, &value, &mut cwd, &mut session_id);
        if cwd.is_some() {
            break;
        }
    }
    (cwd, session_id.unwrap_or(initial_session))
}

/// How long one `(agent, cwd) -> session id` lookup stays cached.
pub const PANE_SESSION_TTL: Duration = Duration::from_secs(120);
/// Upper bound for the cached pane lookups.
pub const PANE_SESSION_CACHE_MAX: usize = 256;

/// One pane asking for its transcript session id.
#[derive(Debug, Clone)]
pub(crate) struct PaneSessionQuery {
    pub agent: String,
    pub cwd: String,
    pub block_id: String,
}

#[derive(Debug)]
struct PaneSessionEntry {
    values: Vec<String>,
    checked_at: Instant,
}

/// Bounded, TTL-cached `(agent, cwd) -> transcript session ids` lookup owned
/// by the panel's session refresh (never a process-global static).
#[derive(Debug, Default)]
pub struct PaneSessionCache {
    entries: HashMap<(String, String), PaneSessionEntry>,
    order: VecDeque<(String, String)>,
    #[cfg(test)]
    lookups: usize,
}

impl PaneSessionCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolve session ids for one poll's panes using the default transcript
    /// roots, caching transcript walks per `(agent, cwd)` for
    /// [`PANE_SESSION_TTL`].
    pub(crate) fn resolve(&mut self, queries: &[PaneSessionQuery]) -> Vec<Option<String>> {
        let roots = HistoryRoots::default_roots();
        self.resolve_in(&roots, queries)
    }

    #[cfg(test)]
    pub(crate) fn lookup_in(
        &mut self,
        roots: &HistoryRoots,
        agent: &str,
        cwd: &str,
        block_id: &str,
    ) -> Option<String> {
        let queries = [PaneSessionQuery {
            agent: agent.to_string(),
            cwd: cwd.to_string(),
            block_id: block_id.to_string(),
        }];
        self.resolve_in(roots, &queries).pop().flatten()
    }

    /// Resolve transcript session ids for a batch of panes. A session whose
    /// id tail matches a pane's block id belongs to that pane; panes left
    /// over fall back to the newest session for their `(agent, cwd)` only
    /// when no other pane already claimed it — otherwise they get `None`
    /// rather than sharing one session.
    pub(crate) fn resolve_in(
        &mut self,
        roots: &HistoryRoots,
        queries: &[PaneSessionQuery],
    ) -> Vec<Option<String>> {
        let mut resolved = vec![None; queries.len()];
        let mut groups: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
        for (index, query) in queries.iter().enumerate() {
            groups
                .entry((query.agent.as_str(), query.cwd.as_str()))
                .or_default()
                .push(index);
        }
        let mut ordered: Vec<((&str, &str), Vec<usize>)> = groups.into_iter().collect();
        ordered.sort_by(|left, right| left.0.cmp(&right.0));
        for ((agent, cwd), mut indices) in ordered {
            let candidates = self.candidates_in(roots, agent, cwd);
            indices.sort_by(|left, right| queries[*left].block_id.cmp(&queries[*right].block_id));
            let mut claimed: HashSet<String> = HashSet::new();
            let mut unmatched = Vec::new();
            for index in indices {
                let block_id = queries[index].block_id.as_str();
                let matched = candidates
                    .iter()
                    .find(|session| session_belongs_to_block(session, block_id));
                match matched {
                    Some(session) => {
                        if claimed.insert(session.clone()) {
                            resolved[index] = Some(session.clone());
                        }
                    }
                    None => unmatched.push(index),
                }
            }
            for index in unmatched {
                if let Some(newest) = candidates.first()
                    && claimed.insert(newest.clone())
                {
                    resolved[index] = Some(newest.clone());
                }
            }
        }
        resolved
    }

    fn candidates_in(&mut self, roots: &HistoryRoots, agent: &str, cwd: &str) -> Vec<String> {
        let key = (agent.to_string(), cwd.to_string());
        if let Some(entry) = self.entries.get(&key) {
            if entry.checked_at.elapsed() < PANE_SESSION_TTL {
                return entry.values.clone();
            }
            self.entries.remove(&key);
            self.order.retain(|existing| existing != &key);
        }
        #[cfg(test)]
        {
            self.lookups += 1;
        }
        let values = pane_session_ids_in(roots, agent, cwd);
        self.entries.insert(
            key.clone(),
            PaneSessionEntry {
                values: values.clone(),
                checked_at: Instant::now(),
            },
        );
        self.order.push_back(key);
        while self.order.len() > PANE_SESSION_CACHE_MAX {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
        values
    }

    #[cfg(test)]
    fn lookup_count(&self) -> usize {
        self.lookups
    }
}

fn has_transcript_source(kind: AgentKind) -> bool {
    matches!(
        kind,
        AgentKind::Claude | AgentKind::Codex | AgentKind::Droid | AgentKind::Omp
    )
}

/// Whether a transcript session id was created by `block_id`: omp ids end
/// with the block UUID's leading 8 hex chars after the last `_`.
pub(crate) fn session_belongs_to_block(session_id: &str, block_id: &str) -> bool {
    let normalized = block_id.strip_prefix("block:").unwrap_or(block_id).trim();
    let prefix: String = normalized.chars().take(8).collect();
    if prefix.len() != 8 || !prefix.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return false;
    }
    let prefix = prefix.to_ascii_lowercase();
    let Some((_, tail)) = session_id.rsplit_once('_') else {
        return false;
    };
    tail.to_ascii_lowercase().starts_with(&prefix)
}

/// Transcript session ids for a live pane with `(agent, cwd)`, newest
/// modified first, matching the same agent+cwd pairing `live_session_detail`
/// uses. Only walks the transcript root of the wanted agent kind.
fn pane_session_ids_in(roots: &HistoryRoots, agent: &str, cwd: &str) -> Vec<String> {
    let Some(kind) = AgentKind::from_key(agent) else {
        return Vec::new();
    };
    if !has_transcript_source(kind) {
        return Vec::new();
    }
    let mut sessions = Vec::new();
    for (path, _, _) in agent_transcript_files(roots, kind).into_iter().take(200) {
        let (head_cwd, session_id) = transcript_head_facts(kind, &path);
        if head_cwd.as_deref() == Some(cwd) && !sessions.contains(&session_id) {
            sessions.push(session_id);
        }
    }
    sessions
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, contents).unwrap();
    }

    fn roots_for(dir: &Path, claude: &Path, codex: &Path) -> HistoryRoots {
        HistoryRoots::new(
            claude.to_path_buf(),
            codex.to_path_buf(),
            dir.join("omp"),
            dir.join("goose").join("sessions.db"),
            dir.join("grok"),
            dir.join("droid"),
            dir.join("opencode.db"),
            dir.join("cline.db"),
            dir.join("magpie").join("usage.jsonl"),
        )
    }

    fn recent_rows(roots: &HistoryRoots, limit: usize) -> Vec<HistorySession> {
        history_in(roots, limit, 0).rows
    }

    fn create_omp_db(path: &Path, rows: &[(&str, i64, i64, i64, f64)]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "DROP TABLE IF EXISTS session_rollup;
             CREATE TABLE session_rollup (
                session_file TEXT PRIMARY KEY,
                requests INTEGER NOT NULL,
                started_at INTEGER NOT NULL,
                ended_at INTEGER NOT NULL,
                total_tokens INTEGER NOT NULL,
                cost_total REAL NOT NULL,
                unpriced INTEGER NOT NULL,
                models TEXT,
                tool_calls INTEGER NOT NULL
            ) WITHOUT ROWID;",
        )
        .unwrap();
        for (file, started, ended, tokens, cost) in rows {
            conn.execute(
                "INSERT INTO session_rollup (session_file, requests, started_at, ended_at, total_tokens, cost_total, unpriced, models, tool_calls) \
                 VALUES (?1, 1, ?2, ?3, ?4, ?5, 0, NULL, 0)",
                rusqlite::params![file, started, ended, tokens, cost],
            )
            .unwrap();
        }
    }

    type GooseFixtureRow<'a> = (&'a str, &'a str, &'a str, &'a str, &'a str, Option<i64>);

    type OpenCodeFixtureRow<'a> = (
        &'a str,
        &'a str,
        Option<&'a str>,
        &'a str,
        f64,
        (i64, i64, i64, i64, i64),
        i64,
    );

    type ClineFixtureRow<'a> = (
        &'a str,
        Option<&'a str>,
        &'a str,
        &'a str,
        Option<&'a str>,
        i64,
        i64,
    );

    fn create_cline_db(path: &Path, rows: &[ClineFixtureRow<'_>]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "DROP TABLE IF EXISTS sessions;
             CREATE TABLE sessions (
                session_id TEXT PRIMARY KEY,
                prompt TEXT,
                cwd TEXT NOT NULL,
                started_at TEXT NOT NULL,
                ended_at TEXT,
                is_subagent INTEGER NOT NULL DEFAULT 0,
                interactive INTEGER NOT NULL DEFAULT 1,
                model TEXT
            );",
        )
        .unwrap();
        for (id, prompt, cwd, started, ended, is_subagent, interactive) in rows {
            conn.execute(
                "INSERT INTO sessions (session_id, prompt, cwd, started_at, ended_at, \
                 is_subagent, interactive) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![id, prompt, cwd, started, ended, is_subagent, interactive],
            )
            .unwrap();
        }
    }

    fn create_opencode_db(path: &Path, rows: &[OpenCodeFixtureRow<'_>]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "DROP TABLE IF EXISTS session_v2;
             CREATE TABLE session_v2 (
                id TEXT PRIMARY KEY,
                directory TEXT NOT NULL,
                title TEXT,
                slug TEXT NOT NULL,
                cost REAL NOT NULL DEFAULT 0,
                tokens_input INTEGER NOT NULL DEFAULT 0,
                tokens_output INTEGER NOT NULL DEFAULT 0,
                tokens_reasoning INTEGER NOT NULL DEFAULT 0,
                tokens_cache_read INTEGER NOT NULL DEFAULT 0,
                tokens_cache_write INTEGER NOT NULL DEFAULT 0,
                time_updated INTEGER NOT NULL,
                model TEXT
            );",
        )
        .unwrap();
        for (id, directory, title, slug, cost, tokens, updated) in rows {
            conn.execute(
                "INSERT INTO session_v2 (id, directory, title, slug, cost, tokens_input, \
                 tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write, \
                 time_updated) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                rusqlite::params![
                    id, directory, title, slug, cost, tokens.0, tokens.1, tokens.2, tokens.3,
                    tokens.4, updated
                ],
            )
            .unwrap();
        }
    }

    fn create_goose_db(path: &Path, rows: &[GooseFixtureRow<'_>]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL DEFAULT '',
                description TEXT NOT NULL DEFAULT '',
                working_dir TEXT NOT NULL,
                updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                total_tokens INTEGER,
                input_tokens INTEGER,
                output_tokens INTEGER,
                accumulated_total_tokens INTEGER
            );",
        )
        .unwrap();
        for (id, name, description, working_dir, updated_at, tokens) in rows {
            conn.execute(
                "INSERT INTO sessions (id, name, description, working_dir, updated_at, total_tokens) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![id, name, description, working_dir, updated_at, tokens],
            )
            .unwrap();
        }
    }

    #[test]
    fn clean_text_strips_control_and_escape_characters() {
        assert_eq!(
            clean_text("hello\x1b[31m red\x1b]0;title\x07\u{9b}2J"),
            "hello[31m red]0;title2J"
        );
    }

    #[test]
    fn omp_model_picks_the_last_listed_entry_and_sanitizes() {
        assert_eq!(
            omp_model("auto/old-model,glm-5.3"),
            Some("glm-5.3".to_string())
        );
        assert_eq!(
            omp_model("auto/deepseek-v4.1-flash"),
            Some("auto/deepseek-v4.1-flash".to_string())
        );
        assert_eq!(omp_model("  ,  "), None);
        assert_eq!(omp_model(""), None);
        // Escape sequences are stripped; the leftover text stays like any
        // other sanitized row label.
        assert_eq!(omp_model("\x1b]0;evil\x07"), Some("]0;evil".to_string()));
    }

    #[test]
    fn omp_models_column_fills_the_displayed_model() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let session = dir.path().join("sessions/proj/omp-session-a.jsonl");
        write(
            &session,
            concat!(
                "{\"type\":\"title\",\"title\":\"Fix the parser\"}\n",
                "{\"type\":\"session\",\"cwd\":\"/work/a\"}\n",
            ),
        );
        create_omp_db(
            &roots.omp_home.join("stats.db"),
            &[(
                session.to_str().unwrap(),
                1_800_000_000_000,
                1_800_000_060_000,
                42_000,
                0.1234,
            )],
        );
        let conn = rusqlite::Connection::open(roots.omp_home.join("stats.db")).unwrap();
        conn.execute(
            "UPDATE session_rollup SET models = 'auto/old-model,glm-5.3' \
             WHERE session_file = ?1",
            [session.to_str().unwrap()],
        )
        .unwrap();
        let rows = recent_rows(&roots, 10);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].agent, "omp");
        assert_eq!(rows[0].model.as_deref(), Some("glm-5.3"));
    }

    #[test]
    fn omp_live_transcripts_list_before_the_rollup_lands() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let sessions = roots.omp_home.join("agent").join("sessions").join("-work");
        let done = sessions.join("done.jsonl");
        write(&done, "{\"type\":\"session\",\"cwd\":\"/work/b\"}\n");
        create_omp_db(
            &roots.omp_home.join("stats.db"),
            &[(
                done.to_str().unwrap(),
                1_700_000_000_000,
                1_700_000_000_000,
                42_000,
                0.5,
            )],
        );
        // Written last so its mtime is newer than the rolled-up session's.
        let live = sessions.join("live.jsonl");
        write(
            &live,
            concat!(
                "{\"type\":\"title\",\"title\":\"Live omp task\"}\n",
                "{\"type\":\"session\",\"cwd\":\"/work/a\"}\n",
                "{\"type\":\"model_change\",\"model\":\"magpie/auto/deepseek-v4.1-flash-1214\"}\n",
            ),
        );
        let rows = recent_rows(&roots, 10);
        assert_eq!(rows.len(), 2, "{rows:?}");

        // The live transcript appears with the head's model and no usage.
        let live_row = rows
            .iter()
            .find(|row| row.id.ends_with("live.jsonl"))
            .expect("the live session is listed");
        assert_eq!(live_row.agent, "omp");
        assert_eq!(live_row.title, "Live omp task");
        assert_eq!(live_row.cwd.as_deref(), Some("/work/a"));
        assert_eq!(
            live_row.model.as_deref(),
            Some("auto/deepseek-v4.1-flash-1214")
        );
        assert_eq!(live_row.tokens, 0);
        assert_eq!(live_row.cost, None);
        assert_eq!(
            rows.iter()
                .filter(|row| row.id.ends_with("live.jsonl"))
                .count(),
            1,
            "no duplicate row for the live session"
        );

        // The rolled-up session keeps its usage and is not re-listed from
        // the transcript scan.
        let done_row = rows
            .iter()
            .find(|row| row.id.ends_with("done.jsonl"))
            .expect("the rolled-up session is listed");
        assert_eq!(done_row.tokens, 42_000);
        assert_eq!(done_row.cost, Some(0.5));
        assert_eq!(done_row.model, None);
    }

    #[test]
    fn reads_claude_and_codex_transcripts_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        write(
            &claude.join("proj").join("claude-session-1.jsonl"),
            concat!(
                r#"{"type":"user","cwd":"/work/alpha","isSidechain":true,"message":{"content":"sidechain"}}"#,
                "\n",
                r#"{"type":"user","cwd":"/work/alpha","message":{"content":[{"type":"text","text":"<system-reminder>noise</system-reminder> fix   the parser bug"}]}}"#,
                "\n",
                r#"{"type":"assistant","cwd":"/work/alpha","message":{"content":[{"type":"text","text":"Done"}],"model":"glm-5.3"}}"#,
                "\n"
            ),
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
        write(
            &codex
                .join("sessions")
                .join("2026")
                .join("12")
                .join("17")
                .join("rollout-2026-12-17T10-00-00-11111111-2222-3333-4444-555555555555.jsonl"),
            concat!(
                r#"{"type":"session_meta","payload":{"id":"codex-session-1","cwd":"/work/beta"}}"#,
                "\n",
                r#"{"type":"turn_context","payload":{"model":"gpt-6.3-astra"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"write the release notes"}]}}"#,
                "\n"
            ),
        );
        write(
            &codex.join("sessions").join("rollout-999.jsonl"),
            concat!(
                r#"{"type":"session_meta","payload":{"id":"subagent","cwd":"/tmp","source":{"subagent":"review"}}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hidden"}]}}"#,
                "\n"
            ),
        );
        let rows = recent_rows(&roots, 10);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].agent, "codex");
        assert_eq!(rows[0].id, "codex-session-1");
        assert_eq!(rows[0].cwd.as_deref(), Some("/work/beta"));
        assert_eq!(rows[0].title, "write the release notes");
        assert_eq!(rows[0].model.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(rows[1].agent, "claude");
        assert_eq!(rows[1].id, "claude-session-1");
        assert_eq!(rows[1].cwd.as_deref(), Some("/work/alpha"));
        assert_eq!(rows[1].title, "fix the parser bug");
        assert_eq!(rows[1].model.as_deref(), Some("glm-5.3"));
        assert!(rows[0].last_active >= rows[1].last_active);
        assert_eq!(recent_rows(&roots, 1).len(), 1);
        assert!(recent_rows(&roots, 0).is_empty());
    }

    #[test]
    fn claude_head_skips_huge_blob_lines_to_reach_the_ai_title() {
        // Real-world failure: early attachment/api-request-blob lines pushed
        // the first ai-title past the old 512 KiB head window, so the title
        // fell back to the first user message ("hi") for a giant session.
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let blob = format!(
            "{{\"type\":\"api-request-blob\",\"blob\":\"{}\"}}\n",
            "x".repeat(600 * 1024)
        );
        let content = format!(
            "{}{}{}{}{}",
            r#"{"type":"user","cwd":"/work/sandx","message":{"content":"hi"}}"#,
            "\n",
            blob,
            r#"{"type":"ai-title","aiTitle":"sandx VM boot time"}"#,
            "\n",
        ) + r#"{"type":"assistant","message":{"content":[{"type":"text","text":"ok"}],"model":"glm-5.3"}}"#
            + "\n";
        write(
            &claude.join("proj").join("big-blob-session.jsonl"),
            &content,
        );
        let rows = recent_rows(&roots, 10);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].agent, "claude");
        assert_eq!(rows[0].cwd.as_deref(), Some("/work/sandx"));
        assert_eq!(rows[0].title, "sandx VM boot time");
        assert_eq!(rows[0].model.as_deref(), Some("glm-5.3"));
    }

    #[test]
    fn bounded_reader_copies_blobs_only_up_to_the_limit() {
        let max = 64;
        let blob: String = "y".repeat(max * 3);
        let raw = format!("a\n{blob}\nb\npartial-no-newline");
        let mut reader = BufReader::new(std::io::Cursor::new(raw.into_bytes()));
        let mut bytes: Vec<u8> = Vec::new();

        // Short line: stored whole, newline included.
        assert_eq!(read_line_bounded(&mut reader, &mut bytes, max).unwrap(), 2);
        assert_eq!(bytes, b"a\n");

        // A line three times the limit: fully consumed, nothing stored.
        assert_eq!(
            read_line_bounded(&mut reader, &mut bytes, max).unwrap(),
            blob.len() + 1
        );
        assert!(bytes.is_empty(), "blob not copied: {:?}", bytes.len());

        // The line after the blob is intact — the reader did not lose its
        // place consuming what it never stored.
        assert_eq!(read_line_bounded(&mut reader, &mut bytes, max).unwrap(), 2);
        assert_eq!(bytes, b"b\n");

        // EOF without a newline returns the partial line, like read_line.
        assert_eq!(
            read_line_bounded(&mut reader, &mut bytes, max).unwrap(),
            "partial-no-newline".len()
        );
        assert_eq!(bytes, b"partial-no-newline");
        assert_eq!(read_line_bounded(&mut reader, &mut bytes, max).unwrap(), 0);

        // A line exactly at the limit is a real line, not a blob: the
        // boundary is exclusive on the skip side.
        let edge: String = "z".repeat(max - 1); // + newline = max bytes
        let mut edge_reader =
            BufReader::new(std::io::Cursor::new(format!("{edge}\n").into_bytes()));
        let mut edge_bytes: Vec<u8> = Vec::new();
        assert_eq!(
            read_line_bounded(&mut edge_reader, &mut edge_bytes, max).unwrap(),
            max
        );
        assert_eq!(edge_bytes.len(), max);
    }

    #[test]
    fn keeps_an_older_agent_in_the_limited_list() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let claude_file = |name: &str| {
            format!(
                "{{\"type\":\"user\",\"cwd\":\"/work\",\"message\":{{\"content\":\"{name}\"}}}}\n"
            )
        };
        write(
            &codex.join("sessions").join("rollout-old.jsonl"),
            concat!(
                r#"{"type":"session_meta","payload":{"id":"codex-old","cwd":"/work"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"old codex"}]}}"#,
                "\n"
            ),
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
        for name in ["c1", "c2", "c3"] {
            write(
                &claude.join("p").join(format!("{name}.jsonl")),
                &claude_file(name),
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let rows = recent_rows(&roots, 2);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "c3");
        assert_eq!(rows[1].agent, "codex");
        assert_eq!(rows[1].id, "codex-old");
        let one = recent_rows(&roots, 1);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].id, "c3", "a single slot stays with the newest row");
    }

    #[test]
    fn reads_grok_and_droid_sessions_with_cleaned_titles() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let grok_dir = roots
            .grok_sessions
            .join("%2Fwork%2Fgrok")
            .join("01a1-grok-1");
        write(
            &grok_dir.join("summary.json"),
            concat!(
                r#"{"info":{"id":"01a1-grok-1","cwd":"/work/grok"},"#,
                r#""generated_title":"Grok generated task","#,
                r#""session_summary":"ignored","#,
                r#""current_model_id":"grok-4.7-build-fast","#,
                r#""updated_at":"2026-12-18T10:00:00Z"}"#
            ),
        );
        let grok_fallback = roots
            .grok_sessions
            .join("%2Fwork%2Fdecoded")
            .join("01a1-grok-2");
        write(
            &grok_fallback.join("summary.json"),
            concat!(
                r#"{"info":{"id":"01a1-grok-2"},"#,
                r#""generated_title":null,"#,
                r#""session_summary":"","#,
                r#""updated_at":"not-a-date"}"#
            ),
        );
        write(
            &grok_fallback.join("chat_history.jsonl"),
            concat!(
                r#"{"type":"system","content":"system prompt"}"#,
                "\n",
                r#"{"type":"user","content":[{"type":"text","text":"<system-reminder>noise</system-reminder> fix grok parser"}]}"#,
                "\n"
            ),
        );
        write(
            &roots.droid_sessions.join("proj").join("droid-1.jsonl"),
            concat!(
                r#"{"type":"session_start","id":"droid-1","title":"Droid titled task","cwd":"/work/droid"}"#,
                "\n",
                r#"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"<system-reminder>noise</system-reminder> droid prompt"}]}}"#,
                "\n"
            ),
        );
        write(
            &roots.droid_sessions.join("proj").join("droid-2.jsonl"),
            concat!(
                r#"{"type":"session_start","id":"droid-2","title":"New Session","cwd":"/work/droid2"}"#,
                "\n",
                r#"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"<system-reminder>noise</system-reminder> droid fallback"}]}}"#,
                "\n"
            ),
        );
        let rows = recent_rows(&roots, 10);
        let grok1 = rows.iter().find(|row| row.id == "01a1-grok-1").unwrap();
        assert_eq!(grok1.agent, "grok");
        assert_eq!(grok1.cwd.as_deref(), Some("/work/grok"));
        assert_eq!(grok1.title, "Grok generated task");
        assert_eq!(grok1.tokens, 0);
        assert_eq!(grok1.cost, None);
        assert_eq!(grok1.model.as_deref(), Some("grok-4.7-build-fast"));
        let grok2 = rows.iter().find(|row| row.id == "01a1-grok-2").unwrap();
        assert_eq!(grok2.cwd.as_deref(), Some("/work/decoded"));
        assert_eq!(grok2.title, "fix grok parser");
        assert_eq!(grok2.model, None);
        let droid1 = rows.iter().find(|row| row.id == "droid-1").unwrap();
        assert_eq!(droid1.agent, "droid");
        assert_eq!(droid1.cwd.as_deref(), Some("/work/droid"));
        assert_eq!(droid1.title, "Droid titled task");
        assert_eq!(droid1.tokens, 0);
        assert_eq!(droid1.cost, None);
        let droid2 = rows.iter().find(|row| row.id == "droid-2").unwrap();
        assert_eq!(droid2.cwd.as_deref(), Some("/work/droid2"));
        assert_eq!(droid2.title, "droid fallback");
        assert_eq!(history_logo(grok1), crate::icons::WindowLogo::Grok);
        assert_eq!(history_logo(droid1), crate::icons::WindowLogo::Droid);
    }

    #[test]
    fn reads_opencode_sessions_and_today_usage() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let now = now_secs();
        let now_ms = (now as i64) * 1000;
        let old_ms = ((now.saturating_sub(7200)) as i64) * 1000;
        create_opencode_db(
            &roots.opencode_db,
            &[
                (
                    "ses_1",
                    "/work/opencode",
                    Some("OpenCode task"),
                    "open-task",
                    0.5,
                    (1000, 200, 50, 40, 10),
                    now_ms,
                ),
                (
                    "ses_2",
                    "/work/two",
                    None,
                    "quiet-wolf",
                    0.0,
                    (42, 0, 0, 0, 0),
                    now_ms,
                ),
                (
                    "ses_old",
                    "/work/old",
                    Some("Old task"),
                    "old-task",
                    0.0,
                    (7, 0, 0, 0, 0),
                    old_ms,
                ),
            ],
        );
        let today_start = now.saturating_sub(60);
        {
            let conn = rusqlite::Connection::open(&roots.opencode_db).unwrap();
            conn.execute(
                "UPDATE session_v2 SET model = 'claude-sonnet-5' WHERE id = 'ses_1'",
                [],
            )
            .unwrap();
        }
        let feed = history_in(&roots, 10, today_start);
        assert_eq!(feed.rows.len(), 3, "{:?}", feed.rows);
        let row = feed.rows.iter().find(|r| r.id == "ses_1").unwrap();
        assert_eq!(row.agent, "opencode");
        assert_eq!(row.title, "OpenCode task");
        assert_eq!(row.cwd.as_deref(), Some("/work/opencode"));
        assert_eq!(row.tokens, 1300);
        assert_eq!(row.cost, Some(0.5));
        assert_eq!(row.last_active, now);
        assert_eq!(row.model.as_deref(), Some("claude-sonnet-5"));
        let fallback = feed.rows.iter().find(|r| r.id == "ses_2").unwrap();
        assert_eq!(fallback.title, "quiet-wolf");
        assert_eq!(fallback.tokens, 42);
        assert_eq!(fallback.cost, None);
        assert_eq!(fallback.model, None);
        assert_eq!(history_logo(row), crate::icons::WindowLogo::OpenCode);
        assert_eq!(feed.today.sessions, 2);
        assert_eq!(feed.today.tokens, 1342);
        assert_eq!(feed.today.cost, Some(0.5));
        assert_eq!(feed.today.agents, 1);
        assert_eq!(
            feed.today.per_agent,
            vec![AgentUsageToday {
                agent: AgentKind::OpenCode.as_str().to_string(),
                tokens: 1342,
                cost: 0.5,
            }]
        );

        let mut cache = HistoryCache::new();
        let first = cache.history_in(&roots, 10, today_start);
        assert_eq!(first.rows.len(), 3);
        std::thread::sleep(std::time::Duration::from_millis(20));
        create_opencode_db(
            &roots.opencode_db,
            &[(
                "ses_1",
                "/work/opencode",
                Some("OpenCode updated"),
                "open-task",
                0.75,
                (2000, 200, 50, 40, 10),
                now_ms,
            )],
        );
        let updated = cache.history_in(&roots, 10, today_start);
        assert_eq!(updated.rows.len(), 1);
        assert_eq!(updated.rows[0].title, "OpenCode updated");
        assert_eq!(updated.rows[0].tokens, 2300);
        assert_eq!(updated.rows[0].cost, Some(0.75));

        let corrupt = dir.path().join("corrupt-opencode.db");
        std::fs::write(&corrupt, "not a database").unwrap();
        let mut corrupt_roots = roots.clone();
        corrupt_roots.opencode_db = corrupt;
        assert!(recent_rows(&corrupt_roots, 10).is_empty());
        let absent_dir = tempfile::tempdir().unwrap();
        let absent = roots_for(
            absent_dir.path(),
            &absent_dir.path().join("absent-claude"),
            &absent_dir.path().join("absent-codex"),
        );
        assert!(recent_rows(&absent, 10).is_empty());
    }

    #[test]
    fn keeps_new_agents_in_the_limited_list() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let now = now_secs();
        let now_ms = (now as i64) * 1000;
        create_opencode_db(
            &roots.opencode_db,
            &[(
                "ses_old",
                "/work/opencode",
                Some("Old opencode"),
                "old",
                0.0,
                (1, 0, 0, 0, 0),
                now_ms.saturating_sub(60_000),
            )],
        );
        write(
            &roots
                .grok_sessions
                .join("%2Fwork%2Fgrok")
                .join("grok-old")
                .join("summary.json"),
            r#"{"info":{"id":"grok-old","cwd":"/work/grok"},"generated_title":"Old grok"}"#,
        );
        write(
            &roots.droid_sessions.join("p").join("droid-old.jsonl"),
            r#"{"type":"session_start","id":"droid-old","title":"Old droid","cwd":"/work/droid"}"#,
        );
        for index in 0..5 {
            write(
                &claude.join("p").join(format!("c{index}.jsonl")),
                &format!(
                    "{{\"type\":\"user\",\"cwd\":\"/work\",\"message\":{{\"content\":\"claude {index}\"}}}}\n"
                ),
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let rows = recent_rows(&roots, 4);
        let agents: HashSet<&str> = rows.iter().map(|r| r.agent.as_str()).collect();
        assert_eq!(
            agents,
            HashSet::from(["claude", "grok", "droid", "opencode"])
        );
    }

    #[test]
    fn reads_cline_sessions_with_top_level_filter() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        create_cline_db(
            &roots.cline_db,
            &[
                (
                    "cl_1",
                    Some(r#"<user_input mode="act">fix cline parser</user_input>"#),
                    "/work/cline",
                    "2026-12-19T10:00:00Z",
                    Some("2026-12-19T11:00:00Z"),
                    0,
                    1,
                ),
                (
                    "cl_2",
                    None,
                    "/work/project-dir",
                    "2026-12-19T09:00:00Z",
                    None,
                    0,
                    1,
                ),
                (
                    "cl_sub",
                    Some("<user_input mode=\"act\">hidden subagent</user_input>"),
                    "/work/cline",
                    "2026-12-19T12:00:00Z",
                    Some("2026-12-19T12:30:00Z"),
                    1,
                    1,
                ),
                (
                    "cl_non",
                    Some("<user_input mode=\"act\">non interactive</user_input>"),
                    "/work/cline",
                    "2026-12-19T13:00:00Z",
                    Some("2026-12-19T13:30:00Z"),
                    0,
                    0,
                ),
            ],
        );
        let today_start = chrono::DateTime::parse_from_rfc3339("2026-12-19T00:00:00Z")
            .unwrap()
            .timestamp() as u64;
        {
            let conn = rusqlite::Connection::open(&roots.cline_db).unwrap();
            conn.execute(
                "UPDATE sessions SET model = 'deepseek-v4.1-flash' WHERE session_id = 'cl_1'",
                [],
            )
            .unwrap();
        }
        let feed = history_in(&roots, 10, today_start);
        assert_eq!(feed.rows.len(), 2, "{:?}", feed.rows);
        let first = feed.rows.iter().find(|r| r.id == "cl_1").unwrap();
        assert_eq!(first.agent, "cline");
        assert_eq!(first.title, "fix cline parser");
        assert_eq!(first.cwd.as_deref(), Some("/work/cline"));
        assert_eq!(first.tokens, 0);
        assert_eq!(first.cost, None);
        assert_eq!(first.model.as_deref(), Some("deepseek-v4.1-flash"));
        assert_eq!(
            first.last_active,
            chrono::DateTime::parse_from_rfc3339("2026-12-19T11:00:00Z")
                .unwrap()
                .timestamp() as u64
        );
        let fallback = feed.rows.iter().find(|r| r.id == "cl_2").unwrap();
        assert_eq!(fallback.title, "project-dir");
        assert_eq!(fallback.cwd.as_deref(), Some("/work/project-dir"));
        assert_eq!(
            history_logo(first),
            crate::icons::WindowLogo::Terminal,
            "cline has no logo asset and keeps the Terminal fallback"
        );
        assert_eq!(feed.today.sessions, 2);
        assert_eq!(feed.today.agents, 1);

        let mut cache = HistoryCache::new();
        let initial = cache.history_in(&roots, 10, today_start);
        assert_eq!(initial.rows.len(), 2);
        std::thread::sleep(std::time::Duration::from_millis(20));
        create_cline_db(
            &roots.cline_db,
            &[(
                "cl_1",
                Some(r#"<user_input mode="act">cline updated</user_input>"#),
                "/work/cline",
                "2026-12-19T10:00:00Z",
                Some("2026-12-19T11:00:00Z"),
                0,
                1,
            )],
        );
        let updated = cache.history_in(&roots, 10, today_start);
        assert_eq!(updated.rows.len(), 1);
        assert_eq!(updated.rows[0].title, "cline updated");

        let corrupt = dir.path().join("corrupt-cline.db");
        std::fs::write(&corrupt, "not a database").unwrap();
        let mut corrupt_roots = roots.clone();
        corrupt_roots.cline_db = corrupt;
        assert!(recent_rows(&corrupt_roots, 10).is_empty());
        let absent_dir = tempfile::tempdir().unwrap();
        let absent = roots_for(
            absent_dir.path(),
            &absent_dir.path().join("absent-claude"),
            &absent_dir.path().join("absent-codex"),
        );
        assert!(recent_rows(&absent, 10).is_empty());
    }

    #[test]
    fn skips_injected_prompts_and_missing_directories() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        write(
            &claude.join("p").join("only-noise.jsonl"),
            concat!(
                r#"{"type":"user","message":{"content":"<command-name>x</command-name>"}}"#,
                "\n",
                r#"{"type":"user","message":{"content":"[Request interrupted by user]"}}"#,
                "\n"
            ),
        );
        assert!(recent_rows(&roots, 10).is_empty());
        let absent = roots_for(dir.path(), &dir.path().join("absent"), &codex);
        assert!(recent_rows(&absent, 10).is_empty());
    }

    #[test]
    fn custom_titles_win_and_long_titles_are_clipped() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let long = "x".repeat(TITLE_LIMIT + 20);
        write(
            &claude.join("p").join("a.jsonl"),
            &format!(
                "{{\"type\":\"custom-title\",\"customTitle\":\"Named session\"}}\n{{\"type\":\"user\",\"message\":{{\"content\":\"{long}\"}}}}\n"
            ),
        );
        let rows = recent_rows(&roots, 10);
        assert_eq!(rows[0].title, "Named session");

        write(
            &claude.join("p").join("b.jsonl"),
            &format!("{{\"type\":\"user\",\"message\":{{\"content\":\"{long}\"}}}}\n"),
        );
        let rows = recent_rows(&roots, 10);
        let clipped = rows.iter().find(|r| r.id == "b").unwrap();
        assert_eq!(clipped.title.chars().count(), TITLE_LIMIT);
        assert!(clipped.title.ends_with('…'));
    }

    #[test]
    fn cache_reuses_unchanged_files_and_reparses_updated_ones() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let path = claude.join("p").join("cached.jsonl");
        write(
            &path,
            "{\"type\":\"user\",\"cwd\":\"/work\",\"message\":{\"content\":\"first title\"}}\n",
        );
        let mut cache = HistoryCache::new();
        let first = cache.history_in(&roots, 10, 0).rows;
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].title, "first title");
        let cached = cache.history_in(&roots, 10, 0).rows;
        assert_eq!(cached, first);
        std::thread::sleep(std::time::Duration::from_millis(20));
        write(
            &path,
            "{\"type\":\"user\",\"cwd\":\"/work\",\"message\":{\"content\":\"second title\"}}\n",
        );
        let updated = cache.history_in(&roots, 10, 0).rows;
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].title, "second title");
    }

    #[test]
    fn scanner_skips_unchanged_transcripts_and_wakes_on_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        write(
            &claude.join("p").join("one.jsonl"),
            "{\"type\":\"user\",\"message\":{\"content\":\"one\"}}\n",
        );
        let now = std::time::Instant::now();
        let mut scanner = HistoryScanner::new();
        let first = scanner.scan_in(&roots, 10, now, 0, false).unwrap().rows;
        assert_eq!(first.len(), 1);
        assert!(
            scanner
                .scan_in(
                    &roots,
                    10,
                    now + std::time::Duration::from_secs(2),
                    0,
                    false,
                )
                .is_none()
        );
        write(
            &claude.join("p").join("two.jsonl"),
            "{\"type\":\"user\",\"message\":{\"content\":\"two\"}}\n",
        );
        let second = scanner
            .scan_in(
                &roots,
                10,
                now + std::time::Duration::from_secs(4),
                0,
                false,
            )
            .unwrap()
            .rows;
        assert_eq!(second.len(), 2);
    }

    #[test]
    fn scanner_full_scan_fallback_returns_rows_when_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        write(
            &claude.join("p").join("one.jsonl"),
            "{\"type\":\"user\",\"message\":{\"content\":\"one\"}}\n",
        );
        let now = std::time::Instant::now();
        let mut scanner = HistoryScanner::new();
        let first = scanner.scan_in(&roots, 10, now, 0, false).unwrap().rows;
        let again = scanner.scan_in(&roots, 10, now, 0, true).unwrap().rows;
        assert_eq!(again, first);
    }

    #[test]
    fn scanner_detects_updated_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let path = claude.join("p").join("one.jsonl");
        write(
            &path,
            "{\"type\":\"user\",\"message\":{\"content\":\"first title\"}}\n",
        );
        let now = std::time::Instant::now();
        let mut scanner = HistoryScanner::new();
        let first = scanner.scan_in(&roots, 10, now, 0, false).unwrap().rows;
        assert_eq!(first[0].title, "first title");
        std::thread::sleep(std::time::Duration::from_millis(20));
        write(
            &path,
            "{\"type\":\"user\",\"message\":{\"content\":\"second title\"}}\n",
        );
        let updated = scanner
            .scan_in(
                &roots,
                10,
                now + std::time::Duration::from_secs(2),
                0,
                false,
            )
            .unwrap()
            .rows;
        assert_eq!(updated[0].title, "second title");
    }

    #[test]
    fn cache_invalidates_when_usage_db_changes() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let db = roots.omp_home.join("stats.db");
        let now = now_secs();
        let session_file = dir.path().join("omp/session.jsonl");
        write(
            &session_file,
            "{\"type\":\"title\",\"title\":\"Omp session\"}\n{\"type\":\"session\",\"cwd\":\"/work/omp\"}\n",
        );
        create_omp_db(
            &db,
            &[(
                session_file.to_str().unwrap(),
                (now as i64) * 1000,
                (now as i64) * 1000,
                12_000,
                0.04,
            )],
        );
        let today_start = now.saturating_sub(60);
        let mut cache = HistoryCache::new();
        let first = cache.history_in(&roots, 10, today_start);
        assert_eq!(first.rows.len(), 1);
        assert_eq!(first.rows[0].agent, "omp");
        assert_eq!(first.rows[0].tokens, 12_000);
        assert_eq!(first.rows[0].cost, Some(0.04));
        assert_eq!(first.rows[0].title, "Omp session");
        assert_eq!(first.rows[0].cwd.as_deref(), Some("/work/omp"));
        assert_eq!(first.today.sessions, 1);
        assert_eq!(first.today.tokens, 12_000);
        assert_eq!(first.today.cost, Some(0.04));
        std::thread::sleep(std::time::Duration::from_millis(20));
        create_omp_db(
            &db,
            &[(
                session_file.to_str().unwrap(),
                (now as i64) * 1000,
                (now as i64) * 1000,
                30_000,
                0.09,
            )],
        );
        let updated = cache.history_in(&roots, 10, today_start);
        assert_eq!(updated.rows[0].tokens, 30_000);
        assert_eq!(updated.today.tokens, 30_000);
    }

    #[test]
    fn merges_all_sources_and_sums_today_beyond_limit() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let now = now_secs();
        let now_ms = (now as i64) * 1000;
        let yesterday_ms = ((now.saturating_sub(7200)) as i64) * 1000;
        // claude session today (no usage yet)
        write(
            &claude.join("p").join("claude-1.jsonl"),
            "{\"type\":\"user\",\"cwd\":\"/work/claude\",\"message\":{\"content\":\"claude task\"}}\n",
        );
        // codex session today with a token_count event
        write(
            &codex.join("sessions").join("rollout-1.jsonl"),
            concat!(
                "{\"type\":\"session_meta\",\"payload\":{\"id\":\"codex-1\",\"cwd\":\"/work/codex\"}}\n",
                "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"codex task\"}]}}\n",
                "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"total_tokens\":22000}}}}\n",
            ),
        );
        // omp sessions: one today, one two hours ago
        let omp_today = dir.path().join("omp/sessions/today.jsonl");
        let omp_old = dir.path().join("omp/sessions/old.jsonl");
        write(
            &omp_today,
            "{\"type\":\"title\",\"title\":\"omp today\"}\n{\"type\":\"session\",\"cwd\":\"/work/omp\"}\n",
        );
        write(&omp_old, "{\"type\":\"session\",\"cwd\":\"/work/omp\"}\n");
        create_omp_db(
            &roots.omp_home.join("stats.db"),
            &[
                (omp_today.to_str().unwrap(), now_ms, now_ms, 50_000, 0.25),
                (
                    omp_old.to_str().unwrap(),
                    yesterday_ms,
                    yesterday_ms,
                    1_000,
                    0.01,
                ),
            ],
        );
        // goose session today
        let today_stamp = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
        create_goose_db(
            &roots.goose_db,
            &[
                (
                    "g1",
                    "Goose today",
                    "",
                    "/work/goose",
                    &today_stamp,
                    Some(5_000),
                ),
                (
                    "g2",
                    "Goose old",
                    "",
                    "/work/goose",
                    "2020-01-01 00:00:00",
                    Some(700),
                ),
            ],
        );
        let today_start = now.saturating_sub(60);
        let feed = history_in(&roots, 10, today_start);
        assert_eq!(feed.rows.len(), 6, "{:?}", feed.rows);
        let agents: HashSet<&str> = feed.rows.iter().map(|r| r.agent.as_str()).collect();
        assert_eq!(agents, HashSet::from(["claude", "codex", "omp", "goose"]));
        let omp_row = feed
            .rows
            .iter()
            .find(|r| r.agent == "omp" && r.id == omp_today.to_str().unwrap())
            .unwrap();
        assert_eq!(omp_row.tokens, 50_000);
        assert_eq!(omp_row.cost, Some(0.25));
        assert_eq!(omp_row.title, "omp today");
        let codex_row = feed.rows.iter().find(|r| r.agent == "codex").unwrap();
        assert_eq!(codex_row.tokens, 22_000);
        assert_eq!(codex_row.cost, None);
        let goose_row = feed.rows.iter().find(|r| r.agent == "goose").unwrap();
        assert_eq!(goose_row.tokens, 5_000);
        assert_eq!(goose_row.cost, None);
        // today: claude + codex files (2) + omp today (1) + goose today (1)
        assert_eq!(feed.today.sessions, 4);
        assert_eq!(feed.today.tokens, 22_000 + 50_000 + 5_000);
        assert_eq!(feed.today.cost, Some(0.25));
        assert_eq!(feed.today.agents, 4);
        assert_eq!(
            feed.today.per_agent,
            vec![
                AgentUsageToday {
                    agent: AgentKind::Omp.as_str().to_string(),
                    tokens: 50_000,
                    cost: 0.25,
                },
                AgentUsageToday {
                    agent: "codex".to_string(),
                    tokens: 22_000,
                    cost: 0.0,
                },
                AgentUsageToday {
                    agent: AgentKind::Goose.as_str().to_string(),
                    tokens: 5_000,
                    cost: 0.0,
                },
            ],
            "zero-usage claude row is dropped"
        );
        // limit only trims rows, never the today summary
        let limited = history_in(&roots, 1, today_start);
        assert_eq!(limited.rows.len(), 1);
        assert_eq!(limited.today, feed.today);
    }

    #[test]
    fn claude_usage_is_summed_in_cache_and_today() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let path = claude.join("p").join("claude.jsonl");
        let first = concat!(
            "{\"type\":\"user\",\"cwd\":\"/work/claude\",\"message\":{\"content\":\"work\"}}\n",
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"usage\":{\"input_tokens\":1000,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":200,\"output_tokens\":50}}}\n",
        );
        write(&path, first);
        let today_start = now_secs().saturating_sub(60);
        let mut cache = HistoryCache::new();
        let feed = cache.history_in(&roots, 10, today_start);
        assert_eq!(feed.rows.len(), 1);
        assert_eq!(feed.rows[0].agent, "claude");
        assert_eq!(feed.rows[0].tokens, 1250);
        assert_eq!(feed.rows[0].cost, None);
        assert_eq!(feed.today.sessions, 1);
        assert_eq!(feed.today.tokens, 1250);
        assert_eq!(feed.today.cost, None);
        assert_eq!(feed.today.agents, 1);

        let grown = format!(
            "{first}{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"usage\":{{\"input_tokens\":500,\"output_tokens\":100}}}}}}\n"
        );
        write(&path, &grown);
        let updated = cache.history_in(&roots, 10, today_start);
        assert_eq!(updated.rows[0].tokens, 1850);
        assert_eq!(updated.today.tokens, 1850);
    }

    #[test]
    fn zero_cost_omp_today_still_reports_a_cost_field() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let now = now_secs();
        let now_ms = (now as i64) * 1000;
        let session = dir.path().join("omp/sessions/free.jsonl");
        write(&session, "{\"type\":\"session\",\"cwd\":\"/work/omp\"}\n");
        create_omp_db(
            &roots.omp_home.join("stats.db"),
            &[(session.to_str().unwrap(), now_ms, now_ms, 1_000, 0.0)],
        );
        let feed = history_in(&roots, 10, now.saturating_sub(60));
        // omp records cost natively, so today.cost is present even at zero —
        // it is not the same as no source reporting cost.
        assert_eq!(feed.today.cost, Some(0.0));
    }

    #[test]
    fn magpie_key_extracts_the_native_session_uuid() {
        let uuid = "01a33333-3333-7333-8333-333333333333";
        assert_eq!(magpie_key(uuid), uuid);
        assert_eq!(
            magpie_key(&format!(
                "/tmp/sessions/2026-12-17T13-55-49-267Z_{uuid}.jsonl"
            )),
            uuid
        );
        assert_eq!(
            magpie_key(&format!("/tmp/sessions/{uuid}/RexUiTest.jsonl")),
            uuid
        );
        assert_eq!(magpie_key("ses_1"), "ses_1");
    }

    #[test]
    fn agent_kind_round_trips_every_key_and_rejects_unknowns() {
        let keys = [
            "claude", "codex", "omp", "goose", "grok", "droid", "opencode", "cline",
        ];
        for key in keys {
            let kind = AgentKind::from_key(key).unwrap_or_else(|| panic!("{key} not a key"));
            assert_eq!(kind.as_str(), key);
        }
        assert!(AgentKind::from_key("claude-code").is_none());
        assert!(AgentKind::from_key("").is_none());
        assert!(
            AgentKind::from_key("CLAUDE").is_none(),
            "keys are case-sensitive"
        );
    }

    #[test]
    fn agent_kind_and_logo_table_agree() {
        for (kind, _) in HISTORY_AGENT_LOGOS {
            // The table keys must parse back: no phantom strings.
            assert_eq!(AgentKind::from_key(kind.as_str()), Some(*kind));
        }
        // Cline has no logo asset; its key still parses for dispatch.
        assert_eq!(AgentKind::from_key("cline"), Some(AgentKind::Cline));
        // Unknown keys fall back to the Terminal logo.
        assert_eq!(
            history_logo_for_agent("nope"),
            crate::icons::WindowLogo::Terminal
        );
    }

    #[test]
    fn disk_cache_resumes_the_magpie_offset_and_parsed_heads() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let claude_id = "01a33333-3333-7333-8333-333333333333";
        let transcript = claude.join("proj").join(format!("{claude_id}.jsonl"));
        write(
            &transcript,
            "{\"type\":\"user\",\"cwd\":\"/work/cache\",\"message\":{\"content\":\"first prompt\"}}\n",
        );
        write(
            &roots.magpie_usage,
            "{\"session\":\"cache-ses\",\"agent\":\"claude\",\"in\":100,\"out\":10,\"credits\":0.5,\"served\":\"glm-5.3\",\"t\":\"2026-12-19T12:00:00+08:00\"}\n",
        );
        let cache_dir = dir.path().join("state");

        // First invocation: cold scan, then persist.
        let mut first = HistoryCache::load(&cache_dir);
        let feed_one = first.history_in(&roots, 10, today_start_secs());
        first.save(&cache_dir);
        assert!(feed_one.rows.iter().any(|r| r.title == "first prompt"));
        assert!(first.magpie.session("cache-ses").is_some());

        // Append-only growth on both files, as a live session would.
        write(
            &transcript,
            concat!(
                "{\"type\":\"user\",\"cwd\":\"/work/cache\",\"message\":{\"content\":\"first prompt\"}}\n",
                "{\"type\":\"ai-title\",\"aiTitle\":\"cache round trip\"}\n",
            ),
        );
        std::fs::OpenOptions::new()
            .append(true)
            .open(&roots.magpie_usage)
            .unwrap()
            .write_all(b"{\"session\":\"cache-ses\",\"agent\":\"claude\",\"in\":900,\"credits\":0.25,\"t\":\"2026-12-19T12:30:00+08:00\"}\n")
            .unwrap();

        // Second invocation: loads the cache, sees only the delta, and the
        // totals fold — the first line is never re-counted.
        let mut second = HistoryCache::load(&cache_dir);
        let feed_two = second.history_in(&roots, 10, today_start_secs());
        second.save(&cache_dir);
        let usage = second.magpie.session("cache-ses").unwrap();
        assert_eq!(usage.tokens, 1000 + 10);
        assert_eq!(
            (usage.credits * 100.0).round(),
            75.0,
            "credits from both entries folded once each"
        );
        let row = feed_two.rows.iter().find(|r| r.id == claude_id).unwrap();
        assert_eq!(row.title, "cache round trip");
    }

    #[test]
    fn magpie_usage_enriches_history_rows_and_today() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let claude_id = "01a11111-1111-7111-8111-111111111111";
        let cline_id = "01a22222-2222-7222-8222-222222222222";
        let transcript = claude.join("proj").join(format!("{claude_id}.jsonl"));
        write(
            &transcript,
            concat!(
                "{\"type\":\"user\",\"cwd\":\"/work/claude\",\"message\":{\"content\":\"fix magpie\"}}\n",
                "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"usage\":{\"input_tokens\":1000,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":200,\"output_tokens\":50}}}\n",
            ),
        );
        create_cline_db(
            &roots.cline_db,
            &[(
                cline_id,
                Some("<user_input mode=\"act\">cline task</user_input>"),
                "/work/cline",
                "2026-12-19T10:00:00Z",
                Some("2026-12-19T11:00:00Z"),
                0,
                1,
            )],
        );
        write(
            &roots.magpie_usage,
            &format!(
                "{{\"session\":\"{claude_id}\",\"agent\":\"claude\",\"in\":2000,\"out\":100,\"cache_read\":5000,\"cache_write\":0,\"credits\":0.11,\"served\":\"glm-5.3\",\"t\":\"2026-12-19T12:00:00+08:00\"}}\n\
                 {{\"session\":\"{cline_id}\",\"agent\":\"cline\",\"in\":3000,\"credits\":0.02,\"served\":\"deepseek-v4.1-flash\",\"t\":\"2026-12-19T12:05:00+08:00\"}}\n"
            ),
        );
        let fixed_ts = chrono::DateTime::parse_from_rfc3339("2026-12-19T12:00:00+08:00")
            .unwrap()
            .timestamp();
        let day = crate::history_sources::local_day_start_secs(fixed_ts).unwrap();
        let feed = history_in(&roots, 10, day);

        let claude_row = feed.rows.iter().find(|r| r.id == claude_id).unwrap();
        assert_eq!(
            claude_row.tokens, 1250,
            "native claude usage wins over magpie tokens"
        );
        assert_eq!(claude_row.cost, Some(0.11));
        assert_eq!(claude_row.model.as_deref(), Some("glm-5.3"));

        let cline_row = feed.rows.iter().find(|r| r.id == cline_id).unwrap();
        assert_eq!(
            cline_row.tokens, 3000,
            "cline has no native usage so magpie tokens fill in"
        );
        assert_eq!(cline_row.cost, Some(0.02));
        assert_eq!(cline_row.model.as_deref(), Some("deepseek-v4.1-flash"));

        assert_eq!(feed.today.magpie_credits, Some(0.13));
        assert_eq!(feed.today.cost, None);
        assert_eq!(
            feed.today.per_agent,
            vec![
                AgentUsageToday {
                    agent: "claude".to_string(),
                    tokens: 1250,
                    cost: 0.11,
                },
                AgentUsageToday {
                    agent: AgentKind::Cline.as_str().to_string(),
                    tokens: 0,
                    cost: 0.02,
                },
            ],
            "per-agent rows use today's magpie credits per agent"
        );
    }

    #[test]
    fn per_agent_usage_sorts_and_drops_zero_rows() {
        let tokens = HashMap::from([
            ("a".to_string(), 100),
            ("b".to_string(), 900),
            ("c".to_string(), 50),
            ("d".to_string(), 0),
        ]);
        let native_cost = HashMap::from([("b".to_string(), 0.10), ("e".to_string(), 0.05)]);
        let magpie_credits = HashMap::from([("a".to_string(), 0.20), ("c".to_string(), 0.20)]);
        let rows = per_agent_usage(&tokens, &native_cost, &magpie_credits);
        assert_eq!(
            rows,
            vec![
                AgentUsageToday {
                    agent: "a".to_string(),
                    tokens: 100,
                    cost: 0.20,
                },
                AgentUsageToday {
                    agent: "c".to_string(),
                    tokens: 50,
                    cost: 0.20,
                },
                AgentUsageToday {
                    agent: "b".to_string(),
                    tokens: 900,
                    cost: 0.10,
                },
                AgentUsageToday {
                    agent: "e".to_string(),
                    tokens: 0,
                    cost: 0.05,
                },
            ]
        );
    }

    #[test]
    fn magpie_usage_overrides_omp_cost_by_session_uuid_path() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let uuid_a = "01a33333-3333-7333-8333-333333333333";
        let uuid_b = "01a44444-4444-7444-8444-444444444444";
        let file_a = dir.path().join(format!(
            "sessions/proj/2026-12-17T13-55-49-267Z_{uuid_a}.jsonl"
        ));
        let file_b = dir.path().join(format!(
            "sessions/proj/2026-12-17T13-55-49-268Z_{uuid_b}.jsonl"
        ));
        let now = now_secs();
        let now_ms = (now as i64) * 1000;
        create_omp_db(
            &roots.omp_home.join("stats.db"),
            &[
                (file_a.to_str().unwrap(), now_ms, now_ms, 100, 0.5),
                (
                    file_b.to_str().unwrap(),
                    now_ms - 1000,
                    now_ms - 1000,
                    100,
                    0.6,
                ),
            ],
        );
        write(
            &roots.magpie_usage,
            &format!(
                "{{\"session\":\"{uuid_a}\",\"in\":9000,\"credits\":0.02,\"served\":\"glm-5.3\",\"t\":\"2026-12-19T12:00:00+08:00\"}}\n\
                 {{\"session\":\"{uuid_b}\",\"in\":4000,\"credits\":0,\"served\":\"other-model\",\"t\":\"2026-12-19T12:00:00+08:00\"}}\n"
            ),
        );
        let feed = history_in(&roots, 10, now_secs());
        let row_a = feed.rows.iter().find(|r| r.id.contains(uuid_a)).unwrap();
        assert_eq!(row_a.agent, "omp");
        assert_eq!(row_a.tokens, 100, "native omp tokens win");
        assert_eq!(row_a.cost, Some(0.02), "positive magpie credits win");
        assert_eq!(row_a.model.as_deref(), Some("glm-5.3"));

        let row_b = feed.rows.iter().find(|r| r.id.contains(uuid_b)).unwrap();
        assert_eq!(row_b.tokens, 100);
        assert_eq!(
            row_b.cost,
            Some(0.6),
            "zero magpie credits fall back to native omp cost"
        );
        assert_eq!(row_b.model.as_deref(), Some("other-model"));
    }

    #[test]
    fn magpie_usage_updates_incrementally_in_cache() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let claude_id = "01a11111-1111-7111-8111-111111111111";
        let transcript = claude.join("proj").join(format!("{claude_id}.jsonl"));
        write(
            &transcript,
            "{\"type\":\"user\",\"cwd\":\"/work/claude\",\"message\":{\"content\":\"work\"}}\n",
        );
        let line_a = format!(
            "{{\"session\":\"{claude_id}\",\"in\":100,\"credits\":0.11,\"served\":\"glm-5.3\",\"t\":\"2026-12-19T12:00:00+08:00\"}}\n"
        );
        write(&roots.magpie_usage, &line_a);
        let fixed_ts = chrono::DateTime::parse_from_rfc3339("2026-12-19T12:00:00+08:00")
            .unwrap()
            .timestamp();
        let day = crate::history_sources::local_day_start_secs(fixed_ts).unwrap();

        let mut cache = HistoryCache::new();
        let first = cache.history_in(&roots, 10, day);
        let first_row = first.rows.iter().find(|r| r.id == claude_id).unwrap();
        assert_eq!(first_row.cost, Some(0.11));
        assert_eq!(first_row.model.as_deref(), Some("glm-5.3"));
        let fingerprint_before = history_fingerprint(&candidate_files(&roots), &roots, day);

        let line_b = format!(
            "{{\"session\":\"{claude_id}\",\"in\":50,\"credits\":0.05,\"served\":\"glm-5.3-new\",\"t\":\"2026-12-19T12:10:00+08:00\"}}\n"
        );
        write(&roots.magpie_usage, &format!("{line_a}{line_b}"));
        let fingerprint_after = history_fingerprint(&candidate_files(&roots), &roots, day);
        assert_ne!(
            fingerprint_before, fingerprint_after,
            "the scanner fingerprint must notice magpie log growth"
        );

        let updated = cache.history_in(&roots, 10, day);
        let updated_row = updated.rows.iter().find(|r| r.id == claude_id).unwrap();
        assert_eq!(updated_row.tokens, 150);
        assert_eq!(updated_row.cost, Some(0.16));
        assert_eq!(updated_row.model.as_deref(), Some("glm-5.3-new"));
        assert_eq!(updated.today.magpie_credits, Some(0.16));
    }

    #[test]
    fn history_agent_for_program_maps_live_programs_to_history_keys() {
        assert_eq!(history_agent_for_program("claude-code"), Some("claude"));
        assert_eq!(
            history_agent_for_program("/opt/homebrew/bin/omp"),
            Some("omp")
        );
        assert_eq!(history_agent_for_program("codex"), Some("codex"));
        assert_eq!(history_agent_for_program("goose"), Some("goose"));
        assert_eq!(history_agent_for_program("grok"), Some("grok"));
        assert_eq!(history_agent_for_program("droid"), Some("droid"));
        assert_eq!(history_agent_for_program("opencode"), Some("opencode"));
        assert_eq!(history_agent_for_program("cline"), Some("cline"));
        assert_eq!(history_agent_for_program("gemini"), None);
        assert_eq!(history_agent_for_program("zsh"), None);
    }

    fn scan_transcript_lines(
        agent: AgentKind,
        relative_path: &str,
        lines: &[serde_json::Value],
    ) -> Vec<TranscriptCommit> {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let roots = roots_for(dir.path(), &claude, &codex);
        let path = match agent {
            AgentKind::Claude => roots.claude_projects.join(relative_path),
            AgentKind::Codex => roots.codex_home.join(relative_path),
            AgentKind::Omp => roots
                .omp_home
                .join("agent")
                .join("sessions")
                .join(relative_path),
            AgentKind::Droid => roots.droid_sessions.join(relative_path),
            other => panic!("no transcript fixture root for {other:?}"),
        };
        let mut contents = String::new();
        for line in lines {
            contents.push_str(&serde_json::to_string(line).unwrap());
            contents.push('\n');
        }
        write(&path, &contents);
        let mut state = TranscriptScanState::default();
        scan_transcript_commits(&roots, &mut state).commits
    }

    #[test]
    fn claude_tool_result_output_witnesses_commit() {
        let commits = scan_transcript_lines(
            AgentKind::Claude,
            "proj/session.jsonl",
            &[serde_json::json!({
                "type": "user",
                "cwd": "/work/repo",
                "message": {"content": [{
                    "type": "tool_result",
                    "content": "[main abc1234] first\n"
                }]}
            })],
        );
        assert_eq!(commits.len(), 1, "{commits:?}");
        assert_eq!(commits[0].sha, "abc1234");
    }

    #[test]
    fn claude_thinking_text_never_witnesses_commit() {
        let commits = scan_transcript_lines(
            AgentKind::Claude,
            "proj/session.jsonl",
            &[
                serde_json::json!({
                    "type": "assistant",
                    "cwd": "/work/repo",
                    "message": {"content": [{
                        "type": "thinking",
                        "thinking": "[main abc1234] first"
                    }]}
                }),
                serde_json::json!({
                    "type": "assistant",
                    "cwd": "/work/repo",
                    "message": {"content": [{
                        "type": "text",
                        "text": "[main abc1234] first"
                    }]}
                }),
            ],
        );
        assert!(commits.is_empty(), "{commits:?}");
    }

    #[test]
    fn claude_tool_use_input_never_witnesses_commit() {
        let commits = scan_transcript_lines(
            AgentKind::Claude,
            "proj/session.jsonl",
            &[
                serde_json::json!({
                    "type": "assistant",
                    "cwd": "/work/repo",
                    "message": {"content": [{
                        "type": "tool_use",
                        "name": "Write",
                        "input": {
                            "file_path": "/work/repo/draft.md",
                            "content": "[main abc1234] first\n"
                        }
                    }]}
                }),
                serde_json::json!({
                    "type": "user",
                    "cwd": "/work/repo",
                    "toolUseResult": {
                        "type": "create",
                        "filePath": "/work/repo/draft.md",
                        "content": "[main abc1234] first\n",
                        "originalFile": null,
                        "structuredPatch": [],
                        "userModified": false
                    },
                    "message": {"content": [{
                        "type": "tool_result",
                        "content": "File created successfully"
                    }]}
                }),
            ],
        );
        assert!(commits.is_empty(), "{commits:?}");
    }

    #[test]
    fn claude_tool_use_result_stdout_witnesses_commit() {
        let commits = scan_transcript_lines(
            AgentKind::Claude,
            "proj/session.jsonl",
            &[serde_json::json!({
                "type": "user",
                "cwd": "/work/repo",
                "toolUseResult": {
                    "stdout": "On branch main\n[main abc1234] first\n",
                    "stderr": "",
                    "interrupted": false,
                    "isImage": false,
                    "noOutputExpected": false
                },
                "message": {"content": [{
                    "type": "tool_result",
                    "content": "On branch main"
                }]}
            })],
        );
        assert_eq!(commits.len(), 1, "{commits:?}");
        assert_eq!(commits[0].sha, "abc1234");
    }

    #[test]
    fn omp_tool_result_output_witnesses_commit_and_assistant_text_does_not() {
        let commits = scan_transcript_lines(
            AgentKind::Omp,
            "proj/session.jsonl",
            &[
                serde_json::json!({
                    "message": {
                        "role": "toolResult",
                        "content": [{"type": "text", "text": "[main abc1234] first"}]
                    }
                }),
                serde_json::json!({
                    "message": {
                        "role": "assistant",
                        "content": [{"type": "text", "text": "[main abc1234] first"}]
                    }
                }),
                serde_json::json!({
                    "message": {
                        "role": "toolResult",
                        "details": {"cells": [{"output": "[main abc1234] first"}]}
                    }
                }),
            ],
        );
        assert_eq!(commits.len(), 2, "{commits:?}");
        assert!(commits.iter().all(|commit| commit.sha == "abc1234"));
    }

    #[test]
    fn codex_function_call_output_witnesses_and_other_payload_output_does_not() {
        let commits = scan_transcript_lines(
            AgentKind::Codex,
            "sessions/rollout-fixture.jsonl",
            &[
                serde_json::json!({
                    "type": "response_item",
                    "payload": {
                        "type": "function_call_output",
                        "output": "[main abc1234] first\n"
                    }
                }),
                serde_json::json!({
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "output": "[main abc1234] first\n"
                    }
                }),
                serde_json::json!({
                    "type": "event_msg",
                    "payload": {
                        "type": "item_completed",
                        "item": {
                            "type": "CommandExecution",
                            "stdout": "[main abc1234] first\n",
                            "aggregated_output": "",
                            "formatted_output": ""
                        }
                    }
                }),
            ],
        );
        assert_eq!(commits.len(), 2, "{commits:?}");
        assert!(commits.iter().all(|commit| commit.sha == "abc1234"));
    }

    #[test]
    fn droid_tool_result_output_witnesses_commit_and_reasoning_does_not() {
        let commits = scan_transcript_lines(
            AgentKind::Droid,
            "proj/session.jsonl",
            &[
                serde_json::json!({
                    "message": {
                        "role": "tool",
                        "content": [{
                            "type": "tool_result",
                            "content": "[main abc1234] first"
                        }]
                    }
                }),
                serde_json::json!({
                    "message": {
                        "role": "assistant",
                        "chatCompletionReasoningContent": "[main abc1234] first",
                        "content": [{"type": "text", "text": "[main abc1234] first"}]
                    }
                }),
            ],
        );
        assert_eq!(commits.len(), 1, "{commits:?}");
        assert_eq!(commits[0].sha, "abc1234");
    }
}

#[cfg(test)]
mod pane_session_cache_tests {
    use super::*;

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, contents).unwrap();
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

    #[test]
    fn two_consecutive_lookups_walk_once() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let path = dir.path().join("claude/proj/sess-a.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "{\"type\":\"user\",\"cwd\":\"/tmp/repo\",\"message\":{\"content\":\"hi\"}}\n",
        )
        .unwrap();
        let mut cache = PaneSessionCache::new();
        assert_eq!(
            cache.lookup_in(&roots, "claude", "/tmp/repo", "block-a"),
            Some("sess-a".to_string())
        );
        assert_eq!(cache.lookup_count(), 1);
        assert_eq!(
            cache.lookup_in(&roots, "claude", "/tmp/repo", "block-a"),
            Some("sess-a".to_string())
        );
        assert_eq!(cache.lookup_count(), 1);
    }

    #[test]
    fn agents_without_transcript_sources_skip_the_walk() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        assert!(!has_transcript_source(AgentKind::Goose));
        assert!(!has_transcript_source(AgentKind::Grok));
        assert!(!has_transcript_source(AgentKind::OpenCode));
        assert!(!has_transcript_source(AgentKind::Cline));
        assert!(has_transcript_source(AgentKind::Claude));
        assert!(has_transcript_source(AgentKind::Codex));
        assert!(has_transcript_source(AgentKind::Omp));
        assert!(has_transcript_source(AgentKind::Droid));
        let mut cache = PaneSessionCache::new();
        assert_eq!(
            cache.lookup_in(&roots, "goose", "/tmp/repo", "block-a"),
            None
        );
        assert_eq!(cache.lookup_count(), 1);
        assert_eq!(
            cache.lookup_in(&roots, "goose", "/tmp/repo", "block-a"),
            None
        );
        assert_eq!(cache.lookup_count(), 1);
    }

    #[test]
    fn session_belongs_to_block_matches_omp_ids() {
        assert!(session_belongs_to_block(
            "2026-12-24T11-06-08-125Z_01a2a7ba-d17d-7432-b49c-7a0f2fb5c85d",
            "block:01a2a7ba-cc98-760a-ab3f-126f7bf27129"
        ));
        assert!(!session_belongs_to_block(
            "2026-12-24T11-06-08-125Z_01a2a7ba-d17d-7432-b49c-7a0f2fb5c85d",
            "block:01a2a784-e450-7887-abdd-2b5494746e21"
        ));
        assert!(!session_belongs_to_block("sess-a", "block-a"));
        assert!(!session_belongs_to_block("sess_a", "block-a"));
        assert!(!session_belongs_to_block(
            "2026..._xyz",
            "block:nothex-1234"
        ));
    }

    #[test]
    fn tail_match_wins_and_other_panes_do_not_claim_the_same_session() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let cwd = "/tmp/repo";
        let sessions = roots.omp_home.join("agent").join("sessions");
        for name in [
            "2026-12-24T11-06-08-125Z_01a2a7ba-d17d-7432-b49c-7a0f2fb5c85d.jsonl",
            "2026-12-24T11-00-00-000Z_01a2a784-e450-7887-abdd-2b5494746e21.jsonl",
        ] {
            write(
                &sessions.join(name),
                &format!("{{\"type\":\"session\",\"cwd\":\"{cwd}\"}}\n"),
            );
        }
        let mut cache = PaneSessionCache::new();
        let queries = vec![
            PaneSessionQuery {
                agent: "omp".to_string(),
                cwd: cwd.to_string(),
                block_id: "block:01a2a7ba-cc98-760a-ab3f-126f7bf27129".to_string(),
            },
            PaneSessionQuery {
                agent: "omp".to_string(),
                cwd: cwd.to_string(),
                block_id: "block:01a2a784-e450-7887-abdd-2b5494746e21".to_string(),
            },
            PaneSessionQuery {
                agent: "omp".to_string(),
                cwd: cwd.to_string(),
                block_id: "block:01a2ffff-0000-7000-8000-000000000000".to_string(),
            },
        ];
        let resolved = cache.resolve_in(&roots, &queries);
        assert_eq!(
            resolved[0].as_deref(),
            Some("2026-12-24T11-06-08-125Z_01a2a7ba-d17d-7432-b49c-7a0f2fb5c85d")
        );
        assert_eq!(
            resolved[1].as_deref(),
            Some("2026-12-24T11-00-00-000Z_01a2a784-e450-7887-abdd-2b5494746e21")
        );
        assert_eq!(resolved[2], None);
    }

    #[test]
    fn two_panes_without_tail_matches_share_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        let path = dir.path().join("claude/proj/sess-a.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "{\"type\":\"user\",\"cwd\":\"/tmp/repo\",\"message\":{\"content\":\"hi\"}}\n",
        )
        .unwrap();
        let mut cache = PaneSessionCache::new();
        let queries = vec![
            PaneSessionQuery {
                agent: "claude".to_string(),
                cwd: "/tmp/repo".to_string(),
                block_id: "block-first".to_string(),
            },
            PaneSessionQuery {
                agent: "claude".to_string(),
                cwd: "/tmp/repo".to_string(),
                block_id: "block-second".to_string(),
            },
        ];
        let resolved = cache.resolve_in(&roots, &queries);
        assert_eq!(resolved[0].as_deref(), Some("sess-a"));
        assert_eq!(resolved[1], None);
    }
}
