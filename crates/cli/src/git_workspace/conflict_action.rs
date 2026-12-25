//! Conflict-resolution choices, labels, and confirm/menu requests.
//!
//! Shared by the workspace renderer (action buttons), the key handler, and
//! the dialog runner in `ops.rs`.

use rex_explorer_core::git::conflict::{ConflictKind, Side, SideLabels};
use rex_explorer_core::git::repo::RepoPath;

use super::ops::{ConfirmRequest, PickRequest};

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
    let options = available_actions(kind, labels)
        .into_iter()
        .map(|action| (action.pick_id().to_string(), action.label()))
        .collect();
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
/// `markers_present` is whether the working-tree file still contains conflict
/// markers (checked at dialog time).
pub fn confirm_request(
    path: &RepoPath,
    action: &ConflictWriteKind,
    markers_present: bool,
) -> Option<ConfirmRequest> {
    let path_text = crate::render::sanitize_terminal_line(&path.display_lossy());
    match action {
        ConflictWriteKind::TakeSide { side_label, .. } => Some(ConfirmRequest {
            title: format!("Keep {side_label} in {path_text}?"),
            detail: Some(
                "This replaces the working-tree file with that side; your manual edits in it are lost."
                    .to_string(),
            ),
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
        ConflictWriteKind::MarkResolved if markers_present => Some(ConfirmRequest {
            title: format!("Mark {path_text} resolved?"),
            detail: Some(
                "The file still has conflict markers. Mark it resolved anyway?".to_string(),
            ),
            confirm: "Mark resolved".to_string(),
            danger: false,
        }),
        ConflictWriteKind::KeepFile | ConflictWriteKind::MarkResolved => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let keep = ConflictWriteKind::TakeSide {
            side: Side::Ours,
            side_label: "main".to_string(),
        };
        let request = confirm_request(&path, &keep, false).unwrap();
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

        let delete = confirm_request(&path, &ConflictWriteKind::DeleteFile, false).unwrap();
        assert!(delete.danger);
        assert!(delete.title.contains("Delete"));

        assert!(confirm_request(&path, &ConflictWriteKind::KeepFile, false).is_none());
        assert!(confirm_request(&path, &ConflictWriteKind::MarkResolved, false).is_none());
        let mark = confirm_request(&path, &ConflictWriteKind::MarkResolved, true).unwrap();
        assert!(mark.detail.as_deref().unwrap().contains("conflict markers"));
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
        assert_eq!(ids, vec!["ours", "theirs", "mark"]);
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
}
