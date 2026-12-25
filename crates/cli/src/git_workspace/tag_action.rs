//! Tag dialogs: create a tag at a commit, push one tag to a remote, delete a
//! local tag, and copy a tag name.

use rex_explorer_core::git::repo::{Oid, RepositoryContext};
use rex_explorer_core::git::sync;
use rex_explorer_core::git::tag;

use super::ops::{self, ConfirmRequest, InputRequest, PickRequest};
use super::state::short_oid;

/// Action label shown in the Commit Detail / Graph row menu.
pub const CREATE_TAG_LABEL: &str = "Create tag here…";

/// Tag menu choice ids.
pub const MENU_PUSH: &str = "push";
pub const MENU_DELETE: &str = "delete";
pub const MENU_COPY: &str = "copy";
pub const MENU_CANCEL: &str = "cancel";

/// A tag action routed from the sidebar (the workspace owns the dialogs and
/// the writes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagAction {
    Push,
    Delete,
}

impl TagAction {
    pub fn as_str(self) -> &'static str {
        match self {
            TagAction::Push => "push",
            TagAction::Delete => "delete",
        }
    }

    pub fn from_wire(name: &str) -> Option<Self> {
        match name {
            "push" => Some(TagAction::Push),
            "delete" => Some(TagAction::Delete),
            _ => None,
        }
    }
}

fn clean(text: &str) -> String {
    crate::render::sanitize_terminal_line(text)
}

/// Text input for the tag name.
pub fn create_tag_input_request(target: &Oid, subject: &str) -> InputRequest {
    InputRequest {
        title: format!("Create tag at {} {}", short_oid(target), clean(subject)),
        placeholder: Some("v1.0.0".to_string()),
        value: None,
    }
}

/// Optional message input: an empty answer creates a lightweight tag.
pub fn tag_message_input_request(name: &str) -> InputRequest {
    InputRequest {
        title: format!("Tag message for {} (empty = lightweight)", clean(name)),
        placeholder: Some("Release notes (optional)".to_string()),
        value: None,
    }
}

/// Default remote for pushing a tag: the branch's upstream remote, else
/// `origin`, else the sole configured remote.
pub fn default_tag_remote(repo: &RepositoryContext, remotes: &[String]) -> Option<String> {
    if remotes.is_empty() {
        return None;
    }
    if let Some(remote) = sync::branch_remote(repo).ok().flatten()
        && remotes.contains(&remote)
    {
        return Some(remote);
    }
    if remotes.iter().any(|remote| remote == "origin") {
        return Some("origin".to_string());
    }
    (remotes.len() == 1).then(|| remotes[0].clone())
}

/// Tag action menu for a tag chip / tag row.
pub fn tag_menu_request(
    name: &str,
    target: &Oid,
    subject: &str,
    default_remote: Option<&str>,
) -> PickRequest {
    let push_label = match default_remote {
        Some(remote) => format!("Push tag to {}…", clean(remote)),
        None => "Push tag…".to_string(),
    };
    PickRequest {
        title: format!("Tag {}", clean(name)),
        detail: Some(format!("{} {}", short_oid(target), clean(subject))),
        options: vec![
            (MENU_PUSH.to_string(), push_label),
            (MENU_DELETE.to_string(), "Delete local tag".to_string()),
            (MENU_COPY.to_string(), "Copy name".to_string()),
            (MENU_CANCEL.to_string(), "Cancel".to_string()),
        ],
    }
}

/// Remote picker used when several remotes exist; the default comes first.
pub fn push_tag_remote_request(
    name: &str,
    target: &Oid,
    subject: &str,
    remotes: &[String],
    default_remote: Option<&str>,
) -> PickRequest {
    let mut ordered: Vec<String> = Vec::new();
    if let Some(default) = default_remote
        && remotes.iter().any(|remote| remote == default)
    {
        ordered.push(default.to_string());
    }
    for remote in remotes {
        if !ordered.contains(remote) {
            ordered.push(remote.clone());
        }
    }
    let detail = match default_remote {
        Some(remote) => format!(
            "{} {} · default remote: {}",
            short_oid(target),
            clean(subject),
            clean(remote)
        ),
        None => format!("{} {}", short_oid(target), clean(subject)),
    };
    PickRequest {
        title: format!("Push tag {} to which remote?", clean(name)),
        detail: Some(detail),
        options: ordered
            .into_iter()
            .map(|remote| (remote.clone(), remote))
            .collect(),
    }
}

/// Danger confirmation for deleting a local tag. Names the commit subject
/// and short SHA and states that remote copies are not deleted.
pub fn tag_delete_confirmation(name: &str, target: &Oid, subject: &str) -> ConfirmRequest {
    ConfirmRequest {
        title: format!("Delete local tag {}?", clean(name)),
        detail: Some(format!(
            "{} {}\nDeleting removes only the local tag; remote copies are not deleted.",
            short_oid(target),
            clean(subject)
        )),
        confirm: "Delete tag".to_string(),
        danger: true,
    }
}

/// Run the create-tag dialog: input name → optional message (empty =
/// lightweight) → confirmed write.
pub fn run_create_tag_dialog_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    target: &Oid,
    subject: &str,
) -> ops::DialogOutcome {
    let Some(raw) =
        ops::run_input_with_bin(bin, session, &create_tag_input_request(target, subject))
    else {
        return ops::DialogOutcome::Cancelled;
    };
    let name = raw.trim().to_string();
    if name.is_empty() {
        return ops::DialogOutcome::Cancelled;
    }
    if let Err(error) = tag::validate_tag_name(&repo, &name) {
        return ops::DialogOutcome::Failed(ops::format_plain_error(error));
    }
    if tag::tag_details(&repo, &name).is_ok() {
        return ops::DialogOutcome::Failed(format!("tag {name} already exists"));
    }
    let Some(message_raw) =
        ops::run_optional_input_with_bin(bin, session, &tag_message_input_request(&name))
    else {
        return ops::DialogOutcome::Cancelled;
    };
    let message = (!message_raw.trim().is_empty()).then_some(message_raw);
    ops::DialogOutcome::CreateTag {
        repo,
        name,
        target: target.clone(),
        message,
    }
}

fn push_tag_dialog_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    name: &str,
    target: &Oid,
    subject: &str,
) -> ops::DialogOutcome {
    let remotes = match sync::remotes(&repo) {
        Ok(remotes) => remotes,
        Err(error) => return ops::DialogOutcome::Failed(ops::format_plain_error(error)),
    };
    if remotes.is_empty() {
        return ops::DialogOutcome::Failed("no remotes configured".to_string());
    }
    let default = default_tag_remote(&repo, &remotes);
    let remote = if remotes.len() == 1 {
        remotes[0].clone()
    } else {
        let request = push_tag_remote_request(name, target, subject, &remotes, default.as_deref());
        match ops::run_pick_with_bin(bin, session, &request) {
            Some(choice) if remotes.contains(&choice) => choice,
            _ => return ops::DialogOutcome::Cancelled,
        }
    };
    ops::DialogOutcome::PushTag {
        repo,
        name: name.to_string(),
        remote,
    }
}

fn delete_tag_dialog_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    name: &str,
) -> ops::DialogOutcome {
    let details = match tag::tag_details(&repo, name) {
        Ok(details) => details,
        Err(error) => return ops::DialogOutcome::Failed(ops::format_plain_error(error)),
    };
    let target = details.target;
    let subject = ops::commit_subject(&repo, &target).unwrap_or_else(|| short_oid(&target));
    let confirm = tag_delete_confirmation(name, &target, &subject);
    if ops::run_confirm_with_bin(bin, session, &confirm) {
        ops::DialogOutcome::DeleteTag {
            repo,
            name: name.to_string(),
            expected_oid: details.ref_oid,
        }
    } else {
        ops::DialogOutcome::Cancelled
    }
}

/// Run the tag action menu: pick an action, then the push remote picker or
/// delete confirmation when needed.
pub fn run_tag_menu_dialog_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    name: &str,
) -> ops::DialogOutcome {
    let details = match tag::tag_details(&repo, name) {
        Ok(details) => details,
        Err(error) => return ops::DialogOutcome::Failed(ops::format_plain_error(error)),
    };
    let target = details.target;
    let subject = ops::commit_subject(&repo, &target).unwrap_or_else(|| short_oid(&target));
    let remotes = sync::remotes(&repo).unwrap_or_default();
    let default = default_tag_remote(&repo, &remotes);
    let request = tag_menu_request(name, &target, &subject, default.as_deref());
    let Some(choice) = ops::run_pick_with_bin(bin, session, &request) else {
        return ops::DialogOutcome::Cancelled;
    };
    match choice.as_str() {
        MENU_PUSH => push_tag_dialog_with_bin(bin, session, repo, name, &target, &subject),
        MENU_DELETE => delete_tag_dialog_with_bin(bin, session, repo, name),
        MENU_COPY => ops::DialogOutcome::CopyTagName {
            name: name.to_string(),
        },
        _ => ops::DialogOutcome::Cancelled,
    }
}

/// Run one tag action routed from the sidebar against `expected_target`.
/// Refuses when the tag moved since the sidebar row was loaded.
pub fn run_tag_action_with_bin(
    bin: &str,
    session: &str,
    repo: RepositoryContext,
    name: &str,
    expected_target: &Oid,
    action: TagAction,
) -> ops::DialogOutcome {
    let details = match tag::tag_details(&repo, name) {
        Ok(details) => details,
        Err(error) => return ops::DialogOutcome::Failed(ops::format_plain_error(error)),
    };
    if details.target != *expected_target {
        return ops::DialogOutcome::Failed(format!(
            "tag {name} moved to {} — try again",
            short_oid(&details.target)
        ));
    }
    let subject =
        ops::commit_subject(&repo, &details.target).unwrap_or_else(|| short_oid(&details.target));
    match action {
        TagAction::Push => {
            push_tag_dialog_with_bin(bin, session, repo, name, &details.target, &subject)
        }
        TagAction::Delete => delete_tag_dialog_with_bin(bin, session, repo, name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rex_explorer_core::git::repo::Head;
    use std::path::PathBuf;

    fn oid(ch: char) -> Oid {
        Oid::new(&ch.to_string().repeat(40)).unwrap()
    }

    fn repo_with_remote(name: &str) -> RepositoryContext {
        RepositoryContext {
            root: PathBuf::from("/tmp/repo"),
            git_dir: PathBuf::from("/tmp/repo/.git"),
            head: Head::Branch(name.into()),
            upstream: None,
        }
    }

    #[test]
    fn tag_menu_offers_push_delete_copy_and_cancel_with_default_remote() {
        let menu = tag_menu_request("v1.0", &oid('a'), "Release", Some("origin"));
        assert_eq!(menu.title, "Tag v1.0");
        let ids: Vec<&str> = menu.options.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["push", "delete", "copy", "cancel"]);
        assert_eq!(menu.options[0].1, "Push tag to origin…");
        assert_eq!(menu.options[1].1, "Delete local tag");
        assert_eq!(menu.options[2].1, "Copy name");
        let detail = menu.detail.unwrap();
        assert!(detail.contains("aaaaaaa"), "{detail}");
        assert!(detail.contains("Release"), "{detail}");

        let no_remote = tag_menu_request("v1.0", &oid('a'), "Release", None);
        assert_eq!(no_remote.options[0].1, "Push tag…");
    }

    #[test]
    fn push_remote_picker_puts_default_first_and_lists_all_remotes() {
        let remotes = vec!["backup".to_string(), "origin".to_string()];
        let picker =
            push_tag_remote_request("v1.0", &oid('b'), "Release", &remotes, Some("backup"));
        let ids: Vec<&str> = picker.options.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["backup", "origin"]);
        assert!(picker.title.contains("v1.0"), "{:?}", picker.title);
        assert!(
            picker
                .detail
                .as_deref()
                .unwrap()
                .contains("default remote: backup"),
            "{:?}",
            picker.detail
        );
    }

    #[test]
    fn delete_confirmation_is_danger_and_names_subject_short_sha_and_remotes() {
        let confirm = tag_delete_confirmation("v1.0", &oid('a'), "Release commit subject");
        assert!(confirm.danger);
        assert_eq!(confirm.title, "Delete local tag v1.0?");
        let detail = confirm.detail.unwrap();
        assert!(detail.contains("aaaaaaa"), "{detail}");
        assert!(detail.contains("Release commit subject"), "{detail}");
        assert!(detail.contains("remote copies are not deleted"), "{detail}");
        assert_eq!(confirm.confirm, "Delete tag");
    }

    #[test]
    fn create_tag_inputs_name_placeholder_and_optional_message() {
        let name = create_tag_input_request(&oid('a'), "Subject");
        assert!(
            name.title.contains("Create tag at aaaaaaa Subject"),
            "{:?}",
            name.title
        );
        assert_eq!(name.placeholder.as_deref(), Some("v1.0.0"));
        assert!(name.value.is_none());

        let message = tag_message_input_request("v1.0");
        assert!(
            message.title.contains("Tag message for v1.0"),
            "{:?}",
            message.title
        );
        assert!(
            message.title.contains("empty = lightweight"),
            "{:?}",
            message.title
        );
    }

    #[test]
    fn default_tag_remote_prefers_branch_remote_then_origin() {
        let repo = repo_with_remote("main");
        assert_eq!(default_tag_remote(&repo, &[]), None);
        assert_eq!(
            default_tag_remote(&repo, &["origin".to_string()]),
            Some("origin".to_string())
        );
        assert_eq!(
            default_tag_remote(&repo, &["backup".to_string(), "origin".to_string()],),
            Some("origin".to_string())
        );
        assert_eq!(
            default_tag_remote(&repo, &["backup".to_string()]),
            Some("backup".to_string())
        );
    }
}
