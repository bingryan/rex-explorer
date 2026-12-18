use crate::output::{FactsRow, ProjectListing, RepositoryFact, SessionRef};
use rex_explorer_core::Project;
use rex_explorer_core::registry::Registry;
use rex_explorer_plugin_api::FactContribution;
use serde::Deserialize;
use uuid::Uuid;

/// Fact id the git official plugin uses for structured repository records
/// (mirrors `rex_explorer_official_plugins::git::REPOSITORIES_FACT_ID`; the
/// CLI cannot depend on that crate, so the contract is the string).
///
/// Each `detail_part` of this fact is a JSON object
/// `{"name","branch","dirty","ahead","behind"}`. The fact is excluded from the
/// merged `subtitle_parts` / `detail_parts` and merged into `repositories`
/// instead (see `docs/cli-json.md`).
pub const REPOSITORIES_FACT_ID: &str = "git.repo_status";

/// One parsed `git.repositories` detail part.
#[derive(Debug, Clone, Deserialize)]
struct RepositoryRecord {
    name: String,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    dirty: Option<u64>,
    #[serde(default)]
    ahead: Option<u64>,
    #[serde(default)]
    behind: Option<u64>,
}

/// Register a project. Idempotent on path (dup returns existing).
pub fn add(
    registry: &Registry,
    path: &std::path::Path,
    name: Option<String>,
) -> rex_explorer_core::Result<Project> {
    registry.register(path, name)
}

pub fn remove(registry: &Registry, id: &Uuid) -> rex_explorer_core::Result<()> {
    registry.remove(*id)
}

pub fn rename(
    registry: &Registry,
    name_or_id: &str,
    new_name: &str,
) -> rex_explorer_core::Result<Project> {
    let project = resolve(registry, name_or_id)?;
    registry.rename(project.id, new_name)
}

pub fn list(registry: &Registry) -> rex_explorer_core::Result<Vec<Project>> {
    registry.list()
}

pub fn list_json(registry: &Registry) -> rex_explorer_core::Result<String> {
    list_json_with_facts(registry, None)
}

/// `list --format json` [--facts].
///
/// `facts` is `None` without the flag: every row serializes exactly as before
/// (byte-identical contract). With facts, `Some` holds one entry per project
/// in listing order; each merges that project's fact contributions into
/// `facts: { subtitle_parts, detail_parts }`.
pub fn list_json_with_facts(
    registry: &Registry,
    facts: Option<&[Vec<FactContribution>]>,
) -> rex_explorer_core::Result<String> {
    let projects = registry.list()?;
    let listings: Vec<ProjectListing<'_>> = projects
        .iter()
        .enumerate()
        .map(|(index, p)| {
            let open = registry
                .resolve_active(p.id)
                .ok()
                .flatten()
                .map(|label| SessionRef {
                    session_label: label,
                });
            ProjectListing {
                project: p,
                open,
                facts: facts
                    .map(|all| merge_facts(all.get(index).map(Vec::as_slice).unwrap_or_default())),
                repositories: facts.map(|all| {
                    let contributed = all.get(index).map(Vec::as_slice).unwrap_or_default();
                    merge_repositories(
                        registry
                            .repositories_for(p.id)
                            .unwrap_or_default()
                            .iter()
                            .map(RepositoryFact::from_repository)
                            .collect(),
                        contributed,
                    )
                }),
            }
        })
        .collect();
    serde_json::to_string_pretty(&listings).map_err(rex_explorer_core::Error::Serde)
}

/// Merges one project's fact contributions into picker-row fragments.
///
/// Order is priority ascending then contribution id, so identical priorities
/// merge deterministically. `subtitle_parts` and `detail_parts` keep their
/// per-contribution order within a fact and concatenate across facts.
/// [`REPOSITORIES_FACT_ID`] is not a display fragment: it feeds
/// [`merge_repositories`] and is skipped here.
pub fn merge_facts(facts: &[FactContribution]) -> FactsRow {
    let mut ordered: Vec<&FactContribution> = facts.iter().collect();
    ordered.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
    let mut row = FactsRow::default();
    for fact in ordered {
        if fact.id == REPOSITORIES_FACT_ID {
            continue;
        }
        row.subtitle_parts
            .extend(fact.subtitle_parts.iter().cloned());
        row.detail_parts.extend(fact.detail_parts.iter().cloned());
    }
    row
}

/// Merges the `repositories` array of one `list --facts` row.
///
/// Registry rows (no git probe, name only) are the base. Every record of the
/// git plugin's [`REPOSITORIES_FACT_ID`] fact then fills `branch` / `dirty` /
/// `ahead` / `behind` on the registry row with a matching directory name, and
/// repository roots the registry does not know (e.g. a monorepo whose project
/// root is a Git work tree) are appended after them. Malformed detail parts
/// are ignored, never fatal.
pub fn merge_repositories(
    registry: Vec<RepositoryFact>,
    facts: &[FactContribution],
) -> Vec<RepositoryFact> {
    let probed: Vec<RepositoryFact> = facts
        .iter()
        .filter(|fact| fact.id == REPOSITORIES_FACT_ID)
        .flat_map(|fact| fact.detail_parts.iter())
        .filter_map(|part| serde_json::from_str::<RepositoryRecord>(part).ok())
        .filter(|record| !record.name.is_empty())
        .map(|record| {
            RepositoryFact::new(
                record.name,
                record.branch,
                record.dirty,
                record.ahead,
                record.behind,
            )
        })
        .collect();
    if probed.is_empty() {
        return registry;
    }

    let mut out: Vec<RepositoryFact> = Vec::with_capacity(registry.len().max(probed.len()));
    let mut matched: Vec<bool> = vec![false; probed.len()];
    for mut row in registry {
        if let Some(index) = probed
            .iter()
            .enumerate()
            .find(|(index, probe)| !matched[*index] && probe.name == row.name)
            .map(|(index, _)| index)
        {
            matched[index] = true;
            let probe = probed[index].clone();
            row.branch = probe.branch;
            row.dirty = probe.dirty;
            row.ahead = probe.ahead;
            row.behind = probe.behind;
        }
        out.push(row);
    }
    out.extend(
        probed
            .into_iter()
            .enumerate()
            .filter(|(index, _)| !matched[*index])
            .map(|(_, probe)| probe),
    );
    out
}

pub fn search(registry: &Registry, term: &str) -> rex_explorer_core::Result<Vec<Project>> {
    let term = term.to_lowercase();
    Ok(registry
        .list()?
        .into_iter()
        .filter(|p| {
            p.name.to_lowercase().contains(&term)
                || p.description
                    .as_deref()
                    .is_some_and(|d| d.to_lowercase().contains(&term))
        })
        .collect())
}

/// Resolve a project by exact name or exact ID string. Ambiguous or
/// unknown inputs error — no substring guessing.
pub fn resolve(registry: &Registry, name_or_id: &str) -> rex_explorer_core::Result<Project> {
    registry
        .list()?
        .into_iter()
        .find(|p| p.name == name_or_id || p.id.to_string() == name_or_id)
        .ok_or_else(|| rex_explorer_core::Error::NotFound(name_or_id.to_string()))
}

/// Scan configured roots, returning candidates with registration flags.
pub fn discover(
    registry: &Registry,
    config: &rex_explorer_core::config::DiscoveryConfig,
) -> rex_explorer_core::Result<Vec<rex_explorer_core::discovery::DiscoveredProject>> {
    rex_explorer_core::discovery::scan_registered(config, registry)
}

/// Open a project by name or ID: verify path, update last_opened_at.
/// Spawning (cd + shell / Rex session) is the caller's job (spec §12.1).
pub fn open(registry: &Registry, name_or_id: &str) -> rex_explorer_core::Result<Project> {
    let project = &resolve(registry, name_or_id)?;

    if !project.root_path.is_dir() {
        return Err(rex_explorer_core::Error::PathNotFound(
            project.root_path.clone(),
        ));
    }
    let id = project.id;
    registry.touch_opened(id)?;
    registry.get(id)
}

pub fn favorite(registry: &Registry, id: &Uuid, fav: bool) -> rex_explorer_core::Result<()> {
    registry.set_favorite(*id, fav)
}
