//! Branch-management actions routed from the sidebar (or started from the
//! workspace's own links) to the pane's dialog/write pipeline.

use rex_explorer_core::git::branch::BranchSource;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchAction {
    Create { source: BranchSource },
    Rename { branch: String },
    Delete { branch: String },
    SetUpstream { branch: String },
    Merge { branch: String },
    Rebase { onto: String },
}

impl BranchAction {
    /// Target JSON accepted by the workspace control socket.
    pub fn target_json(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            BranchAction::Create { source } => {
                let source = match source {
                    BranchSource::Head => json!({ "kind": "head" }),
                    BranchSource::Commit(oid) => {
                        json!({ "kind": "commit", "sha": oid.as_str() })
                    }
                    BranchSource::LocalBranch(name) => {
                        json!({ "kind": "branch", "name": name, "remote": false })
                    }
                    BranchSource::RemoteBranch(name) => {
                        json!({ "kind": "branch", "name": name, "remote": true })
                    }
                };
                json!({ "kind": "branch", "action": "create", "source": source })
            }
            BranchAction::Rename { branch } => {
                json!({ "kind": "branch", "action": "rename", "branch": branch })
            }
            BranchAction::Delete { branch } => {
                json!({ "kind": "branch", "action": "delete", "branch": branch })
            }
            BranchAction::SetUpstream { branch } => {
                json!({ "kind": "branch", "action": "set_upstream", "branch": branch })
            }
            BranchAction::Merge { branch } => {
                json!({ "kind": "branch", "action": "merge", "branch": branch })
            }
            BranchAction::Rebase { onto } => {
                json!({ "kind": "branch", "action": "rebase", "onto": onto })
            }
        }
    }
}
