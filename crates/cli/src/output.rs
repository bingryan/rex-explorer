//! Typed JSON output for CLI subcommands (V3 contract, spec §6.2).
//!
//! The JSON emitted by `--format json` is the machine interface consumed by
//! the Rex Lua adapter via `rex.json.decode`: field names are the contract —
//! stable, lowercase snake_case. The full schema is documented in
//! `docs/cli-json.md`.
//!
//! Rules (relied on by the Lua side):
//! - success: exit 0, stdout is exactly one parseable JSON document
//! - failure: nonzero exit, human-readable error on stderr
//! - optional values are `null`, never omitted — key sets are fixed

use anyhow::Result;
use rex_explorer_core::Project;
use serde::Serialize;

/// Print a typed value as the JSON output of a subcommand (pretty, stdout).
pub fn print_json<T: Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// Success record for mutations that have no natural record to print
/// (spec §6.2): `{"ok":true,"action":"...","id":"..."}`.
///
/// `id` is `null` when the action has no single target id (e.g. `refresh`).
#[derive(Debug, Serialize)]
pub struct MutationOk<'a> {
    pub ok: bool,
    pub action: &'a str,
    pub id: Option<&'a str>,
}

impl<'a> MutationOk<'a> {
    pub fn new(action: &'a str, id: Option<&'a str>) -> Self {
        Self {
            ok: true,
            action,
            id,
        }
    }
}

/// `list --format json` row (spec §6.2): the Project record flattened, plus
/// Rex-side facts the Lua picker reads.
#[derive(Debug, Serialize)]
pub struct ProjectListing<'a> {
    #[serde(flatten)]
    pub project: &'a Project,
    /// Stored session-label snapshot — NO liveness claim (spec §6.1):
    /// `null` = not open. The Lua side cross-checks live sessions at query
    /// time; an expired label is the caller's problem, never a crash.
    pub open: Option<SessionRef>,
    /// Merged fact contributions (V3 §6.2). Only present with `list --facts`;
    /// without the flag the key is omitted entirely so the pre-facts output
    /// stays byte-identical.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub facts: Option<FactsRow>,
    /// Registered repositories (spec §6.2). Only present with `list --facts`;
    /// sourced from the registry alone (no git probing), so `branch` / `dirty`
    /// / `ahead` / `behind` are `null` until Task 2.2's git facts land.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repositories: Option<Vec<RepositoryFact>>,
}

/// The `facts` member of a `list --facts` row: pre-joined string fragments,
/// ordered by (priority, id) across every contributing plugin. Lua does the
/// `join` only — never any computation (spec §6.2).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FactsRow {
    pub subtitle_parts: Vec<String>,
    pub detail_parts: Vec<String>,
}

/// One `repositories` entry on a `list --facts` row (spec §6.2 shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepositoryFact {
    pub name: String,
    pub branch: Option<String>,
    pub dirty: Option<u64>,
    pub ahead: Option<u64>,
    pub behind: Option<u64>,
}

impl RepositoryFact {
    /// Registry-only repository fact: directory basename, no git probes.
    pub fn from_repository(repository: &rex_explorer_core::Repository) -> Self {
        let name = repository
            .root_path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| repository.root_path.to_string_lossy().to_string());
        Self {
            name,
            branch: None,
            dirty: None,
            ahead: None,
            behind: None,
        }
    }

    /// Git-probed repository fact (the git plugin's structured fact). The
    /// name comes from the repository directory, matching
    /// [`from_repository`](Self::from_repository) so both sources merge.
    pub fn new(
        name: String,
        branch: Option<String>,
        dirty: Option<u64>,
        ahead: Option<u64>,
        behind: Option<u64>,
    ) -> Self {
        Self {
            name,
            branch,
            dirty,
            ahead,
            behind,
        }
    }
}

/// The `open` member of a `ProjectListing`.
#[derive(Debug, Serialize)]
pub struct SessionRef {
    pub session_label: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutation_ok_shape_is_stable() {
        let removed = MutationOk::new("remove", Some("prj-1"));
        assert_eq!(
            serde_json::to_string(&removed).unwrap(),
            r#"{"ok":true,"action":"remove","id":"prj-1"}"#
        );

        let refreshed = MutationOk::new("refresh", None);
        assert_eq!(
            serde_json::to_string(&refreshed).unwrap(),
            r#"{"ok":true,"action":"refresh","id":null}"#
        );
    }
}
