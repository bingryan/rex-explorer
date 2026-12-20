//! Workspace pane state: repository context, active view, and the Back stack.

use rex_explorer_core::git::diff::DiffPair;
use rex_explorer_core::git::repo::{Head, Oid, RepoPath, RepositoryContext};

use super::ops::OperationState;

/// Back stack depth cap. Internal jumps push; sidebar navigation replaces the
/// top instead of growing without bound.
pub const MAX_BACK: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChangesFilter {
    #[default]
    All,
    Staged,
    Unstaged,
    Untracked,
    Conflicted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    Staged,
    Unstaged,
}

impl Side {
    pub fn label(self) -> &'static str {
        match self {
            Side::Staged => "staged",
            Side::Unstaged => "unstaged",
        }
    }
}

/// One view plus its selection and scroll position. Back restores these
/// exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewState {
    Changes {
        filter: ChangesFilter,
        selected: Option<(Side, RepoPath)>,
        scroll: usize,
    },
    Graph {
        selected: Option<Oid>,
        top: usize,
    },
    Commit {
        id: Oid,
        selected_file: Option<RepoPath>,
        scroll: usize,
    },
    FileDiff {
        pair: DiffPair,
        path: RepoPath,
        scroll: usize,
    },
}

impl ViewState {
    pub fn title(&self) -> &'static str {
        match self {
            ViewState::Changes { .. } => "Changes",
            ViewState::Graph { .. } => "Commit Graph",
            ViewState::Commit { .. } => "Commit Detail",
            ViewState::FileDiff { .. } => "File Diff",
        }
    }

    /// What the placeholder line names as the view's target.
    pub fn placeholder_target(&self) -> String {
        match self {
            ViewState::Changes { selected, .. } => match selected {
                Some((side, path)) => format!("{} {}", side.label(), path.display_lossy()),
                None => "working tree".to_string(),
            },
            ViewState::Graph { selected, .. } => match selected {
                Some(oid) => oid.as_str().to_string(),
                None => "all commits".to_string(),
            },
            ViewState::Commit { id, .. } => id.as_str().to_string(),
            ViewState::FileDiff { path, .. } => path.display_lossy(),
        }
    }
}

fn default_view() -> ViewState {
    ViewState::Changes {
        filter: ChangesFilter::All,
        selected: None,
        scroll: 0,
    }
}

#[derive(Debug, Clone)]
pub struct GitWorkspaceState {
    pub repo: RepositoryContext,
    pub generation: u64,
    pub view: ViewState,
    pub back: Vec<ViewState>,
    /// Footer notice (e.g. the control socket could not be bound).
    pub notice: Option<String>,
    /// Rex window and block this workspace belongs to (one layer per window).
    pub window_id: Option<String>,
    pub block_id: Option<String>,
    /// Write/dialog operation state and the footer result notice.
    pub op: OperationState,
}

impl GitWorkspaceState {
    pub fn new(repo: RepositoryContext) -> Self {
        Self::with_view(repo, default_view())
    }

    pub fn with_view(repo: RepositoryContext, view: ViewState) -> Self {
        Self {
            repo,
            generation: 0,
            view,
            back: Vec::new(),
            notice: None,
            window_id: None,
            block_id: None,
            op: OperationState::default(),
        }
    }

    /// Internal navigation: remember the current view, then show `next`.
    /// The stack is capped at [`MAX_BACK`] by dropping the oldest entry.
    pub fn push_view(&mut self, next: ViewState) {
        if self.back.len() >= MAX_BACK {
            self.back.remove(0);
        }
        self.back.push(self.view.clone());
        self.view = next;
    }

    /// Sidebar navigation: replace the top of the Back stack with the current
    /// view instead of growing the stack. With an empty stack, remember the
    /// current view as the first entry.
    pub fn navigate(&mut self, next: ViewState) {
        if let Some(top) = self.back.last_mut() {
            *top = self.view.clone();
        } else {
            self.back.push(self.view.clone());
        }
        self.view = next;
    }

    /// Go back one view. Returns false when the stack is empty.
    pub fn back(&mut self) -> bool {
        match self.back.pop() {
            Some(previous) => {
                self.view = previous;
                true
            }
            None => false,
        }
    }

    /// Switch to another repository: the Back stack no longer applies.
    pub fn switch_repo(&mut self, repo: RepositoryContext) {
        self.repo = repo;
        self.generation = self.generation.wrapping_add(1);
        self.back.clear();
        self.view = default_view();
    }

    pub fn bump_generation(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    /// Move the active view's scroll offset by `delta` rows (negative = up).
    pub fn scroll_by(&mut self, delta: isize) {
        fn apply(value: &mut usize, delta: isize) {
            *value = if delta >= 0 {
                value.saturating_add(delta as usize)
            } else {
                value.saturating_sub(delta.unsigned_abs())
            };
        }
        match &mut self.view {
            ViewState::Changes { scroll, .. }
            | ViewState::Commit { scroll, .. }
            | ViewState::FileDiff { scroll, .. } => apply(scroll, delta),
            ViewState::Graph { top, .. } => apply(top, delta),
        }
    }

    pub fn branch_label(&self) -> String {
        head_label(&self.repo.head)
    }

    pub fn repo_name(&self) -> String {
        self.repo
            .root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.repo.root.display().to_string())
    }
}

pub fn head_label(head: &Head) -> String {
    match head {
        Head::Branch(name) => name.clone(),
        Head::Detached(oid) => short_oid(oid),
        Head::Unborn(name) => format!("unborn {name}"),
    }
}

pub fn short_oid(oid: &Oid) -> String {
    oid.as_str().chars().take(7).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn repo(name: &str, branch: &str) -> RepositoryContext {
        RepositoryContext {
            root: PathBuf::from("/tmp").join(name),
            git_dir: PathBuf::from("/tmp").join(name).join(".git"),
            head: Head::Branch(branch.to_string()),
            upstream: None,
        }
    }

    fn oid(n: u32) -> Oid {
        Oid::new(&format!("{n:040x}")).unwrap()
    }

    fn path(s: &str) -> RepoPath {
        RepoPath::new(s).unwrap()
    }

    #[test]
    fn back_restores_view_selection_and_scroll() {
        let mut state = GitWorkspaceState::with_view(
            repo("r", "main"),
            ViewState::Changes {
                filter: ChangesFilter::Staged,
                selected: Some((Side::Staged, path("src/a.rs"))),
                scroll: 7,
            },
        );
        let graph = ViewState::Graph {
            selected: Some(oid(2)),
            top: 12,
        };
        let commit = ViewState::Commit {
            id: oid(2),
            selected_file: Some(path("src/a.rs")),
            scroll: 3,
        };
        state.push_view(graph.clone());
        state.push_view(commit.clone());
        assert_eq!(state.view, commit);
        assert_eq!(
            state.back,
            vec![
                ViewState::Changes {
                    filter: ChangesFilter::Staged,
                    selected: Some((Side::Staged, path("src/a.rs"))),
                    scroll: 7,
                },
                graph.clone(),
            ]
        );

        assert!(state.back());
        assert_eq!(state.view, graph);
        assert!(state.back());
        assert_eq!(
            state.view,
            ViewState::Changes {
                filter: ChangesFilter::Staged,
                selected: Some((Side::Staged, path("src/a.rs"))),
                scroll: 7,
            }
        );
        assert!(!state.back());
    }

    #[test]
    fn back_stack_is_capped_at_fifty() {
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        for n in 0..(MAX_BACK as u32 + 10) {
            state.push_view(ViewState::Graph {
                selected: Some(oid(n + 1)),
                top: n as usize,
            });
        }
        assert_eq!(state.back.len(), MAX_BACK);
        assert_eq!(
            state.back[0],
            ViewState::Graph {
                selected: Some(oid(10)),
                top: 9,
            },
            "oldest entries are dropped"
        );
        let mut pops = 0;
        while state.back() {
            pops += 1;
        }
        assert_eq!(pops, MAX_BACK);
    }

    #[test]
    fn navigate_replaces_the_top_of_the_back_stack() {
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        let first = ViewState::Graph {
            selected: Some(oid(1)),
            top: 1,
        };
        let second = ViewState::Commit {
            id: oid(1),
            selected_file: None,
            scroll: 0,
        };
        let third = ViewState::FileDiff {
            pair: DiffPair {
                old: rex_explorer_core::git::diff::DiffSide::Index,
                new: rex_explorer_core::git::diff::DiffSide::WorkTree,
            },
            path: path("a.txt"),
            scroll: 4,
        };

        // Empty stack: remember the current view.
        state.navigate(first.clone());
        assert_eq!(state.view, first);
        assert_eq!(state.back.len(), 1);
        assert!(matches!(state.back[0], ViewState::Changes { .. }));

        // Non-empty stack: replace the top with the current view.
        state.push_view(second.clone());
        assert_eq!(state.back.len(), 2);
        state.navigate(third.clone());
        assert_eq!(state.view, third);
        assert_eq!(state.back.len(), 2, "navigate does not grow the stack");
        assert_eq!(state.back.last(), Some(&second));
    }

    #[test]
    fn navigate_does_not_grow_a_full_stack() {
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        for n in 0..MAX_BACK {
            state.push_view(ViewState::Graph {
                selected: Some(oid(n as u32 + 1)),
                top: 0,
            });
        }
        let len = state.back.len();
        state.navigate(ViewState::Graph {
            selected: Some(oid(999)),
            top: 0,
        });
        assert_eq!(state.back.len(), len);
    }

    #[test]
    fn switching_repository_clears_the_stack() {
        let mut state = GitWorkspaceState::new(repo("one", "main"));
        state.push_view(ViewState::Graph {
            selected: Some(oid(1)),
            top: 2,
        });
        state.push_view(ViewState::Commit {
            id: oid(1),
            selected_file: None,
            scroll: 0,
        });
        let generation = state.generation;
        state.switch_repo(repo("two", "topic"));
        assert_eq!(state.repo.root, PathBuf::from("/tmp/two"));
        assert_eq!(state.branch_label(), "topic");
        assert!(state.back.is_empty());
        assert!(matches!(state.view, ViewState::Changes { .. }));
        assert_ne!(state.generation, generation);
    }

    #[test]
    fn scroll_moves_the_active_view_offset() {
        let mut state = GitWorkspaceState::new(repo("r", "main"));
        state.scroll_by(3);
        assert!(matches!(state.view, ViewState::Changes { scroll: 3, .. }));
        state.scroll_by(-10);
        assert!(matches!(state.view, ViewState::Changes { scroll: 0, .. }));

        state.push_view(ViewState::Graph {
            selected: None,
            top: 0,
        });
        state.scroll_by(5);
        assert!(matches!(state.view, ViewState::Graph { top: 5, .. }));
    }

    #[test]
    fn head_label_formats_branch_detached_and_unborn() {
        assert_eq!(head_label(&Head::Branch("main".into())), "main");
        assert_eq!(head_label(&Head::Detached(oid(0xabcdef))), "0000000");
        assert_eq!(head_label(&Head::Unborn("main".into())), "unborn main");
    }
}
