use serde::{Deserialize, Serialize};

use crate::manifest::Capabilities;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    ProjectActions,
    ProjectMetadata,
    UiContributions,
    LifecycleHooks,
    PaneLaunch,
}

impl Capability {
    pub fn as_str(self) -> &'static str {
        match self {
            Capability::ProjectActions => "project_actions",
            Capability::ProjectMetadata => "project_metadata",
            Capability::UiContributions => "ui_contributions",
            Capability::LifecycleHooks => "lifecycle_hooks",
            Capability::PaneLaunch => "pane_launch",
        }
    }
}

impl Capabilities {
    pub fn has(&self, c: Capability) -> bool {
        match c {
            Capability::ProjectActions => self.project_actions,
            Capability::ProjectMetadata => self.project_metadata,
            Capability::UiContributions => self.ui_contributions,
            Capability::LifecycleHooks => self.lifecycle_hooks,
            Capability::PaneLaunch => self.pane_launch,
        }
    }

    pub fn granted(&self) -> Vec<Capability> {
        [
            Capability::ProjectActions,
            Capability::ProjectMetadata,
            Capability::UiContributions,
            Capability::LifecycleHooks,
            Capability::PaneLaunch,
        ]
        .into_iter()
        .filter(|c| self.has(*c))
        .collect()
    }
}

pub mod methods {
    pub const INITIALIZE: &str = "initialize";
    pub const SHUTDOWN: &str = "shutdown";
    pub const PLUGIN_GET_INFO: &str = "plugin.get_info";
    pub const PLUGIN_GET_CAPABILITIES: &str = "plugin.get_capabilities";
    pub const PROJECT_GET: &str = "project.get";
    pub const PROJECT_LIST: &str = "project.list";
    pub const UI_REGISTER_CONTRIBUTIONS: &str = "ui.register_contributions";
    pub const UI_UNREGISTER_CONTRIBUTIONS: &str = "ui.unregister_contributions";
    pub const UI_GET_CONTRIBUTIONS: &str = "ui.get_contributions";
    pub const UI_GET_VIEW: &str = "ui.get_view";
    pub const UI_RENDER: &str = "ui.render";
    /// V3 §8.3: picker-row fact contributions for one project.
    pub const GET_FACTS: &str = "get_facts";
    /// V3 §8.3: status-pane section contributions for one project.
    pub const GET_SECTIONS: &str = "get_sections";
    pub const COMMAND_REGISTER: &str = "command.register";
    pub const COMMAND_EXECUTE: &str = "command.execute";
    pub const EVENT_SUBSCRIBE: &str = "event.subscribe";
    pub const EVENT_UNSUBSCRIBE: &str = "event.unsubscribe";
    pub const EVENT_NOTIFICATION: &str = "event";
}

/// `Some(cap)` for methods that need a capability; `None` for free methods and unknown methods.
pub fn required_capability(method: &str) -> Option<Capability> {
    match method {
        methods::PROJECT_GET | methods::PROJECT_LIST => Some(Capability::ProjectMetadata),
        methods::UI_REGISTER_CONTRIBUTIONS
        | methods::UI_UNREGISTER_CONTRIBUTIONS
        | methods::UI_GET_CONTRIBUTIONS
        | methods::UI_GET_VIEW
        | methods::UI_RENDER
        | methods::GET_FACTS
        | methods::GET_SECTIONS => Some(Capability::UiContributions),
        methods::COMMAND_REGISTER | methods::COMMAND_EXECUTE => Some(Capability::ProjectActions),
        methods::EVENT_SUBSCRIBE | methods::EVENT_UNSUBSCRIBE => Some(Capability::LifecycleHooks),
        _ => None,
    }
}

pub fn is_known_method(method: &str) -> bool {
    matches!(
        method,
        methods::INITIALIZE
            | methods::SHUTDOWN
            | methods::PLUGIN_GET_INFO
            | methods::PLUGIN_GET_CAPABILITIES
            | methods::PROJECT_GET
            | methods::PROJECT_LIST
            | methods::UI_REGISTER_CONTRIBUTIONS
            | methods::UI_UNREGISTER_CONTRIBUTIONS
            | methods::UI_GET_CONTRIBUTIONS
            | methods::UI_GET_VIEW
            | methods::UI_RENDER
            | methods::GET_FACTS
            | methods::GET_SECTIONS
            | methods::COMMAND_REGISTER
            | methods::COMMAND_EXECUTE
            | methods::EVENT_SUBSCRIBE
            | methods::EVENT_UNSUBSCRIBE
            | methods::EVENT_NOTIFICATION
    )
}
