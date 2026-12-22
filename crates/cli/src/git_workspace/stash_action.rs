//! Stash actions routed from the Tab3 native menu to the workspace pane.

use rex_explorer_core::git::repo::Oid;
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StashAction {
    Apply,
    Pop,
    Drop,
    Branch,
}

impl StashAction {
    pub fn as_str(self) -> &'static str {
        match self {
            StashAction::Apply => "apply",
            StashAction::Pop => "pop",
            StashAction::Drop => "drop",
            StashAction::Branch => "branch",
        }
    }

    pub fn from_wire(name: &str) -> Option<Self> {
        match name {
            "apply" => Some(StashAction::Apply),
            "pop" => Some(StashAction::Pop),
            "drop" => Some(StashAction::Drop),
            "branch" => Some(StashAction::Branch),
            _ => None,
        }
    }

    pub fn target_json(self, index: usize, sha: &Oid) -> Value {
        json!({
            "kind": "stash",
            "index": index,
            "sha": sha.as_str(),
            "action": self.as_str(),
        })
    }
}
