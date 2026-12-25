//! Panel renderer tests (right-sidebar spec §4.2): the PROJECTS block
//! (ordering, markers, nested repos), selected-project selection rules, and
//! byte-level no-alt-screen. All output stays line-oriented plain text.

use rex_explorer_cli::panel::{self, PanelModel, PanelProject, PanelRepo};
use rex_explorer_cli::render::{RepoLine, StatusModel};
use rex_explorer_core::registry::Registry;
use rex_explorer_core::repository::Repository as CoreRepository;
use rex_explorer_storage::Database;
use rex_explorer_storage::store_impl::SqliteStore;

fn test_registry() -> (Registry, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Database::open(&dir.path().join("t.sqlite")).unwrap();
    db.migrate().unwrap();
    (Registry::new(Box::new(SqliteStore::new(db))), dir)
}

fn selected_status_model() -> StatusModel {
    StatusModel {
        name: "repo-b".to_string(),
        path: "~/rex-demo/repo-b".to_string(),
        session_label: None,
        repositories: Vec::new(),
        sections: Vec::new(),
    }
}

/// A hand-built two-project model: one favorite with an open session and two
/// repos, one plain project that is selected.
fn fixture_model() -> PanelModel {
    PanelModel {
        sessions: None,
        projects: vec![
            PanelProject {
                name: "sandx".to_string(),
                favorite: true,
                available: true,
                open: Some("sandx".to_string()),
                repos: vec![
                    PanelRepo {
                        name: "control-api".to_string(),
                        branch: Some("main".to_string()),
                        dirty: Some(2),
                        exists: true,
                    },
                    PanelRepo {
                        name: "node-agent".to_string(),
                        branch: None,
                        dirty: None,
                        exists: false,
                    },
                ],
            },
            PanelProject {
                name: "repo-b".to_string(),
                favorite: false,
                available: false,
                open: None,
                repos: Vec::new(),
            },
        ],
        selected_name: Some("repo-b".to_string()),
        selected: Some(selected_status_model()),
        view: panel::PanelView::default(),
        files: panel::FileTree::default(),
        git: Default::default(),
        plugin_views: panel::PluginViewPanel::default(),
    }
}

#[test]
fn snapshot_panel_plain() {
    let expected = "  \u{f120}   \u{f07b}   \u{e702}   \u{f067}   \u{f0c9}   \u{f021} \n\n\
PROJECTS                                               2\n\
\x20\x20▸ \u{e5ff} sandx                                   2 modified\n\
\x20\x20· \u{e5ff} repo-b (unavailable)\n\
↑↓ Enter · 1-9 · n new · t/f · r · s help"
        .to_string();
    assert_eq!(panel::render_panel(&fixture_model(), false, 56), expected);
}

#[test]
fn snapshot_panel_color_always() {
    let e = "\u{1b}[";
    let text = panel::render_panel(&fixture_model(), true, 56);
    // Selected project name is bold, the disclosure markers are dim, and
    // the aggregate modified count is amber.
    assert!(
        text.contains(&format!("{e}1mrepo-b (unavailable)\u{1b}[0m")),
        "{text:?}"
    );
    assert!(text.contains(&format!("{e}2m▸\u{1b}[0m")), "{text:?}");
    assert!(
        text.contains(&format!("{e}33m2 modified\u{1b}[0m")),
        "project aggregate modified count is amber: {text:?}"
    );
    // Selecting sandx opens its repository rows by default: branch cyan,
    // dirty amber, and the git icon in frex truecolor.
    let mut selected = fixture_model();
    selected.selected_name = Some("sandx".to_string());
    let dirty = panel::render_panel(&selected, true, 56);
    assert!(dirty.contains("control-api"), "{dirty:?}");
    assert!(
        dirty.contains(&format!("{e}36mmain\u{1b}[0m")),
        "branch is cyan accent: {dirty:?}"
    );
    assert!(
        dirty.contains(&format!("{e}33m2 modified\u{1b}[0m")),
        "the dirty count is amber: {dirty:?}"
    );
    assert!(
        dirty.contains("\u{1b}[38;2;224;90;58m\u{e702}\u{1b}[0m"),
        "repository rows use the git icon: {dirty:?}"
    );
}

#[test]
fn empty_registry_renders_placeholder_without_selected_block() {
    let model = PanelModel {
        sessions: None,
        projects: Vec::new(),
        selected_name: None,
        selected: None,
        view: panel::PanelView::default(),
        files: panel::FileTree::default(),
        git: Default::default(),
        plugin_views: panel::PluginViewPanel::default(),
    };
    let text = panel::render_panel(&model, false, 56);
    assert_eq!(
        text,
        "  \u{f120}   \u{f07b}   \u{e702}   \u{f067}   \u{f0c9}   \u{f021} \n\n\
PROJECTS                                               0\n\
\x20\x20No registered projects\n\
↑↓ Enter · 1-9 · n new · t/f · r · s help",
        "empty registry keeps no redundant bottom context"
    );
    assert!(!text.contains('\u{1b}'));
}

#[test]
fn panel_bytes_never_enable_alt_screen() {
    for color in [false, true] {
        let text = panel::render_panel(&fixture_model(), color, 56);
        assert!(
            !text.contains("\u{1b}[?1049"),
            "alt-screen sequence must not appear (color={color})"
        );
    }
}

#[test]
fn panel_lines_clamp_to_narrow_width() {
    let width = panel::MIN_COLUMNS;
    let text = panel::render_panel(&fixture_model(), false, width);
    for line in text.lines() {
        assert!(
            rex_explorer_cli::render::visible_len(line) <= width,
            "line exceeds panel width: {line:?}"
        );
    }
}

#[test]
fn build_orders_favorites_first_then_recency() {
    let (registry, dir) = test_registry();
    let make = |name: &str| {
        let path = dir.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        registry.register(&path, Some(name.to_string())).unwrap()
    };
    let a = make("alpha");
    let b = make("beta");
    make("gamma");

    // b is the favorite; a was opened most recently.
    registry.set_favorite(b.id, true).unwrap();
    registry.touch_opened(a.id).unwrap();

    let model = panel::build_panel_model(&registry, None, None, |_| Vec::new()).unwrap();
    let names: Vec<&str> = model.projects.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(
        names,
        ["beta", "alpha", "gamma"],
        "favorite first, then recency"
    );
    assert_eq!(model.selected_name.as_deref(), Some("alpha"));
}

#[test]
fn build_explicit_selection_wins_over_recency() {
    let (registry, dir) = test_registry();
    let make = |name: &str| {
        let path = dir.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        registry.register(&path, Some(name.to_string())).unwrap()
    };
    let opened = make("opened");
    make("quiet");
    registry.touch_opened(opened.id).unwrap();

    let model = panel::build_panel_model(&registry, Some("quiet"), None, |_| Vec::new()).unwrap();
    assert_eq!(model.selected_name.as_deref(), Some("quiet"));
    assert!(
        model.selected.is_some(),
        "the selected project must carry its status model"
    );
}

#[test]
fn build_nests_registered_repositories() {
    let (registry, dir) = test_registry();
    let proj = dir.path().join("sandx");
    std::fs::create_dir_all(&proj).unwrap();
    let project = rex_explorer_cli::commands::add(&registry, &proj, None).unwrap();
    let repo = dir.path().join("control-api");
    std::fs::create_dir_all(&repo).unwrap();
    registry
        .add_repository(project.id, &CoreRepository::new(repo, None, None).unwrap())
        .unwrap();

    let model = panel::build_panel_model(&registry, None, None, |_| Vec::new()).unwrap();
    assert_eq!(model.projects.len(), 1);
    assert_eq!(model.projects[0].repos.len(), 1);
    assert_eq!(model.projects[0].repos[0].name, "control-api");
    let text = panel::render_panel(&model, false, 56);
    assert!(text.contains("control-api"), "{text}");
}

#[test]
fn fit_columns_tracks_content_and_clamps() {
    // A narrow model: no long names, no repos — the floor applies.
    let narrow = PanelModel {
        sessions: None,
        projects: vec![PanelProject {
            name: "a".to_string(),
            favorite: false,
            available: true,
            open: None,
            repos: Vec::new(),
        }],
        selected_name: None,
        selected: None,
        view: panel::PanelView::default(),
        files: panel::FileTree::default(),
        git: Default::default(),
        plugin_views: panel::PluginViewPanel::default(),
    };
    assert_eq!(
        panel::fit_columns(&narrow),
        panel::MIN_COLUMNS,
        "short content must not shrink below the floor"
    );

    // The fixture's content is wider than the floor but inside the cap.
    let fitted = panel::fit_columns(&fixture_model());
    assert!(
        (panel::MIN_COLUMNS..=panel::MAX_COLUMNS).contains(&fitted),
        "fitted {fitted} must be clamped"
    );
}

#[test]
fn fit_columns_caps_absurdly_long_content() {
    let mut model = fixture_model();
    model.projects[0].name = "a-very-long-project-name-".repeat(4);
    model.projects[0].repos[0].branch = Some("feature/an-absurdly-long-branch-".repeat(3));
    assert_eq!(
        panel::fit_columns(&model),
        panel::MAX_COLUMNS,
        "long content must not widen the panel past the cap"
    );
}

// -- Panel selection across processes (spec §4.3 "Select Project") ----------

#[test]
fn selection_round_trips_per_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = panel::selection_path(dir.path(), Some("session:01a2-b3")).unwrap();
    assert_eq!(
        path.file_name().unwrap().to_string_lossy(),
        format!("{}-session-01a2-b3", panel::SELECTION_FILE),
        "the file name is a sanitized session id, one path component"
    );

    assert_eq!(
        panel::read_selection(dir.path(), Some("session:01a2-b3")),
        None
    );
    panel::write_selection(dir.path(), "session:01a2-b3", Some("prj-a")).unwrap();
    assert_eq!(
        panel::read_selection(dir.path(), Some("session:01a2-b3")).as_deref(),
        Some("prj-a")
    );
    // Another session is untouched: the selection is per session.
    assert_eq!(
        panel::read_selection(dir.path(), Some("session:other")),
        None
    );

    panel::write_selection(dir.path(), "session:01a2-b3", None).unwrap();
    assert_eq!(
        panel::read_selection(dir.path(), Some("session:01a2-b3")),
        None
    );
}

#[test]
fn selection_survives_a_malformed_id_without_escaping_the_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = panel::selection_path(dir.path(), Some("../../etc/passwd")).unwrap();
    assert_eq!(
        path.parent().unwrap(),
        dir.path(),
        "the sanitized name stays inside the data directory"
    );
    assert_eq!(panel::selection_path(dir.path(), None), None);
    assert_eq!(panel::selection_path(dir.path(), Some("  ")), None);
}

#[test]
fn selection_write_creates_the_data_directory() {
    let root = tempfile::tempdir().unwrap();
    let nested = root.path().join("a").join("b");
    panel::write_selection(&nested, "session:x", Some("prj-a")).unwrap();
    assert_eq!(
        panel::read_selection(&nested, Some("session:x")).as_deref(),
        Some("prj-a")
    );
}

#[test]
fn selection_clearing_a_missing_file_is_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    panel::write_selection(dir.path(), "session:x", None)
        .expect("clearing a selection that was never stored must not fail");
}

#[test]
fn hidden_panel_marks_round_trip_per_window_and_clear_by_block() {
    let dir = tempfile::tempdir().unwrap();
    panel::write_hidden_block(dir.path(), "session:x", "window:a", "block:p1").unwrap();
    panel::write_hidden_block(dir.path(), "session:x", "window:b", "block:p2").unwrap();
    assert_eq!(
        panel::read_hidden_block(dir.path(), "session:x", "window:a").as_deref(),
        Some("block:p1")
    );
    assert_eq!(
        panel::read_hidden_block(dir.path(), "session:x", "window:b").as_deref(),
        Some("block:p2")
    );
    assert_eq!(
        panel::read_hidden_block(dir.path(), "session:other", "window:a"),
        None,
        "marks are per session"
    );

    panel::write_hidden_block(dir.path(), "session:x", "window:a", "block:p3").unwrap();
    assert_eq!(
        panel::read_hidden_block(dir.path(), "session:x", "window:a").as_deref(),
        Some("block:p3"),
        "a newer mark for the same window replaces the old one"
    );

    panel::clear_hidden_block(dir.path(), "session:x", "block:p3").unwrap();
    assert_eq!(
        panel::read_hidden_block(dir.path(), "session:x", "window:a"),
        None
    );
    assert_eq!(
        panel::read_hidden_block(dir.path(), "session:x", "window:b").as_deref(),
        Some("block:p2"),
        "clearing one block leaves other hidden panels marked"
    );
    panel::clear_hidden_block(dir.path(), "session:x", "block:never-there").unwrap();
}

#[test]
fn hidden_marks_stay_inside_the_data_directory() {
    let dir = tempfile::tempdir().unwrap();
    panel::write_hidden_block(dir.path(), "../../etc", "../passwd", "block:p").unwrap();
    let entries: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap())
        .collect();
    assert_eq!(entries.len(), 1, "one sanitized session directory");
    assert_eq!(entries[0].path().parent().unwrap(), dir.path());
    assert!(
        entries[0]
            .file_name()
            .to_string_lossy()
            .starts_with("panel-hidden-")
    );
    assert_eq!(
        panel::read_hidden_block(dir.path(), "../../etc", "../passwd").as_deref(),
        Some("block:p")
    );
}

// -- Sessions block (session switching surfaced on the right) ----------------

fn sessions_model(sessions: Option<Vec<panel::PanelSession>>) -> PanelModel {
    PanelModel {
        sessions,
        projects: Vec::new(),
        selected_name: None,
        selected: None,
        view: panel::PanelView::default(),
        files: panel::FileTree::default(),
        git: Default::default(),
        plugin_views: panel::PluginViewPanel::default(),
    }
}

#[test]
fn sessions_render_above_projects_with_the_current_one_marked() {
    let model = sessions_model(Some(vec![
        panel::PanelSession {
            label: "work".to_string(),
            session_id: "session:a".to_string(),
            current: false,
            tabs: Vec::new(),
        },
        panel::PanelSession {
            label: "projects-right-sidebar".to_string(),
            session_id: "session:b".to_string(),
            current: true,
            tabs: vec![
                panel::PanelTab {
                    label: "Window 71b92f59".to_string(),
                    title: Some("Claude Code".to_string()),
                    window_id: "window:1".to_string(),
                    active: true,
                    status: Some("working".to_string()),
                    logo: panel::WindowLogo::Terminal,
                    first_seen: None,
                    blocks: Vec::new(),
                },
                panel::PanelTab {
                    label: "Window 2551360b".to_string(),
                    title: None,
                    window_id: "window:2".to_string(),
                    active: false,
                    status: Some("idle".to_string()),
                    logo: panel::WindowLogo::Terminal,
                    first_seen: None,
                    blocks: Vec::new(),
                },
            ],
        },
    ]));
    assert_eq!(
        panel::render_panel(&model, false, 56),
        "  \u{f120}   \u{f07b}   \u{e702}   \u{f067}   \u{f0c9}   \u{f021} \n\n\
SPACES                                                 2\n\
\x20\x20· work\n\n\
\x20\x20▾ projects-right-sidebar                             ←\n\
\x20\x20├─ \u{f120}  Claude Code ●\n\
\x20\x20╰─ \u{f120}  Window 2551360b ○\n\n\
AGENTS                                                 2\n\
WORKING\n\
\x20\x20\x20\x20\u{f120}  Claude Code                             ● working\n\n\
IDLE\n\
\x20\x20\x20\x20\u{f120}  Window 2551360b                            ○ idle\n\n\
PROJECTS                                               0\n\
\x20\x20No registered projects\n\
↑↓ Enter · 1-9 · n new · t/f · r · s help"
    );
}

#[test]
fn status_badges_use_the_same_marks_and_colours_as_the_rex_list() {
    let model = sessions_model(Some(vec![panel::PanelSession {
        label: "work".to_string(),
        session_id: "session:a".to_string(),
        current: true,
        tabs: vec![
            panel::PanelTab {
                label: "Window 1".to_string(),
                title: Some("Claude Code".to_string()),
                window_id: "window:1".to_string(),
                active: true,
                status: Some("blocked".to_string()),
                logo: panel::WindowLogo::ClaudeCode,
                first_seen: None,
                blocks: Vec::new(),
            },
            panel::PanelTab {
                label: "Window 2".to_string(),
                title: Some("Codex".to_string()),
                window_id: "window:2".to_string(),
                active: false,
                status: Some("error".to_string()),
                logo: panel::WindowLogo::Codex,
                first_seen: None,
                blocks: Vec::new(),
            },
        ],
    }]));
    let plain = panel::render_panel(&model, false, 56);
    assert!(plain.contains("▲ needs you"), "{plain:?}");
    assert!(plain.contains("✖ failed"), "{plain:?}");
    let color = panel::render_panel(&model, true, 56);
    assert!(
        color.contains("\u{1b}[1;33m▲ needs you\u{1b}[0m"),
        "{color:?}"
    );
    assert!(color.contains("\u{1b}[1;31m✖ failed\u{1b}[0m"), "{color:?}");
}

#[test]
fn urgent_tabs_sort_above_idle_ones_within_a_session() {
    let model = sessions_model(Some(vec![panel::PanelSession {
        label: "work".to_string(),
        session_id: "session:a".to_string(),
        current: true,
        tabs: vec![
            panel::PanelTab {
                label: "Window idle".to_string(),
                title: Some("idle-tab".to_string()),
                window_id: "window:1".to_string(),
                active: true,
                status: Some("idle".to_string()),
                logo: panel::WindowLogo::Terminal,
                first_seen: None,
                blocks: Vec::new(),
            },
            panel::PanelTab {
                label: "Window blocked".to_string(),
                title: Some("blocked-tab".to_string()),
                window_id: "window:2".to_string(),
                active: false,
                status: Some("blocked".to_string()),
                logo: panel::WindowLogo::ClaudeCode,
                first_seen: None,
                blocks: Vec::new(),
            },
        ],
    }]));
    let text = panel::render_panel(&model, false, 56);
    let agents = &text[text.find("AGENTS").expect("agents")..];
    let blocked = agents.find("blocked-tab").expect("blocked row");
    let idle = agents.find("idle-tab").expect("idle row");
    assert!(blocked < idle, "urgent row first: {agents:?}");
}

#[test]
fn an_empty_session_list_is_not_the_same_as_an_unreadable_one() {
    // `None` means Rex could not be asked, so the block is omitted rather
    // than claiming there are no sessions.
    assert_eq!(
        panel::render_panel(&sessions_model(None), false, 56),
        "  \u{f120}   \u{f07b}   \u{e702}   \u{f067}   \u{f0c9}   \u{f021} \n\n\
PROJECTS                                               0\n\
\x20\x20No registered projects\n\
↑↓ Enter · 1-9 · n new · t/f · r · s help"
    );
    assert_eq!(
        panel::render_panel(&sessions_model(Some(Vec::new())), false, 56),
        "  \u{f120}   \u{f07b}   \u{e702}   \u{f067}   \u{f0c9}   \u{f021} \n\n\
SPACES                                                 0\n\
\x20\x20No active sessions\n\
\x20\x20+ New session\n\n\
AGENTS                                                 0\n\
\x20\x20No agents\n\n\
PROJECTS                                               0\n\
\x20\x20No registered projects\n\
↑↓ Enter · 1-9 · n new · t/f · r · s help"
    );
}

#[test]
fn parse_sessions_keeps_rex_order_and_marks_the_current_one() {
    let json = r#"{"sessions":[
        {"session_id":"session:01a2-a","label":"alpha"},
        {"session_id":"session:01a2-b","label":"beta"}
    ]}"#;
    let sessions = panel::parse_sessions(json, Some("session:01a2-b")).unwrap();
    let rows: Vec<(&str, bool)> = sessions
        .iter()
        .map(|s| (s.label.as_str(), s.current))
        .collect();
    assert_eq!(rows, [("alpha", false), ("beta", true)]);
}

#[test]
fn parse_sessions_degrades_instead_of_guessing() {
    // A missing label falls back to the id's tail; anything that is not the
    // documented shape is `None`, so the panel drops the block.
    let unlabelled = panel::parse_sessions(
        r#"{"sessions":[{"session_id":"session:01a27c59-1e62-7795-a465-3eb9aa5a62b3"}]}"#,
        None,
    )
    .unwrap();
    assert_eq!(unlabelled[0].label, "5a62b3");
    assert!(!unlabelled[0].current);

    assert_eq!(panel::parse_sessions("not json", None), None);
    assert_eq!(panel::parse_sessions(r#"{"other":[]}"#, None), None);
}

#[test]
fn the_fitted_width_never_ignores_the_session_block() {
    let wide = sessions_model(Some(vec![panel::PanelSession {
        label: "a-rather-long-session-label".to_string(),
        session_id: "session:a".to_string(),
        current: false,
        tabs: Vec::new(),
    }]));
    assert!(
        panel::fit_columns(&wide) >= panel::MIN_COLUMNS,
        "a long session label participates in the fit like any other row"
    );
}

// -- Tabs nested under their session --------------------------------------

#[test]
fn parse_tabs_reads_the_documented_window_shape() {
    // The trimmed form of `rex window ls --json` (the `session.view` shape):
    // blocks live inside layers, and one window per session is active.
    let json = r#"{
      "active_window_id": "window:b",
      "windows": [
        {"window_id":"window:a","label":"Window a","layers":[
          {"blocks":[{"block_id":"block:1"},{"block_id":"block:2"}]}]},
        {"window_id":"window:b","label":"Window b","layers":[
          {"blocks":[{"block_id":"block:3"}]}]}
      ]
    }"#;
    let tabs = panel::parse_tabs(json).unwrap();
    assert_eq!(tabs.len(), 2);
    assert_eq!(tabs[0].label, "Window a");
    assert_eq!(tabs[0].status, None);
    assert!(!tabs[0].active);
    assert!(tabs[1].active, "active_window_id marks exactly one tab");
    assert_eq!(tabs[0].logo, panel::WindowLogo::Terminal);
}

#[test]
fn parse_tabs_degrades_instead_of_guessing() {
    // No blocks anywhere is still a tab, with no status badge invented.
    let bare = panel::parse_tabs(
        r#"{"active_window_id":"window:x","windows":[{"window_id":"window:x"}]}"#,
    )
    .unwrap();
    assert_eq!(bare.len(), 1);
    assert_eq!(bare[0].status, None);
    assert_eq!(
        bare[0].label, "x",
        "an unlabelled tab falls back to its id tail"
    );
    assert!(bare[0].active);

    assert_eq!(panel::parse_tabs("not json"), None);
    assert_eq!(panel::parse_tabs(r#"{"other":[]}"#), None);
}

#[test]
fn parse_sessions_never_calls_a_server_for_tabs() {
    // `parse_sessions` is the pure half; the tab round trip is `tabs_for`,
    // which runs only for ids a real listing returned.
    let sessions = panel::parse_sessions(
        r#"{"sessions":[{"session_id":"session:a","label":"alpha"}]}"#,
        None,
    )
    .unwrap();
    assert!(
        sessions[0].tabs.is_empty(),
        "no tabs are invented from a session listing"
    );
}

// -- Click targets and folding (docs/panel-mouse.md) ----------------------

fn clickable_model() -> PanelModel {
    PanelModel {
        sessions: Some(vec![panel::PanelSession {
            label: "alpha".to_string(),
            session_id: "session:a".to_string(),
            current: true,
            tabs: vec![
                panel::PanelTab {
                    label: "one".to_string(),
                    title: None,
                    window_id: "window:1".to_string(),
                    active: true,
                    status: None,
                    logo: panel::WindowLogo::Terminal,
                    first_seen: None,
                    blocks: Vec::new(),
                },
                panel::PanelTab {
                    label: "two".to_string(),
                    title: None,
                    window_id: "window:2".to_string(),
                    active: false,
                    status: None,
                    logo: panel::WindowLogo::Terminal,
                    first_seen: None,
                    blocks: Vec::new(),
                },
            ],
        }]),
        projects: Vec::new(),
        selected_name: None,
        selected: None,
        view: panel::PanelView::default(),
        files: panel::FileTree::default(),
        git: Default::default(),
        plugin_views: panel::PluginViewPanel::default(),
    }
}

#[test]
fn session_rows_fold_and_tab_rows_switch() {
    let frame = panel::render_panel_frame(
        &clickable_model(),
        false,
        56,
        &std::collections::HashSet::new(),
    );
    // Row 0 is the toolbar, 1 its spacer, 2 the SPACES header, 3 the
    // session, 4 and 5 its tabs, 6 the blank after SPACES, 7 AGENTS, 8 its
    // empty row, 9 its blank, then PROJECTS. The toolbar contributes six
    // spans before any of them; the session row has a fold span on its marker
    // and select spans on the rest.
    assert_eq!(frame.hits.len(), 11, "{:?}", frame.hits);
    let hits = &frame.hits[6..];
    assert_eq!(
        hits[0].target,
        panel::PanelTarget::Fold {
            session_id: "session:a".to_string()
        }
    );
    assert_eq!(hits[0].row, 3, "the session row");
    assert_eq!(
        hits[1].target,
        panel::PanelTarget::SelectSession {
            session_id: "session:a".to_string()
        }
    );
    assert_eq!(hits[1].cols, Some((0, 2)), "leading indent selects");
    assert_eq!(
        hits[2].target,
        panel::PanelTarget::SelectSession {
            session_id: "session:a".to_string()
        }
    );
    assert_eq!(hits[2].cols, Some((4, 56)), "label area selects");
    assert_eq!(
        hits[3].target,
        panel::PanelTarget::Switch {
            session_id: "session:a".to_string(),
            window_id: "window:1".to_string(),
        }
    );
    assert_eq!(hits[3].row, 4, "the first tab row");
    assert_eq!(hits[4].row, 5, "the second tab row");
}

#[test]
fn a_folded_session_hides_its_tabs_and_their_targets() {
    let mut collapsed = std::collections::HashSet::new();
    collapsed.insert("session:a".to_string());
    let frame = panel::render_panel_frame(&clickable_model(), false, 56, &collapsed);
    assert_eq!(
        frame.text,
        "  \u{f120}   \u{f07b}   \u{e702}   \u{f067}   \u{f0c9}   \u{f021} \n\n\
SPACES                                                 1\n\
\x20\x20▸ alpha                                              ←\n\n\
AGENTS                                                 0\n\
\x20\x20No agents\n\n\
PROJECTS                                               0\n\
\x20\x20No registered projects\n\
↑↓ Enter · 1-9 · n new · t/f · r · s help",
        "the marker flips and the tab rows are gone"
    );
    let hits = &frame.hits[6..];
    assert_eq!(
        hits.len(),
        3,
        "fold and the session's select spans survive; tab targets are gone"
    );
    assert!(matches!(hits[0].target, panel::PanelTarget::Fold { .. }));
    assert!(
        hits[1..]
            .iter()
            .all(|h| matches!(h.target, panel::PanelTarget::SelectSession { .. }))
    );
}

#[test]
fn a_session_with_no_tabs_has_no_fold_target() {
    let mut model = clickable_model();
    model.sessions.as_mut().unwrap()[0].tabs.clear();
    let frame = panel::render_panel_frame(&model, false, 56, &Default::default());
    assert!(
        !frame
            .hits
            .iter()
            .any(|h| matches!(h.target, panel::PanelTarget::Fold { .. })),
        "nothing to fold: {:?}",
        frame.hits
    );
    assert!(
        frame
            .hits
            .iter()
            .any(|h| matches!(h.target, panel::PanelTarget::SelectSession { .. })),
        "the session row is still selectable: {:?}",
        frame.hits
    );
    assert!(
        !frame
            .hits
            .iter()
            .any(|h| matches!(h.target, panel::PanelTarget::Switch { .. })),
        "nothing to switch: {:?}",
        frame.hits
    );
    assert!(frame.text.contains("alpha"), "the row still renders");
}

#[test]
fn hit_at_maps_a_row_and_ignores_the_rest() {
    let frame = panel::render_panel_frame(
        &clickable_model(),
        false,
        56,
        &std::collections::HashSet::new(),
    );
    assert!(matches!(
        panel::hit_at(&frame, 3, 2),
        Some(panel::PanelTarget::Fold { .. })
    ));
    assert!(matches!(
        panel::hit_at(&frame, 3, 0),
        Some(panel::PanelTarget::SelectSession { .. })
    ));
    assert!(matches!(
        panel::hit_at(&frame, 3, 40),
        Some(panel::PanelTarget::SelectSession { .. })
    ));
    assert!(matches!(
        panel::hit_at(&frame, 4, 99),
        Some(panel::PanelTarget::Switch { .. })
    ));
    // The spacer, SPACES header, AGENTS/empty rows, blanks, PROJECTS header,
    // the empty-project placeholder, divider and context accept nothing.
    // (The toolbar on row 0 does, which is its own test below.)
    for row in [1usize, 2, 6, 7, 8, 9, 10, 11, 12, 13, 14] {
        assert_eq!(panel::hit_at(&frame, row, 0), None, "row {row} is inert");
    }
    assert_eq!(panel::hit_at(&frame, 999, 0), None, "past the frame");
}

#[test]
fn colour_never_changes_the_hit_rows() {
    // A click maps to a frame line, and colour codes never add lines, so the
    // targets must be identical with and without ANSI.
    let plain = panel::render_panel_frame(&clickable_model(), false, 56, &Default::default());
    let colored = panel::render_panel_frame(&clickable_model(), true, 56, &Default::default());
    assert_eq!(plain.hits, colored.hits);
    assert_eq!(plain.text.lines().count(), colored.text.lines().count());
}

#[test]
fn whoami_parse_reads_the_session_or_refuses() {
    // `rex whoami --json` names the session the panel's own pane belongs to;
    // a layout cannot pass that id because it is built before the session
    // exists. Missing, blank, and malformed answers all yield None rather
    // than a guess -- the frame then has no bold current session, which is
    // the same thing a piped run shows.
    let good = r#"{"session_id":"session:01a2","window_id":"window:1","block_id":"block:9"}"#;
    assert_eq!(
        panel::parse_whoami_session(good).as_deref(),
        Some("session:01a2")
    );
    assert_eq!(panel::parse_whoami_session(r#"{"session_id":""}"#), None);
    assert_eq!(panel::parse_whoami_session(r#"{"window_id":"w"}"#), None);
    assert_eq!(panel::parse_whoami_session("not json"), None);
}

#[test]
fn missing_panels_are_found_per_tab() {
    // The tab backfill's pure half: every window without a block labelled
    // `rex-explorer panel` is listed with the block to anchor a new panel
    // beside. A window that already has one is left alone, and a detached
    // panel is not re-placed (it can be moved back instead).
    let mut focused = std::collections::HashMap::new();
    focused.insert("window:a".to_string(), "block:a1".to_string());
    let windows = vec![
        (
            "window:a".to_string(),
            vec!["block:a1".to_string(), "block:p".to_string()],
        ),
        ("window:b".to_string(), vec!["block:b1".to_string()]),
    ];
    let mut labels = std::collections::HashMap::new();
    labels.insert("block:a1".to_string(), "shell".to_string());
    labels.insert("block:p".to_string(), "rex-explorer panel".to_string());
    labels.insert("block:b1".to_string(), "shell".to_string());

    let missing = panel::missing_from(&focused, &windows, &labels, "rex-explorer panel");
    assert_eq!(
        missing,
        vec![panel::MissingPanel {
            window_id: "window:b".to_string(),
            anchor_block_id: "block:b1".to_string(),
        }],
        "only the tab without a panel is listed, anchored on its block"
    );
}

#[test]
fn split_result_yields_the_new_block_or_nothing() {
    // The backfill resizes the pane it just created, so it must read the
    // block id out of `rex split --json`. Anything else means "leave the
    // width alone", never a panic.
    let good = r#"{"anchor_id":"block:a","block_ids":["block:p"]}"#;
    assert_eq!(panel::parse_split_block(good).as_deref(), Some("block:p"));
    assert_eq!(
        panel::parse_split_block(r#"{"anchor_id":"block:a","block_ids":[]}"#),
        None
    );
    assert_eq!(panel::parse_split_block(r#"{"block_ids":"block:p"}"#), None);
    assert_eq!(panel::parse_split_block("not json"), None);
}

/// The toolbar's span for one action, from the frame it rendered.
fn toolbar_span(frame: &panel::PanelFrame, wanted: panel::ToolbarAction) -> (usize, usize) {
    let hit = frame
        .hits
        .iter()
        .find(|hit| hit.target == panel::PanelTarget::Toolbar { action: wanted })
        .expect("the toolbar renders every action");
    assert_eq!(hit.row, 0, "the toolbar is the first row");
    hit.cols
        .expect("a toolbar icon is a column span, not a whole row")
}

#[test]
fn every_toolbar_icon_is_its_own_click_target() {
    let frame = panel::render_panel_frame(&fixture_model(), false, 56, &Default::default());
    let actions = [
        (panel::ToolbarAction::ViewTerminal, (1, 4)),
        (panel::ToolbarAction::ViewFiles, (5, 8)),
        (panel::ToolbarAction::ViewGit, (9, 12)),
        (panel::ToolbarAction::NewSession, (13, 16)),
        (panel::ToolbarAction::TogglePanel, (17, 20)),
        (panel::ToolbarAction::Refresh, (21, 24)),
    ];
    for (action, expected) in actions {
        let span = toolbar_span(&frame, action);
        assert_eq!(
            span, expected,
            "3-column slot at a 4-column pitch (leading 1, gap 1): {action:?}"
        );
        // The whole 3-column slot is clickable: padding, glyph, padding.
        let expected_target = panel::PanelTarget::Toolbar { action };
        for col in span.0..span.1 {
            assert_eq!(
                panel::hit_at(&frame, 0, col),
                Some(&expected_target),
                "column {col} belongs to {action:?}"
            );
        }
        let next = panel::hit_at(&frame, 0, span.1);
        assert!(
            !matches!(next, Some(panel::PanelTarget::Toolbar { action: a }) if *a == action),
            "the column after {action:?} must not hit it too"
        );
    }
}

#[test]
fn the_toolbar_row_stays_one_per_action_as_colour_turns_on() {
    // Colour codes must not shift a span: a click maps to a frame column,
    // and ANSI is not part of that column count.
    let plain = panel::render_panel_frame(&fixture_model(), false, 56, &Default::default());
    let colored = panel::render_panel_frame(&fixture_model(), true, 56, &Default::default());
    for action in [
        panel::ToolbarAction::ViewTerminal,
        panel::ToolbarAction::ViewFiles,
        panel::ToolbarAction::ViewGit,
        panel::ToolbarAction::NewSession,
        panel::ToolbarAction::TogglePanel,
        panel::ToolbarAction::Refresh,
    ] {
        assert_eq!(
            toolbar_span(&plain, action),
            toolbar_span(&colored, action),
            "{action:?} must not move when colour is on"
        );
    }
}

#[test]
fn a_click_outside_the_icons_hits_nothing_on_the_toolbar_row() {
    let frame = panel::render_panel_frame(&fixture_model(), false, 56, &Default::default());
    // One leading margin column, 3-column slots and 1-column gaps: the inert
    // columns are 0, then one between consecutive slots, then past the last.
    for col in [0usize, 4, 8, 12, 16, 20, 55] {
        let hit = panel::hit_at(&frame, 0, col);
        assert!(
            !matches!(hit, Some(panel::PanelTarget::Toolbar { .. })),
            "column {col} is a gap, not a slot: {hit:?}"
        );
    }
    // The spacer row under the toolbar is inert across its whole width.
    assert_eq!(frame.text.lines().nth(1), Some(""));
    assert_eq!(panel::hit_at(&frame, 1, 2), None);
}

#[test]
fn a_whole_row_target_answers_every_column() {
    // The fold and switch targets are row concepts: a click on the label's
    // right edge must mean the row, not fall through.
    let hit = panel::HitRow::whole_row(
        3,
        panel::PanelTarget::Toolbar {
            action: panel::ToolbarAction::Refresh,
        },
    );
    assert!(hit.covers(3, 0));
    assert!(hit.covers(3, 999));
    assert!(!hit.covers(2, 0), "a different row");
    let span = panel::HitRow::span(
        3,
        4,
        6,
        panel::PanelTarget::Toolbar {
            action: panel::ToolbarAction::Refresh,
        },
    );
    assert!(span.covers(3, 4));
    assert!(span.covers(3, 5));
    assert!(!span.covers(3, 6), "the end is exclusive");
    assert!(!span.covers(3, 3), "before the span");
}

#[test]
fn toolbar_actions_that_are_rex_actions_name_them() {
    use panel::ToolbarAction;
    assert_eq!(ToolbarAction::ViewTerminal.rex_action(), None);
    assert_eq!(ToolbarAction::ViewFiles.rex_action(), None);
    assert_eq!(
        ToolbarAction::NewSession.rex_action(),
        Some("explorer_session_new")
    );
    assert_eq!(
        ToolbarAction::TogglePanel.rex_action(),
        Some("explorer_panel")
    );
    assert_eq!(
        ToolbarAction::Refresh.rex_action(),
        None,
        "a refresh is the panel's own, not a Rex action"
    );
}

// -- The file view --------------------------------------------------------

/// A throwaway project root: two files, one folder with a file inside, and a
/// hidden entry that must stay out of the tree.
fn tree_root() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("zeta.txt"), "zeta\n").unwrap();
    std::fs::write(root.join("alpha.rs"), "fn main() {}\n").unwrap();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(root.join("src").join("lib.rs"), "pub fn x() {}\n").unwrap();
    std::fs::write(root.join(".hidden"), "no\n").unwrap();
    dir
}

fn files_model(
    root: std::path::PathBuf,
    expanded: &[&str],
    shown: Option<panel::ShownFile>,
) -> PanelModel {
    let expanded: std::collections::HashSet<String> =
        expanded.iter().map(|s| s.to_string()).collect();
    let mut tree = panel::build_file_tree(root, &expanded);
    tree.shown = shown;
    PanelModel {
        sessions: None,
        projects: Vec::new(),
        selected_name: Some("demo".to_string()),
        selected: None,
        view: panel::PanelView::Files,
        files: tree,
        git: Default::default(),
        plugin_views: panel::PluginViewPanel::default(),
    }
}

#[test]
fn the_tree_lists_directories_first_then_files_alphabetically() {
    let dir = tree_root();
    let tree = panel::build_file_tree(dir.path().to_path_buf(), &Default::default());
    let rows: Vec<(&str, bool, usize)> = tree
        .rows
        .iter()
        .map(|r| (r.rel.as_str(), r.is_dir, r.depth))
        .collect();
    assert_eq!(
        rows,
        vec![
            ("src", true, 0),
            ("alpha.rs", false, 0),
            ("zeta.txt", false, 0)
        ],
        "folders before files, alphabetical, hidden entries out"
    );
}

#[cfg(unix)]
#[test]
fn file_rows_carry_sizes_from_metadata() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("small.txt"), "0123456789").unwrap();
    std::fs::write(root.join("target.bin"), vec![0u8; 2048]).unwrap();
    symlink("target.bin", root.join("link.bin")).unwrap();
    symlink("missing", root.join("broken")).unwrap();
    std::fs::create_dir(root.join("folder")).unwrap();

    let tree = panel::build_file_tree(root.to_path_buf(), &Default::default());
    let row = |rel: &str| {
        tree.rows
            .iter()
            .find(|row| row.rel == rel)
            .unwrap_or_else(|| panic!("missing row {rel}"))
    };
    assert_eq!(row("small.txt").size, Some(10));
    assert_eq!(row("target.bin").size, Some(2048));
    assert_eq!(row("link.bin").size, Some(2048), "symlink to a file");
    assert_eq!(row("broken").size, None, "broken link has no target size");
    assert_eq!(row("folder").size, None, "directories use the size cache");
}

#[test]
fn file_sizes_render_right_aligned_and_hide_below_thirty_columns() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("data.bin"), vec![0u8; 4300]).unwrap();
    std::fs::create_dir(dir.path().join("folder")).unwrap();
    let model = files_model(dir.path().to_path_buf(), &[], None);

    let wide = panel::render_panel_frame(&model, false, 48, &Default::default());
    let row = wide
        .text
        .lines()
        .find(|line| line.contains("data.bin"))
        .expect("file row");
    assert!(row.ends_with(" 4.2K"), "right-aligned size: {row:?}");
    assert!(
        rex_explorer_cli::render::visible_len(row) <= 48,
        "row fits the pane: {row:?}"
    );

    let dir_row = wide
        .text
        .lines()
        .find(|line| line.contains("folder"))
        .expect("directory row");
    assert!(dir_row.ends_with('…'), "directory placeholder: {dir_row:?}");
    assert_eq!(
        rex_explorer_cli::render::visible_len(dir_row),
        48,
        "size sits at the pane's right edge: {dir_row:?}"
    );

    let narrow = panel::render_panel_frame(&model, false, 24, &Default::default());
    assert!(
        !narrow.text.contains("4.2K"),
        "size column hidden below 30 columns: {}",
        narrow.text
    );
    for line in narrow.text.lines() {
        assert!(
            rex_explorer_cli::render::visible_len(line) <= 24,
            "row wider than the pane: {line:?}"
        );
    }
}

#[test]
fn files_size_modes_control_the_column_and_directory_sizes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("data.bin"), vec![0u8; 4300]).unwrap();
    std::fs::create_dir(dir.path().join("folder")).unwrap();
    let mut model = files_model(dir.path().to_path_buf(), &[], None);
    let folder = model
        .files
        .rows
        .iter_mut()
        .find(|row| row.rel == "folder")
        .expect("folder row");
    folder.dir_size = Some(panel::DirSize {
        total: 2048,
        entries: 1,
        capped: false,
        partial: false,
    });

    model.files.files_size = panel::FilesSize::Files;
    let files_only = panel::render_panel_frame(&model, false, 48, &Default::default());
    let file_row = files_only
        .text
        .lines()
        .find(|line| line.contains("data.bin"))
        .expect("file row");
    assert!(file_row.ends_with("4.2K"), "file size stays: {file_row:?}");
    let folder_row = files_only
        .text
        .lines()
        .find(|line| line.contains("folder"))
        .expect("folder row");
    assert!(
        !folder_row.contains("2.0K") && !folder_row.ends_with('…'),
        "directory sizes are hidden in files mode: {folder_row:?}"
    );

    model.files.files_size = panel::FilesSize::Off;
    let off = panel::render_panel_frame(&model, false, 48, &Default::default());
    assert!(
        !off.text.contains("4.2K"),
        "no size column when off: {}",
        off.text
    );
    assert!(
        !off.text.contains("2.0K"),
        "no directory sizes when off: {}",
        off.text
    );
    for line in off.text.lines() {
        assert!(
            rex_explorer_cli::render::visible_len(line) <= 48,
            "row fits the pane: {line:?}"
        );
    }
}

#[test]
fn files_dim_ignored_false_leaves_ignored_rows_undimmed() {
    let dir = tree_root();
    let mut model = files_model(dir.path().to_path_buf(), &[], None);
    model.files.dim_ignored = false;
    for row in &mut model.files.rows {
        if row.rel == "zeta.txt" {
            row.ignored = true;
        }
    }
    let ansi = panel::render_panel_frame(&model, true, 48, &Default::default());
    let row = ansi
        .text
        .lines()
        .find(|line| line.contains("zeta.txt"))
        .expect("row");
    assert!(
        !row.contains("\u{1b}[2mzeta.txt\u{1b}[0m"),
        "ignored row is not dimmed when the option is off: {row:?}"
    );
    assert!(row.contains("zeta.txt"), "{row:?}");
}

#[test]
fn ignored_rows_render_dim_in_ansi_and_truecolor_and_plain_without_color() {
    use rex_explorer_cli::git_palette::{ColorDepth, Palette};
    let dir = tree_root();
    let mut model = files_model(dir.path().to_path_buf(), &[], None);
    for row in &mut model.files.rows {
        if row.rel == "zeta.txt" {
            row.ignored = true;
            row.executable = true;
        }
    }

    let plain = panel::render_panel_frame(&model, false, 48, &Default::default());
    let plain_row = plain
        .text
        .lines()
        .find(|line| line.contains("zeta.txt"))
        .expect("row");
    assert!(plain_row.contains("zeta.txt*"), "{plain_row:?}");
    assert!(!plain.text.contains('\x1b'), "no color: {plain_row:?}");

    let ansi = panel::render_panel_frame(&model, true, 48, &Default::default());
    let ansi_row = ansi
        .text
        .lines()
        .find(|line| line.contains("zeta.txt"))
        .expect("row");
    assert!(
        ansi_row.contains("\u{1b}[2mzeta.txt\u{1b}[0m"),
        "ANSI-16 uses SGR 2 dim: {ansi_row:?}"
    );
    assert!(
        ansi_row.contains("\u{1b}[2m*\u{1b}[0m"),
        "suffix is dim too: {ansi_row:?}"
    );
    assert!(
        ansi_row.ends_with("\u{1b}[2m5\u{1b}[0m"),
        "size is dim too: {ansi_row:?}"
    );

    let truecolor = panel::render_panel_frame_with_logos(
        &model,
        true,
        48,
        None,
        &Default::default(),
        &Default::default(),
        0,
        false,
        &Default::default(),
        Palette::new(ColorDepth::TrueColor),
    );
    let tc_row = truecolor
        .text
        .lines()
        .find(|line| line.contains("zeta.txt"))
        .expect("row");
    assert!(
        tc_row.contains("\u{1b}[38;2;128;136;150mzeta.txt\u{1b}[0m"),
        "truecolor uses the palette meta RGB: {tc_row:?}"
    );
    assert!(
        tc_row.contains("\u{1b}[38;2;128;136;150m*\u{1b}[0m"),
        "suffix uses meta RGB: {tc_row:?}"
    );
}

#[test]
fn directory_sizes_render_values_and_capped_lower_bounds() {
    let dir = tree_root();
    let mut model = files_model(dir.path().to_path_buf(), &[], None);
    let src = model
        .files
        .rows
        .iter_mut()
        .find(|row| row.rel == "src")
        .expect("src row");
    src.dir_size = Some(panel::DirSize {
        total: 4300,
        entries: 3,
        capped: false,
        partial: false,
    });
    let frame = panel::render_panel_frame(&model, false, 48, &Default::default());
    let row = frame
        .text
        .lines()
        .find(|line| line.contains("src"))
        .expect("src row");
    assert!(row.ends_with("4.2K"), "directory size: {row:?}");
    assert!(rex_explorer_cli::render::visible_len(row) <= 48);

    let src = model
        .files
        .rows
        .iter_mut()
        .find(|row| row.rel == "src")
        .expect("src row");
    src.dir_size = Some(panel::DirSize {
        total: 2 * 1024 * 1024 * 1024,
        entries: 100_000,
        capped: true,
        partial: false,
    });
    let frame = panel::render_panel_frame(&model, false, 48, &Default::default());
    let row = frame
        .text
        .lines()
        .find(|line| line.contains("src"))
        .expect("src row");
    assert!(row.ends_with("≥2.0G"), "capped size: {row:?}");
    assert!(rex_explorer_cli::render::visible_len(row) <= 48);
}

#[test]
fn an_expanded_directory_splices_its_children_in() {
    let dir = tree_root();
    let expanded: std::collections::HashSet<String> = ["src".to_string()].into_iter().collect();
    let tree = panel::build_file_tree(dir.path().to_path_buf(), &expanded);
    let rels: Vec<&str> = tree.rows.iter().map(|r| r.rel.as_str()).collect();
    assert_eq!(rels, vec!["src", "src/lib.rs", "alpha.rs", "zeta.txt"]);
    assert!(tree.rows[0].open);
    assert_eq!(tree.rows[1].depth, 1);
}

#[test]
fn a_tree_row_is_a_click_target_and_a_file_row_shows_its_content() {
    let dir = tree_root();
    let model = files_model(dir.path().to_path_buf(), &[], None);
    let frame = panel::render_panel_frame(&model, false, 56, &Default::default());
    // Row 0 toolbar, row 1 the spacer, row 2 the path header, then rows.
    assert!(frame.text.lines().next().unwrap().contains('\u{f120}'));
    let header = frame.text.lines().nth(2).expect("the path header");
    assert!(
        header.starts_with('/') || header.starts_with('~'),
        "{header:?}"
    );
    assert!(!header.contains('\u{f15b}'), "no file icon: {header:?}");
    assert!(!header.contains("FILES /"), "{header:?}");
    assert!(
        header.ends_with(dir.path().file_name().unwrap().to_str().unwrap()),
        "the path header names the root: {header:?}"
    );
    let file_hit = frame
        .hits
        .iter()
        .find(|h| matches!(h.target, panel::PanelTarget::File { is_dir: false, .. }))
        .expect("a file row is clickable");
    assert_eq!(file_hit.row, 4, "alpha.rs is the second tree row");
    let dir_hit = frame
        .hits
        .iter()
        .find(|h| matches!(h.target, panel::PanelTarget::File { is_dir: true, .. }))
        .expect("a directory row is clickable");
    assert_eq!(dir_hit.row, 3);

    let shown = panel::read_shown_file(dir.path(), "alpha.rs");
    assert_eq!(shown.error, None);
    assert_eq!(shown.lines, vec!["fn main() {}".to_string()]);
}

#[test]
fn a_shown_file_replaces_the_tree_and_offers_a_way_back() {
    let dir = tree_root();
    let shown = panel::read_shown_file(dir.path(), "src/lib.rs");
    let model = files_model(dir.path().to_path_buf(), &["src"], Some(shown));
    let frame = panel::render_panel_frame(&model, false, 56, &Default::default());
    let header = frame.text.lines().nth(2).expect("the shown file's header");
    assert!(
        header.starts_with('/') || header.starts_with('~'),
        "{header:?}"
    );
    assert!(!header.contains('\u{f15b}'), "no file icon: {header:?}");
    assert!(header.contains("src/lib.rs"), "{header:?}");
    assert!(frame.text.contains("◂ back"), "{}", frame.text);
    assert!(frame.text.contains("pub fn x() {}"), "{}", frame.text);
    assert!(
        frame
            .hits
            .iter()
            .any(|h| h.target == panel::PanelTarget::FileBack),
        "the back row is clickable: {:?}",
        frame.hits
    );
    // The tree rows are gone while a file takes the area.
    assert!(
        !frame
            .hits
            .iter()
            .any(|h| matches!(h.target, panel::PanelTarget::File { .. }))
    );
}

#[test]
fn a_binary_file_says_so_instead_of_spraying_bytes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("blob.bin"), [0u8, 1, 2, 3]).unwrap();
    let shown = panel::read_shown_file(dir.path(), "blob.bin");
    assert_eq!(shown.error.as_deref(), Some("binary file"));
    assert!(shown.lines.is_empty());
    assert_eq!(shown.rel, "blob.bin");
}

#[test]
fn a_missing_file_names_itself_and_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let shown = panel::read_shown_file(dir.path(), "nope.txt");
    assert_eq!(shown.rel, "nope.txt");
    assert!(shown.error.is_some());
}

#[test]
fn a_long_file_is_cut_with_a_note_that_it_continues() {
    let dir = tempfile::tempdir().unwrap();
    let big = "x".repeat(panel::MAX_FILE_BYTES as usize + 10);
    std::fs::write(dir.path().join("big.txt"), &big).unwrap();
    let shown = panel::read_shown_file(dir.path(), "big.txt");
    assert_eq!(shown.error, None);
    let last = shown.lines.last().unwrap();
    assert!(last.contains("the file continues"), "{last}");
    assert!(
        last.contains(&format!("of {}", big.len())),
        "metadata size is reported: {last}"
    );
}

#[test]
fn shown_file_expands_tabs_and_strips_terminal_controls() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("evil.txt"),
        "safe\x1b[31mred\x1b]0;title\x07\tend\n",
    )
    .unwrap();
    let shown = panel::read_shown_file(dir.path(), "evil.txt");
    assert_eq!(shown.error, None);
    assert_eq!(shown.lines, vec!["safe[31mred]0;title    end".to_string()]);
}

#[test]
fn panel_frames_strip_terminal_controls_from_external_text() {
    let model = PanelModel {
        sessions: Some(vec![panel::PanelSession {
            label: "work\x1b]0;pwn\x07".to_string(),
            session_id: "s1".to_string(),
            current: true,
            tabs: vec![panel::PanelTab {
                label: "tab\x1b[2J".to_string(),
                title: Some("agent\x1b[31m".to_string()),
                window_id: "w1".to_string(),
                active: true,
                status: Some("working".to_string()),
                logo: panel::WindowLogo::Terminal,
                first_seen: None,
                blocks: Vec::new(),
            }],
        }]),
        projects: vec![panel::PanelProject {
            name: "proj\x1b[1m".to_string(),
            favorite: false,
            available: true,
            open: None,
            repos: vec![panel::PanelRepo {
                name: "repo\x1b[32m".to_string(),
                branch: Some("ma\x1b[33min".to_string()),
                dirty: Some(1),
                exists: true,
            }],
        }],
        selected_name: Some("proj\x1b[1m".to_string()),
        selected: None,
        view: panel::PanelView::default(),
        files: panel::FileTree::default(),
        git: Default::default(),
        plugin_views: panel::PluginViewPanel::default(),
    };
    let frame = panel::render_panel_frame(&model, false, 100, &Default::default());
    for line in frame.text.lines() {
        assert!(
            !line.chars().any(|c| c.is_control()),
            "control character leaked into panel row: {line:?}"
        );
    }
    assert!(frame.text.contains("work]0;pwn"), "{:?}", frame.text);
    assert!(frame.text.contains("repo[32m"), "{:?}", frame.text);
}

#[test]
fn file_path_header_is_home_relative() {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let root = home
        .join("VScode")
        .join("rex-workspace")
        .join("rex-explorer");
    let model = PanelModel {
        sessions: None,
        projects: Vec::new(),
        selected_name: Some("demo".to_string()),
        selected: None,
        view: panel::PanelView::Files,
        files: panel::FileTree {
            root: Some(root),
            ..Default::default()
        },
        git: Default::default(),
        plugin_views: panel::PluginViewPanel::default(),
    };
    let frame = panel::render_panel_frame(&model, false, 56, &Default::default());
    assert_eq!(
        frame.text.lines().nth(2),
        Some("~/VScode/rex-workspace/rex-explorer")
    );

    // A longer home-relative path keeps its `~/` head and file name tail
    // behind a middle ellipsis instead of clipping the name off the right.
    let long = home.join("a".repeat(80)).join("src").join("lib.rs");
    let model = PanelModel {
        files: panel::FileTree {
            root: Some(long),
            ..Default::default()
        },
        ..model
    };
    let frame = panel::render_panel_frame(&model, false, 30, &Default::default());
    let header = frame.text.lines().nth(2).expect("the path header");
    assert!(header.starts_with("~/…"), "{header:?}");
    assert!(header.ends_with("src/lib.rs"), "{header:?}");
    assert!(
        rex_explorer_cli::render::visible_len(header) <= 30,
        "header must fit the pane: {header:?}"
    );
}

#[test]
fn the_toolbar_marks_which_view_is_current() {
    let dir = tree_root();
    let files = files_model(dir.path().to_path_buf(), &[], None);
    let frame = panel::render_panel_frame(&files, true, 56, &Default::default());
    // The file glyph is bold default fg (1;39) on the files view, terminal
    // dim default fg (2;39), and utility icons dim too; default fg works on
    // dark and light backgrounds. No reversed/filled box touches either view
    // icon's padding.
    let (colored_terminal, colored_files) = {
        let spans = |action| {
            frame
                .hits
                .iter()
                .find(|h| h.target == panel::PanelTarget::Toolbar { action })
                .and_then(|h| h.cols)
                .unwrap()
        };
        (
            spans(panel::ToolbarAction::ViewTerminal),
            spans(panel::ToolbarAction::ViewFiles),
        )
    };
    let first = frame.text.lines().next().unwrap();
    let selected = "\u{1b}[1;39m";
    let dim = "\u{1b}[2;39m";
    assert!(
        first.contains(&format!(" {selected}\u{f07b}\u{1b}[0m ")),
        "{first:?}"
    );
    assert!(
        first.contains(&format!(" {dim}\u{f120}\u{1b}[0m ")),
        "{first:?}"
    );
    for glyph in ["\u{f067}", "\u{f0c9}", "\u{f021}"] {
        assert!(
            first.contains(&format!(" {dim}{glyph}\u{1b}[0m ")),
            "utility icon {glyph:?} is dim white: {first:?}"
        );
    }
    assert!(!first.contains("\u{1b}[7;"), "no reversed box: {first:?}");
    // Slot spans stay (1,4) terminal and (5,8) files, colour or not.
    assert_eq!(colored_terminal, (1, 4));
    assert_eq!(colored_files, (5, 8));
}

#[test]
fn no_project_root_says_so_instead_of_an_empty_tree() {
    let model = PanelModel {
        sessions: None,
        projects: Vec::new(),
        selected_name: None,
        selected: None,
        view: panel::PanelView::Files,
        files: panel::FileTree::default(),
        git: Default::default(),
        plugin_views: panel::PluginViewPanel::default(),
    };
    let frame = panel::render_panel_frame(&model, false, 56, &Default::default());
    assert!(
        frame.text.contains("(no project selected)"),
        "{}",
        frame.text
    );
    assert!(
        !frame
            .hits
            .iter()
            .any(|h| matches!(h.target, panel::PanelTarget::File { .. }))
    );
}

#[test]
fn a_long_tree_row_is_cut_not_wrapped() {
    // A wrapped row would shift every row below it, so a click would land on
    // the wrong file: the row is cut to the pane instead.
    let dir = tempfile::tempdir().unwrap();
    let long = "a".repeat(80);
    std::fs::write(dir.path().join(format!("{long}.txt")), "x\n").unwrap();
    let model = files_model(dir.path().to_path_buf(), &[], None);
    let frame = panel::render_panel_frame(&model, false, 40, &Default::default());
    for line in frame.text.lines() {
        assert!(
            rex_explorer_cli::render::visible_len(line) <= 40,
            "row wider than the pane: {line:?}"
        );
    }
    assert!(frame.text.contains('…'), "{}", frame.text);
}

#[test]
fn files_view_clips_to_pane_height_with_fixed_toolbar_and_path_header() {
    let dir = tempfile::tempdir().unwrap();
    for index in 0..200 {
        std::fs::write(dir.path().join(format!("entry-{index:03}.txt")), "x\n").unwrap();
    }
    let model = files_model(dir.path().to_path_buf(), &[], None);
    let full = panel::render_panel_frame_with(
        &model,
        false,
        56,
        None,
        &Default::default(),
        &Default::default(),
        0,
    );
    let full_lines: Vec<&str> = full.text.lines().collect();
    assert!(full_lines.len() > 40, "fixture is taller than a tall pane");
    let path_header = full_lines[2];
    assert!(
        path_header.ends_with(dir.path().file_name().unwrap().to_str().unwrap()),
        "path header names the root: {path_header:?}"
    );

    for height in [6usize, 12, 40] {
        let top = panel::render_panel_frame_with(
            &model,
            false,
            56,
            Some(height),
            &Default::default(),
            &Default::default(),
            0,
        );
        let lines: Vec<&str> = top.text.lines().collect();
        assert!(
            lines.len() <= height,
            "frame must not exceed pane height {height}: {} lines",
            lines.len()
        );
        assert!(
            lines[0].starts_with(full_lines[0].trim_end()),
            "toolbar stays at line 0"
        );
        assert!(
            matches!(
                panel::hit_at(&top, 0, 1),
                Some(panel::PanelTarget::Toolbar { .. })
            ),
            "toolbar hit stays on line 0"
        );
        assert_eq!(lines[2], path_header, "path header stays fixed");
        assert!(top.max_scroll > 0, "tree taller than {height} rows scrolls");
        assert!(lines[0].contains('↓'), "overflow hint shows rows below");

        let bottom = panel::render_panel_frame_with(
            &model,
            false,
            56,
            Some(height),
            &Default::default(),
            &Default::default(),
            top.max_scroll,
        );
        let bottom_lines: Vec<&str> = bottom.text.lines().collect();
        assert!(bottom_lines.len() <= height);
        assert!(bottom_lines[0].starts_with(full_lines[0].trim_end()));
        assert!(bottom_lines[0].contains('↑'), "bottom hints rows above");
        assert_eq!(bottom_lines[2], path_header, "path header stays fixed");
        assert!(bottom.hits.iter().all(|hit| hit.row < height));

        let clamped = panel::render_panel_frame_with(
            &model,
            false,
            56,
            Some(height),
            &Default::default(),
            &Default::default(),
            999,
        );
        assert_eq!(clamped.text, bottom.text, "scroll offset clamps at the end");
    }

    // A shown file keeps its path header and back row fixed and scrolls its
    // body inside the pane.
    let body: String = (1..=30).map(|n| format!("line {n}\n")).collect();
    std::fs::write(dir.path().join("big.txt"), body).unwrap();
    let shown = panel::read_shown_file(dir.path(), "big.txt");
    let model = files_model(dir.path().to_path_buf(), &[], Some(shown));
    let height = 10;
    let top = panel::render_panel_frame_with(
        &model,
        false,
        56,
        Some(height),
        &Default::default(),
        &Default::default(),
        0,
    );
    assert!(top.max_scroll > 0, "long file body scrolls");
    let top_lines: Vec<&str> = top.text.lines().collect();
    assert_eq!(top_lines.len(), height);
    assert!(top_lines[2].ends_with("big.txt"), "{:?}", top_lines[2]);
    assert!(top_lines[3].contains("◂ back"), "{:?}", top_lines[3]);
    let top_back = top
        .hits
        .iter()
        .find(|hit| hit.target == panel::PanelTarget::FileBack)
        .expect("back row is clickable");
    assert_eq!(top_back.row, 3);

    let bottom = panel::render_panel_frame_with(
        &model,
        false,
        56,
        Some(height),
        &Default::default(),
        &Default::default(),
        top.max_scroll,
    );
    let bottom_lines: Vec<&str> = bottom.text.lines().collect();
    assert_eq!(bottom_lines.len(), height);
    assert!(bottom_lines[2].ends_with("big.txt"));
    assert!(bottom_lines[3].contains("◂ back"));
    assert_ne!(top_lines[4], bottom_lines[4], "file body scrolled");
    assert_eq!(
        bottom
            .hits
            .iter()
            .find(|hit| hit.target == panel::PanelTarget::FileBack)
            .map(|hit| hit.row),
        Some(3),
        "back row stays fixed while the body scrolls"
    );
    assert!(bottom.hits.iter().all(|hit| hit.row < height));
}

#[test]
fn files_tree_scroll_moves_rows_and_hits_together() {
    let dir = tempfile::tempdir().unwrap();
    for index in 0..30 {
        std::fs::write(dir.path().join(format!("file-{index:02}.txt")), "x\n").unwrap();
    }
    let model = files_model(dir.path().to_path_buf(), &[], None);
    let full = panel::render_panel_frame_with(
        &model,
        false,
        56,
        None,
        &Default::default(),
        &Default::default(),
        0,
    );
    let full_lines: Vec<&str> = full.text.lines().collect();
    let target = panel::PanelTarget::File {
        rel: "file-10.txt".to_string(),
        is_dir: false,
    };
    let full_hit = full
        .hits
        .iter()
        .find(|hit| hit.target == target)
        .expect("file-10.txt is clickable");
    assert_eq!(full_hit.row, 3 + 10, "toolbar, spacer, header, then rows");

    let height = 12;
    let top = panel::render_panel_frame_with(
        &model,
        false,
        56,
        Some(height),
        &Default::default(),
        &Default::default(),
        0,
    );
    assert!(top.max_scroll > 4, "tree scrolls further than 4 rows");
    let scrolled = panel::render_panel_frame_with(
        &model,
        false,
        56,
        Some(height),
        &Default::default(),
        &Default::default(),
        4,
    );
    let moved = scrolled
        .hits
        .iter()
        .find(|hit| hit.target == target)
        .expect("file-10.txt visible after scrolling 4 rows");
    assert_eq!(moved.row + 4, full_hit.row, "hit row follows scroll");
    assert_eq!(
        panel::hit_at(&scrolled, moved.row, 0),
        Some(&target),
        "hit maps to its scrolled row"
    );
    let scrolled_lines: Vec<&str> = scrolled.text.lines().collect();
    assert_eq!(
        scrolled_lines[moved.row], full_lines[full_hit.row],
        "rendered row and hit agree after scrolling"
    );
    assert_eq!(scrolled_lines.len(), height);
    assert!(scrolled_lines[0].starts_with(full_lines[0].trim_end()));

    let maxed = panel::render_panel_frame_with(
        &model,
        false,
        56,
        Some(height),
        &Default::default(),
        &Default::default(),
        top.max_scroll,
    );
    let clamped = panel::render_panel_frame_with(
        &model,
        false,
        56,
        Some(height),
        &Default::default(),
        &Default::default(),
        top.max_scroll + 100,
    );
    assert_eq!(clamped.text, maxed.text);
    assert_eq!(clamped.max_scroll, top.max_scroll);
}

#[test]
fn tree_rows_carry_filetype_icons_and_open_closed_folder_icons() {
    let dir = tree_root();
    let model = files_model(dir.path().to_path_buf(), &[], None);
    let frame = panel::render_panel_frame(&model, false, 56, &Default::default());
    let lines: Vec<&str> = frame.text.lines().collect();
    // Row 0 toolbar, row 1 spacer, row 2 FILES header, then src, alpha, zeta.
    assert!(lines[3].starts_with("  \u{e5ff} src"), "{:?}", lines[3]);
    assert!(
        lines[4].starts_with("  \u{e7a8} alpha.rs"),
        "a Rust file gets the Rust icon: {:?}",
        lines[4]
    );
    assert!(
        lines[5].starts_with("  \u{f15c} zeta.txt"),
        "a text file gets the text icon: {:?}",
        lines[5]
    );
    // The icon is decoration: the click targets are still the bare rels.
    assert!(frame.hits.iter().any(|h| {
        h.target
            == panel::PanelTarget::File {
                rel: "src".to_string(),
                is_dir: true,
            }
    }));
    assert!(frame.hits.iter().any(|h| {
        h.target
            == panel::PanelTarget::File {
                rel: "alpha.rs".to_string(),
                is_dir: false,
            }
    }));

    let expanded_model = files_model(dir.path().to_path_buf(), &["src"], None);
    let expanded = panel::render_panel_frame(&expanded_model, false, 56, &Default::default());
    let expanded_lines: Vec<&str> = expanded.text.lines().collect();
    assert!(
        expanded_lines[3].starts_with("  \u{e5fe} src"),
        "an open folder uses the open-folder glyph: {:?}",
        expanded_lines[3]
    );
    assert!(
        expanded_lines[4].starts_with("    \u{e7a8} lib.rs"),
        "the depth indent sits before the icon: {:?}",
        expanded_lines[4]
    );
}

#[test]
fn tree_icons_use_frex_truecolor_and_stay_plain_without_color() {
    let dir = tree_root();
    let model = files_model(dir.path().to_path_buf(), &[], None);
    let colored = panel::render_panel_frame(&model, true, 56, &Default::default());
    assert!(
        colored
            .text
            .contains("\u{1b}[38;2;200;122;78m\u{e7a8}\u{1b}[0m alpha.rs"),
        "{:?}",
        colored.text
    );
    assert!(
        colored
            .text
            .contains("\u{1b}[38;2;122;158;194m\u{e5ff}\u{1b}[0m \u{1b}[36msrc\u{1b}[0m"),
        "{:?}",
        colored.text
    );
    let plain = panel::render_panel_frame(&model, false, 56, &Default::default());
    assert!(!plain.text.contains("\u{1b}[38;2;"), "{:?}", plain.text);
}

#[cfg(unix)]
#[test]
fn symlinked_directories_are_dirs_and_markers_are_display_only() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("real")).unwrap();
    std::fs::write(root.join("real").join("inside.txt"), "x\n").unwrap();
    symlink("real", root.join("link_dir")).unwrap();
    symlink("missing-target", root.join("broken_link")).unwrap();
    std::fs::write(root.join("plain.txt"), "plain\n").unwrap();
    std::fs::write(root.join("run.sh"), "#!/bin/sh\n").unwrap();
    let mut perms = std::fs::metadata(root.join("run.sh"))
        .unwrap()
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(root.join("run.sh"), perms).unwrap();

    let expanded: std::collections::HashSet<String> =
        ["link_dir".to_string()].into_iter().collect();
    let tree = panel::build_file_tree(root.to_path_buf(), &expanded);
    let row = |rel: &str| {
        tree.rows
            .iter()
            .find(|r| r.rel == rel)
            .unwrap_or_else(|| panic!("missing row {rel}: {:?}", tree.rows))
    };
    assert!(row("link_dir").is_dir, "symlink to a dir is a dir");
    assert!(row("link_dir").is_symlink);
    assert!(row("link_dir").open);
    assert!(row("link_dir/inside.txt").rel == "link_dir/inside.txt");
    assert!(!row("broken_link").is_dir);
    assert!(row("broken_link").is_symlink);
    assert!(row("run.sh").executable);
    assert!(!row("plain.txt").executable);

    let model = PanelModel {
        sessions: None,
        projects: Vec::new(),
        selected_name: Some("demo".to_string()),
        selected: None,
        view: panel::PanelView::Files,
        files: tree,
        git: Default::default(),
        plugin_views: panel::PluginViewPanel::default(),
    };
    let frame = panel::render_panel_frame(&model, false, 56, &Default::default());
    assert!(frame.text.contains("\u{e5fe} link_dir@"), "{}", frame.text);
    assert!(frame.text.contains("broken_link@"), "{}", frame.text);
    assert!(frame.text.contains("run.sh*"), "{}", frame.text);
    assert!(
        frame.hits.iter().any(|h| {
            h.target
                == panel::PanelTarget::File {
                    rel: "link_dir".to_string(),
                    is_dir: true,
                }
        }),
        "the @ marker is not part of the click target: {:?}",
        frame.hits
    );
}

#[cfg(unix)]
#[test]
fn a_symlink_cycle_does_not_walk_forever() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("a")).unwrap();
    symlink("..", root.join("a").join("up")).unwrap();
    std::fs::write(root.join("a").join("file.txt"), "x\n").unwrap();
    let expanded: std::collections::HashSet<String> =
        ["a".to_string(), "a/up".to_string()].into_iter().collect();
    let tree = panel::build_file_tree(root.to_path_buf(), &expanded);
    assert!(tree.rows.iter().any(|r| r.rel == "a/up"));
    assert!(
        !tree.rows.iter().any(|r| r.rel.starts_with("a/up/")),
        "the link back to the root is not walked again: {:?}",
        tree.rows.iter().map(|r| &r.rel).collect::<Vec<_>>()
    );
}

#[test]
fn a_failed_refresh_keeps_the_last_good_tree_and_expanded_set() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("root");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(root.join("src").join("lib.rs"), "pub fn x() {}\n").unwrap();
    std::fs::write(root.join("alpha.rs"), "fn main() {}\n").unwrap();
    let expanded: std::collections::HashSet<String> = ["src".to_string()].into_iter().collect();
    let good = panel::build_file_tree(root.clone(), &expanded);
    assert!(good.error.is_none());
    assert!(good.rows.iter().any(|r| r.rel == "src/lib.rs"));

    // Make the next refresh fail the way a directory mid-replace does.
    std::fs::rename(&root, outer.path().join("gone")).unwrap();
    let failed = panel::refresh_file_tree(Some(&good), root.clone(), &expanded);
    assert!(
        failed
            .error
            .as_deref()
            .unwrap_or("")
            .contains("showing last tree"),
        "{:?}",
        failed.error
    );
    assert_eq!(failed.rows, good.rows, "last good rows are preserved");
    assert_eq!(failed.expanded, expanded, "expanded folders are preserved");

    let model = PanelModel {
        sessions: None,
        projects: Vec::new(),
        selected_name: Some("demo".to_string()),
        selected: None,
        view: panel::PanelView::Files,
        files: failed,
        git: Default::default(),
        plugin_views: panel::PluginViewPanel::default(),
    };
    let frame = panel::render_panel_frame(&model, false, 56, &Default::default());
    assert!(frame.text.contains("lib.rs"), "{}", frame.text);
    assert!(frame.text.contains("alpha.rs"), "{}", frame.text);
    assert!(
        frame.hits.iter().any(|h| {
            h.target
                == panel::PanelTarget::File {
                    rel: "src/lib.rs".to_string(),
                    is_dir: false,
                }
        }),
        "rows remain clickable after the failed refresh: {:?}",
        frame.hits
    );
}

#[test]
fn tree_hits_follow_rows_when_a_refresh_reorders_them() {
    let dir = tree_root();
    let expanded = ["src"];
    let first_model = files_model(dir.path().to_path_buf(), &expanded, None);
    let first = panel::render_panel_frame(&first_model, false, 56, &Default::default());
    let before = first
        .hits
        .iter()
        .find(|h| {
            h.target
                == panel::PanelTarget::File {
                    rel: "alpha.rs".to_string(),
                    is_dir: false,
                }
        })
        .expect("alpha.rs is clickable")
        .row;

    // A new file sorts before alpha.rs, shifting every later row down.
    std::fs::write(dir.path().join("aaa.txt"), "new\n").unwrap();
    let second_model = files_model(dir.path().to_path_buf(), &expanded, None);
    let second = panel::render_panel_frame(&second_model, false, 56, &Default::default());
    let after = second
        .hits
        .iter()
        .find(|h| {
            h.target
                == panel::PanelTarget::File {
                    rel: "alpha.rs".to_string(),
                    is_dir: false,
                }
        })
        .expect("alpha.rs is still clickable")
        .row;
    assert_eq!(after, before + 1, "alpha.rs shifted down one row");
    assert!(second.hits.iter().any(|h| {
        h.row == before
            && h.target
                == panel::PanelTarget::File {
                    rel: "aaa.txt".to_string(),
                    is_dir: false,
                }
    }));
    assert!(
        second.text.lines().nth(after).unwrap().contains("alpha.rs"),
        "the new hit row names the entry now drawn there"
    );
    assert!(
        second.hits.iter().any(|h| h.target
            == panel::PanelTarget::File {
                rel: "src/lib.rs".to_string(),
                is_dir: false,
            }),
        "the expanded folder survived the refresh"
    );
}

#[test]
fn nested_long_rows_with_icons_and_markers_stay_within_the_pane() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let deep = root.join("one").join("two").join("three");
    std::fs::create_dir_all(&deep).unwrap();
    let long = format!("{}.rs", "a".repeat(80));
    std::fs::write(deep.join(&long), "fn x() {}\n").unwrap();
    let expanded: std::collections::HashSet<String> = ["one", "one/two", "one/two/three"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut tree = panel::build_file_tree(root.to_path_buf(), &expanded);
    tree.shown = None;
    let model = PanelModel {
        sessions: None,
        projects: Vec::new(),
        selected_name: Some("demo".to_string()),
        selected: None,
        view: panel::PanelView::Files,
        files: tree,
        git: Default::default(),
        plugin_views: panel::PluginViewPanel::default(),
    };
    let frame = panel::render_panel_frame(&model, false, 36, &Default::default());
    for line in frame.text.lines() {
        assert!(
            rex_explorer_cli::render::visible_len(line) <= 36,
            "row wider than the pane: {line:?}"
        );
    }
    assert!(frame.text.contains('…'), "{}", frame.text);
}

#[test]
fn pane_ratio_is_read_from_the_layout_tree_for_the_pair() {
    let json = r#"{"windows":[
      {"window_id":"w1","layers":[{"layout":{"split":{"direction":"horizontal","ratio":0.72,
        "before":{"block_id":"b-viewer"},
        "after":{"layout":{"split":{"direction":"horizontal","ratio":0.5,
          "before":{"block_id":"b-other"},"after":{"block_id":"b-panel"}}}}}}}]}
    ]}"#;
    assert_eq!(
        panel::parse_pane_ratio(json, "b-viewer", "b-panel"),
        Some(0.72)
    );
    assert_eq!(
        panel::parse_pane_ratio(json, "b-other", "b-panel"),
        Some(0.5)
    );
    assert_eq!(
        panel::parse_pane_ratio(json, "b-viewer", "b-other"),
        Some(0.72)
    );
    assert_eq!(panel::parse_pane_ratio(json, "b-panel", "b-viewer"), None);
    assert_eq!(panel::parse_pane_ratio("not json", "a", "b"), None);
}

#[test]
fn window_siblings_find_the_focused_block_and_the_others() {
    let json = r#"{"windows":[
      {"window_id":"w0","focused_block_id":"b-x","layers":[{"blocks":[{"block_id":"b-x"}]}]},
      {"window_id":"w1","focused_block_id":"b-term","layers":[
        {"layout":{"split":{"direction":"horizontal","before":{"block_id":"b-term"},
         "after":{"layout":{"split":{"before":{"block_id":"b-panel"},"after":{"block_id":"b-other"}}}}}}}
      ]}
    ]}"#;
    let (focused, siblings) = panel::parse_window_siblings(json, "b-panel").unwrap();
    assert_eq!(focused.as_deref(), Some("b-term"));
    assert_eq!(siblings, vec!["b-term".to_string(), "b-other".to_string()]);
    assert!(panel::parse_window_siblings(json, "b-absent").is_none());
    assert!(panel::parse_window_siblings("not json", "b-panel").is_none());
}

#[test]
fn process_cwd_prefers_the_foreground_then_the_first_ancestor() {
    let foreground = r#"{"foreground":{"cwd":"/tmp/work"},"ancestors":[{"cwd":"/tmp/shell"}]}"#;
    assert_eq!(
        panel::parse_process_cwd(foreground),
        Some(std::path::PathBuf::from("/tmp/work"))
    );
    let ancestor =
        r#"{"foreground":{"cwd":""},"ancestors":[{"cwd":"/tmp/shell"},{"cwd":"/tmp/init"}]}"#;
    assert_eq!(
        panel::parse_process_cwd(ancestor),
        Some(std::path::PathBuf::from("/tmp/shell"))
    );
    assert!(panel::parse_process_cwd("{}").is_none());
    assert!(panel::parse_process_cwd("not json").is_none());

    let claude = r#"{"foreground":{"name":"claude","argv0":"claude"}}"#;
    assert_eq!(panel::parse_process_name(claude).as_deref(), Some("claude"));
    let argv0 = r#"{"foreground":{"name":"","argv0":"/usr/bin/codex"}}"#;
    assert_eq!(
        panel::parse_process_name(argv0).as_deref(),
        Some("/usr/bin/codex")
    );
    assert_eq!(panel::parse_process_name("{}"), None);
    assert_eq!(
        panel::window_logo_for_program("claude"),
        panel::WindowLogo::ClaudeCode
    );
    assert_eq!(
        panel::window_logo_for_program("/opt/homebrew/bin/claude"),
        panel::WindowLogo::ClaudeCode
    );
    assert_eq!(
        panel::window_logo_for_program("zsh"),
        panel::WindowLogo::Terminal
    );
    assert_eq!(
        panel::window_logo_for_program("omp"),
        panel::WindowLogo::Omp
    );
    for (name, expected) in [
        ("claude-code", panel::WindowLogo::ClaudeCode),
        ("omp", panel::WindowLogo::Omp),
        ("pi", panel::WindowLogo::Pi),
        ("codex", panel::WindowLogo::Codex),
        ("opencode", panel::WindowLogo::OpenCode),
        ("github-copilot", panel::WindowLogo::Copilot),
        ("gemini-cli", panel::WindowLogo::Gemini),
        ("cursor-agent", panel::WindowLogo::Cursor),
        ("amp", panel::WindowLogo::Amp),
        ("crush", panel::WindowLogo::Crush),
        ("goose", panel::WindowLogo::Goose),
        ("grok-build", panel::WindowLogo::Grok),
        ("kimi", panel::WindowLogo::Kimi),
        ("kiro-cli", panel::WindowLogo::Kiro),
        ("junie", panel::WindowLogo::Junie),
        ("devin", panel::WindowLogo::Devin),
        ("openclaw", panel::WindowLogo::OpenClaw),
        ("antigravity", panel::WindowLogo::Antigravity),
        ("prime-agent", panel::WindowLogo::PrimeAgent),
        ("droid", panel::WindowLogo::Droid),
        ("ibm-bob", panel::WindowLogo::IbmBob),
        ("mistral", panel::WindowLogo::Mistral),
    ] {
        assert_eq!(
            panel::window_logo_for_program(name),
            expected,
            "logo for {name}"
        );
    }
    let omp_status = r#"{"records":[{"state":"working","app":"omp","effective_app":"omp"}]}"#;
    assert_eq!(
        panel::parse_program_status_app(omp_status).as_deref(),
        Some("omp")
    );
    assert_eq!(
        panel::parse_program_status_app(r#"{"records":[{"app":"claude-code"}]}"#).as_deref(),
        Some("claude-code")
    );
    assert!(panel::parse_program_status_app(r#"{"records":[]}"#).is_none());
    assert_eq!(
        panel::parse_program_status_state(omp_status).as_deref(),
        Some("working")
    );
    assert_eq!(
        panel::parse_program_status_state(r#"{"records":[{"state":"idle","app":"codex"}]}"#)
            .as_deref(),
        Some("idle")
    );
    assert!(panel::parse_program_status_state(r#"{"records":[]}"#).is_none());
    let info = panel::parse_program_status(
        r#"{"records":[{"state":" idle ","app":"old","effective_app":"codex"}]}"#,
    )
    .unwrap();
    assert_eq!(info.app.as_deref(), Some("codex"));
    assert_eq!(info.state.as_deref(), Some("idle"));
}

#[test]
fn parse_terminal_title_keeps_the_programs_title_and_ignores_empty_ones() {
    assert_eq!(
        panel::parse_terminal_title(r#"{"title":"Claude Code","owner":{"pid":1,"name":"claude"}}"#)
            .as_deref(),
        Some("Claude Code")
    );
    assert_eq!(
        panel::parse_terminal_title(r#"{"title":"  π > rex-explorer  "}"#).as_deref(),
        Some("π > rex-explorer")
    );
    assert!(panel::parse_terminal_title(r#"{"title":""}"#).is_none());
    assert!(panel::parse_terminal_title(r#"{"title":"   "}"#).is_none());
    assert!(panel::parse_terminal_title("{}").is_none());
    assert!(panel::parse_terminal_title("not json").is_none());
}

#[test]
fn the_viewer_block_is_found_only_in_the_panels_own_window() {
    let json = r#"{"blocks":[
      {"block_id":"b-term","label":"shell","window_id":"w1","placement":"placed"},
      {"block_id":"b-panel","label":"rex-explorer panel","window_id":"w1","placement":"placed"},
      {"block_id":"b-other-viewer","label":"rex-explorer viewer","window_id":"w2","placement":"placed"},
      {"block_id":"b-viewer","label":"rex-explorer viewer","window_id":"w1","placement":"placed"}
    ]}"#;
    assert_eq!(
        panel::parse_viewer_block(json, "b-panel").as_deref(),
        Some("b-viewer")
    );
    assert!(panel::parse_viewer_block(json, "b-absent").is_none());
    assert!(
        panel::parse_viewer_block(
            r#"{"blocks":[{"block_id":"b-panel","label":"rex-explorer panel","window_id":"w1"}]}"#,
            "b-panel"
        )
        .is_none()
    );
    assert!(panel::parse_viewer_block("not json", "b-panel").is_none());
}

#[test]
fn run_json_yields_the_new_block_id() {
    assert_eq!(
        panel::parse_run_block(r#"{"block_ids":["block:abc","block:def"]}"#).as_deref(),
        Some("block:abc")
    );
    assert!(panel::parse_run_block(r#"{"block_ids":[]}"#).is_none());
    assert!(panel::parse_run_block("{}").is_none());
}

#[test]
fn a_detached_terminal_is_found_but_not_the_panel_or_viewer() {
    let json = r#"{"blocks":[
      {"block_id":"b-panel","label":"rex-explorer panel","creator_name":"com.superlogical.terminal","placement":"detached"},
      {"block_id":"b-viewer","label":"rex-explorer viewer","creator_name":"com.superlogical.terminal","placement":"detached"},
      {"block_id":"b-git","label":"rex-explorer git","creator_name":"com.superlogical.terminal","placement":"detached"},
      {"block_id":"b-term","label":"shell","creator_name":"com.superlogical.terminal","placement":"detached"},
      {"block_id":"b-placed","label":"shell","creator_name":"com.superlogical.terminal","placement":"placed"}
    ]}"#;
    assert_eq!(
        panel::parse_detached_terminal(json).as_deref(),
        Some("b-term")
    );
    assert!(panel::parse_detached_terminal(r#"{"blocks":[]}"#).is_none());
    assert!(panel::parse_detached_terminal("not json").is_none());
}

// -- Workspace Explorer Tab1 (spec v2.0) ----------------------------------

fn selected_with_repos(
    name: &str,
    path: &str,
    repos: Vec<(&str, Option<&str>, Option<u64>)>,
) -> StatusModel {
    StatusModel {
        name: name.to_string(),
        path: path.to_string(),
        session_label: None,
        repositories: repos
            .into_iter()
            .map(|(name, branch, dirty)| RepoLine {
                name: name.to_string(),
                branch: branch.map(str::to_string),
                dirty,
                ahead: None,
                behind: None,
                exists: true,
            })
            .collect(),
        sections: Vec::new(),
    }
}

#[test]
fn workspace_sessions_show_active_markers_and_pane_counts_in_color() {
    let mut model = clickable_model();
    model.sessions.as_mut().unwrap()[0].tabs[0].logo = panel::WindowLogo::ClaudeCode;
    model.sessions.as_mut().unwrap()[0].tabs[0].status = Some("working".to_string());
    model.sessions.as_mut().unwrap()[0].tabs[1].status = Some("idle".to_string());
    let frame = panel::render_panel_frame(&model, true, 56, &Default::default());
    let text = &frame.text;
    assert!(
        text.contains("\u{1b}[1malpha\u{1b}[0m"),
        "current session bold: {text:?}"
    );
    assert!(
        text.contains("\u{1b}[32m●\u{1b}[0m"),
        "active window green: {text:?}"
    );
    assert!(
        text.contains("\u{1b}[2m○\u{1b}[0m"),
        "inactive window dim: {text:?}"
    );
    assert!(
        text.contains("\u{1b}[38;2;217;119;87m\u{273b}\u{1b}[0m"),
        "Claude Code window gets its orange asterisk logo: {text:?}"
    );
    assert!(
        text.contains("\u{1b}[36m\u{f120}\u{1b}[0m"),
        "a terminal window keeps the fallback logo: {text:?}"
    );
    let plain = panel::render_panel_frame(&model, false, 56, &Default::default());
    assert!(
        plain.text.contains("  ├─ \u{273b}  one ●"),
        "Claude Code logo sits after the tee branch with the active dot after the title: {:?}",
        plain.text
    );
    assert!(
        plain.text.contains("  ╰─ \u{f120}  two ○"),
        "last tab hangs off an elbow: {:?}",
        plain.text
    );
    let mut with_omp = clickable_model();
    with_omp.sessions.as_mut().unwrap()[0].tabs[1].logo = panel::WindowLogo::Omp;
    let omp_frame = panel::render_panel_frame(&with_omp, true, 56, &Default::default());
    assert!(
        omp_frame
            .text
            .contains("\u{1b}[38;2;195;108;245m\u{3c0}\u{1b}[0m"),
        "omp window gets its purple pi logo: {:?}",
        omp_frame.text
    );
    assert!(
        text.contains("working"),
        "built-in active program state shown: {text:?}"
    );
    assert!(
        text.contains("idle"),
        "built-in inactive program state shown: {text:?}"
    );
    assert!(
        !text.contains("panes") && !text.contains("1 pane"),
        "the constant pane count is gone: {text:?}"
    );
}

#[test]
fn kitty_logos_draw_real_placeholders_without_shifting_columns() {
    use std::collections::{HashMap, HashSet};
    let mut model = clickable_model();
    model.sessions.as_mut().unwrap()[0].tabs[0].logo = panel::WindowLogo::ClaudeCode;
    model.sessions.as_mut().unwrap()[0].tabs[1].logo = panel::WindowLogo::Codex;
    let frame = panel::render_panel_frame_with_logos(
        &model,
        true,
        56,
        None,
        &HashSet::new(),
        &HashMap::new(),
        0,
        true,
        &rex_explorer_cli::history::HistoryFeed::default(),
        rex_explorer_cli::git_palette::Palette::from_enabled(true),
    );
    assert!(frame.text.contains("\u{10EEEE}"), "{:?}", frame.text);
    assert!(
        frame.text.matches('\u{10EEEE}').count() >= 4,
        "{:?}",
        frame.text
    );
    assert!(
        !frame.text.contains('\u{273b}'),
        "Claude text glyph must not be drawn when the image is available: {:?}",
        frame.text
    );
    let one = frame
        .text
        .lines()
        .find(|line| line.contains("one"))
        .unwrap();
    let two = frame
        .text
        .lines()
        .find(|line| line.contains("two"))
        .unwrap();
    assert_eq!(one.matches('\u{10EEEE}').count(), 2, "{one:?}");
    assert_eq!(two.matches('\u{10EEEE}').count(), 2, "{two:?}");
    assert!(
        one.contains("\x1b[38;2;82;80;1m"),
        "Claude image id in placeholder fg: {one:?}"
    );
    assert!(
        two.contains("\x1b[38;2;82;80;4m"),
        "Codex image id in placeholder fg: {two:?}"
    );
    for line in frame.text.lines() {
        assert!(
            rex_explorer_cli::render::visible_len(line) <= 56,
            "kitty row overflowed 56 columns: {:?}",
            line
        );
    }
    let fallback = panel::render_panel_frame(&model, true, 56, &HashSet::new());
    assert!(fallback.text.contains('\u{273b}'));
    assert!(!fallback.text.contains('\u{10EEEE}'));
}

#[test]
fn kitty_toolbar_draws_six_icons_without_moving_spans() {
    use rex_explorer_cli::kitty;
    use std::collections::{HashMap, HashSet};
    let model = fixture_model();
    let plain = panel::render_panel_frame(&model, true, 56, &HashSet::new());
    let kitty_frame = panel::render_panel_frame_with_logos(
        &model,
        true,
        56,
        None,
        &HashSet::new(),
        &HashMap::new(),
        0,
        true,
        &rex_explorer_cli::history::HistoryFeed::default(),
        rex_explorer_cli::git_palette::Palette::from_enabled(true),
    );
    let first = kitty_frame.text.lines().next().unwrap();
    assert_eq!(
        first.matches(kitty::PLACEHOLDER).count(),
        12,
        "six 2-cell placeholders: {first:?}"
    );
    assert!(
        !first.contains('\u{f120}'),
        "toolbar glyph replaced: {first:?}"
    );
    assert!(
        first.contains(&kitty::toolbar_placeholder(0, true)),
        "{first:?}"
    );
    assert!(
        first.contains(&kitty::toolbar_placeholder(1, false)),
        "{first:?}"
    );
    assert!(
        first.contains(&kitty::toolbar_placeholder(2, false)),
        "{first:?}"
    );
    for action in [
        panel::ToolbarAction::ViewTerminal,
        panel::ToolbarAction::ViewFiles,
        panel::ToolbarAction::ViewGit,
        panel::ToolbarAction::NewSession,
        panel::ToolbarAction::TogglePanel,
        panel::ToolbarAction::Refresh,
    ] {
        assert_eq!(
            toolbar_span(&kitty_frame, action),
            toolbar_span(&plain, action),
            "{action:?} span must match the glyph fallback"
        );
    }
}

#[test]
fn visible_len_ignores_kitty_escapes_and_combining_marks() {
    use rex_explorer_cli::render::visible_len;
    let placeholder =
        rex_explorer_cli::kitty::placeholder(panel::WindowLogo::ClaudeCode.kitty_id().unwrap());
    assert_eq!(visible_len(&format!("{placeholder} ● x")), 6);
    assert_eq!(visible_len("\x1b_Ga=t,f=100;abc\x1b\\xx"), 2);
    assert_eq!(visible_len("\x1b]0;title\x07ok"), 2);
}

#[test]
fn every_logo_has_a_png_and_unique_kitty_id() {
    use rex_explorer_cli::kitty;
    let mut ids = std::collections::HashSet::new();
    for logo in panel::WindowLogo::ALL {
        let id = logo.kitty_id().expect("image id");
        assert!(id > 0 && id <= 0xFF_FF_FF);
        assert!(ids.insert(id), "duplicate kitty id for {logo:?}");
        let png = logo.png().expect("png");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"), "{logo:?}");
    }
    assert!(panel::WindowLogo::Terminal.kitty_id().is_none());
    assert!(
        kitty::upload_commands(rex_explorer_cli::appearance::Theme::DARK)
            .contains("a=p,U=1,q=2,i=")
    );
}

#[test]
fn workspace_projects_expand_collapse_and_repo_rows() {
    let mut model = fixture_model();
    model.selected_name = Some("sandx".to_string());
    model.selected = Some(selected_with_repos(
        "sandx",
        "~/rex-demo/sandx",
        vec![
            ("control-api", Some("main"), Some(2)),
            ("node-agent", None, None),
        ],
    ));
    // node-agent exists but has no available Git metadata: branch and dirty
    // must be omitted rather than invented.
    model.projects[0].repos[1].exists = true;

    let frame = panel::render_panel_frame(&model, false, 56, &std::collections::HashSet::new());
    let text = &frame.text;
    // Selected project opens its repositories by default.
    assert!(text.contains("control-api"), "{text}");
    assert!(text.contains("main"), "{text}");
    assert!(text.contains("node-agent"), "{text}");
    assert!(!text.contains("(not a git repository)"), "{text}");
    assert!(!text.contains("(detached)"), "{text}");
    assert!(!text.contains("(missing)"), "{text}");
    assert!(!text.contains("0 modified"), "{text}");

    let lines: Vec<&str> = text.lines().collect();
    let project_row = lines
        .iter()
        .position(|l| l.contains("sandx") && l.contains('\u{e5fe}'))
        .expect("selected project row");
    let project_line = lines[project_row];
    assert!(
        project_line.contains("2 modified"),
        "aggregate modified: {project_line:?}"
    );
    assert!(
        panel::hit_at(&frame, project_row, 2).is_some_and(
            |t| matches!(t, panel::PanelTarget::ToggleProject { name } if name == "sandx")
        ),
        "disclosure marker toggles the project"
    );
    assert!(
        panel::hit_at(&frame, project_row, 4).is_some_and(
            |t| matches!(t, panel::PanelTarget::SelectProject { name } if name == "sandx")
        ),
        "project row selects the project"
    );

    let repo_row = lines
        .iter()
        .position(|l| l.contains("control-api"))
        .expect("repository row");
    assert!(
        lines[repo_row].starts_with("    \u{e702} control-api"),
        "repository row is indented under its project: {:?}",
        lines[repo_row]
    );
    assert!(
        panel::hit_at(&frame, repo_row, 0).is_some_and(|t| matches!(
            t,
            panel::PanelTarget::OpenRepo { project, repo }
                if project == "sandx" && repo == "control-api"
        )),
        "repository click opens its tab in the parent project's session"
    );

    // At the live 38-column sidebar width (37-column rule) the selected
    // project's repository still fits name + branch + modified.
    let narrow = panel::render_panel_frame_with(
        &model,
        false,
        37,
        None,
        &Default::default(),
        &Default::default(),
        0,
    );
    assert!(
        narrow.text.contains("control-api main"),
        "branch stays visible at sidebar width: {:?}",
        narrow.text
    );
    assert!(narrow.text.contains("2 modified"), "{:?}", narrow.text);

    // Collapsed project hides its repository rows and uses the closed icon.
    let mut open = std::collections::HashMap::new();
    open.insert("sandx".to_string(), false);
    let collapsed =
        panel::render_panel_frame_with(&model, false, 56, None, &Default::default(), &open, 0);
    assert!(
        !collapsed.text.contains("control-api"),
        "{}",
        collapsed.text
    );
    assert!(
        collapsed.text.contains('\u{e5ff}'),
        "closed folder icon: {}",
        collapsed.text
    );
    assert!(
        panel::hit_at(&collapsed, project_row, 2)
            .is_some_and(|t| matches!(t, panel::PanelTarget::ToggleProject { .. })),
        "collapsed project still has its toggle target"
    );
}

#[test]
fn tab1_has_no_redundant_selected_project_context() {
    let mut model = fixture_model();
    model.projects.clear();
    model.selected = Some(selected_with_repos(
        "repo-b",
        "~/rex-demo/repo-b",
        vec![
            ("secret-repo", Some("hidden-branch"), Some(2)),
            ("other-repo", Some("main"), Some(3)),
            ("unknown-repo", None, None),
        ],
    ));
    let frame = panel::render_panel(&model, false, 56);
    for gone in [
        "Selected",
        "WORKSPACE STATUS",
        "Repositories",
        "Modified",
        "~/rex-demo/repo-b",
    ] {
        assert!(
            !frame.contains(gone),
            "bottom context gone ({gone}): {frame}"
        );
    }
    assert!(frame.ends_with("↑↓ Enter · 1-9 · n new · t/f · r · s help"));
}

fn scrollable_workspace_model() -> PanelModel {
    let mut model = fixture_model();
    model.selected_name = Some("sandx".to_string());
    model.selected = Some(selected_with_repos(
        "sandx",
        "~/rex-demo/sandx",
        vec![
            ("control-api", Some("main"), Some(2)),
            ("node-agent", Some("main"), None),
        ],
    ));
    model.sessions = Some(vec![
        panel::PanelSession {
            label: "alpha".to_string(),
            session_id: "session:a".to_string(),
            current: true,
            tabs: vec![
                panel::PanelTab {
                    label: "Window a1".to_string(),
                    title: None,
                    window_id: "window:a1".to_string(),
                    active: true,
                    status: None,
                    logo: panel::WindowLogo::Terminal,
                    first_seen: None,
                    blocks: Vec::new(),
                },
                panel::PanelTab {
                    label: "Window a2".to_string(),
                    title: None,
                    window_id: "window:a2".to_string(),
                    active: false,
                    status: None,
                    logo: panel::WindowLogo::Terminal,
                    first_seen: None,
                    blocks: Vec::new(),
                },
            ],
        },
        panel::PanelSession {
            label: "beta".to_string(),
            session_id: "session:b".to_string(),
            current: false,
            tabs: Vec::new(),
        },
    ]);
    model
}

#[test]
fn workspace_context_is_anchored_at_the_bottom_while_middle_scrolls() {
    let model = scrollable_workspace_model();
    let height = 14;
    let full = panel::render_panel_frame_with(
        &model,
        false,
        56,
        None,
        &Default::default(),
        &Default::default(),
        0,
    );
    let full_lines: Vec<&str> = full.text.lines().collect();
    let context_len = 1;
    let context: Vec<&str> = full_lines[full_lines.len() - context_len..].to_vec();

    let top = panel::render_panel_frame_with(
        &model,
        false,
        56,
        Some(height),
        &Default::default(),
        &Default::default(),
        0,
    );
    assert_eq!(
        top.text.lines().count(),
        height,
        "pane height is respected exactly"
    );
    assert!(
        top.max_scroll > 0,
        "the workspace content is taller than the viewport"
    );
    let top_lines: Vec<&str> = top.text.lines().collect();
    assert_eq!(&top_lines[height - context_len..], context.as_slice());
    assert_eq!(top_lines[1], full_lines[1], "spacer row stays fixed");
    assert!(
        top_lines[0].starts_with(full_lines[0].trim_end()),
        "toolbar icons stay fixed"
    );
    assert!(top_lines[0].contains('↓'), "overflow hint shows rows below");
    assert!(matches!(
        panel::hit_at(&top, 0, 1),
        Some(panel::PanelTarget::Toolbar { .. })
    ));
    // The top visible content line is the first scrollable line.
    assert_eq!(top_lines[2], full_lines[2]);

    let scrolled = panel::render_panel_frame_with(
        &model,
        false,
        56,
        Some(height),
        &Default::default(),
        &Default::default(),
        3,
    );
    let scrolled_lines: Vec<&str> = scrolled.text.lines().collect();
    assert_eq!(scrolled_lines.len(), height);
    assert_eq!(&scrolled_lines[height - context_len..], context.as_slice());
    assert_eq!(
        scrolled_lines[2], full_lines[5],
        "scroll moved content up 3 rows"
    );
    assert_eq!(scrolled.max_scroll, top.max_scroll);
    // A row hit moves with its content row.
    let content_hit = full
        .hits
        .iter()
        .find(|h| h.row >= 5 && h.row + 5 < height)
        .expect("a hit in the scrolled viewport");
    assert!(
        scrolled
            .hits
            .iter()
            .any(|h| h.row == content_hit.row - 3 && h.target == content_hit.target),
        "hit row follows the scrolled content"
    );
    // No hit is ever anchored over the fixed footer.
    assert!(scrolled.hits.iter().all(|h| h.row < height - context_len));

    let clamped = panel::render_panel_frame_with(
        &model,
        false,
        56,
        Some(height),
        &Default::default(),
        &Default::default(),
        999,
    );
    let maxed = panel::render_panel_frame_with(
        &model,
        false,
        56,
        Some(height),
        &Default::default(),
        &Default::default(),
        top.max_scroll,
    );
    assert_eq!(clamped.text, maxed.text);
    assert_eq!(clamped.text.lines().count(), height);
}

#[test]
fn workspace_scroll_overflow_hint_reports_above_and_below_without_moving_hits() {
    let model = scrollable_workspace_model();
    let height = 14;
    let top = panel::render_panel_frame_with(
        &model,
        false,
        56,
        Some(height),
        &Default::default(),
        &Default::default(),
        0,
    );
    let top_lines: Vec<&str> = top.text.lines().collect();
    assert!(top_lines[0].contains('↓'), "top shows hidden rows below");
    assert!(!top_lines[0].contains('↑'), "top has nothing above");
    assert!(matches!(
        panel::hit_at(&top, 0, 1),
        Some(panel::PanelTarget::Toolbar { .. })
    ));

    let bottom = panel::render_panel_frame_with(
        &model,
        false,
        56,
        Some(height),
        &Default::default(),
        &Default::default(),
        top.max_scroll,
    );
    let bottom_lines: Vec<&str> = bottom.text.lines().collect();
    assert!(
        bottom_lines[0].contains('↑'),
        "bottom shows hidden rows above"
    );
    assert!(!bottom_lines[0].contains('↓'), "bottom has nothing below");
    assert!(matches!(
        panel::hit_at(&bottom, 0, 1),
        Some(panel::PanelTarget::Toolbar { .. })
    ));

    let full = panel::render_panel_frame_with(
        &model,
        false,
        56,
        None,
        &Default::default(),
        &Default::default(),
        0,
    );
    assert!(!full.text.lines().next().unwrap().contains('↑'));
    assert!(!full.text.lines().next().unwrap().contains('↓'));

    let narrow = panel::render_panel_frame_with(
        &model,
        false,
        panel::MIN_COLUMNS,
        Some(height),
        &Default::default(),
        &Default::default(),
        0,
    );
    let narrow_toolbar = narrow.text.lines().next().unwrap();
    assert!(
        !narrow_toolbar.contains('↓'),
        "hint omitted when toolbar has no room"
    );
    assert!(rex_explorer_cli::render::visible_len(narrow_toolbar) <= panel::MIN_COLUMNS);
}

#[test]
fn workspace_rows_truncate_to_the_pane_width_without_overflow() {
    let mut model = scrollable_workspace_model();
    model.projects[0].name = "a-very-long-project-name-that-must-truncate".to_string();
    model.projects[0].repos[0].name = "a-very-long-repository-name-that-must-truncate".to_string();
    model.projects[0].repos[0].branch = Some("feature/an-extremely-long-branch-name".to_string());
    model.selected = Some(selected_with_repos(
        "a-very-long-project-name-that-must-truncate",
        "~/a-very-long-workspace-directory/path/that/must/truncate/gracefully",
        vec![("a-very-long-repository-name", Some("main"), Some(12))],
    ));
    for width in [24usize, 30, 56] {
        let frame = panel::render_panel_frame_with(
            &model,
            true,
            width,
            Some(18),
            &Default::default(),
            &Default::default(),
            0,
        );
        for line in frame.text.lines() {
            let visible = rex_explorer_cli::render::visible_len(line);
            assert!(
                visible <= width,
                "line {visible} cols > pane {width}: {line:?}"
            );
        }
        assert!(frame.text.contains('…'), "long content is ellipsized");
    }
}

#[test]
fn workspace_empty_states_keep_project_selectable_and_new_session_clickable() {
    let model = PanelModel {
        sessions: Some(Vec::new()),
        projects: vec![PanelProject {
            name: "solo".to_string(),
            favorite: false,
            available: true,
            open: None,
            repos: Vec::new(),
        }],
        selected_name: None,
        selected: None,
        view: panel::PanelView::default(),
        files: panel::FileTree::default(),
        git: Default::default(),
        plugin_views: panel::PluginViewPanel::default(),
    };
    let frame = panel::render_panel_frame(&model, false, 56, &Default::default());
    let lines: Vec<&str> = frame.text.lines().collect();
    assert!(
        frame.text.contains("No active sessions"),
        "{:?}",
        frame.text
    );
    let new_session_row = lines
        .iter()
        .position(|l| l.trim() == "+ New session")
        .expect("new-session action in empty sessions");
    assert!(
        panel::hit_at(&frame, new_session_row, 0).is_some_and(|t| matches!(
            t,
            panel::PanelTarget::Toolbar {
                action: panel::ToolbarAction::NewSession
            }
        )),
        "empty-state new-session row is clickable"
    );
    let project_row = lines
        .iter()
        .position(|l| l.contains("solo"))
        .expect("empty project row");
    assert!(
        lines[project_row].contains('·'),
        "empty project marker: {:?}",
        lines[project_row]
    );
    assert!(
        panel::hit_at(&frame, project_row, 0).is_some_and(
            |t| matches!(t, panel::PanelTarget::SelectProject { name } if name == "solo")
        ),
        "an empty project remains selectable"
    );
    assert!(
        frame
            .hits
            .iter()
            .all(|h| !matches!(h.target, panel::PanelTarget::ToggleProject { .. })),
        "an empty project has no disclosure target"
    );
}

#[test]
fn workspace_tab1_ignores_file_tree_and_tab2_keeps_it_exclusive() {
    let mut model = fixture_model();
    model.files = panel::FileTree {
        root: Some("/tmp/rex-boundary".into()),
        rows: vec![panel::FileRow {
            rel: "hidden-file.txt".to_string(),
            path: "/tmp/rex-boundary/hidden-file.txt".into(),
            is_dir: false,
            depth: 0,
            open: false,
            is_symlink: false,
            executable: false,
            size: None,
            dir_size: None,
            ignored: false,
        }],
        expanded: std::collections::HashSet::new(),
        shown: None,
        error: None,
        ..Default::default()
    };
    let tab1 = panel::render_panel(&model, false, 56);
    assert!(
        !tab1.contains("hidden-file.txt"),
        "Tab1 must not show files: {tab1}"
    );
    assert!(tab1.contains("PROJECTS"), "{tab1}");

    model.view = panel::PanelView::Files;
    let tab2 = panel::render_panel(&model, false, 56);
    assert!(
        tab2.contains("hidden-file.txt"),
        "Tab2 shows the file tree: {tab2}"
    );
    assert!(!tab2.contains("SESSIONS"), "Tab2 has no sessions: {tab2}");
    assert!(!tab2.contains("PROJECTS"), "Tab2 has no projects: {tab2}");
}

#[test]
fn spaces_keep_order_mark_current_and_agents_group_by_urgency() {
    let model = sessions_model(Some(vec![
        panel::PanelSession {
            label: "idle-one".to_string(),
            session_id: "session:i".to_string(),
            current: false,
            tabs: Vec::new(),
        },
        panel::PanelSession {
            label: "failed-one".to_string(),
            session_id: "session:f".to_string(),
            current: true,
            tabs: vec![panel::PanelTab {
                label: "Window f".to_string(),
                title: None,
                window_id: "window:f".to_string(),
                active: true,
                status: Some("error".to_string()),
                logo: panel::WindowLogo::Terminal,
                first_seen: None,
                blocks: Vec::new(),
            }],
        },
        panel::PanelSession {
            label: "blocked-one".to_string(),
            session_id: "session:b".to_string(),
            current: false,
            tabs: vec![panel::PanelTab {
                label: "Window b".to_string(),
                title: None,
                window_id: "window:b".to_string(),
                active: true,
                status: Some("blocked".to_string()),
                logo: panel::WindowLogo::Terminal,
                first_seen: None,
                blocks: Vec::new(),
            }],
        },
    ]));
    let text = panel::render_panel(&model, false, 56);
    let spaces_at = text.find("SPACES").expect("spaces heading");
    let agents_at = text.find("AGENTS").expect("agents heading");
    assert!(spaces_at < agents_at, "{text:?}");
    let spaces = &text[spaces_at..agents_at];
    let idle = spaces.find("idle-one").unwrap();
    let failed = spaces.find("failed-one").unwrap();
    let blocked = spaces.find("blocked-one").unwrap();
    assert!(
        idle < failed && failed < blocked,
        "spaces keep Rex order: {spaces:?}"
    );
    assert!(spaces.contains("←"), "{spaces:?}");
    assert!(
        !spaces
            .lines()
            .any(|line| line.contains("idle-one") && line.contains("←")),
        "only the current session carries the arrow"
    );
    assert!(
        !spaces.contains("NEEDS YOU"),
        "urgency belongs to AGENTS: {spaces:?}"
    );

    let agents = &text[agents_at..];
    let needs = agents.find("NEEDS YOU").expect("needs-you heading");
    let blocked_agent = agents.find("Window b").expect("blocked agent");
    let failed_heading = agents.find("FAILED").expect("failed heading");
    let failed_agent = agents.find("Window f").expect("failed agent");
    assert!(
        needs < blocked_agent && blocked_agent < failed_heading,
        "{agents:?}"
    );
    assert!(failed_heading < failed_agent, "{agents:?}");

    let narrow = panel::render_panel(&model, false, 24);
    assert!(!narrow.contains("NEEDS YOU"), "{narrow:?}");
    assert!(!narrow.contains("FAILED"), "{narrow:?}");
    assert!(
        narrow.contains("←"),
        "arrow stays visible in narrow panes: {narrow:?}"
    );
    let narrow_agents_at = narrow.find("AGENTS").expect("agents heading");
    let narrow_agents = &narrow[narrow_agents_at..];
    let narrow_blocked = narrow_agents.find("Window b").expect("blocked agent");
    let narrow_failed = narrow_agents.find("Window f").expect("failed agent");
    assert!(
        narrow_blocked < narrow_failed,
        "order survives narrow panes"
    );
}

#[test]
fn tab_rows_show_agent_label_and_approximate_age_when_they_fit() {
    let now = panel::unix_now_secs();
    let model = sessions_model(Some(vec![panel::PanelSession {
        label: "alpha".to_string(),
        session_id: "session:a".to_string(),
        current: true,
        tabs: vec![
            panel::PanelTab {
                label: "Window 1".to_string(),
                title: Some("fix parser".to_string()),
                window_id: "window:1".to_string(),
                active: true,
                status: Some("working".to_string()),
                logo: panel::WindowLogo::Codex,
                first_seen: Some(now.saturating_sub(120)),
                blocks: Vec::new(),
            },
            panel::PanelTab {
                label: "Window 2".to_string(),
                title: Some("Claude Code session".to_string()),
                window_id: "window:2".to_string(),
                active: false,
                status: Some("idle".to_string()),
                logo: panel::WindowLogo::ClaudeCode,
                first_seen: Some(now.saturating_sub(3_600)),
                blocks: Vec::new(),
            },
        ],
    }]));
    let wide = panel::render_panel(&model, false, 76);
    let wide_agents = &wide[wide.find("AGENTS").expect("agents")..];
    let codex_row = wide_agents
        .lines()
        .find(|line| line.contains("fix parser"))
        .expect("codex row");
    assert!(codex_row.contains("Codex"), "{codex_row:?}");
    assert!(codex_row.contains("2m"), "{codex_row:?}");
    assert!(codex_row.contains("● working"), "{codex_row:?}");
    let claude_row = wide_agents
        .lines()
        .find(|line| line.contains("Claude Code session"))
        .expect("claude row");
    assert_eq!(
        claude_row.matches("Claude Code").count(),
        1,
        "agent label is suppressed when the title already names it: {claude_row:?}"
    );
    assert!(claude_row.contains("1h"), "{claude_row:?}");
    assert!(claude_row.contains("○ idle"), "{claude_row:?}");

    let narrow = panel::render_panel(&model, false, 28);
    let narrow_agents = &narrow[narrow.find("AGENTS").expect("agents")..];
    let narrow_codex = narrow_agents
        .lines()
        .find(|line| line.contains("fix parser") || line.contains("fix pa"))
        .expect("codex row");
    assert!(!narrow_codex.contains("Codex"), "{narrow_codex:?}");
    assert!(narrow_codex.contains("working"), "{narrow_codex:?}");

    let medium = panel::render_panel(&model, false, 34);
    let medium_agents = &medium[medium.find("AGENTS").expect("agents")..];
    let medium_codex = medium_agents
        .lines()
        .find(|line| line.contains("fix parser") || line.contains("fix pa"))
        .expect("codex row");
    assert!(medium_codex.contains("2m"), "{medium_codex:?}");
    assert!(!medium_codex.contains("Codex"), "{medium_codex:?}");
}

#[test]
fn tab1_footer_shortens_with_width() {
    let model = fixture_model();
    let wide = panel::render_panel(&model, false, 56);
    assert!(wide.ends_with("↑↓ Enter · 1-9 · n new · t/f · r · s help"));
    let medium = panel::render_panel(&model, false, 26);
    assert!(medium.ends_with("↑↓ Enter · s help"), "{medium:?}");
    let narrow = panel::render_panel(&model, false, 12);
    assert!(narrow.ends_with("s help"), "{narrow:?}");
    let tiny = panel::render_panel(&model, false, 4);
    assert!(tiny.ends_with("s h…"), "{tiny:?}");
}

#[test]
fn history_section_lists_recent_transcripts_below_sessions() {
    use std::collections::{HashMap, HashSet};
    let now = panel::unix_now_secs();
    let history = vec![
        rex_explorer_cli::history::HistorySession {
            id: "a".to_string(),
            agent: "claude".to_string(),
            cwd: Some("/work/a".to_string()),
            title: "Fix parser bug".to_string(),
            last_active: now.saturating_sub(120),
            tokens: 0,
            cost: None,
            model: None,
        },
        rex_explorer_cli::history::HistorySession {
            id: "b".to_string(),
            agent: "codex".to_string(),
            cwd: Some("/work/b".to_string()),
            title: "Write release notes".to_string(),
            last_active: now.saturating_sub(3_600),
            tokens: 0,
            cost: None,
            model: None,
        },
    ];
    let frame = panel::render_panel_frame_with_logos(
        &clickable_model(),
        false,
        56,
        None,
        &HashSet::new(),
        &HashMap::new(),
        0,
        false,
        &rex_explorer_cli::history::HistoryFeed {
            rows: history.clone(),
            today: Default::default(),
        },
        rex_explorer_cli::git_palette::Palette::from_enabled(false),
    );
    let spaces_at = frame.text.find("SPACES").unwrap();
    let agents_at = frame.text.find("AGENTS").unwrap();
    let history_at = frame.text.find("HISTORY").unwrap();
    let projects_at = frame.text.find("PROJECTS").unwrap();
    assert!(spaces_at < agents_at && agents_at < history_at && history_at < projects_at);
    assert!(frame.text.contains("Fix parser bug"), "{:?}", frame.text);
    assert!(frame.text.contains("Claude Code 2m"), "{:?}", frame.text);
    assert!(frame.text.contains("Codex 1h"), "{:?}", frame.text);
    let first_history_row = frame
        .text
        .lines()
        .position(|line| line.contains("Fix parser bug"))
        .expect("first history row");
    assert!(
        frame.hits.iter().any(|hit| {
            hit.row == first_history_row
                && matches!(
                    &hit.target,
                    panel::PanelTarget::OpenHistory { agent, id, cwd }
                        if agent == "claude"
                            && id == "a"
                            && cwd.as_deref() == Some("/work/a")
                )
        }),
        "history row carries its transcript resume target"
    );
    let second_history_row = frame
        .text
        .lines()
        .position(|line| line.contains("Write release notes"))
        .expect("second history row");
    let kitty = panel::render_panel_frame_with_logos(
        &clickable_model(),
        true,
        56,
        None,
        &HashSet::new(),
        &HashMap::new(),
        0,
        true,
        &rex_explorer_cli::history::HistoryFeed {
            rows: history,
            today: Default::default(),
        },
        rex_explorer_cli::git_palette::Palette::from_enabled(true),
    );
    let claude_row = kitty
        .text
        .lines()
        .find(|line| line.contains("Fix parser bug"))
        .expect("kitty claude history row");
    let codex_row = kitty
        .text
        .lines()
        .find(|line| line.contains("Write release notes"))
        .expect("kitty codex history row");
    assert!(
        claude_row.contains('\u{10EEEE}') && claude_row.contains("38;2;82;80;1"),
        "history uses the same Claude image as agents: {claude_row:?}"
    );
    assert!(
        codex_row.contains('\u{10EEEE}') && codex_row.contains("38;2;82;80;4"),
        "history uses the same Codex image as agents: {codex_row:?}"
    );
    assert!(matches!(
        panel::hit_at(&frame, second_history_row, 6),
        Some(panel::PanelTarget::OpenHistory { agent, id, .. })
            if agent == "codex" && id == "b"
    ));
}

fn agent_block(
    block_id: &str,
    label: &str,
    title: Option<&str>,
    status: Option<&str>,
    logo: panel::WindowLogo,
    parent: Option<&str>,
) -> panel::PanelBlock {
    panel::PanelBlock {
        block_id: block_id.to_string(),
        label: label.to_string(),
        title: title.map(str::to_string),
        status: status.map(str::to_string),
        logo,
        first_seen: None,
        parent_block_id: parent.map(str::to_string),
        history_agent: None,
        session_id: None,
        cwd: None,
    }
}

fn agent_session(blocks: Vec<panel::PanelBlock>) -> PanelModel {
    sessions_model(Some(vec![panel::PanelSession {
        label: "work".to_string(),
        session_id: "session:a".to_string(),
        current: true,
        tabs: vec![panel::PanelTab {
            label: "Window 1".to_string(),
            title: None,
            window_id: "window:1".to_string(),
            active: true,
            status: None,
            logo: panel::WindowLogo::Terminal,
            first_seen: None,
            blocks,
        }],
    }]))
}

#[test]
fn agents_list_blocks_in_one_window_and_skip_chrome_and_shells() {
    let model = agent_session(vec![
        agent_block(
            "block:shell",
            "shell",
            Some("zsh"),
            None,
            panel::WindowLogo::Terminal,
            None,
        ),
        agent_block(
            "block:panel",
            "rex-explorer panel",
            Some("chrome"),
            Some("blocked"),
            panel::WindowLogo::ClaudeCode,
            None,
        ),
        agent_block(
            "block:a",
            "shell",
            Some("fix parser"),
            Some("working"),
            panel::WindowLogo::Codex,
            None,
        ),
        agent_block(
            "block:b",
            "shell",
            Some("review tests"),
            Some("idle"),
            panel::WindowLogo::ClaudeCode,
            None,
        ),
    ]);
    let frame = panel::render_panel_frame(&model, false, 76, &Default::default());
    let spaces = &frame.text[..frame.text.find("AGENTS").unwrap()];
    assert!(
        !spaces.contains("working") && !spaces.contains("needs you"),
        "SPACES is containers only: {spaces:?}"
    );
    let agents = &frame.text[frame.text.find("AGENTS").unwrap()..];
    assert!(
        agents.contains("AGENTS") && agents.contains(" 2"),
        "{agents:?}"
    );
    assert!(agents.contains("fix parser"), "{agents:?}");
    assert!(agents.contains("review tests"), "{agents:?}");
    assert!(
        !agents.contains("zsh"),
        "plain shell is not an agent: {agents:?}"
    );
    assert!(
        !agents.contains("rex-explorer panel") && !agents.contains("chrome"),
        "panel chrome is not an agent: {agents:?}"
    );
    assert!(frame.hits.iter().any(|hit| matches!(
        &hit.target,
        panel::PanelTarget::FocusBlock { block_id, .. } if block_id == "block:a"
    )));
    assert!(frame.hits.iter().any(|hit| matches!(
        &hit.target,
        panel::PanelTarget::FocusBlock { block_id, .. } if block_id == "block:b"
    )));
}

#[test]
fn agent_tree_nests_children_rolls_up_status_and_forces_blocked_open() {
    let model = agent_session(vec![
        agent_block(
            "block:parent",
            "shell",
            Some("parent task"),
            Some("idle"),
            panel::WindowLogo::Codex,
            None,
        ),
        agent_block(
            "block:child1",
            "shell",
            Some("child one"),
            Some("blocked"),
            panel::WindowLogo::ClaudeCode,
            Some("block:parent"),
        ),
        agent_block(
            "block:grand",
            "shell",
            Some("grandchild"),
            Some("working"),
            panel::WindowLogo::Codex,
            Some("block:child1"),
        ),
        agent_block(
            "block:child2",
            "shell",
            Some("child two"),
            Some("working"),
            panel::WindowLogo::ClaudeCode,
            Some("block:parent"),
        ),
    ]);
    let mut collapsed = std::collections::HashSet::new();
    collapsed.insert("agent:block:parent".to_string());
    let frame = panel::render_panel_frame(&model, false, 76, &collapsed);
    let agents = &frame.text[frame.text.find("AGENTS").unwrap()..];
    let parent_line = agents
        .lines()
        .find(|line| line.contains("parent task"))
        .expect("parent row");
    assert!(parent_line.contains("▲ needs you"), "{parent_line:?}");
    let child_line = agents
        .lines()
        .find(|line| line.contains("child one"))
        .expect("blocked child must stay visible even when parent is folded");
    assert!(
        child_line.contains("├─") || child_line.contains("╰─"),
        "{child_line:?}"
    );
    assert!(agents.find("parent task").unwrap() < agents.find("child one").unwrap());
    assert!(agents.find("child one").unwrap() < agents.find("grandchild").unwrap());
    assert!(
        agents.contains("│"),
        "vertical tree line survives: {agents:?}"
    );
    assert!(
        !parent_line.contains('▸'),
        "forced-open parent shows the open chevron: {parent_line:?}"
    );
    let parent_row = frame
        .text
        .lines()
        .position(|line| line.contains("parent task"))
        .expect("parent row index");
    assert!(matches!(
        panel::hit_at(&frame, parent_row, 2),
        Some(panel::PanelTarget::FoldAgent { block_id }) if block_id == "block:parent"
    ));
    assert!(matches!(
        panel::hit_at(&frame, parent_row, 20),
        Some(panel::PanelTarget::FocusBlock { block_id, .. }) if block_id == "block:parent"
    ));
    assert!(frame.hits.iter().any(|hit| matches!(
        &hit.target,
        panel::PanelTarget::FocusBlock { block_id, .. } if block_id == "block:child1"
    )));
}

#[test]
fn folded_agent_tree_hides_children_and_shows_their_count() {
    let model = agent_session(vec![
        agent_block(
            "block:parent",
            "shell",
            Some("parent task"),
            Some("working"),
            panel::WindowLogo::Codex,
            None,
        ),
        agent_block(
            "block:child",
            "shell",
            Some("quiet child"),
            Some("idle"),
            panel::WindowLogo::ClaudeCode,
            Some("block:parent"),
        ),
    ]);
    let mut collapsed = std::collections::HashSet::new();
    collapsed.insert("agent:block:parent".to_string());
    let frame = panel::render_panel_frame(&model, false, 76, &collapsed);
    let agents = &frame.text[frame.text.find("AGENTS").unwrap()..];
    let parent_line = agents
        .lines()
        .find(|line| line.contains("parent task"))
        .expect("parent row");
    assert!(parent_line.contains('▸'), "{parent_line:?}");
    assert!(parent_line.contains("+1"), "{parent_line:?}");
    assert!(!agents.contains("quiet child"), "{agents:?}");
    assert!(!frame.hits.iter().any(|hit| matches!(
        &hit.target,
        panel::PanelTarget::FocusBlock { block_id, .. } if block_id == "block:child"
    )));
}

#[test]
fn snapshot_lists_agents_with_block_and_parent_ids() {
    let model = agent_session(vec![
        agent_block(
            "block:parent",
            "shell",
            Some("parent task"),
            Some("working"),
            panel::WindowLogo::Codex,
            None,
        ),
        agent_block(
            "block:child",
            "shell",
            Some("child task"),
            Some("blocked"),
            panel::WindowLogo::ClaudeCode,
            Some("block:parent"),
        ),
    ]);
    let snapshot = panel::panel_snapshot(&model, Some("session:a"));
    let agents = snapshot["agents"].as_array().expect("agents array");
    assert_eq!(agents.len(), 2);
    assert_eq!(agents[0]["block_id"], "block:parent");
    assert_eq!(agents[0]["parent_block_id"], serde_json::Value::Null);
    assert_eq!(agents[1]["block_id"], "block:child");
    assert_eq!(agents[1]["parent_block_id"], "block:parent");
    assert_eq!(agents[1]["status"], "blocked");
}

#[test]
fn parse_tabs_reads_block_records_and_parent_links() {
    let json = r#"{
      "active_window_id": "window:a",
      "windows": [{
        "window_id": "window:a",
        "label": "Window a",
        "focused_block_id": "block:child",
        "layers": [{"blocks": [
          {"block_id": "block:parent", "label": "shell"},
          {"block_id": "block:child", "label": "shell", "parent_block_id": "block:parent"}
        ]}]
      }]
    }"#;
    let tabs = panel::parse_tabs(json).unwrap();
    assert_eq!(tabs[0].blocks.len(), 2);
    assert_eq!(tabs[0].blocks[0].label, "shell");
    assert_eq!(tabs[0].blocks[0].parent_block_id, None);
    assert_eq!(
        tabs[0].blocks[1].parent_block_id.as_deref(),
        Some("block:parent")
    );
}

#[test]
fn parse_open_project_reply_reads_session_window_and_errors() {
    let (session, window) = panel::parse_open_project_reply(
        r#"{"ok":true,"session_id":"session:a","window_id":"window:1"}"#,
    )
    .unwrap();
    assert_eq!(session, "session:a");
    assert_eq!(window.as_deref(), Some("window:1"));

    let (session, window) =
        panel::parse_open_project_reply(r#"{"ok":true,"session_id":"session:a"}"#).unwrap();
    assert_eq!(session, "session:a");
    assert_eq!(window, None);

    let error = panel::parse_open_project_reply(
        r#"{"ok":false,"error":"no project has the id or name nope"}"#,
    )
    .unwrap_err();
    assert!(
        error.contains("no project has the id or name nope"),
        "{error}"
    );
    assert!(panel::parse_open_project_reply("{}").is_err());
    assert!(panel::parse_open_project_reply("not json").is_err());
}

#[test]
fn parse_run_target_reads_window_and_block_from_rex_run_json() {
    let (window, block) =
        panel::parse_run_target(r#"{"window_id":"window:1","block_ids":["block:9"],"revision":3}"#);
    assert_eq!(window.as_deref(), Some("window:1"));
    assert_eq!(block.as_deref(), Some("block:9"));
    assert_eq!(
        panel::parse_run_block(r#"{"window_id":"window:1","block_ids":["block:9"]}"#).as_deref(),
        Some("block:9")
    );
    assert_eq!(panel::parse_run_target("{}"), (None, None));
    assert_eq!(panel::parse_run_target("not json"), (None, None));
}

#[test]
fn history_rows_show_usage_and_today_summary_line() {
    use rex_explorer_cli::history::{AgentUsageToday, HistoryFeed, HistorySession, TodaySummary};
    use std::collections::{HashMap, HashSet};
    let now = panel::unix_now_secs();
    let row = |agent: &str, id: &str, age: u64, tokens: u64, cost: Option<f64>| HistorySession {
        id: id.to_string(),
        agent: agent.to_string(),
        cwd: None,
        title: format!("Task {id}"),
        last_active: now.saturating_sub(age),
        tokens,
        cost,
        model: None,
    };
    let mut history = vec![
        row("omp", "a", 60, 5000, Some(0.09)),
        row("claude", "b", 120, 45200, None),
        row("codex", "c", 180, 0, None),
        row("claude", "d", 240, 1000, None),
        row("claude", "e", 300, 1000, None),
        row("claude", "f", 360, 1000, None),
    ];
    history[0].model = Some("glm-5.3".to_string());
    let feed = HistoryFeed {
        rows: history,
        today: TodaySummary {
            sessions: 6,
            tokens: 99000,
            cost: Some(0.21),
            magpie_credits: None,
            agents: 2,
            per_agent: vec![
                AgentUsageToday {
                    agent: "claude".to_string(),
                    tokens: 45200,
                    cost: 0.15,
                },
                AgentUsageToday {
                    agent: "omp".to_string(),
                    tokens: 5000,
                    cost: 0.09,
                },
                AgentUsageToday {
                    agent: "codex".to_string(),
                    tokens: 22000,
                    cost: 0.0,
                },
                AgentUsageToday {
                    agent: "goose".to_string(),
                    tokens: 0,
                    cost: 0.05,
                },
            ],
        },
    };
    let render = |feed: &HistoryFeed, width: usize, color: bool| {
        panel::render_panel_frame_with_logos(
            &clickable_model(),
            color,
            width,
            None,
            &HashSet::new(),
            &HashMap::new(),
            0,
            false,
            feed,
            rex_explorer_cli::git_palette::Palette::from_enabled(color),
        )
    };
    let frame = render(&feed, 80, false);

    let history_lines: Vec<&str> = frame
        .text
        .lines()
        .filter(|line| line.contains("Task "))
        .collect();
    assert_eq!(history_lines.len(), 5, "{:?}", frame.text);
    assert!(
        history_lines
            .iter()
            .all(|line| !line.contains('$') && !line.contains(" tok")),
        "HISTORY rows must not carry usage suffixes: {history_lines:?}"
    );
    let omp_line = frame
        .text
        .lines()
        .find(|line| line.contains("Task a"))
        .expect("omp row");
    assert!(
        omp_line.contains("· glm-5.3"),
        "served model chip still renders on HISTORY: {omp_line:?}"
    );

    let projects = frame.text.find("PROJECTS").expect("projects header");
    let usage = frame.text.find("USAGE").expect("usage header");
    assert!(
        usage > projects,
        "USAGE must follow PROJECTS: {:?}",
        frame.text
    );
    let usage_header = frame
        .text
        .lines()
        .position(|line| line.trim_start().starts_with("USAGE"))
        .expect("usage header row");
    assert!(
        frame
            .text
            .lines()
            .nth(usage_header)
            .unwrap()
            .trim_end()
            .ends_with('4'),
        "USAGE header carries the agent-row count: {:?}",
        frame.text.lines().nth(usage_header)
    );
    let today_row = frame
        .text
        .lines()
        .position(|line| line.contains("today · 2 agents · 99k tok · $0.21"))
        .expect("today line");
    let more_row = frame
        .text
        .lines()
        .position(|line| line.contains("+1 more"))
        .expect("+N more row");
    assert!(
        today_row > more_row,
        "today line moved out of HISTORY: {:?}",
        frame.text
    );
    assert!(frame.text.contains("45.2k tok · $0.15"), "{:?}", frame.text);
    assert!(frame.text.contains("5k tok · $0.09"), "{:?}", frame.text);
    assert!(frame.text.contains("22k tok"), "{:?}", frame.text);
    assert!(frame.text.contains("$0.05"), "{:?}", frame.text);
    let usage_meta_lines: Vec<usize> = frame
        .text
        .lines()
        .enumerate()
        .filter(|(_, line)| {
            line.contains("45.2k tok · $0.15")
                || line.contains("5k tok · $0.09")
                || line.contains("22k tok")
                || line.contains("$0.05")
        })
        .map(|(index, _)| index)
        .collect();
    assert_eq!(usage_meta_lines.len(), 4, "{:?}", frame.text);
    for index in std::iter::once(usage_header)
        .chain(std::iter::once(today_row))
        .chain(usage_meta_lines)
    {
        assert!(
            frame.hits.iter().all(|hit| hit.row != index),
            "USAGE row {index} must not be clickable"
        );
    }
    assert!(
        frame.hits.iter().any(|hit| hit.row
            == frame
                .text
                .lines()
                .position(|l| l.contains("Task a"))
                .unwrap()),
        "HISTORY rows remain clickable"
    );

    let narrow = render(&feed, 12, false);
    let all_lines: Vec<&str> = narrow.text.lines().collect();
    let content = &all_lines[1..all_lines.len().saturating_sub(1)];
    for line in content {
        assert!(
            rex_explorer_cli::render::visible_len(line) <= 12,
            "narrow line overflowed: {line:?}\n{:?}",
            narrow.text
        );
    }
    assert!(!narrow.text.contains("$0.15"), "{:?}", narrow.text);
    assert!(!narrow.text.contains("45.2k"), "{:?}", narrow.text);
    assert!(!narrow.text.contains("glm-5.3"), "{:?}", narrow.text);
    let today_line = narrow
        .text
        .lines()
        .find(|line| line.contains("today"))
        .expect("truncated today line");
    assert!(
        rex_explorer_cli::render::visible_len(today_line) <= 12,
        "narrow today line overflowed: {:?}",
        today_line
    );

    let colored = render(&feed, 80, true);
    assert!(
        colored.text.contains("\x1b[2m  today"),
        "{:?}",
        colored.text
    );

    let magpie_feed = HistoryFeed {
        rows: vec![row("omp", "m", 60, 5000, Some(0.5))],
        today: TodaySummary {
            sessions: 6,
            tokens: 99000,
            cost: Some(0.21),
            magpie_credits: Some(171.07),
            agents: 2,
            per_agent: Vec::new(),
        },
    };
    let magpie = render(&magpie_feed, 80, false);
    assert!(
        magpie.text.contains("today · 2 agents · 99k tok · $171.07"),
        "{:?}",
        magpie.text
    );
    assert!(!magpie.text.contains("$0.21"), "{:?}", magpie.text);

    let zero_magpie = HistoryFeed {
        rows: vec![row("omp", "m", 60, 5000, Some(0.5))],
        today: TodaySummary {
            sessions: 6,
            tokens: 99000,
            cost: Some(0.21),
            magpie_credits: Some(0.0),
            agents: 2,
            per_agent: Vec::new(),
        },
    };
    let zero = render(&zero_magpie, 80, false);
    assert!(
        zero.text.contains("today · 2 agents · 99k tok · $0.21"),
        "{:?}",
        zero.text
    );

    let no_cost = HistoryFeed {
        rows: vec![row("claude", "x", 60, 1234, None)],
        today: TodaySummary {
            sessions: 1,
            tokens: 1234,
            cost: None,
            magpie_credits: None,
            agents: 1,
            per_agent: Vec::new(),
        },
    };
    let plain = render(&no_cost, 80, false);
    assert!(
        plain.text.contains("today · 1 agent · 1.2k tok"),
        "{:?}",
        plain.text
    );
    assert!(
        !plain.text.contains("today · 1 agent · 1.2k tok · $"),
        "{:?}",
        plain.text
    );
    let header_line = plain
        .text
        .lines()
        .find(|line| line.trim_start().starts_with("USAGE"))
        .expect("USAGE renders with today data but no agent rows");
    assert!(header_line.trim_end().ends_with('0'), "{header_line:?}");

    let empty_today = HistoryFeed {
        rows: vec![row("claude", "x", 60, 1234, None)],
        today: Default::default(),
    };
    let no_usage = render(&empty_today, 80, false);
    assert!(!no_usage.text.contains("today ·"), "{:?}", no_usage.text);
    assert!(!no_usage.text.contains("USAGE"), "{:?}", no_usage.text);

    let usage_only = HistoryFeed {
        rows: Vec::new(),
        today: TodaySummary {
            per_agent: vec![AgentUsageToday {
                agent: "omp".to_string(),
                tokens: 1234,
                cost: 0.0,
            }],
            ..TodaySummary::default()
        },
    };
    let only = render(&usage_only, 80, false);
    assert!(only.text.contains("USAGE"), "{:?}", only.text);
    assert!(!only.text.contains("today ·"), "{:?}", only.text);
    assert!(only.text.contains("1.2k tok"), "{:?}", only.text);
}
