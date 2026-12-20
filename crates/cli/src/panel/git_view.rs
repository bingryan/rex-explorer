//! Tab3 Repository header data for the sidebar.
//!
//! Repository resolution follows the Files rule: the focused terminal's cwd
//! first, then the selected project root. Git probes run only when the
//! process-free [`RepoStamp`] changes, so an idle repository costs no `git`
//! processes per refresh tick.

use std::path::{Path, PathBuf};

use rex_explorer_core::git::repo::{Head, RepoStamp, discover};
use rex_explorer_core::git::status::status;

/// One repository header in Tab3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHeaderInfo {
    /// Canonical work-tree root (the open path's `--repo`).
    pub root: PathBuf,
    /// Repository directory name.
    pub name: String,
    /// Branch name, detached short SHA, or `unborn <branch>`.
    pub head: String,
    /// `(ahead, behind)` when an upstream is configured.
    pub upstream: Option<(u32, u32)>,
    /// Working tree has staged, unstaged, untracked, or conflicted changes.
    pub dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum GitHeader {
    #[default]
    NotRepository,
    Repository(GitHeaderInfo),
}

/// Display text for a repository HEAD in the sidebar.
pub fn head_display(head: &Head) -> String {
    match head {
        Head::Branch(name) => name.clone(),
        Head::Detached(oid) => oid.as_str().chars().take(7).collect(),
        Head::Unborn(name) => format!("unborn {name}"),
    }
}

/// Build the header for `path` (any path inside a work tree, or a non-repo
/// directory). Runs `git`; call through [`GitHeaderCache`] on refresh ticks.
pub fn header_for(path: &Path) -> GitHeader {
    let Ok(ctx) = discover(path) else {
        return GitHeader::NotRepository;
    };
    let dirty = status(&ctx)
        .map(|st| {
            !(st.staged.is_empty()
                && st.unstaged.is_empty()
                && st.untracked.is_empty()
                && st.conflicted.is_empty())
        })
        .unwrap_or(false);
    let name = ctx
        .root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| ctx.root.display().to_string());
    let upstream = ctx.upstream.as_ref().map(|u| (u.ahead, u.behind));
    GitHeader::Repository(GitHeaderInfo {
        root: ctx.root.clone(),
        name,
        head: head_display(&ctx.head),
        upstream,
        dirty,
    })
}

/// Process-free stamp gate around [`header_for`].
#[derive(Debug, Default)]
pub struct GitHeaderCache {
    root: Option<PathBuf>,
    stamp: Option<RepoStamp>,
    header: GitHeader,
}

impl GitHeaderCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Refresh for the current candidate root. When the root and its
    /// [`RepoStamp`] are unchanged, the previous header is returned without
    /// spawning `git`.
    pub fn refresh(&mut self, root: Option<PathBuf>) -> GitHeader {
        let Some(root) = root else {
            self.root = None;
            self.stamp = None;
            self.header = GitHeader::NotRepository;
            return self.header.clone();
        };
        let stamp = RepoStamp::compute(&root);
        if self.root.as_ref() == Some(&root) && self.stamp.as_ref() == Some(&stamp) {
            return self.header.clone();
        }
        let header = header_for(&root);
        self.root = Some(root);
        self.stamp = Some(stamp);
        self.header = header.clone();
        header
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rex_explorer_core::git::repo::Oid;

    #[test]
    fn head_display_formats_branch_detached_and_unborn() {
        assert_eq!(head_display(&Head::Branch("main".into())), "main");
        let oid = Oid::new("0123456789abcdef0123456789abcdef01234567").unwrap();
        assert_eq!(head_display(&Head::Detached(oid)), "0123456");
        assert_eq!(head_display(&Head::Unborn("main".into())), "unborn main");
    }

    #[test]
    fn cache_without_root_is_not_a_repository() {
        let mut cache = GitHeaderCache::new();
        assert_eq!(cache.refresh(None), GitHeader::NotRepository);
    }
}
