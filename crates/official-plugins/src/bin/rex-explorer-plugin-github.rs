use rex_explorer_official_plugins::{
    Plugin, default_capabilities, github, no_facts, no_sections, run_plugin,
};
use rex_explorer_plugin_api::manifest::Permissions;

fn main() {
    run_plugin(Plugin {
        id: "github",
        name: "GitHub",
        version: "0.1.0",
        description: "Open pull requests and issues from GitHub",
        author: "rex-explorer",
        capabilities: default_capabilities(),
        permissions: Permissions {
            filesystem: vec!["project_root".to_string(), "plugin_data".to_string()],
            process_execution: true,
            network: true,
        },
        contributions: github::contributions,
        facts: no_facts,
        sections: no_sections,
        get_view: Some(github::view),
        execute: github::execute,
    });
}
