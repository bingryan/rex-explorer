//! Conflict-resolution choices, labels, and confirm/menu requests.
//!
//! Shared by the workspace renderer (action buttons), the key handler, and
//! the dialog runner in `ops.rs`.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Instant;

use rex_explorer_core::git::conflict::{ConflictKind, MarkerScan, Side, SideLabels};
use rex_explorer_core::git::repo::RepoPath;

use super::ops::{self, ConfirmRequest, PickRequest};
use super::state::GitWorkspaceState;

/// Stable menu id for the editor action.
pub const EDITOR_PICK_ID: &str = "editor";

/// Maximum characters shown for a conflict side label (branch names are
/// truncated in the middle with an ellipsis).
pub const MAX_SIDE_LABEL_CHARS: usize = 24;

/// Truncate a long side label in the middle to [`MAX_SIDE_LABEL_CHARS`].
pub fn truncate_side_label(label: &str) -> String {
    let chars: Vec<char> = label.chars().collect();
    if chars.len() <= MAX_SIDE_LABEL_CHARS {
        return label.to_string();
    }
    let ellipsis = 1;
    let keep = MAX_SIDE_LABEL_CHARS - ellipsis;
    let head = keep / 2 + keep % 2;
    let tail = keep - head;
    let mut out = String::with_capacity(label.len());
    out.extend(chars.iter().take(head));
    out.push('…');
    out.extend(chars.iter().skip(chars.len() - tail));
    out
}

/// A conflict write selected from a button, key, or menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictWriteKind {
    TakeSide { side: Side, side_label: String },
    KeepFile,
    DeleteFile,
    MarkResolved,
}

impl ConflictWriteKind {
    /// Stable id used in the pick menu.
    pub fn pick_id(&self) -> &'static str {
        match self {
            ConflictWriteKind::TakeSide {
                side: Side::Ours, ..
            } => "ours",
            ConflictWriteKind::TakeSide {
                side: Side::Theirs, ..
            } => "theirs",
            ConflictWriteKind::KeepFile => "keep",
            ConflictWriteKind::DeleteFile => "delete",
            ConflictWriteKind::MarkResolved => "mark",
        }
    }

    /// Menu or button label for this choice.
    pub fn label(&self) -> String {
        match self {
            ConflictWriteKind::TakeSide { side_label, .. } => {
                format!("Keep {side_label}")
            }
            ConflictWriteKind::KeepFile => "Keep file".to_string(),
            ConflictWriteKind::DeleteFile => "Delete file".to_string(),
            ConflictWriteKind::MarkResolved => "Mark resolved".to_string(),
        }
    }

    /// Footer success notice after the write completes.
    pub fn success_label(&self, path: &RepoPath) -> String {
        let path = crate::render::sanitize_terminal_line(&path.display_lossy());
        match self {
            ConflictWriteKind::TakeSide { side_label, .. } => {
                format!("kept {side_label} for {path}")
            }
            ConflictWriteKind::KeepFile => format!("kept file {path}"),
            ConflictWriteKind::DeleteFile => format!("deleted {path}"),
            ConflictWriteKind::MarkResolved => format!("marked {path} resolved"),
        }
    }
}

/// Actions offered for a conflict of this kind, in display order.
pub fn available_actions(kind: ConflictKind, labels: &SideLabels) -> Vec<ConflictWriteKind> {
    if kind.has_ours() && kind.has_theirs() {
        vec![
            ConflictWriteKind::TakeSide {
                side: Side::Ours,
                side_label: truncate_side_label(&labels.ours),
            },
            ConflictWriteKind::TakeSide {
                side: Side::Theirs,
                side_label: truncate_side_label(&labels.theirs),
            },
            ConflictWriteKind::MarkResolved,
        ]
    } else if kind.has_ours() || kind.has_theirs() {
        vec![ConflictWriteKind::KeepFile, ConflictWriteKind::DeleteFile]
    } else {
        vec![ConflictWriteKind::DeleteFile]
    }
}

/// Map the direct side keys (`o` = ours, `O` = theirs) to a write kind.
/// Both-sides conflicts check out that side; one-side-deleted conflicts keep
/// the existing file or delete it depending on which side is missing.
pub fn action_for_side(
    kind: ConflictKind,
    side: Side,
    labels: &SideLabels,
) -> Option<ConflictWriteKind> {
    if kind.has_ours() && kind.has_theirs() {
        let side_label = match side {
            Side::Ours => truncate_side_label(&labels.ours),
            Side::Theirs => truncate_side_label(&labels.theirs),
        };
        return Some(ConflictWriteKind::TakeSide { side, side_label });
    }
    if kind.has_ours() || kind.has_theirs() {
        let present = match side {
            Side::Ours => kind.has_ours(),
            Side::Theirs => kind.has_theirs(),
        };
        return Some(if present {
            ConflictWriteKind::KeepFile
        } else {
            ConflictWriteKind::DeleteFile
        });
    }
    None
}

/// Build the full conflict menu request (native picker).
pub fn menu_request(path: &RepoPath, kind: ConflictKind, labels: &SideLabels) -> PickRequest {
    let path_text = crate::render::sanitize_terminal_line(&path.display_lossy());
    let mut options: Vec<(String, String)> = available_actions(kind, labels)
        .into_iter()
        .map(|action| (action.pick_id().to_string(), action.label()))
        .collect();
    if kind.has_ours() || kind.has_theirs() {
        options.push((EDITOR_PICK_ID.to_string(), "Open in editor".to_string()));
    }
    PickRequest {
        title: "Resolve conflict".to_string(),
        detail: Some(format!(
            "{path_text} · ours: {} · theirs: {}",
            truncate_side_label(&labels.ours),
            truncate_side_label(&labels.theirs)
        )),
        options,
    }
}

/// Resolve a menu pick id to an action allowed for `kind`.
pub fn action_from_pick(
    id: &str,
    kind: ConflictKind,
    labels: &SideLabels,
) -> Option<ConflictWriteKind> {
    available_actions(kind, labels)
        .into_iter()
        .find(|action| action.pick_id() == id)
}

/// Confirmation dialog for an action, or `None` when it writes immediately.
/// `marker_scan` is the working-tree marker scan and `file_missing` whether
/// the working-tree file is absent (checked at dialog time).
pub fn confirm_request(
    path: &RepoPath,
    action: &ConflictWriteKind,
    marker_scan: MarkerScan,
    file_missing: bool,
    labels: &SideLabels,
) -> Option<ConfirmRequest> {
    let path_text = crate::render::sanitize_terminal_line(&path.display_lossy());
    match action {
        ConflictWriteKind::TakeSide { side, side_label } => Some(ConfirmRequest {
            title: format!("Keep {side_label} in {path_text}?"),
            detail: Some(if *side == Side::Ours && labels.is_no_operation() {
                "This replaces the working-tree file with HEAD; the other side's changes in this file are discarded (uncommitted changes are lost; changes from a commit can be recovered from it)."
                    .to_string()
            } else {
                "This replaces the working-tree file with that side; your manual edits in it are lost."
                    .to_string()
            }),
            confirm: format!("Keep {side_label}"),
            danger: false,
        }),
        ConflictWriteKind::DeleteFile => Some(ConfirmRequest {
            title: format!("Delete {path_text}?"),
            detail: Some(
                "This cannot be undone. The file is removed from the working tree and the deletion is staged."
                    .to_string(),
            ),
            confirm: "Delete file".to_string(),
            danger: true,
        }),
        ConflictWriteKind::MarkResolved => match marker_scan {
            MarkerScan::Absent => None,
            MarkerScan::Present => Some(ConfirmRequest {
                title: format!("Mark {path_text} resolved?"),
                detail: Some(
                    "The file still has conflict markers. Mark it resolved anyway?".to_string(),
                ),
                confirm: "Mark resolved".to_string(),
                danger: false,
            }),
            MarkerScan::Unknown => {
                let mut detail = "Couldn't check this file for conflict markers (binary, larger than 8 MiB, or missing). Mark it resolved anyway?"
                    .to_string();
                if file_missing {
                    detail.push_str(" This stages the file's deletion.");
                }
                Some(ConfirmRequest {
                    title: format!("Mark {path_text} resolved?"),
                    detail: Some(detail),
                    confirm: "Mark resolved".to_string(),
                    danger: false,
                })
            }
        },
        ConflictWriteKind::KeepFile => None,
    }
}

/// Resolved editor program and fixed arguments (split on whitespace, no shell).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn resolve_on_path(program: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    if program.is_empty() {
        return None;
    }
    let path_env = path_env?;
    std::env::split_paths(path_env)
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable(candidate))
}

/// Split one editor setting on whitespace without a shell and resolve the
/// first word on PATH. Returns `None` when the first word is not executable.
pub fn split_editor_command(value: &str, path_env: Option<&OsStr>) -> Option<EditorCommand> {
    let mut words = value.split_whitespace();
    let program_word = words.next()?;
    let program = resolve_on_path(program_word, path_env)?;
    Some(EditorCommand {
        program,
        args: words.map(OsString::from).collect(),
    })
}

/// Resolve `$VISUAL` first, then `$EDITOR`. Unusable values fall through.
pub fn resolve_editor_command(
    visual: Option<&str>,
    editor: Option<&str>,
    path_env: Option<&OsStr>,
) -> Option<EditorCommand> {
    for candidate in [visual, editor].into_iter().flatten() {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(command) = split_editor_command(trimmed, path_env) {
            return Some(command);
        }
    }
    None
}

fn open_read_only_fallback(
    state: &mut GitWorkspaceState,
    session: &str,
    path: &RepoPath,
    rex_bin: &str,
    now: Instant,
) -> bool {
    let absolute = state.repo.root.join(path.as_path());
    if !absolute.is_file() {
        ops::show_notice(state, false, "file is missing — use Delete file", now);
        return true;
    }
    ops::show_notice(state, false, "no usable $VISUAL/$EDITOR", now);
    let Some(anchor) = state.block_id.clone() else {
        ops::show_notice(
            state,
            false,
            "no usable $VISUAL/$EDITOR — workspace block unknown",
            now,
        );
        return true;
    };
    if crate::panel::open_working_file_in_viewer(
        &state.repo.root,
        path.as_path(),
        session,
        &anchor,
        rex_bin,
    )
    .is_none()
    {
        ops::show_notice(
            state,
            false,
            "no usable $VISUAL/$EDITOR — couldn't open viewer pane",
            now,
        );
    }
    true
}

/// Open the conflicted working-tree file in `$VISUAL`/`$EDITOR` through a
/// Rex split beside the workspace. Without a usable editor, open the file in
/// the read-only viewer split and say how to configure one.
pub fn open_in_editor(
    state: &mut GitWorkspaceState,
    session: &str,
    path: &RepoPath,
    now: Instant,
) -> bool {
    let visual = std::env::var("VISUAL").ok();
    let editor = std::env::var("EDITOR").ok();
    let path_env = std::env::var_os("PATH");
    let command = resolve_editor_command(visual.as_deref(), editor.as_deref(), path_env.as_deref());
    let rex = ops::resolve_rex_bin();
    open_in_editor_with(state, session, path, command, &rex, now)
}

/// Test seam for [`open_in_editor`] with an explicit editor and rex binary.
pub fn open_in_editor_with(
    state: &mut GitWorkspaceState,
    session: &str,
    path: &RepoPath,
    command: Option<EditorCommand>,
    rex_bin: &str,
    now: Instant,
) -> bool {
    let Some(command) = command else {
        return open_read_only_fallback(state, session, path, rex_bin, now);
    };
    let Some(anchor) = state.block_id.clone() else {
        ops::show_notice(
            state,
            false,
            "couldn't open editor: workspace block unknown",
            now,
        );
        return true;
    };
    let absolute = state.repo.root.join(path.as_path());
    let mut args = command.args;
    args.push(absolute.as_os_str().to_os_string());
    let path_text = crate::render::sanitize_terminal_line(&path.display_lossy());
    let label = format!("edit {path_text}");
    let launched = crate::rex_run::run_split_block(&crate::rex_run::SplitRun {
        rex: rex_bin,
        session,
        anchor: &anchor,
        split: "right",
        ratio: Some("50"),
        label: &label,
        cwd: &state.repo.root,
        program: &command.program,
        args: &args,
    });
    if launched.is_some() {
        ops::show_notice(state, true, format!("opened {path_text} in editor"), now);
    } else {
        ops::show_notice(state, false, "couldn't open editor pane", now);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_workspace::state::ViewState;

    fn path() -> RepoPath {
        RepoPath::new("src/file with space.txt").unwrap()
    }

    #[test]
    fn side_labels_truncate_in_the_middle() {
        assert_eq!(truncate_side_label("main"), "main");
        let short = "x".repeat(MAX_SIDE_LABEL_CHARS);
        assert_eq!(truncate_side_label(&short), short);
        let long = "feature/very-long-branch-name-that-overflows";
        let truncated = truncate_side_label(long);
        assert_eq!(truncated.chars().count(), MAX_SIDE_LABEL_CHARS);
        assert!(truncated.contains('…'), "{truncated}");
        assert!(truncated.starts_with("feature/ver"), "{truncated}");
        assert!(truncated.ends_with("overflows"), "{truncated}");
    }

    #[test]
    fn actions_follow_conflict_kind() {
        let labels = SideLabels {
            ours: "main".to_string(),
            theirs: "feature/x".to_string(),
        };
        let both = available_actions(ConflictKind::BothModified, &labels);
        assert_eq!(both.len(), 3);
        assert!(matches!(
            &both[0],
            ConflictWriteKind::TakeSide {
                side: Side::Ours,
                ..
            }
        ));
        assert!(matches!(
            &both[1],
            ConflictWriteKind::TakeSide {
                side: Side::Theirs,
                ..
            }
        ));
        assert_eq!(both[2], ConflictWriteKind::MarkResolved);

        let one = available_actions(ConflictKind::DeletedByThem, &labels);
        assert_eq!(
            one,
            vec![ConflictWriteKind::KeepFile, ConflictWriteKind::DeleteFile]
        );
        // ours has the file, theirs deleted it.
        assert_eq!(
            action_for_side(ConflictKind::DeletedByThem, Side::Ours, &labels),
            Some(ConflictWriteKind::KeepFile)
        );
        assert_eq!(
            action_for_side(ConflictKind::DeletedByThem, Side::Theirs, &labels),
            Some(ConflictWriteKind::DeleteFile)
        );
        // ours deleted it, theirs has the file.
        assert_eq!(
            action_for_side(ConflictKind::DeletedByUs, Side::Ours, &labels),
            Some(ConflictWriteKind::DeleteFile)
        );
        assert_eq!(
            action_for_side(ConflictKind::DeletedByUs, Side::Theirs, &labels),
            Some(ConflictWriteKind::KeepFile)
        );
        assert_eq!(
            action_for_side(ConflictKind::BothModified, Side::Theirs, &labels),
            Some(ConflictWriteKind::TakeSide {
                side: Side::Theirs,
                side_label: "feature/x".to_string()
            })
        );
        let both_deleted = available_actions(ConflictKind::BothDeleted, &labels);
        assert_eq!(both_deleted, vec![ConflictWriteKind::DeleteFile]);
    }

    #[test]
    fn confirmations_match_the_plan_wording() {
        let path = path();
        let labels = SideLabels {
            ours: "main".to_string(),
            theirs: "feature/x".to_string(),
        };
        let keep = ConflictWriteKind::TakeSide {
            side: Side::Ours,
            side_label: "main".to_string(),
        };
        let request = confirm_request(&path, &keep, MarkerScan::Present, false, &labels).unwrap();
        assert!(!request.danger);
        assert!(request.title.contains("Keep main"), "{}", request.title);
        assert!(request.title.contains("src/file with space.txt"));
        assert!(
            request
                .detail
                .as_deref()
                .unwrap()
                .contains("replaces the working-tree file with that side"),
        );
        assert!(
            request
                .detail
                .as_deref()
                .unwrap()
                .contains("your manual edits in it are lost"),
        );

        let delete = confirm_request(
            &path,
            &ConflictWriteKind::DeleteFile,
            MarkerScan::Absent,
            false,
            &labels,
        )
        .unwrap();
        assert!(delete.danger);
        assert!(delete.title.contains("Delete"));

        assert!(
            confirm_request(
                &path,
                &ConflictWriteKind::KeepFile,
                MarkerScan::Absent,
                false,
                &labels
            )
            .is_none()
        );
        assert!(
            confirm_request(
                &path,
                &ConflictWriteKind::MarkResolved,
                MarkerScan::Absent,
                false,
                &labels
            )
            .is_none()
        );
        let mark = confirm_request(
            &path,
            &ConflictWriteKind::MarkResolved,
            MarkerScan::Present,
            false,
            &labels,
        )
        .unwrap();
        assert!(mark.detail.as_deref().unwrap().contains("conflict markers"));

        let no_operation_labels = SideLabels {
            ours: "HEAD (main)".to_string(),
            theirs: "incoming / local changes".to_string(),
        };
        let keep_head = confirm_request(
            &path,
            &keep,
            MarkerScan::Absent,
            false,
            &no_operation_labels,
        )
        .unwrap();
        assert!(
            keep_head
                .detail
                .as_deref()
                .unwrap()
                .contains(
                    "the other side's changes in this file are discarded (uncommitted changes are lost; changes from a commit can be recovered from it)"
                ),
            "{keep_head:?}"
        );

        let squash_labels = SideLabels {
            ours: "HEAD (main)".to_string(),
            theirs: "squash: feature".to_string(),
        };
        let keep_head =
            confirm_request(&path, &keep, MarkerScan::Absent, false, &squash_labels).unwrap();
        assert!(
            keep_head
                .detail
                .as_deref()
                .unwrap()
                .contains("the other side's changes in this file are discarded"),
            "{keep_head:?}"
        );
    }

    #[test]
    fn mark_resolved_confirms_unknown_scan_and_missing_file() {
        let path = path();
        let labels = SideLabels {
            ours: "main".to_string(),
            theirs: "feature/x".to_string(),
        };
        let mark = confirm_request(
            &path,
            &ConflictWriteKind::MarkResolved,
            MarkerScan::Unknown,
            false,
            &labels,
        )
        .unwrap();
        assert_eq!(
            mark.detail.as_deref().unwrap(),
            "Couldn't check this file for conflict markers (binary, larger than 8 MiB, or missing). Mark it resolved anyway?"
        );

        let missing = confirm_request(
            &path,
            &ConflictWriteKind::MarkResolved,
            MarkerScan::Unknown,
            true,
            &labels,
        )
        .unwrap();
        assert_eq!(
            missing.detail.as_deref().unwrap(),
            "Couldn't check this file for conflict markers (binary, larger than 8 MiB, or missing). Mark it resolved anyway? This stages the file's deletion."
        );
    }

    #[test]
    fn menu_request_lists_allowed_actions_and_round_trips() {
        let labels = SideLabels {
            ours: "main".to_string(),
            theirs: "feature/x".to_string(),
        };
        let request = menu_request(&path(), ConflictKind::BothModified, &labels);
        assert_eq!(request.title, "Resolve conflict");
        let ids: Vec<&str> = request.options.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["ours", "theirs", "mark", "editor"]);
        let one = menu_request(&path(), ConflictKind::DeletedByThem, &labels);
        let ids: Vec<&str> = one.options.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["keep", "delete", "editor"]);
        let both_deleted = menu_request(&path(), ConflictKind::BothDeleted, &labels);
        let ids: Vec<&str> = both_deleted
            .options
            .iter()
            .map(|(id, _)| id.as_str())
            .collect();
        assert_eq!(ids, vec!["delete"]);
        assert_eq!(
            action_from_pick("ours", ConflictKind::BothModified, &labels),
            Some(ConflictWriteKind::TakeSide {
                side: Side::Ours,
                side_label: "main".to_string()
            })
        );
        assert_eq!(
            action_from_pick("theirs", ConflictKind::DeletedByUs, &labels),
            None
        );
    }

    #[test]
    fn editor_command_prefers_visual_splits_whitespace_and_requires_path() {
        let tmp = tempfile::tempdir().unwrap();
        crate::spawn::write_script(&tmp.path().join("vis"), "#!/bin/sh\n");
        crate::spawn::write_script(&tmp.path().join("ed"), "#!/bin/sh\n");
        let path_env = std::env::join_paths([tmp.path()]).unwrap();

        let visual =
            resolve_editor_command(Some("vis --wait"), Some("ed"), Some(path_env.as_os_str()))
                .unwrap();
        assert_eq!(visual.program, tmp.path().join("vis"));
        assert_eq!(visual.args, vec![OsString::from("--wait")]);

        let editor =
            resolve_editor_command(None, Some("ed -n +1"), Some(path_env.as_os_str())).unwrap();
        assert_eq!(editor.program, tmp.path().join("ed"));
        assert_eq!(
            editor.args,
            vec![OsString::from("-n"), OsString::from("+1")]
        );

        // Quoting is not interpreted: split on whitespace only.
        let quoted = split_editor_command(r#"ed "two words""#, Some(path_env.as_os_str())).unwrap();
        assert_eq!(
            quoted.args,
            vec![OsString::from("\"two"), OsString::from("words\"")]
        );

        // An unusable VISUAL falls through to EDITOR.
        let fallback =
            resolve_editor_command(Some("missing"), Some("ed"), Some(path_env.as_os_str()))
                .unwrap();
        assert_eq!(fallback.program, tmp.path().join("ed"));

        // Neither set, or first word not on PATH: no editor.
        assert!(resolve_editor_command(None, None, Some(path_env.as_os_str())).is_none());
        assert!(
            resolve_editor_command(
                Some("missing --wait"),
                Some("  "),
                Some(path_env.as_os_str())
            )
            .is_none()
        );
    }

    fn editor_state() -> GitWorkspaceState {
        let repo = rex_explorer_core::git::repo::RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: rex_explorer_core::git::repo::Head::Branch("main".to_string()),
            upstream: None,
        };
        let mut state = GitWorkspaceState::with_view(
            repo,
            ViewState::Changes {
                filter: super::super::state::ChangesFilter::All,
                selected: Some((
                    super::super::state::Side::Unstaged,
                    RepoPath::new("src/file.rs").unwrap(),
                )),
                scroll: 0,
            },
        );
        state.changes.head_oid =
            Some(rex_explorer_core::git::repo::Oid::new(&"a".repeat(40)).unwrap());
        state.block_id = Some("block:ws".to_string());
        state
    }

    #[cfg(unix)]
    #[test]
    fn open_editor_without_usable_editor_opens_working_file_viewer_split() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/file.rs"), "<<<<<<< ours\n").unwrap();
        let log = tmp.path().join("rex.log");
        let script = format!(
            r#"#!/bin/sh
for arg in "$@"; do printf '%s\n' "$arg" >> {log:?}; done
printf '{{"block_ids":["block:viewer"]}}\n'
"#
        );
        let rex = tmp.path().join("fake-rex");
        crate::spawn::write_script(&rex, &script);
        let mut state = editor_state();
        state.repo.root = root.clone();
        state.repo.git_dir = root.join(".git");
        state.changes.head_oid = None;
        state.block_id = Some("block:ws".to_string());
        let path = RepoPath::new("src/file.rs").unwrap();
        let now = Instant::now();
        assert!(open_in_editor_with(
            &mut state,
            "session:s",
            &path,
            None,
            rex.to_str().unwrap(),
            now
        ));
        assert_eq!(
            state
                .op
                .last_result
                .as_ref()
                .map(|result| result.message.as_str()),
            Some("no usable $VISUAL/$EDITOR")
        );
        assert!(
            !matches!(state.view, ViewState::Blob { .. }),
            "fallback must not open the HEAD blob: {:?}",
            state.view
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        let args: Vec<&str> = logged.lines().collect();
        let root_text = root.to_str().unwrap();
        let file_text = root.join("src/file.rs");
        let file_text = file_text.to_str().unwrap();
        let exe_text = std::env::current_exe()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(
            args,
            vec![
                "--autostart=false",
                "-s",
                "session:s",
                "run",
                "--json",
                "--focus=false",
                "--label",
                "rex-explorer viewer",
                "--shell=none",
                "-b",
                "block:ws",
                "--split",
                "right",
                "--ratio",
                "50",
                "-c",
                root_text,
                "--",
                &exe_text,
                "view",
                "--diff",
                "--root",
                root_text,
                file_text,
            ]
        );
    }

    #[test]
    fn open_editor_fallback_missing_file_shows_notice_only() {
        let mut state = editor_state();
        let path = RepoPath::new("src/missing.rs").unwrap();
        let now = Instant::now();
        assert!(open_in_editor_with(
            &mut state,
            "session:s",
            &path,
            None,
            "rex",
            now
        ));
        assert_eq!(
            state
                .op
                .last_result
                .as_ref()
                .map(|result| result.message.as_str()),
            Some("file is missing — use Delete file")
        );
        assert!(!matches!(state.view, ViewState::Blob { .. }));
    }

    #[cfg(unix)]
    #[test]
    fn open_editor_launches_rex_split_with_exact_argv() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("rex.log");
        let script = format!(
            r#"#!/bin/sh
for arg in "$@"; do printf '%s\n' "$arg" >> {log:?}; done
printf '{{"block_ids":["block:edit"]}}\n'
"#
        );
        let rex = tmp.path().join("fake-rex");
        crate::spawn::write_script(&rex, &script);
        let mut state = editor_state();
        let path = RepoPath::new("src/file.rs").unwrap();
        let command = EditorCommand {
            program: PathBuf::from("/usr/bin/editor"),
            args: vec![OsString::from("--wait"), OsString::from("two words")],
        };
        let now = Instant::now();
        assert!(open_in_editor_with(
            &mut state,
            "session:s",
            &path,
            Some(command),
            rex.to_str().unwrap(),
            now
        ));
        assert!(
            state
                .op
                .last_result
                .as_ref()
                .is_some_and(|r| r.ok && r.message == "opened src/file.rs in editor"),
            "{:?}",
            state.op.last_result
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        let args: Vec<&str> = logged.lines().collect();
        assert_eq!(
            args,
            vec![
                "--autostart=false",
                "-s",
                "session:s",
                "run",
                "--json",
                "--focus=false",
                "--label",
                "edit src/file.rs",
                "--shell=none",
                "-b",
                "block:ws",
                "--split",
                "right",
                "--ratio",
                "50",
                "-c",
                "/tmp/myrepo",
                "--",
                "/usr/bin/editor",
                "--wait",
                "two words",
                "/tmp/myrepo/src/file.rs",
            ]
        );
    }
}
