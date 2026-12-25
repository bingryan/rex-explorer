use rex_explorer_official_plugins::{
    Plugin, default_capabilities, default_permissions, git, run_plugin,
};

fn main() {
    run_plugin(Plugin {
        id: "git",
        name: "Git",
        version: "0.1.0",
        description: "Git repository status and actions",
        author: "rex-explorer",
        capabilities: default_capabilities(),
        permissions: rex_explorer_plugin_api::manifest::Permissions {
            network: true,
            ..default_permissions()
        },
        contributions: git::contributions,
        facts: git::facts,
        sections: git::sections,
        get_view: None,
        execute: git::execute,
    });
}
