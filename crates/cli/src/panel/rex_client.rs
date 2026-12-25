use super::*;
use std::sync::Arc;

/// External Rex operations the panel performs. Kept as a trait so the panel
/// loop can be tested with a fake client and so every side effect goes through
/// one place instead of scattered `Command::new` calls.
pub(crate) trait RexClient: Send + Sync {
    fn switch_session(&self, session_id: &str, window_id: Option<&str>) -> anyhow::Result<()>;
    fn focus_terminal(&self, session_id: &str, window_id: Option<&str>) -> bool;
    fn focus_block(&self, session_id: &str, block_id: &str) -> bool;
    fn open_project(
        &self,
        project: &str,
        repo: Option<&str>,
        panel_session: Option<&str>,
    ) -> anyhow::Result<()>;
    fn open_history(
        &self,
        agent: &str,
        id: &str,
        cwd: Option<&str>,
        session_id: Option<&str>,
    ) -> anyhow::Result<()>;
    fn run_toolbar(&self, action: ToolbarAction, session_id: Option<&str>) -> anyhow::Result<()>;
    fn focus_own_terminal(&self, session_id: Option<&str>) -> bool;
    fn restore_terminal(
        &self,
        session_id: Option<&str>,
        hidden_terminal: &mut Option<String>,
        side: PanelSide,
    ) -> bool;
    fn open_in_viewer(
        &self,
        root: &std::path::Path,
        rel: &str,
        session_id: Option<&str>,
        hidden_terminal: &mut Option<String>,
        side: PanelSide,
    ) -> bool;
    fn open_git_workspace(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        file: Option<&str>,
        side: Option<&str>,
    ) -> anyhow::Result<()>;
    fn open_git_commit(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        oid: &str,
    ) -> anyhow::Result<()>;
    fn open_git_checkout_branch(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        branch: &str,
        oid: &str,
    ) -> anyhow::Result<()>;
    fn open_git_graph(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
    ) -> anyhow::Result<()>;
    fn open_git_compare_branches(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        base: &str,
        target: &str,
    ) -> anyhow::Result<()>;
    fn open_git_branch_action(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        action: crate::git_workspace::branch_action::BranchAction,
    ) -> anyhow::Result<()>;
    fn open_git_add_ignore(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        path: &str,
        kind: rex_explorer_core::git::ignore::IgnoreKind,
        target: rex_explorer_core::git::ignore::IgnoreTarget,
    ) -> anyhow::Result<()>;
    fn open_git_tag_action(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        name: &str,
        oid: &str,
        action: crate::git_workspace::tag_action::TagAction,
    ) -> anyhow::Result<()>;
    fn open_git_stash(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        index: usize,
        sha: &str,
    ) -> anyhow::Result<()>;
    fn open_git_stash_action(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        index: usize,
        sha: &str,
        action: crate::git_workspace::stash_action::StashAction,
    ) -> anyhow::Result<()>;
    fn open_git_sync(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        action: crate::git_workspace::render::SyncAction,
    ) -> anyhow::Result<()>;
    fn open_git_worktrees(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
    ) -> anyhow::Result<()>;
    fn open_git_new_worktree(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
    ) -> anyhow::Result<()>;
    fn open_git_worktree_remove(
        &self,
        repo: &std::path::Path,
        path: &std::path::Path,
        session_id: Option<&str>,
    ) -> anyhow::Result<()>;
}

/// Production implementation backed by the Rex CLI.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SystemRexClient;

impl RexClient for SystemRexClient {
    fn switch_session(&self, session_id: &str, window_id: Option<&str>) -> anyhow::Result<()> {
        switch_session(session_id, window_id)
    }

    fn focus_terminal(&self, session_id: &str, window_id: Option<&str>) -> bool {
        focus_terminal_in_window(session_id, window_id)
    }

    fn focus_block(&self, session_id: &str, block_id: &str) -> bool {
        focus_block_in_session(session_id, block_id)
    }

    fn open_project(
        &self,
        project: &str,
        repo: Option<&str>,
        panel_session: Option<&str>,
    ) -> anyhow::Result<()> {
        open_project_session(project, repo, panel_session)
    }

    fn open_history(
        &self,
        agent: &str,
        id: &str,
        cwd: Option<&str>,
        session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        open_history_session(agent, id, cwd, session_id)
    }

    fn run_toolbar(&self, action: ToolbarAction, session_id: Option<&str>) -> anyhow::Result<()> {
        run_toolbar_action(action, session_id)
    }

    fn focus_own_terminal(&self, session_id: Option<&str>) -> bool {
        focus_own_terminal(session_id)
    }

    fn restore_terminal(
        &self,
        session_id: Option<&str>,
        hidden_terminal: &mut Option<String>,
        side: PanelSide,
    ) -> bool {
        restore_terminal_content(session_id, hidden_terminal, side)
    }

    fn open_in_viewer(
        &self,
        root: &std::path::Path,
        rel: &str,
        session_id: Option<&str>,
        hidden_terminal: &mut Option<String>,
        side: PanelSide,
    ) -> bool {
        open_in_viewer(root, rel, session_id, hidden_terminal, side)
    }

    fn open_git_workspace(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        file: Option<&str>,
        side: Option<&str>,
    ) -> anyhow::Result<()> {
        open_git_workspace(repo, session_id, file, side)
    }

    fn open_git_commit(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        oid: &str,
    ) -> anyhow::Result<()> {
        open_git_commit(repo, session_id, oid)
    }

    fn open_git_checkout_branch(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        branch: &str,
        oid: &str,
    ) -> anyhow::Result<()> {
        open_git_checkout_branch(repo, session_id, branch, oid)
    }

    fn open_git_graph(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        open_git_graph(repo, session_id)
    }

    fn open_git_compare_branches(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        base: &str,
        target: &str,
    ) -> anyhow::Result<()> {
        open_git_compare_branches(repo, session_id, base, target)
    }

    fn open_git_branch_action(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        action: crate::git_workspace::branch_action::BranchAction,
    ) -> anyhow::Result<()> {
        open_git_branch_action(repo, session_id, action)
    }

    fn open_git_add_ignore(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        path: &str,
        kind: rex_explorer_core::git::ignore::IgnoreKind,
        target: rex_explorer_core::git::ignore::IgnoreTarget,
    ) -> anyhow::Result<()> {
        open_git_add_ignore(repo, session_id, path, kind, target)
    }

    fn open_git_tag_action(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        name: &str,
        oid: &str,
        action: crate::git_workspace::tag_action::TagAction,
    ) -> anyhow::Result<()> {
        open_git_tag_action(repo, session_id, name, oid, action)
    }

    fn open_git_stash(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        index: usize,
        sha: &str,
    ) -> anyhow::Result<()> {
        open_git_stash(repo, session_id, index, sha)
    }

    fn open_git_stash_action(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        index: usize,
        sha: &str,
        action: crate::git_workspace::stash_action::StashAction,
    ) -> anyhow::Result<()> {
        open_git_stash_action(repo, session_id, index, sha, action)
    }

    fn open_git_sync(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        action: crate::git_workspace::render::SyncAction,
    ) -> anyhow::Result<()> {
        open_git_sync(repo, session_id, action)
    }

    fn open_git_worktrees(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        open_git_worktrees(repo, session_id)
    }

    fn open_git_new_worktree(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        open_git_new_worktree(repo, session_id)
    }

    fn open_git_worktree_remove(
        &self,
        repo: &std::path::Path,
        path: &std::path::Path,
        session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        open_git_worktree_remove(repo, path, session_id)
    }
}

/// One external action handed to the worker thread.
pub(crate) enum ActionJob {
    SelectSession {
        session_id: String,
    },
    Switch {
        session_id: String,
        window_id: String,
    },
    FocusBlock {
        session_id: String,
        window_id: String,
        block_id: String,
    },
    OpenHistory {
        agent: String,
        id: String,
        cwd: Option<String>,
        session_id: Option<String>,
    },
    SelectProject {
        project: String,
        session_id: Option<String>,
    },
    OpenRepo {
        project: String,
        repo: String,
        session_id: Option<String>,
    },
    Toolbar {
        action: ToolbarAction,
        session_id: Option<String>,
    },
    RestoreTerminal {
        session_id: Option<String>,
        hidden_terminal: Option<String>,
        side: PanelSide,
    },
    OpenInViewer {
        root: std::path::PathBuf,
        rel: String,
        session_id: Option<String>,
        hidden_terminal: Option<String>,
        side: PanelSide,
    },
    FocusOwnTerminal {
        session_id: Option<String>,
    },
    OpenGitWorkspace {
        repo: std::path::PathBuf,
        session_id: Option<String>,
        file: Option<String>,
        side: Option<String>,
    },
    OpenGitCommit {
        repo: std::path::PathBuf,
        session_id: Option<String>,
        oid: String,
    },
    OpenGitCheckoutBranch {
        repo: std::path::PathBuf,
        session_id: Option<String>,
        branch: String,
        oid: String,
    },
    OpenGitGraph {
        repo: std::path::PathBuf,
        session_id: Option<String>,
    },
    OpenGitCompareBranches {
        repo: std::path::PathBuf,
        session_id: Option<String>,
        base: String,
        target: String,
    },
    OpenGitBranchAction {
        repo: std::path::PathBuf,
        session_id: Option<String>,
        action: crate::git_workspace::branch_action::BranchAction,
    },
    OpenGitAddIgnore {
        repo: std::path::PathBuf,
        session_id: Option<String>,
        path: String,
        kind: rex_explorer_core::git::ignore::IgnoreKind,
        target: rex_explorer_core::git::ignore::IgnoreTarget,
    },
    OpenGitTagAction {
        repo: std::path::PathBuf,
        session_id: Option<String>,
        name: String,
        oid: String,
        action: crate::git_workspace::tag_action::TagAction,
    },
    OpenGitStash {
        repo: std::path::PathBuf,
        session_id: Option<String>,
        index: usize,
        sha: String,
    },
    OpenGitStashAction {
        repo: std::path::PathBuf,
        session_id: Option<String>,
        index: usize,
        sha: String,
        action: crate::git_workspace::stash_action::StashAction,
    },
    OpenGitSync {
        repo: std::path::PathBuf,
        session_id: Option<String>,
        action: crate::git_workspace::render::SyncAction,
    },
    OpenGitWorktree {
        repo: std::path::PathBuf,
        session_id: Option<String>,
    },
    OpenGitWorktrees {
        repo: std::path::PathBuf,
        session_id: Option<String>,
    },
    OpenGitNewWorktree {
        repo: std::path::PathBuf,
        session_id: Option<String>,
    },
    OpenWorktreeTab {
        path: std::path::PathBuf,
        name: String,
        session_id: Option<String>,
    },
    OpenGitWorktreeRemove {
        repo_root: std::path::PathBuf,
        path: std::path::PathBuf,
        session_id: Option<String>,
    },
    CopyPath {
        path: String,
    },
    PluginRunInPane {
        request: RunInPaneRequest,
        session_id: Option<String>,
        side: PanelSide,
    },
}

impl ActionJob {
    /// Jobs that change the visible Rex session/window and therefore share
    /// the navigation debounce window.
    pub(crate) fn is_navigation(&self) -> bool {
        matches!(
            self,
            ActionJob::SelectSession { .. }
                | ActionJob::Switch { .. }
                | ActionJob::FocusBlock { .. }
                | ActionJob::OpenHistory { .. }
                | ActionJob::SelectProject { .. }
                | ActionJob::OpenRepo { .. }
        )
    }

    pub(crate) fn label(&self) -> &'static str {
        match self {
            ActionJob::SelectSession { .. } => "switch session",
            ActionJob::Switch { .. } => "switch window",
            ActionJob::FocusBlock { .. } => "focus agent",
            ActionJob::OpenHistory { .. } => "resume history",
            ActionJob::SelectProject { .. } => "open project",
            ActionJob::OpenRepo { .. } => "open repository",
            ActionJob::Toolbar { .. } => "toolbar action",
            ActionJob::RestoreTerminal { .. } => "restore terminal",
            ActionJob::OpenInViewer { .. } => "open viewer",
            ActionJob::FocusOwnTerminal { .. } => "focus terminal",
            ActionJob::OpenGitWorkspace { .. } => "open git workspace",
            ActionJob::OpenGitCommit { .. } => "open git commit",
            ActionJob::OpenGitCheckoutBranch { .. } => "checkout git branch",
            ActionJob::OpenGitGraph { .. } => "open git graph",
            ActionJob::OpenGitCompareBranches { .. } => "compare git branches",
            ActionJob::OpenGitBranchAction { .. } => "branch action",
            ActionJob::OpenGitAddIgnore { .. } => "add to ignore",
            ActionJob::OpenGitTagAction { .. } => "tag action",
            ActionJob::OpenGitStash { .. } => "open git stash",
            ActionJob::OpenGitStashAction { .. } => "stash action",
            ActionJob::OpenGitSync { .. } => "sync git",
            ActionJob::OpenGitWorktree { .. } => "open git worktree",
            ActionJob::OpenGitWorktrees { .. } => "open git worktrees",
            ActionJob::OpenGitNewWorktree { .. } => "new git worktree",
            ActionJob::OpenWorktreeTab { .. } => "open worktree tab",
            ActionJob::OpenGitWorktreeRemove { .. } => "open worktree remove",
            ActionJob::CopyPath { .. } => "copy path",
            ActionJob::PluginRunInPane { .. } => "run plugin pane",
        }
    }
}

pub(crate) enum ActionResult {
    Done {
        error: Option<String>,
    },
    RestoreTerminal {
        hidden_terminal: Option<String>,
        placed: bool,
    },
    OpenInViewer {
        root: std::path::PathBuf,
        rel: String,
        hidden_terminal: Option<String>,
        opened: bool,
    },
}

pub(crate) struct ActionCompletion {
    pub(crate) label: &'static str,
    pub(crate) navigation: bool,
    pub(crate) result: ActionResult,
}

pub(crate) struct ActionWorker {
    tasks: std::sync::mpsc::Sender<ActionJob>,
    results: std::sync::mpsc::Receiver<ActionCompletion>,
}

impl ActionWorker {
    /// Start the single worker thread. It owns all blocking Rex calls, so
    /// input handling and frame repainting stay responsive.
    pub(crate) fn spawn(
        client: Arc<dyn RexClient>,
        wake: std::sync::mpsc::Sender<crate::mouse::PanelInput>,
    ) -> Self {
        let (task_tx, task_rx) = std::sync::mpsc::channel::<ActionJob>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<ActionCompletion>();
        std::thread::spawn(move || {
            while let Ok(job) = task_rx.recv() {
                let navigation = job.is_navigation();
                let label = job.label();
                let result = run_job(client.as_ref(), job);
                if done_tx
                    .send(ActionCompletion {
                        label,
                        navigation,
                        result,
                    })
                    .is_err()
                {
                    break;
                }
                let _ = wake.send(crate::mouse::PanelInput::Wake);
            }
        });
        Self {
            tasks: task_tx,
            results: done_rx,
        }
    }

    pub(crate) fn submit(&self, job: ActionJob) -> bool {
        self.tasks.send(job).is_ok()
    }

    pub(crate) fn try_recv(&self) -> Option<ActionCompletion> {
        self.results.try_recv().ok()
    }
}

fn result_error(result: anyhow::Result<()>) -> Option<String> {
    result.err().map(|error| error.to_string())
}

fn run_job(client: &dyn RexClient, job: ActionJob) -> ActionResult {
    match job {
        ActionJob::SelectSession { session_id } => {
            let result = client.switch_session(&session_id, None);
            if result.is_ok() {
                let _ = client.focus_terminal(&session_id, None);
            }
            ActionResult::Done {
                error: result_error(result),
            }
        }
        ActionJob::Switch {
            session_id,
            window_id,
        } => {
            let result = client.switch_session(&session_id, Some(&window_id));
            if result.is_ok() {
                let _ = client.focus_terminal(&session_id, Some(&window_id));
            }
            ActionResult::Done {
                error: result_error(result),
            }
        }
        ActionJob::FocusBlock {
            session_id,
            window_id,
            block_id,
        } => {
            let result = client.switch_session(&session_id, Some(&window_id));
            if result.is_ok() {
                let _ = client.focus_block(&session_id, &block_id);
            }
            ActionResult::Done {
                error: result_error(result),
            }
        }
        ActionJob::OpenHistory {
            agent,
            id,
            cwd,
            session_id,
        } => ActionResult::Done {
            error: result_error(client.open_history(
                &agent,
                &id,
                cwd.as_deref(),
                session_id.as_deref(),
            )),
        },
        ActionJob::SelectProject {
            project,
            session_id,
        } => ActionResult::Done {
            error: result_error(client.open_project(&project, None, session_id.as_deref())),
        },
        ActionJob::OpenRepo {
            project,
            repo,
            session_id,
        } => ActionResult::Done {
            error: result_error(client.open_project(&project, Some(&repo), session_id.as_deref())),
        },
        ActionJob::Toolbar { action, session_id } => ActionResult::Done {
            error: result_error(client.run_toolbar(action, session_id.as_deref())),
        },
        ActionJob::RestoreTerminal {
            session_id,
            hidden_terminal,
            side,
        } => {
            let mut hidden = hidden_terminal;
            let placed = client.restore_terminal(session_id.as_deref(), &mut hidden, side);
            ActionResult::RestoreTerminal {
                hidden_terminal: hidden,
                placed,
            }
        }
        ActionJob::OpenInViewer {
            root,
            rel,
            session_id,
            hidden_terminal,
            side,
        } => {
            let mut hidden = hidden_terminal;
            let opened =
                client.open_in_viewer(&root, &rel, session_id.as_deref(), &mut hidden, side);
            ActionResult::OpenInViewer {
                root,
                rel,
                hidden_terminal: hidden,
                opened,
            }
        }
        ActionJob::FocusOwnTerminal { session_id } => {
            let _ = client.focus_own_terminal(session_id.as_deref());
            ActionResult::Done { error: None }
        }
        ActionJob::OpenGitWorkspace {
            repo,
            session_id,
            file,
            side,
        } => ActionResult::Done {
            error: result_error(client.open_git_workspace(
                &repo,
                session_id.as_deref(),
                file.as_deref(),
                side.as_deref(),
            )),
        },
        ActionJob::OpenGitCommit {
            repo,
            session_id,
            oid,
        } => ActionResult::Done {
            error: result_error(client.open_git_commit(&repo, session_id.as_deref(), &oid)),
        },
        ActionJob::OpenGitCheckoutBranch {
            repo,
            session_id,
            branch,
            oid,
        } => ActionResult::Done {
            error: result_error(client.open_git_checkout_branch(
                &repo,
                session_id.as_deref(),
                &branch,
                &oid,
            )),
        },
        ActionJob::OpenGitGraph { repo, session_id } => ActionResult::Done {
            error: result_error(client.open_git_graph(&repo, session_id.as_deref())),
        },
        ActionJob::OpenGitCompareBranches {
            repo,
            session_id,
            base,
            target,
        } => ActionResult::Done {
            error: result_error(client.open_git_compare_branches(
                &repo,
                session_id.as_deref(),
                &base,
                &target,
            )),
        },
        ActionJob::OpenGitBranchAction {
            repo,
            session_id,
            action,
        } => ActionResult::Done {
            error: result_error(client.open_git_branch_action(
                &repo,
                session_id.as_deref(),
                action,
            )),
        },
        ActionJob::OpenGitAddIgnore {
            repo,
            session_id,
            path,
            kind,
            target,
        } => ActionResult::Done {
            error: result_error(client.open_git_add_ignore(
                &repo,
                session_id.as_deref(),
                &path,
                kind,
                target,
            )),
        },
        ActionJob::OpenGitTagAction {
            repo,
            session_id,
            name,
            oid,
            action,
        } => ActionResult::Done {
            error: result_error(client.open_git_tag_action(
                &repo,
                session_id.as_deref(),
                &name,
                &oid,
                action,
            )),
        },
        ActionJob::OpenGitStash {
            repo,
            session_id,
            index,
            sha,
        } => ActionResult::Done {
            error: result_error(client.open_git_stash(&repo, session_id.as_deref(), index, &sha)),
        },
        ActionJob::OpenGitStashAction {
            repo,
            session_id,
            index,
            sha,
            action,
        } => ActionResult::Done {
            error: result_error(client.open_git_stash_action(
                &repo,
                session_id.as_deref(),
                index,
                &sha,
                action,
            )),
        },
        ActionJob::OpenGitSync {
            repo,
            session_id,
            action,
        } => ActionResult::Done {
            error: result_error(client.open_git_sync(&repo, session_id.as_deref(), action)),
        },
        ActionJob::OpenGitWorktree { repo, session_id } => ActionResult::Done {
            error: result_error(client.open_git_workspace(
                &repo,
                session_id.as_deref(),
                None,
                None,
            )),
        },
        ActionJob::OpenGitWorktrees { repo, session_id } => ActionResult::Done {
            error: result_error(client.open_git_worktrees(&repo, session_id.as_deref())),
        },
        ActionJob::OpenGitNewWorktree { repo, session_id } => ActionResult::Done {
            error: result_error(client.open_git_new_worktree(&repo, session_id.as_deref())),
        },
        ActionJob::OpenWorktreeTab {
            path,
            name,
            session_id,
        } => ActionResult::Done {
            error: result_error(crate::panel::actions::open_worktree_tab(
                &path,
                &name,
                session_id.as_deref(),
            )),
        },
        ActionJob::OpenGitWorktreeRemove {
            repo_root,
            path,
            session_id,
        } => ActionResult::Done {
            error: result_error(client.open_git_worktree_remove(
                &repo_root,
                &path,
                session_id.as_deref(),
            )),
        },
        ActionJob::CopyPath { path } => {
            let copied = crate::git_workspace::ops::copy_to_clipboard(&path);
            ActionResult::Done {
                error: if copied {
                    None
                } else {
                    Some("could not copy path".to_string())
                },
            }
        }
        ActionJob::PluginRunInPane {
            request,
            session_id,
            side,
        } => ActionResult::Done {
            error: result_error(execute_run_in_pane(&request, session_id.as_deref(), side)),
        },
    }
}

/// Tracks the single in-flight external action and the navigation debounce
/// window. Kept separate from the render loop so input timing can be tested
/// deterministically.
pub(crate) struct ActionGate {
    in_flight: bool,
    last_navigation_at: Option<std::time::Instant>,
}

impl ActionGate {
    pub(crate) fn new() -> Self {
        Self {
            in_flight: false,
            last_navigation_at: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> bool {
        self.in_flight
    }

    /// Whether a navigation action may start at `now`.
    pub(crate) fn can_navigate(&self, now: std::time::Instant) -> bool {
        !self.in_flight && !navigation_debounced(self.last_navigation_at, now)
    }

    /// Submit `job` unless another external action is still running.
    pub(crate) fn submit(&mut self, worker: &ActionWorker, job: ActionJob) -> bool {
        if self.in_flight {
            return false;
        }
        if worker.submit(job) {
            self.in_flight = true;
            true
        } else {
            false
        }
    }

    /// Record a finished job. Navigation debounce is measured from completion,
    /// so clicks that arrived while the Rex call ran are dropped too.
    pub(crate) fn complete(&mut self, completion: &ActionCompletion, now: std::time::Instant) {
        self.in_flight = false;
        if completion.navigation {
            self.last_navigation_at = Some(now);
        }
    }
}
