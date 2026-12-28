//! GitHub official plugin (API v2): open pull requests and issues for the
//! focused repository, rendered in the sidebar's Plugins tab.
//!
//! External binary override: `REX_EXPLORER_GH_BIN` (default `gh`).
//! Plugin data directory override: `REX_EXPLORER_PLUGIN_DATA_DIR`; the host
//! sets it to `<app-data>/plugin-data/github`, and direct runs fall back to
//! the platform app-data directory.
//!
//! Lists, view rendering, and row actions (checkout, close, merge, reopen,
//! comment, request review, labels, assignees, milestone) live here; `gh` and
//! `git` are always invoked as argv (never through a shell) with bounded
//! timeouts.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use rex_explorer_plugin_api::view::{
    MAX_ACTION_CHOICES, MAX_VIEW_BADGES_PER_ROW, MAX_VIEW_STRING_CHARS, MAX_VIEW_TITLE_CHARS,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    CommandResult, MAX_CAPTURE_BYTES, bin_from_env, bounded_tail, run_bounded, run_bounded_capped,
};

pub const GH_BIN_ENV: &str = "REX_EXPLORER_GH_BIN";
pub const PLUGIN_DATA_DIR_ENV: &str = "REX_EXPLORER_PLUGIN_DATA_DIR";
const GIT_BIN_ENV: &str = crate::git::GIT_BIN_ENV;
/// View id declared in `plugins/github/plugin.toml`.
pub const VIEW_ID: &str = "github";
const VIEW_TITLE: &str = "GitHub";
/// Whole `ui.get_view` budget.
const VIEW_DEADLINE: Duration = Duration::from_secs(18);
/// Auth probe budget (within the view deadline).
const AUTH_TIMEOUT: Duration = Duration::from_secs(4);
/// `gh pr checkout`, `gh pr merge`, `gh pr close`, `gh issue close`,
/// `gh pr reopen`, `gh issue reopen`, `gh pr edit`, comment, and review budget.
const ACTION_TIMEOUT: Duration = Duration::from_secs(30);
/// Fresh mergeability query budget before merging.
const MERGE_VIEW_TIMEOUT: Duration = Duration::from_secs(10);
/// Fresh item query budget before a label, assignee, or milestone edit.
const ITEM_VIEW_TIMEOUT: Duration = Duration::from_secs(10);
const GIT_STATUS_TIMEOUT: Duration = Duration::from_secs(5);

const INSTALL_HINT: &str = "Install the GitHub CLI: https://cli.github.com";
const AUTH_HINT: &str = "Run `gh auth login`";
const NO_REPO_HINT: &str = "Open a terminal inside a GitHub repo";
const NOT_GITHUB_HINT: &str = "Not a GitHub repository";

const PR_JSON_FIELDS: &str = "number,title,author,headRefName,baseRefName,isDraft,reviewDecision,statusCheckRollup,labels,updatedAt,url,headRefOid,mergeable,assignees,milestone";
const ISSUE_JSON_FIELDS: &str = "number,title,author,labels,assignees,updatedAt,url,milestone";
const PR_STATUS_JQ: &str =
    "map(.statusCheckRollup = ([.statusCheckRollup[]? | {__typename, status, conclusion, state}]))";
/// List output cap for large repositories (rollups on many PRs).
const LIST_CAPTURE_BYTES: usize = 2 * 1024 * 1024;
/// Repository list cache lifetime (labels, assignees, milestones), matching
/// the default view refresh interval.
const LIST_TTL_SECS: u64 = 120;
/// Whole `ui.get_view` serialized response budget, roughly 198 KB below the
/// host's 1 MiB JSON-RPC line cap.
const VIEW_RESPONSE_BUDGET_BYTES: usize = 850_000;
/// Per-row allowance for fields other than action choices (initial allocation;
/// the post-pass enforces the real serialized length).
const ROW_OVERHEAD_BYTES: usize = 1_000;
/// View-level allowance outside rows and action choices.
const VIEW_OVERHEAD_BYTES: usize = 4_000;
/// Choice ids carry a 64-bit digest (16 lowercase hex chars).
const CHOICE_DIGEST_HEX_CHARS: usize = 16;

/// Per-row byte pool split between the label, assignee, and milestone
/// pickers, derived from the view's serialized response budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChoiceBudget {
    labels: usize,
    assignees: usize,
    milestones: usize,
}

impl ChoiceBudget {
    fn for_rows(rows_planned: usize) -> Self {
        let rows_planned = rows_planned.max(1);
        let per_row = (VIEW_RESPONSE_BUDGET_BYTES - VIEW_OVERHEAD_BYTES)
            .saturating_sub(rows_planned.saturating_mul(ROW_OVERHEAD_BYTES))
            / rows_planned;
        let labels = per_row * 50 / 100;
        let assignees = per_row * 25 / 100;
        let milestones = per_row.saturating_sub(labels).saturating_sub(assignees);
        Self {
            labels,
            assignees,
            milestones,
        }
    }
}

/// Repository picker sources and per-picker choice budgets for row assembly.
#[derive(Clone, Copy)]
struct ChoiceSources<'a> {
    labels: Option<&'a [String]>,
    assignees: Option<&'a [String]>,
    milestones: Option<&'a [MilestoneOption]>,
    budget: ChoiceBudget,
}

fn choice_serialized_cost(choice: &Value) -> usize {
    serde_json::to_string(choice)
        .map(|serialized| serialized.len())
        .unwrap_or(0)
        .saturating_add(1)
}

/// Appends `choice` unless its id repeats an earlier choice in this picker
/// (deterministic collision guard). `budget: None` exempts current-state
/// choices from the byte pool; `MAX_ACTION_CHOICES` always applies.
fn push_picker_choice(
    choices: &mut Vec<Value>,
    seen_ids: &mut Vec<String>,
    choice: Value,
    used: &mut usize,
    budget: Option<usize>,
) -> bool {
    if choices.len() >= MAX_ACTION_CHOICES {
        return false;
    }
    let id = choice
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if seen_ids.iter().any(|seen| seen == &id) {
        return true;
    }
    if let Some(budget) = budget {
        let next = used.saturating_add(choice_serialized_cost(&choice));
        if next > budget {
            return false;
        }
        *used = next;
    }
    seen_ids.push(id);
    choices.push(choice);
    true
}

/// Declared contributions: v2 views only, no palette actions or facts.
pub fn contributions() -> Value {
    json!([])
}

/// A GitHub repository parsed from a git remote URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    pub host: String,
    pub owner: String,
    pub name: String,
}

impl Repo {
    /// `host/owner/repo`, as accepted by `gh --repo`.
    pub fn slug(&self) -> String {
        format!("{}/{}/{}", self.host, self.owner, self.name)
    }

    /// `owner/repo`, shown in confirmations and messages.
    pub fn short(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }
}

fn gh_bin() -> String {
    bin_from_env(GH_BIN_ENV, "gh")
}

fn git_bin() -> String {
    bin_from_env(GIT_BIN_ENV, "git")
}

fn plugin_data_dir() -> PathBuf {
    if let Ok(value) = std::env::var(PLUGIN_DATA_DIR_ENV)
        && !value.trim().is_empty()
    {
        return PathBuf::from(value);
    }
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rex-explorer")
        .join("plugin-data")
        .join("github")
}

fn settings_path() -> PathBuf {
    plugin_data_dir().join("settings.json")
}

/// SHA-256 digest of the input as lowercase hex (cache/settings keys).
fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut data = input.to_vec();
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in data.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (index, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[index] = u32::from_be_bytes(*word);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = String::with_capacity(64);
    for word in state {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

/// Stable hex key for `host/owner/repo`.
pub fn repo_key(repo: &Repo) -> String {
    sha256_hex(repo.slug().as_bytes())
}

fn cache_path(repo: &Repo, mine: bool, closed: bool) -> PathBuf {
    let suffix = match (closed, mine) {
        (false, false) => "all",
        (false, true) => "mine",
        (true, false) => "closed-all",
        (true, true) => "closed-mine",
    };
    plugin_data_dir()
        .join("cache")
        .join(format!("{}-{suffix}.json", repo_key(repo)))
}

fn write_json_atomic(path: &Path, value: &Value) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("data");
    let tmp = path.with_file_name(format!(".{name}.tmp-{}", std::process::id()));
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

fn read_json(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Prs,
    Issues,
    Closed,
}

impl ViewMode {
    fn as_str(self) -> &'static str {
        match self {
            ViewMode::Prs => "prs",
            ViewMode::Issues => "issues",
            ViewMode::Closed => "closed",
        }
    }

    fn label(self) -> &'static str {
        match self {
            ViewMode::Prs => "Pull requests",
            ViewMode::Issues => "Issues",
            ViewMode::Closed => "Closed",
        }
    }

    fn from_str(value: &str) -> Self {
        match value {
            "issues" => ViewMode::Issues,
            "closed" => ViewMode::Closed,
            _ => ViewMode::Prs,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct RepoSettings {
    mode: ViewMode,
    mine: bool,
}

impl Default for RepoSettings {
    fn default() -> Self {
        Self {
            mode: ViewMode::Prs,
            mine: false,
        }
    }
}

fn load_settings(repo: &Repo) -> RepoSettings {
    let Some(value) = read_json(&settings_path()) else {
        return RepoSettings::default();
    };
    let Some(entry) = value.get(repo_key(repo)) else {
        return RepoSettings::default();
    };
    RepoSettings {
        mode: ViewMode::from_str(entry.get("mode").and_then(Value::as_str).unwrap_or("prs")),
        mine: entry.get("mine").and_then(Value::as_bool).unwrap_or(false),
    }
}

struct SettingsLock {
    _file: std::fs::File,
}

impl Drop for SettingsLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            // SAFETY: the fd belongs to the open lock file we own.
            unsafe {
                libc::flock(self._file.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }
}

/// Take an advisory `flock` on a persistent `settings.lock` file. The kernel
/// drops the lock when the holding process dies, so a leftover file from a
/// killed plugin can never block later saves.
fn acquire_settings_lock(path: &Path) -> io::Result<SettingsLock> {
    use std::os::unix::io::AsRawFd;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let lock_path = path.with_file_name("settings.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        // SAFETY: `file` owns the fd for the duration of the call.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(SettingsLock { _file: file });
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if error.kind() != io::ErrorKind::WouldBlock {
            return Err(error);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out waiting for settings lock",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn read_settings_map(path: &Path) -> io::Result<serde_json::Map<String, Value>> {
    match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => Ok(map),
            _ => {
                let corrupt = path.with_file_name("settings.json.corrupt");
                let _ = std::fs::remove_file(&corrupt);
                std::fs::rename(path, &corrupt)?;
                Ok(serde_json::Map::new())
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(serde_json::Map::new()),
        Err(error) => Err(error),
    }
}

fn save_settings_entry(repo: &Repo, settings: RepoSettings) -> io::Result<()> {
    let path = settings_path();
    let _lock = acquire_settings_lock(&path)?;
    let mut map = read_settings_map(&path)?;
    map.insert(
        repo_key(repo),
        json!({ "mode": settings.mode.as_str(), "mine": settings.mine }),
    );
    write_json_atomic(&path, &Value::Object(map))
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CacheRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prs: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issues: Option<Vec<Value>>,
}

fn load_cache(repo: &Repo, mine: bool, closed: bool) -> CacheRecord {
    read_json(&cache_path(repo, mine, closed))
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

fn save_cache(repo: &Repo, mine: bool, closed: bool, record: &CacheRecord) {
    if let Ok(value) = serde_json::to_value(record) {
        let _ = write_json_atomic(&cache_path(repo, mine, closed), &value);
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct LabelsCache {
    #[serde(default)]
    fetched_at: u64,
    #[serde(default)]
    labels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct MilestoneOption {
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct AssigneesCache {
    #[serde(default)]
    fetched_at: u64,
    #[serde(default)]
    assignees: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct MilestonesCache {
    #[serde(default)]
    fetched_at: u64,
    #[serde(default)]
    milestones: Vec<MilestoneOption>,
}

fn labels_cache_path(repo: &Repo) -> PathBuf {
    plugin_data_dir()
        .join("cache")
        .join(format!("{}-labels.json", repo_key(repo)))
}

fn assignees_cache_path(repo: &Repo) -> PathBuf {
    plugin_data_dir()
        .join("cache")
        .join(format!("{}-assignees.json", repo_key(repo)))
}

fn milestones_cache_path(repo: &Repo) -> PathBuf {
    plugin_data_dir()
        .join("cache")
        .join(format!("{}-milestones.json", repo_key(repo)))
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

fn load_labels_cache(repo: &Repo) -> Option<LabelsCache> {
    read_json(&labels_cache_path(repo)).and_then(|value| serde_json::from_value(value).ok())
}

fn save_labels_cache(repo: &Repo, labels: &[String]) {
    let cache = LabelsCache {
        fetched_at: unix_now(),
        labels: labels.to_vec(),
    };
    if let Ok(value) = serde_json::to_value(cache) {
        let _ = write_json_atomic(&labels_cache_path(repo), &value);
    }
}

fn labels_cache_is_fresh(cache: &LabelsCache) -> bool {
    unix_now().saturating_sub(cache.fetched_at) < LIST_TTL_SECS
}

fn load_assignees_cache(repo: &Repo) -> Option<AssigneesCache> {
    read_json(&assignees_cache_path(repo)).and_then(|value| serde_json::from_value(value).ok())
}

fn save_assignees_cache(repo: &Repo, assignees: &[String]) {
    let cache = AssigneesCache {
        fetched_at: unix_now(),
        assignees: assignees.to_vec(),
    };
    if let Ok(value) = serde_json::to_value(cache) {
        let _ = write_json_atomic(&assignees_cache_path(repo), &value);
    }
}

fn assignees_cache_is_fresh(cache: &AssigneesCache) -> bool {
    unix_now().saturating_sub(cache.fetched_at) < LIST_TTL_SECS
}

fn load_milestones_cache(repo: &Repo) -> Option<MilestonesCache> {
    read_json(&milestones_cache_path(repo)).and_then(|value| serde_json::from_value(value).ok())
}

fn save_milestones_cache(repo: &Repo, milestones: &[MilestoneOption]) {
    let cache = MilestonesCache {
        fetched_at: unix_now(),
        milestones: milestones.to_vec(),
    };
    if let Ok(value) = serde_json::to_value(cache) {
        let _ = write_json_atomic(&milestones_cache_path(repo), &value);
    }
}

fn milestones_cache_is_fresh(cache: &MilestonesCache) -> bool {
    unix_now().saturating_sub(cache.fetched_at) < LIST_TTL_SECS
}

fn valid_label_name(name: &str) -> bool {
    let count = name.chars().count();
    if !(1..=100).contains(&count) || name.starts_with('-') {
        return false;
    }
    name.chars()
        .all(|ch| ch != '\0' && !ch.is_control() && !is_format_char(ch))
}

/// GitHub login with an optional `[bot]` suffix: 1..=39 ASCII characters,
/// base alphanumeric or `-`, no leading or trailing `-`, no `--`.
fn valid_assignee_login(login: &str) -> bool {
    let count = login.chars().count();
    if !(1..=39).contains(&count) || !login.is_ascii() {
        return false;
    }
    let base = login.strip_suffix("[bot]").unwrap_or(login).as_bytes();
    if base.is_empty() || base[0] == b'-' || base[base.len() - 1] == b'-' {
        return false;
    }
    let mut previous_hyphen = false;
    for &byte in base {
        if byte == b'-' {
            if previous_hyphen {
                return false;
            }
            previous_hyphen = true;
        } else if byte.is_ascii_alphanumeric() {
            previous_hyphen = false;
        } else {
            return false;
        }
    }
    true
}

/// Milestone title rules: 1..=256 characters, no leading `-`, no NUL,
/// control (`Cc`), or format (`Cf`) characters.
fn valid_milestone_title(title: &str) -> bool {
    let count = title.chars().count();
    if !(1..=256).contains(&count) || title.starts_with('-') {
        return false;
    }
    title
        .chars()
        .all(|ch| ch != '\0' && !ch.is_control() && !is_format_char(ch))
}

/// Unicode `Cf` (format) code points, refused in label names alongside `Cc`.
fn is_format_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

/// 16-hex (64-bit) SHA-256 prefix of a choice value; choice ids are opaque
/// one-shot picker tokens and are never persisted.
fn choice_digest(value: &str) -> String {
    let hash = sha256_hex(value.as_bytes());
    hash[..CHOICE_DIGEST_HEX_CHARS].to_string()
}

fn choice_digest_matches(value: &str, digest: &str) -> bool {
    if digest.len() != CHOICE_DIGEST_HEX_CHARS {
        return false;
    }
    let hash = sha256_hex(value.as_bytes());
    digest.eq_ignore_ascii_case(&hash[..CHOICE_DIGEST_HEX_CHARS])
}

/// Choice ids carry the confirm-implied direction (`a:` add, `r:` remove)
/// plus a 64-bit SHA-256 prefix of the choice value, so every value
/// (including long unicode names) stays inside the host's
/// `[A-Za-z0-9._:-]{1,128}` view-id rule.
fn encode_choice_id(name: &str, on_item: bool) -> String {
    let direction = if on_item { "r:" } else { "a:" };
    format!("{direction}{}", choice_digest(name))
}

fn decode_direction_digest<'a>(id: &'a str, add: &str, remove: &str) -> Option<(bool, &'a str)> {
    let (direction, digest) = id.split_once(':')?;
    let removing = if direction == add {
        false
    } else if direction == remove {
        true
    } else {
        return None;
    };
    if digest.len() != CHOICE_DIGEST_HEX_CHARS
        || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    Some((removing, digest))
}

/// Returns `(confirm_implied_remove, label_hash)`.
fn decode_choice_id(id: &str) -> Option<(bool, &str)> {
    decode_direction_digest(id, "a", "r")
}

/// Milestone choice ids carry `s:` (set) or `c:` (clear) plus a SHA-256 of
/// the title, so long unicode titles stay valid host view ids.
fn encode_milestone_id(title: &str, clearing: bool) -> String {
    let direction = if clearing { "c:" } else { "s:" };
    format!("{direction}{}", choice_digest(title))
}

/// Returns `(confirm_implied_clear, milestone_title_hash)`.
fn decode_milestone_id(id: &str) -> Option<(bool, &str)> {
    decode_direction_digest(id, "s", "c")
}

fn resolve_label_choice<'a>(id: &str, labels: &'a [String]) -> Result<(bool, &'a str), Value> {
    let Some((removing, digest)) = decode_choice_id(id) else {
        return Err(notice_result(
            "Unknown label; reopen the label picker",
            "error",
        ));
    };
    let Some(label) = labels
        .iter()
        .find(|name| valid_label_name(name) && choice_digest_matches(name, digest))
    else {
        return Err(notice_result(
            "That label is not in this repository's label list",
            "error",
        ));
    };
    Ok((removing, label.as_str()))
}

/// Parses an https, ssh, git, or scp-like remote URL into a repo spec.
pub fn parse_remote_url(url: &str) -> Option<Repo> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (host, path) = if let Some(rest) = strip_scheme(trimmed) {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit('@').next().unwrap_or(authority);
        let path = path.split(['?', '#']).next().unwrap_or(path);
        (host, path)
    } else {
        // scp-like: [user@]host:owner/repo(.git)
        let (before, after) = trimmed.split_once(':')?;
        if before.contains('/') || before.is_empty() {
            return None;
        }
        let host = before.rsplit('@').next().unwrap_or(before);
        (host, after)
    };
    let host = host.trim().to_ascii_lowercase();
    if !valid_host(&host) {
        return None;
    }
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.len() < 2 {
        return None;
    }
    let owner = segments[segments.len() - 2];
    let name = segments[segments.len() - 1]
        .strip_suffix(".git")
        .unwrap_or(segments[segments.len() - 1]);
    if !valid_repo_segment(owner) || !valid_repo_segment(name) {
        return None;
    }
    Some(Repo {
        host,
        owner: owner.to_string(),
        name: name.to_string(),
    })
}

/// `[a-z0-9.-]+(:\d+)?`, rejecting `.`, `..`, and leading hyphens.
fn valid_host(host: &str) -> bool {
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host, None),
    };
    if let Some(port) = port
        && (port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return false;
    }
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.starts_with('.')
        || name.ends_with('.')
        || name.starts_with('-')
    {
        return false;
    }
    name.bytes().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
    })
}

/// `[A-Za-z0-9._-]+`, rejecting `.`, `..`, and leading hyphens.
fn valid_repo_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && !segment.starts_with('-')
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn strip_scheme(url: &str) -> Option<&str> {
    for scheme in ["https://", "http://", "ssh://", "git://"] {
        if let Some(rest) = url
            .get(..scheme.len())
            .filter(|prefix| prefix.eq_ignore_ascii_case(scheme))
            .and(url.get(scheme.len()..))
        {
            return Some(rest);
        }
    }
    None
}

fn context_value(params: &Value) -> Option<&Value> {
    if let Some(context) = params.get("context").filter(|value| value.is_object()) {
        return Some(context);
    }
    if let Some(context) = params
        .get("args")
        .and_then(|args| args.get("context"))
        .filter(|value| value.is_object())
    {
        return Some(context);
    }
    if let Some(args) = params.get("args").filter(|value| {
        value.is_object()
            && (value.get("remotes").is_some()
                || value.get("repo_root").is_some()
                || value.get("root_path").is_some())
    }) {
        return Some(args);
    }
    if params.is_object()
        && (params.get("remotes").is_some()
            || params.get("repo_root").is_some()
            || params.get("root_path").is_some())
    {
        return Some(params);
    }
    None
}

fn context_repo_root(context: Option<&Value>) -> Option<String> {
    let context = context?;
    ["repo_root", "root_path"]
        .into_iter()
        .find_map(|key| context.get(key).and_then(Value::as_str))
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn context_cwd(context: Option<&Value>) -> Option<String> {
    context?
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

#[derive(Debug, Clone)]
struct Remote {
    name: String,
    url: String,
}

fn context_remotes(context: Option<&Value>) -> Vec<Remote> {
    let Some(items) = context
        .and_then(|context| context.get("remotes"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let name = item.get("name").and_then(Value::as_str)?;
            let url = item.get("url").and_then(Value::as_str)?;
            Some(Remote {
                name: name.to_string(),
                url: url.to_string(),
            })
        })
        .collect()
}

/// Picks the repo remote: `upstream`, then `origin`, then the first remote.
fn select_remote(remotes: &[Remote]) -> Option<&Remote> {
    remotes
        .iter()
        .find(|remote| remote.name.eq_ignore_ascii_case("upstream"))
        .or_else(|| {
            remotes
                .iter()
                .find(|remote| remote.name.eq_ignore_ascii_case("origin"))
        })
        .or_else(|| remotes.first())
}

fn detect_repo(remotes: &[Remote]) -> Option<Repo> {
    let remote = select_remote(remotes)?;
    parse_remote_url(&remote.url)
}

#[derive(Debug, Clone)]
enum GhError {
    Missing,
    Failed(String),
}

fn redact_url_userinfo(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0usize;
    while let Some(relative) = text[index..].find("://") {
        let auth_start = index + relative + 3;
        let mut auth_end = auth_start;
        while auth_end < bytes.len()
            && !bytes[auth_end].is_ascii_whitespace()
            && !matches!(
                bytes[auth_end],
                b'/' | b'?' | b'#' | b'"' | b'\'' | b'>' | b')'
            )
        {
            auth_end += 1;
        }
        if let Some(at) = text[auth_start..auth_end].find('@') {
            out.push_str(&text[index..auth_start]);
            out.push_str("[redacted]@");
            index = auth_start + at + 1;
        } else {
            out.push_str(&text[index..auth_end]);
            index = auth_end;
        }
    }
    out.push_str(&text[index..]);
    out
}

fn redact_keyword_values(text: &str) -> String {
    const PATTERNS: [&str; 4] = ["authorization:", "x-access-token:", "bearer ", "token "];
    let bytes = text.as_bytes();
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    loop {
        let mut best: Option<(usize, usize)> = None;
        for pattern in PATTERNS {
            let mut search = cursor;
            while let Some(found) = lower[search..].find(pattern) {
                let start = search + found;
                let boundary = !pattern.starts_with("token") && !pattern.starts_with("bearer")
                    || start == 0
                    || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
                if boundary {
                    if best.is_none_or(|(best_start, _)| start < best_start) {
                        best = Some((start, pattern.len()));
                    }
                    break;
                }
                search = start + 1;
                if search >= lower.len() {
                    break;
                }
            }
        }
        let Some((start, pattern_len)) = best else {
            break;
        };
        let mut value_start = start + pattern_len;
        while value_start < bytes.len() && matches!(bytes[value_start], b' ' | b'\t') {
            value_start += 1;
        }
        let mut value_end = value_start;
        loop {
            let token_start = value_end;
            while value_end < bytes.len()
                && !bytes[value_end].is_ascii_whitespace()
                && !matches!(
                    bytes[value_end],
                    b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}'
                )
            {
                value_end += 1;
            }
            if value_end == token_start {
                break;
            }
            let token = &lower[token_start..value_end];
            if matches!(token, "bearer" | "token" | "basic") {
                let mut next = value_end;
                while next < bytes.len() && matches!(bytes[next], b' ' | b'\t') {
                    next += 1;
                }
                if next < bytes.len() && !matches!(bytes[next], b'\n' | b'\r' | b'"' | b'\'') {
                    value_end = next;
                    continue;
                }
            }
            break;
        }
        out.push_str(&text[cursor..value_start]);
        if value_end > value_start {
            out.push_str("[redacted]");
        }
        cursor = value_end.max(value_start);
        if cursor <= start {
            break;
        }
    }
    out.push_str(&text[cursor..]);
    out
}

fn redact_github_tokens(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index..].starts_with(b"github_pat_") {
            let mut end = index + "github_pat_".len();
            let mut consumed = false;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
                consumed = true;
            }
            if consumed {
                out.push_str("[redacted]");
                index = end;
                continue;
            }
        }
        if index + 4 <= bytes.len()
            && bytes[index] == b'g'
            && bytes[index + 1] == b'h'
            && matches!(bytes[index + 2], b'p' | b'o' | b'u' | b's' | b'r')
            && bytes[index + 3] == b'_'
        {
            let mut end = index + 4;
            while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
                end += 1;
            }
            if end > index + 4 {
                out.push_str("[redacted]");
                index = end;
                continue;
            }
        }
        let ch = text[index..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

fn redact_tokens(text: &str) -> String {
    let urls = redact_url_userinfo(text);
    let keywords = redact_keyword_values(&urls);
    redact_github_tokens(&keywords)
}

fn sanitize_error(message: &str) -> String {
    let redacted = redact_tokens(message);
    let collapsed = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    bounded_tail(&collapsed)
}

fn run_gh(
    bin: &str,
    args: &[String],
    dir: Option<&Path>,
    timeout: Duration,
) -> Result<CommandResult, GhError> {
    run_gh_with_cap(bin, args, dir, timeout, MAX_CAPTURE_BYTES)
}

fn run_gh_with_cap(
    bin: &str,
    args: &[String],
    dir: Option<&Path>,
    timeout: Duration,
    capture_bytes: usize,
) -> Result<CommandResult, GhError> {
    match run_bounded_capped(bin, args, dir, &[], timeout, true, capture_bytes) {
        Ok(result) if result.timed_out => Err(GhError::Failed(format!(
            "gh timed out after {}s",
            timeout.as_secs()
        ))),
        Ok(result) if !result.success() => {
            let detail = if result.stderr.trim().is_empty() {
                result.stdout.trim()
            } else {
                result.stderr.trim()
            };
            let detail = sanitize_error(detail);
            if detail.is_empty() {
                Err(GhError::Failed(format!(
                    "gh exited with status {}",
                    result.code()
                )))
            } else {
                Err(GhError::Failed(format!("gh failed: {detail}")))
            }
        }
        Ok(result) => Ok(result),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(GhError::Missing),
        Err(error) => Err(GhError::Failed(sanitize_error(&format!(
            "could not run gh: {error}"
        )))),
    }
}

fn auth_args(host: &str) -> Vec<String> {
    vec![
        "auth".to_string(),
        "status".to_string(),
        format!("--hostname={host}"),
    ]
}

/// `Ok(true)` authenticated, `Ok(false)` not authenticated / host unknown.
fn gh_auth_status(
    bin: &str,
    host: &str,
    dir: Option<&Path>,
    timeout: Duration,
) -> Result<bool, GhError> {
    if timeout.is_zero() {
        return Err(GhError::Failed("gh auth status timed out after 0s".into()));
    }
    match run_bounded(bin, &auth_args(host), dir, &[], timeout, true) {
        Ok(result) if result.timed_out => Err(GhError::Failed(format!(
            "gh auth status timed out after {}s",
            timeout.as_secs()
        ))),
        Ok(result) => Ok(result.success()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(GhError::Missing),
        Err(error) => Err(GhError::Failed(sanitize_error(&format!(
            "could not run gh: {error}"
        )))),
    }
}

fn fetch_labels(
    bin: &str,
    repo: &Repo,
    repo_root: Option<&Path>,
    timeout: Duration,
) -> Result<Vec<String>, GhError> {
    if timeout.is_zero() {
        return Err(GhError::Failed("gh timed out after 0s".into()));
    }
    let args: Vec<String> = [
        "label".to_string(),
        "list".to_string(),
        "--limit".to_string(),
        "200".to_string(),
        "--json".to_string(),
        "name".to_string(),
        format!("--repo={}", repo.slug()),
    ]
    .into_iter()
    .collect();
    let result = run_gh_with_cap(bin, &args, repo_root, timeout, LIST_CAPTURE_BYTES)?;
    if result.stdout.trim().is_empty() {
        return Ok(Vec::new());
    }
    let raw: Vec<Value> = serde_json::from_str(&result.stdout).map_err(|error| {
        GhError::Failed(format!("gh label list returned invalid JSON: {error}"))
    })?;
    let mut names: Vec<String> = Vec::new();
    for item in raw {
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        if valid_label_name(name) && !names.iter().any(|existing| existing == name) {
            names.push(name.to_string());
        }
    }
    Ok(names)
}

fn load_or_fetch_labels(
    repo: &Repo,
    repo_root: Option<&Path>,
    timeout: Duration,
) -> Result<Vec<String>, GhError> {
    if let Some(cache) = load_labels_cache(repo)
        && labels_cache_is_fresh(&cache)
    {
        return Ok(cache.labels);
    }
    let labels = fetch_labels(&gh_bin(), repo, repo_root, timeout)?;
    save_labels_cache(repo, &labels);
    Ok(labels)
}

fn fetch_assignees(
    bin: &str,
    repo: &Repo,
    repo_root: Option<&Path>,
    timeout: Duration,
) -> Result<Vec<String>, GhError> {
    if timeout.is_zero() {
        return Err(GhError::Failed("gh timed out after 0s".into()));
    }
    let endpoint = format!("repos/{}/{}/assignees?per_page=100", repo.owner, repo.name);
    let args: Vec<String> = [
        "api".to_string(),
        format!("--hostname={}", repo.host),
        endpoint.clone(),
    ]
    .into_iter()
    .collect();
    let result = run_gh_with_cap(bin, &args, repo_root, timeout, LIST_CAPTURE_BYTES)?;
    if result.stdout.trim().is_empty() {
        return Ok(Vec::new());
    }
    let raw: Vec<Value> = serde_json::from_str(&result.stdout).map_err(|error| {
        GhError::Failed(format!("gh api {endpoint} returned invalid JSON: {error}"))
    })?;
    let mut assignees: Vec<String> = Vec::new();
    for item in raw {
        let Some(login) = item
            .get("login")
            .and_then(Value::as_str)
            .or_else(|| item.as_str())
        else {
            continue;
        };
        if !valid_assignee_login(login)
            || assignees
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(login))
        {
            continue;
        }
        assignees.push(login.to_string());
    }
    Ok(assignees)
}

fn load_or_fetch_assignees(
    repo: &Repo,
    repo_root: Option<&Path>,
    timeout: Duration,
) -> Result<Vec<String>, GhError> {
    if let Some(cache) = load_assignees_cache(repo)
        && assignees_cache_is_fresh(&cache)
    {
        return Ok(cache.assignees);
    }
    let assignees = fetch_assignees(&gh_bin(), repo, repo_root, timeout)?;
    save_assignees_cache(repo, &assignees);
    Ok(assignees)
}

fn fetch_milestones(
    bin: &str,
    repo: &Repo,
    repo_root: Option<&Path>,
    timeout: Duration,
) -> Result<Vec<MilestoneOption>, GhError> {
    if timeout.is_zero() {
        return Err(GhError::Failed("gh timed out after 0s".into()));
    }
    let endpoint = format!(
        "repos/{}/{}/milestones?state=all&per_page=100",
        repo.owner, repo.name
    );
    let args: Vec<String> = [
        "api".to_string(),
        format!("--hostname={}", repo.host),
        endpoint.clone(),
    ]
    .into_iter()
    .collect();
    let result = run_gh_with_cap(bin, &args, repo_root, timeout, LIST_CAPTURE_BYTES)?;
    if result.stdout.trim().is_empty() {
        return Ok(Vec::new());
    }
    let raw: Vec<Value> = serde_json::from_str(&result.stdout).map_err(|error| {
        GhError::Failed(format!("gh api {endpoint} returned invalid JSON: {error}"))
    })?;
    let mut milestones: Vec<MilestoneOption> = Vec::new();
    for item in raw {
        let Some(title) = item.get("title").and_then(Value::as_str) else {
            continue;
        };
        let Some(state) = item.get("state").and_then(Value::as_str) else {
            continue;
        };
        if !valid_milestone_title(title) || !matches!(state, "open" | "closed") {
            continue;
        }
        milestones.push(MilestoneOption {
            title: title.to_string(),
            state: state.to_string(),
        });
    }
    Ok(milestones)
}

fn load_or_fetch_milestones(
    repo: &Repo,
    repo_root: Option<&Path>,
    timeout: Duration,
) -> Result<Vec<MilestoneOption>, GhError> {
    if let Some(cache) = load_milestones_cache(repo)
        && milestones_cache_is_fresh(&cache)
    {
        return Ok(cache.milestones);
    }
    let milestones = fetch_milestones(&gh_bin(), repo, repo_root, timeout)?;
    save_milestones_cache(repo, &milestones);
    Ok(milestones)
}

fn list_args(kind: &str, repo: &Repo, mine: bool, closed: bool) -> Vec<String> {
    let mut args = vec![
        kind.to_string(),
        "list".to_string(),
        "--state".to_string(),
        if closed { "closed" } else { "open" }.to_string(),
        "--limit".to_string(),
        "50".to_string(),
        "--json".to_string(),
        if kind == "pr" {
            PR_JSON_FIELDS.to_string()
        } else {
            ISSUE_JSON_FIELDS.to_string()
        },
        format!("--repo={}", repo.slug()),
    ];
    if kind == "pr" {
        args.push("--jq".to_string());
        args.push(PR_STATUS_JQ.to_string());
    }
    if mine {
        args.push(
            if kind == "pr" {
                "--author"
            } else {
                "--assignee"
            }
            .to_string(),
        );
        args.push("@me".to_string());
    }
    args
}

fn fetch_list(
    bin: &str,
    kind: &str,
    repo: &Repo,
    repo_root: Option<&Path>,
    mine: bool,
    closed: bool,
    timeout: Duration,
) -> Result<Vec<Value>, GhError> {
    if timeout.is_zero() {
        return Err(GhError::Failed("gh timed out after 0s".into()));
    }
    let args = list_args(kind, repo, mine, closed);
    let result = run_gh_with_cap(bin, &args, repo_root, timeout, LIST_CAPTURE_BYTES)?;
    if result.stdout.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str::<Vec<Value>>(&result.stdout)
        .map_err(|error| GhError::Failed(format!("gh {kind} list returned invalid JSON: {error}")))
}

fn fetch_lists(
    bin: &str,
    repo: &Repo,
    repo_root: Option<&Path>,
    mine: bool,
    closed: bool,
    timeout: Duration,
) -> (Result<Vec<Value>, GhError>, Result<Vec<Value>, GhError>) {
    std::thread::scope(|scope| {
        let pr_bin = bin.to_string();
        let pr_repo = repo.clone();
        let pr_root = repo_root.map(Path::to_path_buf);
        let pr_handle = scope.spawn(move || {
            fetch_list(
                &pr_bin,
                "pr",
                &pr_repo,
                pr_root.as_deref(),
                mine,
                closed,
                timeout,
            )
        });
        let issue_bin = bin.to_string();
        let issue_repo = repo.clone();
        let issue_root = repo_root.map(Path::to_path_buf);
        let issue_handle = scope.spawn(move || {
            fetch_list(
                &issue_bin,
                "issue",
                &issue_repo,
                issue_root.as_deref(),
                mine,
                closed,
                timeout,
            )
        });
        let prs = pr_handle
            .join()
            .unwrap_or_else(|_| Err(GhError::Failed("gh pr list worker panicked".to_string())));
        let issues = issue_handle
            .join()
            .unwrap_or_else(|_| Err(GhError::Failed("gh issue list worker panicked".to_string())));
        (prs, issues)
    })
}

fn standard_toolbar(mode: ViewMode, include_open: bool) -> Vec<Value> {
    let mut toolbar = vec![
        json!({
            "id": "mode",
            "label": mode.label(),
            "key": "v",
            "choices": [
                { "id": "prs", "label": "Pull requests" },
                { "id": "issues", "label": "Issues" },
                { "id": "closed", "label": "Closed" }
            ]
        }),
        json!({
            "id": "mine",
            "label": "Mine",
            "key": "M"
        }),
        json!({
            "id": "refresh",
            "label": "Refresh",
            "key": "R"
        }),
    ];
    if include_open {
        toolbar.push(json!({
            "id": "open_install",
            "label": "Open"
        }));
    }
    toolbar
}

fn base_view(
    view_id: &str,
    mode: ViewMode,
    include_open: bool,
    groups: Vec<Value>,
    empty_text: Option<&str>,
    error_text: Option<&str>,
    repo: Option<&Repo>,
) -> Value {
    let title = match repo {
        Some(repo) if repo.host == "github.com" => format!("{VIEW_TITLE} · {}", repo.short()),
        _ => VIEW_TITLE.to_string(),
    };
    let mut view = json!({
        "id": view_id,
        "title": title,
        "toolbar": standard_toolbar(mode, include_open),
        "groups": groups,
    });
    if let Some(text) = empty_text {
        view["empty_text"] = json!(text);
    }
    if let Some(text) = error_text {
        view["error_text"] = json!(redact_tokens(text));
    }
    view
}

fn empty_hint(view_id: &str, message: &str, repo: Option<&Repo>) -> Value {
    base_view(
        view_id,
        ViewMode::Prs,
        message == INSTALL_HINT,
        Vec::new(),
        Some(message),
        None,
        repo,
    )
}

fn author_login(item: &Value) -> String {
    item.get("author")
        .and_then(|author| author.get("login"))
        .and_then(Value::as_str)
        .filter(|login| !login.is_empty())
        .unwrap_or("ghost")
        .to_string()
}

fn labels(item: &Value) -> Vec<String> {
    item.get("labels")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|label| {
                    label
                        .get("name")
                        .and_then(Value::as_str)
                        .or_else(|| label.as_str())
                        .map(str::to_string)
                })
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn assignee_logins(item: &Value) -> Vec<String> {
    let Some(items) = item.get("assignees").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut logins: Vec<String> = Vec::new();
    for entry in items {
        let Some(login) = entry
            .get("login")
            .and_then(Value::as_str)
            .or_else(|| entry.as_str())
        else {
            continue;
        };
        if !valid_assignee_login(login)
            || logins
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(login))
        {
            continue;
        }
        logins.push(login.to_string());
    }
    logins
}

fn item_milestone(item: &Value) -> Option<String> {
    item.get("milestone")
        .filter(|milestone| !milestone.is_null())
        .and_then(|milestone| milestone.get("title"))
        .and_then(Value::as_str)
        .filter(|title| !title.is_empty())
        .map(str::to_string)
}

fn milestone_badge(milestone: Option<&str>) -> Option<Value> {
    milestone.map(|title| json!({ "text": format!("milestone: {title}"), "tone": "accent" }))
}

fn assignee_badges(assignees: &[String]) -> Vec<Value> {
    let mut badges: Vec<Value> = assignees
        .iter()
        .take(3)
        .map(|login| json!({ "text": format!("@{login}"), "tone": "accent" }))
        .collect();
    if assignees.len() > 3 {
        badges.push(json!({
            "text": format!("+{}", assignees.len() - 3),
            "tone": "accent"
        }));
    }
    badges
}

fn label_badges(labels: &[String], budget: usize) -> Vec<Value> {
    if budget == 0 {
        return Vec::new();
    }
    let names = 3.min(budget.saturating_sub(1));
    let mut badges: Vec<Value> = labels
        .iter()
        .take(names)
        .map(|name| json!({ "text": name, "tone": "muted" }))
        .collect();
    if labels.len() > names {
        badges.push(json!({
            "text": format!("+{}", labels.len() - names),
            "tone": "muted"
        }));
    }
    badges
}

/// `(text, tone)` for the PR's combined check rollup, or `None` when there
/// are no checks (empty/absent array).
fn status_check_badge(rollup: &Value) -> Option<(&'static str, &'static str)> {
    let items = rollup.as_array()?;
    if items.is_empty() {
        return None;
    }
    let mut any_failed = false;
    let mut any_pending = false;
    let mut any_success = false;
    let mut recognized = false;
    for item in items {
        let conclusion = item
            .get("conclusion")
            .and_then(Value::as_str)
            .map(str::to_ascii_uppercase);
        let status = item
            .get("status")
            .and_then(Value::as_str)
            .map(str::to_ascii_uppercase);
        let state = item
            .get("state")
            .and_then(Value::as_str)
            .map(str::to_ascii_uppercase);
        if matches!(
            status.as_deref(),
            Some("IN_PROGRESS" | "QUEUED" | "PENDING" | "WAITING" | "REQUESTED")
        ) {
            any_pending = true;
            recognized = true;
        }
        if let Some(conclusion) = conclusion {
            match conclusion.as_str() {
                "FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE"
                | "ERROR" => {
                    any_failed = true;
                    recognized = true;
                }
                "SUCCESS" | "NEUTRAL" | "SKIPPED" => {
                    any_success = true;
                    recognized = true;
                }
                "STALE" | "" => {
                    any_pending = true;
                    recognized = true;
                }
                _ => {}
            }
        } else if let Some(state) = state {
            match state.as_str() {
                "SUCCESS" => {
                    any_success = true;
                    recognized = true;
                }
                "PENDING" | "EXPECTED" => {
                    any_pending = true;
                    recognized = true;
                }
                "FAILURE" | "ERROR" => {
                    any_failed = true;
                    recognized = true;
                }
                _ => {}
            }
        } else if matches!(status.as_deref(), Some("COMPLETED")) {
            any_pending = true;
            recognized = true;
        }
    }
    if !recognized {
        return None;
    }
    if any_failed {
        Some(("Checks failed", "error"))
    } else if any_pending {
        Some(("Checks pending", "warn"))
    } else if any_success {
        Some(("Checks passed", "ok"))
    } else {
        None
    }
}

fn age_label(updated_at: &str, now: DateTime<Utc>) -> String {
    let Some(parsed) = DateTime::parse_from_rfc3339(updated_at)
        .ok()
        .map(|value| value.with_timezone(&Utc))
    else {
        return String::new();
    };
    let secs = now.signed_duration_since(parsed).num_seconds().max(0);
    if secs < 60 {
        "now".to_string()
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

fn open_action() -> Value {
    json!({ "id": "open", "label": "Open in browser", "key": "o" })
}

fn checkout_action(number: u64, head: &str, repo: &Repo) -> Value {
    let title = format!("Check out PR #{number} (`{head}`) in {}?", repo.short());
    json!({
        "id": "checkout",
        "label": "Checkout",
        "key": "c",
        "confirm": {
            "title": title,
            "detail": "Switches the work tree to the pull request's branch.",
            "danger": false
        }
    })
}

fn close_pr_action(number: u64, title: &str) -> Value {
    json!({
        "id": "close",
        "label": "Close",
        "key": "x",
        "confirm": {
            "title": format!("Close PR #{number} {title}?"),
            "detail": "The PR stays in the repository's closed list.",
            "danger": false
        }
    })
}

fn merge_pr_action(number: u64, title: &str, base: &str, repo: &Repo) -> Value {
    json!({
        "id": "merge",
        "label": "Merge",
        "key": "g",
        "confirm": {
            "title": format!("Merge PR #{number} `{title}` into `{base}`?"),
            "detail": format!(
                "Runs `gh pr merge --merge` on `{}`. This changes the remote.",
                repo.short()
            ),
            "danger": true
        }
    })
}

fn close_issue_action(number: u64, title: &str) -> Value {
    json!({
        "id": "close",
        "label": "Close issue",
        "key": "x",
        "confirm": {
            "title": format!("Close issue #{number} {title}?"),
            "detail": "The issue stays in the repository's closed list.",
            "danger": false
        }
    })
}

fn comment_action(kind: &str, number: u64) -> Value {
    let label = row_label(kind, number);
    json!({
        "id": "comment",
        "label": "Comment",
        "key": "C",
        "input": { "prompt": format!("Comment on {label}") },
        "confirm": {
            "title": format!("Post comment on {label}?"),
            "detail": "Posts the comment body to GitHub.",
            "danger": false
        }
    })
}

fn reopen_action(kind: &str, number: u64, title: &str) -> Value {
    let (confirm_title, detail) = match kind {
        "pr" => (
            format!("Reopen PR #{number} {title}?"),
            "The PR returns to the repository's open list.",
        ),
        _ => (
            format!("Reopen issue #{number} {title}?"),
            "The issue returns to the repository's open list.",
        ),
    };
    json!({
        "id": "reopen",
        "label": "Reopen",
        "key": "u",
        "confirm": {
            "title": confirm_title,
            "detail": detail,
            "danger": false
        }
    })
}

fn request_review_action(number: u64, title: &str) -> Value {
    json!({
        "id": "review",
        "label": "Request review",
        "key": "a",
        "input": { "prompt": format!("Reviewer login for PR #{number}") },
        "confirm": {
            "title": format!("Request review on PR #{number} {title}?"),
            "detail": "Adds the reviewer on GitHub.",
            "danger": false
        }
    })
}

fn truncate_view_string(text: &str) -> String {
    if text.chars().count() <= MAX_VIEW_STRING_CHARS {
        text.to_string()
    } else {
        text.chars().take(MAX_VIEW_STRING_CHARS).collect()
    }
}

fn truncate_json_string(value: &mut Value, max: usize) {
    let Some(text) = value.as_str() else {
        return;
    };
    if text.chars().count() > max {
        let truncated: String = text.chars().take(max).collect();
        *value = json!(truncated);
    }
}

fn truncate_field(object: &mut Value, key: &str, max: usize) {
    if let Some(field) = object.get_mut(key) {
        truncate_json_string(field, max);
    }
}

fn truncate_confirm(confirm: &mut Value) {
    truncate_field(confirm, "title", MAX_VIEW_TITLE_CHARS);
    truncate_field(confirm, "detail", MAX_VIEW_STRING_CHARS);
}

fn sanitize_action_strings(action: &mut Value) {
    truncate_field(action, "label", MAX_VIEW_STRING_CHARS);
    truncate_field(action, "key", MAX_VIEW_STRING_CHARS);
    if let Some(confirm) = action.get_mut("confirm") {
        truncate_confirm(confirm);
    }
    if let Some(input) = action.get_mut("input") {
        truncate_field(input, "prompt", MAX_VIEW_STRING_CHARS);
        truncate_field(input, "default", MAX_VIEW_STRING_CHARS);
    }
    if let Some(choices) = action.get_mut("choices").and_then(Value::as_array_mut) {
        for choice in choices {
            truncate_field(choice, "label", MAX_VIEW_STRING_CHARS);
            truncate_field(choice, "subtitle", MAX_VIEW_STRING_CHARS);
            if let Some(confirm) = choice.get_mut("confirm") {
                truncate_confirm(confirm);
            }
        }
    }
}

/// Mirrors the host's `View::apply_limits` truncation on the assembled view
/// before budgeting so non-choice strings cannot blow the response cap.
fn sanitize_view_strings(mut view: Value) -> Value {
    truncate_field(&mut view, "title", MAX_VIEW_TITLE_CHARS);
    truncate_field(&mut view, "empty_text", MAX_VIEW_STRING_CHARS);
    truncate_field(&mut view, "error_text", MAX_VIEW_STRING_CHARS);
    if let Some(toolbar) = view.get_mut("toolbar").and_then(Value::as_array_mut) {
        for action in toolbar {
            sanitize_action_strings(action);
        }
    }
    if let Some(groups) = view.get_mut("groups").and_then(Value::as_array_mut) {
        for group in groups {
            truncate_field(group, "title", MAX_VIEW_TITLE_CHARS);
            let Some(rows) = group.get_mut("rows").and_then(Value::as_array_mut) else {
                continue;
            };
            for row in rows {
                truncate_field(row, "title", MAX_VIEW_TITLE_CHARS);
                truncate_field(row, "subtitle", MAX_VIEW_STRING_CHARS);
                if let Some(badges) = row.get_mut("badges").and_then(Value::as_array_mut) {
                    badges.truncate(MAX_VIEW_BADGES_PER_ROW);
                    for badge in badges {
                        truncate_field(badge, "text", MAX_VIEW_STRING_CHARS);
                    }
                }
                if let Some(actions) = row.get_mut("actions").and_then(Value::as_array_mut) {
                    for action in actions {
                        sanitize_action_strings(action);
                    }
                }
            }
        }
    }
    view
}

fn truncate_badge_texts(badges: &mut [Value]) {
    for badge in badges {
        if let Some(text) = badge.get("text").and_then(Value::as_str)
            && text.chars().count() > MAX_VIEW_STRING_CHARS
        {
            let truncated: String = text.chars().take(MAX_VIEW_STRING_CHARS).collect();
            badge["text"] = json!(truncated);
        }
    }
}

fn pr_row(
    pr: &Value,
    repo: &Repo,
    now: DateTime<Utc>,
    closed: bool,
    sources: ChoiceSources<'_>,
) -> Option<(Value, String, String)> {
    let number = pr.get("number").and_then(Value::as_u64)?;
    let title = pr.get("title").and_then(Value::as_str).unwrap_or("");
    let head = pr.get("headRefName").and_then(Value::as_str).unwrap_or("");
    let base = pr.get("baseRefName").and_then(Value::as_str).unwrap_or("");
    let updated = pr.get("updatedAt").and_then(Value::as_str).unwrap_or("");
    let age = age_label(updated, now);
    let mut subtitle_parts = vec![author_login(pr)];
    if !head.is_empty() || !base.is_empty() {
        subtitle_parts.push(format!("{head} → {base}"));
    }
    if !age.is_empty() {
        subtitle_parts.push(age);
    }

    let mut badges: Vec<Value> = Vec::new();
    let is_draft = pr.get("isDraft").and_then(Value::as_bool).unwrap_or(false);
    if is_draft {
        badges.push(json!({ "text": "Draft", "tone": "muted" }));
    }
    match pr.get("reviewDecision").and_then(Value::as_str) {
        Some("APPROVED") => badges.push(json!({ "text": "Approved", "tone": "ok" })),
        Some("CHANGES_REQUESTED") => {
            badges.push(json!({ "text": "Changes requested", "tone": "warn" }))
        }
        _ => {}
    }
    if let Some(badge) = pr.get("statusCheckRollup").and_then(status_check_badge) {
        badges.push(json!({ "text": badge.0, "tone": badge.1 }));
    }
    if pr.get("mergeable").and_then(Value::as_str) == Some("CONFLICTING") {
        badges.push(json!({ "text": "Conflicts", "tone": "error" }));
    }
    let item_milestone = item_milestone(pr);
    let item_assignees = assignee_logins(pr);
    if let Some(badge) = milestone_badge(item_milestone.as_deref()) {
        badges.push(badge);
    }
    badges.extend(assignee_badges(&item_assignees));
    let item_labels = labels(pr);
    let label_budget = MAX_VIEW_BADGES_PER_ROW.saturating_sub(badges.len());
    badges.extend(label_badges(&item_labels, label_budget));
    truncate_badge_texts(&mut badges);
    let subtitle = truncate_view_string(&subtitle_parts.join(" · "));

    let updated_at = updated.to_string();
    let mut actions = if closed {
        vec![
            open_action(),
            comment_action("pr", number),
            reopen_action("pr", number, title),
        ]
    } else {
        vec![
            open_action(),
            checkout_action(number, head, repo),
            comment_action("pr", number),
            close_pr_action(number, title),
            merge_pr_action(number, title, base, repo),
            request_review_action(number, title),
        ]
    };
    actions.push(labels_action(
        "pr",
        number,
        &item_labels,
        sources.labels,
        sources.budget.labels,
    ));
    actions.push(assignees_action(
        "pr",
        number,
        &item_assignees,
        sources.assignees,
        sources.budget.assignees,
    ));
    actions.push(milestone_action(
        "pr",
        number,
        item_milestone.as_deref(),
        sources.milestones,
        sources.budget.milestones,
    ));
    let row = json!({
        "id": format!("pr-{number}"),
        "title": format!("#{number} {title}"),
        "subtitle": subtitle,
        "badges": badges,
        "actions": actions
    });
    let group = if closed {
        "closed"
    } else if is_draft {
        "draft"
    } else {
        match pr.get("reviewDecision").and_then(Value::as_str) {
            Some("CHANGES_REQUESTED") => "changes-requested",
            Some("APPROVED") => "approved",
            _ => "needs-review",
        }
    };
    Some((row, group.to_string(), updated_at))
}

fn issue_row(
    issue: &Value,
    now: DateTime<Utc>,
    closed: bool,
    sources: ChoiceSources<'_>,
) -> Option<(Value, String)> {
    let number = issue.get("number").and_then(Value::as_u64)?;
    let title = issue.get("title").and_then(Value::as_str).unwrap_or("");
    let updated = issue.get("updatedAt").and_then(Value::as_str).unwrap_or("");
    let age = age_label(updated, now);
    let mut subtitle_parts = vec![author_login(issue)];
    if !age.is_empty() {
        subtitle_parts.push(age);
    }
    let item_milestone = item_milestone(issue);
    let item_assignees = assignee_logins(issue);
    let mut badges: Vec<Value> = Vec::new();
    if let Some(badge) = milestone_badge(item_milestone.as_deref()) {
        badges.push(badge);
    }
    badges.extend(assignee_badges(&item_assignees));
    let item_labels = labels(issue);
    let label_budget = MAX_VIEW_BADGES_PER_ROW.saturating_sub(badges.len());
    badges.extend(label_badges(&item_labels, label_budget));
    truncate_badge_texts(&mut badges);
    let subtitle = truncate_view_string(&subtitle_parts.join(" · "));
    let mut actions = if closed {
        vec![
            open_action(),
            comment_action("issue", number),
            reopen_action("issue", number, title),
        ]
    } else {
        vec![
            open_action(),
            comment_action("issue", number),
            close_issue_action(number, title),
        ]
    };
    actions.push(labels_action(
        "issue",
        number,
        &item_labels,
        sources.labels,
        sources.budget.labels,
    ));
    actions.push(assignees_action(
        "issue",
        number,
        &item_assignees,
        sources.assignees,
        sources.budget.assignees,
    ));
    actions.push(milestone_action(
        "issue",
        number,
        item_milestone.as_deref(),
        sources.milestones,
        sources.budget.milestones,
    ));
    let row = json!({
        "id": format!("issue-{number}"),
        "title": format!("#{number} {title}"),
        "subtitle": subtitle,
        "badges": badges,
        "actions": actions
    });
    Some((row, updated.to_string()))
}

fn pr_groups(
    prs: &[Value],
    repo: &Repo,
    now: DateTime<Utc>,
    sources: ChoiceSources<'_>,
) -> Vec<Value> {
    let mut buckets: HashMap<&'static str, Vec<(String, Value)>> = HashMap::new();
    for pr in prs {
        if let Some((row, group, updated_at)) = pr_row(pr, repo, now, false, sources) {
            let entry = match group.as_str() {
                "changes-requested" => buckets.entry("changes-requested").or_default(),
                "approved" => buckets.entry("approved").or_default(),
                "draft" => buckets.entry("draft").or_default(),
                _ => buckets.entry("needs-review").or_default(),
            };
            entry.push((updated_at, row));
        }
    }
    let group_specs = [
        ("needs-review", "Needs review"),
        ("changes-requested", "Changes requested"),
        ("approved", "Approved"),
        ("draft", "Draft"),
    ];
    let mut groups = Vec::new();
    for (id, title) in group_specs {
        let Some(mut rows) = buckets.remove(id) else {
            continue;
        };
        rows.sort_by(|a, b| b.0.cmp(&a.0));
        let rows: Vec<Value> = rows.into_iter().map(|(_, row)| row).collect();
        groups.push(json!({ "id": id, "title": title, "rows": rows }));
    }
    groups
}

fn issue_groups(
    issues: &[Value],
    now: DateTime<Utc>,
    closed: bool,
    sources: ChoiceSources<'_>,
) -> Vec<Value> {
    let mut rows: Vec<(String, Value)> = issues
        .iter()
        .filter_map(|issue| {
            issue_row(issue, now, closed, sources).map(|(row, updated)| (updated, row))
        })
        .collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0));
    if rows.is_empty() {
        return Vec::new();
    }
    let rows: Vec<Value> = rows.into_iter().map(|(_, row)| row).collect();
    let (id, title) = if closed {
        ("closed-issues", "Closed issues")
    } else {
        ("open", "Open")
    };
    vec![json!({ "id": id, "title": title, "rows": rows })]
}

fn closed_groups(
    prs: &[Value],
    issues: &[Value],
    repo: &Repo,
    now: DateTime<Utc>,
    sources: ChoiceSources<'_>,
) -> Vec<Value> {
    let mut groups = Vec::new();
    let mut pr_rows: Vec<(String, Value)> = prs
        .iter()
        .filter_map(|pr| {
            pr_row(pr, repo, now, true, sources).map(|(row, _, updated)| (updated, row))
        })
        .collect();
    pr_rows.sort_by(|a, b| b.0.cmp(&a.0));
    if !pr_rows.is_empty() {
        let rows: Vec<Value> = pr_rows.into_iter().map(|(_, row)| row).collect();
        groups.push(json!({
            "id": "closed-prs",
            "title": "Closed pull requests",
            "rows": rows
        }));
    }
    groups.extend(issue_groups(issues, now, true, sources));
    groups
}

/// `ui.get_view` for the `github` view.
pub fn view(view_id: &str, params: &Value) -> Result<Value, (i64, String)> {
    view_before(view_id, params, Instant::now() + VIEW_DEADLINE)
}

fn view_serialized_len(view: &Value) -> usize {
    serde_json::to_string(view)
        .map(|serialized| serialized.len())
        .unwrap_or(usize::MAX)
}

fn row_positions(view: &Value) -> Vec<(usize, usize)> {
    let mut positions = Vec::new();
    if let Some(groups) = view.get("groups").and_then(Value::as_array) {
        for (group_index, group) in groups.iter().enumerate() {
            if let Some(rows) = group.get("rows").and_then(Value::as_array) {
                for row_index in 0..rows.len() {
                    positions.push((group_index, row_index));
                }
            }
        }
    }
    positions
}

/// Drops one trailing choice from `picker_id` on `row`, subtracting its
/// serialized cost from the running length estimate.
fn drop_trailing_choice(
    row: &mut Value,
    picker_id: &str,
    require_non_current: bool,
    estimate: &mut usize,
) -> bool {
    let Some(actions) = row.get_mut("actions").and_then(Value::as_array_mut) else {
        return false;
    };
    let Some(action) = actions
        .iter_mut()
        .find(|action| action.get("id").and_then(Value::as_str) == Some(picker_id))
    else {
        return false;
    };
    let Some(choices) = action.get_mut("choices").and_then(Value::as_array_mut) else {
        return false;
    };
    let index = if require_non_current {
        choices
            .iter()
            .rposition(|choice| choice.get("subtitle").and_then(Value::as_str) != Some("current"))
    } else if choices.is_empty() {
        None
    } else {
        Some(choices.len() - 1)
    };
    let Some(index) = index else {
        return false;
    };
    let only_choice = choices.len() == 1;
    let serialized_len = serde_json::to_string(&choices[index])
        .map(|serialized| serialized.len())
        .unwrap_or(0);
    let removed = choices.remove(index);
    let cost = if only_choice {
        // Pruning the empty array also removes `,"choices":[]`.
        serialized_len.saturating_add(13)
    } else {
        choice_serialized_cost(&removed)
    };
    *estimate = estimate.saturating_sub(cost);
    true
}

fn drop_round_robin_choices(
    view: &mut Value,
    positions: &[(usize, usize)],
    require_non_current: bool,
    estimate: &mut usize,
) -> bool {
    let mut any = false;
    loop {
        if *estimate <= VIEW_RESPONSE_BUDGET_BYTES {
            return any;
        }
        let mut round_dropped = false;
        for &(group_index, row_index) in positions.iter().rev() {
            for picker in ["milestone", "assignees", "labels"] {
                if *estimate <= VIEW_RESPONSE_BUDGET_BYTES {
                    return any;
                }
                let row = &mut view["groups"][group_index]["rows"][row_index];
                if drop_trailing_choice(row, picker, require_non_current, estimate) {
                    round_dropped = true;
                    any = true;
                }
            }
        }
        if !round_dropped {
            return any;
        }
    }
}

fn prune_empty_choices(view: &mut Value) {
    let Some(groups) = view.get_mut("groups").and_then(Value::as_array_mut) else {
        return;
    };
    for group in groups {
        let Some(rows) = group.get_mut("rows").and_then(Value::as_array_mut) else {
            continue;
        };
        for row in rows {
            let Some(actions) = row.get_mut("actions").and_then(Value::as_array_mut) else {
                continue;
            };
            for action in actions {
                let empty = action
                    .get("choices")
                    .and_then(Value::as_array)
                    .is_some_and(|choices| choices.is_empty());
                if empty && let Some(object) = action.as_object_mut() {
                    object.remove("choices");
                }
            }
        }
    }
}

/// Estimate-based pool allocation is only an initial guess; this post-pass
/// enforces the real serialized response budget.
fn enforce_view_budget(mut view: Value) -> Value {
    prune_empty_choices(&mut view);
    let mut len = view_serialized_len(&view);
    while len > VIEW_RESPONSE_BUDGET_BYTES {
        let positions = row_positions(&view);
        let mut estimate = len;
        // Pass A: trailing non-current choices only, rows reversed, pickers
        // milestones -> assignees -> labels.
        let mut dropped = drop_round_robin_choices(&mut view, &positions, true, &mut estimate);
        // Pass B: only when no non-current choice remains anywhere.
        if estimate > VIEW_RESPONSE_BUDGET_BYTES {
            dropped |= drop_round_robin_choices(&mut view, &positions, false, &mut estimate);
        }
        prune_empty_choices(&mut view);
        len = view_serialized_len(&view);
        if !dropped {
            break;
        }
    }
    view
}

fn view_before(view_id: &str, params: &Value, deadline: Instant) -> Result<Value, (i64, String)> {
    let remaining = || deadline.saturating_duration_since(Instant::now());
    let context = context_value(params);
    let repo_root = context_repo_root(context);
    let remotes = context_remotes(context);
    if repo_root.is_none() && remotes.is_empty() {
        return Ok(empty_hint(view_id, NO_REPO_HINT, None));
    }
    let Some(repo) = detect_repo(&remotes) else {
        return Ok(empty_hint(view_id, NOT_GITHUB_HINT, None));
    };
    let bin = gh_bin();
    let run_dir = repo_root.or_else(|| context_cwd(context));
    let root_path = run_dir.as_deref().map(Path::new);

    let mut authenticated = false;
    if repo.host != "github.com" {
        match gh_auth_status(&bin, &repo.host, root_path, AUTH_TIMEOUT.min(remaining())) {
            Ok(true) => authenticated = true,
            Ok(false) => return Ok(empty_hint(view_id, NOT_GITHUB_HINT, Some(&repo))),
            Err(GhError::Missing) => return Ok(empty_hint(view_id, INSTALL_HINT, Some(&repo))),
            Err(GhError::Failed(message)) => {
                return Ok(base_view(
                    view_id,
                    ViewMode::Prs,
                    false,
                    Vec::new(),
                    None,
                    Some(&message),
                    Some(&repo),
                ));
            }
        }
    }
    if !authenticated {
        match gh_auth_status(&bin, &repo.host, root_path, AUTH_TIMEOUT.min(remaining())) {
            Ok(true) => {}
            Ok(false) => {
                return Ok(base_view(
                    view_id,
                    ViewMode::Prs,
                    false,
                    Vec::new(),
                    Some(AUTH_HINT),
                    None,
                    Some(&repo),
                ));
            }
            Err(GhError::Missing) => return Ok(empty_hint(view_id, INSTALL_HINT, Some(&repo))),
            Err(GhError::Failed(message)) => {
                return Ok(base_view(
                    view_id,
                    ViewMode::Prs,
                    false,
                    Vec::new(),
                    None,
                    Some(&message),
                    Some(&repo),
                ));
            }
        }
    }

    let settings = load_settings(&repo);
    let closed = settings.mode == ViewMode::Closed;
    let old_cache = load_cache(&repo, settings.mine, closed);
    let (pr_result, issue_result) =
        fetch_lists(&bin, &repo, root_path, settings.mine, closed, remaining());

    if matches!(pr_result, Err(GhError::Missing)) && matches!(issue_result, Err(GhError::Missing)) {
        return Ok(empty_hint(view_id, INSTALL_HINT, Some(&repo)));
    }

    let mut new_cache = CacheRecord {
        prs: old_cache.prs.clone(),
        issues: old_cache.issues.clone(),
    };
    let mut errors: Vec<String> = Vec::new();

    let prs: Vec<Value> = match pr_result {
        Ok(items) => {
            new_cache.prs = Some(items.clone());
            items
        }
        Err(GhError::Missing) => {
            errors.push(INSTALL_HINT.to_string());
            old_cache.prs.clone().unwrap_or_default()
        }
        Err(GhError::Failed(message)) => {
            errors.push(format!("pull requests: {message}"));
            old_cache.prs.clone().unwrap_or_default()
        }
    };
    let issues: Vec<Value> = match issue_result {
        Ok(items) => {
            new_cache.issues = Some(items.clone());
            items
        }
        Err(GhError::Missing) => {
            errors.push(INSTALL_HINT.to_string());
            old_cache.issues.clone().unwrap_or_default()
        }
        Err(GhError::Failed(message)) => {
            errors.push(format!("issues: {message}"));
            old_cache.issues.clone().unwrap_or_default()
        }
    };
    if new_cache.prs.is_some() || new_cache.issues.is_some() {
        save_cache(&repo, settings.mine, closed, &new_cache);
    }

    let repo_labels = load_or_fetch_labels(&repo, root_path, remaining()).ok();
    let repo_assignees = load_or_fetch_assignees(&repo, root_path, remaining()).ok();
    let repo_milestones = load_or_fetch_milestones(&repo, root_path, remaining()).ok();

    let now = Utc::now();
    let rows_planned = match settings.mode {
        ViewMode::Prs => prs.len(),
        ViewMode::Issues => issues.len(),
        ViewMode::Closed => prs.len() + issues.len(),
    }
    .max(1);
    let sources = ChoiceSources {
        labels: repo_labels.as_deref(),
        assignees: repo_assignees.as_deref(),
        milestones: repo_milestones.as_deref(),
        budget: ChoiceBudget::for_rows(rows_planned),
    };
    let (groups, empty_text) = match settings.mode {
        ViewMode::Prs => (
            pr_groups(&prs, &repo, now, sources),
            "No pull requests".to_string(),
        ),
        ViewMode::Issues => (
            issue_groups(&issues, now, false, sources),
            "No issues".to_string(),
        ),
        ViewMode::Closed => (
            closed_groups(&prs, &issues, &repo, now, sources),
            "No closed pull requests or issues".to_string(),
        ),
    };
    let error_text = if errors.is_empty() {
        None
    } else {
        Some(errors.join("; "))
    };
    let view = base_view(
        view_id,
        settings.mode,
        false,
        groups,
        Some(&empty_text),
        error_text.as_deref(),
        Some(&repo),
    );
    Ok(enforce_view_budget(sanitize_view_strings(view)))
}

fn truncate_notice(text: &str) -> String {
    text.chars().take(180).collect()
}

fn notice_result(text: &str, tone: &str) -> Value {
    let text = redact_tokens(text);
    json!({ "effects": [{ "type": "notice", "text": truncate_notice(&text), "tone": tone }] })
}

fn refresh_result() -> Value {
    json!({ "effects": [{ "type": "refresh" }] })
}

fn notice_and_refresh(text: &str, tone: &str) -> Value {
    let text = redact_tokens(text);
    json!({
        "effects": [
            { "type": "notice", "text": truncate_notice(&text), "tone": tone },
            { "type": "refresh" }
        ]
    })
}

fn open_url_result(url: &str) -> Value {
    json!({ "effects": [{ "type": "open_url", "url": url }] })
}

/// Validates a cache-provided row URL before returning an `open_url` effect:
/// it must be `https://`, credential-free, and on the repository's host.
pub fn validate_row_url(url: &str, repo_host: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("empty URL".to_string());
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err("URL contains whitespace or control characters".to_string());
    }
    let prefix = "https://";
    let rest = trimmed
        .get(..prefix.len())
        .filter(|scheme| scheme.eq_ignore_ascii_case(prefix))
        .map(|_| &trimmed[prefix.len()..])
        .ok_or_else(|| "only https:// URLs are allowed".to_string())?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err("URL has no host".to_string());
    }
    if authority.contains('@') {
        return Err("URL must not contain credentials".to_string());
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => {
            if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err("URL has an invalid port".to_string());
            }
            (host, Some(port))
        }
        None => (authority, None),
    };
    let (expected_host, expected_port) = match repo_host.rsplit_once(':') {
        Some((host, port))
            if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            (host, Some(port))
        }
        _ => (repo_host, None),
    };
    let expected = expected_host.to_ascii_lowercase();
    if host.is_empty() || !host.eq_ignore_ascii_case(&expected) {
        return Err(format!("URL host {host:?} is not {expected:?}"));
    }
    if port != expected_port {
        return Err(match (port, expected_port) {
            (Some(port), Some(expected)) => {
                format!("URL port {port} does not match repository host port {expected}")
            }
            (Some(port), None) => {
                format!("URL port {port} is not allowed for repository host {expected:?}")
            }
            (None, Some(expected)) => {
                format!("URL must use repository host port {expected}")
            }
            (None, None) => unreachable!(),
        });
    }
    Ok(trimmed.to_string())
}

fn parse_row_id(row_id: &str) -> Option<(&'static str, u64)> {
    let (kind, number) = row_id.split_once('-')?;
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number = number.parse::<u64>().ok()?;
    if number == 0 {
        return None;
    }
    match kind {
        "pr" => Some(("pr", number)),
        "issue" => Some(("issue", number)),
        _ => None,
    }
}

fn cached_row_string(repo: &Repo, kind: &str, number: u64, field: &str) -> Option<String> {
    let current_mine = load_settings(repo).mine;
    for closed in [false, true] {
        for mine in [current_mine, !current_mine] {
            let cache = load_cache(repo, mine, closed);
            let Some(items) = (match kind {
                "pr" => cache.prs,
                "issue" => cache.issues,
                _ => None,
            }) else {
                continue;
            };
            if let Some(value) = items
                .into_iter()
                .find(|item| item.get("number").and_then(Value::as_u64) == Some(number))
                .and_then(|item| item.get(field).and_then(Value::as_str).map(str::to_string))
            {
                return Some(value);
            }
        }
    }
    None
}

fn cached_row_url(repo: &Repo, kind: &str, number: u64) -> Option<String> {
    cached_row_string(repo, kind, number, "url")
}

/// Whether the row exists in the cache for this repository (both mine modes).
///
/// Row ids are repository-local, and the cache is keyed by repository, so a
/// context switch between keypress and confirm misses here and refuses. A
/// same-repository context change is harmless: the cache still only holds
/// rows from that same repository, so the kind and number identify the same
/// remote item. The residual race is a refresh between this check and the
/// write, which likewise only replaces rows from the same repository.
fn cached_row_exists_in(repo: &Repo, kind: &str, number: u64, closed: bool) -> bool {
    let current_mine = load_settings(repo).mine;
    for mine in [current_mine, !current_mine] {
        let cache = load_cache(repo, mine, closed);
        let Some(items) = (match kind {
            "pr" => cache.prs,
            "issue" => cache.issues,
            _ => None,
        }) else {
            continue;
        };
        if items
            .iter()
            .any(|item| item.get("number").and_then(Value::as_u64) == Some(number))
        {
            return true;
        }
    }
    false
}

fn cached_row_exists(repo: &Repo, kind: &str, number: u64) -> bool {
    cached_row_exists_in(repo, kind, number, false)
}

fn cached_row_exists_any(repo: &Repo, kind: &str, number: u64) -> bool {
    [false, true]
        .into_iter()
        .any(|closed| cached_row_exists_in(repo, kind, number, closed))
}

/// Drop every cached list file (open/closed × all/mine) for the repository.
fn clear_cache(repo: &Repo) {
    for closed in [false, true] {
        for mine in [false, true] {
            // Best-effort: a refresh re-fetches even when a file is already gone.
            let _ = std::fs::remove_file(cache_path(repo, mine, closed));
        }
    }
    let _ = std::fs::remove_file(labels_cache_path(repo));
}

fn args_str<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params
        .get("args")
        .and_then(|args| args.get(key))
        .and_then(Value::as_str)
}

fn action_repo(params: &Value) -> Option<Repo> {
    detect_repo(&context_remotes(context_value(params)))
}

fn action_repo_root(params: &Value) -> Option<PathBuf> {
    context_repo_root(context_value(params)).map(PathBuf::from)
}

fn worktree_git_dir(root: &Path) -> Result<PathBuf, String> {
    let args: Vec<String> = ["rev-parse", "--absolute-git-dir"]
        .into_iter()
        .map(str::to_string)
        .collect();
    match run_bounded(&git_bin(), &args, Some(root), &[], GIT_STATUS_TIMEOUT, true) {
        Ok(result) if result.timed_out => Err("git rev-parse timed out".to_string()),
        Ok(result) if !result.success() => {
            let detail = if result.stderr.trim().is_empty() {
                result.stdout.trim()
            } else {
                result.stderr.trim()
            };
            let detail = sanitize_error(detail);
            Err(if detail.is_empty() {
                format!("git rev-parse exited with status {}", result.code())
            } else {
                detail
            })
        }
        Ok(result) => {
            let raw = result.stdout.trim();
            if raw.is_empty() {
                return Err("git rev-parse returned no git directory".to_string());
            }
            let path = PathBuf::from(raw);
            Ok(if path.is_absolute() {
                path
            } else {
                root.join(path)
            })
        }
        Err(error) => Err(sanitize_error(&format!("could not run git: {error}"))),
    }
}

fn operation_in_progress(root: &Path) -> Result<Option<&'static str>, String> {
    let git_dir = worktree_git_dir(root)?;
    Ok([
        "MERGE_HEAD",
        "rebase-merge",
        "rebase-apply",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "BISECT_LOG",
        "sequencer",
    ]
    .into_iter()
    .find(|marker| git_dir.join(marker).exists()))
}

fn worktree_dirty(root: &Path) -> Result<bool, String> {
    let args: Vec<String> = ["status", "--porcelain=v1", "-uno"]
        .into_iter()
        .map(str::to_string)
        .collect();
    match run_bounded(&git_bin(), &args, Some(root), &[], GIT_STATUS_TIMEOUT, true) {
        Ok(result) if result.timed_out => Err("git status timed out".to_string()),
        Ok(result) if !result.success() => {
            let detail = if result.stderr.trim().is_empty() {
                result.stdout.trim()
            } else {
                result.stderr.trim()
            };
            Err(sanitize_error(detail))
        }
        Ok(result) => Ok(!result.stdout.trim().is_empty()),
        Err(error) => Err(sanitize_error(&format!("could not run git: {error}"))),
    }
}

fn require_authenticated(repo: &Repo, dir: Option<&Path>) -> Result<(), Value> {
    match gh_auth_status(&gh_bin(), &repo.host, dir, AUTH_TIMEOUT) {
        Ok(true) => Ok(()),
        Ok(false) => Err(notice_result(AUTH_HINT, "error")),
        Err(GhError::Missing) => Err(notice_result(INSTALL_HINT, "error")),
        Err(GhError::Failed(message)) => Err(notice_result(
            &format!("Could not verify gh auth: {message}"),
            "error",
        )),
    }
}

fn open_row(params: &Value) -> Value {
    let Some(repo) = action_repo(params) else {
        return notice_result("Not a GitHub repository", "error");
    };
    let Some(row_id) = args_str(params, "row_id") else {
        return notice_result("No row selected", "error");
    };
    let Some((kind, number)) = parse_row_id(row_id) else {
        return notice_result("Unknown row", "error");
    };
    let repo_root = action_repo_root(params);
    if let Err(notice) = require_authenticated(&repo, repo_root.as_deref()) {
        return notice;
    }
    let Some(url) = cached_row_url(&repo, kind, number) else {
        return notice_result("Refresh the view and try again", "warn");
    };
    match validate_row_url(&url, &repo.host) {
        Ok(url) => open_url_result(&url),
        Err(reason) => notice_result(&format!("Refused to open URL: {reason}"), "error"),
    }
}

fn checkout_row(params: &Value) -> Value {
    let Some(repo) = action_repo(params) else {
        return notice_result("Not a GitHub repository", "error");
    };
    let Some(root) = action_repo_root(params) else {
        return notice_result("No repository root in context", "error");
    };
    let Some(row_id) = args_str(params, "row_id") else {
        return notice_result("No row selected", "error");
    };
    let Some(("pr", number)) = parse_row_id(row_id) else {
        return notice_result("Checkout is only available for pull requests", "error");
    };
    if !cached_row_exists(&repo, "pr", number) {
        return row_not_in_view_notice("pr", number);
    }
    if let Err(notice) = require_authenticated(&repo, Some(&root)) {
        return notice;
    }
    match operation_in_progress(&root) {
        Ok(Some(marker)) => {
            return notice_result(
                &format!(
                    "A git operation is in progress ({marker}); finish or abort it before checking out PR #{number}"
                ),
                "error",
            );
        }
        Ok(None) => {}
        Err(reason) => {
            return notice_result(
                &format!("Could not inspect repository state: {reason}"),
                "error",
            );
        }
    }
    match worktree_dirty(&root) {
        Ok(true) => {
            return notice_result(
                &format!(
                    "Work tree is dirty; commit or stash changes before checking out PR #{number}"
                ),
                "error",
            );
        }
        Ok(false) => {}
        Err(reason) => {
            return notice_result(&format!("Could not check work tree: {reason}"), "error");
        }
    }
    let args: Vec<String> = [
        "pr".to_string(),
        "checkout".to_string(),
        number.to_string(),
        format!("--repo={}", repo.slug()),
    ]
    .into_iter()
    .collect();
    match run_gh(&gh_bin(), &args, Some(&root), ACTION_TIMEOUT) {
        Ok(_) => notice_and_refresh(&format!("Checked out PR #{number}"), "ok"),
        Err(GhError::Missing) => notice_result(INSTALL_HINT, "error"),
        Err(GhError::Failed(message)) => {
            notice_result(&format!("Checkout failed: {message}"), "error")
        }
    }
}

fn row_label(kind: &str, number: u64) -> String {
    match kind {
        "pr" => format!("PR #{number}"),
        "issue" => format!("Issue #{number}"),
        _ => format!("Row #{number}"),
    }
}

fn row_target(kind: &str, number: u64) -> String {
    match kind {
        "pr" => format!("PR #{number}"),
        _ => format!("issue #{number}"),
    }
}

fn labels_action(
    kind: &str,
    number: u64,
    item_labels: &[String],
    repo_labels: Option<&[String]>,
    budget: usize,
) -> Value {
    let target = row_target(kind, number);
    let mut action = json!({
        "id": "labels",
        "label": format!("Labels on {target}"),
        "key": "l",
    });
    let Some(labels) = repo_labels.filter(|labels| !labels.is_empty()) else {
        return action;
    };
    let mut ordered: Vec<(&String, bool)> = labels
        .iter()
        .map(|name| {
            let on_item = item_labels.iter().any(|label| label == name);
            (name, on_item)
        })
        .collect();
    ordered.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let mut choices: Vec<Value> = Vec::new();
    let mut seen_ids: Vec<String> = Vec::new();
    let mut used = 0usize;
    for (name, on_item) in ordered {
        let confirm_title = if on_item {
            format!("Remove label `{name}` from {target}?")
        } else {
            format!("Add label `{name}` to {target}?")
        };
        let mut choice = json!({
            "id": encode_choice_id(name, on_item),
            "label": name,
            "confirm": {
                "title": confirm_title,
                "danger": false
            }
        });
        if on_item {
            choice["subtitle"] = json!("current");
        }
        // Current-state choices stay reachable regardless of the byte pool.
        let pool = if on_item { None } else { Some(budget) };
        if !push_picker_choice(&mut choices, &mut seen_ids, choice, &mut used, pool) {
            break;
        }
    }
    if !choices.is_empty() {
        action["choices"] = json!(choices);
    }
    action
}

fn assignees_action(
    kind: &str,
    number: u64,
    item_assignees: &[String],
    repo_assignees: Option<&[String]>,
    budget: usize,
) -> Value {
    let target = row_target(kind, number);
    let mut action = json!({
        "id": "assignees",
        "label": format!("Assignees on {target}"),
        "key": "A",
    });
    let mut seen: Vec<String> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for login in item_assignees {
        if !valid_assignee_login(login) {
            continue;
        }
        let key = login.to_ascii_lowercase();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        current.push(login.as_str());
    }
    let mut others: Vec<&str> = Vec::new();
    if let Some(assignees) = repo_assignees {
        for login in assignees {
            if !valid_assignee_login(login) {
                continue;
            }
            let key = login.to_ascii_lowercase();
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            others.push(login.as_str());
        }
    }
    let sort_logins = |logins: &mut Vec<&str>| {
        logins.sort_by(|a, b| {
            a.to_ascii_lowercase()
                .cmp(&b.to_ascii_lowercase())
                .then_with(|| a.cmp(b))
        });
    };
    sort_logins(&mut current);
    sort_logins(&mut others);
    let ordered = current
        .into_iter()
        .map(|login| (login, true))
        .chain(others.into_iter().map(|login| (login, false)));
    let mut choices: Vec<Value> = Vec::new();
    let mut seen_ids: Vec<String> = Vec::new();
    let mut used = 0usize;
    for (login, on_item) in ordered {
        let confirm_title = if on_item {
            format!("Unassign {login} from {target}?")
        } else {
            format!("Assign {login} to {target}?")
        };
        let mut choice = json!({
            "id": encode_choice_id(login, on_item),
            "label": login,
            "confirm": {
                "title": confirm_title,
                "danger": false
            }
        });
        if on_item {
            choice["subtitle"] = json!("current");
        }
        // Current-state choices stay reachable regardless of the byte pool.
        let pool = if on_item { None } else { Some(budget) };
        if !push_picker_choice(&mut choices, &mut seen_ids, choice, &mut used, pool) {
            break;
        }
    }
    if !choices.is_empty() {
        action["choices"] = json!(choices);
    }
    action
}

fn milestone_action(
    kind: &str,
    number: u64,
    current_milestone: Option<&str>,
    repo_milestones: Option<&[MilestoneOption]>,
    budget: usize,
) -> Value {
    let target = row_target(kind, number);
    let mut action = json!({
        "id": "milestone",
        "label": format!("Milestone on {target}"),
        "key": "i",
    });
    // The item's current milestone is offered verbatim (even a title the repo
    // list rules would reject) so clearing stays reachable; it is never passed
    // to `gh` when clearing.
    let current = current_milestone;
    let mut entries: Vec<(&str, bool)> = Vec::new();
    if let Some(title) = current {
        entries.push((title, true));
    }
    let mut open: Vec<&str> = Vec::new();
    if let Some(milestones) = repo_milestones {
        for milestone in milestones {
            if milestone.state != "open" || !valid_milestone_title(&milestone.title) {
                continue;
            }
            if current == Some(milestone.title.as_str()) {
                continue;
            }
            if open.contains(&milestone.title.as_str()) {
                continue;
            }
            open.push(milestone.title.as_str());
        }
    }
    open.sort_by(|a, b| {
        a.to_ascii_lowercase()
            .cmp(&b.to_ascii_lowercase())
            .then_with(|| a.cmp(b))
    });
    entries.extend(open.into_iter().map(|title| (title, false)));
    let mut choices: Vec<Value> = Vec::new();
    let mut seen_ids: Vec<String> = Vec::new();
    let mut used = 0usize;
    for (title, clearing) in entries {
        let confirm_title = if clearing {
            format!("Clear milestone `{title}` from {target}?")
        } else {
            format!("Set milestone `{title}` on {target}?")
        };
        let mut choice = json!({
            "id": encode_milestone_id(title, clearing),
            "label": title,
            "confirm": {
                "title": confirm_title,
                "danger": false
            }
        });
        if clearing {
            choice["subtitle"] = json!("current");
        }
        // Current-state choices stay reachable regardless of the byte pool.
        let pool = if clearing { None } else { Some(budget) };
        if !push_picker_choice(&mut choices, &mut seen_ids, choice, &mut used, pool) {
            break;
        }
    }
    if !choices.is_empty() {
        action["choices"] = json!(choices);
    }
    action
}

fn row_not_in_view_notice(kind: &str, number: u64) -> Value {
    notice_result(
        &format!(
            "{} is not in this repository's view; refresh and try again",
            row_label(kind, number)
        ),
        "warn",
    )
}

fn parse_action_row(params: &Value) -> Result<(Repo, &'static str, u64), Value> {
    let Some(repo) = action_repo(params) else {
        return Err(notice_result("Not a GitHub repository", "error"));
    };
    let Some(row_id) = args_str(params, "row_id") else {
        return Err(notice_result("No row selected", "error"));
    };
    let Some((kind, number)) = parse_row_id(row_id) else {
        return Err(notice_result("Unknown row", "error"));
    };
    Ok((repo, kind, number))
}

fn close_row(params: &Value) -> Value {
    close_row_with_timeout(params, ACTION_TIMEOUT)
}

fn close_row_with_timeout(params: &Value, timeout: Duration) -> Value {
    let (repo, kind, number) = match parse_action_row(params) {
        Ok(parsed) => parsed,
        Err(notice) => return notice,
    };
    let noun = match kind {
        "pr" => "pr",
        "issue" => "issue",
        _ => {
            return notice_result(
                "Close is only available for pull requests and issues",
                "error",
            );
        }
    };
    if !cached_row_exists(&repo, kind, number) {
        return row_not_in_view_notice(kind, number);
    }
    let root = action_repo_root(params);
    if let Err(notice) = require_authenticated(&repo, root.as_deref()) {
        return notice;
    }
    let args: Vec<String> = [
        noun.to_string(),
        "close".to_string(),
        number.to_string(),
        format!("--repo={}", repo.slug()),
    ]
    .into_iter()
    .collect();
    match run_gh(&gh_bin(), &args, root.as_deref(), timeout) {
        Ok(_) => {
            clear_cache(&repo);
            let notice = match kind {
                "pr" => format!("Closed PR #{number}"),
                _ => format!("Closed issue #{number}"),
            };
            notice_and_refresh(&notice, "ok")
        }
        Err(GhError::Missing) => notice_result(INSTALL_HINT, "error"),
        Err(GhError::Failed(message)) => {
            notice_result(&format!("Close failed: {message}"), "error")
        }
    }
}

fn reopen_row(params: &Value) -> Value {
    reopen_row_with_timeout(params, ACTION_TIMEOUT)
}

fn reopen_row_with_timeout(params: &Value, timeout: Duration) -> Value {
    let (repo, kind, number) = match parse_action_row(params) {
        Ok(parsed) => parsed,
        Err(notice) => return notice,
    };
    let noun = match kind {
        "pr" => "pr",
        "issue" => "issue",
        _ => {
            return notice_result(
                "Reopen is only available for pull requests and issues",
                "error",
            );
        }
    };
    if !cached_row_exists_in(&repo, kind, number, true) {
        return row_not_in_view_notice(kind, number);
    }
    let root = action_repo_root(params);
    if let Err(notice) = require_authenticated(&repo, root.as_deref()) {
        return notice;
    }
    let args: Vec<String> = [
        noun.to_string(),
        "reopen".to_string(),
        number.to_string(),
        format!("--repo={}", repo.slug()),
    ]
    .into_iter()
    .collect();
    match run_gh(&gh_bin(), &args, root.as_deref(), timeout) {
        Ok(_) => {
            clear_cache(&repo);
            let notice = match kind {
                "pr" => format!("Reopened PR #{number}"),
                _ => format!("Reopened issue #{number}"),
            };
            notice_and_refresh(&notice, "ok")
        }
        Err(GhError::Missing) => notice_result(INSTALL_HINT, "error"),
        Err(GhError::Failed(message)) => {
            notice_result(&format!("Reopen failed: {message}"), "error")
        }
    }
}

/// Removes a temporary comment body file when the action finishes.
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn create_private_temp_file(dir: &Path, name: &str, body: &str) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    if let Err(error) = file.write_all(body.as_bytes()).and_then(|()| file.flush()) {
        let _ = std::fs::remove_file(&path);
        return Err(error);
    }
    Ok(path)
}

fn comment_row(params: &Value) -> Value {
    let (repo, kind, number) = match parse_action_row(params) {
        Ok(parsed) => parsed,
        Err(notice) => return notice,
    };
    if kind != "pr" && kind != "issue" {
        return notice_result(
            "Comment is only available for pull requests and issues",
            "error",
        );
    }
    if !cached_row_exists_any(&repo, kind, number) {
        return row_not_in_view_notice(kind, number);
    }
    let body = args_str(params, "input_value").unwrap_or("");
    if body.trim().is_empty() {
        return notice_result("Comment body is empty", "error");
    }
    let root = action_repo_root(params);
    if let Err(notice) = require_authenticated(&repo, root.as_deref()) {
        return notice;
    }
    let dir = plugin_data_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let name = format!("comment-{}-{number}-{nanos}.tmp", std::process::id());
    let path = match create_private_temp_file(&dir, &name, body) {
        Ok(path) => path,
        Err(error) => {
            return notice_result(
                &format!(
                    "Could not prepare comment: {}",
                    sanitize_error(&error.to_string())
                ),
                "error",
            );
        }
    };
    let _cleanup = TempFile(path.clone());
    let Some(path_arg) = path.to_str() else {
        return notice_result("Could not prepare comment: invalid path", "error");
    };
    let args: Vec<String> = [
        kind.to_string(),
        "comment".to_string(),
        number.to_string(),
        "--body-file".to_string(),
        path_arg.to_string(),
        format!("--repo={}", repo.slug()),
    ]
    .into_iter()
    .collect();
    match run_gh(&gh_bin(), &args, root.as_deref(), ACTION_TIMEOUT) {
        Ok(_) => {
            let notice = match kind {
                "pr" => format!("Commented on PR #{number}"),
                _ => format!("Commented on issue #{number}"),
            };
            notice_and_refresh(&notice, "ok")
        }
        Err(GhError::Missing) => notice_result(INSTALL_HINT, "error"),
        Err(GhError::Failed(message)) => {
            notice_result(&format!("Comment failed: {message}"), "error")
        }
    }
}

fn valid_reviewer_login(login: &str) -> bool {
    !login.is_empty()
        && !login.starts_with('-')
        && login
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn review_row(params: &Value) -> Value {
    let (repo, kind, number) = match parse_action_row(params) {
        Ok(parsed) => parsed,
        Err(notice) => return notice,
    };
    if kind != "pr" {
        return notice_result(
            "Request review is only available for pull requests",
            "error",
        );
    }
    let login = args_str(params, "input_value").unwrap_or("");
    if !valid_reviewer_login(login) {
        return notice_result(
            "Enter a valid GitHub login (letters, digits, hyphens)",
            "error",
        );
    }
    if !cached_row_exists(&repo, "pr", number) {
        return row_not_in_view_notice("pr", number);
    }
    let root = action_repo_root(params);
    if let Err(notice) = require_authenticated(&repo, root.as_deref()) {
        return notice;
    }
    let args: Vec<String> = [
        "pr".to_string(),
        "edit".to_string(),
        number.to_string(),
        "--add-reviewer".to_string(),
        login.to_string(),
        format!("--repo={}", repo.slug()),
    ]
    .into_iter()
    .collect();
    match run_gh(&gh_bin(), &args, root.as_deref(), ACTION_TIMEOUT) {
        Ok(_) => notice_and_refresh(&format!("Requested review from {login}"), "ok"),
        Err(GhError::Missing) => notice_result(INSTALL_HINT, "error"),
        Err(GhError::Failed(message)) => {
            notice_result(&format!("Review request failed: {message}"), "error")
        }
    }
}

fn labels_row(params: &Value) -> Value {
    let (repo, kind, number) = match parse_action_row(params) {
        Ok(parsed) => parsed,
        Err(notice) => return notice,
    };
    if kind != "pr" && kind != "issue" {
        return notice_result(
            "Labels are only available for pull requests and issues",
            "error",
        );
    }
    if !cached_row_exists_any(&repo, kind, number) {
        return row_not_in_view_notice(kind, number);
    }
    let root = action_repo_root(params);
    if let Err(notice) = require_authenticated(&repo, root.as_deref()) {
        return notice;
    }
    let labels = match load_or_fetch_labels(&repo, root.as_deref(), VIEW_DEADLINE) {
        Ok(labels) => labels,
        Err(GhError::Missing) => return notice_result(INSTALL_HINT, "error"),
        Err(GhError::Failed(message)) => {
            return notice_result(&format!("Could not load labels: {message}"), "error");
        }
    };
    if labels.is_empty() {
        return notice_result("This repository has no labels", "warn");
    }
    let Some(choice) = params
        .get("args")
        .and_then(|args| args.get("choice_id"))
        .and_then(Value::as_str)
    else {
        return notice_result("Choose a label from the picker", "warn");
    };
    let (confirmed_remove, label) = match resolve_label_choice(choice, &labels) {
        Ok(resolved) => resolved,
        Err(notice) => return notice,
    };
    let target = row_target(kind, number);
    let fresh = match fetch_item_labels(&repo, root.as_deref(), kind, number) {
        Ok(fresh) => fresh,
        Err(GhError::Missing) => return notice_result(INSTALL_HINT, "error"),
        Err(GhError::Failed(_)) => {
            return notice_result(
                &format!("Could not verify the labels on {target}; try again"),
                "error",
            );
        }
    };
    let on_item = fresh.iter().any(|existing| existing == label);
    if on_item != confirmed_remove {
        return notice_result(
            &format!("The labels on {target} changed; refresh and try again"),
            "warn",
        );
    }
    let removing = on_item;
    let flag = if removing {
        "--remove-label"
    } else {
        "--add-label"
    };
    let label = label.to_string();
    let args: Vec<String> = [
        kind.to_string(),
        "edit".to_string(),
        number.to_string(),
        flag.to_string(),
        label.clone(),
        format!("--repo={}", repo.slug()),
    ]
    .into_iter()
    .collect();
    match run_gh(&gh_bin(), &args, root.as_deref(), ACTION_TIMEOUT) {
        Ok(_) => {
            clear_cache(&repo);
            let target = row_target(kind, number);
            let notice = if removing {
                format!("Removed label `{label}` from {target}")
            } else {
                format!("Added label `{label}` to {target}")
            };
            notice_and_refresh(&notice, "ok")
        }
        Err(GhError::Missing) => notice_result(INSTALL_HINT, "error"),
        Err(GhError::Failed(message)) => {
            notice_result(&format!("Label update failed: {message}"), "error")
        }
    }
}

fn assignees_row(params: &Value) -> Value {
    let (repo, kind, number) = match parse_action_row(params) {
        Ok(parsed) => parsed,
        Err(notice) => return notice,
    };
    if !cached_row_exists_any(&repo, kind, number) {
        return row_not_in_view_notice(kind, number);
    }
    let root = action_repo_root(params);
    if let Err(notice) = require_authenticated(&repo, root.as_deref()) {
        return notice;
    }
    let Some(choice) = params
        .get("args")
        .and_then(|args| args.get("choice_id"))
        .and_then(Value::as_str)
    else {
        return notice_result("Choose an assignee from the picker", "warn");
    };
    let Some((confirmed_remove, digest)) = decode_choice_id(choice) else {
        return notice_result("Unknown assignee; reopen the picker", "error");
    };
    let target = row_target(kind, number);
    let fresh = match fetch_item_assignees(&repo, root.as_deref(), kind, number) {
        Ok(fresh) => fresh,
        Err(GhError::Missing) => return notice_result(INSTALL_HINT, "error"),
        Err(GhError::Failed(_)) => {
            return notice_result(
                &format!("Could not verify the assignees on {target}; try again"),
                "error",
            );
        }
    };
    let digest_matches =
        |login: &str| valid_assignee_login(login) && choice_digest_matches(login, digest);
    let login = if confirmed_remove {
        fresh
            .iter()
            .find(|login| digest_matches(login))
            .cloned()
            .or_else(|| {
                // Best-effort candidate lookup only to recover the login for
                // stale-picker or casing-drift notices.
                load_or_fetch_assignees(&repo, root.as_deref(), VIEW_DEADLINE)
                    .ok()
                    .and_then(|candidates| {
                        candidates.into_iter().find(|login| digest_matches(login))
                    })
            })
    } else {
        let candidates = match load_or_fetch_assignees(&repo, root.as_deref(), VIEW_DEADLINE) {
            Ok(candidates) => candidates,
            Err(GhError::Missing) => return notice_result(INSTALL_HINT, "error"),
            Err(GhError::Failed(message)) => {
                return notice_result(&format!("Could not load assignees: {message}"), "error");
            }
        };
        candidates.into_iter().find(|login| digest_matches(login))
    };
    let Some(login) = login else {
        if confirmed_remove {
            return notice_result(
                &format!("The assignees on {target} changed; refresh and try again"),
                "warn",
            );
        }
        return notice_result(
            "That user is not in this repository's assignee list",
            "error",
        );
    };
    let currently_assigned = fresh
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(&login));
    if currently_assigned != confirmed_remove {
        return notice_result(
            &format!("The assignees on {target} changed; refresh and try again"),
            "warn",
        );
    }
    let flag = if confirmed_remove {
        "--remove-assignee"
    } else {
        "--add-assignee"
    };
    let args: Vec<String> = [
        kind.to_string(),
        "edit".to_string(),
        number.to_string(),
        flag.to_string(),
        login.clone(),
        format!("--repo={}", repo.slug()),
    ]
    .into_iter()
    .collect();
    match run_gh(&gh_bin(), &args, root.as_deref(), ACTION_TIMEOUT) {
        Ok(_) => {
            clear_cache(&repo);
            let notice = if confirmed_remove {
                format!("Unassigned {login} from {target}")
            } else {
                format!("Assigned {login} to {target}")
            };
            notice_and_refresh(&notice, "ok")
        }
        Err(GhError::Missing) => notice_result(INSTALL_HINT, "error"),
        Err(GhError::Failed(message)) => {
            notice_result(&format!("Assignee update failed: {message}"), "error")
        }
    }
}

/// Current assignees on the item, fetched fresh with a 10 s cap rather than
/// trusting a row cache that may be stale or belong to another view mode.
fn fetch_item_assignees(
    repo: &Repo,
    root: Option<&Path>,
    kind: &str,
    number: u64,
) -> Result<Vec<String>, GhError> {
    let args: Vec<String> = [
        kind.to_string(),
        "view".to_string(),
        number.to_string(),
        "--json".to_string(),
        "assignees".to_string(),
        format!("--repo={}", repo.slug()),
    ]
    .into_iter()
    .collect();
    let result = run_gh(&gh_bin(), &args, root, ITEM_VIEW_TIMEOUT)?;
    let fresh: Value = serde_json::from_str(result.stdout.trim()).map_err(|error| {
        GhError::Failed(format!("gh {kind} view returned invalid JSON: {error}"))
    })?;
    if !fresh.get("assignees").is_some_and(Value::is_array) {
        return Err(GhError::Failed(format!(
            "gh {kind} view returned no assignees"
        )));
    }
    Ok(assignee_logins(&fresh))
}

fn milestone_row(params: &Value) -> Value {
    let (repo, kind, number) = match parse_action_row(params) {
        Ok(parsed) => parsed,
        Err(notice) => return notice,
    };
    if !cached_row_exists_any(&repo, kind, number) {
        return row_not_in_view_notice(kind, number);
    }
    let root = action_repo_root(params);
    if let Err(notice) = require_authenticated(&repo, root.as_deref()) {
        return notice;
    }
    let Some(choice) = params
        .get("args")
        .and_then(|args| args.get("choice_id"))
        .and_then(Value::as_str)
    else {
        return notice_result("Choose a milestone from the picker", "warn");
    };
    let Some((confirmed_clear, digest)) = decode_milestone_id(choice) else {
        return notice_result("Unknown milestone; reopen the picker", "error");
    };
    let target = row_target(kind, number);
    let fresh = match fetch_item_milestone(&repo, root.as_deref(), kind, number) {
        Ok(fresh) => fresh,
        Err(GhError::Missing) => return notice_result(INSTALL_HINT, "error"),
        Err(GhError::Failed(_)) => {
            return notice_result(
                &format!("Could not verify the milestone on {target}; try again"),
                "error",
            );
        }
    };
    let title = if confirmed_clear {
        let Some(fresh_title) = fresh.as_deref() else {
            return notice_result(
                &format!("The milestone on {target} changed; refresh and try again"),
                "warn",
            );
        };
        if !choice_digest_matches(fresh_title, digest) {
            return notice_result(
                &format!("The milestone on {target} changed; refresh and try again"),
                "warn",
            );
        }
        fresh_title.to_string()
    } else {
        let milestones = match load_or_fetch_milestones(&repo, root.as_deref(), VIEW_DEADLINE) {
            Ok(milestones) => milestones,
            Err(GhError::Missing) => return notice_result(INSTALL_HINT, "error"),
            Err(GhError::Failed(message)) => {
                return notice_result(&format!("Could not load milestones: {message}"), "error");
            }
        };
        if milestones.is_empty() {
            return notice_result("This repository has no milestones", "warn");
        }
        let Some(title) = milestones
            .iter()
            .map(|milestone| milestone.title.as_str())
            .find(|title| valid_milestone_title(title) && choice_digest_matches(title, digest))
        else {
            return notice_result(
                "That milestone is not in this repository's milestone list",
                "error",
            );
        };
        title.to_string()
    };
    if !confirmed_clear && fresh.as_deref() == Some(title.as_str()) {
        return notice_result(
            &format!("The milestone on {target} changed; refresh and try again"),
            "warn",
        );
    }
    let mut args: Vec<String> = [kind.to_string(), "edit".to_string(), number.to_string()]
        .into_iter()
        .collect();
    if confirmed_clear {
        args.push("--remove-milestone".to_string());
    } else {
        args.push("--milestone".to_string());
        args.push(title.clone());
    }
    args.push(format!("--repo={}", repo.slug()));
    match run_gh(&gh_bin(), &args, root.as_deref(), ACTION_TIMEOUT) {
        Ok(_) => {
            clear_cache(&repo);
            let notice = if confirmed_clear {
                format!("Cleared milestone `{title}` from {target}")
            } else {
                format!("Set milestone `{title}` on {target}")
            };
            notice_and_refresh(&notice, "ok")
        }
        Err(GhError::Missing) => notice_result(INSTALL_HINT, "error"),
        Err(GhError::Failed(message)) => {
            notice_result(&format!("Milestone update failed: {message}"), "error")
        }
    }
}

/// Current milestone on the item, fetched fresh with a 10 s cap rather than
/// trusting a row cache that may be stale or belong to another view mode.
fn fetch_item_milestone(
    repo: &Repo,
    root: Option<&Path>,
    kind: &str,
    number: u64,
) -> Result<Option<String>, GhError> {
    let args: Vec<String> = [
        kind.to_string(),
        "view".to_string(),
        number.to_string(),
        "--json".to_string(),
        "milestone".to_string(),
        format!("--repo={}", repo.slug()),
    ]
    .into_iter()
    .collect();
    let result = run_gh(&gh_bin(), &args, root, ITEM_VIEW_TIMEOUT)?;
    let fresh: Value = serde_json::from_str(result.stdout.trim()).map_err(|error| {
        GhError::Failed(format!("gh {kind} view returned invalid JSON: {error}"))
    })?;
    match fresh.get("milestone") {
        None | Some(Value::Null) => Ok(None),
        Some(milestone) => {
            let Some(title) = milestone.get("title").and_then(Value::as_str) else {
                return Err(GhError::Failed(format!(
                    "gh {kind} view returned invalid milestone"
                )));
            };
            if title.is_empty() {
                Ok(None)
            } else {
                Ok(Some(title.to_string()))
            }
        }
    }
}

/// Current labels on the item, fetched fresh with a 10 s cap rather than
/// trusting a row cache that may be stale or belong to another view mode.
fn fetch_item_labels(
    repo: &Repo,
    root: Option<&Path>,
    kind: &str,
    number: u64,
) -> Result<Vec<String>, GhError> {
    let args: Vec<String> = [
        kind.to_string(),
        "view".to_string(),
        number.to_string(),
        "--json".to_string(),
        "labels".to_string(),
        format!("--repo={}", repo.slug()),
    ]
    .into_iter()
    .collect();
    let result = run_gh(&gh_bin(), &args, root, ITEM_VIEW_TIMEOUT)?;
    let fresh: Value = serde_json::from_str(result.stdout.trim()).map_err(|error| {
        GhError::Failed(format!("gh {kind} view returned invalid JSON: {error}"))
    })?;
    if !fresh.get("labels").is_some_and(Value::is_array) {
        return Err(GhError::Failed(format!(
            "gh {kind} view returned no labels"
        )));
    }
    Ok(labels(&fresh))
}

/// `gh pr view` fields used to confirm a PR can still be merged.
fn fresh_merge_refusal(repo: &Repo, root: &Path, number: u64) -> Result<Option<String>, Value> {
    let args: Vec<String> = [
        "pr".to_string(),
        "view".to_string(),
        number.to_string(),
        "--json".to_string(),
        "state,mergeable,reviewDecision".to_string(),
        format!("--repo={}", repo.slug()),
    ]
    .into_iter()
    .collect();
    let result = match run_gh(&gh_bin(), &args, Some(root), MERGE_VIEW_TIMEOUT) {
        Ok(result) => result,
        Err(GhError::Missing) => return Err(notice_result(INSTALL_HINT, "error")),
        Err(GhError::Failed(message)) if message.starts_with("gh timed out after ") => {
            return Err(notice_result(
                "Could not verify the PR's status in time; try again",
                "error",
            ));
        }
        Err(GhError::Failed(message)) => {
            return Err(notice_result(
                &format!("Cannot merge right now: {message}"),
                "error",
            ));
        }
    };
    let fresh: Value = match serde_json::from_str(result.stdout.trim()) {
        Ok(value) => value,
        Err(_) => {
            return Err(notice_result(
                "Cannot merge right now: gh pr view returned invalid JSON",
                "error",
            ));
        }
    };
    let state = fresh.get("state").and_then(Value::as_str).unwrap_or("");
    let mergeable = fresh.get("mergeable").and_then(Value::as_str).unwrap_or("");
    let reason = if state != "OPEN" {
        match state {
            "MERGED" => Some("PR is already merged".to_string()),
            "CLOSED" => Some("PR is closed".to_string()),
            "" => Some("PR state is unknown".to_string()),
            other => Some(format!("PR is not open ({other})")),
        }
    } else if mergeable == "CONFLICTING" {
        Some("PR has conflicts".to_string())
    } else if mergeable == "UNKNOWN" || mergeable.is_empty() {
        Some("mergeability is not known yet; try again".to_string())
    } else {
        None
    };
    Ok(reason)
}

fn merge_row(params: &Value) -> Value {
    merge_row_with_timeout(params, ACTION_TIMEOUT)
}

fn merge_row_with_timeout(params: &Value, timeout: Duration) -> Value {
    let (repo, kind, number) = match parse_action_row(params) {
        Ok(parsed) => parsed,
        Err(notice) => return notice,
    };
    if kind != "pr" {
        return notice_result("Merge is only available for pull requests", "error");
    }
    if !cached_row_exists(&repo, "pr", number) {
        return row_not_in_view_notice("pr", number);
    }
    let Some(root) = action_repo_root(params) else {
        return notice_result("No repository root in context", "error");
    };
    if let Err(notice) = require_authenticated(&repo, Some(&root)) {
        return notice;
    }
    if cached_row_string(&repo, "pr", number, "mergeable").as_deref() == Some("CONFLICTING") {
        return notice_result("PR has conflicts; resolve them on GitHub first", "error");
    }
    // The merge runs on GitHub and never touches the local tree, so local
    // operation markers (and the git probe's 5 s) are not checked here.
    match fresh_merge_refusal(&repo, &root, number) {
        Ok(None) => {}
        Ok(Some(reason)) => {
            return notice_result(&format!("Cannot merge right now: {reason}"), "error");
        }
        Err(notice) => return notice,
    }
    let args: Vec<String> = [
        "pr".to_string(),
        "merge".to_string(),
        number.to_string(),
        "--merge".to_string(),
        format!("--repo={}", repo.slug()),
    ]
    .into_iter()
    .collect();
    match run_gh(&gh_bin(), &args, Some(&root), timeout) {
        Ok(_) => {
            clear_cache(&repo);
            notice_and_refresh(&format!("Merged {}", row_label("pr", number)), "ok")
        }
        Err(GhError::Missing) => notice_result(INSTALL_HINT, "error"),
        Err(GhError::Failed(message)) => {
            notice_result(&format!("Merge failed: {message}"), "error")
        }
    }
}

/// `command.execute` for the GitHub view's toolbar and row actions.
pub fn execute(command_id: &str, params: &Value) -> Result<Value, (i64, String)> {
    match command_id {
        "refresh" => Ok(refresh_result()),
        "open_install" => Ok(open_url_result("https://cli.github.com")),
        "mode" => {
            let Some(repo) = action_repo(params) else {
                return Ok(notice_result("Not a GitHub repository", "error"));
            };
            let choice = params
                .get("args")
                .and_then(|args| args.get("choice_id"))
                .and_then(Value::as_str);
            let Some(choice) = choice else {
                return Ok(notice_result(
                    "Choose Pull requests, Issues, or Closed",
                    "warn",
                ));
            };
            if choice != "prs" && choice != "issues" && choice != "closed" {
                return Ok(notice_result("Unknown view mode", "error"));
            }
            let mut settings = load_settings(&repo);
            settings.mode = ViewMode::from_str(choice);
            if save_settings_entry(&repo, settings).is_err() {
                return Ok(notice_result("Could not save view mode", "error"));
            }
            Ok(refresh_result())
        }
        "mine" => {
            let Some(repo) = action_repo(params) else {
                return Ok(notice_result("Not a GitHub repository", "error"));
            };
            let mut settings = load_settings(&repo);
            settings.mine = !settings.mine;
            if save_settings_entry(&repo, settings).is_err() {
                return Ok(notice_result("Could not save Mine filter", "error"));
            }
            Ok(refresh_result())
        }
        "open" => Ok(open_row(params)),
        "checkout" => Ok(checkout_row(params)),
        "close" => Ok(close_row(params)),
        "merge" => Ok(merge_row(params)),
        "reopen" => Ok(reopen_row(params)),
        "comment" => Ok(comment_row(params)),
        "review" => Ok(review_row(params)),
        "labels" => Ok(labels_row(params)),
        "assignees" => Ok(assignees_row(params)),
        "milestone" => Ok(milestone_row(params)),
        _ => Err((-32602, format!("unknown command: {command_id}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_url_parsing_covers_https_ssh_scp_git_and_ghe() {
        let cases = [
            (
                "https://github.com/bingryan/rex-explorer.git",
                Repo {
                    host: "github.com".into(),
                    owner: "bingryan".into(),
                    name: "rex-explorer".into(),
                },
            ),
            (
                "https://github.com/bingryan/rex-explorer",
                Repo {
                    host: "github.com".into(),
                    owner: "bingryan".into(),
                    name: "rex-explorer".into(),
                },
            ),
            (
                "ssh://git@github.com/bingryan/rex-explorer.git",
                Repo {
                    host: "github.com".into(),
                    owner: "bingryan".into(),
                    name: "rex-explorer".into(),
                },
            ),
            (
                "git@github.com:bingryan/rex-explorer.git",
                Repo {
                    host: "github.com".into(),
                    owner: "bingryan".into(),
                    name: "rex-explorer".into(),
                },
            ),
            (
                "https://user:secret@ghe.example.com/org/tool.git",
                Repo {
                    host: "ghe.example.com".into(),
                    owner: "org".into(),
                    name: "tool".into(),
                },
            ),
            (
                "git@ghe.example.com:org/tool",
                Repo {
                    host: "ghe.example.com".into(),
                    owner: "org".into(),
                    name: "tool".into(),
                },
            ),
        ];
        for (url, expected) in cases {
            assert_eq!(parse_remote_url(url), Some(expected), "url: {url}");
        }
        for bad in ["", "/local/path", "not a url", "https://example.com"] {
            assert_eq!(parse_remote_url(bad), None, "bad: {bad}");
        }
    }

    #[test]
    fn remote_selection_prefers_upstream_then_origin_then_first() {
        let remotes = vec![
            Remote {
                name: "fork".into(),
                url: "https://github.com/me/repo.git".into(),
            },
            Remote {
                name: "origin".into(),
                url: "https://github.com/org/repo.git".into(),
            },
            Remote {
                name: "upstream".into(),
                url: "https://github.com/upstream/repo.git".into(),
            },
        ];
        let repo = detect_repo(&remotes).unwrap();
        assert_eq!(repo.owner, "upstream");
        let no_upstream = vec![remotes[0].clone(), remotes[1].clone()];
        assert_eq!(detect_repo(&no_upstream).unwrap().owner, "org");
        assert_eq!(detect_repo(&remotes[0..1]).unwrap().owner, "me");
        assert!(detect_repo(&[]).is_none());
    }

    #[test]
    fn status_check_badge_covers_empty_mixed_and_all_success() {
        assert_eq!(status_check_badge(&json!([])), None);
        assert_eq!(status_check_badge(&json!(null)), None);
        let passing = json!([
            { "conclusion": "SUCCESS", "status": "COMPLETED" },
            { "state": "SUCCESS" }
        ]);
        assert_eq!(status_check_badge(&passing), Some(("Checks passed", "ok")));
        let failing = json!([
            { "conclusion": "SUCCESS", "status": "COMPLETED" },
            { "conclusion": "FAILURE", "status": "COMPLETED" }
        ]);
        assert_eq!(
            status_check_badge(&failing),
            Some(("Checks failed", "error"))
        );
        let pending = json!([
            { "conclusion": "SUCCESS", "status": "COMPLETED" },
            { "conclusion": null, "status": "IN_PROGRESS" }
        ]);
        assert_eq!(
            status_check_badge(&pending),
            Some(("Checks pending", "warn"))
        );
        let context_failure = json!([{ "state": "ERROR" }]);
        assert_eq!(
            status_check_badge(&context_failure),
            Some(("Checks failed", "error"))
        );
    }

    #[test]
    fn assignee_logins_and_milestone_titles_follow_rules() {
        assert!(valid_assignee_login("alice"));
        assert!(valid_assignee_login("dependabot[bot]"));
        assert!(valid_assignee_login(&format!("{}[bot]", "a".repeat(34))));
        assert!(!valid_assignee_login(""));
        assert!(!valid_assignee_login("-leading"));
        assert!(!valid_assignee_login("trailing-"));
        assert!(!valid_assignee_login("two--hyphens"));
        assert!(!valid_assignee_login(&"a".repeat(40)));
        assert!(!valid_assignee_login("non-ascii-ü"));
        assert!(!valid_assignee_login("[bot]"));
        assert!(!valid_assignee_login("bad[bot]x"));
        assert!(valid_milestone_title("v1.0"));
        assert!(valid_milestone_title(&"a".repeat(256)));
        assert!(!valid_milestone_title(&"a".repeat(257)));
        assert!(!valid_milestone_title(""));
        assert!(!valid_milestone_title("-leading"));
        assert!(!valid_milestone_title("bell\u{0007}"));
        assert!(!valid_milestone_title("zero\u{200B}width"));
        assert!(!valid_milestone_title("nul\0"));
        let item = json!({
            "assignees": [
                {"login": "alice"},
                "bob",
                {"login": "alice"},
                {"login": "-bad"},
                {"login": "carol"}
            ],
            "milestone": { "title": "v1.0" }
        });
        assert_eq!(assignee_logins(&item), ["alice", "bob", "carol"]);
        assert_eq!(item_milestone(&item).as_deref(), Some("v1.0"));
        assert_eq!(item_milestone(&json!({"milestone": null})), None);
        assert_eq!(item_milestone(&json!({})), None);
        assert_eq!(item_milestone(&json!({"milestone": {"title": ""}})), None);
    }

    #[test]
    fn label_names_follow_github_charset_rules() {
        assert!(valid_label_name("area: cli"));
        assert!(valid_label_name("日本語ラベル"));
        assert!(valid_label_name(&"a".repeat(100)));
        assert!(!valid_label_name(&"a".repeat(101)));
        assert!(!valid_label_name(""));
        assert!(!valid_label_name("-leading"));
        assert!(!valid_label_name("bell\u{0007}char"));
        assert!(!valid_label_name("zero\u{200B}width"));
        assert!(!valid_label_name("nul\0char"));
    }

    #[test]
    fn choice_ids_use_short_digests_and_reject_other_lengths() {
        let id = encode_choice_id("bug", false);
        assert!(id.starts_with("a:"), "{id}");
        assert_eq!(id.len(), 2 + CHOICE_DIGEST_HEX_CHARS, "{id}");
        assert_eq!(decode_choice_id(&id), Some((false, &id[2..])));
        let upper = format!("a:{}", id[2..].to_ascii_uppercase());
        assert_eq!(decode_choice_id(&upper), Some((false, &upper[2..])));

        let long = format!("a:{}", "0".repeat(64));
        assert_eq!(decode_choice_id(&long), None);
        assert_eq!(decode_choice_id("a:0123"), None);
        assert_eq!(decode_choice_id("x:0123456789abcdef"), None);

        let milestone = encode_milestone_id("v1.0", true);
        assert!(milestone.starts_with("c:"), "{milestone}");
        assert_eq!(milestone.len(), 2 + CHOICE_DIGEST_HEX_CHARS, "{milestone}");
        assert_eq!(
            decode_milestone_id(&milestone),
            Some((true, &milestone[2..]))
        );
    }

    #[test]
    fn picker_collision_guard_skips_duplicate_choice_ids() {
        let labels = vec!["bug".to_string(), "bug".to_string(), "docs".to_string()];
        let action = labels_action("pr", 1, &[], Some(&labels), usize::MAX);
        let offered: Vec<&str> = action["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|choice| choice["label"].as_str().unwrap())
            .collect();
        assert_eq!(offered, ["bug", "docs"]);
    }

    #[test]
    fn sha256_hex_matches_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn row_ids_require_positive_digits() {
        assert_eq!(parse_row_id("pr-1"), Some(("pr", 1)));
        assert_eq!(parse_row_id("pr-42"), Some(("pr", 42)));
        assert_eq!(parse_row_id("issue-7"), Some(("issue", 7)));
        for bad in [
            "pr-0", "issue-0", "pr-+1", "pr- 1", "pr-1x", "pr-", "pr-01-2",
        ] {
            assert_eq!(parse_row_id(bad), None, "bad: {bad}");
        }
    }

    #[test]
    fn repository_fields_are_validated_for_gh_argv() {
        assert!(parse_remote_url("https://ghe.example.com:8443/org/repo.git").is_some());
        assert_eq!(
            parse_remote_url("https://ghe.example.com:8443/org/repo.git")
                .unwrap()
                .host,
            "ghe.example.com:8443"
        );
        for bad in [
            "https://github.com/-owner/repo.git",
            "https://github.com/owner/-repo.git",
            "https://github.com/./repo.git",
            "https://github.com/owner/..",
            "https://-bad.example.com/owner/repo.git",
            "https://github.com:abc/owner/repo.git",
            "https://github.com:/owner/repo.git",
            "https://owner@/repo.git",
        ] {
            assert_eq!(parse_remote_url(bad), None, "bad: {bad}");
        }
    }

    #[test]
    fn token_redaction_strips_github_tokens() {
        let text = "error ghp_ABC123 and github_pat_xyz_999 plus gho_zzz";
        let redacted = redact_tokens(text);
        assert_eq!(redacted, "error [redacted] and [redacted] plus [redacted]");
    }

    #[test]
    fn token_redaction_masks_url_userinfo_and_header_values() {
        assert_eq!(
            redact_tokens("fatal https://alice:s3cr3t@ghe.example.com/org/repo.git failed"),
            "fatal https://[redacted]@ghe.example.com/org/repo.git failed"
        );
        assert_eq!(
            redact_tokens("ssh://token@github.com/owner/repo"),
            "ssh://[redacted]@github.com/owner/repo"
        );
        assert_eq!(
            redact_tokens("Authorization: Basic c2VjcmV0"),
            "Authorization: [redacted]"
        );
        assert_eq!(
            redact_tokens("Authorization: Bearer xyz789SECRET"),
            "Authorization: [redacted]"
        );
        assert_eq!(
            redact_tokens("request failed for token abc123SECRET now"),
            "request failed for token [redacted] now"
        );
        assert_eq!(
            redact_tokens("header Bearer topsecret"),
            "header Bearer [redacted]"
        );
        assert_eq!(
            redact_tokens("x-access-token: tok_abcSECRET"),
            "x-access-token: [redacted]"
        );
        let combined = redact_tokens("url https://u:secret@host/x token t1 bearer t2 ghp_ABC");
        assert!(!combined.contains("secret"));
        assert!(!combined.contains("t1"));
        assert!(!combined.contains("t2"));
        assert!(!combined.contains("ghp_ABC"));
        assert!(combined.contains("[redacted]"));
    }

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct EnvGuard {
        key: &'static str,
        old: Option<String>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let old = std::env::var(key).ok();
            // SAFETY: tests hold ENV_LOCK.
            unsafe { std::env::set_var(key, value) };
            Self { key, old }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            // SAFETY: tests hold ENV_LOCK.
            unsafe {
                match &self.old {
                    Some(value) => std::env::set_var(self.key, value),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    fn slow_gh_fixture(mode: &str) -> (tempfile::TempDir, Vec<EnvGuard>) {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("fake-gh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
case "$1 $2" in
  "auth status")
    [ "${FAKE_GH_SLEEP:-}" = auth ] && sleep 2
    exit 0 ;;
  "pr list"|"issue list")
    [ "${FAKE_GH_SLEEP:-}" = list ] && sleep 2
    exit 0 ;;
esac
exit 0
"#,
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let data = tmp.path().join("data");
        let guards = vec![
            EnvGuard::set(GH_BIN_ENV, &script.to_string_lossy()),
            EnvGuard::set(PLUGIN_DATA_DIR_ENV, &data.to_string_lossy()),
            EnvGuard::set("FAKE_GH_SLEEP", mode),
        ];
        (tmp, guards)
    }

    fn deadline_params(tmp: &tempfile::TempDir) -> Value {
        json!({
            "view_id": "github",
            "context": {
                "cwd": tmp.path().to_string_lossy(),
                "repo_root": tmp.path().to_string_lossy(),
                "remotes": [{ "name": "origin", "url": "https://github.com/owner/repo.git" }]
            }
        })
    }

    #[test]
    fn leftover_lock_file_does_not_block_settings_save() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        // A lock file left behind by a killed plugin: both the old
        // create-new name and the persistent flock file may be present.
        std::fs::write(data.join("settings.json.lock"), b"").unwrap();
        std::fs::write(data.join("settings.lock"), b"").unwrap();
        let _guard = EnvGuard::set(PLUGIN_DATA_DIR_ENV, &data.to_string_lossy());
        let repo = Repo {
            host: "github.com".into(),
            owner: "owner".into(),
            name: "repo".into(),
        };
        let started = Instant::now();
        save_settings_entry(
            &repo,
            RepoSettings {
                mode: ViewMode::Issues,
                mine: true,
            },
        )
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "stale lock must not wait out the timeout: {:?}",
            started.elapsed()
        );
        let loaded = load_settings(&repo);
        assert_eq!(loaded.mode, ViewMode::Issues);
        assert!(loaded.mine);
    }

    #[test]
    fn view_auth_check_uses_the_shared_deadline() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (tmp, _guards) = slow_gh_fixture("auth");
        let started = Instant::now();
        let view = view_before(
            "github",
            &deadline_params(&tmp),
            Instant::now() + Duration::from_millis(250),
        )
        .unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(1500),
            "auth probe must honour the shared deadline: {elapsed:?}"
        );
        let error = view["error_text"].as_str().unwrap_or("");
        assert!(error.contains("timed out"), "{view}");
    }

    #[test]
    fn view_list_fetches_use_the_remaining_deadline() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (tmp, _guards) = slow_gh_fixture("list");
        let started = Instant::now();
        let view = view_before(
            "github",
            &deadline_params(&tmp),
            Instant::now() + Duration::from_millis(300),
        )
        .unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(1500),
            "list fetches must share the view deadline: {elapsed:?}"
        );
        let error = view["error_text"].as_str().unwrap_or("");
        assert!(error.contains("timed out"), "{view}");
    }

    #[test]
    fn close_merge_and_reopen_timeouts_surface_redacted_error_notices() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("fake-gh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
case "$1 $2" in
  "auth status") exit 0 ;;
  "pr view")
    printf '%s' '{"state":"OPEN","mergeable":"MERGEABLE","reviewDecision":"APPROVED"}'
    exit 0 ;;
  "pr close"|"issue close"|"pr merge"|"pr reopen"|"issue reopen")
    echo 'ghp_TIMEOUTSECRET' >&2
    sleep 2
    exit 0 ;;
esac
exit 0
"#,
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let data = tmp.path().join("data");
        let _guards = [
            EnvGuard::set(GH_BIN_ENV, &script.to_string_lossy()),
            EnvGuard::set(PLUGIN_DATA_DIR_ENV, &data.to_string_lossy()),
        ];
        let repo = Repo {
            host: "github.com".into(),
            owner: "owner".into(),
            name: "repo".into(),
        };
        save_cache(
            &repo,
            false,
            false,
            &CacheRecord {
                prs: Some(vec![json!({"number": 1, "mergeable": "MERGEABLE"})]),
                issues: Some(vec![json!({"number": 10})]),
            },
        );
        save_cache(
            &repo,
            false,
            true,
            &CacheRecord {
                prs: Some(vec![json!({"number": 2})]),
                issues: Some(vec![json!({"number": 20})]),
            },
        );
        let root = tmp.path();
        let params = |action: &str, row_id: &str| {
            json!({
                "command_id": action,
                "args": {
                    "view_id": "github",
                    "action_id": action,
                    "row_id": row_id,
                    "context": {
                        "cwd": root.to_string_lossy(),
                        "repo_root": root.to_string_lossy(),
                        "remotes": [{ "name": "origin", "url": "https://github.com/owner/repo.git" }]
                    }
                }
            })
        };
        let timeout = Duration::from_secs(1);
        let closed = close_row_with_timeout(&params("close", "pr-1"), timeout);
        assert_eq!(closed["effects"][0]["type"], "notice");
        assert_eq!(closed["effects"][0]["tone"], "error");
        assert_eq!(
            closed["effects"][0]["text"],
            "Close failed: gh timed out after 1s"
        );
        assert!(
            !closed.to_string().contains("ghp_TIMEOUTSECRET"),
            "{closed}"
        );

        let merged = merge_row_with_timeout(&params("merge", "pr-1"), timeout);
        assert_eq!(merged["effects"][0]["type"], "notice");
        assert_eq!(merged["effects"][0]["tone"], "error");
        assert_eq!(
            merged["effects"][0]["text"],
            "Merge failed: gh timed out after 1s"
        );
        assert!(
            !merged.to_string().contains("ghp_TIMEOUTSECRET"),
            "{merged}"
        );

        for row_id in ["pr-2", "issue-20"] {
            let reopened = reopen_row_with_timeout(&params("reopen", row_id), timeout);
            assert_eq!(reopened["effects"][0]["type"], "notice");
            assert_eq!(reopened["effects"][0]["tone"], "error");
            assert!(
                reopened["effects"][0]["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("Reopen failed:"),
                "{reopened}"
            );
            assert!(
                !reopened.to_string().contains("ghp_TIMEOUTSECRET"),
                "{reopened}"
            );
        }
    }

    #[test]
    fn choice_budgets_keep_current_state_choices() {
        let labels = vec!["bug".to_string(), "docs".to_string()];
        let repo_labels = vec!["bug".to_string(), "docs".to_string(), "help".to_string()];
        let full = labels_action("pr", 1, &labels, Some(&repo_labels), usize::MAX);
        let offered: Vec<&str> = full["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|choice| choice["label"].as_str().unwrap())
            .collect();
        assert_eq!(offered, ["bug", "docs", "help"]);
        let tiny = labels_action("pr", 1, &labels, Some(&repo_labels), 0);
        let choices = tiny["choices"].as_array().unwrap();
        assert_eq!(choices.len(), 2);
        assert_eq!(choices[0]["label"], "bug");
        assert_eq!(choices[0]["subtitle"], "current");
        assert_eq!(choices[1]["label"], "docs");
        assert_eq!(choices[1]["subtitle"], "current");

        let assignees = vec!["bob".to_string()];
        let repo_assignees = vec!["alice".to_string(), "bob".to_string()];
        let full = assignees_action("pr", 1, &assignees, Some(&repo_assignees), usize::MAX);
        let offered: Vec<&str> = full["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|choice| choice["label"].as_str().unwrap())
            .collect();
        assert_eq!(offered, ["bob", "alice"]);
        let tiny = assignees_action("pr", 1, &assignees, Some(&repo_assignees), 0);
        let choices = tiny["choices"].as_array().unwrap();
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0]["label"], "bob");
        assert_eq!(choices[0]["subtitle"], "current");

        let milestones = vec![MilestoneOption {
            title: "v1".into(),
            state: "open".into(),
        }];
        let full = milestone_action("pr", 1, Some("legacy"), Some(&milestones), usize::MAX);
        let offered: Vec<&str> = full["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|choice| choice["label"].as_str().unwrap())
            .collect();
        assert_eq!(offered, ["legacy", "v1"]);
        let tiny = milestone_action("pr", 1, Some("legacy"), Some(&milestones), 0);
        let choices = tiny["choices"].as_array().unwrap();
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0]["label"], "legacy");
        assert_eq!(choices[0]["subtitle"], "current");
    }

    #[test]
    fn single_choice_drop_does_not_cost_a_current_choice() {
        let edge_choice = json!({
            "id": "a:0123456789abcdef",
            "label": "candidate",
            "confirm": { "title": "Set it?", "danger": false }
        });
        let current_choice = json!({
            "id": "r:fedcba9876543210",
            "label": "current",
            "subtitle": "current",
            "confirm": { "title": "Unset it?", "danger": false }
        });
        let choice_len = serde_json::to_string(&edge_choice).unwrap().len();
        let mut view = json!({
            "id": "github",
            "title": "",
            "groups": [{
                "id": "group",
                "title": "Group",
                "rows": [
                    {
                        "id": "row-edge",
                        "title": "Edge",
                        "actions": [{
                            "id": "labels",
                            "label": "Labels",
                            "choices": [edge_choice]
                        }]
                    },
                    {
                        "id": "row-current",
                        "title": "Current",
                        "actions": [{
                            "id": "labels",
                            "label": "Labels",
                            "choices": [current_choice]
                        }]
                    }
                ]
            }]
        });
        let target_len = VIEW_RESPONSE_BUDGET_BYTES + choice_len + 1;
        let base_len = serde_json::to_string(&view).unwrap().len();
        view["title"] = json!("p".repeat(target_len - base_len));
        assert_eq!(serde_json::to_string(&view).unwrap().len(), target_len);
        let bounded = enforce_view_budget(view);
        let rows = bounded["groups"][0]["rows"].as_array().unwrap();
        assert!(rows[0]["actions"][0].get("choices").is_none(), "{bounded}");
        assert!(
            rows[1]["actions"][0]["choices"].is_array(),
            "dropping a lone edge choice overcharged the current choice: {bounded}"
        );
        assert!(serde_json::to_string(&bounded).unwrap().len() <= VIEW_RESPONSE_BUDGET_BYTES);
    }

    #[test]
    fn label_badges_respect_the_row_badge_budget() {
        let labels: Vec<String> = ["a", "b", "c", "d"]
            .iter()
            .map(|name| name.to_string())
            .collect();
        let texts = |badges: Vec<Value>| -> Vec<String> {
            badges
                .iter()
                .map(|badge| badge["text"].as_str().unwrap().to_string())
                .collect()
        };
        assert!(label_badges(&labels, 0).is_empty());
        assert_eq!(texts(label_badges(&labels, 1)), ["+4"]);
        assert_eq!(texts(label_badges(&labels, 2)), ["a", "+3"]);
        assert_eq!(texts(label_badges(&labels, 3)), ["a", "b", "+2"]);
        assert_eq!(texts(label_badges(&labels, 4)), ["a", "b", "c", "+1"]);
    }
}
