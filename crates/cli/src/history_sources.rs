//! Local usage parsers for HISTORY sources.
//!
//! Each parser reads one agent's on-disk data read-only and never panics on
//! missing or drifted files: any failure yields no data for that source.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use chrono::{Local, TimeZone};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::history::{clean_text, clip_title};

const OMP_HEAD_BYTES: u64 = 16 * 1024;
const OMP_HEAD_LINES: usize = 32;
const CODEX_TAIL_BYTES: u64 = 64 * 1024;

/// Claude transcripts larger than this are skipped instead of reading their
/// whole body for usage.
pub const CLAUDE_USAGE_FILE_CAP: u64 = 32 * 1024 * 1024;

/// One omp session rollup row.
#[derive(Debug, Clone, PartialEq)]
pub struct OmpSession {
    pub session_file: String,
    /// Unix seconds.
    pub started_at: u64,
    /// Unix seconds: max(started_at, ended_at).
    pub last_active: u64,
    pub tokens: u64,
    pub cost: f64,
    /// Raw comma-separated model list from the rollup's `models` column.
    pub models: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct OmpToday {
    pub sessions: usize,
    pub tokens: u64,
    pub cost: f64,
}

/// One opencode session row.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCodeSession {
    pub id: String,
    pub title: String,
    pub cwd: Option<String>,
    /// `time_updated` converted from milliseconds to Unix seconds.
    pub last_active: u64,
    pub tokens: u64,
    pub cost: Option<f64>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct OpenCodeToday {
    pub sessions: usize,
    pub tokens: u64,
    pub cost: f64,
}

/// One cline session row.
#[derive(Debug, Clone, PartialEq)]
pub struct ClineSession {
    pub id: String,
    pub title: String,
    pub cwd: Option<String>,
    pub last_active: u64,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ClineToday {
    pub sessions: usize,
}

/// One goose session row.
#[derive(Debug, Clone, PartialEq)]
pub struct GooseSession {
    pub id: String,
    pub title: String,
    pub cwd: Option<String>,
    /// `updated_at` as Unix seconds.
    pub last_active: u64,
    pub tokens: u64,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GooseToday {
    pub sessions: usize,
    pub tokens: u64,
}

fn open_read_only(db_path: &Path) -> Option<Connection> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(5000));
    Some(conn)
}

fn non_negative(value: Option<i64>) -> u64 {
    value.unwrap_or(0).max(0) as u64
}

/// Model labels per session id, read from a column the main row query does
/// not select. Older databases may lack the column; a failed prepare yields
/// an empty map so the session list itself still renders.
fn model_map(conn: &Connection, query: &str) -> HashMap<String, String> {
    let Ok(mut stmt) = conn.prepare(query) else {
        return HashMap::new();
    };
    let Ok(mapped) = stmt.query_map([], |row| {
        let id: Option<String> = row.get(0)?;
        let model: Option<String> = row.get(1)?;
        Ok((id, model))
    }) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for (id, model) in mapped.flatten() {
        if let Some(id) = id
            && let Some(model) = model
            && !model.trim().is_empty()
        {
            out.insert(id, model);
        }
    }
    out
}

/// The head facts of an omp session transcript.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OmpHead {
    pub title: Option<String>,
    pub cwd: Option<String>,
    /// The model from the transcript's first `model_change` / `model_usage`
    /// event, with a leading `magpie/` routing alias stripped. Raw text:
    /// the caller sanitizes it for display.
    pub model: Option<String>,
}

/// Read the title, cwd and model from an omp session transcript's head.
pub fn read_omp_head(path: &Path) -> OmpHead {
    let mut head = OmpHead::default();
    let Ok(file) = std::fs::File::open(path) else {
        return head;
    };
    let mut reader = BufReader::new(file.take(OMP_HEAD_BYTES));
    let mut line = String::new();
    for _ in 0..OMP_HEAD_LINES {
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
        match value.get("type").and_then(|v| v.as_str()) {
            Some("title") if head.title.is_none() => {
                if let Some(text) = value.get("title").and_then(|v| v.as_str())
                    && !text.trim().is_empty()
                {
                    let text = clean_text(text);
                    if !text.is_empty() {
                        head.title = Some(clip_title(&text));
                    }
                }
            }
            Some("session") if head.cwd.is_none() => {
                if let Some(dir) = value.get("cwd").and_then(|v| v.as_str())
                    && !dir.trim().is_empty()
                {
                    head.cwd = Some(dir.to_string());
                }
            }
            Some("model_change") | Some("model_usage") if head.model.is_none() => {
                if let Some(raw) = value.get("model").and_then(|v| v.as_str()) {
                    let raw = raw.strip_prefix("magpie/").unwrap_or(raw).trim();
                    if !raw.is_empty() {
                        head.model = Some(raw.to_string());
                    }
                }
            }
            _ => {}
        }
        if head.title.is_some() && head.cwd.is_some() && head.model.is_some() {
            break;
        }
    }
    head
}

/// Read omp session usage from `~/.omp/stats.db` (`session_rollup`).
///
/// Returns the newest 200 rows for display plus today's full-table totals.
pub fn omp_rows(db_path: &Path, today_start: u64) -> (Vec<OmpSession>, OmpToday) {
    let Some(conn) = open_read_only(db_path) else {
        return (Vec::new(), OmpToday::default());
    };
    let mut sessions = Vec::new();
    let query = "SELECT session_file, CAST(started_at AS INTEGER), \
                 CAST(ended_at AS INTEGER), CAST(COALESCE(total_tokens,0) AS INTEGER), \
                 CAST(COALESCE(cost_total,0) AS REAL) \
                 FROM session_rollup ORDER BY started_at DESC LIMIT 200";
    let rows = {
        let Ok(mut stmt) = conn.prepare(query) else {
            return (Vec::new(), OmpToday::default());
        };
        let mapped = stmt.query_map([], |row| {
            let session_file: Option<String> = row.get(0)?;
            let started_at: Option<i64> = row.get(1)?;
            let ended_at: Option<i64> = row.get(2)?;
            let total_tokens: Option<i64> = row.get(3)?;
            let cost_total: Option<f64> = row.get(4)?;
            Ok((session_file, started_at, ended_at, total_tokens, cost_total))
        });
        let Ok(mapped) = mapped else {
            return (Vec::new(), OmpToday::default());
        };
        let mut collected = Vec::new();
        for row in mapped {
            let Ok(value) = row else {
                return (Vec::new(), OmpToday::default());
            };
            collected.push(value);
        }
        collected
    };
    let models = model_map(
        &conn,
        "SELECT session_file, models FROM session_rollup \
         WHERE models IS NOT NULL AND TRIM(models) != ''",
    );
    for (session_file, started_at, ended_at, total_tokens, cost_total) in rows {
        let Some(session_file) = session_file else {
            continue;
        };
        let started = non_negative(started_at) / 1000;
        let ended = non_negative(ended_at) / 1000;
        let cost = cost_total.filter(|c| c.is_finite()).unwrap_or(0.0).max(0.0);
        let models = models.get(session_file.as_str()).cloned();
        sessions.push(OmpSession {
            session_file,
            started_at: started,
            last_active: started.max(ended),
            tokens: non_negative(total_tokens),
            cost,
            models,
        });
    }
    let today_threshold = (today_start as i64).saturating_mul(1000);
    let today = conn
        .query_row(
            "SELECT COUNT(*), \
             COALESCE(SUM(CAST(total_tokens AS INTEGER)),0), \
             COALESCE(SUM(CAST(cost_total AS REAL)),0) \
             FROM session_rollup WHERE started_at >= ?1",
            [today_threshold],
            |row| {
                let sessions: i64 = row.get(0)?;
                let tokens: i64 = row.get(1)?;
                let cost: f64 = row.get(2)?;
                Ok(OmpToday {
                    sessions: sessions.max(0) as usize,
                    tokens: tokens.max(0) as u64,
                    cost: if cost.is_finite() { cost.max(0.0) } else { 0.0 },
                })
            },
        )
        .unwrap_or_default();
    (sessions, today)
}

const GOOSE_TOKEN_EXPR: &str = "CAST(CASE WHEN total_tokens IS NOT NULL THEN total_tokens \
     WHEN accumulated_total_tokens IS NOT NULL THEN accumulated_total_tokens \
     ELSE COALESCE(input_tokens,0) + COALESCE(output_tokens,0) END AS INTEGER)";

/// Read goose session usage from its sessions SQLite database.
///
/// Returns the newest 200 rows for display plus today's full-table totals.
pub fn goose_rows(db_path: &Path, today_start: u64) -> (Vec<GooseSession>, GooseToday) {
    let Some(conn) = open_read_only(db_path) else {
        return (Vec::new(), GooseToday::default());
    };
    let query = format!(
        "SELECT id, name, description, working_dir, \
         CAST(COALESCE(strftime('%s', updated_at), '0') AS INTEGER), {GOOSE_TOKEN_EXPR} \
         FROM sessions ORDER BY updated_at DESC LIMIT 200"
    );
    let rows = {
        let Ok(mut stmt) = conn.prepare(&query) else {
            return (Vec::new(), GooseToday::default());
        };
        let mapped = stmt.query_map([], |row| {
            let id: Option<String> = row.get(0)?;
            let name: Option<String> = row.get(1)?;
            let description: Option<String> = row.get(2)?;
            let working_dir: Option<String> = row.get(3)?;
            let updated_at: Option<i64> = row.get(4)?;
            let tokens: Option<i64> = row.get(5)?;
            Ok((id, name, description, working_dir, updated_at, tokens))
        });
        let Ok(mapped) = mapped else {
            return (Vec::new(), GooseToday::default());
        };
        let mut collected = Vec::new();
        for row in mapped {
            let Ok(value) = row else {
                return (Vec::new(), GooseToday::default());
            };
            collected.push(value);
        }
        collected
    };
    let model_configs = model_map(
        &conn,
        "SELECT id, model_config_json FROM sessions \
         WHERE model_config_json IS NOT NULL AND TRIM(model_config_json) != ''",
    );
    let mut sessions = Vec::new();
    for (id, name, description, working_dir, updated_at, tokens) in rows {
        let Some(id) = id else {
            continue;
        };
        let model = model_configs
            .get(id.as_str())
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .and_then(|v| {
                v.get("model_name")
                    .and_then(|m| m.as_str())
                    .map(str::to_string)
            });
        let working_dir = working_dir.unwrap_or_default();
        let cwd = if working_dir.trim().is_empty() {
            None
        } else {
            Some(working_dir.clone())
        };
        let raw_title = [name.as_deref(), description.as_deref()]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|text| !text.is_empty())
            .map(str::to_string)
            .or_else(|| {
                Path::new(&working_dir)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| id.clone());
        let title = clip_title(&clean_text(&raw_title));
        sessions.push(GooseSession {
            id,
            title,
            cwd,
            last_active: non_negative(updated_at),
            tokens: non_negative(tokens),
            model,
        });
    }
    let today = conn
        .query_row(
            &format!(
                "SELECT COUNT(*), COALESCE(SUM({GOOSE_TOKEN_EXPR}),0) FROM sessions \
                 WHERE CAST(strftime('%s', updated_at) AS INTEGER) >= ?1"
            ),
            [today_start as i64],
            |row| {
                let sessions: i64 = row.get(0)?;
                let tokens: i64 = row.get(1)?;
                Ok(GooseToday {
                    sessions: sessions.max(0) as usize,
                    tokens: tokens.max(0) as u64,
                })
            },
        )
        .unwrap_or_default();
    (sessions, today)
}

const OPENCODE_TOKEN_EXPR: &str = "CAST(COALESCE(tokens_input,0) + COALESCE(tokens_output,0) \
     + COALESCE(tokens_reasoning,0) + COALESCE(tokens_cache_read,0) \
     + COALESCE(tokens_cache_write,0) AS INTEGER)";

/// opencode's `model` column holds either a plain id or a JSON object
/// (`{"id":"beam-free","providerID":…}`); the id is the display label.
fn opencode_model_label(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        return serde_json::from_str::<serde_json::Value>(trimmed)
            .ok()?
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::to_string);
    }
    Some(raw.to_string())
}

/// Read opencode sessions from its SQLite database (`session_v2`).
///
/// Current opencode keeps sessions in `session_v2`, a superset of the older
/// `session` table; the `event` table is not a complete session list. Query
/// `session_v2` and fall back to `session` only when the newer table is
/// missing or unqueryable. Any failure yields empty defaults.
///
/// Returns the newest 200 rows for display plus today's full-table totals.
pub fn opencode_rows(db_path: &Path, today_start: u64) -> (Vec<OpenCodeSession>, OpenCodeToday) {
    let Some(conn) = open_read_only(db_path) else {
        return (Vec::new(), OpenCodeToday::default());
    };
    for table in ["session_v2", "session"] {
        if let Some(result) = opencode_rows_from_table(&conn, table, today_start) {
            return result;
        }
    }
    (Vec::new(), OpenCodeToday::default())
}

fn opencode_rows_from_table(
    conn: &Connection,
    table: &str,
    today_start: u64,
) -> Option<(Vec<OpenCodeSession>, OpenCodeToday)> {
    let query = format!(
        "SELECT id, directory, title, slug, \
         CAST(COALESCE(cost,0) AS REAL), {OPENCODE_TOKEN_EXPR}, \
         CAST(COALESCE(time_updated,0) AS INTEGER) \
         FROM {table} ORDER BY time_updated DESC LIMIT 200"
    );
    let rows = {
        let mut stmt = conn.prepare(&query).ok()?;
        let mapped = stmt
            .query_map([], |row| {
                let id: Option<String> = row.get(0)?;
                let directory: Option<String> = row.get(1)?;
                let title: Option<String> = row.get(2)?;
                let slug: Option<String> = row.get(3)?;
                let cost: Option<f64> = row.get(4)?;
                let tokens: Option<i64> = row.get(5)?;
                let updated_ms: Option<i64> = row.get(6)?;
                Ok((id, directory, title, slug, cost, tokens, updated_ms))
            })
            .ok()?;
        let mut collected = Vec::new();
        for row in mapped {
            collected.push(row.ok()?);
        }
        collected
    };
    let models = model_map(
        conn,
        &format!("SELECT id, model FROM {table} WHERE model IS NOT NULL AND TRIM(model) != ''"),
    );
    let mut sessions = Vec::new();
    for (id, directory, title, slug, cost, tokens, updated_ms) in rows {
        let Some(id) = id else {
            continue;
        };
        let raw_title = title
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .or_else(|| {
                slug.as_deref()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
            })
            .unwrap_or(id.as_str());
        let title = clip_title(&clean_text(raw_title));
        let cwd = directory
            .map(|dir| dir.trim().to_string())
            .filter(|dir| !dir.is_empty());
        let cost = cost
            .filter(|value| value.is_finite())
            .unwrap_or(0.0)
            .max(0.0);
        let model = models
            .get(id.as_str())
            .cloned()
            .and_then(|raw| opencode_model_label(&raw));
        sessions.push(OpenCodeSession {
            id,
            title,
            cwd,
            last_active: non_negative(updated_ms) / 1000,
            tokens: non_negative(tokens),
            cost: (cost > 0.0).then_some(cost),
            model,
        });
    }
    let threshold = (today_start as i64).saturating_mul(1000);
    let today_query = format!(
        "SELECT COUNT(*), COALESCE(SUM({OPENCODE_TOKEN_EXPR}),0), \
         COALESCE(SUM(CAST(COALESCE(cost,0) AS REAL)),0) \
         FROM {table} WHERE CAST(COALESCE(time_updated,0) AS INTEGER) >= ?1"
    );
    let today = conn
        .query_row(&today_query, [threshold], |row| {
            let sessions: i64 = row.get(0)?;
            let tokens: i64 = row.get(1)?;
            let cost: f64 = row.get(2)?;
            Ok(OpenCodeToday {
                sessions: sessions.max(0) as usize,
                tokens: tokens.max(0) as u64,
                cost: if cost.is_finite() { cost.max(0.0) } else { 0.0 },
            })
        })
        .ok()?;
    Some((sessions, today))
}

/// Read interactive top-level cline sessions from `sessions.db`.
///
/// Only `is_subagent = 0 AND interactive = 1` rows are listed. The schema has
/// no token columns, so usage is row-only.
pub fn cline_rows(db_path: &Path, today_start: u64) -> (Vec<ClineSession>, ClineToday) {
    let Some(conn) = open_read_only(db_path) else {
        return (Vec::new(), ClineToday::default());
    };
    let query = "SELECT session_id, prompt, cwd, \
                 CAST(COALESCE(strftime('%s', ended_at), \
                              strftime('%s', started_at), '0') AS INTEGER) \
                 FROM sessions WHERE is_subagent = 0 AND interactive = 1 \
                 ORDER BY COALESCE(ended_at, started_at) DESC LIMIT 200";
    let rows = {
        let Ok(mut stmt) = conn.prepare(query) else {
            return (Vec::new(), ClineToday::default());
        };
        let Ok(mapped) = stmt.query_map([], |row| {
            let id: Option<String> = row.get(0)?;
            let prompt: Option<String> = row.get(1)?;
            let cwd: Option<String> = row.get(2)?;
            let last_active: Option<i64> = row.get(3)?;
            Ok((id, prompt, cwd, last_active))
        }) else {
            return (Vec::new(), ClineToday::default());
        };
        let mut collected = Vec::new();
        for row in mapped {
            let Ok(value) = row else {
                return (Vec::new(), ClineToday::default());
            };
            collected.push(value);
        }
        collected
    };
    let models = model_map(
        &conn,
        "SELECT session_id, model FROM sessions \
         WHERE is_subagent = 0 AND interactive = 1 \
         AND model IS NOT NULL AND TRIM(model) != ''",
    );
    let mut sessions = Vec::new();
    for (id, prompt, cwd, last_active) in rows {
        let Some(id) = id else {
            continue;
        };
        let cwd = cwd
            .map(|dir| dir.trim().to_string())
            .filter(|dir| !dir.is_empty());
        let cleaned = clean_text(&strip_wrapper_tags(prompt.as_deref().unwrap_or_default()));
        let title = if !cleaned.is_empty() {
            clip_title(&cleaned)
        } else if let Some(base) = cwd
            .as_deref()
            .and_then(|dir| Path::new(dir).file_name())
            .and_then(|name| name.to_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            clip_title(&clean_text(base))
        } else {
            clip_title(&clean_text(&id))
        };
        let model = models.get(id.as_str()).cloned();
        sessions.push(ClineSession {
            id,
            title,
            cwd,
            last_active: non_negative(last_active),
            model,
        });
    }
    let today = conn
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE is_subagent = 0 AND interactive = 1 \
             AND CAST(COALESCE(strftime('%s', ended_at), \
                               strftime('%s', started_at), '0') AS INTEGER) >= ?1",
            [today_start as i64],
            |row| {
                let sessions: i64 = row.get(0)?;
                Ok(ClineToday {
                    sessions: sessions.max(0) as usize,
                })
            },
        )
        .unwrap_or_default();
    (sessions, today)
}

fn strip_wrapper_tags(raw: &str) -> String {
    let mut text = raw.trim();
    while let Some(rest) = text.strip_prefix('<') {
        let Some(end) = rest.find('>') else {
            break;
        };
        let tag = &rest[..end];
        let name = tag.split_whitespace().next().unwrap_or("");
        if name.is_empty()
            || name.starts_with('/')
            || name.starts_with('!')
            || name.starts_with('?')
        {
            break;
        }
        let close = format!("</{name}>");
        if text.ends_with(&close) {
            let inner_end = text.len() - close.len();
            let inner_start = end + 2;
            if inner_start > inner_end {
                break;
            }
            text = &text[inner_start..inner_end];
        } else {
            text = &rest[end + 1..];
        }
        text = text.trim();
    }
    text.to_string()
}

/// Cumulative token usage of a Codex rollout, read from the last `token_count`
/// event in the final 64 KiB of the file.
pub fn codex_usage(rollout_path: &Path) -> Option<u64> {
    let meta = std::fs::metadata(rollout_path).ok()?;
    let size = meta.len();
    if size == 0 {
        return None;
    }
    let mut file = std::fs::File::open(rollout_path).ok()?;
    let start = size.saturating_sub(CODEX_TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        if value.get("type").and_then(|v| v.as_str()) != Some("event_msg") {
            continue;
        }
        let Some(payload) = value.get("payload") else {
            continue;
        };
        if payload.get("type").and_then(|v| v.as_str()) != Some("token_count") {
            continue;
        }
        return payload
            .get("info")
            .and_then(|info| info.get("total_token_usage"))
            .and_then(|usage| usage.get("total_tokens"))
            .and_then(|total| total.as_u64());
    }
    None
}

/// Incremental token accounting for one Claude Code transcript.
///
/// `offset` is where the unparsed tail begins and `partial` holds the bytes
/// from `offset` to EOF. Complete newline-terminated lines are parsed once
/// and folded into `committed`; a trailing partial line is re-parsed on every
/// update (so a static final line still counts) but never committed until a
/// newline arrives.
///
/// Serde round-trips the committed position (not `partial`: those bytes are
/// re-read from `offset` on the next update anyway — they were never
/// committed), which is what lets a cold CLI invocation resume from a
/// saved state instead of re-reading a transcript from byte zero.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClaudeUsageState {
    offset: u64,
    committed: u64,
    #[serde(skip)]
    partial: Vec<u8>,
    mtime_nanos: u64,
    size: u64,
}

impl ClaudeUsageState {
    /// Tokens parsed so far, including any parseable trailing partial line.
    pub fn tokens(&self) -> u64 {
        self.committed
            .saturating_add(claude_line_tokens(&String::from_utf8_lossy(&self.partial)))
    }

    /// Update from the file's current metadata, parsing only newly readable
    /// bytes unless the file shrank or was rewritten in place.
    pub fn update(&mut self, path: &Path, mtime_nanos: u64, size: u64) -> u64 {
        if size > CLAUDE_USAGE_FILE_CAP {
            *self = Self::default();
            return 0;
        }
        let rewritten = size < self.size
            || (size == self.size && mtime_nanos != self.mtime_nanos)
            || size < self.offset;
        if rewritten {
            self.offset = 0;
            self.committed = 0;
            self.partial.clear();
        }
        let Ok(mut file) = std::fs::File::open(path) else {
            return self.tokens();
        };
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return self.tokens();
        }
        let remaining = size.saturating_sub(self.offset);
        let mut buf = Vec::new();
        if (&mut file).take(remaining).read_to_end(&mut buf).is_err() {
            return self.tokens();
        }
        self.partial = buf;
        let mut consumed = 0usize;
        let mut line_start = 0usize;
        let mut added = 0u64;
        for (index, byte) in self.partial.iter().enumerate() {
            if *byte == b'\n' {
                added = added.saturating_add(claude_line_tokens(&String::from_utf8_lossy(
                    &self.partial[line_start..index],
                )));
                line_start = index + 1;
                consumed = index + 1;
            }
        }
        if consumed > 0 {
            self.committed = self.committed.saturating_add(added);
            self.offset = self.offset.saturating_add(consumed as u64);
            self.partial.drain(..consumed);
        }
        self.mtime_nanos = mtime_nanos;
        self.size = size;
        self.tokens()
    }
}

/// Tokens carried by one Claude Code JSONL line: an assistant message's
/// per-request usage fields summed, or 0 for any other line.
pub fn claude_line_tokens(line: &str) -> u64 {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return 0;
    };
    let kind = value.get("type").and_then(|v| v.as_str());
    let role = value
        .get("message")
        .and_then(|message| message.get("role"))
        .and_then(|role| role.as_str());
    let assistant = kind == Some("assistant") || (kind.is_none() && role == Some("assistant"));
    if !assistant {
        return 0;
    }
    let Some(usage) = value
        .get("message")
        .and_then(|message| message.get("usage"))
    else {
        return 0;
    };
    [
        "input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
        "output_tokens",
    ]
    .iter()
    .filter_map(|field| usage.get(*field).and_then(|value| value.as_u64()))
    .fold(0u64, u64::saturating_add)
}

/// Aggregated gateway usage for one native agent session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MagpieSessionUsage {
    pub tokens: u64,
    pub credits: f64,
    pub served_model: Option<String>,
    pub requests: u64,
}

/// JSON cannot key a map by a `(u64, String)` tuple, so the day-by-agent
/// credit table serializes as a flat entry list both ways.
mod tuple_key_map {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<S, V>(
        map: &BTreeMap<(u64, String), V>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        V: Serialize,
    {
        let entries: Vec<(&u64, &String, &V)> = map
            .iter()
            .map(|((day, agent), credits)| (day, agent, credits))
            .collect();
        entries.serialize(serializer)
    }

    pub fn deserialize<'de, D, V>(deserializer: D) -> Result<BTreeMap<(u64, String), V>, D::Error>
    where
        D: Deserializer<'de>,
        V: Deserialize<'de>,
    {
        let entries: Vec<(u64, String, V)> = Vec::deserialize(deserializer)?;
        Ok(entries
            .into_iter()
            .map(|(day, agent, credits)| ((day, agent), credits))
            .collect())
    }
}

/// Incremental accounting for the magpie gateway's append-only request log.
///
/// `offset` is the byte position just past the last newline-terminated line
/// folded into `sessions` and `daily_credits`. A trailing line without a
/// newline leaves `offset` at its start and is re-read (and only parsed once
/// the newline lands) on the next update, so it never double-counts.
///
/// Serde round-trips the whole state so a cold CLI invocation resumes at
/// the saved offset instead of re-parsing the entire log.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MagpieUsageState {
    offset: u64,
    mtime_nanos: u64,
    size: u64,
    sessions: HashMap<String, MagpieSessionUsage>,
    /// Credits keyed by local-day-start Unix seconds.
    daily_credits: BTreeMap<u64, f64>,
    /// Credits keyed by local-day-start Unix seconds and agent name.
    #[serde(with = "tuple_key_map")]
    daily_agent_credits: BTreeMap<(u64, String), f64>,
}

impl MagpieUsageState {
    pub fn session(&self, key: &str) -> Option<&MagpieSessionUsage> {
        self.sessions.get(key)
    }

    pub fn credits_on_day(&self, day_start: u64) -> f64 {
        self.daily_credits.get(&day_start).copied().unwrap_or(0.0)
    }

    pub fn credits_on_day_by_agent(&self, day_start: u64) -> HashMap<String, f64> {
        let mut out = HashMap::new();
        for ((day, agent), credits) in &self.daily_agent_credits {
            if *day == day_start {
                *out.entry(agent.clone()).or_insert(0.0) += credits;
            }
        }
        out
    }

    /// Update from the file's current metadata, parsing only newly readable
    /// bytes unless the file shrank or was rewritten in place.
    pub fn update(&mut self, path: &Path, mtime_nanos: u64, size: u64) {
        if size == self.size && mtime_nanos == self.mtime_nanos {
            return;
        }
        let rewritten = size < self.size
            || (size == self.size && mtime_nanos != self.mtime_nanos)
            || size < self.offset;
        if rewritten {
            *self = Self::default();
        }
        if size == 0 {
            return;
        }
        let Ok(mut file) = std::fs::File::open(path) else {
            return;
        };
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let remaining = size.saturating_sub(self.offset);
        let mut reader = BufReader::with_capacity(64 * 1024, (&mut file).take(remaining));
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) => break,
                Ok(n) if buf.last() == Some(&b'\n') => {
                    parse_magpie_line(
                        &String::from_utf8_lossy(&buf[..n - 1]),
                        &mut self.sessions,
                        &mut self.daily_credits,
                        &mut self.daily_agent_credits,
                    );
                    self.offset = self.offset.saturating_add(n as u64);
                }
                Ok(_) => break,
                Err(_) => return,
            }
        }
        self.mtime_nanos = mtime_nanos;
        self.size = size;
    }
}

/// Local midnight of the day containing `timestamp`, as Unix seconds.
pub(crate) fn local_day_start_secs(timestamp: i64) -> Option<u64> {
    let dt = Local.timestamp_opt(timestamp, 0).earliest()?;
    let midnight = dt.date_naive().and_hms_opt(0, 0, 0)?;
    Local
        .from_local_datetime(&midnight)
        .earliest()
        .map(|day| day.timestamp().max(0) as u64)
}

fn parse_magpie_line(
    line: &str,
    sessions: &mut HashMap<String, MagpieSessionUsage>,
    daily_credits: &mut BTreeMap<u64, f64>,
    daily_agent_credits: &mut BTreeMap<(u64, String), f64>,
) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return;
    };
    let agent = value
        .get("agent")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let credits = value
        .get("credits")
        .and_then(|v| v.as_f64())
        .filter(|c| c.is_finite());
    if let Some(credits) = credits
        && let Some(day) = value
            .get("t")
            .and_then(|v| v.as_str())
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .and_then(|t| local_day_start_secs(t.timestamp()))
    {
        *daily_credits.entry(day).or_insert(0.0) += credits;
        if let Some(agent) = &agent {
            *daily_agent_credits
                .entry((day, agent.clone()))
                .or_insert(0.0) += credits;
        }
    }
    let key = value
        .get("session")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            value
                .get("native_session")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    let Some(key) = key else {
        return;
    };
    let field = |name: &str| value.get(name).and_then(|v| v.as_u64()).unwrap_or(0);
    let tokens = field("in")
        .saturating_add(field("out"))
        .saturating_add(field("cache_read"))
        .saturating_add(field("cache_write"));
    let usage = sessions.entry(key.to_string()).or_default();
    usage.tokens = usage.tokens.saturating_add(tokens);
    if let Some(credits) = credits {
        usage.credits += credits;
    }
    usage.requests = usage.requests.saturating_add(1);
    let model = ["served", "model"].iter().find_map(|name| {
        value
            .get(*name)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|m| !m.is_empty() && *m != "auto")
    });
    if let Some(model) = model {
        usage.served_model = Some(model.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, contents).unwrap();
    }

    fn create_omp_db(path: &Path, rows: &[(&str, i64, i64, i64, f64)]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_rollup (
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

    fn create_goose_db(path: &Path, rows: &[GooseFixtureRow<'_>]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL DEFAULT '',
                description TEXT NOT NULL DEFAULT '',
                working_dir TEXT NOT NULL,
                created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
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
    fn omp_rows_read_tokens_cost_and_today_totals() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("stats.db");
        let session_a = dir.path().join("sessions/proj/session-a.jsonl");
        let session_b = dir.path().join("sessions/proj/session-b.jsonl");
        write(
            &session_a,
            concat!(
                "{\"type\":\"title\",\"title\":\"Fix the parser\"}\n",
                "{\"type\":\"session\",\"cwd\":\"/work/a\"}\n",
            ),
        );
        write(&session_b, "{\"type\":\"session\"}\n");
        create_omp_db(
            &db,
            &[
                (
                    session_a.to_str().unwrap(),
                    1_800_000_000_000,
                    1_800_000_060_000,
                    42_000,
                    0.1234,
                ),
                (
                    session_b.to_str().unwrap(),
                    1_700_000_000_000,
                    1_700_000_000_000,
                    9_000,
                    0.01,
                ),
            ],
        );
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE session_rollup SET ended_at = 1800000060000.5 WHERE session_file = ?1",
            [session_a.to_str().unwrap()],
        )
        .unwrap();
        let today_start = 1_799_000_000;
        let (rows, today) = omp_rows(&db, today_start);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].session_file, session_a.to_str().unwrap());
        assert_eq!(rows[0].started_at, 1_800_000_000);
        assert_eq!(rows[0].last_active, 1_800_000_060);
        assert_eq!(rows[0].tokens, 42_000);
        assert_eq!(rows[0].cost, 0.1234);
        assert_eq!(rows[1].last_active, 1_700_000_000);
        assert_eq!(
            today,
            OmpToday {
                sessions: 1,
                tokens: 42_000,
                cost: 0.1234
            }
        );

        let head = read_omp_head(&session_a);
        assert_eq!(head.title.as_deref(), Some("Fix the parser"));
        assert_eq!(head.cwd.as_deref(), Some("/work/a"));
        let head = read_omp_head(&session_b);
        assert_eq!(head.title, None);
        assert_eq!(head.cwd, None);
    }

    #[test]
    fn omp_head_reads_the_model_from_model_change_events() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join("live.jsonl");
        write(
            &session,
            concat!(
                "{\"type\":\"title\",\"title\":\"Live omp task\"}\n",
                "{\"type\":\"session\",\"version\":3,\"cwd\":\"/work/a\"}\n",
                "{\"type\":\"model_change\",\"model\":\"magpie/auto/deepseek-v4.1-flash-1214\"}\n",
            ),
        );
        let head = read_omp_head(&session);
        assert_eq!(head.title.as_deref(), Some("Live omp task"));
        assert_eq!(head.cwd.as_deref(), Some("/work/a"));
        assert_eq!(
            head.model.as_deref(),
            Some("auto/deepseek-v4.1-flash-1214"),
            "the magpie routing alias is stripped"
        );
    }

    #[test]
    fn omp_missing_or_corrupt_db_yields_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent.db");
        assert_eq!(omp_rows(&missing, 0), (Vec::new(), OmpToday::default()));
        let corrupt = dir.path().join("corrupt.db");
        std::fs::write(&corrupt, "not a database").unwrap();
        assert_eq!(omp_rows(&corrupt, 0), (Vec::new(), OmpToday::default()));
    }

    #[test]
    fn goose_rows_read_titles_tokens_and_null_columns() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.db");
        create_goose_db(
            &db,
            &[
                (
                    "g1",
                    "Named session",
                    "",
                    "/work/one",
                    "2026-12-19 10:00:00",
                    Some(12_345),
                ),
                (
                    "g2",
                    "",
                    "",
                    "/work/project-dir",
                    "2026-12-18 10:00:00",
                    None,
                ),
                ("g3", "", "A description", "", "2026-12-17 10:00:00", None),
            ],
        );
        let today_start = chrono::DateTime::parse_from_rfc3339("2026-12-19T00:00:00Z")
            .unwrap()
            .timestamp() as u64;
        let (rows, today) = goose_rows(&db, today_start);
        assert_eq!(rows.len(), 3);
        let g1 = rows.iter().find(|r| r.id == "g1").unwrap();
        assert_eq!(g1.title, "Named session");
        assert_eq!(g1.cwd.as_deref(), Some("/work/one"));
        assert_eq!(g1.tokens, 12_345);
        assert_eq!(g1.last_active, today_start + 10 * 3600);
        let g2 = rows.iter().find(|r| r.id == "g2").unwrap();
        assert_eq!(g2.title, "project-dir");
        assert_eq!(g2.tokens, 0);
        let g3 = rows.iter().find(|r| r.id == "g3").unwrap();
        assert_eq!(g3.title, "A description");
        assert_eq!(g3.cwd, None);
        assert_eq!(
            today,
            GooseToday {
                sessions: 1,
                tokens: 12_345
            }
        );
    }

    #[test]
    fn goose_missing_db_yields_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            goose_rows(&dir.path().join("absent.db"), 0),
            (Vec::new(), GooseToday::default())
        );
    }

    #[test]
    fn goose_rows_read_model_from_model_config_json() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.db");
        let conn = Connection::open(&db).unwrap();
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
                accumulated_total_tokens INTEGER,
                model_config_json TEXT
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, working_dir, updated_at, model_config_json) \
             VALUES ('g1', '/work/one', '2026-12-19 10:00:00', ?1)",
            [r#"{"model_name":"gemini-2.5-pro","context_limit":1048576}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, working_dir, updated_at, model_config_json) \
             VALUES ('g2', '/work/two', '2026-12-19 11:00:00', 'not json')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, working_dir, updated_at) \
             VALUES ('g3', '/work/three', '2026-12-19 12:00:00')",
            [],
        )
        .unwrap();
        let (rows, _) = goose_rows(&db, 0);
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows.iter().find(|r| r.id == "g1").unwrap().model.as_deref(),
            Some("gemini-2.5-pro")
        );
        assert_eq!(rows.iter().find(|r| r.id == "g2").unwrap().model, None);
        assert_eq!(rows.iter().find(|r| r.id == "g3").unwrap().model, None);
    }

    #[test]
    fn opencode_model_column_accepts_plain_and_json_values() {
        assert_eq!(
            opencode_model_label("claude-sonnet-5").as_deref(),
            Some("claude-sonnet-5")
        );
        assert_eq!(
            opencode_model_label(r#"{"id":"beam-free","providerID":"opencode-go"}"#).as_deref(),
            Some("beam-free")
        );
        assert_eq!(opencode_model_label("{broken"), None);
        assert_eq!(opencode_model_label(r#"{"providerID":"x"}"#), None);
    }

    #[test]
    fn omp_rows_read_models_column() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("stats.db");
        let session = dir.path().join("sessions/proj/omp-model.jsonl");
        write(&session, "{\"type\":\"session\"}\n");
        create_omp_db(
            &db,
            &[(
                session.to_str().unwrap(),
                1_800_000_000_000,
                1_800_000_000_000,
                10,
                0.0,
            )],
        );
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE session_rollup SET models = 'auto/old,glm-5.3' WHERE session_file = ?1",
            [session.to_str().unwrap()],
        )
        .unwrap();
        let (rows, _) = omp_rows(&db, 0);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].models.as_deref(),
            Some("auto/old,glm-5.3"),
            "the raw comma list is preserved; history.rs picks the last entry"
        );
    }

    fn assistant_line(input: u64, creation: u64, read: u64, output: u64) -> String {
        format!(
            "{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"usage\":{{\"input_tokens\":{input},\"cache_creation_input_tokens\":{creation},\"cache_read_input_tokens\":{read},\"output_tokens\":{output}}}}}}}\n"
        )
    }

    #[test]
    fn claude_state_sums_assistant_usage_and_ignores_other_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let content = format!(
            "{}{}{}{}",
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n",
            assistant_line(100, 10, 20, 5),
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\"}}\n",
            assistant_line(50, 0, 0, 7),
        );
        write(&path, &content);
        let size = content.len() as u64;
        let mut state = ClaudeUsageState::default();
        assert_eq!(state.update(&path, 1, size), 192);
        assert_eq!(state.tokens(), 192);
    }

    #[test]
    fn claude_state_parses_only_grown_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("grow.jsonl");
        let first = assistant_line(100, 0, 0, 5);
        write(&path, &first);
        let mut state = ClaudeUsageState::default();
        assert_eq!(state.update(&path, 1, first.len() as u64), 105);

        let second = assistant_line(10, 0, 0, 1);
        let content = format!("{first}{second}");
        write(&path, &content);
        assert_eq!(state.update(&path, 2, content.len() as u64), 116);
    }

    #[test]
    fn claude_state_handles_partial_lines_without_double_counting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("partial.jsonl");
        let first = assistant_line(100, 0, 0, 5);
        write(&path, &first);
        let mut state = ClaudeUsageState::default();
        assert_eq!(state.update(&path, 1, first.len() as u64), 105);

        let partial = "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"usage\":{\"input_tokens\":7,\"output_tokens\":3}}}";
        let with_partial = format!("{first}{partial}");
        write(&path, &with_partial);
        assert_eq!(
            state.update(&path, 2, with_partial.len() as u64),
            115,
            "the trailing partial line still counts once parseable"
        );

        let completed = format!("{with_partial}\n");
        write(&path, &completed);
        assert_eq!(
            state.update(&path, 3, completed.len() as u64),
            115,
            "completing the line must not double-count it"
        );

        let extra = assistant_line(2, 0, 0, 1);
        let with_extra = format!("{completed}{extra}");
        write(&path, &with_extra);
        assert_eq!(state.update(&path, 4, with_extra.len() as u64), 118);
    }

    #[test]
    fn claude_state_resets_on_shrink_and_same_size_rewrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rewrite.jsonl");
        let first = assistant_line(100, 0, 0, 5);
        write(&path, &first);
        let mut state = ClaudeUsageState::default();
        assert_eq!(state.update(&path, 1, first.len() as u64), 105);

        // Shrink to a shorter file: reparse from zero.
        let shorter = assistant_line(4, 0, 0, 0);
        write(&path, &shorter);
        assert_eq!(state.update(&path, 2, shorter.len() as u64), 4);

        // Same byte size, changed mtime: also a rewrite.
        let same_size = assistant_line(9, 0, 0, 0);
        assert_eq!(same_size.len(), shorter.len());
        write(&path, &same_size);
        assert_eq!(state.update(&path, 3, same_size.len() as u64), 9);
    }

    #[test]
    fn claude_state_skips_files_over_the_cap_and_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big.jsonl");
        let file = std::fs::File::create(&big).unwrap();
        file.set_len(CLAUDE_USAGE_FILE_CAP + 1).unwrap();
        let mut state = ClaudeUsageState::default();
        assert_eq!(state.update(&big, 1, CLAUDE_USAGE_FILE_CAP + 1), 0);
        assert_eq!(
            ClaudeUsageState::default().update(&dir.path().join("missing.jsonl"), 1, 100),
            0
        );
    }

    #[test]
    fn codex_usage_reads_the_last_token_count_event() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout-1.jsonl");
        write(
            &path,
            concat!(
                "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"total_tokens\":111}}}}\n",
                "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"total_tokens\":222}}}}\n",
            ),
        );
        assert_eq!(codex_usage(&path), Some(222));

        let head_only = dir.path().join("rollout-head.jsonl");
        let mut content = String::from(
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"total_tokens\":111}}}}\n",
        );
        content.push_str(&"x".repeat(70 * 1024));
        content.push('\n');
        write(&head_only, &content);
        assert_eq!(
            codex_usage(&head_only),
            None,
            "only the final 64 KiB is scanned"
        );

        let none = dir.path().join("rollout-none.jsonl");
        write(&none, "{\"type\":\"session_meta\",\"payload\":{}}\n");
        assert_eq!(codex_usage(&none), None);
        assert_eq!(codex_usage(&dir.path().join("missing.jsonl")), None);
    }

    #[test]
    fn magpie_state_aggregates_sessions_and_newest_served_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.jsonl");
        let content = concat!(
            "{\"session\":\"s1\",\"in\":100,\"out\":20,\"cache_read\":300,\"cache_write\":5,\"credits\":0.11,\"served\":\"glm-5.3\",\"t\":\"2026-12-19T10:00:00+08:00\"}\n",
            "{\"session\":\"s1\",\"in\":10,\"credits\":0.04,\"served\":\"auto\",\"model\":\"auto\"}\n",
            "{\"native_session\":\"s2\",\"in\":7,\"out\":3}\n",
            "not json\n",
            "{\"agent\":\"magpie\",\"in\":50}\n",
            "{\"session\":\"s1\",\"model\":\"deepseek-v4.1-flash\",\"served\":null}\n",
        );
        write(&path, content);
        let mut state = MagpieUsageState::default();
        state.update(&path, 1, content.len() as u64);

        let s1 = state.session("s1").unwrap();
        assert_eq!(s1.tokens, 425 + 10);
        assert_eq!(s1.requests, 3);
        assert!((s1.credits - 0.15).abs() < 1e-9);
        assert_eq!(
            s1.served_model.as_deref(),
            Some("deepseek-v4.1-flash"),
            "auto values are ignored and a null served falls back to model"
        );
        let s2 = state.session("s2").unwrap();
        assert_eq!(s2.tokens, 10);
        assert_eq!(s2.requests, 1);
        assert_eq!(s2.credits, 0.0);
        assert_eq!(s2.served_model, None);
        assert!(state.session("magpie").is_none());
    }

    #[test]
    fn magpie_state_increments_and_handles_partial_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.jsonl");
        let a = "{\"session\":\"s1\",\"in\":10}\n";
        let b = "{\"session\":\"s1\",\"in\":5}\n";
        let first = format!("{a}{b}");
        write(&path, &first);
        let mut state = MagpieUsageState::default();
        state.update(&path, 1, first.len() as u64);
        assert_eq!(state.session("s1").unwrap().tokens, 15);
        assert_eq!(state.session("s1").unwrap().requests, 2);

        let c = "{\"session\":\"s1\",\"in\":7}";
        let with_partial = format!("{first}{c}");
        write(&path, &with_partial);
        state.update(&path, 2, with_partial.len() as u64);
        assert_eq!(
            state.session("s1").unwrap().tokens,
            15,
            "a trailing line without a newline is not committed yet"
        );

        let completed = format!("{with_partial}\n");
        write(&path, &completed);
        state.update(&path, 3, completed.len() as u64);
        assert_eq!(state.session("s1").unwrap().tokens, 22);
        assert_eq!(state.session("s1").unwrap().requests, 3);

        let d = "{\"session\":\"s1\",\"in\":3}\n";
        let grown = format!("{completed}{d}");
        write(&path, &grown);
        state.update(&path, 4, grown.len() as u64);
        assert_eq!(state.session("s1").unwrap().tokens, 25);
        assert_eq!(state.session("s1").unwrap().requests, 4);
    }

    #[test]
    fn magpie_state_resets_on_shrink_and_same_size_rewrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.jsonl");
        let first = "{\"session\":\"old\",\"in\":100}\n";
        write(&path, first);
        let mut state = MagpieUsageState::default();
        state.update(&path, 1, first.len() as u64);
        assert_eq!(state.session("old").unwrap().tokens, 100);

        let shorter = "{\"session\":\"new\",\"in\":4}\n";
        write(&path, shorter);
        state.update(&path, 2, shorter.len() as u64);
        assert!(state.session("old").is_none());
        assert_eq!(state.session("new").unwrap().tokens, 4);

        let same_size = "{\"session\":\"zzz\",\"in\":9}\n";
        assert_eq!(same_size.len(), shorter.len());
        write(&path, same_size);
        state.update(&path, 3, same_size.len() as u64);
        assert!(state.session("new").is_none());
        assert_eq!(state.session("zzz").unwrap().tokens, 9);
    }

    #[test]
    fn magpie_state_buckets_daily_credits_by_local_day() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.jsonl");
        let day1_ts = chrono::DateTime::parse_from_rfc3339("2026-12-19T12:00:00+08:00")
            .unwrap()
            .timestamp();
        let day2_ts = chrono::DateTime::parse_from_rfc3339("2026-12-18T12:00:00+08:00")
            .unwrap()
            .timestamp();
        let day1 = local_day_start_secs(day1_ts).unwrap();
        let day2 = local_day_start_secs(day2_ts).unwrap();
        assert_ne!(day1, day2);
        let content = concat!(
            "{\"session\":\"s1\",\"agent\":\"claude\",\"credits\":0.5,\"t\":\"2026-12-19T12:00:00+08:00\"}\n",
            "{\"session\":\"s1\",\"agent\":\"claude\",\"credits\":0.25,\"t\":\"2026-12-19T13:00:00+08:00\"}\n",
            "{\"agent\":\"omp\",\"credits\":0.75,\"t\":\"2026-12-18T09:00:00+08:00\"}\n",
            "{\"session\":\"s1\",\"credits\":0.1,\"t\":\"garbage\"}\n",
        );
        write(&path, content);
        let mut state = MagpieUsageState::default();
        state.update(&path, 1, content.len() as u64);

        assert!((state.credits_on_day(day1) - 0.75).abs() < 1e-9);
        assert!(
            (state.credits_on_day(day2) - 0.75).abs() < 1e-9,
            "credits on a session-less line still count for the day"
        );
        assert_eq!(state.credits_on_day(0), 0.0);
        let day1_agents = state.credits_on_day_by_agent(day1);
        assert!((day1_agents["claude"] - 0.75).abs() < 1e-9);
        assert_eq!(day1_agents.len(), 1);
        let day2_agents = state.credits_on_day_by_agent(day2);
        assert!((day2_agents["omp"] - 0.75).abs() < 1e-9);
        assert_eq!(day2_agents.len(), 1);
        let s1 = state.session("s1").unwrap();
        assert!(
            (s1.credits - 0.85).abs() < 1e-9,
            "unparseable timestamps still count toward the session"
        );
        assert_eq!(s1.requests, 3);
    }

    #[test]
    fn magpie_state_handles_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.jsonl");
        let mut state = MagpieUsageState::default();
        state.update(&missing, 1, 100);
        assert!(state.session("s1").is_none());
        assert_eq!(state.credits_on_day(0), 0.0);
    }
}
