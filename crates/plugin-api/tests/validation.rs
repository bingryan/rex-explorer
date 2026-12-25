use rex_explorer_plugin_api::capability::{
    Capability, is_known_method, methods, required_capability,
};
use rex_explorer_plugin_api::command::PluginCommand;
use rex_explorer_plugin_api::contribution::{
    Contribution, ContributionError, ContributionLifecycle, ContributionType, Placement, Refresh,
    RefreshStrategy, validate_contributions,
};
use rex_explorer_plugin_api::event::{events, is_known_event};
use rex_explorer_plugin_api::manifest::*;
use rex_explorer_plugin_api::protocol::*;
use serde_json::json;

const VALID_MANIFEST: &str = r#"
[plugin]
id = "docker"                      # required, ^[a-z0-9][a-z0-9._-]{0,63}$
name = "Docker Integration"        # required, non-empty
version = "0.1.0"                  # required, major.minor.patch (numeric, no pre-release)
api_version = "1"                  # required, must equal host API version
description = "Docker project integration"   # optional
author = "Community"               # optional

[entrypoint]
command = "rex-explorer-plugin-docker"   # required, non-empty, no path separators
args = ["--stdio"]                       # optional, default []

[capabilities]
project_actions = false     # default false
project_metadata = false
ui_contributions = false
lifecycle_hooks = false

[permissions]
filesystem = ["project_root"]   # subset of: "project_root", "plugin_data"; default []
process_execution = false
network = false
"#;

fn manifest_with(mutator: impl FnOnce(&mut Manifest)) -> Manifest {
    let mut m = parse_manifest(VALID_MANIFEST).expect("base manifest valid");
    mutator(&mut m);
    m
}

#[test]
fn accepts_api_version_one_and_two_and_rejects_others() {
    for good in ["1", "2"] {
        let toml = format!(
            r#"
[plugin]
id = "docker"
name = "Docker Integration"
version = "0.1.0"
api_version = "{good}"

[entrypoint]
command = "rex-explorer-plugin-docker"
"#
        );
        let manifest = parse_manifest(&toml).expect("api_version {good} must parse");
        assert_eq!(manifest.plugin.api_version, good);
    }
}

#[test]
fn rejects_wrong_or_junk_api_version_before_spawn() {
    for bad in ["3", "banana", "1.0", ""] {
        let toml = format!(
            r#"
[plugin]
id = "docker"
name = "Docker Integration"
version = "0.1.0"
api_version = "{bad}"

[entrypoint]
command = "rex-explorer-plugin-docker"
"#
        );
        let err = parse_manifest(&toml).unwrap_err();
        assert_eq!(
            err,
            ValidationError::IncompatibleApiVersion {
                found: bad.to_string()
            },
            "api_version={bad:?}"
        );
        assert_eq!(err.code(), -32001);
    }
}

#[test]
fn wrong_api_version_wins_over_other_invalid_fields() {
    let toml = r#"
[plugin]
id = "BAD ID"
name = ""
    version = "nope"
    api_version = "3"

[entrypoint]
command = "../evil"
"#;
    assert_eq!(
        parse_manifest(toml).unwrap_err(),
        ValidationError::IncompatibleApiVersion {
            found: "3".to_string()
        }
    );
}

#[test]
fn api_version_defaults_to_one_when_omitted() {
    let toml = r#"
[plugin]
id = "a"
name = "A"
version = "1.2.3"

[entrypoint]
command = "plugin-a"
"#;
    let m = parse_manifest(toml).unwrap();
    assert_eq!(m.plugin.api_version, "1");
    assert!(m.plugin.views.is_empty());
    assert!(m.env_passthrough.is_empty());
    assert!(!m.capabilities.pane_launch);
}

#[test]
fn valid_manifest_from_contract_parses_and_validates() {
    let m = parse_manifest(VALID_MANIFEST).unwrap();
    assert_eq!(m.plugin.id, "docker");
    assert_eq!(m.plugin.name, "Docker Integration");
    assert_eq!(m.plugin.version, "0.1.0");
    assert_eq!(m.plugin.api_version, "1");
    assert_eq!(
        m.plugin.description.as_deref(),
        Some("Docker project integration")
    );
    assert_eq!(m.plugin.author.as_deref(), Some("Community"));
    assert_eq!(m.entrypoint.command, "rex-explorer-plugin-docker");
    assert_eq!(m.entrypoint.args, vec!["--stdio"]);
    assert_eq!(m.capabilities, Capabilities::default());
    assert_eq!(
        m.permissions,
        Permissions {
            filesystem: vec!["project_root".to_string()],
            process_execution: false,
            network: false,
        }
    );
    assert_eq!(m.validate(), Ok(()));
    assert_eq!(HOST_API_VERSION, "1");
    assert_eq!(HOST_NAME, "rex-explorer");
    assert_eq!(HOST_VERSION, env!("CARGO_PKG_VERSION"));
}

#[test]
fn defaults_apply_for_omitted_optional_sections_and_fields() {
    let toml = r#"
[plugin]
id = "a"
name = "A"
version = "1.2.3"
api_version = "1"

[entrypoint]
command = "plugin-a"
"#;
    let m = parse_manifest(toml).unwrap();
    assert_eq!(m.entrypoint.args, Vec::<String>::new());
    assert_eq!(m.capabilities, Capabilities::default());
    assert_eq!(m.permissions, Permissions::default());
    assert_eq!(m.plugin.description, None);
    assert_eq!(m.plugin.author, None);

    let caps_toml = r#"
[plugin]
id = "a"
name = "A"
version = "1.2.3"
api_version = "1"
[entrypoint]
command = "plugin-a"
[capabilities]
project_actions = true
ui_contributions = true
[permissions]
filesystem = ["project_root", "plugin_data"]
process_execution = true
network = true
"#;
    let m = parse_manifest(caps_toml).unwrap();
    assert!(m.capabilities.project_actions);
    assert!(!m.capabilities.project_metadata);
    assert!(m.capabilities.ui_contributions);
    assert!(!m.capabilities.lifecycle_hooks);
    assert_eq!(
        m.permissions.filesystem,
        vec!["project_root".to_string(), "plugin_data".to_string()]
    );
    assert!(m.permissions.process_execution);
    assert!(m.permissions.network);
}

#[test]
fn unknown_top_level_keys_are_ignored() {
    let toml = r#"
[plugin]
id = "docker"
name = "Docker"
version = "0.1.0"
api_version = "1"

[entrypoint]
command = "plugin-docker"

[future_section]
whatever = true

extra_top_level = "ignored"
"#;
    let m = parse_manifest(toml).unwrap();
    assert_eq!(m.plugin.id, "docker");
}

#[test]
fn exercises_all_validation_error_variants() {
    // Toml
    let err = parse_manifest("not = [valid toml").unwrap_err();
    assert!(matches!(err, ValidationError::Toml(_)));
    assert_eq!(err.code(), -32001);

    // InvalidId
    for bad_id in [
        "", "Docker", "-docker", "_docker", ".docker", "dock er", "docker!",
    ] {
        let err = parse_manifest(
            &VALID_MANIFEST.replace("id = \"docker\"", &format!("id = \"{bad_id}\"")),
        )
        .unwrap_err();
        assert!(
            matches!(err, ValidationError::InvalidId(_)),
            "id={bad_id:?}: {err:?}"
        );
        assert_eq!(err.code(), -32001);
    }
    let too_long = "a".repeat(65);
    assert!(matches!(
        manifest_with(|m| m.plugin.id = too_long).validate(),
        Err(ValidationError::InvalidId(_))
    ));
    let max_len = format!("a{}", "b".repeat(63));
    assert_eq!(manifest_with(|m| m.plugin.id = max_len).validate(), Ok(()));
    assert_eq!(
        manifest_with(|m| m.plugin.id = "a.b_c-d9".to_string()).validate(),
        Ok(())
    );

    // InvalidManifest
    let err = manifest_with(|m| m.plugin.name = String::new())
        .validate()
        .unwrap_err();
    assert!(matches!(err, ValidationError::InvalidManifest(_)));
    let err = manifest_with(|m| m.plugin.name = "   ".to_string())
        .validate()
        .unwrap_err();
    assert!(matches!(err, ValidationError::InvalidManifest(_)));

    // InvalidVersion
    for bad_ver in [
        "1",
        "1.2",
        "1.2.3.4",
        "1.2.x",
        "1..2",
        "1.2.",
        ".1.2",
        "",
        "v1.2.3",
        "1.2.3-beta",
    ] {
        let err = manifest_with(|m| m.plugin.version = bad_ver.to_string())
            .validate()
            .unwrap_err();
        assert!(
            matches!(err, ValidationError::InvalidVersion(_)),
            "version={bad_ver:?}: {err:?}"
        );
    }
    for ok_ver in ["0.0.0", "1.2.3", "10.20.30"] {
        assert_eq!(
            manifest_with(|m| m.plugin.version = ok_ver.to_string()).validate(),
            Ok(())
        );
    }

    // IncompatibleApiVersion
    let err = manifest_with(|m| m.plugin.api_version = "3".to_string())
        .validate()
        .unwrap_err();
    assert_eq!(
        err,
        ValidationError::IncompatibleApiVersion {
            found: "3".to_string()
        }
    );

    // InvalidEntrypoint
    for bad_cmd in ["", "bin/plugin", "bin\\plugin", "../plugin", "plug..in"] {
        let err = manifest_with(|m| m.entrypoint.command = bad_cmd.to_string())
            .validate()
            .unwrap_err();
        assert!(
            matches!(err, ValidationError::InvalidEntrypoint(_)),
            "command={bad_cmd:?}: {err:?}"
        );
    }
    assert_eq!(
        manifest_with(|m| m.entrypoint.command = "rex-explorer-plugin-docker".to_string())
            .validate(),
        Ok(())
    );

    // InvalidPermission
    let err = manifest_with(|m| m.permissions.filesystem = vec!["home".to_string()])
        .validate()
        .unwrap_err();
    assert_eq!(err, ValidationError::InvalidPermission("home".to_string()));
    let err = manifest_with(|m| {
        m.permissions.filesystem = vec!["project_root".to_string(), "root".to_string()]
    })
    .validate()
    .unwrap_err();
    assert_eq!(err, ValidationError::InvalidPermission("root".to_string()));
    assert_eq!(
        manifest_with(|m| m.permissions.filesystem = vec!["plugin_data".to_string()]).validate(),
        Ok(())
    );
}

#[test]
fn validate_manifest_file_reads_valid_file_and_maps_io_error_to_toml() {
    let dir = std::env::temp_dir().join(format!("rex-plugin-api-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("plugin.toml");
    std::fs::write(&path, VALID_MANIFEST).unwrap();
    let m = validate_manifest_file(&path).unwrap();
    assert_eq!(m.plugin.id, "docker");

    let missing = dir.join("does-not-exist.toml");
    let err = validate_manifest_file(&missing).unwrap_err();
    assert!(matches!(err, ValidationError::Toml(_)));
    assert_eq!(err.code(), -32001);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn capability_mapping_covers_all_twelve_methods_plus_notification_and_unknown() {
    assert_eq!(required_capability(methods::INITIALIZE), None);
    assert_eq!(required_capability(methods::SHUTDOWN), None);
    assert_eq!(required_capability(methods::PLUGIN_GET_INFO), None);
    assert_eq!(required_capability(methods::PLUGIN_GET_CAPABILITIES), None);
    assert_eq!(
        required_capability(methods::PROJECT_GET),
        Some(Capability::ProjectMetadata)
    );
    assert_eq!(
        required_capability(methods::PROJECT_LIST),
        Some(Capability::ProjectMetadata)
    );
    assert_eq!(
        required_capability(methods::UI_REGISTER_CONTRIBUTIONS),
        Some(Capability::UiContributions)
    );
    assert_eq!(
        required_capability(methods::UI_UNREGISTER_CONTRIBUTIONS),
        Some(Capability::UiContributions)
    );
    assert_eq!(
        required_capability(methods::COMMAND_REGISTER),
        Some(Capability::ProjectActions)
    );
    assert_eq!(
        required_capability(methods::COMMAND_EXECUTE),
        Some(Capability::ProjectActions)
    );
    assert_eq!(
        required_capability(methods::EVENT_SUBSCRIBE),
        Some(Capability::LifecycleHooks)
    );
    assert_eq!(
        required_capability(methods::EVENT_UNSUBSCRIBE),
        Some(Capability::LifecycleHooks)
    );
    assert_eq!(required_capability(methods::EVENT_NOTIFICATION), None);
    assert_eq!(required_capability("unknown.method"), None);

    for m in [
        methods::INITIALIZE,
        methods::SHUTDOWN,
        methods::PLUGIN_GET_INFO,
        methods::PLUGIN_GET_CAPABILITIES,
        methods::PROJECT_GET,
        methods::PROJECT_LIST,
        methods::UI_REGISTER_CONTRIBUTIONS,
        methods::UI_UNREGISTER_CONTRIBUTIONS,
        methods::COMMAND_REGISTER,
        methods::COMMAND_EXECUTE,
        methods::EVENT_SUBSCRIBE,
        methods::EVENT_UNSUBSCRIBE,
        methods::EVENT_NOTIFICATION,
    ] {
        assert!(is_known_method(m), "expected known: {m}");
    }
    assert!(!is_known_method("unknown.method"));
    assert!(!is_known_method(""));
}

#[test]
fn capabilities_has_and_granted_respect_each_flag() {
    let empty = Capabilities::default();
    for c in [
        Capability::ProjectActions,
        Capability::ProjectMetadata,
        Capability::UiContributions,
        Capability::LifecycleHooks,
        Capability::PaneLaunch,
    ] {
        assert!(!empty.has(c));
    }
    assert!(empty.granted().is_empty());

    let all = Capabilities {
        project_actions: true,
        project_metadata: true,
        ui_contributions: true,
        lifecycle_hooks: true,
        pane_launch: true,
    };
    assert_eq!(
        all.granted(),
        vec![
            Capability::ProjectActions,
            Capability::ProjectMetadata,
            Capability::UiContributions,
            Capability::LifecycleHooks,
            Capability::PaneLaunch,
        ]
    );
    assert!(all.has(Capability::ProjectActions));
    assert!(all.has(Capability::LifecycleHooks));
    assert!(all.has(Capability::PaneLaunch));

    let partial = Capabilities {
        project_metadata: true,
        lifecycle_hooks: true,
        ..Default::default()
    };
    assert!(partial.has(Capability::ProjectMetadata));
    assert!(!partial.has(Capability::ProjectActions));
    assert!(!partial.has(Capability::UiContributions));
    assert!(partial.has(Capability::LifecycleHooks));
    assert_eq!(
        partial.granted(),
        vec![Capability::ProjectMetadata, Capability::LifecycleHooks]
    );

    assert_eq!(Capability::ProjectActions.as_str(), "project_actions");
    assert_eq!(Capability::ProjectMetadata.as_str(), "project_metadata");
    assert_eq!(Capability::UiContributions.as_str(), "ui_contributions");
    assert_eq!(Capability::LifecycleHooks.as_str(), "lifecycle_hooks");
    assert_eq!(Capability::PaneLaunch.as_str(), "pane_launch");
    assert_eq!(
        serde_json::to_value(Capability::UiContributions).unwrap(),
        json!("ui_contributions")
    );
}

fn contribution(id: &str, kind: ContributionType, page: Option<&str>) -> Contribution {
    Contribution {
        id: id.to_string(),
        kind,
        title: "Title".to_string(),
        icon: None,
        placement: page.map(|p| Placement {
            page: Some(p.to_string()),
            region: None,
        }),
        priority: 100,
        refresh: Refresh::default(),

        visibility: Default::default(),
        lifecycle: Default::default(),
    }
}

#[test]
fn contribution_deserializes_from_contract_example_with_defaults() {
    let value = json!({
        "type": "widget",
        "id": "git.status",
        "title": "Git Status",
        "placement": { "page": "project.detail", "region": "overview" },
        "priority": 100,
        "refresh": { "strategy": "on_demand" }
    });
    let c: Contribution = serde_json::from_value(value).unwrap();
    assert_eq!(c.id, "git.status");
    assert_eq!(c.kind, ContributionType::Widget);
    assert_eq!(c.title, "Git Status");
    assert_eq!(
        c.placement.as_ref().unwrap().page.as_deref(),
        Some("project.detail")
    );
    assert_eq!(
        c.placement.as_ref().unwrap().region.as_deref(),
        Some("overview")
    );
    assert_eq!(c.priority, 100);
    assert_eq!(c.refresh.strategy, RefreshStrategy::OnDemand);
    assert_eq!(c.refresh.seconds, None);
    assert_eq!(c.validate(), Ok(()));

    let minimal: Contribution =
        serde_json::from_value(json!({ "type": "page", "id": "p1", "title": "P" })).unwrap();
    assert_eq!(minimal.priority, 100);
    assert_eq!(minimal.placement, None);
    assert_eq!(minimal.refresh, Refresh::default());
    assert_eq!(minimal.refresh.strategy, RefreshStrategy::OnDemand);

    for (json_type, expected) in [
        ("page", ContributionType::Page),
        ("widget", ContributionType::Widget),
        ("panel", ContributionType::Panel),
        ("sidebar_entry", ContributionType::SidebarEntry),
        ("project_card", ContributionType::ProjectCard),
        ("status_indicator", ContributionType::StatusIndicator),
        ("action", ContributionType::Action),
        ("settings_panel", ContributionType::SettingsPanel),
    ] {
        let parsed: ContributionType = serde_json::from_value(json!(json_type)).unwrap();
        assert_eq!(parsed, expected);
    }
}

#[test]
fn contribution_validation_cases() {
    for kind in [
        ContributionType::Page,
        ContributionType::Widget,
        ContributionType::Panel,
        ContributionType::SidebarEntry,
        ContributionType::ProjectCard,
        ContributionType::StatusIndicator,
        ContributionType::Action,
        ContributionType::SettingsPanel,
    ] {
        let c = contribution("valid-id_1.x", kind, Some("dashboard"));
        assert_eq!(c.validate(), Ok(()), "kind={kind:?}");
    }

    // bad id
    for bad_id in [
        "",
        "-bad",
        ".bad",
        "_bad",
        "has space",
        "bad!",
        &"a".repeat(129),
    ] {
        let c = contribution(bad_id, ContributionType::Page, Some("dashboard"));
        assert!(
            matches!(c.validate(), Err(ContributionError::InvalidId(id)) if id == bad_id),
            "id={bad_id:?}"
        );
    }
    assert_eq!(
        contribution(
            &format!("a{}", "b".repeat(127)),
            ContributionType::Page,
            Some("dashboard")
        )
        .validate(),
        Ok(())
    );

    // empty title
    let mut c = contribution("ok", ContributionType::Page, None);
    c.title = "  ".to_string();
    assert_eq!(
        c.validate(),
        Err(ContributionError::EmptyTitle("ok".to_string()))
    );

    // missing placement for widget/panel (None or whitespace page)
    for kind in [ContributionType::Widget, ContributionType::Panel] {
        let c = contribution("c1", kind, None);
        assert_eq!(
            c.validate(),
            Err(ContributionError::MissingPlacement {
                id: "c1".to_string(),
                kind
            })
        );
        let c = contribution("c1", kind, Some("   "));
        assert_eq!(
            c.validate(),
            Err(ContributionError::MissingPlacement {
                id: "c1".to_string(),
                kind
            })
        );
    }

    // An action needs no page: V3 §8.1 puts it in the command palette.
    for page in [None, Some(""), Some("   "), Some("project.detail")] {
        let c = contribution("act", ContributionType::Action, page);
        assert_eq!(c.validate(), Ok(()), "action with page={page:?}");
    }

    // interval requires positive seconds
    let mut c = contribution("timer", ContributionType::Page, None);
    c.refresh = Refresh {
        strategy: RefreshStrategy::Interval,
        seconds: None,
    };
    assert_eq!(
        c.validate(),
        Err(ContributionError::InvalidRefresh("timer".to_string()))
    );
    c.refresh.seconds = Some(0);
    assert_eq!(
        c.validate(),
        Err(ContributionError::InvalidRefresh("timer".to_string()))
    );
    c.refresh.seconds = Some(5);
    assert_eq!(c.validate(), Ok(()));

    // non-interval ignores seconds
    let mut c = contribution("focus", ContributionType::Page, None);
    c.refresh = Refresh {
        strategy: RefreshStrategy::OnFocus,
        seconds: None,
    };
    assert_eq!(c.validate(), Ok(()));

    // duplicate ids in batch
    let batch = vec![
        contribution("dup", ContributionType::Page, Some("dashboard")),
        contribution("dup", ContributionType::SidebarEntry, Some("settings")),
    ];
    assert_eq!(
        validate_contributions(&batch),
        Err(ContributionError::InvalidId(
            "duplicate id: dup".to_string()
        ))
    );
    let ok_batch = vec![
        contribution("a", ContributionType::Page, Some("dashboard")),
        contribution("b", ContributionType::Widget, Some("project.detail")),
    ];
    assert_eq!(validate_contributions(&ok_batch), Ok(()));
    assert_eq!(validate_contributions(&[]), Ok(()));
}

#[test]
fn command_validation_cases() {
    let ok = PluginCommand {
        id: "docker.up".to_string(),
        title: "Up".to_string(),
        description: Some("Start".to_string()),
    };
    assert_eq!(ok.validate(), Ok(()));

    for bad_id in ["", "has space", "bad/slash", "bad:colon", "bad!"] {
        let c = PluginCommand {
            id: bad_id.to_string(),
            title: "T".to_string(),
            description: None,
        };
        assert!(c.validate().is_err(), "id={bad_id:?}");
    }
    let empty_title = PluginCommand {
        id: "ok".to_string(),
        title: "  ".to_string(),
        description: None,
    };
    assert!(empty_title.validate().is_err());

    let parsed: PluginCommand = serde_json::from_value(json!({ "id": "x", "title": "X" })).unwrap();
    assert_eq!(parsed.description, None);
}

#[test]
fn event_names_and_known_check() {
    assert_eq!(events::PROJECT_OPENED, "project.opened");
    assert_eq!(events::PROJECT_REGISTERED, "project.registered");
    assert_eq!(events::PROJECT_REMOVED, "project.removed");
    assert!(is_known_event("project.opened"));
    assert!(is_known_event("project.registered"));
    assert!(is_known_event("project.removed"));
    assert!(!is_known_event("project.closed"));
    assert!(!is_known_event(""));
}

#[test]
fn parse_line_accepts_request_response_and_notification() {
    let req = Incoming::parse_line(
        r#"{"jsonrpc":"2.0","id":7,"method":"project.get","params":{"project_id":"x"}}"#,
    )
    .unwrap();
    assert_eq!(
        req,
        Incoming::Request {
            id: json!(7),
            method: "project.get".to_string(),
            params: Some(json!({"project_id": "x"})),
        }
    );

    // Request ids may be non-integer JSON values.
    let req_str = Incoming::parse_line(r#"{"jsonrpc":"2.0","id":"abc","method":"ping"}"#).unwrap();
    assert_eq!(
        req_str,
        Incoming::Request {
            id: json!("abc"),
            method: "ping".to_string(),
            params: None
        }
    );

    let notif = Incoming::parse_line(
        r#"{"jsonrpc":"2.0","method":"event","params":{"event":"project.opened"}}"#,
    )
    .unwrap();
    assert_eq!(
        notif,
        Incoming::Notification {
            method: "event".to_string(),
            params: Some(json!({"event": "project.opened"})),
        }
    );

    // id null with method -> notification
    let notif_null =
        Incoming::parse_line(r#"{"jsonrpc":"2.0","id":null,"method":"event"}"#).unwrap();
    assert_eq!(
        notif_null,
        Incoming::Notification {
            method: "event".to_string(),
            params: None
        }
    );

    let ok =
        Incoming::parse_line(r#"{"jsonrpc":"2.0","id":3,"result":{"api_version":"1"}}"#).unwrap();
    assert_eq!(
        ok,
        Incoming::Response {
            id: 3,
            result: Ok(json!({"api_version": "1"}))
        }
    );

    // result null is a valid successful response
    let null_result = Incoming::parse_line(r#"{"jsonrpc":"2.0","id":0,"result":null}"#).unwrap();
    assert_eq!(
        null_result,
        Incoming::Response {
            id: 0,
            result: Ok(serde_json::Value::Null)
        }
    );

    let err = Incoming::parse_line(
        r#"{"jsonrpc":"2.0","id":4,"error":{"code":-32000,"message":"denied"}}"#,
    )
    .unwrap();
    assert_eq!(
        err,
        Incoming::Response {
            id: 4,
            result: Err(JsonRpcError::new(-32000, "denied")),
        }
    );
}

#[test]
fn parse_line_rejects_invalid_messages() {
    // garbage / non-JSON
    assert!(matches!(
        Incoming::parse_line("not json"),
        Err(ProtocolError::MalformedJson(_))
    ));
    assert!(matches!(
        Incoming::parse_line(""),
        Err(ProtocolError::MalformedJson(_))
    ));
    // non-object JSON
    assert!(matches!(
        Incoming::parse_line("[1,2]"),
        Err(ProtocolError::Invalid(_))
    ));
    assert!(matches!(
        Incoming::parse_line("\"hi\""),
        Err(ProtocolError::Invalid(_))
    ));

    // wrong/missing jsonrpc
    assert!(matches!(
        Incoming::parse_line(r#"{"jsonrpc":"1.0","id":1,"method":"x"}"#),
        Err(ProtocolError::Invalid(_))
    ));
    assert!(matches!(
        Incoming::parse_line(r#"{"id":1,"method":"x"}"#),
        Err(ProtocolError::Invalid(_))
    ));
    assert!(matches!(
        Incoming::parse_line(r#"{"jsonrpc":2,"id":1,"method":"x"}"#),
        Err(ProtocolError::Invalid(_))
    ));

    // no method and no id
    assert!(matches!(
        Incoming::parse_line(r#"{"jsonrpc":"2.0"}"#),
        Err(ProtocolError::Invalid(_))
    ));
    assert!(matches!(
        Incoming::parse_line(r#"{"jsonrpc":"2.0","id":null}"#),
        Err(ProtocolError::Invalid(_))
    ));

    // response with both result and error
    assert!(matches!(
        Incoming::parse_line(
            r#"{"jsonrpc":"2.0","id":1,"result":null,"error":{"code":1,"message":"m"}}"#
        ),
        Err(ProtocolError::Invalid(_))
    ));
    // response with neither
    assert!(matches!(
        Incoming::parse_line(r#"{"jsonrpc":"2.0","id":1}"#),
        Err(ProtocolError::Invalid(_))
    ));

    // response id must be integer >= 0
    for bad_id in [r#""1""#, "-1", "1.5", "null", "true"] {
        let line = format!(r#"{{"jsonrpc":"2.0","id":{bad_id},"result":null}}"#);
        assert!(
            matches!(Incoming::parse_line(&line), Err(ProtocolError::Invalid(_))),
            "id={bad_id}"
        );
    }

    // method must be a string
    assert!(matches!(
        Incoming::parse_line(r#"{"jsonrpc":"2.0","id":1,"method":42}"#),
        Err(ProtocolError::Invalid(_))
    ));

    // error object malformed
    assert!(matches!(
        Incoming::parse_line(r#"{"jsonrpc":"2.0","id":1,"error":{"code":"x"}}"#),
        Err(ProtocolError::Invalid(_))
    ));
}

#[test]
fn protocol_consts_and_serialization_helpers() {
    assert_eq!(JSONRPC_VERSION, "2.0");
    assert_eq!(MAX_MESSAGE_BYTES, 1_048_576);
    assert_eq!(DEFAULT_TIMEOUT_SECS, 10);
    assert_eq!(INIT_TIMEOUT_SECS, 30);
    assert_eq!(MAX_PROTOCOL_STRIKES, 3);
    assert_eq!(error_codes::PARSE_ERROR, -32700);
    assert_eq!(error_codes::INVALID_REQUEST, -32600);
    assert_eq!(error_codes::METHOD_NOT_FOUND, -32601);
    assert_eq!(error_codes::INVALID_PARAMS, -32602);
    assert_eq!(error_codes::INTERNAL_ERROR, -32603);
    assert_eq!(error_codes::CAPABILITY_DENIED, -32000);
    assert_eq!(error_codes::MANIFEST_INVALID, -32001);
    assert_eq!(error_codes::TIMEOUT, -32002);
    assert_eq!(error_codes::PLUGIN_UNAVAILABLE, -32003);

    let ok = JsonRpcResponse::ok(1, json!({"ok": true}));
    let line = serde_json::to_string(&ok).unwrap();
    assert!(line.contains("\"result\""));
    assert!(!line.contains("\"error\""));
    assert_eq!(serde_json::from_str::<JsonRpcResponse>(&line).unwrap(), ok);

    let err = JsonRpcResponse::err(2, error_codes::TIMEOUT, "timed out");
    assert_eq!(
        serde_json::from_str::<JsonRpcResponse>(&serde_json::to_string(&err).unwrap()).unwrap(),
        err
    );
    assert_eq!(err.error.as_ref().unwrap().code, -32002);
    assert_eq!(err.result, None);

    let req = JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: 5,
        method: methods::INITIALIZE.to_string(),
        params: Some(json!({"api_version": "1"})),
    };
    let req_val = serde_json::to_value(&req).unwrap();
    assert_eq!(req_val["jsonrpc"], "2.0");
    assert_eq!(req_val["id"], 5);

    let notif = JsonRpcNotification {
        jsonrpc: JSONRPC_VERSION.to_string(),
        method: methods::EVENT_NOTIFICATION.to_string(),
        params: Some(json!({"event": events::PROJECT_OPENED})),
    };
    let notif_val = serde_json::to_value(&notif).unwrap();
    assert!(notif_val.get("id").is_none());
    assert_eq!(notif_val["method"], "event");

    let init_params = InitializeParams {
        api_version: HOST_API_VERSION.to_string(),
        host: HostInfo {
            name: HOST_NAME.to_string(),
            version: HOST_VERSION.to_string(),
        },
    };
    let v = serde_json::to_value(&init_params).unwrap();
    assert_eq!(
        v,
        json!({"api_version": "1", "host": {"name": "rex-explorer", "version": HOST_VERSION}})
    );
    let back: InitializeParams = serde_json::from_value(v).unwrap();
    assert_eq!(back, init_params);

    let init_result = InitializeResult {
        api_version: "1".to_string(),
        plugin: InitializePluginInfo {
            id: "docker".to_string(),
            name: "Docker".to_string(),
            version: "0.1.0".to_string(),
        },
    };
    let back: InitializeResult =
        serde_json::from_str(&serde_json::to_string(&init_result).unwrap()).unwrap();
    assert_eq!(back, init_result);
}

#[test]
fn initialize_result_deserializes_contract_shape_without_plugin_api_version() {
    // Exact shape from docs/plugin-api.md §4: plugin has only id/name/version.
    let contract = json!({
        "api_version": "1",
        "plugin": {"id": "docker", "name": "Docker Integration", "version": "0.1.0"}
    });
    let parsed: InitializeResult =
        serde_json::from_value(contract).expect("contract shape must parse");
    assert_eq!(parsed.api_version, "1");
    assert_eq!(parsed.plugin.id, "docker");
    assert_eq!(parsed.plugin.name, "Docker Integration");
    assert_eq!(parsed.plugin.version, "0.1.0");

    // plugin.get_info result shape from the contract.
    let info = json!({"id": "docker", "name": "Docker Integration", "version": "0.1.0"});
    let parsed_info: PluginInfoResult =
        serde_json::from_value(info).expect("contract info shape must parse");
    assert_eq!(parsed_info.id, "docker");
    assert_eq!(parsed_info.description, None);
    assert_eq!(parsed_info.author, None);
}

#[test]
fn contribution_defaults_visibility_and_lifecycle_and_rejects_blank_page() {
    let mut c = contribution("w", ContributionType::Widget, Some("dashboard"));
    assert!(!c.visibility.hidden);
    assert!(c.visibility.pages.is_empty());
    assert_eq!(c.lifecycle, ContributionLifecycle::Active);
    c.visibility.pages = vec!["dashboard".into()];
    c.lifecycle = ContributionLifecycle::Hidden;
    assert!(c.validate().is_ok());
    let round = serde_json::to_value(&c).unwrap();
    let back: Contribution = serde_json::from_value(round).unwrap();
    assert_eq!(back.visibility.pages, vec!["dashboard".to_string()]);
    assert_eq!(back.lifecycle, ContributionLifecycle::Hidden);

    let mut bad = contribution("bad", ContributionType::Widget, Some("dashboard"));
    bad.visibility.pages = vec!["  ".into()];
    assert!(matches!(
        bad.validate(),
        Err(ContributionError::InvalidVisibility(_))
    ));
}
