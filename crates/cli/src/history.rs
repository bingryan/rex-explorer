//! Local agent transcript history (Claude Code and Codex).
//!
//! Read-only scan of the transcript files the agents already write under
//! `~/.claude/projects` and `~/.codex/{sessions,archived_sessions}`. Only
//! the head of each file is read: enough for the session title, working
//! directory and metadata. Nothing is copied or modified.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::render::sanitize_terminal_text;

/// One earlier agent session found on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistorySession {
    /// Transcript session id (file stem or Codex meta id).
    pub id: String,
    /// `claude` or `codex`.
    pub agent: String,
    /// Working directory recorded in the transcript, when available.
    pub cwd: Option<String>,
    /// The first user prompt, cleaned and shortened for a list row.
    pub title: String,
    /// File modification time as Unix seconds.
    pub last_active: u64,
}

const TITLE_LIMIT: usize = 160;
const HEAD_BYTES: usize = 512 * 1024;
const HEAD_LINES: usize = 600;

/// Recent Claude Code and Codex transcripts, newest first.
pub fn recent_sessions(limit: usize) -> Vec<HistorySession> {
    HistoryCache::new().recent_sessions(limit)
}

/// Per-file cache for repeated background scans. Transcript heads are parsed
/// once and reused until the file's (path, mtime) key changes, so a periodic
/// rescan only reads new or updated transcripts.
#[derive(Default)]
pub struct HistoryCache {
    parsed: std::collections::HashMap<(PathBuf, u64), Option<HistorySession>>,
}

impl HistoryCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Scan the default Claude and Codex transcript directories.
    pub fn recent_sessions(&mut self, limit: usize) -> Vec<HistorySession> {
        let claude = claude_projects_dir();
        let codex = codex_home();
        self.recent_sessions_in(&claude, &codex, limit)
    }

    /// Testable form: scan explicit Claude projects and Codex home directories.
    pub fn recent_sessions_in(
        &mut self,
        claude_projects: &Path,
        codex_home: &Path,
        limit: usize,
    ) -> Vec<HistorySession> {
        if limit == 0 {
            return Vec::new();
        }
        self.scan_candidates(candidate_files(claude_projects, codex_home), limit)
    }

    fn scan_candidates(
        &mut self,
        mut candidates: Vec<(PathBuf, String, u64)>,
        limit: usize,
    ) -> Vec<HistorySession> {
        candidates.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        let live: std::collections::HashSet<(PathBuf, u64)> = candidates
            .iter()
            .map(|(path, _, modified)| (path.clone(), *modified))
            .collect();
        self.parsed.retain(|key, _| live.contains(key));
        // Do not let one very active agent crowd every other agent out of the
        // list: once `limit` rows are parsed, keep scanning only until a missing
        // agent's newest valid transcript is found.
        let agents_present: std::collections::HashSet<String> = candidates
            .iter()
            .map(|(_, agent, _)| agent.clone())
            .collect();
        let mut seen: std::collections::HashSet<(String, String)> =
            std::collections::HashSet::new();
        let mut found_agents: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut parsed: Vec<HistorySession> = Vec::new();
        for (path, agent, modified) in candidates {
            if parsed.len() >= limit
                && agents_present
                    .iter()
                    .all(|agent| found_agents.contains(agent))
            {
                break;
            }
            let entry = self
                .parsed
                .entry((path.clone(), modified))
                .or_insert_with(|| parse_head(&path, &agent, modified));
            let Some(mut session) = entry.clone() else {
                continue;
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

/// Testable form: scan explicit Claude projects and Codex home directories.
pub fn recent_sessions_in(
    claude_projects: &Path,
    codex_home: &Path,
    limit: usize,
) -> Vec<HistorySession> {
    HistoryCache::new().recent_sessions_in(claude_projects, codex_home, limit)
}

fn candidate_files(claude_projects: &Path, codex_home: &Path) -> Vec<(PathBuf, String, u64)> {
    let mut candidates = Vec::new();
    collect_files(
        claude_projects,
        &mut candidates,
        &|name| name.ends_with(".jsonl") && !name.ends_with(".part"),
        "claude",
    );
    for folder in ["sessions", "archived_sessions"] {
        collect_files(
            &codex_home.join(folder),
            &mut candidates,
            &|name| name.starts_with("rollout-") && name.ends_with(".jsonl"),
            "codex",
        );
    }
    candidates
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HistoryFingerprint {
    files: u64,
    max_modified_nanos: u64,
    sum_modified_nanos: u64,
}

fn history_fingerprint(candidates: &[(PathBuf, String, u64)]) -> HistoryFingerprint {
    let mut fingerprint = HistoryFingerprint {
        files: 0,
        max_modified_nanos: 0,
        sum_modified_nanos: 0,
    };
    for (_, _, modified) in candidates {
        fingerprint.files += 1;
        fingerprint.max_modified_nanos = fingerprint.max_modified_nanos.max(*modified);
        fingerprint.sum_modified_nanos = fingerprint.sum_modified_nanos.wrapping_add(*modified);
    }
    fingerprint
}

/// Background scanner that only reparses transcripts when their metadata
/// changed, with a 60-second fallback for filesystems with coarse mtimes.
#[derive(Default)]
pub struct HistoryScanner {
    cache: HistoryCache,
    last_fingerprint: Option<HistoryFingerprint>,
    last_scan: Option<std::time::Instant>,
}

impl HistoryScanner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Scan the default roots when the transcript fingerprint changed or 60
    /// seconds have elapsed since the last scan. Returns `None` when no scan
    /// ran.
    pub fn recent_sessions(&mut self, limit: usize) -> Option<Vec<HistorySession>> {
        let claude = claude_projects_dir();
        let codex = codex_home();
        let now = std::time::Instant::now();
        let force = self
            .last_scan
            .is_none_or(|last| now.duration_since(last) >= std::time::Duration::from_secs(60));
        self.scan_in(&claude, &codex, limit, now, force)
    }

    fn scan_in(
        &mut self,
        claude_projects: &Path,
        codex_home: &Path,
        limit: usize,
        now: std::time::Instant,
        force: bool,
    ) -> Option<Vec<HistorySession>> {
        let candidates = candidate_files(claude_projects, codex_home);
        let fingerprint = history_fingerprint(&candidates);
        if !force && self.last_fingerprint == Some(fingerprint) {
            return None;
        }
        let rows = self.cache.scan_candidates(candidates, limit);
        self.last_fingerprint = Some(fingerprint);
        self.last_scan = Some(now);
        Some(rows)
    }
}

fn claude_projects_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_default();
    let base = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"));
    base.join("projects")
}

fn codex_home() -> PathBuf {
    if let Some(dir) = std::env::var_os("CODEX_HOME") {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_default();
    home.join(".codex")
}

fn collect_files(
    root: &Path,
    out: &mut Vec<(PathBuf, String, u64)>,
    keep: &dyn Fn(&str) -> bool,
    agent: &str,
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
                out.push((path, agent.to_string(), modified));
            }
        }
    }
}

fn parse_head(path: &Path, agent: &str, modified_nanos: u64) -> Option<HistorySession> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = BufReader::new(file.take(HEAD_BYTES as u64));
    let mut line = String::new();
    let stem = path.file_stem()?.to_string_lossy().to_string();
    let mut id = if agent == "claude" {
        stem
    } else {
        codex_session_id(&stem)
    };
    let mut cwd: Option<String> = None;
    let mut title = String::new();
    let mut custom_title: Option<String> = None;
    let mut codex_subagent = false;
    let is_claude = agent == "claude";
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
        if !title.is_empty() && cwd.is_some() && custom_title.is_some() {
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
    })
}

fn codex_session_id(stem: &str) -> String {
    // rollout-2026-12-17T...-<uuid>; the UUID tail is the session id.
    stem.rsplit('-')
        .next()
        .map(str::to_string)
        .unwrap_or_else(|| stem.to_string())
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

fn clean_text(raw: &str) -> String {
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

fn clip_title(text: &str) -> String {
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

/// Logo/agent label for a history row.
pub fn history_logo(session: &HistorySession) -> crate::icons::WindowLogo {
    match session.agent.as_str() {
        "claude" => crate::icons::WindowLogo::ClaudeCode,
        "codex" => crate::icons::WindowLogo::Codex,
        _ => crate::icons::WindowLogo::Terminal,
    }
}

/// Current wall clock seconds, exposed for callers formatting ages.
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

use std::io::Read as _;

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, contents).unwrap();
    }

    #[test]
    fn clean_text_strips_control_and_escape_characters() {
        assert_eq!(
            clean_text("hello\x1b[31m red\x1b]0;title\x07\u{9b}2J"),
            "hello[31m red]0;title2J"
        );
    }

    #[test]
    fn reads_claude_and_codex_transcripts_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        write(
            &claude.join("proj").join("claude-session-1.jsonl"),
            concat!(
                r#"{"type":"user","cwd":"/work/alpha","isSidechain":true,"message":{"content":"sidechain"}}"#,
                "\n",
                r#"{"type":"user","cwd":"/work/alpha","message":{"content":[{"type":"text","text":"<system-reminder>noise</system-reminder> fix   the parser bug"}]}}"#,
                "\n",
                r#"{"type":"assistant","cwd":"/work/alpha","message":{"content":[{"type":"text","text":"Done"}]}}"#,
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
        let rows = recent_sessions_in(&claude, &codex, 10);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].agent, "codex");
        assert_eq!(rows[0].id, "codex-session-1");
        assert_eq!(rows[0].cwd.as_deref(), Some("/work/beta"));
        assert_eq!(rows[0].title, "write the release notes");
        assert_eq!(rows[1].agent, "claude");
        assert_eq!(rows[1].id, "claude-session-1");
        assert_eq!(rows[1].cwd.as_deref(), Some("/work/alpha"));
        assert_eq!(rows[1].title, "fix the parser bug");
        assert!(rows[0].last_active >= rows[1].last_active);
        assert_eq!(recent_sessions_in(&claude, &codex, 1).len(), 1);
        assert!(recent_sessions_in(&claude, &codex, 0).is_empty());
    }

    #[test]
    fn keeps_an_older_agent_in_the_limited_list() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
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
        let rows = recent_sessions_in(&claude, &codex, 2);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "c3");
        assert_eq!(rows[1].agent, "codex");
        assert_eq!(rows[1].id, "codex-old");
        let one = recent_sessions_in(&claude, &codex, 1);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].id, "c3", "a single slot stays with the newest row");
    }

    #[test]
    fn skips_injected_prompts_and_missing_directories() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        write(
            &claude.join("p").join("only-noise.jsonl"),
            concat!(
                r#"{"type":"user","message":{"content":"<command-name>x</command-name>"}}"#,
                "\n",
                r#"{"type":"user","message":{"content":"[Request interrupted by user]"}}"#,
                "\n"
            ),
        );
        assert!(recent_sessions_in(&claude, &codex, 10).is_empty());
        assert!(recent_sessions_in(&dir.path().join("absent"), &codex, 10).is_empty());
    }

    #[test]
    fn custom_titles_win_and_long_titles_are_clipped() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let long = "x".repeat(TITLE_LIMIT + 20);
        write(
            &claude.join("p").join("a.jsonl"),
            &format!(
                "{{\"type\":\"custom-title\",\"customTitle\":\"Named session\"}}\n{{\"type\":\"user\",\"message\":{{\"content\":\"{long}\"}}}}\n"
            ),
        );
        let rows = recent_sessions_in(&claude, &codex, 10);
        assert_eq!(rows[0].title, "Named session");

        write(
            &claude.join("p").join("b.jsonl"),
            &format!("{{\"type\":\"user\",\"message\":{{\"content\":\"{long}\"}}}}\n"),
        );
        let rows = recent_sessions_in(&claude, &codex, 10);
        let clipped = rows.iter().find(|r| r.id == "b").unwrap();
        assert_eq!(clipped.title.chars().count(), TITLE_LIMIT);
        assert!(clipped.title.ends_with('…'));
    }

    #[test]
    fn cache_reuses_unchanged_files_and_reparses_updated_ones() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let path = claude.join("p").join("cached.jsonl");
        write(
            &path,
            "{\"type\":\"user\",\"cwd\":\"/work\",\"message\":{\"content\":\"first title\"}}\n",
        );
        let mut cache = HistoryCache::new();
        let first = cache.recent_sessions_in(&claude, &codex, 10);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].title, "first title");
        let cached = cache.recent_sessions_in(&claude, &codex, 10);
        assert_eq!(cached, first);
        std::thread::sleep(std::time::Duration::from_millis(20));
        write(
            &path,
            "{\"type\":\"user\",\"cwd\":\"/work\",\"message\":{\"content\":\"second title\"}}\n",
        );
        let updated = cache.recent_sessions_in(&claude, &codex, 10);
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].title, "second title");
    }

    #[test]
    fn scanner_skips_unchanged_transcripts_and_wakes_on_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        write(
            &claude.join("p").join("one.jsonl"),
            "{\"type\":\"user\",\"message\":{\"content\":\"one\"}}\n",
        );
        let now = std::time::Instant::now();
        let mut scanner = HistoryScanner::new();
        let first = scanner.scan_in(&claude, &codex, 10, now, false).unwrap();
        assert_eq!(first.len(), 1);
        assert!(
            scanner
                .scan_in(
                    &claude,
                    &codex,
                    10,
                    now + std::time::Duration::from_secs(2),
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
                &claude,
                &codex,
                10,
                now + std::time::Duration::from_secs(4),
                false,
            )
            .unwrap();
        assert_eq!(second.len(), 2);
    }

    #[test]
    fn scanner_full_scan_fallback_returns_rows_when_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        write(
            &claude.join("p").join("one.jsonl"),
            "{\"type\":\"user\",\"message\":{\"content\":\"one\"}}\n",
        );
        let now = std::time::Instant::now();
        let mut scanner = HistoryScanner::new();
        let first = scanner.scan_in(&claude, &codex, 10, now, false).unwrap();
        let again = scanner.scan_in(&claude, &codex, 10, now, true).unwrap();
        assert_eq!(again, first);
    }

    #[test]
    fn scanner_detects_updated_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        let codex = dir.path().join("codex");
        let path = claude.join("p").join("one.jsonl");
        write(
            &path,
            "{\"type\":\"user\",\"message\":{\"content\":\"first title\"}}\n",
        );
        let now = std::time::Instant::now();
        let mut scanner = HistoryScanner::new();
        let first = scanner.scan_in(&claude, &codex, 10, now, false).unwrap();
        assert_eq!(first[0].title, "first title");
        std::thread::sleep(std::time::Duration::from_millis(20));
        write(
            &path,
            "{\"type\":\"user\",\"message\":{\"content\":\"second title\"}}\n",
        );
        let updated = scanner
            .scan_in(
                &claude,
                &codex,
                10,
                now + std::time::Duration::from_secs(2),
                false,
            )
            .unwrap();
        assert_eq!(updated[0].title, "second title");
    }
}
