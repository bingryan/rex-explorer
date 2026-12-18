use rex_explorer_plugin_api::Capability;
use rex_explorer_plugin_api::capability::{is_known_method, methods, required_capability};
use rex_explorer_plugin_api::ui::{
    BadgeTone, Component, KeyValueItem, MAX_COMPONENT_COUNT, MAX_COMPONENT_DEPTH,
    MAX_COMPONENT_STRING_BYTES, RenderOutput, RenderState, RenderValidationError, StatusKind,
    TextStyle,
};
use serde_json::json;

#[test]
fn render_state_and_styles_serialize_snake_case() {
    for (state, expected) in [
        (RenderState::Ready, "ready"),
        (RenderState::Loading, "loading"),
        (RenderState::Error, "error"),
        (RenderState::Empty, "empty"),
        (RenderState::Disabled, "disabled"),
    ] {
        assert_eq!(serde_json::to_value(state).unwrap(), json!(expected));
        let back: RenderState = serde_json::from_value(json!(expected)).unwrap();
        assert_eq!(back, state);
    }
    assert_eq!(RenderState::default(), RenderState::Ready);

    for (style, expected) in [
        (TextStyle::Normal, "normal"),
        (TextStyle::Dim, "dim"),
        (TextStyle::Accent, "accent"),
        (TextStyle::Error, "error"),
    ] {
        assert_eq!(serde_json::to_value(style).unwrap(), json!(expected));
    }
    assert_eq!(TextStyle::default(), TextStyle::Normal);

    for (tone, expected) in [
        (BadgeTone::Neutral, "neutral"),
        (BadgeTone::Info, "info"),
        (BadgeTone::Success, "success"),
        (BadgeTone::Warning, "warning"),
        (BadgeTone::Error, "error"),
    ] {
        assert_eq!(serde_json::to_value(tone).unwrap(), json!(expected));
    }
    assert_eq!(BadgeTone::default(), BadgeTone::Neutral);

    for (kind, expected) in [
        (StatusKind::Ok, "ok"),
        (StatusKind::Warning, "warning"),
        (StatusKind::Error, "error"),
        (StatusKind::Loading, "loading"),
        (StatusKind::Disabled, "disabled"),
    ] {
        assert_eq!(serde_json::to_value(kind).unwrap(), json!(expected));
    }
}

#[test]
fn all_component_variants_round_trip_from_contract_json() {
    let samples = vec![
        json!({ "type": "text", "text": "hello" }),
        json!({ "type": "text", "text": "hello", "style": "accent" }),
        json!({ "type": "label", "text": "label" }),
        json!({ "type": "badge", "text": "ok" }),
        json!({ "type": "badge", "text": "warn", "tone": "warning" }),
        json!({ "type": "divider" }),
        json!({ "type": "list", "items": ["a", "b"] }),
        json!({ "type": "list", "items": [], "empty_text": "nothing" }),
        json!({ "type": "table", "columns": ["c1", "c2"], "rows": [["a", "b"]] }),
        json!({ "type": "key_value", "items": [{ "label": "k", "value": "v" }] }),
        json!({ "type": "progress", "value": 0.5 }),
        json!({ "type": "progress", "value": 1.0, "label": "Done", "text": "100%" }),
        json!({ "type": "status", "state": "ok", "text": "fine" }),
        json!({ "type": "button", "id": "btn", "label": "Click" }),
        json!({ "type": "button", "id": "btn", "label": "Click", "disabled": true, "action": "a.b" }),
        json!({
            "type": "group",
            "title": "Group",
            "children": [{ "type": "text", "text": "inner" }]
        }),
    ];
    for value in samples {
        let component: Component = serde_json::from_value(value.clone()).unwrap();
        let back = serde_json::to_value(&component).unwrap();
        let reparsed: Component = serde_json::from_value(back).unwrap();
        assert_eq!(reparsed, component);
        let output = RenderOutput {
            state: RenderState::Ready,
            message: None,
            components: vec![component],
        };
        assert_eq!(output.validate(), Ok(()));
    }
}

#[test]
fn component_exact_shapes_match_contract() {
    let text: Component = serde_json::from_value(json!({ "type": "text", "text": "hi" })).unwrap();
    assert_eq!(
        text,
        Component::Text {
            text: "hi".to_string(),
            style: TextStyle::Normal
        }
    );

    let badge: Component = serde_json::from_value(json!({ "type": "badge", "text": "b" })).unwrap();
    assert_eq!(
        badge,
        Component::Badge {
            text: "b".to_string(),
            tone: BadgeTone::Neutral
        }
    );

    let list: Component = serde_json::from_value(json!({ "type": "list" })).unwrap();
    assert_eq!(
        list,
        Component::List {
            items: vec![],
            empty_text: None
        }
    );

    let table: Component = serde_json::from_value(json!({ "type": "table" })).unwrap();
    assert_eq!(
        table,
        Component::Table {
            columns: vec![],
            rows: vec![]
        }
    );

    let kv: Component = serde_json::from_value(json!({
        "type": "key_value",
        "items": [{ "label": "Status", "value": "running" }]
    }))
    .unwrap();
    assert_eq!(
        kv,
        Component::KeyValue {
            items: vec![KeyValueItem {
                label: "Status".to_string(),
                value: "running".to_string()
            }]
        }
    );

    let progress: Component =
        serde_json::from_value(json!({ "type": "progress", "value": 0.25 })).unwrap();
    assert_eq!(
        progress,
        Component::Progress {
            value: 0.25,
            label: None,
            text: None
        }
    );

    let status: Component =
        serde_json::from_value(json!({ "type": "status", "state": "ok", "text": "ok" })).unwrap();
    assert_eq!(
        status,
        Component::Status {
            state: StatusKind::Ok,
            text: "ok".to_string()
        }
    );

    let button: Component =
        serde_json::from_value(json!({ "type": "button", "id": "b1", "label": "Go" })).unwrap();
    assert_eq!(
        button,
        Component::Button {
            id: "b1".to_string(),
            label: "Go".to_string(),
            disabled: false,
            action: None
        }
    );

    let group: Component = serde_json::from_value(json!({
        "type": "group",
        "children": [{ "type": "divider" }]
    }))
    .unwrap();
    assert_eq!(
        group,
        Component::Group {
            title: None,
            children: vec![Component::Divider]
        }
    );
}

#[test]
fn render_output_defaults_and_round_trip() {
    let output: RenderOutput = serde_json::from_value(json!({})).unwrap();
    assert_eq!(output, RenderOutput::default());
    assert_eq!(output.state, RenderState::Ready);
    assert_eq!(output.message, None);
    assert!(output.components.is_empty());

    let json = json!({
        "state": "error",
        "message": "boom",
        "components": [{ "type": "text", "text": "no", "style": "normal" }]
    });
    let output: RenderOutput = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(&output).unwrap(), json);
}

fn nested_group(depth: usize) -> Component {
    let mut component = Component::Text {
        text: "leaf".to_string(),
        style: TextStyle::Normal,
    };
    for _ in 1..depth {
        component = Component::Group {
            title: None,
            children: vec![component],
        };
    }
    component
}

#[test]
fn depth_boundary_is_eight() {
    let ok = RenderOutput {
        components: vec![nested_group(MAX_COMPONENT_DEPTH)],
        ..Default::default()
    };
    assert_eq!(ok.validate(), Ok(()));

    let too_deep = RenderOutput {
        components: vec![nested_group(MAX_COMPONENT_DEPTH + 1)],
        ..Default::default()
    };
    assert_eq!(
        too_deep.validate(),
        Err(RenderValidationError::DepthExceeded { depth: 9 })
    );
}

#[test]
fn component_count_boundary_is_200_including_groups() {
    let ok = RenderOutput {
        components: vec![Component::Group {
            title: None,
            children: (0..MAX_COMPONENT_COUNT - 1)
                .map(|_| Component::Divider)
                .collect(),
        }],
        ..Default::default()
    };
    assert_eq!(ok.validate(), Ok(()));

    let too_many = RenderOutput {
        components: (0..MAX_COMPONENT_COUNT + 1)
            .map(|_| Component::Divider)
            .collect(),
        ..Default::default()
    };
    assert_eq!(
        too_many.validate(),
        Err(RenderValidationError::TooManyComponents { count: 201 })
    );
}

#[test]
fn string_length_boundary_and_errors() {
    let ok = Component::Text {
        text: "x".repeat(MAX_COMPONENT_STRING_BYTES),
        style: TextStyle::Normal,
    };
    assert_eq!(
        RenderOutput {
            components: vec![ok],
            ..Default::default()
        }
        .validate(),
        Ok(())
    );

    let over = "x".repeat(MAX_COMPONENT_STRING_BYTES + 1);
    let cases = vec![
        Component::Text {
            text: over.clone(),
            style: TextStyle::Normal,
        },
        Component::Label { text: over.clone() },
        Component::Badge {
            text: over.clone(),
            tone: BadgeTone::Neutral,
        },
        Component::List {
            items: vec!["ok".to_string(), over.clone()],
            empty_text: None,
        },
        Component::List {
            items: vec![],
            empty_text: Some(over.clone()),
        },
        Component::Table {
            columns: vec![over.clone()],
            rows: vec![],
        },
        Component::Table {
            columns: vec![],
            rows: vec![vec![over.clone()]],
        },
        Component::KeyValue {
            items: vec![KeyValueItem {
                label: over.clone(),
                value: "v".to_string(),
            }],
        },
        Component::KeyValue {
            items: vec![KeyValueItem {
                label: "l".to_string(),
                value: over.clone(),
            }],
        },
        Component::Progress {
            value: 0.5,
            label: Some(over.clone()),
            text: None,
        },
        Component::Progress {
            value: 0.5,
            label: None,
            text: Some(over.clone()),
        },
        Component::Status {
            state: StatusKind::Ok,
            text: over.clone(),
        },
        Component::Button {
            id: "id".to_string(),
            label: over.clone(),
            disabled: false,
            action: None,
        },
        Component::Button {
            id: over.clone(),
            label: "l".to_string(),
            disabled: false,
            action: None,
        },
        Component::Button {
            id: "id".to_string(),
            label: "l".to_string(),
            disabled: false,
            action: Some(over.clone()),
        },
        Component::Group {
            title: Some(over.clone()),
            children: vec![],
        },
    ];
    for component in cases {
        assert_eq!(
            RenderOutput {
                components: vec![component],
                ..Default::default()
            }
            .validate(),
            Err(RenderValidationError::StringTooLong)
        );
    }

    assert_eq!(
        RenderOutput {
            message: Some(over),
            ..Default::default()
        }
        .validate(),
        Err(RenderValidationError::StringTooLong)
    );
}

#[test]
fn string_length_counts_bytes_not_chars() {
    // 1366 * 3 bytes = 4098 bytes, fewer than 4096 chars but over the byte limit.
    let multi = "é".repeat(2049);
    assert!(multi.len() > MAX_COMPONENT_STRING_BYTES);
    assert_eq!(
        RenderOutput {
            components: vec![Component::Label { text: multi }],
            ..Default::default()
        }
        .validate(),
        Err(RenderValidationError::StringTooLong)
    );
}

#[test]
fn non_finite_progress_rejected() {
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let output = RenderOutput {
            components: vec![Component::Progress {
                value,
                label: None,
                text: None,
            }],
            ..Default::default()
        };
        assert_eq!(
            output.validate(),
            Err(RenderValidationError::NonFiniteProgress)
        );
    }
}

#[test]
fn empty_button_id_and_label_rejected() {
    let empty_id = RenderOutput {
        components: vec![Component::Button {
            id: "   ".to_string(),
            label: "Go".to_string(),
            disabled: false,
            action: None,
        }],
        ..Default::default()
    };
    assert_eq!(
        empty_id.validate(),
        Err(RenderValidationError::EmptyButtonId)
    );

    let empty_label = RenderOutput {
        components: vec![Component::Button {
            id: "b1".to_string(),
            label: "\t".to_string(),
            disabled: false,
            action: None,
        }],
        ..Default::default()
    };
    assert_eq!(
        empty_label.validate(),
        Err(RenderValidationError::EmptyButtonLabel)
    );
}

#[test]
fn group_children_validated_even_without_title() {
    let output = RenderOutput {
        components: vec![Component::Group {
            title: None,
            children: vec![Component::Button {
                id: "".to_string(),
                label: "Go".to_string(),
                disabled: false,
                action: None,
            }],
        }],
        ..Default::default()
    };
    assert_eq!(output.validate(), Err(RenderValidationError::EmptyButtonId));
}

#[test]
fn from_json_validates_and_maps_errors_to_string() {
    let output = RenderOutput::from_json(json!({
        "components": [{ "type": "text", "text": "ok" }]
    }))
    .unwrap();
    assert_eq!(output.components.len(), 1);

    let unknown = RenderOutput::from_json(json!({
        "components": [{ "type": "nope" }]
    }));
    assert!(unknown.is_err());

    let too_long = RenderOutput::from_json(json!({
        "components": [{ "type": "label", "text": "x".repeat(4097) }]
    }));
    assert_eq!(
        too_long.unwrap_err(),
        RenderValidationError::StringTooLong.to_string()
    );
}

#[test]
fn ui_method_capabilities_and_known_methods() {
    assert_eq!(methods::UI_GET_CONTRIBUTIONS, "ui.get_contributions");
    assert_eq!(methods::UI_RENDER, "ui.render");
    assert_eq!(
        required_capability(methods::UI_GET_CONTRIBUTIONS),
        Some(Capability::UiContributions)
    );
    assert_eq!(
        required_capability(methods::UI_RENDER),
        Some(Capability::UiContributions)
    );
    assert!(is_known_method(methods::UI_GET_CONTRIBUTIONS));
    assert!(is_known_method(methods::UI_RENDER));
}

#[test]
fn list_table_and_key_value_items_count_toward_component_budget() {
    let list_too_big = RenderOutput {
        components: vec![Component::List {
            items: vec!["x".into(); MAX_COMPONENT_COUNT],
            empty_text: None,
        }],
        ..Default::default()
    };
    assert_eq!(
        list_too_big.validate(),
        Err(RenderValidationError::TooManyComponents {
            count: MAX_COMPONENT_COUNT + 1
        })
    );

    let table_too_big = RenderOutput {
        components: vec![Component::Table {
            columns: vec!["a".into()],
            rows: vec![vec!["v".into()]; MAX_COMPONENT_COUNT],
        }],
        ..Default::default()
    };
    assert_eq!(
        table_too_big.validate(),
        Err(RenderValidationError::TooManyComponents {
            count: MAX_COMPONENT_COUNT + 1
        })
    );

    let kv_too_big = RenderOutput {
        components: vec![Component::KeyValue {
            items: vec![
                rex_explorer_plugin_api::ui::KeyValueItem {
                    label: "l".into(),
                    value: "v".into(),
                };
                MAX_COMPONENT_COUNT
            ],
        }],
        ..Default::default()
    };
    assert_eq!(
        kv_too_big.validate(),
        Err(RenderValidationError::TooManyComponents {
            count: MAX_COMPONENT_COUNT + 1
        })
    );

    let bounded = RenderOutput {
        components: vec![Component::List {
            items: vec!["x".into(); MAX_COMPONENT_COUNT - 1],
            empty_text: None,
        }],
        ..Default::default()
    };
    assert_eq!(bounded.validate(), Ok(()));
}
