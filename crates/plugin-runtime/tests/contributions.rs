use rex_explorer_plugin_api::contribution::{Contribution, ContributionType, Placement, Refresh};
use rex_explorer_plugin_runtime::contributions::{ContributionRegistry, RegisterError};

fn contribution(
    id: &str,
    kind: ContributionType,
    page: Option<&str>,
    region: Option<&str>,
    priority: i64,
) -> Contribution {
    Contribution {
        id: id.to_string(),
        kind,
        title: format!("Title {id}"),
        icon: None,
        placement: page.map(|p| Placement {
            page: Some(p.to_string()),
            region: region.map(str::to_string),
        }),
        priority,
        refresh: Refresh::default(),

        visibility: Default::default(),
        lifecycle: Default::default(),
    }
}

fn widget(id: &str, page: &str, region: Option<&str>, priority: i64) -> Contribution {
    contribution(id, ContributionType::Widget, Some(page), region, priority)
}

#[test]
fn register_get_len_and_unregister() {
    let mut reg = ContributionRegistry::new();
    assert_eq!(reg.len(), 0);
    assert!(reg.get("a").is_none());

    let ids = reg
        .register(
            "p1",
            vec![
                widget("a", "dashboard", None, 10),
                widget("b", "dashboard", None, 20),
            ],
        )
        .unwrap();
    assert_eq!(ids, vec!["a", "b"]);
    assert_eq!(reg.len(), 2);

    let (owner, got) = reg.get("a").unwrap();
    assert_eq!(owner, "p1");
    assert_eq!(got.id, "a");

    assert_eq!(reg.unregister("p2", &["a".to_string()]), 0);
    assert_eq!(reg.len(), 2);
    assert_eq!(
        reg.unregister("p1", &["a".to_string(), "missing".to_string()]),
        1
    );
    assert_eq!(reg.len(), 1);
    assert!(reg.get("a").is_none());
    assert!(reg.get("b").is_some());
}

#[test]
fn duplicate_id_across_plugins_rejected_all_or_nothing() {
    let mut reg = ContributionRegistry::new();
    reg.register("p1", vec![widget("shared", "dashboard", None, 10)])
        .unwrap();

    let err = reg
        .register(
            "p2",
            vec![
                widget("fresh", "dashboard", None, 10),
                widget("shared", "dashboard", None, 20),
            ],
        )
        .unwrap_err();
    assert_eq!(
        err,
        RegisterError::DuplicateId {
            contribution_id: "shared".to_string(),
            existing_owner: "p1".to_string(),
        }
    );
    assert_eq!(reg.len(), 1);
    assert!(reg.get("fresh").is_none());
    assert_eq!(reg.get("shared").unwrap().0, "p1");
}

#[test]
fn register_rejects_invalid_contribution_all_or_nothing() {
    let mut reg = ContributionRegistry::new();
    let mut bad = widget("bad id", "dashboard", None, 10);
    bad.title = "Title".to_string();
    let err = reg
        .register("p1", vec![widget("good", "dashboard", None, 10), bad])
        .unwrap_err();
    match err {
        RegisterError::Invalid {
            contribution_id,
            reason,
        } => {
            assert_eq!(contribution_id, "bad id");
            assert!(reason.contains("invalid contribution id"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(reg.len(), 0);
    assert!(reg.get("good").is_none());

    let empty_title = Contribution {
        title: "   ".to_string(),
        ..widget("t", "dashboard", None, 10)
    };
    let err = reg.register("p1", vec![empty_title]).unwrap_err();
    assert!(
        matches!(err, RegisterError::Invalid { ref contribution_id, .. } if contribution_id == "t")
    );

    let missing_page = contribution("p", ContributionType::Widget, None, None, 10);
    let err = reg.register("p1", vec![missing_page]).unwrap_err();
    assert!(
        matches!(err, RegisterError::Invalid { ref contribution_id, .. } if contribution_id == "p")
    );
}

#[test]
fn replace_owner_replaces_only_that_plugin() {
    let mut reg = ContributionRegistry::new();
    reg.register("p1", vec![widget("a", "dashboard", None, 10)])
        .unwrap();
    reg.register("p2", vec![widget("b", "dashboard", None, 10)])
        .unwrap();

    // p1 may reuse its own id.
    let ids = reg
        .replace_owner(
            "p1",
            vec![
                widget("a", "dashboard", None, 30),
                widget("c", "dashboard", None, 5),
            ],
        )
        .unwrap();
    assert_eq!(ids, vec!["a", "c"]);
    assert_eq!(reg.len(), 3);
    assert_eq!(reg.get("a").unwrap().1.priority, 30);
    assert_eq!(reg.get("b").unwrap().0, "p2");
    assert!(reg.get("c").is_some());

    // Replacing p1 with a p2-owned id fails and keeps old p1 contributions intact.
    let err = reg
        .replace_owner(
            "p1",
            vec![
                widget("d", "dashboard", None, 10),
                widget("b", "dashboard", None, 10),
            ],
        )
        .unwrap_err();
    assert_eq!(
        err,
        RegisterError::DuplicateId {
            contribution_id: "b".to_string(),
            existing_owner: "p2".to_string(),
        }
    );
    assert!(reg.get("a").is_some());
    assert!(reg.get("c").is_some());
    assert!(reg.get("d").is_none());

    // Replacing p1 with an invalid item also keeps old state.
    let mut invalid = widget("x", "dashboard", None, 10);
    invalid.title = String::new();
    assert!(reg.replace_owner("p1", vec![invalid]).is_err());
    assert!(reg.get("a").is_some());
    assert!(reg.get("c").is_some());

    // Replacing with empty removes previous contributions.
    assert!(reg.replace_owner("p1", vec![]).unwrap().is_empty());
    assert_eq!(reg.len(), 1);
    assert!(reg.get("a").is_none());
}

#[test]
fn remove_owner_removes_all_owned_entries() {
    let mut reg = ContributionRegistry::new();
    reg.register("p1", vec![widget("a", "dashboard", None, 1)])
        .unwrap();
    reg.register("p2", vec![widget("b", "dashboard", None, 1)])
        .unwrap();

    assert_eq!(reg.remove_owner("p1"), 1);
    assert_eq!(reg.remove_owner("p1"), 0);
    assert_eq!(reg.len(), 1);
    assert!(reg.get("b").is_some());
}

#[test]
fn resolve_filters_kind_page_region_and_sorts() {
    let mut reg = ContributionRegistry::new();
    reg.register(
        "p1",
        vec![
            widget("b", "dashboard", None, 20),
            widget("a", "dashboard", None, 20),
            widget("z", "dashboard", Some("widgets"), 5),
            widget("other", "project.detail", None, 1),
            Contribution {
                kind: ContributionType::Panel,
                visibility: Default::default(),
                lifecycle: Default::default(),
                ..widget("panel", "dashboard", None, 1)
            },
        ],
    )
    .unwrap();

    // No region filter: all dashboard widgets sorted priority, then id.
    let resolved = reg.resolve(ContributionType::Widget, "dashboard", None);
    let ids: Vec<_> = resolved
        .iter()
        .map(|(owner, c)| (owner.as_str(), c.id.as_str()))
        .collect();
    assert_eq!(ids, vec![("p1", "z"), ("p1", "a"), ("p1", "b")]);

    // Some region: exact region match plus regionless entries.
    let resolved = reg.resolve(ContributionType::Widget, "dashboard", Some("widgets"));
    let ids: Vec<_> = resolved.iter().map(|(_, c)| c.id.as_str()).collect();
    assert_eq!(ids, vec!["z", "a", "b"]);

    // Non-matching region excludes regioned entries; regionless still match.
    let resolved = reg.resolve(ContributionType::Widget, "dashboard", Some("status"));
    let ids: Vec<_> = resolved.iter().map(|(_, c)| c.id.as_str()).collect();
    assert_eq!(ids, vec!["a", "b"]);

    assert!(
        reg.resolve(ContributionType::Panel, "settings", None)
            .is_empty()
    );
}

#[test]
fn all_is_sorted_by_priority_then_id() {
    let mut reg = ContributionRegistry::new();
    reg.register("p2", vec![widget("b", "dashboard", None, 10)])
        .unwrap();
    reg.register(
        "p1",
        vec![
            widget("z", "dashboard", None, 5),
            widget("a", "dashboard", None, 10),
        ],
    )
    .unwrap();

    let all = reg.all();
    let ids: Vec<_> = all.iter().map(|(_, c)| c.id.as_str()).collect();
    assert_eq!(ids, vec!["z", "a", "b"]);
}
