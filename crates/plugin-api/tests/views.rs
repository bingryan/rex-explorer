use rex_explorer_plugin_api::capability::{methods, required_capability};
use rex_explorer_plugin_api::manifest::{
    ValidationError, is_valid_env_passthrough_name, parse_manifest,
};
use rex_explorer_plugin_api::view::*;
use serde_json::json;

#[test]
fn view_schema_parses_from_contract_json_and_tolerates_unknown_fields() {
    let raw = json!({
        "id": "github.pull_requests",
        "title": "Pull Requests",
        "extra_field": { "ignored": true },
        "toolbar": [
            { "id": "refresh", "label": "Refresh", "key": "R", "unknown": 1 }
        ],
        "groups": [
            {
                "id": "open",
                "title": "Open",
                "rows": [
                    {
                        "id": "pr-1",
                        "title": "Fix the thing",
                        "subtitle": "#1 · alice",
                        "badges": [
                            { "text": "ready", "tone": "ok" },
                            { "text": "wip", "tone": "warn" },
                            { "text": "broken", "tone": "error" },
                            { "text": "old", "tone": "muted" },
                            { "text": "mine", "tone": "accent" }
                        ],
                        "actions": [
                            { "id": "open", "label": "Open in browser" },
                            {
                                "id": "merge",
                                "label": "Merge",
                                "key": "m",
                                "confirm": {
                                    "title": "Merge PR?",
                                    "detail": "Squash and merge",
                                    "danger": true
                                }
                            },
                            {
                                "id": "comment",
                                "label": "Comment",
                                "input": { "prompt": "Comment", "default": "lgtm" }
                            },
                            {
                                "id": "label",
                                "label": "Label",
                                "choices": [
                                    { "id": "bug", "label": "bug", "subtitle": "current" },
                                    {
                                        "id": "docs",
                                        "label": "docs",
                                        "confirm": {
                                            "title": "Add docs?",
                                            "detail": "Adds the label",
                                            "danger": false
                                        }
                                    }
                                ]
                            }
                        ]
                    }
                ]
            }
        ],
        "empty_text": "No pull requests",
        "error_text": "Could not load pull requests",
        "another_unknown": [1, 2, 3]
    });
    let view: View = serde_json::from_value(raw).expect("view parses");
    assert_eq!(view.id, "github.pull_requests");
    assert_eq!(view.toolbar.len(), 1);
    assert_eq!(view.toolbar[0].key.as_deref(), Some("R"));
    let row = &view.groups[0].rows[0];
    assert_eq!(row.badges.len(), 5);
    assert_eq!(row.badges[0].tone, ViewTone::Ok);
    assert_eq!(row.badges[1].tone, ViewTone::Warn);
    assert_eq!(row.badges[2].tone, ViewTone::Error);
    assert_eq!(row.badges[3].tone, ViewTone::Muted);
    assert_eq!(row.badges[4].tone, ViewTone::Accent);
    assert_eq!(row.actions.len(), 4);
    let confirm = row.actions[1].confirm.as_ref().unwrap();
    assert!(confirm.danger);
    assert_eq!(confirm.detail, "Squash and merge");
    assert_eq!(
        row.actions[2].input.as_ref().unwrap().default.as_deref(),
        Some("lgtm")
    );
    let choices = row.actions[3].choices.as_ref().unwrap();
    assert_eq!(
        choices[0],
        ActionChoice {
            id: "bug".to_string(),
            label: "bug".to_string(),
            subtitle: Some("current".to_string()),
            confirm: None,
        }
    );
    assert_eq!(
        choices[1],
        ActionChoice {
            id: "docs".to_string(),
            label: "docs".to_string(),
            subtitle: None,
            confirm: Some(ActionConfirm {
                title: "Add docs?".to_string(),
                detail: "Adds the label".to_string(),
                danger: false,
            }),
        }
    );

    // Round-trip keeps the serialized shape.
    let back: View = serde_json::from_value(serde_json::to_value(&view).unwrap()).unwrap();
    assert_eq!(back, view);
}

#[test]
fn minimal_view_and_tone_defaults_parse() {
    let view: View =
        serde_json::from_value(json!({ "id": "v", "title": "V" })).expect("minimal view");
    assert!(view.groups.is_empty());
    assert!(view.toolbar.is_empty());
    assert_eq!(view.empty_text, None);
    let badge: ViewBadge = serde_json::from_value(json!({ "text": "x" })).unwrap();
    assert_eq!(badge.tone, ViewTone::Muted);
}

#[test]
fn view_id_validation_rules() {
    assert!(is_valid_view_id("a"));
    assert!(is_valid_view_id("github.pr:open_1-x"));
    assert!(is_valid_view_id(&"a".repeat(128)));
    for bad in [
        "",
        "has space",
        "slash/no",
        "bang!",
        "emoji😀",
        "line\nbreak",
        &"a".repeat(129),
    ] {
        assert!(!is_valid_view_id(bad), "id={bad:?}");
    }
}

#[test]
fn apply_limits_truncates_strings_and_collections_and_drops_bad_ids() {
    let long_title = "t".repeat(MAX_VIEW_TITLE_CHARS + 50);
    let long_string = "s".repeat(MAX_VIEW_STRING_CHARS + 50);
    let mut rows: Vec<ViewRow> = (0..MAX_VIEW_ROWS + 5)
        .map(|index| ViewRow {
            id: format!("row-{index}"),
            title: "row".to_string(),
            subtitle: None,
            badges: Vec::new(),
            actions: vec![ViewAction {
                id: "a".to_string(),
                label: "a".to_string(),
                key: None,
                confirm: None,
                input: None,
                choices: None,
            }],
        })
        .collect();
    rows[0] = ViewRow {
        id: "big".to_string(),
        title: long_title.clone(),
        subtitle: Some(long_string.clone()),
        badges: (0..MAX_VIEW_BADGES_PER_ROW + 4)
            .map(|i| ViewBadge {
                text: format!("b{i}"),
                tone: ViewTone::Ok,
            })
            .collect(),
        actions: (0..MAX_VIEW_ACTIONS + 4)
            .map(|i| ViewAction {
                id: format!("act-{i}"),
                label: long_string.clone(),
                key: None,
                confirm: Some(ActionConfirm {
                    title: long_string.clone(),
                    detail: long_string.clone(),
                    danger: false,
                }),
                input: None,
                choices: None,
            })
            .collect(),
    };
    let mut view = View {
        id: "view".to_string(),
        title: long_title.clone(),
        toolbar: (0..MAX_VIEW_ACTIONS + 2)
            .map(|i| ViewAction {
                id: format!("tool-{i}"),
                label: "tool".to_string(),
                key: None,
                confirm: None,
                input: None,
                choices: None,
            })
            .collect(),
        groups: vec![
            ViewGroup {
                id: "bad group id!".to_string(),
                title: "dropped".to_string(),
                rows: vec![ViewRow {
                    id: "orphan".to_string(),
                    title: "orphan".to_string(),
                    subtitle: None,
                    badges: Vec::new(),
                    actions: Vec::new(),
                }],
            },
            ViewGroup {
                id: "main".to_string(),
                title: long_title.clone(),
                rows,
            },
        ],
        empty_text: Some(long_string.clone()),
        error_text: Some(long_string.clone()),
    };
    let warnings = view.apply_limits();
    assert!(!warnings.is_empty());

    assert_eq!(view.title.chars().count(), MAX_VIEW_TITLE_CHARS);
    assert_eq!(
        view.empty_text.as_ref().unwrap().chars().count(),
        MAX_VIEW_STRING_CHARS
    );
    assert_eq!(view.toolbar.len(), MAX_VIEW_ACTIONS);
    assert_eq!(view.groups.len(), 1, "group with invalid id is dropped");
    let group = &view.groups[0];
    assert_eq!(group.title.chars().count(), MAX_VIEW_TITLE_CHARS);
    assert_eq!(group.rows.len(), MAX_VIEW_ROWS);
    let first = &group.rows[0];
    assert_eq!(first.title.chars().count(), MAX_VIEW_TITLE_CHARS);
    assert_eq!(
        first.subtitle.as_ref().unwrap().chars().count(),
        MAX_VIEW_STRING_CHARS
    );
    assert_eq!(first.badges.len(), MAX_VIEW_BADGES_PER_ROW);
    assert_eq!(first.actions.len(), MAX_VIEW_ACTIONS);
    assert_eq!(
        first.actions[0].label.chars().count(),
        MAX_VIEW_STRING_CHARS
    );
    assert_eq!(
        first.actions[0]
            .confirm
            .as_ref()
            .unwrap()
            .detail
            .chars()
            .count(),
        MAX_VIEW_STRING_CHARS
    );
}

#[test]
fn apply_limits_drops_invalid_ids_without_failing() {
    let mut view = View {
        id: "v".to_string(),
        title: "V".to_string(),
        toolbar: vec![
            ViewAction {
                id: "bad id".to_string(),
                label: "x".to_string(),
                key: None,
                confirm: None,
                input: None,
                choices: None,
            },
            ViewAction {
                id: "ok".to_string(),
                label: "ok".to_string(),
                key: None,
                confirm: None,
                input: None,
                choices: None,
            },
        ],
        groups: vec![ViewGroup {
            id: "g".to_string(),
            title: "G".to_string(),
            rows: vec![
                ViewRow {
                    id: "bad/row".to_string(),
                    title: "x".to_string(),
                    subtitle: None,
                    badges: Vec::new(),
                    actions: Vec::new(),
                },
                ViewRow {
                    id: "good".to_string(),
                    title: "good".to_string(),
                    subtitle: None,
                    badges: Vec::new(),
                    actions: vec![ViewAction {
                        id: "bad action".to_string(),
                        label: "x".to_string(),
                        key: None,
                        confirm: None,
                        input: None,
                        choices: None,
                    }],
                },
            ],
        }],
        empty_text: None,
        error_text: None,
    };
    let warnings = view.apply_limits();
    assert_eq!(view.toolbar.len(), 1);
    assert_eq!(view.toolbar[0].id, "ok");
    assert_eq!(view.groups[0].rows.len(), 1);
    assert_eq!(view.groups[0].rows[0].id, "good");
    assert!(view.groups[0].rows[0].actions.is_empty());
    assert_eq!(warnings.len(), 3);
}

#[test]
fn reserved_host_keys_are_cleared_from_actions() {
    let action = |id: &str, key: &str| ViewAction {
        id: id.to_string(),
        label: id.to_string(),
        key: Some(key.to_string()),
        confirm: None,
        input: None,
        choices: None,
    };
    let mut view = View {
        id: "prs".to_string(),
        title: "PRs".to_string(),
        toolbar: vec![action("refresh", "r")],
        groups: vec![ViewGroup {
            id: "g".to_string(),
            title: "Group".to_string(),
            rows: vec![ViewRow {
                id: "r1".to_string(),
                title: "Row".to_string(),
                subtitle: None,
                badges: Vec::new(),
                actions: vec![
                    action("merge", "m"),
                    action("open", "o"),
                    action("digit", "3"),
                    action("enter", "Enter"),
                    action("esc", "\u{1b}"),
                ],
            }],
        }],
        empty_text: None,
        error_text: None,
    };
    let warnings = view.apply_limits();
    assert_eq!(view.toolbar[0].key, None, "host-bound r is rejected");
    let actions = &view.groups[0].rows[0].actions;
    assert_eq!(actions.len(), 5, "only the key is dropped, not the action");
    for index in [0usize, 2, 3, 4] {
        assert_eq!(actions[index].key, None, "action {index}");
    }
    assert_eq!(actions[1].key.as_deref(), Some("o"), "unbound key survives");
    assert_eq!(warnings.len(), 5, "{warnings:?}");
    for key in ["n", "t", "f", "r", "s", "m", "j", "k", "0", "9", "\r"] {
        assert!(is_reserved_action_key(key), "{key:?}");
    }
    for key in ["o", "a", "O", "\\"] {
        assert!(!is_reserved_action_key(key), "{key:?}");
    }
}

#[test]
fn manifest_v2_views_pane_launch_and_env_passthrough_parse_and_validate() {
    let toml = r#"
env_passthrough = ["GH_TOKEN", "GITHUB_TOKEN"]

[plugin]
id = "github"
name = "GitHub"
version = "0.1.0"
api_version = "2"

[[plugin.views]]
id = "github.prs"
title = "Pull Requests"
refresh_secs = 60

[[plugin.views]]
id = "github.issues"
title = "Issues"

[entrypoint]
command = "rex-explorer-plugin-github"

[capabilities]
project_actions = true
ui_contributions = true
pane_launch = true
"#;
    let manifest = parse_manifest(toml).expect("v2 manifest parses");
    assert_eq!(manifest.plugin.api_version, "2");
    assert_eq!(manifest.env_passthrough, ["GH_TOKEN", "GITHUB_TOKEN"]);
    assert_eq!(manifest.plugin.views.len(), 2);
    assert_eq!(manifest.plugin.views[0].id, "github.prs");
    assert_eq!(manifest.plugin.views[0].refresh_secs, 60);
    assert_eq!(
        manifest.plugin.views[1].refresh_secs,
        DEFAULT_VIEW_REFRESH_SECS
    );
    assert!(manifest.capabilities.pane_launch);

    // Refresh interval below the minimum is rejected.
    let too_fast = toml.replace("refresh_secs = 60", "refresh_secs = 5");
    assert!(matches!(
        parse_manifest(&too_fast),
        Err(ValidationError::InvalidView(_))
    ));

    // Duplicate view ids are rejected.
    let dup = r#"
[plugin]
id = "github"
name = "GitHub"
version = "0.1.0"
api_version = "2"

[[plugin.views]]
id = "same"
title = "One"

[[plugin.views]]
id = "same"
title = "Two"

[entrypoint]
command = "rex-explorer-plugin-github"
"#;
    assert!(matches!(
        parse_manifest(dup),
        Err(ValidationError::InvalidView(_))
    ));

    // Invalid view id / empty title are rejected.
    let bad_id = dup.replace(
        "id = \"same\"\ntitle = \"Two\"",
        "id = \"bad id\"\ntitle = \"Two\"",
    );
    assert!(matches!(
        parse_manifest(&bad_id),
        Err(ValidationError::InvalidView(_))
    ));
}

#[test]
fn env_passthrough_name_rules_and_manifest_validation() {
    for good in ["GH_TOKEN", "A", "MY_VAR_2", &format!("A{}", "B".repeat(63))] {
        assert!(
            is_valid_env_passthrough_name(good),
            "name={good:?} should pass"
        );
    }
    for bad in [
        "",
        "lower",
        "1ABC",
        "_ABC",
        "BAD-NAME",
        "BAD NAME",
        "A=B",
        "PATH",
        "HOME",
        "SHELL",
        "TERM",
        "LD_PRELOAD",
        "DYLD_INSERT_LIBRARIES",
        "NODE_OPTIONS",
        "PYTHONPATH",
        "PYTHONSTARTUP",
        "PYTHONHOME",
        "PERL5OPT",
        "PERL5LIB",
        "RUBYOPT",
        "RUBYLIB",
        "GIT_SSH_COMMAND",
        "GIT_SSH",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_NOSYSTEM",
        "GIT_EXEC_PATH",
        "REX_EXPLORER_PLUGIN_DATA_DIR",
        "REX_EXPLORER_BUNDLED_PLUGINS_DIR",
        "BASH_ENV",
        "ENV",
        "ZDOTDIR",
        "IFS",
        &"A".repeat(65),
    ] {
        assert!(
            !is_valid_env_passthrough_name(bad),
            "name={bad:?} should be rejected"
        );
    }

    let base = r#"
env_passthrough = ["GH_TOKEN"]

[plugin]
id = "gh"
name = "GitHub"
version = "0.1.0"
api_version = "2"

[entrypoint]
command = "rex-explorer-plugin-github"
"#;
    assert!(parse_manifest(base).is_ok());
    for bad in ["PATH", "LD_PRELOAD", "lower", "GH-TOKEN"] {
        let toml = base.replace("GH_TOKEN", bad);
        match parse_manifest(&toml) {
            Err(ValidationError::InvalidEnvPassthrough(name)) => assert_eq!(name, bad),
            other => panic!("expected InvalidEnvPassthrough for {bad}, got {other:?}"),
        }
    }
}

#[test]
fn view_method_requires_ui_contributions_capability() {
    assert_eq!(
        required_capability(methods::UI_GET_VIEW),
        Some(rex_explorer_plugin_api::Capability::UiContributions)
    );
}
