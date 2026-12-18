use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContributionType {
    Page,
    Widget,
    Panel,
    SidebarEntry,
    ProjectCard,
    StatusIndicator,
    Action,
    SettingsPanel,
}

impl ContributionType {
    /// Whether `placement.page` is required for this contribution type.
    ///
    /// Actions are exempt: V3 §8.1 places them in the command palette, which
    /// has no page. The page requirement is a V2 page-renderer leftover, and
    /// demanding one would force a palette action to name a surface it is
    /// never drawn on.
    fn requires_page(self) -> bool {
        matches!(self, ContributionType::Widget | ContributionType::Panel)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Placement {
    #[serde(default)]
    pub page: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshStrategy {
    #[default]
    OnDemand,
    OnFocus,
    Interval,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Refresh {
    #[serde(default)]
    pub strategy: RefreshStrategy,
    #[serde(default)]
    pub seconds: Option<u32>,
}

impl Default for Refresh {
    fn default() -> Self {
        Self {
            strategy: RefreshStrategy::OnDemand,
            seconds: None,
        }
    }
}

fn default_priority() -> i64 {
    100
}

// ---------------------------------------------------------------- V3 types

/// A fact contribution (V3 spec §8.1): merged into picker rows by the host.
/// `subtitle_parts` / `detail_parts` are joined by the caller (Lua does the
/// join only — no computation).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FactContribution {
    pub id: String,
    #[serde(default)]
    pub subtitle_parts: Vec<String>,
    #[serde(default)]
    pub detail_parts: Vec<String>,
    #[serde(default = "default_priority")]
    pub priority: i64,
}

impl Default for FactContribution {
    fn default() -> Self {
        Self {
            id: String::new(),
            subtitle_parts: Vec::new(),
            detail_parts: Vec::new(),
            priority: default_priority(),
        }
    }
}

/// One line of a section contribution: `{ label, value, status? }`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SectionLine {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<SectionStatus>,
}

/// Status marker on a section line (serde lowercase: `ok` | `warning` | `error`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SectionStatus {
    Ok,
    Warning,
    Error,
}

/// A section contribution (V3 spec §8.1): rendered into the status pane's
/// `EXTENSIONS` area by the host text renderer, ordered by priority.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SectionContribution {
    pub id: String,
    pub title: String,
    #[serde(default = "default_priority")]
    pub priority: i64,
    #[serde(default)]
    pub lines: Vec<SectionLine>,
}

/// Budget caps for the V3 contribution types, mirroring the V2 contribution
/// size rules (a single plugin can never flood the picker/status output).
pub const MAX_FACT_PARTS: usize = 32;
pub const MAX_SECTION_LINES: usize = 64;
pub const MAX_ACTIONS_PER_PLUGIN: usize = 32;
pub const MAX_CONTRIBUTION_STRING_BYTES: usize = 4096;

/// An action a plugin contributes to the command palette (V3 spec §8.1).
///
/// Unlike facts and sections this carries no payload to render: Rex owns the
/// palette, so a row needs an id to run and a title to show. Running it is a
/// `command.execute` with the same id.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ActionContribution {
    pub id: String,
    pub title: String,
    #[serde(default = "default_priority")]
    pub priority: i64,
    /// The declaring plugin. The host routes `command.execute` by it, and
    /// the palette can show where a row came from.
    #[serde(default)]
    pub plugin_id: String,
}

impl Default for ActionContribution {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            priority: default_priority(),
            plugin_id: String::new(),
        }
    }
}

impl ActionContribution {
    pub fn validate(&self) -> Result<(), ContributionError> {
        if !is_valid_contribution_id(&self.id) {
            return Err(ContributionError::InvalidId(self.id.clone()));
        }
        if self.title.trim().is_empty() {
            return Err(ContributionError::EmptyTitle(self.id.clone()));
        }
        if self.title.len() > MAX_CONTRIBUTION_STRING_BYTES {
            return Err(ContributionError::LimitExceeded(format!(
                "action {} title exceeds {MAX_CONTRIBUTION_STRING_BYTES} bytes",
                self.id
            )));
        }
        Ok(())
    }
}

impl FactContribution {
    pub fn validate(&self) -> Result<(), ContributionError> {
        if !is_valid_contribution_id(&self.id) {
            return Err(ContributionError::InvalidId(self.id.clone()));
        }
        if self.subtitle_parts.len() + self.detail_parts.len() > MAX_FACT_PARTS {
            return Err(ContributionError::LimitExceeded(format!(
                "fact {} exceeds {} total parts",
                self.id, MAX_FACT_PARTS
            )));
        }
        for part in self.subtitle_parts.iter().chain(&self.detail_parts) {
            if part.len() > MAX_CONTRIBUTION_STRING_BYTES {
                return Err(ContributionError::LimitExceeded(format!(
                    "fact {} part exceeds {MAX_CONTRIBUTION_STRING_BYTES} bytes",
                    self.id
                )));
            }
        }
        Ok(())
    }
}

impl SectionContribution {
    pub fn validate(&self) -> Result<(), ContributionError> {
        if !is_valid_contribution_id(&self.id) {
            return Err(ContributionError::InvalidId(self.id.clone()));
        }
        if self.title.trim().is_empty() {
            return Err(ContributionError::EmptyTitle(self.id.clone()));
        }
        if self.lines.len() > MAX_SECTION_LINES {
            return Err(ContributionError::LimitExceeded(format!(
                "section {} exceeds {MAX_SECTION_LINES} lines",
                self.id
            )));
        }
        for line in &self.lines {
            for text in [&line.label, &line.value] {
                if text.len() > MAX_CONTRIBUTION_STRING_BYTES {
                    return Err(ContributionError::LimitExceeded(format!(
                        "section {} line exceeds {MAX_CONTRIBUTION_STRING_BYTES} bytes",
                        self.id
                    )));
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Visibility {
    pub hidden: bool,
    pub pages: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContributionLifecycle {
    #[default]
    Active,
    Hidden,
    Disabled,
}

impl ContributionLifecycle {
    pub fn as_str(self) -> &'static str {
        match self {
            ContributionLifecycle::Active => "active",
            ContributionLifecycle::Hidden => "hidden",
            ContributionLifecycle::Disabled => "disabled",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Contribution {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: ContributionType,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub placement: Option<Placement>,
    #[serde(default = "default_priority")]
    pub priority: i64,
    #[serde(default)]
    pub refresh: Refresh,
    #[serde(default)]
    pub visibility: Visibility,
    #[serde(default)]
    pub lifecycle: ContributionLifecycle,
}

#[derive(Debug, Error, Clone, PartialEq)]
pub enum ContributionError {
    #[error("invalid contribution id: {0}")]
    InvalidId(String),
    #[error("empty title for contribution {0}")]
    EmptyTitle(String),
    #[error("placement.page is required for {kind:?} contribution {id}")]
    MissingPlacement { id: String, kind: ContributionType },
    #[error("interval refresh for {0} requires positive refresh.seconds")]
    InvalidRefresh(String),
    #[error("invalid visibility for contribution {0}: pages must be non-empty")]
    InvalidVisibility(String),
    #[error("contribution {0} exceeds budget limits")]
    LimitExceeded(String),
}

impl Contribution {
    pub fn validate(&self) -> Result<(), ContributionError> {
        if !is_valid_contribution_id(&self.id) {
            return Err(ContributionError::InvalidId(self.id.clone()));
        }

        if self.title.trim().is_empty() {
            return Err(ContributionError::EmptyTitle(self.id.clone()));
        }

        let page = self
            .placement
            .as_ref()
            .and_then(|p| p.page.as_deref())
            .map(str::trim)
            .filter(|p| !p.is_empty());
        if page.is_none() && self.kind.requires_page() {
            return Err(ContributionError::MissingPlacement {
                id: self.id.clone(),
                kind: self.kind,
            });
        }

        if self.visibility.pages.iter().any(|p| p.trim().is_empty()) {
            return Err(ContributionError::InvalidVisibility(self.id.clone()));
        }

        if self.refresh.strategy == RefreshStrategy::Interval {
            match self.refresh.seconds {
                Some(secs) if secs > 0 => {}
                _ => return Err(ContributionError::InvalidRefresh(self.id.clone())),
            }
        }

        Ok(())
    }
}

/// `^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$`
fn is_valid_contribution_id(id: &str) -> bool {
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    let rest: Vec<char> = chars.collect();
    if rest.len() > 127 {
        return false;
    }
    rest.iter()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Validates each contribution and rejects duplicate ids within the batch
/// (`ContributionError::InvalidId("duplicate id: <id>")`).
pub fn validate_contributions(items: &[Contribution]) -> Result<(), ContributionError> {
    let mut seen = HashSet::with_capacity(items.len());
    for item in items {
        item.validate()?;
        if !seen.insert(item.id.as_str()) {
            return Err(ContributionError::InvalidId(format!(
                "duplicate id: {}",
                item.id
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn contribution_id_boundary_cases() {
        assert!(is_valid_contribution_id("a"));
        assert!(is_valid_contribution_id("Git.Status"));
        assert!(is_valid_contribution_id(&"a".repeat(128)));
        assert!(!is_valid_contribution_id(&"a".repeat(129)));
        assert!(!is_valid_contribution_id(""));
        assert!(!is_valid_contribution_id("-a"));
        assert!(!is_valid_contribution_id("a b"));
    }

    #[test]
    fn fact_contribution_serde_roundtrip_and_defaults() {
        let raw = json!({
            "id": "git.status_line",
            "subtitle_parts": ["main", "modified"],
            "detail_parts": ["2 repos"],
            "priority": 50
        });
        let fact: FactContribution = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(fact.subtitle_parts, ["main", "modified"]);
        assert_eq!(fact.detail_parts, ["2 repos"]);
        assert_eq!(fact.priority, 50);
        let out = serde_json::to_value(&fact).unwrap();
        assert_eq!(out, raw);

        // Minimal payload: parts default to empty, priority to 100.
        let minimal: FactContribution =
            serde_json::from_value(json!({"id": "x.fact"})).unwrap();
        assert!(minimal.subtitle_parts.is_empty());
        assert!(minimal.detail_parts.is_empty());
        assert_eq!(minimal.priority, 100);
        assert_eq!(serde_json::to_value(&minimal).unwrap()["priority"], 100);
        assert!(minimal.validate().is_ok());
    }

    #[test]
    fn section_contribution_serde_roundtrip_and_status_lowercase() {
        let raw = json!({
            "id": "docker.containers",
            "title": "Docker",
            "priority": 20,
            "lines": [
                { "label": "running", "value": "3", "status": "ok" },
                { "label": "stopped", "value": "1", "status": "warning" },
                { "label": "dead", "value": "0", "status": "error" },
                { "label": "note", "value": "no compose file" }
            ]
        });
        let section: SectionContribution = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(section.lines[0].status, Some(SectionStatus::Ok));
        assert_eq!(section.lines[1].status, Some(SectionStatus::Warning));
        assert_eq!(section.lines[2].status, Some(SectionStatus::Error));
        assert_eq!(section.lines[3].status, None);
        let out = serde_json::to_value(&section).unwrap();
        assert_eq!(out, raw, "status must serialize lowercase and omit None");
        assert!(section.validate().is_ok());
    }

    #[test]
    fn new_contribution_types_enforce_budget_and_id_rules() {
        let too_many_parts = FactContribution {
            id: "big.fact".into(),
            subtitle_parts: vec![String::new(); MAX_FACT_PARTS + 1],
            detail_parts: Vec::new(),
            priority: 1,
        };
        assert!(matches!(
            too_many_parts.validate(),
            Err(ContributionError::LimitExceeded(_))
        ));

        let bad_id = FactContribution {
            id: "-bad".into(),
            ..Default::default()
        };
        assert!(matches!(bad_id.validate(), Err(ContributionError::InvalidId(_))));

        let oversized = SectionContribution {
            id: "big.section".into(),
            title: "T".into(),
            priority: 1,
            lines: vec![
                SectionLine {
                    label: "l".into(),
                    value: "v".repeat(MAX_CONTRIBUTION_STRING_BYTES + 1),
                    status: None,
                }
            ],
        };
        assert!(matches!(
            oversized.validate(),
            Err(ContributionError::LimitExceeded(_))
        ));

        let empty_title = SectionContribution {
            id: "empty.title".into(),
            title: "  ".into(),
            priority: 1,
            lines: Vec::new(),
        };
        assert!(matches!(
            empty_title.validate(),
            Err(ContributionError::EmptyTitle(_))
        ));
    }
}
