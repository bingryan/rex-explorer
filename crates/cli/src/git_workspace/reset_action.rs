//! Reset-current-branch dialog flow (Soft / Mixed / Hard) and the Commit
//! menu that routes into it.

use rex_explorer_core::git::in_progress;
use rex_explorer_core::git::refs::{RefKind, refs};
use rex_explorer_core::git::repo::{Head, Oid, RepositoryContext};
use rex_explorer_core::git::reset::{self, ResetMode, ResetPreview};

use super::ops::{self, ConfirmRequest, PickRequest};
use super::state::short_oid;

/// Action label shown on Commit Detail and in the Graph row menu.
pub const RESET_LABEL: &str = "Reset current branch to here…";

/// Picker ids.
pub const PICK_SOFT: &str = "soft";
pub const PICK_MIXED: &str = "mixed";
pub const PICK_HARD: &str = "hard";

/// Menu id for the reset choice in the Graph row menu.
pub const MENU_RESET: &str = "reset";
/// Menu id for creating a tag at the selected commit.
pub const MENU_CREATE_TAG: &str = "create_tag";
/// Prefix for menu ids that open the tag menu for an existing tag.
pub const TAG_MENU_PREFIX: &str = "tag:";
pub const MENU_CANCEL: &str = "cancel";

/// Human label for the current HEAD: the branch name, or `detached HEAD`.
pub fn head_label(repo: &RepositoryContext) -> String {
    match &repo.head {
        Head::Branch(name) => crate::render::sanitize_terminal_line(name),
        Head::Unborn(name) => format!("unborn {}", crate::render::sanitize_terminal_line(name)),
        Head::Detached(_) => "detached HEAD".to_string(),
    }
}

pub fn is_detached(repo: &RepositoryContext) -> bool {
    matches!(repo.head, Head::Detached(_))
}

/// Map a picker id back to its mode.
pub fn mode_from_pick(id: &str) -> Option<ResetMode> {
    match id {
        PICK_SOFT => Some(ResetMode::Soft),
        PICK_MIXED => Some(ResetMode::Mixed),
        PICK_HARD => Some(ResetMode::Hard),
        _ => None,
    }
}

fn clean(text: &str) -> String {
    crate::render::sanitize_terminal_line(text)
}

fn plural(count: usize, singular: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {singular}s")
    }
}

/// Picker offering Soft, Mixed, and Hard with one-line explanations.
pub fn mode_pick_request(preview: &ResetPreview, head_label: &str, subject: &str) -> PickRequest {
    let short = short_oid(&preview.target);
    let subject = clean(subject);
    PickRequest {
        title: "Reset current branch to here".to_string(),
        detail: Some(format!(
            "{head_label} → {short} {subject} (HEAD {})",
            short_oid(&preview.head)
        )),
        options: vec![
            (
                PICK_SOFT.to_string(),
                "Soft — keep changes staged".to_string(),
            ),
            (
                PICK_MIXED.to_string(),
                "Mixed — keep changes unstaged".to_string(),
            ),
            (
                PICK_HARD.to_string(),
                "Hard — discard all tracked changes".to_string(),
            ),
        ],
    }
}

/// Confirmation for the chosen reset mode. Hard is a danger confirmation
/// listing the staged/unstaged counts that are lost and noting untracked
/// files survive.
pub fn reset_confirmation(
    mode: ResetMode,
    preview: &ResetPreview,
    head_label: &str,
    subject: &str,
    detached: bool,
) -> ConfirmRequest {
    let short = short_oid(&preview.target);
    let subject = clean(subject);
    let mut parts = Vec::new();
    match mode {
        ResetMode::Soft => parts.push(
            "Soft keeps changes staged: the index and working tree are not touched.".to_string(),
        ),
        ResetMode::Mixed => parts.push(
            "Mixed keeps changes unstaged: the index is reset and the working tree is not touched."
                .to_string(),
        ),
        ResetMode::Hard => {
            parts.push(format!(
                "Hard discards changes in {} ({} staged, {} unstaged); untracked files are kept.",
                plural(preview.lost_files, "file"),
                preview.staged_files,
                preview.unstaged_files,
            ));
            if preview.conflicted_files > 0 {
                parts.push(if preview.conflicted_files == 1 {
                    "1 conflicted file and any resolution in it is lost.".to_string()
                } else {
                    format!(
                        "{} conflicted files and any resolution in them are lost.",
                        preview.conflicted_files
                    )
                });
            }
            if preview.submodule_changes > 0 {
                parts.push(format!(
                    "{}: recorded commits reset, submodule work trees untouched.",
                    plural(preview.submodule_changes, "submodule change")
                ));
            }
        }
    }
    if detached {
        parts.push("detached HEAD moves; no branch changes.".to_string());
    }
    if preview.commits_leaving > 0 {
        let count = preview.commits_leaving;
        parts.push(if count == 1 {
            "1 commit leaves the branch.".to_string()
        } else {
            format!("{count} commits leave the branch.")
        });
    }
    ConfirmRequest {
        title: format!("Reset {head_label} to {short} {subject}?"),
        detail: Some(parts.join(" ")),
        confirm: format!("Reset {}", mode.label()),
        danger: mode == ResetMode::Hard,
    }
}

/// Graph row native menu request. Existing tags on the commit are listed as
/// `Tag <name>…` entries that open the tag menu.
pub fn commit_menu_request(oid: &Oid, subject: &str, tags: &[String]) -> PickRequest {
    let mut options = vec![(
        MENU_CREATE_TAG.to_string(),
        super::tag_action::CREATE_TAG_LABEL.to_string(),
    )];
    for tag in tags {
        options.push((
            format!("{TAG_MENU_PREFIX}{tag}"),
            format!("Tag {}…", clean(tag)),
        ));
    }
    options.push((MENU_RESET.to_string(), RESET_LABEL.to_string()));
    options.push((MENU_CANCEL.to_string(), "Cancel".to_string()));
    PickRequest {
        title: format!("Commit {}", short_oid(oid)),
        detail: Some(clean(subject)),
        options,
    }
}

/// Run the reset dialog: preview, mode picker, confirmation, and return the
/// expectation-bearing outcome. Refuses while another operation is in
/// progress, on an unborn HEAD, or when the target is not a commit.
pub fn run_dialog_with_bin(
    bin: &str,
    session: &str,
    mut repo: RepositoryContext,
    target: &Oid,
    subject: &str,
) -> ops::DialogOutcome {
    if let Err(error) = repo.refresh() {
        return ops::DialogOutcome::Failed(error.to_string());
    }
    if let Err(error) = in_progress::refuse_in_progress(&repo, "reset") {
        return ops::DialogOutcome::Failed(ops::format_plain_error(error));
    }
    // The picker only needs HEAD/target/counts; soft previews skip the
    // overwrite check.
    let preview = match reset::reset_preview(&repo, target, ResetMode::Soft) {
        Ok(preview) => preview,
        Err(error) => return ops::DialogOutcome::Failed(ops::format_plain_error(error)),
    };
    let label = head_label(&repo);
    let detached = is_detached(&repo);
    let Some(choice) =
        ops::run_pick_with_bin(bin, session, &mode_pick_request(&preview, &label, subject))
    else {
        return ops::DialogOutcome::Cancelled;
    };
    let Some(mode) = mode_from_pick(&choice) else {
        return ops::DialogOutcome::Cancelled;
    };
    // Recompute the preview after the mode pick so the confirmation reflects
    // the current work tree, then fingerprint the state it is confirmed against.
    let preview = match reset::reset_preview(&repo, &preview.target, mode) {
        Ok(preview) => preview,
        Err(error) => return ops::DialogOutcome::Failed(ops::format_plain_error(error)),
    };
    if mode == ResetMode::Hard && !preview.untracked_overwritten.is_empty() {
        let notice = reset::untracked_overwrite_notice(&preview.untracked_overwritten);
        return ops::DialogOutcome::Failed(clean(&notice));
    }
    let fingerprint = match reset::reset_fingerprint(&repo, mode) {
        Ok(fingerprint) => fingerprint,
        Err(error) => return ops::DialogOutcome::Failed(ops::format_plain_error(error)),
    };
    let confirm = reset_confirmation(mode, &preview, &label, subject, detached);
    if !ops::run_confirm_with_bin(bin, session, &confirm) {
        return ops::DialogOutcome::Cancelled;
    }
    ops::DialogOutcome::Reset {
        repo,
        mode,
        target: preview.target,
        fingerprint,
    }
}

/// Open the Graph row native menu; picking reset continues into the reset
/// dialog flow.
pub fn run_commit_menu_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    target: &Oid,
    subject: &str,
) -> ops::DialogOutcome {
    let tags: Vec<String> = match refs(&repo) {
        Ok(refs) => refs
            .into_iter()
            .filter(|git_ref| git_ref.kind == RefKind::Tag && git_ref.target == *target)
            .map(|git_ref| git_ref.name)
            .collect(),
        Err(error) => return ops::DialogOutcome::Failed(ops::format_plain_error(error)),
    };
    let Some(choice) =
        ops::run_pick_with_bin(bin, session, &commit_menu_request(target, subject, &tags))
    else {
        return ops::DialogOutcome::Cancelled;
    };
    if let Some(name) = choice.strip_prefix(TAG_MENU_PREFIX) {
        if !tags.iter().any(|tag| tag == name) {
            return ops::DialogOutcome::Cancelled;
        }
        return super::tag_action::run_tag_menu_dialog_with_bin(bin, session, repo, name);
    }
    match choice.as_str() {
        MENU_CREATE_TAG => {
            super::tag_action::run_create_tag_dialog_with_bin(bin, session, repo, target, subject)
        }
        MENU_RESET => run_dialog_with_bin(bin, session, repo, target, subject),
        _ => ops::DialogOutcome::Cancelled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rex_explorer_core::git::repo::RepositoryContext;
    use std::path::PathBuf;

    fn oid(ch: char) -> Oid {
        Oid::new(&ch.to_string().repeat(40)).unwrap()
    }

    fn preview(staged: usize, unstaged: usize, leaving: usize) -> ResetPreview {
        ResetPreview {
            head: oid('c'),
            target: oid('a'),
            staged_files: staged,
            unstaged_files: unstaged,
            lost_files: staged + unstaged,
            untracked_files: 2,
            untracked_overwritten: Vec::new(),
            conflicted_files: 0,
            submodule_changes: 0,
            commits_leaving: leaving,
            commits_gained: 0,
            target_reachable_from_head: true,
        }
    }

    fn repo() -> RepositoryContext {
        RepositoryContext {
            root: PathBuf::from("/tmp/repo"),
            git_dir: PathBuf::from("/tmp/repo/.git"),
            head: Head::Branch("main".into()),
            upstream: None,
        }
    }

    #[test]
    fn picker_offers_three_modes_with_explanations_and_ids_round_trip() {
        let request = mode_pick_request(&preview(1, 2, 3), "main", "Commit subject");
        let ids: Vec<&str> = request.options.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["soft", "mixed", "hard"]);
        assert!(request.options[0].1.contains("keep changes staged"));
        assert!(request.options[1].1.contains("keep changes unstaged"));
        assert!(request.options[2].1.contains("discard all tracked changes"));
        assert_eq!(mode_from_pick("soft"), Some(ResetMode::Soft));
        assert_eq!(mode_from_pick("mixed"), Some(ResetMode::Mixed));
        assert_eq!(mode_from_pick("hard"), Some(ResetMode::Hard));
        assert_eq!(mode_from_pick("other"), None);
        assert!(request.detail.unwrap().contains("main → aaaaaaa"));
    }

    #[test]
    fn confirmations_describe_mode_counts_and_danger_only_for_hard() {
        let sample = preview(2, 1, 3);
        let soft = reset_confirmation(ResetMode::Soft, &sample, "main", "Subject", false);
        assert!(!soft.danger);
        assert_eq!(soft.title, "Reset main to aaaaaaa Subject?");
        assert!(soft.detail.as_deref().unwrap().contains("staged"));
        assert!(
            soft.detail
                .as_deref()
                .unwrap()
                .contains("3 commits leave the branch")
        );
        assert_eq!(soft.confirm, "Reset soft");

        let mixed = reset_confirmation(ResetMode::Mixed, &sample, "main", "Subject", false);
        assert!(!mixed.danger);
        assert!(mixed.detail.as_deref().unwrap().contains("unstaged"));

        let hard = reset_confirmation(ResetMode::Hard, &sample, "main", "Subject", false);
        assert!(hard.danger);
        let detail = hard.detail.as_deref().unwrap();
        assert!(
            detail.contains("Hard discards changes in 3 files (2 staged, 1 unstaged)"),
            "{detail}"
        );
        assert!(detail.contains("untracked files are kept"), "{detail}");
        assert!(detail.contains("3 commits leave the branch"), "{detail}");
        assert!(!detail.contains("conflicted"), "{detail}");
        assert!(!detail.contains("submodule"), "{detail}");

        let mut extra = sample.clone();
        extra.lost_files = 1;
        extra.conflicted_files = 2;
        extra.submodule_changes = 1;
        let extra_confirm = reset_confirmation(ResetMode::Hard, &extra, "main", "Subject", false);
        let extra_detail = extra_confirm.detail.as_deref().unwrap();
        assert!(
            extra_detail.contains("1 file (2 staged, 1 unstaged)"),
            "{extra_detail}"
        );
        assert!(
            extra_detail.contains("2 conflicted files and any resolution in them are lost."),
            "{extra_detail}"
        );
        assert!(
            extra_detail.contains(
                "1 submodule change: recorded commits reset, submodule work trees untouched."
            ),
            "{extra_detail}"
        );
        let mut two_submodules = extra.clone();
        two_submodules.submodule_changes = 2;
        let two_detail =
            reset_confirmation(ResetMode::Hard, &two_submodules, "main", "Subject", false)
                .detail
                .unwrap();
        assert!(
            two_detail.contains(
                "2 submodule changes: recorded commits reset, submodule work trees untouched."
            ),
            "{two_detail}"
        );

        let mut one_conflict = sample.clone();
        one_conflict.conflicted_files = 1;
        let one_confirm =
            reset_confirmation(ResetMode::Hard, &one_conflict, "main", "Subject", false);
        assert!(
            one_confirm
                .detail
                .as_deref()
                .unwrap()
                .contains("1 conflicted file and any resolution in it is lost."),
            "{one_confirm:?}"
        );

        let detached =
            reset_confirmation(ResetMode::Mixed, &sample, "detached HEAD", "Subject", true);
        assert!(detached.title.starts_with("Reset detached HEAD to"));
        assert!(
            detached
                .detail
                .as_deref()
                .unwrap()
                .contains("detached HEAD moves; no branch changes")
        );

        // No "commits leave" text when nothing leaves the branch.
        let no_leaving = reset_confirmation(ResetMode::Soft, &preview(0, 0, 0), "main", "S", false);
        assert!(
            !no_leaving.detail.as_deref().unwrap().contains("leave"),
            "{no_leaving:?}"
        );
    }

    #[test]
    fn head_label_reports_branch_and_detached() {
        assert_eq!(head_label(&repo()), "main");
        let mut detached = repo();
        detached.head = Head::Detached(oid('a'));
        assert_eq!(head_label(&detached), "detached HEAD");
        assert!(is_detached(&detached));
        assert!(!is_detached(&repo()));
    }

    #[test]
    fn commit_menu_offers_create_tag_reset_and_cancel() {
        let menu = commit_menu_request(&oid('a'), "Subject", &[]);
        assert_eq!(menu.title, "Commit aaaaaaa");
        let ids: Vec<&str> = menu.options.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["create_tag", "reset", "cancel"]);
        assert_eq!(
            menu.options[0].1,
            super::super::tag_action::CREATE_TAG_LABEL
        );
        assert_eq!(menu.options[1].1, RESET_LABEL);
    }

    #[test]
    fn commit_menu_lists_tags_on_the_commit() {
        let tags = vec!["release".to_string(), "v1.0".to_string()];
        let menu = commit_menu_request(&oid('a'), "Subject", &tags);
        let ids: Vec<&str> = menu.options.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["create_tag", "tag:release", "tag:v1.0", "reset", "cancel"]
        );
        assert_eq!(menu.options[1].1, "Tag release…");
        assert_eq!(menu.options[2].1, "Tag v1.0…");
    }
}
