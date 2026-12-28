//! Native Rex dialog menus for the sidebar (Tab1 PROJECTS, Tab3 WORKTREES).
//!
//! The UI is a Rex picker/confirm/input dialog run through
//! `rex do --json --autostart=false -s <session> <action> --args <json>` on
//! a dedicated panel dialog thread. Dialogs can wait on the user for
//! minutes, so they never occupy the `ActionWorker` that serializes the
//! sidebar's other Rex actions. One dialog at a time; the panel loop guards
//! that. Registry writes (favorite/rename/remove) happen on this thread too
//! and the resulting effect is applied by the panel loop.

use std::path::{Path, PathBuf};

use rex_explorer_core::git::ignore::{self, IgnoreKind, IgnoreTarget};
use rex_explorer_core::git::repo::{RepoPath, locate_worktree};
use rex_explorer_core::registry::Registry;
use rex_explorer_plugin_api::manifest::validate_manifest_file;
use rex_explorer_plugin_api::view::{MAX_ACTION_CHOICES, is_valid_view_id};
use rex_explorer_storage::Database;
use serde_json::{Value, json};
use uuid::Uuid;

use super::*;

/// Tracks the panel dialog child so a pane exit or signal kills it instead of
/// joining the dialog thread for up to five minutes.
static ACTIVE_DIALOG: crate::rex_do::ActiveDialog = crate::rex_do::ActiveDialog::new();

/// Kill the in-flight dialog child, if any. Safe to call from a signal handler.
pub(crate) fn kill_active_dialog() {
    ACTIVE_DIALOG.cancel();
}

const PROJECT_GONE_NOTICE: &str = "project no longer registered";

/// Footer notice shown when the running adapter does not register the
/// dialog action yet (old config not reloaded).
pub(crate) const RELOAD_CONFIG_NOTICE: &str =
    "reload Rex config (`rex config reload`) to enable menus";
/// Footer notice when a second menu request arrives while one dialog waits.
pub(crate) const DIALOG_OPEN_NOTICE: &str = "a dialog is already open";

/// One-at-a-time guard for the panel's native menu dialogs.
pub(crate) struct MenuDialogState {
    open: bool,
}

impl MenuDialogState {
    pub(crate) fn new() -> Self {
        Self { open: false }
    }

    pub(crate) fn finish(&mut self) {
        self.open = false;
    }

    #[cfg(test)]
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    pub(crate) fn submit(
        &mut self,
        worker: &NativeMenuWorker,
        job: NativeMenuJob,
    ) -> Result<(), &'static str> {
        if self.open {
            return Err(DIALOG_OPEN_NOTICE);
        }
        if worker.submit(job) {
            self.open = true;
            Ok(())
        } else {
            Err("menu dialog unavailable")
        }
    }
}

/// Map a Tab1 project or repository row target to its native menu job.
pub(crate) fn project_menu_job_for_target(
    target: &PanelTarget,
    model: &PanelModel,
    registry: &Registry,
) -> Option<NativeMenuJob> {
    let project = match target {
        PanelTarget::SelectProject { name } | PanelTarget::ToggleProject { name } => name,
        PanelTarget::OpenRepo { project, .. } => project,
        _ => return None,
    };
    let favorite = model
        .projects
        .iter()
        .find(|entry| entry.name == *project)
        .map(|entry| entry.favorite)
        .unwrap_or(false);
    let id = registered_project(registry, project)?.id;
    Some(NativeMenuJob::Project {
        id,
        project: project.clone(),
        favorite,
    })
}

/// A repository and repository-relative path an ignore rule would target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileIgnoreTarget {
    pub repo_root: PathBuf,
    pub path: RepoPath,
}

/// Map a Files view row target to its native menu job. Every Files row gets a
/// menu; only rows that can be addressed in a Git work tree carry ignore
/// targets.
pub(crate) fn file_menu_job_for_target(
    target: &PanelTarget,
    model: &PanelModel,
) -> Option<NativeMenuJob> {
    let PanelTarget::File { rel, is_dir } = target else {
        return None;
    };
    let root = model.files.root.as_ref()?;
    let row = model.files.rows.iter().find(|row| &row.rel == rel)?;
    let ignore = if path_through_symlinked_dir(root, rel) {
        None
    } else {
        locate_file_ignore_target(root, row)
    };
    Some(NativeMenuJob::File {
        rel: rel.clone(),
        full_path: row.path.clone(),
        is_dir: *is_dir,
        is_symlink: row.is_symlink,
        ignored: row.ignored,
        ignore,
    })
}

/// Whether any directory between the tree root and `rel` is a symlink. A rule
/// for such a row would describe the link target rather than the path Git
/// tracks, so those rows get no ignore entries.
fn path_through_symlinked_dir(root: &std::path::Path, rel: &str) -> bool {
    let components: Vec<_> = std::path::Path::new(rel).components().collect();
    let mut prefix = PathBuf::new();
    for component in components.iter().take(components.len().saturating_sub(1)) {
        prefix.push(component.as_os_str());
        if let Ok(meta) = std::fs::symlink_metadata(root.join(&prefix))
            && meta.file_type().is_symlink()
        {
            return true;
        }
    }
    false
}

/// Resolve the repository containing the row itself and the row's path
/// relative to that repository. A symlink row belongs to the repository
/// containing the link, not the one its target points into.
fn locate_file_ignore_target(root: &std::path::Path, row: &FileRow) -> Option<FileIgnoreTarget> {
    let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let row_path = canonical_root.join(&row.rel);
    let probe = if row.is_symlink {
        row_path.parent()?
    } else {
        row_path.as_path()
    };
    let location = locate_worktree(probe)?;
    let repo_relative = row_path.strip_prefix(&location.root).ok()?;
    let path = RepoPath::new(repo_relative).ok()?;
    Some(FileIgnoreTarget {
        repo_root: location.root,
        path,
    })
}

/// Map a Tab3 worktree row target to its native menu job.
pub(crate) fn worktree_menu_job_for_target(
    target: &PanelTarget,
    model: &PanelModel,
) -> Option<NativeMenuJob> {
    let PanelTarget::OpenGitWorktree { repo } = target else {
        return None;
    };
    let GitHeader::Repository(info) = &model.git else {
        return None;
    };
    let worktree = info
        .worktrees
        .iter()
        .find(|worktree| &worktree.path == repo)?;
    let removable = !worktree.is_main
        && !worktree.is_current
        && worktree.locked.is_none()
        && worktree.prunable.is_none()
        && !worktree.missing
        && !worktree.summary_error
        && worktree.dirty_count == 0;
    Some(NativeMenuJob::Worktree {
        repo_root: info.root.clone(),
        path: worktree.path.clone(),
        name: worktree.name.clone(),
        removable,
    })
}

/// Map a Tab3 submodule row to its native menu job.
pub(crate) fn submodule_menu_job_for_target(
    target: &PanelTarget,
    model: &PanelModel,
) -> Option<NativeMenuJob> {
    let PanelTarget::SubmoduleMenu { repo, path } = target else {
        return None;
    };
    let GitHeader::Repository(info) = &model.git else {
        return None;
    };
    if &info.root != repo {
        return None;
    }
    let entry = info.submodules.iter().find(|entry| &entry.path == path)?;
    let full_path = info.root.join(&entry.path);
    let name = full_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| entry.name.clone());
    let initialized = entry.state
        != rex_explorer_core::git::submodule::SubmoduleState::Uninitialized
        && !entry.not_checked;
    Some(NativeMenuJob::Submodule {
        path: full_path,
        name,
        initialized,
    })
}

/// Map a Tab3 tag row to its native menu job.
pub(crate) fn tag_menu_job_for_target(
    target: &PanelTarget,
    model: &PanelModel,
) -> Option<NativeMenuJob> {
    let PanelTarget::TagMenu { repo, name, oid } = target else {
        return None;
    };
    let GitHeader::Repository(info) = &model.git else {
        return None;
    };
    if &info.root != repo {
        return None;
    }
    info.tags
        .iter()
        .find(|tag| &tag.name == name && &tag.oid == oid)?;
    Some(NativeMenuJob::Tag {
        repo_root: info.root.clone(),
        name: name.clone(),
        oid: oid.clone(),
    })
}

/// Map a Tab3 stash row to its native menu job.
pub(crate) fn stash_menu_job_for_target(
    target: &PanelTarget,
    model: &PanelModel,
) -> Option<NativeMenuJob> {
    let PanelTarget::StashMenu { repo, index, sha } = target else {
        return None;
    };
    let GitHeader::Repository(info) = &model.git else {
        return None;
    };
    if &info.root != repo {
        return None;
    }
    info.stashes
        .iter()
        .find(|row| row.index == *index && &row.sha == sha)?;
    Some(NativeMenuJob::Stash {
        repo_root: info.root.clone(),
        index: *index,
        sha: sha.clone(),
    })
}

/// Map a Tab3 branch row to its native menu job.
pub(crate) fn branch_menu_job_for_target(
    target: &PanelTarget,
    model: &PanelModel,
) -> Option<NativeMenuJob> {
    let GitHeader::Repository(info) = &model.git else {
        return None;
    };
    match target {
        PanelTarget::OpenGitCheckoutBranch { branch, .. } => {
            info.branches
                .iter()
                .find(|row| &row.name == branch && !row.remote && !row.current)?;
            let target = match info.head_kind {
                super::git_view::GitHeadKind::Branch => info.head.clone(),
                _ => "HEAD".to_string(),
            };
            Some(NativeMenuJob::Branch {
                repo_root: info.root.clone(),
                branch: branch.clone(),
                target,
            })
        }
        PanelTarget::BranchMenu {
            branch,
            remote,
            current,
            ..
        } => {
            info.branches.iter().find(|row| {
                &row.name == branch && row.remote == *remote && row.current == *current
            })?;
            Some(NativeMenuJob::BranchRow {
                repo_root: info.root.clone(),
                branch: branch.clone(),
                remote: *remote,
                current: *current,
            })
        }
        _ => None,
    }
}

/// One choice sent to the generic `explorer_pick` Lua action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PickItem {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) subtitle: Option<String>,
    pub(crate) icon: Option<String>,
    pub(crate) destructive: bool,
}

impl PickItem {
    fn plain(id: &str, title: &str) -> Self {
        Self {
            id: id.to_string(),
            title: title.to_string(),
            subtitle: None,
            icon: None,
            destructive: false,
        }
    }

    fn destructive(id: &str, title: &str) -> Self {
        Self {
            id: id.to_string(),
            title: title.to_string(),
            subtitle: None,
            icon: None,
            destructive: true,
        }
    }
}

pub(crate) fn project_menu_items(favorite: bool) -> Vec<PickItem> {
    vec![
        PickItem::plain("open", "Open"),
        PickItem::plain("open-files", "Open in Files View"),
        PickItem::plain(
            "favorite",
            if favorite {
                "Remove from Favorites"
            } else {
                "Add to Favorites"
            },
        ),
        PickItem::plain("rename", "Rename…"),
        PickItem::destructive("remove", "Remove Registration…"),
        PickItem::plain("cancel", "Cancel"),
    ]
}

pub(crate) fn branch_menu_items() -> Vec<PickItem> {
    vec![
        PickItem::plain("compare", "Compare with current…"),
        PickItem::plain("new", "New branch from here…"),
        PickItem::plain("rename", "Rename…"),
        PickItem::destructive("delete", "Delete…"),
        PickItem::plain("set-upstream", "Set upstream…"),
        PickItem::plain("merge", "Merge into current…"),
        PickItem::plain("rebase", "Rebase current onto…"),
        PickItem::plain("cancel", "Cancel"),
    ]
}

pub(crate) fn branch_row_menu_items(remote: bool, current: bool) -> Vec<PickItem> {
    if remote {
        return vec![
            PickItem::plain("new", "New branch from here…"),
            PickItem::plain("cancel", "Cancel"),
        ];
    }
    if current {
        return vec![
            PickItem::plain("new", "New branch from here…"),
            PickItem::plain("rename", "Rename…"),
            PickItem::plain("set-upstream", "Set upstream…"),
            PickItem::plain("cancel", "Cancel"),
        ];
    }
    branch_menu_items()
}

pub(crate) fn tag_menu_items() -> Vec<PickItem> {
    vec![
        PickItem::plain("open", "Open commit"),
        PickItem::plain("push", "Push tag…"),
        PickItem::destructive("delete", "Delete local tag"),
        PickItem::plain("cancel", "Cancel"),
    ]
}

pub(crate) fn stash_menu_items() -> Vec<PickItem> {
    vec![
        PickItem::plain("apply", "Apply"),
        PickItem::plain("pop", "Pop"),
        PickItem::destructive("drop", "Drop…"),
        PickItem::plain("branch", "Branch…"),
        PickItem::plain("cancel", "Cancel"),
    ]
}

/// Ignore-rule forms available for one Files row. An ignored row has nothing
/// left to add. A symlink row uses the literal file form (no trailing slash,
/// even when it points at a directory), because Git ignores the link itself.
pub(crate) fn file_ignore_options(
    path: &RepoPath,
    is_dir: bool,
    is_symlink: bool,
    ignored: bool,
) -> Vec<(IgnoreKind, String)> {
    if ignored {
        return Vec::new();
    }
    if is_symlink {
        return vec![(IgnoreKind::File, "This file".to_string())];
    }
    if is_dir {
        vec![(IgnoreKind::Folder, "This folder".to_string())]
    } else {
        let mut options = vec![(IgnoreKind::File, "This file".to_string())];
        if let Some(pattern) = ignore::ignore_pattern(path, IgnoreKind::Extension) {
            options.push((IgnoreKind::Extension, format!("All `{pattern}`")));
        }
        options
    }
}

fn file_ignore_options_for(
    ignore: Option<&FileIgnoreTarget>,
    is_dir: bool,
    is_symlink: bool,
    ignored: bool,
) -> Vec<(IgnoreKind, String)> {
    ignore
        .map(|target| file_ignore_options(&target.path, is_dir, is_symlink, ignored))
        .unwrap_or_default()
}

pub(crate) fn file_menu_items(
    path: Option<&RepoPath>,
    is_dir: bool,
    is_symlink: bool,
    ignored: bool,
) -> Vec<PickItem> {
    let mut items = vec![PickItem::plain("open", "Open")];
    let options = path
        .map(|path| file_ignore_options(path, is_dir, is_symlink, ignored))
        .unwrap_or_default();
    if !options.is_empty() {
        items.push(PickItem::plain("add-gitignore", "Add to .gitignore…"));
        items.push(PickItem::plain("add-exclude", "Add to local exclude…"));
    }
    items.push(PickItem::plain("copy-path", "Copy path"));
    items.push(PickItem::plain("cancel", "Cancel"));
    items
}

pub(crate) fn worktree_menu_items(removable: bool) -> Vec<PickItem> {
    let mut items = vec![PickItem::plain("open-tab", "Open in new tab")];
    if removable {
        items.push(PickItem::destructive("remove", "Remove…"));
    }
    items.push(PickItem::plain("copy-path", "Copy path"));
    items.push(PickItem::plain("cancel", "Cancel"));
    items
}

pub(crate) fn submodule_menu_items(initialized: bool) -> Vec<PickItem> {
    let mut items = Vec::new();
    if initialized {
        items.push(PickItem::plain("open", "Open in Git workspace"));
        items.push(PickItem::plain("open-tab", "Open in new tab"));
    }
    items.push(PickItem::plain("copy-path", "Copy path"));
    items.push(PickItem::plain("cancel", "Cancel"));
    items
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum NativeMenuJob {
    Project {
        id: Uuid,
        project: String,
        favorite: bool,
    },
    File {
        rel: String,
        full_path: PathBuf,
        is_dir: bool,
        is_symlink: bool,
        ignored: bool,
        ignore: Option<FileIgnoreTarget>,
    },
    Worktree {
        repo_root: PathBuf,
        path: PathBuf,
        name: String,
        removable: bool,
    },
    Branch {
        repo_root: PathBuf,
        branch: String,
        target: String,
    },
    BranchRow {
        repo_root: PathBuf,
        branch: String,
        remote: bool,
        current: bool,
    },
    Stash {
        repo_root: PathBuf,
        index: usize,
        sha: String,
    },
    Tag {
        repo_root: PathBuf,
        name: String,
        oid: String,
    },
    Submodule {
        path: PathBuf,
        name: String,
        initialized: bool,
    },
    /// `m` on a Tab4 plugin row: list every action of that row.
    PluginRowMenu {
        plugin_id: String,
        view_id: String,
        row_id: String,
        actions: Vec<rex_explorer_plugin_api::ViewAction>,
    },
    /// Dialogs a view action asks for before it runs (choices, input, confirm).
    PluginActionDialog {
        plugin_id: String,
        view_id: String,
        row_id: Option<String>,
        action: rex_explorer_plugin_api::ViewAction,
    },
    /// Tab4 INSTALLED row toggle: disable immediately, or prompt for env
    /// approval before enabling a plugin whose manifest declares env names.
    PluginToggle { plugin_id: String, db_path: PathBuf },
    /// Tab4 env-not-approved row: prompt to approve the missing env names.
    PluginEnvApprove { plugin_id: String, db_path: PathBuf },
}

/// What a native branch menu choice asks the panel loop to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BranchMenuEffect {
    CompareWithCurrent {
        repo_root: PathBuf,
        base: String,
        target: String,
    },
    CreateBranch {
        repo_root: PathBuf,
        branch: String,
        remote: bool,
    },
    RenameBranch {
        repo_root: PathBuf,
        branch: String,
    },
    DeleteBranch {
        repo_root: PathBuf,
        branch: String,
    },
    SetUpstream {
        repo_root: PathBuf,
        branch: String,
    },
    MergeIntoCurrent {
        repo_root: PathBuf,
        branch: String,
    },
    RebaseOnto {
        repo_root: PathBuf,
        onto: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StashMenuEffect {
    Action {
        repo_root: PathBuf,
        index: usize,
        sha: String,
        action: crate::git_workspace::stash_action::StashAction,
    },
}

/// What a native submodule menu choice asks the panel loop to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SubmoduleMenuEffect {
    OpenInWorkspace { path: PathBuf },
    OpenInNewTab { path: PathBuf, name: String },
    CopyPath { path: PathBuf },
}

/// What a native tag menu choice asks the panel loop to do. Both routes go
/// through the workspace pane; the sidebar never writes Git state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TagMenuEffect {
    OpenCommit {
        repo_root: PathBuf,
        oid: String,
    },
    Action {
        repo_root: PathBuf,
        name: String,
        oid: String,
        action: crate::git_workspace::tag_action::TagAction,
    },
}

/// What a Files view menu choice asks the panel loop to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FileMenuEffect {
    Open {
        rel: String,
        is_dir: bool,
    },
    AddIgnore {
        repo_root: PathBuf,
        path: RepoPath,
        kind: IgnoreKind,
        target: IgnoreTarget,
    },
    CopyPath {
        path: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum NativeMenuEffect {
    Project(ProjectMenuEffect),
    File(FileMenuEffect),
    Worktree(WorktreeMenuEffect),
    Branch(BranchMenuEffect),
    Stash(StashMenuEffect),
    Tag(TagMenuEffect),
    Submodule(SubmoduleMenuEffect),
    /// `m` picked an action from a plugin row menu.
    PluginActionChosen {
        plugin_id: String,
        view_id: String,
        row_id: Option<String>,
        action_id: String,
        /// Full action carried from the view it was chosen in, so a view
        /// switch cannot substitute another action or skip its confirm.
        action: rex_explorer_plugin_api::ViewAction,
    },
    /// Dialogs-before-execute finished; run the action with these values.
    PluginActionArgs {
        plugin_id: String,
        view_id: String,
        row_id: Option<String>,
        action_id: String,
        input_value: Option<String>,
        choice_id: Option<String>,
        action: rex_explorer_plugin_api::ViewAction,
    },
    /// A plugin enable/disable or env approval write already happened on the
    /// dialog thread; catalog and view must reload.
    PluginSettingsChanged {
        plugin_id: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NativeMenuCompletion {
    pub(crate) effect: Option<NativeMenuEffect>,
    pub(crate) notice: Option<String>,
}

impl NativeMenuCompletion {
    fn empty() -> Self {
        Self {
            effect: None,
            notice: None,
        }
    }

    fn effect(effect: NativeMenuEffect) -> Self {
        Self {
            effect: Some(effect),
            notice: None,
        }
    }

    fn notice(notice: impl Into<String>) -> Self {
        Self {
            effect: None,
            notice: Some(notice.into()),
        }
    }
}

/// How a failed dialog call should be surfaced.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DialogFailure {
    MissingAction,
    Other,
}

fn call_result(
    tracker: &crate::rex_do::ActiveDialog,
    bin: &str,
    session: &str,
    action: &str,
    args: &Value,
) -> Result<Value, DialogFailure> {
    match crate::rex_do::rex_do_json_result_with_timeout_and_tracker(
        bin,
        session,
        action,
        args,
        crate::rex_do::DIALOG_TIMEOUT,
        Some(tracker),
    ) {
        Ok(value) => Ok(value),
        Err(error) if error.is_missing_action() => Err(DialogFailure::MissingAction),
        Err(_) => Err(DialogFailure::Other),
    }
}

/// Run the generic `explorer_pick` dialog. Cancel/why/timeout/bad JSON are
/// `Ok(None)`; a missing action is called out for the reload hint.
fn run_pick(
    tracker: &crate::rex_do::ActiveDialog,
    bin: &str,
    session: &str,
    title: &str,
    placeholder: &str,
    items: &[PickItem],
) -> Result<Option<String>, DialogFailure> {
    let entries: Vec<Value> = items
        .iter()
        .map(|item| {
            let mut entry = json!({ "id": item.id, "title": item.title });
            if let Some(subtitle) = &item.subtitle {
                entry["subtitle"] = json!(subtitle);
            }
            if let Some(icon) = &item.icon {
                entry["icon"] = json!(icon);
            }
            if item.destructive {
                entry["destructive"] = json!(true);
            }
            entry
        })
        .collect();
    let args = json!({
        "title": title,
        "placeholder": placeholder,
        "items": Value::Array(entries).to_string(),
    });
    let value = call_result(tracker, bin, session, "explorer_pick", &args)?;
    if crate::rex_do::why_set(&value) {
        return Ok(None);
    }
    Ok(value
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string))
}

/// Run the text input dialog. Cancel/empty/why/timeout/bad JSON are
/// `Ok(None)`.
fn run_input(
    tracker: &crate::rex_do::ActiveDialog,
    bin: &str,
    session: &str,
    title: &str,
    value: &str,
) -> Result<Option<String>, DialogFailure> {
    let args = json!({
        "title": title,
        "placeholder": "",
        "value": value,
    });
    let result = call_result(tracker, bin, session, "explorer_git_input", &args)?;
    if crate::rex_do::why_set(&result) {
        return Ok(None);
    }
    let Some(text) = result.get("text").and_then(Value::as_str) else {
        return Ok(None);
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(text.to_string()))
}

/// Run the confirm dialog. Only `confirmed: true` with no `why` is true.
fn run_confirm(
    tracker: &crate::rex_do::ActiveDialog,
    bin: &str,
    session: &str,
    title: &str,
    detail: &str,
    confirm: &str,
    danger: bool,
) -> Result<bool, DialogFailure> {
    let args = json!({
        "title": title,
        "detail": detail,
        "confirm": confirm,
        "danger": danger,
    });
    let result = call_result(tracker, bin, session, "explorer_git_confirm", &args)?;
    if crate::rex_do::why_set(&result) {
        return Ok(false);
    }
    Ok(result.get("confirmed").and_then(Value::as_bool) == Some(true))
}

fn dialog_failure_completion(failure: DialogFailure) -> NativeMenuCompletion {
    match failure {
        DialogFailure::MissingAction => NativeMenuCompletion::notice(RELOAD_CONFIG_NOTICE),
        DialogFailure::Other => NativeMenuCompletion::empty(),
    }
}

fn project_menu_completion(
    registry: &Registry,
    tracker: &crate::rex_do::ActiveDialog,
    bin: &str,
    session: &str,
    id: Uuid,
    project: &str,
    favorite: bool,
) -> NativeMenuCompletion {
    let items = project_menu_items(favorite);
    let chosen = match run_pick(
        tracker,
        bin,
        session,
        &format!("Actions · {project}"),
        "",
        &items,
    ) {
        Ok(Some(choice)) => choice,
        Ok(None) => return NativeMenuCompletion::empty(),
        Err(failure) => return dialog_failure_completion(failure),
    };
    match chosen.as_str() {
        "open" => NativeMenuCompletion::effect(NativeMenuEffect::Project(ProjectMenuEffect::Open(
            project.to_string(),
        ))),
        "open-files" => NativeMenuCompletion::effect(NativeMenuEffect::Project(
            ProjectMenuEffect::OpenFiles(project.to_string()),
        )),
        "favorite" => {
            if project_by_id(registry, id).is_none() {
                return NativeMenuCompletion::notice(PROJECT_GONE_NOTICE);
            }
            // Set the intended value captured when the menu opened, so a
            // concurrent toggle elsewhere cannot invert the user's choice.
            if let Err(error) = registry.set_favorite(id, !favorite) {
                return NativeMenuCompletion::notice(error.to_string());
            }
            NativeMenuCompletion::effect(NativeMenuEffect::Project(
                ProjectMenuEffect::ToggleFavorite(project.to_string()),
            ))
        }
        "rename" => {
            let text = match run_input(tracker, bin, session, "Rename project", project) {
                Ok(Some(text)) => text,
                Ok(None) => return NativeMenuCompletion::empty(),
                Err(failure) => return dialog_failure_completion(failure),
            };
            let to = text.trim().to_string();
            if to.is_empty() || to == project {
                return NativeMenuCompletion::empty();
            }
            if project_by_id(registry, id).is_none() {
                return NativeMenuCompletion::notice(PROJECT_GONE_NOTICE);
            }
            if let Err(error) = registry.rename(id, &to) {
                return NativeMenuCompletion::notice(error.to_string());
            }
            NativeMenuCompletion::effect(NativeMenuEffect::Project(ProjectMenuEffect::Rename {
                project: project.to_string(),
                to,
            }))
        }
        "remove" => {
            let title = format!("Remove registration for {project}?");
            let detail = "Only the registration is removed; files on disk are not deleted.";
            let confirmed = match run_confirm(
                tracker,
                bin,
                session,
                &title,
                detail,
                "Remove Registration",
                true,
            ) {
                Ok(confirmed) => confirmed,
                Err(failure) => return dialog_failure_completion(failure),
            };
            if !confirmed {
                return NativeMenuCompletion::empty();
            }
            if project_by_id(registry, id).is_none() {
                return NativeMenuCompletion::notice(PROJECT_GONE_NOTICE);
            }
            if let Err(error) = registry.remove(id) {
                return NativeMenuCompletion::notice(error.to_string());
            }
            NativeMenuCompletion::effect(NativeMenuEffect::Project(ProjectMenuEffect::Remove(
                project.to_string(),
            )))
        }
        _ => NativeMenuCompletion::empty(),
    }
}

struct FileMenuData {
    rel: String,
    full_path: PathBuf,
    is_dir: bool,
    is_symlink: bool,
    ignored: bool,
    ignore: Option<FileIgnoreTarget>,
}

fn file_menu_completion(
    tracker: &crate::rex_do::ActiveDialog,
    bin: &str,
    session: &str,
    data: FileMenuData,
) -> NativeMenuCompletion {
    let FileMenuData {
        rel,
        full_path,
        is_dir,
        is_symlink,
        ignored,
        ignore,
    } = data;
    let items = file_menu_items(
        ignore.as_ref().map(|target| &target.path),
        is_dir,
        is_symlink,
        ignored,
    );
    let clean_rel = crate::render::sanitize_terminal_line(&rel);
    let title = format!("{} · {clean_rel}", if is_dir { "Folder" } else { "File" });
    let chosen = match run_pick(tracker, bin, session, &title, "", &items) {
        Ok(Some(choice)) => choice,
        Ok(None) => return NativeMenuCompletion::empty(),
        Err(failure) => return dialog_failure_completion(failure),
    };
    match chosen.as_str() {
        "open" => NativeMenuCompletion::effect(NativeMenuEffect::File(FileMenuEffect::Open {
            rel,
            is_dir,
        })),
        "copy-path" => {
            NativeMenuCompletion::effect(NativeMenuEffect::File(FileMenuEffect::CopyPath {
                path: full_path,
            }))
        }
        "add-gitignore" | "add-exclude" => {
            let options = file_ignore_options_for(ignore.as_ref(), is_dir, is_symlink, ignored);
            if options.is_empty() {
                return NativeMenuCompletion::empty();
            }
            let target = if chosen == "add-gitignore" {
                IgnoreTarget::RepoGitignore
            } else {
                IgnoreTarget::InfoExclude
            };
            let target_title = match target {
                IgnoreTarget::RepoGitignore => "Add to .gitignore",
                IgnoreTarget::InfoExclude => "Add to local exclude",
            };
            let mut kind_items: Vec<PickItem> = options
                .iter()
                .map(|(kind, label)| PickItem::plain(kind.as_str(), label))
                .collect();
            kind_items.push(PickItem::plain("cancel", "Cancel"));
            let Some(target_ignore) = ignore.as_ref() else {
                return NativeMenuCompletion::empty();
            };
            let detail = crate::render::sanitize_terminal_line(&target_ignore.path.display_lossy());
            let choice = match run_pick(tracker, bin, session, target_title, &detail, &kind_items) {
                Ok(Some(choice)) => choice,
                Ok(None) => return NativeMenuCompletion::empty(),
                Err(failure) => return dialog_failure_completion(failure),
            };
            let Some((kind, _)) = options.iter().find(|(kind, _)| kind.as_str() == choice) else {
                return NativeMenuCompletion::empty();
            };
            NativeMenuCompletion::effect(NativeMenuEffect::File(FileMenuEffect::AddIgnore {
                repo_root: target_ignore.repo_root.clone(),
                path: target_ignore.path.clone(),
                kind: *kind,
                target,
            }))
        }
        _ => NativeMenuCompletion::empty(),
    }
}

fn worktree_menu_completion(
    tracker: &crate::rex_do::ActiveDialog,
    bin: &str,
    session: &str,
    repo_root: PathBuf,
    path: PathBuf,
    name: String,
    removable: bool,
) -> NativeMenuCompletion {
    let items = worktree_menu_items(removable);
    let chosen = match run_pick(
        tracker,
        bin,
        session,
        &format!("Worktree · {name}"),
        "",
        &items,
    ) {
        Ok(Some(choice)) => choice,
        Ok(None) => return NativeMenuCompletion::empty(),
        Err(failure) => return dialog_failure_completion(failure),
    };
    match chosen.as_str() {
        "open-tab" => NativeMenuCompletion::effect(NativeMenuEffect::Worktree(
            WorktreeMenuEffect::OpenInNewTab { path, name },
        )),
        "remove" if removable => {
            NativeMenuCompletion::effect(NativeMenuEffect::Worktree(WorktreeMenuEffect::Remove {
                repo_root,
                path,
            }))
        }
        "copy-path" => {
            NativeMenuCompletion::effect(NativeMenuEffect::Worktree(WorktreeMenuEffect::CopyPath {
                path,
            }))
        }
        _ => NativeMenuCompletion::empty(),
    }
}

fn branch_menu_completion(
    tracker: &crate::rex_do::ActiveDialog,
    bin: &str,
    session: &str,
    repo_root: PathBuf,
    branch: String,
    target: String,
) -> NativeMenuCompletion {
    let items = branch_menu_items();
    let chosen = match run_pick(
        tracker,
        bin,
        session,
        &format!("Branch · {branch}"),
        "",
        &items,
    ) {
        Ok(Some(choice)) => choice,
        Ok(None) => return NativeMenuCompletion::empty(),
        Err(failure) => return dialog_failure_completion(failure),
    };
    match chosen.as_str() {
        "compare" => NativeMenuCompletion::effect(NativeMenuEffect::Branch(
            BranchMenuEffect::CompareWithCurrent {
                repo_root,
                base: branch,
                target,
            },
        )),
        "new" => {
            NativeMenuCompletion::effect(NativeMenuEffect::Branch(BranchMenuEffect::CreateBranch {
                repo_root,
                branch,
                remote: false,
            }))
        }
        "rename" => {
            NativeMenuCompletion::effect(NativeMenuEffect::Branch(BranchMenuEffect::RenameBranch {
                repo_root,
                branch,
            }))
        }
        "delete" => {
            NativeMenuCompletion::effect(NativeMenuEffect::Branch(BranchMenuEffect::DeleteBranch {
                repo_root,
                branch,
            }))
        }
        "set-upstream" => {
            NativeMenuCompletion::effect(NativeMenuEffect::Branch(BranchMenuEffect::SetUpstream {
                repo_root,
                branch,
            }))
        }
        "merge" => NativeMenuCompletion::effect(NativeMenuEffect::Branch(
            BranchMenuEffect::MergeIntoCurrent { repo_root, branch },
        )),
        "rebase" => {
            NativeMenuCompletion::effect(NativeMenuEffect::Branch(BranchMenuEffect::RebaseOnto {
                repo_root,
                onto: branch,
            }))
        }
        _ => NativeMenuCompletion::empty(),
    }
}

fn branch_row_menu_completion(
    tracker: &crate::rex_do::ActiveDialog,
    bin: &str,
    session: &str,
    repo_root: PathBuf,
    branch: String,
    remote: bool,
    current: bool,
) -> NativeMenuCompletion {
    let items = branch_row_menu_items(remote, current);
    let chosen = match run_pick(
        tracker,
        bin,
        session,
        &format!("Branch · {branch}"),
        "",
        &items,
    ) {
        Ok(Some(choice)) => choice,
        Ok(None) => return NativeMenuCompletion::empty(),
        Err(failure) => return dialog_failure_completion(failure),
    };
    match chosen.as_str() {
        "new" => {
            NativeMenuCompletion::effect(NativeMenuEffect::Branch(BranchMenuEffect::CreateBranch {
                repo_root,
                branch,
                remote,
            }))
        }
        "rename" if !remote => {
            NativeMenuCompletion::effect(NativeMenuEffect::Branch(BranchMenuEffect::RenameBranch {
                repo_root,
                branch,
            }))
        }
        "set-upstream" if !remote => {
            NativeMenuCompletion::effect(NativeMenuEffect::Branch(BranchMenuEffect::SetUpstream {
                repo_root,
                branch,
            }))
        }
        _ => NativeMenuCompletion::empty(),
    }
}

fn tag_menu_completion(
    tracker: &crate::rex_do::ActiveDialog,
    bin: &str,
    session: &str,
    repo_root: PathBuf,
    name: String,
    oid: String,
) -> NativeMenuCompletion {
    let items = tag_menu_items();
    let short: String = oid.chars().take(7).collect();
    let chosen = match run_pick(
        tracker,
        bin,
        session,
        &format!("Tag · {name}"),
        &short,
        &items,
    ) {
        Ok(Some(choice)) => choice,
        Ok(None) => return NativeMenuCompletion::empty(),
        Err(failure) => return dialog_failure_completion(failure),
    };
    match chosen.as_str() {
        "open" => NativeMenuCompletion::effect(NativeMenuEffect::Tag(TagMenuEffect::OpenCommit {
            repo_root,
            oid,
        })),
        "push" => NativeMenuCompletion::effect(NativeMenuEffect::Tag(TagMenuEffect::Action {
            repo_root,
            name,
            oid,
            action: crate::git_workspace::tag_action::TagAction::Push,
        })),
        "delete" => NativeMenuCompletion::effect(NativeMenuEffect::Tag(TagMenuEffect::Action {
            repo_root,
            name,
            oid,
            action: crate::git_workspace::tag_action::TagAction::Delete,
        })),
        _ => NativeMenuCompletion::empty(),
    }
}

fn submodule_menu_completion(
    tracker: &crate::rex_do::ActiveDialog,
    bin: &str,
    session: &str,
    path: PathBuf,
    name: String,
    initialized: bool,
) -> NativeMenuCompletion {
    let items = submodule_menu_items(initialized);
    let title = format!("Submodule · {name}");
    let chosen = match run_pick(tracker, bin, session, &title, "", &items) {
        Ok(Some(choice)) => choice,
        Ok(None) => return NativeMenuCompletion::empty(),
        Err(failure) => return dialog_failure_completion(failure),
    };
    match chosen.as_str() {
        "open" if initialized => NativeMenuCompletion::effect(NativeMenuEffect::Submodule(
            SubmoduleMenuEffect::OpenInWorkspace { path },
        )),
        "open-tab" if initialized => NativeMenuCompletion::effect(NativeMenuEffect::Submodule(
            SubmoduleMenuEffect::OpenInNewTab { path, name },
        )),
        "copy-path" => NativeMenuCompletion::effect(NativeMenuEffect::Submodule(
            SubmoduleMenuEffect::CopyPath { path },
        )),
        _ => NativeMenuCompletion::empty(),
    }
}

fn stash_menu_completion(
    tracker: &crate::rex_do::ActiveDialog,
    bin: &str,
    session: &str,
    repo_root: PathBuf,
    index: usize,
    sha: String,
) -> NativeMenuCompletion {
    let items = stash_menu_items();
    let chosen = match run_pick(
        tracker,
        bin,
        session,
        &format!("Stash · stash@{{{index}}}"),
        "",
        &items,
    ) {
        Ok(Some(choice)) => choice,
        Ok(None) => return NativeMenuCompletion::empty(),
        Err(failure) => return dialog_failure_completion(failure),
    };
    let action = match chosen.as_str() {
        "apply" => crate::git_workspace::stash_action::StashAction::Apply,
        "pop" => crate::git_workspace::stash_action::StashAction::Pop,
        "drop" => crate::git_workspace::stash_action::StashAction::Drop,
        "branch" => crate::git_workspace::stash_action::StashAction::Branch,
        _ => return NativeMenuCompletion::empty(),
    };
    NativeMenuCompletion::effect(NativeMenuEffect::Stash(StashMenuEffect::Action {
        repo_root,
        index,
        sha,
        action,
    }))
}

fn project_by_id(registry: &Registry, id: Uuid) -> Option<Project> {
    registry.get(id).ok()
}

/// `m` / right-click on a Tab4 plugin row opens a native picker listing the
/// row's actions.
pub(crate) fn plugin_row_menu_job_for_target(
    target: &PanelTarget,
    model: &PanelModel,
) -> Option<NativeMenuJob> {
    let (plugin_id, view_id, row_id) = match target {
        PanelTarget::PluginRow {
            plugin_id,
            view_id,
            row_id,
        } => (plugin_id.clone(), view_id.clone(), row_id.clone()),
        PanelTarget::PluginAction {
            plugin_id,
            view_id,
            row_id: Some(row_id),
            ..
        } => (plugin_id.clone(), view_id.clone(), row_id.clone()),
        _ => return None,
    };
    let actions = plugin_row(&model.plugin_views, &row_id)?.actions.clone();
    if actions.is_empty() {
        return None;
    }
    Some(NativeMenuJob::PluginRowMenu {
        plugin_id,
        view_id,
        row_id,
        actions,
    })
}

fn plugin_row_menu_completion(
    tracker: &crate::rex_do::ActiveDialog,
    bin: &str,
    session: &str,
    plugin_id: String,
    view_id: String,
    row_id: String,
    actions: Vec<rex_explorer_plugin_api::ViewAction>,
) -> NativeMenuCompletion {
    let mut items: Vec<PickItem> = actions
        .iter()
        .map(|action| {
            let title = crate::render::sanitize_plugin_text(&action.label);
            let title = if title.trim().is_empty() {
                action.id.clone()
            } else {
                title
            };
            let destructive = action.confirm.as_ref().is_some_and(|c| c.danger);
            PickItem {
                id: action.id.clone(),
                title,
                subtitle: None,
                icon: None,
                destructive,
            }
        })
        .collect();
    items.push(PickItem::plain("__cancel", "Cancel"));
    let chosen = match run_pick(tracker, bin, session, "Row actions", "", &items) {
        Ok(Some(choice)) => choice,
        Ok(None) => return NativeMenuCompletion::empty(),
        Err(failure) => return dialog_failure_completion(failure),
    };
    let Some(action) = actions
        .iter()
        .find(|action| action.id == chosen && action.id != "__cancel")
        .cloned()
    else {
        return NativeMenuCompletion::empty();
    };
    NativeMenuCompletion::effect(NativeMenuEffect::PluginActionChosen {
        plugin_id,
        view_id,
        row_id: Some(row_id),
        action_id: chosen,
        action,
    })
}

fn plugin_action_dialog_completion(
    tracker: &crate::rex_do::ActiveDialog,
    bin: &str,
    session: &str,
    plugin_id: String,
    view_id: String,
    row_id: Option<String>,
    action: rex_explorer_plugin_api::ViewAction,
) -> NativeMenuCompletion {
    let mut choice_id = None;
    let mut selected_choice = None;
    let mut input_value = None;
    if let Some(choices) = &action.choices {
        let valid: Vec<&rex_explorer_plugin_api::ActionChoice> = choices
            .iter()
            .filter(|choice| is_valid_view_id(&choice.id))
            .take(MAX_ACTION_CHOICES)
            .collect();
        let items: Vec<PickItem> = valid
            .iter()
            .map(|choice| {
                let title = crate::render::sanitize_plugin_text(&choice.label);
                let title = if title.trim().is_empty() {
                    choice.id.clone()
                } else {
                    title
                };
                let mut item = PickItem::plain(&choice.id, &title);
                if let Some(subtitle) = &choice.subtitle {
                    let subtitle = crate::render::sanitize_plugin_text(subtitle);
                    let subtitle = subtitle.trim();
                    if !subtitle.is_empty() {
                        item.subtitle = Some(subtitle.to_string());
                    }
                }
                item
            })
            .collect();
        if items.is_empty() {
            return NativeMenuCompletion::empty();
        }
        let title = crate::render::sanitize_plugin_text(&action.label);
        match run_pick(tracker, bin, session, &title, "", &items) {
            Ok(Some(choice)) if valid.iter().any(|item| item.id == choice) => {
                selected_choice = valid.iter().copied().find(|item| item.id == choice);
                choice_id = Some(choice);
            }
            Ok(_) => return NativeMenuCompletion::empty(),
            Err(failure) => return dialog_failure_completion(failure),
        }
    }
    if let Some(input) = &action.input {
        let prompt = crate::render::sanitize_plugin_text(&input.prompt);
        let default = input
            .default
            .as_deref()
            .map(crate::render::sanitize_plugin_text)
            .unwrap_or_default();
        match run_input(tracker, bin, session, &prompt, &default) {
            Ok(Some(text)) => input_value = Some(text),
            Ok(None) => return NativeMenuCompletion::empty(),
            Err(failure) => return dialog_failure_completion(failure),
        }
    }
    if let Some(confirm) = selected_choice
        .and_then(|choice| choice.confirm.as_ref())
        .or(action.confirm.as_ref())
    {
        let title = crate::render::sanitize_plugin_text(&confirm.title);
        let mut detail = crate::render::sanitize_plugin_text(&confirm.detail);
        if let Some(input) = &input_value {
            let preview: String = input
                .chars()
                .take(80)
                .map(|ch| if ch.is_control() { ' ' } else { ch })
                .collect();
            let preview = crate::render::sanitize_plugin_text(&preview);
            let preview = preview.trim();
            let preview = if preview.is_empty() {
                "(body contains no displayable text)"
            } else {
                preview
            };
            if detail.is_empty() {
                detail = preview.to_string();
            } else {
                detail = format!("{detail} {preview}");
            }
        }
        let label = crate::render::sanitize_plugin_text(&action.label);
        let confirm_label = if label.trim().is_empty() {
            "Confirm".to_string()
        } else {
            label
        };
        match run_confirm(
            tracker,
            bin,
            session,
            &title,
            &detail,
            &confirm_label,
            confirm.danger,
        ) {
            Ok(true) => {}
            Ok(false) => return NativeMenuCompletion::empty(),
            Err(failure) => return dialog_failure_completion(failure),
        }
    }
    NativeMenuCompletion::effect(NativeMenuEffect::PluginActionArgs {
        plugin_id,
        view_id,
        row_id,
        action_id: action.id.clone(),
        input_value,
        choice_id,
        action,
    })
}

/// Map a Tab4 INSTALLED toggle or env-approval row to its dialog/DB job.
pub(crate) fn plugin_settings_job_for_target(
    target: &PanelTarget,
    db_path: &Path,
) -> Option<NativeMenuJob> {
    match target {
        PanelTarget::PluginToggle { plugin_id } => Some(NativeMenuJob::PluginToggle {
            plugin_id: plugin_id.clone(),
            db_path: db_path.to_path_buf(),
        }),
        PanelTarget::PluginEnvApprove { plugin_id } => Some(NativeMenuJob::PluginEnvApprove {
            plugin_id: plugin_id.clone(),
            db_path: db_path.to_path_buf(),
        }),
        _ => None,
    }
}

fn plugin_db_notice(message: impl AsRef<str>) -> NativeMenuCompletion {
    NativeMenuCompletion::notice(crate::render::sanitize_plugin_text(message.as_ref()))
}

/// Re-scan plugins and open the database on the dialog thread, returning the
/// current enabled flag and the manifest's declared env names.
fn open_plugin_dialog_state(
    db_path: &Path,
    plugin_id: &str,
) -> Result<(Database, bool, Vec<String>), String> {
    let data_dir = db_path.parent().unwrap_or_else(|| Path::new("."));
    let plugins_dir = data_dir.join("plugins");
    let bundled = crate::plugin_cmd::bundled_plugins_dirs();
    let mut db =
        Database::open(db_path).map_err(|error| format!("plugin database unavailable: {error}"))?;
    db.migrate().map_err(|error| error.to_string())?;
    let notes = crate::plugin_cmd::sync_bundled_upgrades(&db, &plugins_dir);
    crate::plugin_cmd::print_upgrade_notes(&notes, false);
    let scanned = crate::plugin_cmd::scan_catalog(&plugins_dir, &bundled);
    let entries = scanned.into_iter().map(|plugin| plugin.entry).collect();
    let synced = crate::plugin_cmd::sync_plugins(&db, entries).map_err(|e| e.to_string())?;
    let entry = synced
        .into_iter()
        .find(|entry| entry.id == plugin_id && entry.status == "valid")
        .ok_or_else(|| format!("plugin not found: {plugin_id}"))?;
    let manifest = validate_manifest_file(Path::new(&entry.manifest_path))
        .map_err(|error| format!("plugin invalid: {error}"))?;
    let enabled = db
        .plugin_repo()
        .get(plugin_id)
        .map_err(|error| error.to_string())?
        .is_some_and(|record| record.enabled);
    Ok((db, enabled, manifest.env_passthrough))
}

fn set_plugin_enabled(db: &Database, plugin_id: &str, enabled: bool) -> Result<(), String> {
    match db.plugin_repo().set_enabled(plugin_id, enabled) {
        Ok(true) => Ok(()),
        Ok(false) => Err(format!("plugin not found: {plugin_id}")),
        Err(error) => Err(format!("could not update plugin: {error}")),
    }
}

fn approve_plugin_env(db: &Database, plugin_id: &str, names: &[String]) -> Result<(), String> {
    crate::plugin_cmd::approve_env_passthrough(db, plugin_id, names)
        .map_err(|error| format!("could not record env approval: {error}"))
}

fn plugin_toggle_completion(
    tracker: &crate::rex_do::ActiveDialog,
    bin: &str,
    session: &str,
    plugin_id: String,
    db_path: PathBuf,
) -> NativeMenuCompletion {
    let (db, enabled, env_passthrough) = match open_plugin_dialog_state(&db_path, &plugin_id) {
        Ok(state) => state,
        Err(message) => return plugin_db_notice(message),
    };
    if enabled {
        if let Err(message) = set_plugin_enabled(&db, &plugin_id, false) {
            return plugin_db_notice(message);
        }
        return NativeMenuCompletion::effect(NativeMenuEffect::PluginSettingsChanged { plugin_id });
    }
    let approved = crate::plugin_cmd::approved_env_passthrough(&db, &plugin_id);
    let missing: Vec<String> = env_passthrough
        .iter()
        .filter(|name| !approved.contains(name))
        .cloned()
        .collect();
    if missing.is_empty() {
        if let Err(message) = set_plugin_enabled(&db, &plugin_id, true) {
            return plugin_db_notice(message);
        }
        return NativeMenuCompletion::effect(NativeMenuEffect::PluginSettingsChanged { plugin_id });
    }
    let safe_id = crate::render::sanitize_plugin_text(&plugin_id);
    let title = format!("Plugin '{safe_id}' wants to pass environment variables");
    let placeholder = missing
        .iter()
        .map(|name| crate::render::sanitize_plugin_text(name))
        .collect::<Vec<_>>()
        .join(", ");
    let items = vec![
        PickItem::plain("approve", "Approve"),
        PickItem::plain("without", "Enable without env"),
        PickItem::plain("cancel", "Cancel"),
    ];
    let chosen = match run_pick(tracker, bin, session, &title, &placeholder, &items) {
        Ok(Some(choice)) => choice,
        Ok(None) => return NativeMenuCompletion::empty(),
        Err(failure) => return dialog_failure_completion(failure),
    };
    match chosen.as_str() {
        "approve" => {
            if let Err(message) = set_plugin_enabled(&db, &plugin_id, true) {
                return plugin_db_notice(message);
            }
            if let Err(message) = approve_plugin_env(&db, &plugin_id, &env_passthrough) {
                return plugin_db_notice(message);
            }
            NativeMenuCompletion::effect(NativeMenuEffect::PluginSettingsChanged { plugin_id })
        }
        "without" => {
            if let Err(message) = set_plugin_enabled(&db, &plugin_id, true) {
                return plugin_db_notice(message);
            }
            NativeMenuCompletion::effect(NativeMenuEffect::PluginSettingsChanged { plugin_id })
        }
        _ => NativeMenuCompletion::empty(),
    }
}

fn plugin_env_approve_completion(
    tracker: &crate::rex_do::ActiveDialog,
    bin: &str,
    session: &str,
    plugin_id: String,
    db_path: PathBuf,
) -> NativeMenuCompletion {
    let (db, _enabled, env_passthrough) = match open_plugin_dialog_state(&db_path, &plugin_id) {
        Ok(state) => state,
        Err(message) => return plugin_db_notice(message),
    };
    let approved = crate::plugin_cmd::approved_env_passthrough(&db, &plugin_id);
    let missing: Vec<String> = env_passthrough
        .iter()
        .filter(|name| !approved.contains(name))
        .cloned()
        .collect();
    if missing.is_empty() {
        return NativeMenuCompletion::empty();
    }
    let safe_id = crate::render::sanitize_plugin_text(&plugin_id);
    let title = format!("Plugin '{safe_id}' wants to pass environment variables");
    let placeholder = missing
        .iter()
        .map(|name| crate::render::sanitize_plugin_text(name))
        .collect::<Vec<_>>()
        .join(", ");
    let items = vec![
        PickItem::plain("approve", "Approve"),
        PickItem::plain("cancel", "Cancel"),
    ];
    let chosen = match run_pick(tracker, bin, session, &title, &placeholder, &items) {
        Ok(Some(choice)) => choice,
        Ok(None) => return NativeMenuCompletion::empty(),
        Err(failure) => return dialog_failure_completion(failure),
    };
    if chosen != "approve" {
        return NativeMenuCompletion::empty();
    }
    let mut names = approved;
    for name in &missing {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    if let Err(message) = approve_plugin_env(&db, &plugin_id, &names) {
        return plugin_db_notice(message);
    }
    NativeMenuCompletion::effect(NativeMenuEffect::PluginSettingsChanged { plugin_id })
}

/// Run one menu job with an explicit Rex binary (test seam).
#[cfg(test)]
pub(crate) fn run_native_menu_job_with_bin(
    registry: &Registry,
    bin: &str,
    session: Option<&str>,
    job: NativeMenuJob,
) -> NativeMenuCompletion {
    let tracker = crate::rex_do::ActiveDialog::new();
    run_native_menu_job_tracked(registry, bin, session, job, &tracker)
}

fn run_native_menu_job_tracked(
    registry: &Registry,
    bin: &str,
    session: Option<&str>,
    job: NativeMenuJob,
    tracker: &crate::rex_do::ActiveDialog,
) -> NativeMenuCompletion {
    let Some(session) = session.map(str::trim).filter(|session| !session.is_empty()) else {
        return NativeMenuCompletion::notice("menus need a Rex session id");
    };
    match job {
        NativeMenuJob::File {
            rel,
            full_path,
            is_dir,
            is_symlink,
            ignored,
            ignore,
        } => file_menu_completion(
            tracker,
            bin,
            session,
            FileMenuData {
                rel,
                full_path,
                is_dir,
                is_symlink,
                ignored,
                ignore,
            },
        ),
        NativeMenuJob::Project {
            id,
            project,
            favorite,
        } => project_menu_completion(registry, tracker, bin, session, id, &project, favorite),
        NativeMenuJob::Worktree {
            repo_root,
            path,
            name,
            removable,
        } => worktree_menu_completion(tracker, bin, session, repo_root, path, name, removable),
        NativeMenuJob::Branch {
            repo_root,
            branch,
            target,
        } => branch_menu_completion(tracker, bin, session, repo_root, branch, target),
        NativeMenuJob::BranchRow {
            repo_root,
            branch,
            remote,
            current,
        } => branch_row_menu_completion(tracker, bin, session, repo_root, branch, remote, current),
        NativeMenuJob::Stash {
            repo_root,
            index,
            sha,
        } => stash_menu_completion(tracker, bin, session, repo_root, index, sha),
        NativeMenuJob::Tag {
            repo_root,
            name,
            oid,
        } => tag_menu_completion(tracker, bin, session, repo_root, name, oid),
        NativeMenuJob::Submodule {
            path,
            name,
            initialized,
        } => submodule_menu_completion(tracker, bin, session, path, name, initialized),
        NativeMenuJob::PluginRowMenu {
            plugin_id,
            view_id,
            row_id,
            actions,
        } => plugin_row_menu_completion(tracker, bin, session, plugin_id, view_id, row_id, actions),
        NativeMenuJob::PluginActionDialog {
            plugin_id,
            view_id,
            row_id,
            action,
        } => plugin_action_dialog_completion(
            tracker, bin, session, plugin_id, view_id, row_id, action,
        ),
        NativeMenuJob::PluginToggle { plugin_id, db_path } => {
            plugin_toggle_completion(tracker, bin, session, plugin_id, db_path)
        }
        NativeMenuJob::PluginEnvApprove { plugin_id, db_path } => {
            plugin_env_approve_completion(tracker, bin, session, plugin_id, db_path)
        }
    }
}

/// Dedicated dialog thread for sidebar menus. It borrows the registry and
/// lives for the panel loop's scope, so SQLite writes stay off the render
/// thread while the thread is distinct from the `ActionWorker`.
pub(crate) struct NativeMenuWorker {
    jobs: Option<std::sync::mpsc::Sender<NativeMenuJob>>,
    results: std::sync::mpsc::Receiver<NativeMenuCompletion>,
    /// Test doubles own no dialog, so dropping one must not cancel the real
    /// process-wide active dialog.
    owns_dialog: bool,
}

impl NativeMenuWorker {
    pub(crate) fn spawn<'scope, 'env>(
        scope: &'scope std::thread::Scope<'scope, 'env>,
        registry: &'env Registry,
        session: Option<String>,
        wake: std::sync::mpsc::Sender<crate::mouse::PanelInput>,
    ) -> Self
    where
        'env: 'scope,
    {
        let (job_tx, job_rx) = std::sync::mpsc::channel::<NativeMenuJob>();
        let (result_tx, result_rx) = std::sync::mpsc::channel::<NativeMenuCompletion>();
        ACTIVE_DIALOG.reset();
        scope.spawn(move || {
            while let Ok(job) = job_rx.recv() {
                let completion = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let bin = resolve_rex_bin();
                    run_native_menu_job_tracked(
                        registry,
                        &bin,
                        session.as_deref(),
                        job,
                        &ACTIVE_DIALOG,
                    )
                }))
                .unwrap_or_else(|_| NativeMenuCompletion::notice("menu dialog failed"));
                if result_tx.send(completion).is_err() {
                    break;
                }
                let _ = wake.send(crate::mouse::PanelInput::Wake);
            }
        });
        Self {
            jobs: Some(job_tx),
            results: result_rx,
            owns_dialog: true,
        }
    }

    pub(crate) fn submit(&self, job: NativeMenuJob) -> bool {
        self.jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send(job).is_ok())
    }

    pub(crate) fn try_recv(&self) -> Option<NativeMenuCompletion> {
        self.results.try_recv().ok()
    }

    #[cfg(test)]
    pub(crate) fn recording() -> (Self, std::sync::mpsc::Receiver<NativeMenuJob>) {
        let (job_tx, job_rx) = std::sync::mpsc::channel::<NativeMenuJob>();
        let (record_tx, record_rx) = std::sync::mpsc::channel::<NativeMenuJob>();
        std::thread::spawn(move || {
            while let Ok(job) = job_rx.recv() {
                if record_tx.send(job).is_err() {
                    break;
                }
            }
        });
        let (_result_tx, result_rx) = std::sync::mpsc::channel::<NativeMenuCompletion>();
        (
            Self {
                jobs: Some(job_tx),
                results: result_rx,
                owns_dialog: false,
            },
            record_rx,
        )
    }
}

impl Drop for NativeMenuWorker {
    fn drop(&mut self) {
        self.jobs.take();
        if self.owns_dialog {
            kill_active_dialog();
        }
    }
}
