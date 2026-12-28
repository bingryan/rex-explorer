//! Plugin API v2 view types (`.omc/plans/plugin-api-v2.md`).
//!
//! A v2 plugin declares views in its manifest (`[[plugin.views]]`) and serves
//! them through `ui.get_view`. The host renders the returned rows itself and
//! routes row/toolbar action clicks back through `command.execute`, whose
//! result may carry host-validated effects.

use serde::{Deserialize, Serialize};

/// Maximum rows rendered for one view across all groups.
pub const MAX_VIEW_ROWS: usize = 300;
/// Maximum actions on one row (also caps the view toolbar).
pub const MAX_VIEW_ACTIONS: usize = 10;
/// Maximum badges on one row.
pub const MAX_VIEW_BADGES_PER_ROW: usize = 12;
/// Maximum characters in a view/group/row/action title.
pub const MAX_VIEW_TITLE_CHARS: usize = 300;
/// Maximum characters in any other string.
pub const MAX_VIEW_STRING_CHARS: usize = 200;
/// Maximum characters in any id (`[A-Za-z0-9._:-]`).
pub const MAX_VIEW_ID_CHARS: usize = 128;
/// Minimum allowed background refresh interval.
pub const MIN_VIEW_REFRESH_SECS: u64 = 30;
/// Default background refresh interval.
pub const DEFAULT_VIEW_REFRESH_SECS: u64 = 120;
/// Maximum choices offered by one action picker dialog.
pub const MAX_ACTION_CHOICES: usize = 50;

/// Single-character keys bound by the panel itself; plugin actions may not
/// bind them.
pub const RESERVED_ACTION_KEYS: &[char] = &[
    'n', 't', 'f', 'r', 's', 'm', 'j', 'k', '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '\r',
    '\n', '\u{1b}',
];

/// Named keys bound by the panel itself (matched case-insensitively).
const RESERVED_ACTION_KEY_NAMES: &[&str] =
    &["enter", "escape", "esc", "pageup", "pagedown", "up", "down"];

/// True when a plugin action key collides with a host-bound panel key.
pub fn is_reserved_action_key(key: &str) -> bool {
    let mut chars = key.chars();
    if let Some(ch) = chars.next()
        && chars.next().is_none()
    {
        return RESERVED_ACTION_KEYS.contains(&ch);
    }
    let key = key.trim();
    RESERVED_ACTION_KEY_NAMES
        .iter()
        .any(|name| name.eq_ignore_ascii_case(key))
}

/// `[A-Za-z0-9._:-]{1,128}`
pub fn is_valid_view_id(id: &str) -> bool {
    let mut count = 0usize;
    for ch in id.chars() {
        count += 1;
        if count > MAX_VIEW_ID_CHARS {
            return false;
        }
        if !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ':' | '-')) {
            return false;
        }
    }
    count > 0
}

fn default_refresh_secs() -> u64 {
    DEFAULT_VIEW_REFRESH_SECS
}

/// One `[[plugin.views]]` manifest entry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ViewDeclaration {
    pub id: String,
    pub title: String,
    #[serde(default = "default_refresh_secs")]
    pub refresh_secs: u64,
}

impl ViewDeclaration {
    /// Validates the id, the non-empty title, and the refresh interval
    /// (`>= MIN_VIEW_REFRESH_SECS`).
    pub fn validate(&self) -> Result<(), String> {
        if !is_valid_view_id(&self.id) {
            return Err(format!("invalid view id: {}", self.id));
        }
        if self.title.trim().is_empty() {
            return Err(format!("empty title for view {}", self.id));
        }
        if self.refresh_secs < MIN_VIEW_REFRESH_SECS {
            return Err(format!(
                "view {} refresh_secs {} is below the {MIN_VIEW_REFRESH_SECS}s minimum",
                self.id, self.refresh_secs
            ));
        }
        Ok(())
    }
}

/// Badge tone (`ok | warn | error | muted | accent`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViewTone {
    Ok,
    Warn,
    Error,
    #[default]
    Muted,
    Accent,
}

impl ViewTone {
    pub fn as_str(self) -> &'static str {
        match self {
            ViewTone::Ok => "ok",
            ViewTone::Warn => "warn",
            ViewTone::Error => "error",
            ViewTone::Muted => "muted",
            ViewTone::Accent => "accent",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ViewBadge {
    pub text: String,
    #[serde(default)]
    pub tone: ViewTone,
}

/// Confirmation dialog asked before a view action runs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActionConfirm {
    pub title: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub danger: bool,
}

/// Text input dialog asked before a view action runs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActionInput {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

/// One choice of a picker dialog asked before a view action runs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActionChoice {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<ActionConfirm>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ViewAction {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<ActionConfirm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<ActionInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<ActionChoice>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ViewRow {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub badges: Vec<ViewBadge>,
    #[serde(default)]
    pub actions: Vec<ViewAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ViewGroup {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub rows: Vec<ViewRow>,
}

/// One `ui.get_view` result.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct View {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub toolbar: Vec<ViewAction>,
    #[serde(default)]
    pub groups: Vec<ViewGroup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_text: Option<String>,
}

/// One declared view of a plugin, as the host knows it before any fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledView {
    pub plugin_id: String,
    pub declaration: ViewDeclaration,
}

/// Context the host resolves for the focused terminal pane.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ViewContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub common_git_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default)]
    pub remotes: Vec<ViewRemote>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ViewRemote {
    pub name: String,
    pub url: String,
}

/// `args` of a `command.execute` invocation for a view action.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ViewActionArgs {
    pub view_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_id: Option<String>,
    pub action_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice_id: Option<String>,
    #[serde(default)]
    pub context: ViewContext,
}

/// Where a `run_in_pane` effect places the spawned process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanePlacement {
    Split,
    Tab,
}

/// One host effect requested by a view action result. Every effect is
/// validated host-side before execution; invalid ones are dropped.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ViewEffect {
    Notice {
        text: String,
        #[serde(default)]
        tone: ViewTone,
    },
    OpenUrl {
        url: String,
    },
    RunInPane {
        argv: Vec<String>,
        cwd: String,
        label: String,
        placement: PanePlacement,
    },
    Refresh,
}

fn truncate_chars(value: &mut String, max: usize) {
    if value.chars().count() <= max {
        return;
    }
    *value = value.chars().take(max).collect();
}

impl View {
    /// Truncates strings and collections to the host limits and drops items
    /// with invalid ids (never fails). Returns one warning per dropped item so
    /// the host can log it.
    pub fn apply_limits(&mut self) -> Vec<String> {
        let mut warnings = Vec::new();
        if !is_valid_view_id(&self.id) {
            warnings.push(format!("view id dropped: invalid id {:?}", self.id));
            self.id = "view".to_string();
        }
        truncate_chars(&mut self.title, MAX_VIEW_TITLE_CHARS);
        for text in [&mut self.empty_text, &mut self.error_text]
            .into_iter()
            .flatten()
        {
            truncate_chars(text, MAX_VIEW_STRING_CHARS);
        }
        if self.toolbar.len() > MAX_VIEW_ACTIONS {
            warnings.push(format!(
                "view {} toolbar truncated to {MAX_VIEW_ACTIONS} actions",
                self.id
            ));
            self.toolbar.truncate(MAX_VIEW_ACTIONS);
        }
        self.toolbar
            .retain_mut(|action| apply_action_limits(action, &mut warnings, &self.id));

        let mut total_rows = 0usize;
        for group in &mut self.groups {
            if !is_valid_view_id(&group.id) {
                warnings.push(format!(
                    "view {}: group dropped for invalid id {:?}",
                    self.id, group.id
                ));
                group.rows.clear();
                continue;
            }
            truncate_chars(&mut group.title, MAX_VIEW_TITLE_CHARS);
            let mut kept = Vec::with_capacity(group.rows.len().min(MAX_VIEW_ROWS));
            for mut row in std::mem::take(&mut group.rows) {
                if total_rows >= MAX_VIEW_ROWS {
                    warnings.push(format!(
                        "view {} truncated to {MAX_VIEW_ROWS} rows",
                        self.id
                    ));
                    break;
                }
                if !is_valid_view_id(&row.id) {
                    warnings.push(format!(
                        "view {}: row dropped for invalid id {:?}",
                        self.id, row.id
                    ));
                    continue;
                }
                truncate_chars(&mut row.title, MAX_VIEW_TITLE_CHARS);
                if let Some(subtitle) = &mut row.subtitle {
                    truncate_chars(subtitle, MAX_VIEW_STRING_CHARS);
                }
                if row.badges.len() > MAX_VIEW_BADGES_PER_ROW {
                    row.badges.truncate(MAX_VIEW_BADGES_PER_ROW);
                }
                for badge in &mut row.badges {
                    truncate_chars(&mut badge.text, MAX_VIEW_STRING_CHARS);
                }
                if row.actions.len() > MAX_VIEW_ACTIONS {
                    row.actions.truncate(MAX_VIEW_ACTIONS);
                }
                row.actions
                    .retain_mut(|action| apply_action_limits(action, &mut warnings, &self.id));
                total_rows += 1;
                kept.push(row);
            }
            group.rows = kept;
        }
        self.groups.retain(|group| !group.rows.is_empty());
        warnings
    }
}

fn apply_action_limits(action: &mut ViewAction, warnings: &mut Vec<String>, view_id: &str) -> bool {
    if !is_valid_view_id(&action.id) {
        warnings.push(format!(
            "view {view_id}: action dropped for invalid id {:?}",
            action.id
        ));
        return false;
    }
    truncate_chars(&mut action.label, MAX_VIEW_STRING_CHARS);
    if let Some(key) = &mut action.key {
        if is_reserved_action_key(key) {
            warnings.push(format!(
                "view {view_id}: action {} key {:?} collides with a host key; key ignored",
                action.id, key
            ));
            action.key = None;
        } else {
            truncate_chars(key, MAX_VIEW_STRING_CHARS);
        }
    }
    if let Some(confirm) = &mut action.confirm {
        truncate_chars(&mut confirm.title, MAX_VIEW_TITLE_CHARS);
        truncate_chars(&mut confirm.detail, MAX_VIEW_STRING_CHARS);
    }
    if let Some(input) = &mut action.input {
        truncate_chars(&mut input.prompt, MAX_VIEW_STRING_CHARS);
        if let Some(default) = &mut input.default {
            truncate_chars(default, MAX_VIEW_STRING_CHARS);
        }
    }
    if let Some(choices) = &mut action.choices {
        for choice in choices.iter_mut() {
            truncate_chars(&mut choice.id, MAX_VIEW_ID_CHARS);
            truncate_chars(&mut choice.label, MAX_VIEW_STRING_CHARS);
            if let Some(subtitle) = &mut choice.subtitle {
                truncate_chars(subtitle, MAX_VIEW_STRING_CHARS);
            }
            if let Some(confirm) = &mut choice.confirm {
                truncate_chars(&mut confirm.title, MAX_VIEW_TITLE_CHARS);
                truncate_chars(&mut confirm.detail, MAX_VIEW_STRING_CHARS);
            }
        }
    }
    true
}
