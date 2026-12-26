use rex_explorer_official_plugins::{
    Plugin, default_capabilities, default_permissions, no_facts, run_plugin, tasks,
};

fn main() {
    run_plugin(Plugin {
        id: "tasks",
        name: "Tasks",
        version: "0.1.0",
        description: "Project tasks from rex-explorer.toml",
        author: "rex-explorer",
        capabilities: default_capabilities(),
        permissions: rex_explorer_plugin_api::manifest::Permissions {
            network: true,
            ..default_permissions()
        },
        contributions: tasks::contributions,
        facts: no_facts,
        sections: tasks::sections,
        get_view: None,
        execute: tasks::execute,
    });
}
