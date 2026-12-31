use super::*;

fn windows() -> Vec<(String, Vec<String>)> {
    vec![
        ("window:a".to_string(), vec!["block:a-shell".to_string()]),
        ("window:b".to_string(), vec!["block:b-shell".to_string()]),
    ]
}

fn blocks() -> HashMap<String, BlockRecord> {
    parse_block_records(
        r#"{"blocks":[
            {"block_id":"block:a-shell","label":"shell","placement":"placed"},
            {"block_id":"block:b-shell","label":"shell","placement":"placed"},
            {"block_id":"block:a-panel","label":"rex-explorer panel","placement":"detached"}
        ]}"#,
    )
    .unwrap()
}

/// Serializes tests that set `REX_EXPLORER_APPEARANCE`.
static APPEARANCE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct AppearanceEnvGuard {
    previous: Option<std::ffi::OsString>,
}

impl AppearanceEnvGuard {
    fn set(value: Option<&str>) -> Self {
        let previous = std::env::var_os("REX_EXPLORER_APPEARANCE");
        unsafe {
            match value {
                Some(value) => std::env::set_var("REX_EXPLORER_APPEARANCE", value),
                None => std::env::remove_var("REX_EXPLORER_APPEARANCE"),
            }
        }
        Self { previous }
    }
}

impl Drop for AppearanceEnvGuard {
    fn drop(&mut self) {
        unsafe {
            match &self.previous {
                Some(value) => std::env::set_var("REX_EXPLORER_APPEARANCE", value),
                None => std::env::remove_var("REX_EXPLORER_APPEARANCE"),
            }
        }
    }
}

fn sgr_uses_code(text: &str, code: &str) -> bool {
    text.match_indices("\x1b[").any(|(start, _)| {
        let rest = &text[start + 2..];
        let Some(end) = rest.find('m') else {
            return false;
        };
        rest[..end].split(';').any(|part| part == code)
    })
}

#[test]
fn light_appearance_snapshot_adapts_icons_and_has_no_bright_white() {
    let _lock = APPEARANCE_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let model = PanelModel {
        sessions: Some(Vec::new()),
        projects: Vec::new(),
        selected_name: None,
        selected: None,
        view: PanelView::Files,
        files: FileTree {
            root: Some(std::path::PathBuf::from("/tmp")),
            rows: vec![FileRow {
                rel: "app.js".to_string(),
                path: std::path::PathBuf::from("/tmp/app.js"),
                is_dir: false,
                depth: 0,
                open: false,
                is_symlink: false,
                executable: false,
                size: Some(10),
                dir_size: None,
                ignored: false,
            }],
            ..FileTree::default()
        },
        git: GitHeader::default(),
        plugin_views: PluginViewPanel::default(),
    };
    let dark = {
        let _guard = AppearanceEnvGuard::set(None);
        render_panel_frame(&model, true, 72, &HashSet::new()).text
    };
    let light = {
        let _guard = AppearanceEnvGuard::set(Some("light"));
        render_panel_frame(&model, true, 72, &HashSet::new()).text
    };
    assert!(
        dark.contains("\x1b[38;2;217;180;44m"),
        "dark keeps the dark-tuned JS yellow: {dark}"
    );
    assert!(
        !light.contains("\x1b[38;2;217;180;44m"),
        "light adapts the JS yellow: {light}"
    );
    assert!(
        !sgr_uses_code(&light, "97"),
        "no bright white in light: {light}"
    );
    assert!(
        light.contains("\x1b[1;39m"),
        "toolbar uses default fg: {light}"
    );
    assert!(
        sgr_uses_code(&dark, "39"),
        "toolbar uses default fg in dark too: {dark}"
    );
}

#[test]
fn light_tab1_snapshot_has_no_white_payload_ids_or_white_sgr() {
    let model = PanelModel {
        sessions: Some(vec![PanelSession {
            label: "alpha".to_string(),
            session_id: "session:a".to_string(),
            current: true,
            tabs: vec![PanelTab {
                label: "Window 1".to_string(),
                title: Some("shell".to_string()),
                window_id: "window:1".to_string(),
                active: true,
                status: Some("blocked".to_string()),
                logo: WindowLogo::Terminal,
                first_seen: None,
                blocks: Vec::new(),
            }],
        }]),
        projects: vec![PanelProject {
            name: "sandx".to_string(),
            favorite: false,
            available: true,
            open: None,
            repos: vec![PanelRepo {
                name: "control-api".to_string(),
                branch: Some("main".to_string()),
                dirty: Some(2),
                exists: true,
            }],
        }],
        selected_name: Some("sandx".to_string()),
        selected: None,
        view: PanelView::Terminal,
        files: FileTree::default(),
        git: GitHeader::default(),
        plugin_views: PluginViewPanel::default(),
    };
    let palette = crate::git_palette::Palette::from_enabled(true)
        .with_theme(crate::appearance::Theme::LIGHT_WHITE);
    for kitty_logos in [true, false] {
        let frame = render_panel_frame_with_logos(
            &model,
            true,
            72,
            None,
            &HashSet::new(),
            &HashMap::new(),
            0,
            kitty_logos,
            &crate::history::HistoryFeed::default(),
            palette,
        );
        assert!(
            !sgr_uses_code(&frame.text, "97"),
            "no bright white in light (kitty={kitty_logos}): {}",
            frame.text
        );
        assert!(
            !sgr_uses_code(&frame.text, "37"),
            "no white ANSI in light (kitty={kitty_logos}): {}",
            frame.text
        );
        if kitty_logos {
            assert!(frame.text.contains(crate::kitty::PLACEHOLDER));
            assert!(
                !frame.text.contains("38;2;255;255;255"),
                "no white image payload id in light: {}",
                frame.text
            );
        }
    }
}

#[test]
fn panel_side_roundtrips_through_the_session_file() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(read_panel_side(dir.path(), Some("session:x")), None);
    write_panel_side(dir.path(), "session:x", PanelSide::Left).unwrap();
    assert_eq!(
        read_panel_side(dir.path(), Some("session:x")),
        Some(PanelSide::Left)
    );
    write_panel_side(dir.path(), "session:x", PanelSide::Right).unwrap();
    assert_eq!(
        read_panel_side(dir.path(), Some("session:x")),
        Some(PanelSide::Right)
    );
    assert_eq!(read_panel_side(dir.path(), None), None);
    assert_eq!(PanelSide::parse(" LEFT "), Some(PanelSide::Left));
    assert_eq!(PanelSide::parse("middle"), None);
}

#[test]
fn block_size_parse_reads_columns() {
    assert_eq!(
        parse_block_columns(r#"{"columns":47,"rows":50,"owner":"client:x"}"#),
        Some(47)
    );
    assert_eq!(parse_block_columns(r#"{"columns":0}"#), None);
    assert_eq!(parse_block_columns(r#"{"rows":50}"#), None);
    assert_eq!(parse_block_columns("not json"), None);
}

#[test]
fn panel_side_flips_backfill_and_viewer_ratios() {
    assert_eq!(
        fit_pane_parts("panel", "term", 0.28, PanelSide::Right),
        ("term", "panel", 0.72)
    );
    assert_eq!(
        fit_pane_parts("panel", "term", 0.28, PanelSide::Left),
        ("panel", "term", 0.28)
    );
    assert_eq!(
        content_panes(PanelSide::Right, "panel", "term"),
        ("term", "panel")
    );
    assert_eq!(
        content_panes(PanelSide::Left, "panel", "term"),
        ("panel", "term")
    );
    assert_eq!(content_ratio(PanelSide::Right), 0.72);
    assert_eq!(content_ratio(PanelSide::Left), 0.28);
    assert_eq!(PanelSide::Right.cli_split(), "right");
    assert_eq!(PanelSide::Left.cli_split(), "left");
    assert_eq!(PanelSide::Right.content_split_side(), "before");
    assert_eq!(PanelSide::Left.content_split_side(), "after");
}

#[test]
fn a_hidden_marker_keeps_that_tab_out_of_the_backfill() {
    let dir = tempfile::tempdir().unwrap();
    write_hidden_block(dir.path(), "session:x", "window:a", "block:a-panel").unwrap();
    let hidden = hidden_windows_for(dir.path(), "session:x", &windows(), &blocks())
        .expect("the detached panel is accounted for");
    assert!(hidden.contains("window:a"));
    assert!(!hidden.contains("window:b"));

    let mut focused = HashMap::new();
    focused.insert("window:a".to_string(), "block:a-shell".to_string());
    focused.insert("window:b".to_string(), "block:b-shell".to_string());
    let labels = HashMap::from([
        ("block:a-shell".to_string(), "shell".to_string()),
        ("block:b-shell".to_string(), "shell".to_string()),
        ("block:a-panel".to_string(), PANEL_LABEL.to_string()),
    ]);
    let missing = missing_from_with_hidden(&focused, &windows(), &labels, PANEL_LABEL, &hidden);
    assert_eq!(
        missing,
        vec![MissingPanel {
            window_id: "window:b".to_string(),
            anchor_block_id: "block:b-shell".to_string(),
        }]
    );
}

#[test]
fn an_unmarked_detached_panel_stops_all_backfill() {
    let dir = tempfile::tempdir().unwrap();
    assert!(hidden_windows_for(dir.path(), "session:x", &windows(), &blocks()).is_none());
}

#[test]
fn a_marker_for_a_placed_block_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let placed_only = parse_block_records(
        r#"{"blocks":[
            {"block_id":"block:a-shell","label":"shell","placement":"placed"}
        ]}"#,
    )
    .unwrap();
    write_hidden_block(dir.path(), "session:x", "window:a", "block:a-shell").unwrap();
    let hidden = hidden_windows_for(dir.path(), "session:x", &windows()[..1], &placed_only)
        .expect("no detached panel");
    assert!(hidden.is_empty());
}

#[test]
fn ages_read_as_now_minutes_hours_and_days() {
    assert_eq!(format_age(0), "now");
    assert_eq!(format_age(59), "now");
    assert_eq!(format_age(60), "1m");
    assert_eq!(format_age(3599), "59m");
    assert_eq!(format_age(3600), "1h");
    assert_eq!(format_age(86_399), "23h");
    assert_eq!(format_age(86_400), "1d");
    assert_eq!(format_age(250_000), "2d");
}

#[test]
fn first_seen_survives_polls_and_starts_at_now_for_new_tabs() {
    let tab = |session: &str, window: &str, first_seen| PanelSession {
        label: session.to_string(),
        session_id: session.to_string(),
        current: false,
        tabs: vec![PanelTab {
            label: window.to_string(),
            title: None,
            window_id: window.to_string(),
            active: false,
            status: None,
            logo: WindowLogo::Terminal,
            first_seen,
            blocks: vec![PanelBlock {
                block_id: "block:a".to_string(),
                label: "shell".to_string(),
                title: None,
                status: None,
                logo: WindowLogo::Terminal,
                first_seen,
                parent_block_id: None,
                history_agent: None,
                session_id: None,
                cwd: None,
            }],
        }],
    };
    let previous = vec![
        tab("session:a", "window:1", Some(100)),
        tab("session:a", "window:old", Some(50)),
    ];
    let mut current = vec![
        tab("session:a", "window:1", None),
        tab("session:a", "window:2", None),
        tab("session:b", "window:1", None),
    ];
    preserve_first_seen(&mut current, Some(&previous), 1_000);
    assert_eq!(current[0].tabs[0].first_seen, Some(100));
    assert_eq!(current[1].tabs[0].first_seen, Some(1_000));
    assert_eq!(
        current[2].tabs[0].first_seen,
        Some(1_000),
        "same window id in another session is a different tab"
    );
    assert_eq!(
        current[0].tabs[0].blocks[0].first_seen,
        Some(100),
        "block first_seen survives polls like the tab's"
    );
    assert_eq!(
        current[1].tabs[0].blocks[0].first_seen,
        Some(1_000),
        "new block starts at now"
    );
    // An explicit timestamp is never overwritten by a poll.
    current[1].tabs[0].first_seen = Some(777);
    preserve_first_seen(&mut current, Some(&previous), 2_000);
    assert_eq!(current[1].tabs[0].first_seen, Some(777));
}

#[test]
fn status_groups_order_sessions_by_their_most_urgent_tab() {
    assert_eq!(status_group(Some("blocked")).title, "NEEDS YOU");
    assert_eq!(status_group(Some("error")).title, "FAILED");
    assert_eq!(status_group(Some("done")).title, "DONE, NOT READ YET");
    assert_eq!(status_group(Some("working")).title, "WORKING");
    assert_eq!(status_group(Some("idle")).title, "IDLE");
    assert_eq!(status_group(None).title, "IDLE");
    assert_eq!(status_group(Some("paused")).rank, 4);
    let session = PanelSession {
        label: "s".to_string(),
        session_id: "session:s".to_string(),
        current: false,
        tabs: vec![
            PanelTab {
                label: "a".to_string(),
                title: None,
                window_id: "window:a".to_string(),
                active: false,
                status: Some("idle".to_string()),
                logo: WindowLogo::Terminal,
                first_seen: None,
                blocks: Vec::new(),
            },
            PanelTab {
                label: "b".to_string(),
                title: None,
                window_id: "window:b".to_string(),
                active: false,
                status: Some("error".to_string()),
                logo: WindowLogo::Terminal,
                first_seen: None,
                blocks: Vec::new(),
            },
        ],
    };
    assert_eq!(session_status_group(&session).title, "FAILED");
    assert_eq!(
        session_status_group(&PanelSession {
            tabs: Vec::new(),
            ..session.clone()
        })
        .title,
        "IDLE"
    );
}

#[test]
fn terminal_block_picker_skips_chrome_and_honours_the_requested_window() {
    let json = r#"{
        "active_window_id": "window:a",
        "windows": [
            {"window_id": "window:a", "focused_block_id": "block:panel", "layers": [
                {"blocks": [
                    {"block_id": "block:shell", "label": "shell"},
                    {"block_id": "block:panel", "label": "rex-explorer panel"}
                ]}
            ]},
            {"window_id": "window:b", "focused_block_id": "block:viewer", "layers": [
                {"blocks": [
                    {"block_id": "block:viewer", "label": "rex-explorer viewer"},
                    {"block_id": "block:other", "label": "shell"}
                ]}
            ]},
            {"window_id": "window:c", "focused_block_id": "block:term", "layers": [
                {"blocks": [
                    {"block_id": "block:term", "label": "shell"},
                    {"block_id": "block:panel2", "label": "rex-explorer panel"}
                ]}
            ]}
        ]
    }"#;
    assert_eq!(
        terminal_block_from_window_json(json, None).as_deref(),
        Some("block:shell"),
        "active window's focused block is the panel, so use its sibling"
    );
    assert_eq!(
        terminal_block_from_window_json(json, Some("window:b")).as_deref(),
        Some("block:other")
    );
    assert_eq!(
        terminal_block_from_window_json(json, Some("window:c")).as_deref(),
        Some("block:term"),
        "a focused terminal block is kept"
    );
    assert_eq!(
        terminal_block_from_window_json(json, Some("window:missing")).as_deref(),
        Some("block:shell"),
        "unknown window falls back to the active window"
    );
    let unlabeled = r#"{"windows":[{"window_id":"window:a","focused_block_id":"block:x","layers":[{"blocks":[{"block_id":"block:x"}]}]}]}"#;
    assert_eq!(
        terminal_block_from_window_json(unlabeled, None).as_deref(),
        Some("block:x"),
        "without label metadata the focused block is trusted"
    );
    let only_chrome = r#"{"windows":[{"window_id":"window:a","focused_block_id":"block:p","layers":[{"blocks":[{"block_id":"block:p","label":"rex-explorer panel"}]}]}]}"#;
    assert_eq!(terminal_block_from_window_json(only_chrome, None), None);
    assert_eq!(terminal_block_from_window_json("not json", None), None);
}

#[test]
fn history_preview_keeps_both_agents_visible() {
    let row = |agent: &str, id: &str, last_active: u64| crate::history::HistorySession {
        id: id.to_string(),
        agent: agent.to_string(),
        cwd: None,
        title: id.to_string(),
        last_active,
        tokens: 0,
        cost: None,
        model: None,
    };
    let rows = vec![
        row("claude", "c1", 100),
        row("claude", "c2", 90),
        row("claude", "c3", 80),
        row("claude", "c4", 70),
        row("claude", "c5", 60),
        row("codex", "x1", 50),
        row("claude", "c6", 40),
        row("codex", "x2", 30),
    ];
    let preview: Vec<&str> = history_preview(&rows, 5)
        .into_iter()
        .map(|session| session.id.as_str())
        .collect();
    assert_eq!(preview, vec!["c1", "c2", "c3", "c4", "x1"]);
    assert_eq!(
        history_preview(&rows[..5], 5)
            .into_iter()
            .map(|session| session.id.as_str())
            .collect::<Vec<_>>(),
        vec!["c1", "c2", "c3", "c4", "c5"],
        "one-agent history is left alone"
    );
}

#[test]
fn history_resume_commands_cover_all_known_agents() {
    assert_eq!(
        history_resume_command("claude", "abc-123"),
        Some(
            vec!["claude", "--resume", "abc-123"]
                .into_iter()
                .map(str::to_string)
                .collect()
        )
    );
    assert_eq!(
        history_resume_command("codex", "def-456"),
        Some(
            vec!["codex", "resume", "def-456"]
                .into_iter()
                .map(str::to_string)
                .collect()
        )
    );
    assert_eq!(
        history_resume_command("omp", "/tmp/session.jsonl"),
        Some(
            vec!["omp", "--resume", "/tmp/session.jsonl"]
                .into_iter()
                .map(str::to_string)
                .collect()
        )
    );
    assert_eq!(
        history_resume_command("goose", "g-1"),
        Some(
            vec!["goose", "session", "--resume", "--session-id", "g-1"]
                .into_iter()
                .map(str::to_string)
                .collect()
        )
    );
    assert_eq!(
        history_resume_command("grok", "grok-1"),
        Some(
            vec!["grok", "--resume", "grok-1"]
                .into_iter()
                .map(str::to_string)
                .collect()
        )
    );
    assert_eq!(
        history_resume_command("droid", "droid-1"),
        Some(
            vec!["droid", "-r", "droid-1"]
                .into_iter()
                .map(str::to_string)
                .collect()
        )
    );
    assert_eq!(
        history_resume_command("opencode", "ses-1"),
        Some(
            vec!["opencode", "--session", "ses-1"]
                .into_iter()
                .map(str::to_string)
                .collect()
        )
    );
    assert_eq!(
        history_resume_command("cline", "cl_1"),
        Some(
            vec!["cline", "--id", "cl_1"]
                .into_iter()
                .map(str::to_string)
                .collect()
        )
    );
    assert_eq!(history_resume_command("unknown", "x"), None);
}

#[test]
fn agent_tree_uses_rounded_branches_and_dim_guides() {
    let block = |id: &str, status: &str, parent: Option<&str>| PanelBlock {
        block_id: id.to_string(),
        label: "shell".to_string(),
        title: Some(id.to_string()),
        status: Some(status.to_string()),
        logo: WindowLogo::Omp,
        first_seen: Some(100),
        parent_block_id: parent.map(str::to_string),
        history_agent: None,
        session_id: None,
        cwd: None,
    };
    let model = PanelModel {
        sessions: Some(vec![PanelSession {
            label: "alpha".to_string(),
            session_id: "session:a".to_string(),
            current: true,
            tabs: vec![PanelTab {
                label: "Window 1".to_string(),
                title: None,
                window_id: "window:1".to_string(),
                active: true,
                status: None,
                logo: WindowLogo::Omp,
                first_seen: Some(100),
                blocks: vec![
                    block("block:parent", "done", None),
                    block("block:child-a", "done", Some("block:parent")),
                    block("block:grandchild", "done", Some("block:child-a")),
                    block("block:child-b", "done", Some("block:parent")),
                ],
            }],
        }]),
        projects: Vec::new(),
        selected_name: None,
        selected: None,
        view: PanelView::Terminal,
        files: FileTree::default(),
        git: GitHeader::default(),
        plugin_views: PluginViewPanel::default(),
    };
    let frame = render_panel_frame(&model, false, 72, &HashSet::new());
    let agents = frame
        .text
        .split("AGENTS")
        .nth(1)
        .expect("agents section renders");
    assert!(agents.contains("  ├─▾"), "{agents}");
    assert!(agents.contains("  │ ╰─"), "{agents}");
    assert!(agents.contains("  ╰─"), "{agents}");
    assert!(!agents.contains('└'), "old square elbow is gone: {agents}");

    let colored = render_panel_frame(&model, true, 72, &HashSet::new()).text;
    assert!(
        colored.contains("\x1b[2m├─\x1b[0m"),
        "branch guides render dim when colour is on"
    );
}

fn live_block(
    id: &str,
    title: &str,
    logo: WindowLogo,
    history_agent: &str,
    cwd: Option<&str>,
    parent: Option<&str>,
) -> PanelBlock {
    PanelBlock {
        block_id: id.to_string(),
        label: "shell".to_string(),
        title: Some(title.to_string()),
        status: Some("working".to_string()),
        logo,
        first_seen: Some(unix_now_secs()),
        parent_block_id: parent.map(str::to_string),
        history_agent: Some(history_agent.to_string()),
        session_id: None,
        cwd: cwd.map(str::to_string),
    }
}

fn agents_text(frame: &PanelFrame) -> &str {
    frame
        .text
        .split("AGENTS")
        .nth(1)
        .and_then(|rest| rest.split("\nHISTORY").next())
        .unwrap_or("")
}

fn live_model(blocks: Vec<PanelBlock>) -> PanelModel {
    PanelModel {
        sessions: Some(vec![PanelSession {
            label: "alpha".to_string(),
            session_id: "session:a".to_string(),
            current: true,
            tabs: vec![PanelTab {
                label: "Window 1".to_string(),
                title: None,
                window_id: "window:1".to_string(),
                active: true,
                status: None,
                logo: WindowLogo::ClaudeCode,
                first_seen: Some(unix_now_secs()),
                blocks,
            }],
        }]),
        projects: Vec::new(),
        selected_name: None,
        selected: None,
        view: PanelView::Terminal,
        files: FileTree::default(),
        git: GitHeader::default(),
        plugin_views: PluginViewPanel::default(),
    }
}

fn history_row(
    agent: &str,
    cwd: Option<&str>,
    id: &str,
    last_active: u64,
    model: Option<&str>,
    cost: Option<f64>,
) -> crate::history::HistorySession {
    crate::history::HistorySession {
        id: id.to_string(),
        agent: agent.to_string(),
        cwd: cwd.map(str::to_string),
        title: format!("Task {id}"),
        last_active,
        tokens: 0,
        cost,
        model: model.map(str::to_string),
    }
}

fn render_live(
    model: &PanelModel,
    feed: &crate::history::HistoryFeed,
    width: usize,
    color: bool,
    collapsed: &HashSet<String>,
) -> PanelFrame {
    render_panel_frame_with_logos(
        model,
        color,
        width,
        None,
        collapsed,
        &HashMap::new(),
        0,
        false,
        feed,
        crate::git_palette::Palette::from_enabled(color),
    )
}

#[test]
fn agents_live_session_subrow_matches_newest_row_and_is_inert() {
    let model = live_model(vec![live_block(
        "block:claude",
        "Claude Code",
        WindowLogo::ClaudeCode,
        "claude",
        Some("/work/a"),
        None,
    )]);
    let feed = crate::history::HistoryFeed {
        rows: vec![
            history_row(
                "claude",
                Some("/work/a"),
                "old",
                100,
                Some("old-model"),
                Some(1.0),
            ),
            history_row(
                "claude",
                Some("/work/a"),
                "new",
                200,
                Some(" glm-5.3 "),
                Some(2.31),
            ),
            history_row(
                "claude",
                Some("/work/other"),
                "other",
                300,
                Some("other"),
                Some(9.0),
            ),
        ],
        today: Default::default(),
    };
    let frame = render_live(&model, &feed, 56, false, &HashSet::new());
    let lines: Vec<&str> = frame.text.lines().collect();
    let agent_row = lines
        .iter()
        .position(|line| line.contains("Claude Code"))
        .expect("agent row");
    assert_eq!(lines[agent_row + 1], "      glm-5.3 · $2.31");
    assert!(
        hit_at(&frame, agent_row + 1, 8).is_none(),
        "sub-row is informational, not a click target"
    );

    let colored = render_live(&model, &feed, 56, true, &HashSet::new());
    assert!(
        colored.text.contains("      \x1b[2mglm-5.3 · $2.31\x1b[0m"),
        "sub-row renders dim when colour is on: {:?}",
        colored.text
    );
}

#[test]
fn agents_live_session_subrow_indents_under_child_and_survives_fold() {
    let model = live_model(vec![
        live_block(
            "block:parent",
            "Parent",
            WindowLogo::ClaudeCode,
            "claude",
            Some("/work/a"),
            None,
        ),
        live_block(
            "block:child",
            "Child",
            WindowLogo::Goose,
            "goose",
            Some("/work/b"),
            Some("block:parent"),
        ),
    ]);
    let feed = crate::history::HistoryFeed {
        rows: vec![
            history_row(
                "claude",
                Some("/work/a"),
                "a",
                200,
                Some("glm-5.3"),
                Some(2.31),
            ),
            history_row("goose", Some("/work/b"), "b", 200, None, Some(0.40)),
        ],
        today: Default::default(),
    };
    let frame = render_live(&model, &feed, 56, false, &HashSet::new());
    let lines: Vec<&str> = frame.text.lines().collect();
    let parent = lines
        .iter()
        .position(|line| line.contains("Parent"))
        .unwrap();
    let child = lines
        .iter()
        .position(|line| line.contains("Child"))
        .unwrap();
    assert_eq!(lines[parent + 1], "  │   glm-5.3 · $2.31");
    assert_eq!(lines[child + 1], "        $0.40");

    let folded: HashSet<String> = HashSet::from(["agent:block:parent".to_string()]);
    let frame = render_live(&model, &feed, 56, false, &folded);
    let lines: Vec<&str> = frame.text.lines().collect();
    let parent = lines
        .iter()
        .position(|line| line.contains("Parent"))
        .unwrap();
    assert_eq!(lines[parent + 1], "      glm-5.3 · $2.31");
    assert!(
        !frame.text.contains("Child"),
        "folded child hidden: {:?}",
        frame.text
    );
}

#[test]
fn agents_live_session_subrow_keeps_the_tree_connected() {
    // A parent with a detail sub-row and a child below it: without a
    // guide bar on the sub-row the child's elbow floats detached.
    let model = live_model(vec![
        live_block(
            "block:parent",
            "Parent",
            WindowLogo::ClaudeCode,
            "claude",
            Some("/work/a"),
            None,
        ),
        live_block(
            "block:child",
            "Child",
            WindowLogo::Goose,
            "goose",
            None,
            Some("block:parent"),
        ),
    ]);
    let feed = crate::history::HistoryFeed {
        rows: vec![history_row(
            "claude",
            Some("/work/a"),
            "a",
            200,
            Some("glm-5.3"),
            None,
        )],
        today: Default::default(),
    };
    let frame = render_live(&model, &feed, 56, false, &HashSet::new());
    let lines: Vec<&str> = frame.text.lines().collect();
    let parent = lines
        .iter()
        .position(|line| line.contains("Parent"))
        .unwrap();
    assert_eq!(lines[parent + 1], "  │   glm-5.3");
    assert!(
        lines[parent + 2].starts_with("  ╰─  ") && lines[parent + 2].contains("Child"),
        "the child's elbow follows the sub-row's guide bar: {:?}",
        lines[parent + 2]
    );
}

#[test]
fn history_more_row_toggles_the_preview() {
    let rows: Vec<crate::history::HistorySession> = (0..7)
        .map(|i| {
            history_row(
                "claude",
                Some("/work/a"),
                &format!("r{i}"),
                100 + i,
                None,
                None,
            )
        })
        .collect();
    let feed = crate::history::HistoryFeed {
        rows,
        today: Default::default(),
    };
    let model = live_model(vec![live_block(
        "block:claude",
        "Claude Code",
        WindowLogo::ClaudeCode,
        "claude",
        Some("/work/a"),
        None,
    )]);

    // Collapsed (the default): five rows plus a clickable +N more.
    let frame = render_live(&model, &feed, 56, false, &HashSet::new());
    let text = frame.text.clone();
    let more = text
        .lines()
        .position(|line| line.contains("+2 more"))
        .expect("+2 more row");
    assert_eq!(
        hit_at(&frame, more, 4).cloned(),
        Some(PanelTarget::MoreHistory),
        "the more row is the toggle's click target"
    );
    assert_eq!(
        text.lines().filter(|line| line.contains("Task r")).count(),
        5,
        "only the preview rows render: {text:?}"
    );

    // Expanded: every feed row, and the row becomes the collapse toggle.
    let expanded: HashSet<String> = HashSet::from(["history".to_string()]);
    let frame = render_live(&model, &feed, 56, false, &expanded);
    let text = frame.text.clone();
    assert!(!text.contains("more"), "no hidden rows remain: {text:?}");
    let fewer = text
        .lines()
        .position(|line| line.contains("show fewer"))
        .expect("show fewer row");
    assert_eq!(
        hit_at(&frame, fewer, 4).cloned(),
        Some(PanelTarget::MoreHistory)
    );
    assert_eq!(
        text.lines().filter(|line| line.contains("Task r")).count(),
        7,
        "every feed row renders: {text:?}"
    );
}

#[test]
fn agents_live_session_subrow_hidden_without_match_detail_or_room() {
    let matching = history_row(
        "claude",
        Some("/work/a"),
        "a",
        200,
        Some("glm-5.3"),
        Some(2.31),
    );
    let block = |cwd: Option<&str>| {
        live_model(vec![live_block(
            "block:claude",
            "Claude Code",
            WindowLogo::ClaudeCode,
            "claude",
            cwd,
            None,
        )])
    };
    let feed = |rows: Vec<crate::history::HistorySession>| crate::history::HistoryFeed {
        rows,
        today: Default::default(),
    };

    let no_cwd = render_live(
        &block(None),
        &feed(vec![matching.clone()]),
        56,
        false,
        &HashSet::new(),
    );
    assert!(
        !agents_text(&no_cwd).contains("glm-5.3"),
        "{:?}",
        no_cwd.text
    );

    let no_match = render_live(
        &block(Some("/work/a")),
        &feed(vec![history_row(
            "claude",
            Some("/work/elsewhere"),
            "a",
            200,
            Some("glm-5.3"),
            Some(2.31),
        )]),
        56,
        false,
        &HashSet::new(),
    );
    assert!(
        !agents_text(&no_match).contains("glm-5.3"),
        "{:?}",
        no_match.text
    );

    let no_detail = render_live(
        &block(Some("/work/a")),
        &feed(vec![history_row(
            "claude",
            Some("/work/a"),
            "a",
            200,
            Some("   "),
            Some(0.0),
        )]),
        56,
        false,
        &HashSet::new(),
    );
    assert!(
        !agents_text(&no_detail).contains("$0"),
        "{:?}",
        no_detail.text
    );

    let model_only = render_live(
        &block(Some("/work/a")),
        &feed(vec![history_row(
            "claude",
            Some("/work/a"),
            "a",
            200,
            Some("glm-5.3"),
            None,
        )]),
        56,
        false,
        &HashSet::new(),
    );
    assert!(
        agents_text(&model_only)
            .lines()
            .any(|line| line == "      glm-5.3"),
        "{:?}",
        model_only.text
    );

    let too_narrow = render_live(
        &block(Some("/work/a")),
        &feed(vec![matching.clone()]),
        6,
        false,
        &HashSet::new(),
    );
    assert!(
        !agents_text(&too_narrow).contains("glm-5.3"),
        "{:?}",
        too_narrow.text
    );

    let narrow = render_live(
        &block(Some("/work/a")),
        &feed(vec![matching]),
        10,
        false,
        &HashSet::new(),
    );
    assert!(
        agents_text(&narrow)
            .lines()
            .any(|line| line == "      glm…"),
        "{:?}",
        narrow.text
    );
}

#[test]
fn custom_window_label_wins_over_terminal_title_in_spaces() {
    let model = PanelModel {
        sessions: Some(vec![PanelSession {
            label: "alpha".to_string(),
            session_id: "session:a".to_string(),
            current: true,
            tabs: vec![
                PanelTab {
                    label: "jx".to_string(),
                    title: Some("legotime@MacBook-Pro:~/work".to_string()),
                    window_id: "window:01a2-712c71".to_string(),
                    active: false,
                    status: None,
                    logo: WindowLogo::Terminal,
                    first_seen: None,
                    blocks: Vec::new(),
                },
                PanelTab {
                    label: "Window 71b92f59".to_string(),
                    title: Some("Claude Code".to_string()),
                    window_id: "window:01a2-87390c".to_string(),
                    active: true,
                    status: None,
                    logo: WindowLogo::ClaudeCode,
                    first_seen: None,
                    blocks: Vec::new(),
                },
            ],
        }]),
        projects: Vec::new(),
        selected_name: None,
        selected: None,
        view: PanelView::Terminal,
        files: FileTree::default(),
        git: GitHeader::default(),
        plugin_views: PluginViewPanel::default(),
    };
    let frame = render_panel_frame(&model, false, 56, &HashSet::new()).text;
    let spaces = frame.split("AGENTS").next().expect("spaces section");
    assert!(spaces.contains("jx ○"), "renamed tab shown: {spaces}");
    assert!(
        !spaces.contains("legotime@"),
        "terminal title hidden: {spaces}"
    );
    assert!(
        spaces.contains("Claude Code ●"),
        "default label uses title: {spaces}"
    );
}

#[test]
fn spaces_tabs_hang_off_the_session_with_tree_branches() {
    let model = PanelModel {
        sessions: Some(vec![PanelSession {
            label: "alpha".to_string(),
            session_id: "session:a".to_string(),
            current: false,
            tabs: vec![
                PanelTab {
                    label: "jx".to_string(),
                    title: None,
                    window_id: "window:01a2-712c71".to_string(),
                    active: false,
                    status: None,
                    logo: WindowLogo::Terminal,
                    first_seen: None,
                    blocks: Vec::new(),
                },
                PanelTab {
                    label: "Claude Code".to_string(),
                    title: None,
                    window_id: "window:01a2-87390c".to_string(),
                    active: true,
                    status: None,
                    logo: WindowLogo::ClaudeCode,
                    first_seen: None,
                    blocks: Vec::new(),
                },
            ],
        }]),
        projects: Vec::new(),
        selected_name: None,
        selected: None,
        view: PanelView::Terminal,
        files: FileTree::default(),
        git: GitHeader::default(),
        plugin_views: PluginViewPanel::default(),
    };
    let frame = render_panel_frame(&model, false, 56, &HashSet::new()).text;
    let spaces = frame.split("AGENTS").next().expect("spaces section");
    assert!(spaces.contains("├─"), "middle tab has a tee: {spaces}");
    assert!(spaces.contains("╰─"), "last tab has an elbow: {spaces}");
    // The branches hang off the session's fold-marker column.
    let lines: Vec<&str> = spaces.lines().collect();
    let session_row = lines
        .iter()
        .position(|line| line.contains("▾ alpha"))
        .expect("session row");
    assert!(
        lines[session_row + 1].starts_with("  ├─"),
        "tee directly under the session: {:?}",
        &lines[session_row..session_row + 3]
    );
    assert!(
        lines[session_row + 2].starts_with("  ╰─"),
        "elbow under the tee: {:?}",
        &lines[session_row..session_row + 3]
    );
}

#[test]
fn snapshot_keeps_raw_statuses_and_project_details() {
    let model = crate::panel::PanelModel {
        sessions: Some(vec![PanelSession {
            label: "alpha".to_string(),
            session_id: "session:a".to_string(),
            current: true,
            tabs: vec![PanelTab {
                label: "Window 1".to_string(),
                title: Some("Claude Code".to_string()),
                window_id: "window:1".to_string(),
                active: true,
                status: Some("blocked".to_string()),
                logo: WindowLogo::ClaudeCode,
                first_seen: Some(123),
                blocks: Vec::new(),
            }],
        }]),
        projects: vec![PanelProject {
            name: "demo".to_string(),
            favorite: false,
            available: true,
            open: Some("projects".to_string()),
            repos: vec![PanelRepo {
                name: "demo".to_string(),
                branch: Some("main".to_string()),
                dirty: Some(2),
                exists: true,
            }],
        }],
        selected_name: Some("demo".to_string()),
        selected: Some(StatusModel {
            name: "demo".to_string(),
            path: "/tmp/demo".to_string(),
            session_label: Some("projects".to_string()),
            repositories: vec![crate::render::RepoLine {
                name: "demo".to_string(),
                branch: Some("main".to_string()),
                dirty: Some(2),
                ahead: Some(1),
                behind: None,
                exists: true,
            }],
            sections: Vec::new(),
        }),
        view: PanelView::default(),
        files: FileTree::default(),
        git: GitHeader::default(),
        plugin_views: PluginViewPanel::default(),
    };
    let snapshot = panel_snapshot(&model, Some("session:a"));
    assert_eq!(snapshot["version"], 1);
    assert_eq!(snapshot["session_id"], "session:a");
    assert_eq!(
        snapshot["sessions"][0]["tabs"][0]["status"], "blocked",
        "raw Rex status stays raw in the snapshot"
    );
    assert_eq!(snapshot["sessions"][0]["tabs"][0]["first_seen"], 123);
    assert_eq!(snapshot["selected_project"], "demo");
    assert_eq!(snapshot["projects"][0]["repos"][0]["dirty"], 2);
    assert_eq!(snapshot["selected"]["repositories"][0]["branch"], "main");
}

#[test]
fn help_frame_keeps_the_toolbar_and_footer_within_the_pane_height() {
    let frame = render_help_frame(false, 40, Some(12), PanelView::Terminal);
    let lines: Vec<&str> = frame.text.lines().collect();
    assert_eq!(lines.len(), 12);
    assert!(lines[0].contains("\u{f120}"));
    assert!(lines.iter().any(|line| line.contains("KEYBOARD HELP")));
    assert!(lines[2].contains("KEYBOARD HELP"));
    assert_eq!(lines[11], "s or Esc closes help");
    assert_eq!(frame.hits.len(), TOOLBAR.len());
    assert_eq!(frame.max_scroll, 0);
    // A short pane still shows the footer and never overflows its height.
    let short = render_help_frame(false, 20, Some(4), PanelView::Terminal);
    assert_eq!(short.text.lines().count(), 4);
    assert_eq!(short.text.lines().last(), Some("s or Esc closes help"));
    let unbounded = render_help_frame(false, 20, None, PanelView::Terminal);
    assert!(unbounded.text.ends_with("s or Esc closes help"));
}

#[test]
fn status_badges_name_rank_and_colour_the_program_states() {
    let blocked = status_badge("blocked");
    assert_eq!(blocked.mark, "▲");
    assert_eq!(blocked.label, "needs you");
    assert_eq!(blocked.color, "1;33");
    assert_eq!(blocked.rank, 0);
    let error = status_badge("error");
    assert_eq!((error.mark, error.label.as_str()), ("✖", "failed"));
    assert_eq!(error.rank, 1);
    let done = status_badge("done");
    assert_eq!(
        (done.mark, done.label.as_str(), done.color),
        ("✔", "done", "32")
    );
    assert_eq!(status_badge("working").rank, 3);
    assert_eq!(status_badge("idle").rank, 4);
    // Unknown states stay visible verbatim instead of being hidden.
    let unknown = status_badge("paused");
    assert_eq!(unknown.mark, "?");
    assert_eq!(unknown.label, "paused");
    assert_eq!(unknown.rank, 5);
}

#[test]
fn session_cache_round_trips_and_rejects_a_bad_file() {
    let dir = tempfile::tempdir().unwrap();
    let rows = vec![PanelSession {
        label: "alpha".to_string(),
        session_id: "session:a".to_string(),
        current: true,
        tabs: vec![PanelTab {
            label: "Window a".to_string(),
            title: Some("Claude Code".to_string()),
            window_id: "window:a".to_string(),
            active: true,
            status: Some("blocked".to_string()),
            logo: WindowLogo::ClaudeCode,
            first_seen: None,
            blocks: Vec::new(),
        }],
    }];
    write_session_cache(dir.path(), "session:a", &rows).unwrap();
    assert_eq!(read_session_cache(dir.path(), "session:a"), Some(rows));
    // A truncated cache is an absent cache, never an empty session list.
    let path = session_cache_path(dir.path(), "session:a").unwrap();
    std::fs::write(&path, "{not json").unwrap();
    assert_eq!(read_session_cache(dir.path(), "session:a"), None);
    assert_eq!(read_session_cache(dir.path(), "session:b"), None);
}

#[test]
fn keyboard_entries_pick_select_over_fold_and_skip_the_toolbar() {
    let frame = PanelFrame {
        text: "toolbar\n  session\n  tab".to_string(),
        hits: vec![
            HitRow::span(
                0,
                1,
                4,
                PanelTarget::Toolbar {
                    action: ToolbarAction::ViewTerminal,
                },
            ),
            HitRow::span(
                1,
                0,
                2,
                PanelTarget::SelectSession {
                    session_id: "session:a".to_string(),
                },
            ),
            HitRow::span(
                1,
                2,
                4,
                PanelTarget::Fold {
                    session_id: "session:a".to_string(),
                },
            ),
            HitRow::whole_row(
                2,
                PanelTarget::Switch {
                    session_id: "session:a".to_string(),
                    window_id: "window:a".to_string(),
                },
            ),
        ],
        max_scroll: 0,
    };
    let entries = selectable_entries(&frame);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].0, 1);
    assert!(matches!(entries[0].2, PanelTarget::SelectSession { .. }));
    assert_eq!(entries[1].0, 2);
    let click = click_for_target(&frame, &entries[0].2).unwrap();
    assert_eq!((click.row, click.col), (1, 0));
}

#[test]
fn cut_to_measures_cells_so_cjk_rows_never_wrap_the_pane() {
    let cut = cut_to("套餐升级后剩余 requests", 20);
    assert!(crate::render::visible_len(&cut) <= 20, "{cut:?}");
    assert!(cut.ends_with('…'), "{cut:?}");
    assert_eq!(cut_to("项目工程改进建议", 10), "项目工程…");
    assert_eq!(cut_to("abc", 3), "abc");
}

#[test]
fn selected_row_marker_replaces_only_the_leading_space() {
    let mut frame = PanelFrame {
        text: "  alpha\n  beta".to_string(),
        hits: Vec::new(),
        max_scroll: 0,
    };
    mark_selected_row(&mut frame, 0, false, crate::appearance::Theme::DARK);
    assert_eq!(frame.text, "› alpha\n  beta");
    assert_eq!(
        crate::render::visible_len(frame.text.lines().next().unwrap()),
        7
    );
}

fn test_session(session_id: &str, tabs: Vec<PanelTab>) -> PanelSession {
    PanelSession {
        label: session_id.to_string(),
        session_id: session_id.to_string(),
        current: true,
        tabs,
    }
}

fn test_block(block_id: &str, parent: Option<&str>) -> PanelBlock {
    PanelBlock {
        block_id: block_id.to_string(),
        label: "shell".to_string(),
        title: None,
        status: None,
        logo: WindowLogo::Terminal,
        first_seen: None,
        parent_block_id: parent.map(str::to_string),
        history_agent: None,
        session_id: None,
        cwd: None,
    }
}

#[test]
fn layout_geometry_finds_each_blocks_lowest_split_siblings() {
    let json = r#"{
      "active_window_id": "window:a",
      "windows": [{
        "window_id": "window:a",
        "focused_block_id": "block:03",
        "layers": [{"layout": {"split": {
          "before": {"block_id": "block:01"},
          "after": {"layout": {"split": {
            "before": {"block_id": "block:02"},
            "after": {"block_id": "block:03"}
          }}}
        }}}]
      }]
    }"#;
    let (_, _, geometry) = parse_tabs_with_geometry(json).unwrap();
    assert_eq!(geometry.active_window_id.as_deref(), Some("window:a"));
    assert_eq!(
        geometry.focused_blocks.get("window:a").map(String::as_str),
        Some("block:03")
    );
    assert_eq!(
        geometry.parent_candidates.get("block:02"),
        Some(&vec!["block:03".to_string()])
    );
    assert_eq!(
        geometry.parent_candidates.get("block:03"),
        Some(&vec!["block:02".to_string()])
    );
    assert_eq!(
        geometry.parent_candidates.get("block:01"),
        Some(&vec!["block:02".to_string(), "block:03".to_string()])
    );
}

#[test]
fn new_split_block_is_linked_to_its_source_pane() {
    let previous = vec![test_session(
        "session:a",
        vec![PanelTab {
            label: "Window a".to_string(),
            title: None,
            window_id: "window:a".to_string(),
            active: true,
            status: None,
            logo: WindowLogo::Terminal,
            first_seen: None,
            blocks: vec![test_block("block:01", None)],
        }],
    )];
    let lineage = LineageState {
        active_windows: [("session:a".to_string(), "window:a".to_string())]
            .into_iter()
            .collect(),
        focused_blocks: [(
            "session:a".to_string(),
            [("window:a".to_string(), "block:01".to_string())]
                .into_iter()
                .collect(),
        )]
        .into_iter()
        .collect(),
    };
    let json = r#"{
      "active_window_id": "window:a",
      "windows": [{
        "window_id": "window:a",
        "focused_block_id": "block:02",
        "layers": [{"layout": {"split": {
          "before": {"block_id": "block:01"},
          "after": {"block_id": "block:02"}
        }}}]
      }]
    }"#;
    let (tabs, _, geometry) = parse_tabs_with_geometry(json).unwrap();
    let mut geometry_map = HashMap::new();
    geometry_map.insert("session:a".to_string(), geometry);
    let mut current = vec![test_session("session:a", tabs)];
    reconcile_parent_links(&mut current, Some(&previous), Some(&lineage), &geometry_map);
    assert_eq!(current[0].tabs[0].blocks[0].parent_block_id, None);
    assert_eq!(
        current[0].tabs[0].blocks[1].parent_block_id.as_deref(),
        Some("block:01")
    );
}

#[test]
fn new_window_block_is_linked_to_previous_active_tabs_focus() {
    let previous = vec![test_session(
        "session:a",
        vec![PanelTab {
            label: "Window a".to_string(),
            title: None,
            window_id: "window:a".to_string(),
            active: true,
            status: None,
            logo: WindowLogo::Terminal,
            first_seen: None,
            blocks: vec![test_block("block:01", None)],
        }],
    )];
    let lineage = LineageState {
        active_windows: [("session:a".to_string(), "window:a".to_string())]
            .into_iter()
            .collect(),
        focused_blocks: [(
            "session:a".to_string(),
            [("window:a".to_string(), "block:01".to_string())]
                .into_iter()
                .collect(),
        )]
        .into_iter()
        .collect(),
    };
    let json = r#"{
      "active_window_id": "window:b",
      "windows": [
        {"window_id":"window:a","focused_block_id":"block:01","layers":[{"blocks":[{"block_id":"block:01"}]}]},
        {"window_id":"window:b","focused_block_id":"block:02","layers":[{"blocks":[{"block_id":"block:02"}]}]}
      ]
    }"#;
    let (tabs, _, geometry) = parse_tabs_with_geometry(json).unwrap();
    let mut geometry_map = HashMap::new();
    geometry_map.insert("session:a".to_string(), geometry);
    let mut current = vec![test_session("session:a", tabs)];
    reconcile_parent_links(&mut current, Some(&previous), Some(&lineage), &geometry_map);
    assert_eq!(
        current[0].tabs[1].blocks[0].parent_block_id.as_deref(),
        Some("block:01")
    );
}

#[test]
fn chrome_focus_does_not_break_new_window_parent_inference() {
    let previous = vec![test_session(
        "session:a",
        vec![PanelTab {
            label: "Window a".to_string(),
            title: None,
            window_id: "window:a".to_string(),
            active: true,
            status: None,
            logo: WindowLogo::Terminal,
            first_seen: None,
            blocks: vec![test_block("block:01", None)],
        }],
    )];
    let previous_lineage = LineageState {
        active_windows: [("session:a".to_string(), "window:a".to_string())]
            .into_iter()
            .collect(),
        focused_blocks: [(
            "session:a".to_string(),
            [("window:a".to_string(), "block:01".to_string())]
                .into_iter()
                .collect(),
        )]
        .into_iter()
        .collect(),
    };
    let focused_panel = r#"{
      "active_window_id": "window:a",
      "windows": [{
        "window_id": "window:a",
        "focused_block_id": "block:panel",
        "layers": [{
          "layout": {"split": {
            "before": {"block_id": "block:01"},
            "after": {"block_id": "block:panel"}
          }},
          "blocks": [
            {"block_id": "block:01", "label": "shell"},
            {"block_id": "block:panel", "label": "rex-explorer panel"}
          ]
        }]
      }]
    }"#;
    let (_, _, geometry1) = parse_tabs_with_geometry(focused_panel).unwrap();
    assert!(
        !geometry1.focused_blocks.contains_key("window:a"),
        "panel chrome must not be recorded as a source pane"
    );
    let mut geometry_map = HashMap::new();
    geometry_map.insert("session:a".to_string(), geometry1);
    let lineage = lineage_from_geometry(Some(&previous_lineage), &geometry_map);
    assert_eq!(
        lineage.active_windows.get("session:a").map(String::as_str),
        Some("window:a")
    );
    assert_eq!(
        lineage
            .focused_blocks
            .get("session:a")
            .and_then(|f| f.get("window:a"))
            .map(String::as_str),
        Some("block:01")
    );

    let new_window = r#"{
      "active_window_id": "window:b",
      "windows": [
        {
          "window_id": "window:a",
          "focused_block_id": "block:panel",
          "layers": [{
            "layout": {"split": {
              "before": {"block_id": "block:01"},
              "after": {"block_id": "block:panel"}
            }},
            "blocks": [
              {"block_id": "block:01", "label": "shell"},
              {"block_id": "block:panel", "label": "rex-explorer panel"}
            ]
          }]
        },
        {
          "window_id": "window:b",
          "focused_block_id": "block:02",
          "layers": [{"blocks": [{"block_id": "block:02", "label": "shell"}]}]
        }
      ]
    }"#;
    let (tabs, _, geometry2) = parse_tabs_with_geometry(new_window).unwrap();
    let mut geometry_map = HashMap::new();
    geometry_map.insert("session:a".to_string(), geometry2);
    let mut current = vec![test_session("session:a", tabs)];
    reconcile_parent_links(&mut current, Some(&previous), Some(&lineage), &geometry_map);
    assert_eq!(
        current[0].tabs[1].blocks[0].parent_block_id.as_deref(),
        Some("block:01"),
        "child in new window keeps the last non-chrome parent"
    );
}

#[test]
fn chrome_focus_keeps_window_summary_on_an_agent_pane() {
    let mut panel = test_block("block:panel", None);
    panel.label = PANEL_LABEL.to_string();
    let mut plain = test_block("block:plain", None);
    plain.label = "shell".to_string();
    plain.status = Some("idle".to_string());
    let mut agent = test_block("block:agent", None);
    agent.label = "shell".to_string();
    agent.title = Some("OMP work".to_string());
    agent.status = Some("working".to_string());
    agent.logo = WindowLogo::Omp;
    let blocks = vec![panel, plain, agent];
    let summary = tab_summary_block(&blocks).expect("non-chrome summary");
    assert_eq!(summary.block_id, "block:agent");
    assert_eq!(summary.title.as_deref(), Some("OMP work"));

    let mut plain_only = test_block("block:plain", None);
    plain_only.label = "shell".to_string();
    plain_only.title = Some("bash".to_string());
    let mut panel = test_block("block:panel", None);
    panel.label = PANEL_LABEL.to_string();
    assert_eq!(
        tab_summary_block(&[panel, plain_only]).map(|block| block.block_id.as_str()),
        Some("block:plain")
    );
}

#[test]
fn startup_infers_split_parent_from_block_creation_order() {
    let json = r#"{
      "active_window_id": "window:a",
      "windows": [{
        "window_id": "window:a",
        "focused_block_id": "block:02",
        "layers": [{"layout": {"split": {
          "before": {"block_id": "block:01"},
          "after": {"block_id": "block:02"}
        }}}]
      }]
    }"#;
    let (tabs, _, geometry) = parse_tabs_with_geometry(json).unwrap();
    let mut geometry_map = HashMap::new();
    geometry_map.insert("session:a".to_string(), geometry);
    let mut current = vec![test_session("session:a", tabs)];
    reconcile_parent_links(&mut current, None, None, &geometry_map);
    assert_eq!(current[0].tabs[0].blocks[0].parent_block_id, None);
    assert_eq!(
        current[0].tabs[0].blocks[1].parent_block_id.as_deref(),
        Some("block:01")
    );
}

#[test]
fn parent_links_survive_polls_and_explicit_links_win() {
    let previous = vec![test_session(
        "session:a",
        vec![PanelTab {
            label: "Window a".to_string(),
            title: None,
            window_id: "window:a".to_string(),
            active: true,
            status: None,
            logo: WindowLogo::Terminal,
            first_seen: None,
            blocks: vec![
                test_block("block:01", None),
                test_block("block:02", Some("block:01")),
            ],
        }],
    )];
    let current_blocks = vec![
        test_block("block:01", None),
        test_block("block:02", None),
        test_block("block:03", Some("block:99")),
    ];
    let mut current = vec![test_session(
        "session:a",
        vec![PanelTab {
            label: "Window a".to_string(),
            title: None,
            window_id: "window:a".to_string(),
            active: true,
            status: None,
            logo: WindowLogo::Terminal,
            first_seen: None,
            blocks: current_blocks,
        }],
    )];
    reconcile_parent_links(&mut current, Some(&previous), None, &HashMap::new());
    assert_eq!(
        current[0].tabs[0].blocks[1].parent_block_id.as_deref(),
        Some("block:01"),
        "preserved from previous snapshot"
    );
    assert_eq!(
        current[0].tabs[0].blocks[2].parent_block_id.as_deref(),
        Some("block:99"),
        "current explicit provenance wins"
    );
}

#[test]
fn navigation_clicks_are_debounced_without_throttling_local_rows() {
    let base = std::time::Instant::now();
    assert!(!navigation_debounced(None, base));
    assert!(navigation_debounced(
        Some(base),
        base + std::time::Duration::from_millis(399)
    ));
    assert!(!navigation_debounced(
        Some(base),
        base + NAV_ACTION_DEBOUNCE
    ));

    let navigation_targets = [
        PanelTarget::SelectSession {
            session_id: "session:a".to_string(),
        },
        PanelTarget::Switch {
            session_id: "session:a".to_string(),
            window_id: "window:a".to_string(),
        },
        PanelTarget::FocusBlock {
            session_id: "session:a".to_string(),
            window_id: "window:a".to_string(),
            block_id: "block:a".to_string(),
        },
        PanelTarget::OpenHistory {
            agent: "claude".to_string(),
            id: "abc".to_string(),
            cwd: None,
        },
        PanelTarget::SelectProject {
            name: "demo".to_string(),
        },
        PanelTarget::OpenRepo {
            project: "demo".to_string(),
            repo: "origin".to_string(),
        },
    ];
    for target in &navigation_targets {
        assert!(
            is_debounced_navigation(Some(target)),
            "expected navigation debounce for {target:?}"
        );
    }
    assert!(!is_debounced_navigation(Some(&PanelTarget::Fold {
        session_id: "session:a".to_string(),
    })));
    assert!(!is_debounced_navigation(Some(&PanelTarget::Toolbar {
        action: ToolbarAction::Refresh,
    })));
    assert!(!is_debounced_navigation(None));
}

#[derive(Default)]
struct FakeRex {
    calls: std::sync::Mutex<Vec<String>>,
    switch_error: std::sync::Mutex<Option<String>>,
    viewer_opened: std::sync::atomic::AtomicBool,
}

impl FakeRex {
    fn new() -> Self {
        Self::default()
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn fail_switch(&self, message: &str) {
        *self.switch_error.lock().unwrap() = Some(message.to_string());
    }

    fn log(&self, entry: String) {
        self.calls.lock().unwrap().push(entry);
    }
}

impl RexClient for FakeRex {
    fn switch_session(&self, session_id: &str, window_id: Option<&str>) -> anyhow::Result<()> {
        self.log(format!("switch {session_id} {window_id:?}"));
        if let Some(message) = self.switch_error.lock().unwrap().clone() {
            anyhow::bail!("{message}");
        }
        Ok(())
    }

    fn focus_terminal(&self, session_id: &str, window_id: Option<&str>) -> bool {
        self.log(format!("focus {session_id} {window_id:?}"));
        true
    }

    fn focus_block(&self, session_id: &str, block_id: &str) -> bool {
        self.log(format!("focus-block {session_id} {block_id}"));
        true
    }

    fn open_project(
        &self,
        project: &str,
        repo: Option<&str>,
        panel_session: Option<&str>,
    ) -> anyhow::Result<()> {
        self.log(format!("open-project {project} {repo:?} {panel_session:?}"));
        Ok(())
    }

    fn open_history(
        &self,
        agent: &str,
        id: &str,
        cwd: Option<&str>,
        session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        self.log(format!("open-history {agent} {id} {cwd:?} {session_id:?}"));
        Ok(())
    }

    fn run_toolbar(&self, action: ToolbarAction, session_id: Option<&str>) -> anyhow::Result<()> {
        self.log(format!("toolbar {action:?} {session_id:?}"));
        Ok(())
    }

    fn focus_own_terminal(&self, session_id: Option<&str>) -> bool {
        self.log(format!("focus-own {session_id:?}"));
        true
    }

    fn restore_terminal(
        &self,
        session_id: Option<&str>,
        hidden_terminal: &mut Option<String>,
        side: PanelSide,
    ) -> bool {
        self.log(format!("restore {session_id:?} {side:?}"));
        *hidden_terminal = None;
        true
    }

    fn open_git_workspace(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        file: Option<&str>,
        side: Option<&str>,
    ) -> anyhow::Result<()> {
        if file.is_some() {
            self.log(format!(
                "open-git {} {session_id:?} {file:?} {side:?}",
                repo.display()
            ));
        } else {
            self.log(format!("open-git {} {session_id:?}", repo.display()));
        }
        Ok(())
    }

    fn open_git_commit(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        oid: &str,
    ) -> anyhow::Result<()> {
        self.log(format!(
            "open-git-commit {} {session_id:?} {oid}",
            repo.display()
        ));
        Ok(())
    }

    fn open_git_checkout_branch(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        branch: &str,
        oid: &str,
    ) -> anyhow::Result<()> {
        self.log(format!(
            "open-git-checkout-branch {} {session_id:?} {branch} {oid}",
            repo.display()
        ));
        Ok(())
    }

    fn open_git_graph(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        self.log(format!("open-git-graph {} {session_id:?}", repo.display()));
        Ok(())
    }

    fn open_git_compare_branches(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        base: &str,
        target: &str,
    ) -> anyhow::Result<()> {
        self.log(format!(
            "open-git-compare-branches {} {session_id:?} {base} {target}",
            repo.display()
        ));
        Ok(())
    }

    fn open_git_branch_action(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        action: crate::git_workspace::branch_action::BranchAction,
    ) -> anyhow::Result<()> {
        self.log(format!(
            "open-git-branch-action {} {session_id:?} {action:?}",
            repo.display()
        ));
        Ok(())
    }

    fn open_git_add_ignore(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        path: &str,
        kind: rex_explorer_core::git::ignore::IgnoreKind,
        target: rex_explorer_core::git::ignore::IgnoreTarget,
    ) -> anyhow::Result<()> {
        self.log(format!(
            "open-git-add-ignore {} {session_id:?} {path} {kind:?} {target:?}",
            repo.display()
        ));
        Ok(())
    }

    fn open_git_stash(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        index: usize,
        sha: &str,
    ) -> anyhow::Result<()> {
        self.log(format!(
            "open-git-stash {} {session_id:?} {index} {sha}",
            repo.display()
        ));
        Ok(())
    }

    fn open_git_stash_action(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        index: usize,
        sha: &str,
        action: crate::git_workspace::stash_action::StashAction,
    ) -> anyhow::Result<()> {
        self.log(format!(
            "open-git-stash-action {} {session_id:?} {index} {sha} {action:?}",
            repo.display()
        ));
        Ok(())
    }

    fn open_git_tag_action(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        name: &str,
        oid: &str,
        action: crate::git_workspace::tag_action::TagAction,
    ) -> anyhow::Result<()> {
        self.log(format!(
            "open-git-tag-action {} {session_id:?} {name} {oid} {action:?}",
            repo.display()
        ));
        Ok(())
    }

    fn open_git_sync(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
        action: crate::git_workspace::render::SyncAction,
    ) -> anyhow::Result<()> {
        self.log(format!(
            "open-git-sync {} {session_id:?} {}",
            repo.display(),
            action.wire_name()
        ));
        Ok(())
    }

    fn open_git_worktrees(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        self.log(format!(
            "open-git-worktrees {} {session_id:?}",
            repo.display()
        ));
        Ok(())
    }

    fn open_git_new_worktree(
        &self,
        repo: &std::path::Path,
        session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        self.log(format!(
            "open-git-new-worktree {} {session_id:?}",
            repo.display()
        ));
        Ok(())
    }

    fn open_git_worktree_remove(
        &self,
        repo: &std::path::Path,
        path: &std::path::Path,
        session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        self.log(format!(
            "open-git-worktree-remove {} {} {session_id:?}",
            repo.display(),
            path.display()
        ));
        Ok(())
    }

    fn open_in_viewer(
        &self,
        root: &std::path::Path,
        rel: &str,
        session_id: Option<&str>,
        hidden_terminal: &mut Option<String>,
        side: PanelSide,
    ) -> bool {
        self.log(format!(
            "viewer {} {rel} {session_id:?} {side:?}",
            root.display()
        ));
        if self
            .viewer_opened
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            *hidden_terminal = Some(format!("viewer:{rel}"));
            true
        } else {
            false
        }
    }
}

fn wait_completion(
    worker: &ActionWorker,
    wake_rx: &std::sync::mpsc::Receiver<crate::mouse::PanelInput>,
) -> ActionCompletion {
    match wake_rx.recv_timeout(std::time::Duration::from_secs(30)) {
        Ok(crate::mouse::PanelInput::Wake) => {}
        other => panic!("expected wake input, got {other:?}"),
    }
    worker.try_recv().expect("completion follows wake")
}

#[test]
fn fake_client_rejects_second_navigation_while_in_flight_then_debounces_from_completion() {
    let fake = std::sync::Arc::new(FakeRex::new());
    let (wake_tx, wake_rx) = std::sync::mpsc::channel();
    let worker = ActionWorker::spawn(fake.clone(), wake_tx);
    let started = std::time::Instant::now();
    let mut gate = ActionGate::new();
    assert!(gate.can_navigate(started));
    assert!(gate.submit(
        &worker,
        ActionJob::SelectSession {
            session_id: "session:a".to_string(),
        }
    ));
    assert!(gate.in_flight());
    assert!(!gate.can_navigate(started + std::time::Duration::from_secs(5)));
    assert!(!gate.submit(
        &worker,
        ActionJob::SelectSession {
            session_id: "session:b".to_string(),
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    assert!(done.navigation);
    gate.complete(&done, started);
    assert_eq!(
        fake.calls(),
        vec![
            "switch session:a None".to_string(),
            "focus session:a None".to_string()
        ]
    );
    assert!(!gate.can_navigate(started + std::time::Duration::from_millis(399)));
    assert!(gate.can_navigate(started + NAV_ACTION_DEBOUNCE));
    assert!(gate.submit(
        &worker,
        ActionJob::SelectSession {
            session_id: "session:b".to_string(),
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    gate.complete(&done, started + NAV_ACTION_DEBOUNCE);
    assert_eq!(
        fake.calls(),
        vec![
            "switch session:a None".to_string(),
            "focus session:a None".to_string(),
            "switch session:b None".to_string(),
            "focus session:b None".to_string()
        ]
    );
}

#[test]
fn failed_navigation_reports_error_without_focus_and_still_debounces() {
    let fake = std::sync::Arc::new(FakeRex::new());
    fake.fail_switch("remote control is off");
    let (wake_tx, wake_rx) = std::sync::mpsc::channel();
    let worker = ActionWorker::spawn(fake.clone(), wake_tx);
    let started = std::time::Instant::now();
    let mut gate = ActionGate::new();
    assert!(gate.submit(
        &worker,
        ActionJob::Switch {
            session_id: "session:a".to_string(),
            window_id: "window:a".to_string(),
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    gate.complete(&done, started);
    match &done.result {
        ActionResult::Done { error } => {
            assert_eq!(error.as_deref(), Some("remote control is off"));
        }
        _ => panic!("expected Done result"),
    }
    assert_eq!(
        fake.calls(),
        vec!["switch session:a Some(\"window:a\")".to_string()]
    );
    assert!(!gate.can_navigate(started + std::time::Duration::from_millis(100)));
    assert!(!gate.in_flight());
}

#[test]
fn worker_jobs_dispatch_switch_focus_viewer_and_terminal_restore() {
    let fake = std::sync::Arc::new(FakeRex::new());
    let (wake_tx, wake_rx) = std::sync::mpsc::channel();
    let worker = ActionWorker::spawn(fake.clone(), wake_tx);
    let mut gate = ActionGate::new();

    assert!(gate.submit(
        &worker,
        ActionJob::FocusBlock {
            session_id: "session:a".to_string(),
            window_id: "window:b".to_string(),
            block_id: "block:agent".to_string(),
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    gate.complete(&done, std::time::Instant::now());
    assert!(done.navigation);

    assert!(gate.submit(
        &worker,
        ActionJob::RestoreTerminal {
            session_id: Some("session:a".to_string()),
            hidden_terminal: Some("block:viewer".to_string()),
            side: PanelSide::Right,
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    gate.complete(&done, std::time::Instant::now());
    assert!(!done.navigation);
    match done.result {
        ActionResult::RestoreTerminal {
            hidden_terminal,
            placed,
        } => {
            assert_eq!(hidden_terminal, None);
            assert!(placed);
        }
        _ => panic!("expected RestoreTerminal result"),
    }

    fake.viewer_opened
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(gate.submit(
        &worker,
        ActionJob::OpenInViewer {
            root: std::path::PathBuf::from("/tmp/project"),
            rel: "src/main.rs".to_string(),
            session_id: Some("session:a".to_string()),
            hidden_terminal: None,
            side: PanelSide::Left,
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    match done.result {
        ActionResult::OpenInViewer {
            rel,
            hidden_terminal,
            opened,
            ..
        } => {
            assert_eq!(rel, "src/main.rs");
            assert_eq!(hidden_terminal.as_deref(), Some("viewer:src/main.rs"));
            assert!(opened);
        }
        _ => panic!("expected OpenInViewer result"),
    }
    assert_eq!(
        fake.calls(),
        vec![
            "switch session:a Some(\"window:b\")".to_string(),
            "focus-block session:a block:agent".to_string(),
            "restore Some(\"session:a\") Right".to_string(),
            "viewer /tmp/project src/main.rs Some(\"session:a\") Left".to_string(),
        ]
    );
}

#[test]
fn action_job_navigation_classification_matches_debounced_targets() {
    let navigation = [
        ActionJob::SelectSession {
            session_id: String::new(),
        },
        ActionJob::Switch {
            session_id: String::new(),
            window_id: String::new(),
        },
        ActionJob::FocusBlock {
            session_id: String::new(),
            window_id: String::new(),
            block_id: String::new(),
        },
        ActionJob::OpenHistory {
            agent: String::new(),
            id: String::new(),
            cwd: None,
            session_id: None,
        },
        ActionJob::SelectProject {
            project: String::new(),
            session_id: None,
        },
        ActionJob::OpenRepo {
            project: String::new(),
            repo: String::new(),
            session_id: None,
        },
    ];
    assert!(navigation.iter().all(ActionJob::is_navigation));
    assert!(
        !ActionJob::Toolbar {
            action: ToolbarAction::Refresh,
            session_id: None
        }
        .is_navigation()
    );
    assert!(
        !ActionJob::RestoreTerminal {
            session_id: None,
            hidden_terminal: None,
            side: PanelSide::Right
        }
        .is_navigation()
    );
    assert!(
        !ActionJob::OpenInViewer {
            root: std::path::PathBuf::new(),
            rel: String::new(),
            session_id: None,
            hidden_terminal: None,
            side: PanelSide::Right,
        }
        .is_navigation()
    );
    assert!(!ActionJob::FocusOwnTerminal { session_id: None }.is_navigation());
}

#[test]
fn transient_action_notice_replaces_the_footer_line() {
    let model = PanelModel {
        sessions: Some(Vec::new()),
        projects: Vec::new(),
        selected_name: None,
        selected: None,
        view: PanelView::Terminal,
        files: FileTree::default(),
        git: GitHeader::default(),
        plugin_views: PluginViewPanel::default(),
    };
    let frame = render_panel_frame_with_logos_and_status(
        &model,
        false,
        50,
        Some(24),
        &HashSet::new(),
        &HashMap::new(),
        0,
        false,
        &crate::history::HistoryFeed::default(),
        Some("switch window: remote control is off"),
        crate::git_palette::Palette::new(crate::git_palette::ColorDepth::None),
        None,
    );
    let last = frame.text.lines().last().unwrap_or_default();
    assert!(
        last.contains("switch window: remote control is off"),
        "{last:?}"
    );
    let plain = render_panel_frame_with_logos_and_status(
        &model,
        false,
        50,
        Some(24),
        &HashSet::new(),
        &HashMap::new(),
        0,
        false,
        &crate::history::HistoryFeed::default(),
        None,
        crate::git_palette::Palette::new(crate::git_palette::ColorDepth::None),
        None,
    );
    let plain_last = plain.text.lines().last().unwrap_or_default();
    assert!(!plain_last.contains("switch window"), "{plain_last:?}");
}

/// Serializes every test that mutates (or spawns processes sensitive to)
/// `REX_EXPLORER_REX_BIN`, so the suite is safe under parallel test
/// threads. rex_bridge and SessionRefresh resolve the binary from the
/// environment at call time, so a concurrent reader would otherwise race
/// the guard's set/restore window.
static REX_BIN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct RexBinGuard {
    previous: Option<std::ffi::OsString>,
}

impl RexBinGuard {
    fn set(path: &std::path::Path) -> Self {
        let previous = std::env::var_os("REX_EXPLORER_REX_BIN");
        // Callers hold REX_BIN_LOCK; tests run in parallel.
        unsafe { std::env::set_var("REX_EXPLORER_REX_BIN", path) };
        Self { previous }
    }
}

impl Drop for RexBinGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => unsafe { std::env::set_var("REX_EXPLORER_REX_BIN", value) },
            None => unsafe { std::env::remove_var("REX_EXPLORER_REX_BIN") },
        }
    }
}

fn fake_rex(root: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let script = root.join("fake-rex");
    let ls = root.join("ls.json");
    let windows = root.join("windows.json");
    let tmp = root.join("fake-rex.tmp");
    let mut file = std::fs::File::create(&tmp).unwrap();
    file.write_all(
        b"#!/bin/sh\ndir=$(dirname \"$0\")\ncase \"$1 $2\" in\n  \"ls --json\") cat \"$dir/ls.json\" ;;\n  \"window ls\") cat \"$dir/windows.json\" ;;\n  *) exit 1 ;;\nesac\n",
    )
    .unwrap();
    file.sync_all().unwrap();
    drop(file);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&tmp, &script).unwrap();
    std::fs::write(&windows, r#"{"active_window_id":null,"windows":[]}"#).unwrap();
    (script, ls)
}

fn write_fake_rex_script(root: &std::path::Path, body: &str) -> std::path::PathBuf {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let script = root.join("fake-rex");
    let tmp = root.join("fake-rex.tmp");
    let mut file = std::fs::File::create(&tmp).unwrap();
    file.write_all(body.as_bytes()).unwrap();
    file.sync_all().unwrap();
    drop(file);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&tmp, &script).unwrap();
    script
}

fn test_panel_registry() -> (Registry, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut db = rex_explorer_storage::Database::open(&dir.path().join("t.sqlite")).unwrap();
    db.migrate().unwrap();
    (
        Registry::new(Box::new(
            rex_explorer_storage::store_impl::SqliteStore::new(db),
        )),
        dir,
    )
}

#[test]
fn native_menu_worker_reports_missing_action_with_reload_hint() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = write_fake_rex_script(
        dir.path(),
        "#!/bin/sh\nprintf 'Error: unknown action \"explorer_pick\"\\n' >&2\nexit 2\n",
    );
    let _guard = RexBinGuard::set(&script);
    let (registry, _registry_dir) = test_panel_registry();
    let (wake_tx, wake_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let worker = NativeMenuWorker::spawn(
            scope,
            &registry,
            Some("session:s".to_string()),
            wake_tx.clone(),
        );
        assert!(worker.submit(NativeMenuJob::Project {
            id: uuid::Uuid::nil(),
            project: "demo".to_string(),
            favorite: false,
        }));
        match wake_rx.recv_timeout(std::time::Duration::from_secs(30)) {
            Ok(crate::mouse::PanelInput::Wake) => {}
            other => panic!("expected wake, got {other:?}"),
        }
        let done = worker.try_recv().expect("completion follows wake");
        assert_eq!(done.effect, None);
        assert_eq!(done.notice.as_deref(), Some(RELOAD_CONFIG_NOTICE));
    });
}

#[test]
fn native_menu_dialog_does_not_block_the_action_worker() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let body = r#"#!/bin/sh
dir=$(dirname "$0")
printf started > "$dir/started"
i=0
while [ ! -f "$dir/release" ] && [ "$i" -lt 300 ]; do
  i=$((i + 1))
  sleep 0.02
done
printf '{"id":"open"}'
"#;
    let script = write_fake_rex_script(dir.path(), body);
    let _guard = RexBinGuard::set(&script);
    let (registry, _registry_dir) = test_panel_registry();
    let fake = std::sync::Arc::new(FakeRex::new());
    let (action_wake_tx, action_wake_rx) = std::sync::mpsc::channel();
    let action_worker = ActionWorker::spawn(fake.clone(), action_wake_tx);
    let (dialog_wake_tx, dialog_wake_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let worker = NativeMenuWorker::spawn(
            scope,
            &registry,
            Some("session:s".to_string()),
            dialog_wake_tx.clone(),
        );
        assert!(worker.submit(NativeMenuJob::Project {
            id: uuid::Uuid::nil(),
            project: "demo".to_string(),
            favorite: false,
        }));
        let started = dir.path().join("started");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !started.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            started.exists(),
            "dialog started (dir {})",
            dir.path().display()
        );

        // The dialog is still waiting on the user; the ActionWorker must
        // still complete an ordinary sidebar action.
        assert!(action_worker.submit(ActionJob::SelectSession {
            session_id: "session:a".to_string(),
        }));
        let done = wait_completion(&action_worker, &action_wake_rx);
        assert!(
            matches!(done.result, ActionResult::Done { error: None }),
            "action completed while dialog waits"
        );
        assert_eq!(
            fake.calls(),
            vec![
                "switch session:a None".to_string(),
                "focus session:a None".to_string()
            ]
        );
        assert!(worker.try_recv().is_none(), "dialog still open");

        std::fs::write(dir.path().join("release"), "go").unwrap();
        match dialog_wake_rx.recv_timeout(std::time::Duration::from_secs(30)) {
            Ok(crate::mouse::PanelInput::Wake) => {}
            other => panic!("expected dialog wake, got {other:?}"),
        }
        let done = worker.try_recv().expect("dialog completion");
        assert_eq!(
            done.effect,
            Some(NativeMenuEffect::Project(ProjectMenuEffect::Open(
                "demo".to_string()
            )))
        );
        assert_eq!(done.notice, None);
    });
}

fn menu_rex_script(root: &std::path::Path) -> std::path::PathBuf {
    let body = r#"#!/bin/sh
dir=$(dirname "$0")
for arg in "$@"; do
  printf '%s\n' "$arg" >> "$dir/calls"
done
case " $* " in
  *" explorer_pick "*) cat "$dir/pick" ;;
  *" explorer_git_input "*) cat "$dir/input" ;;
  *" explorer_git_confirm "*) cat "$dir/confirm" ;;
  *) exit 1 ;;
esac
"#;
    write_fake_rex_script(root, body)
}

/// Fake `rex` whose named dialog (e.g. `explorer_pick`) writes `started` and
/// waits for `release` before answering, so a test can change the registry
/// while the dialog is open.
fn blocking_menu_rex_script(root: &std::path::Path, action: &str) -> std::path::PathBuf {
    let body = format!(
        r#"#!/bin/sh
dir=$(dirname "$0")
for arg in "$@"; do
  printf '%s\n' "$arg" >> "$dir/calls"
done
case " $* " in
  *" explorer_pick "*)
    if [ "{action}" = "explorer_pick" ]; then printf started > "$dir/started"; while [ ! -f "$dir/release" ]; do sleep 0.02; done; fi
    cat "$dir/pick" ;;
  *" explorer_git_input "*)
    if [ "{action}" = "explorer_git_input" ]; then printf started > "$dir/started"; while [ ! -f "$dir/release" ]; do sleep 0.02; done; fi
    cat "$dir/input" ;;
  *" explorer_git_confirm "*)
    if [ "{action}" = "explorer_git_confirm" ]; then printf started > "$dir/started"; while [ ! -f "$dir/release" ]; do sleep 0.02; done; fi
    cat "$dir/confirm" ;;
  *) exit 1 ;;
esac
"#
    );
    write_fake_rex_script(root, &body)
}

fn wait_for_path(path: &std::path::Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !path.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(path.exists(), "timed out waiting for {}", path.display());
}

fn menu_registry_with_demo() -> (Registry, tempfile::TempDir, tempfile::TempDir) {
    let (registry, registry_dir) = test_panel_registry();
    let root = tempfile::tempdir().unwrap();
    registry
        .register(root.path(), Some("demo".to_string()))
        .unwrap();
    (registry, registry_dir, root)
}

fn run_project_menu(
    registry: &Registry,
    bin: &std::path::Path,
    project: &str,
    favorite: bool,
) -> NativeMenuCompletion {
    let id = registry
        .list()
        .unwrap()
        .into_iter()
        .find(|entry| entry.name == project)
        .map(|entry| entry.id)
        .unwrap_or_else(uuid::Uuid::nil);
    run_native_menu_job_with_bin(
        registry,
        bin.to_str().unwrap(),
        Some("session:s"),
        NativeMenuJob::Project {
            id,
            project: project.to_string(),
            favorite,
        },
    )
}

#[test]
fn render_never_draws_a_sidebar_menu_box() {
    let model = PanelModel {
        sessions: None,
        projects: vec![PanelProject {
            name: "demo".to_string(),
            favorite: false,
            available: true,
            open: None,
            repos: Vec::new(),
        }],
        selected_name: Some("demo".to_string()),
        selected: None,
        view: PanelView::Terminal,
        files: FileTree::default(),
        git: GitHeader::default(),
        plugin_views: PluginViewPanel::default(),
    };
    let frame = render_panel_frame(&model, false, 60, &HashSet::new());
    assert!(!frame.text.contains("Actions ·"), "{}", frame.text);
    assert!(!frame.text.contains("Remove \"demo\"?"), "{}", frame.text);
    assert!(!frame.text.contains("┌─"), "{}", frame.text);
    let help = render_help_frame(false, 60, None, PanelView::Terminal);
    assert!(help.text.contains("menu for selected row"), "{}", help.text);
}

#[test]
fn project_menu_job_for_target_maps_project_and_repository_rows() {
    let (registry, _registry_dir) = test_panel_registry();
    let root = tempfile::tempdir().unwrap();
    let demo = registry
        .register(root.path(), Some("demo".to_string()))
        .unwrap();
    registry.set_favorite(demo.id, true).unwrap();
    let model = PanelModel {
        sessions: None,
        projects: vec![PanelProject {
            name: "demo".to_string(),
            favorite: true,
            available: true,
            open: None,
            repos: vec![PanelRepo {
                name: "api".to_string(),
                branch: None,
                dirty: None,
                exists: true,
            }],
        }],
        selected_name: None,
        selected: None,
        view: PanelView::Terminal,
        files: FileTree::default(),
        git: GitHeader::default(),
        plugin_views: PluginViewPanel::default(),
    };
    for target in [
        PanelTarget::SelectProject {
            name: "demo".to_string(),
        },
        PanelTarget::ToggleProject {
            name: "demo".to_string(),
        },
        PanelTarget::OpenRepo {
            project: "demo".to_string(),
            repo: "api".to_string(),
        },
    ] {
        assert_eq!(
            project_menu_job_for_target(&target, &model, &registry),
            Some(NativeMenuJob::Project {
                id: demo.id,
                project: "demo".to_string(),
                favorite: true,
            })
        );
    }
    assert_eq!(
        project_menu_job_for_target(&PanelTarget::FileBack, &model, &registry),
        None
    );
}

#[test]
fn project_menu_open_files_and_favorite_flows() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = menu_rex_script(dir.path());
    let _guard = RexBinGuard::set(&script);
    let (registry, _registry_dir, _root) = menu_registry_with_demo();

    std::fs::write(dir.path().join("pick"), r#"{"id":"open"}"#).unwrap();
    let open = run_project_menu(&registry, &script, "demo", false);
    assert_eq!(
        open.effect,
        Some(NativeMenuEffect::Project(ProjectMenuEffect::Open(
            "demo".to_string()
        )))
    );
    assert_eq!(open.notice, None);

    std::fs::write(dir.path().join("pick"), r#"{"id":"open-files"}"#).unwrap();
    let files = run_project_menu(&registry, &script, "demo", false);
    assert_eq!(
        files.effect,
        Some(NativeMenuEffect::Project(ProjectMenuEffect::OpenFiles(
            "demo".to_string()
        )))
    );

    // Favorite writes the registry on the dialog thread and returns the
    // effect; cancelling leaves the flag untouched.
    std::fs::write(dir.path().join("pick"), r#"{"id":"favorite"}"#).unwrap();
    let favorite = run_project_menu(&registry, &script, "demo", false);
    assert_eq!(
        favorite.effect,
        Some(NativeMenuEffect::Project(
            ProjectMenuEffect::ToggleFavorite("demo".to_string())
        ))
    );
    let projects = registry.list().unwrap();
    assert!(projects[0].favorite, "favorite toggled on");
    assert!(dir.path().join("calls").exists());
    let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
    assert!(calls.contains("explorer_pick"), "{calls}");
    assert!(
        calls.contains("Add to Favorites"),
        "favorite label reflects passed state: {calls}"
    );
}

#[test]
fn project_menu_rename_prefills_validates_and_cancels() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = menu_rex_script(dir.path());
    let _guard = RexBinGuard::set(&script);
    let (registry, _registry_dir, _root) = menu_registry_with_demo();

    std::fs::write(dir.path().join("pick"), r#"{"id":"rename"}"#).unwrap();
    std::fs::write(dir.path().join("input"), r#"{"text":"renamed"}"#).unwrap();
    let renamed = run_project_menu(&registry, &script, "demo", false);
    assert_eq!(
        renamed.effect,
        Some(NativeMenuEffect::Project(ProjectMenuEffect::Rename {
            project: "demo".to_string(),
            to: "renamed".to_string(),
        }))
    );
    assert_eq!(registry.list().unwrap()[0].name, "renamed");
    let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
    assert!(calls.contains("explorer_git_input"), "{calls}");
    assert!(calls.contains("\"title\":\"Rename project\""), "{calls}");
    assert!(calls.contains("\"value\":\"demo\""), "{calls}");

    // Same name, blank name, and cancel all change nothing.
    std::fs::write(dir.path().join("input"), r#"{"text":"renamed"}"#).unwrap();
    let same = run_project_menu(&registry, &script, "renamed", false);
    assert_eq!(same.effect, None);
    assert_eq!(same.notice, None);

    std::fs::write(dir.path().join("input"), r#"{"text":"   "}"#).unwrap();
    let blank = run_project_menu(&registry, &script, "renamed", false);
    assert_eq!(blank.effect, None);
    assert_eq!(blank.notice, None);

    std::fs::write(
        dir.path().join("input"),
        r#"{"text":null,"why":"cancelled"}"#,
    )
    .unwrap();
    let cancelled = run_project_menu(&registry, &script, "renamed", false);
    assert_eq!(cancelled.effect, None);
    assert_eq!(cancelled.notice, None);
    assert_eq!(registry.list().unwrap()[0].name, "renamed");
}

#[test]
fn project_menu_remove_requires_danger_confirm_and_cancel_writes_nothing() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = menu_rex_script(dir.path());
    let _guard = RexBinGuard::set(&script);
    let (registry, _registry_dir, _root) = menu_registry_with_demo();

    std::fs::write(dir.path().join("pick"), r#"{"id":"remove"}"#).unwrap();
    std::fs::write(
        dir.path().join("confirm"),
        r#"{"confirmed":false,"why":"cancelled"}"#,
    )
    .unwrap();
    let cancelled = run_project_menu(&registry, &script, "demo", false);
    assert_eq!(cancelled.effect, None);
    assert_eq!(cancelled.notice, None);
    assert_eq!(
        registry.list().unwrap().len(),
        1,
        "cancel keeps the project"
    );

    std::fs::write(dir.path().join("confirm"), r#"{"confirmed":true}"#).unwrap();
    let removed = run_project_menu(&registry, &script, "demo", false);
    assert_eq!(
        removed.effect,
        Some(NativeMenuEffect::Project(ProjectMenuEffect::Remove(
            "demo".to_string()
        )))
    );
    assert!(registry.list().unwrap().is_empty());
    let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
    assert!(calls.contains("explorer_git_confirm"), "{calls}");
    assert!(calls.contains("\"danger\":true"), "{calls}");
    assert!(
        calls.contains("Only the registration is removed; files on disk are not deleted."),
        "{calls}"
    );

    // Cancel item and picker cancel do nothing.
    let (registry, _registry_dir, _root2) = menu_registry_with_demo();
    std::fs::write(dir.path().join("pick"), r#"{"id":"cancel"}"#).unwrap();
    let cancel_item = run_project_menu(&registry, &script, "demo", false);
    assert_eq!(cancel_item.effect, None);
    assert_eq!(registry.list().unwrap().len(), 1);

    std::fs::write(dir.path().join("pick"), r#"{"id":null,"why":"cancelled"}"#).unwrap();
    let cancel_pick = run_project_menu(&registry, &script, "demo", false);
    assert_eq!(cancel_pick.effect, None);
    assert_eq!(registry.list().unwrap().len(), 1);
}

#[test]
fn favorite_choice_is_idempotent_when_another_panel_toggles_it() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = blocking_menu_rex_script(dir.path(), "explorer_pick");
    let _guard = RexBinGuard::set(&script);
    let (registry, _registry_dir, _root) = menu_registry_with_demo();
    let id = registry.list().unwrap()[0].id;
    assert!(!registry.list().unwrap()[0].favorite);
    std::fs::write(dir.path().join("pick"), r#"{"id":"favorite"}"#).unwrap();

    let favorite = std::thread::scope(|scope| {
        let dialog = scope.spawn(|| run_project_menu(&registry, &script, "demo", false));
        wait_for_path(&dir.path().join("started"));
        // Another panel toggles the flag on while the user's dialog is open.
        registry.set_favorite(id, true).unwrap();
        std::fs::write(dir.path().join("release"), "go").unwrap();
        dialog.join().unwrap()
    });
    assert_eq!(
        favorite.effect,
        Some(NativeMenuEffect::Project(
            ProjectMenuEffect::ToggleFavorite("demo".to_string())
        ))
    );
    assert!(
        registry.get(id).unwrap().favorite,
        "the user's choice (add to favorites) is applied, not inverted"
    );
}

#[test]
fn rename_swap_while_dialog_open_acts_on_the_original_project() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = blocking_menu_rex_script(dir.path(), "explorer_git_input");
    let _guard = RexBinGuard::set(&script);
    let (registry, _registry_dir) = test_panel_registry();
    let root_a = tempfile::tempdir().unwrap();
    let root_b = tempfile::tempdir().unwrap();
    let alpha = registry
        .register(root_a.path(), Some("alpha".to_string()))
        .unwrap();
    let beta = registry
        .register(root_b.path(), Some("beta".to_string()))
        .unwrap();
    std::fs::write(dir.path().join("pick"), r#"{"id":"rename"}"#).unwrap();
    std::fs::write(dir.path().join("input"), r#"{"text":"gamma"}"#).unwrap();

    let renamed = std::thread::scope(|scope| {
        let dialog = scope.spawn(|| run_project_menu(&registry, &script, "alpha", false));
        wait_for_path(&dir.path().join("started"));
        // Another panel swaps the names while the rename dialog is open.
        registry.rename(alpha.id, "tmp-alpha").unwrap();
        registry.rename(beta.id, "alpha").unwrap();
        registry.rename(alpha.id, "beta").unwrap();
        std::fs::write(dir.path().join("release"), "go").unwrap();
        dialog.join().unwrap()
    });
    assert_eq!(
        renamed.effect,
        Some(NativeMenuEffect::Project(ProjectMenuEffect::Rename {
            project: "alpha".to_string(),
            to: "gamma".to_string(),
        }))
    );
    assert_eq!(
        registry.get(alpha.id).unwrap().name,
        "gamma",
        "original project renamed by id despite the name swap"
    );
    assert_eq!(registry.get(beta.id).unwrap().name, "alpha");
}

#[test]
fn menu_for_unregistered_project_reports_not_registered() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = blocking_menu_rex_script(dir.path(), "explorer_pick");
    let _guard = RexBinGuard::set(&script);
    let (registry, _registry_dir, _root) = menu_registry_with_demo();
    let id = registry.list().unwrap()[0].id;
    std::fs::write(dir.path().join("pick"), r#"{"id":"favorite"}"#).unwrap();

    let gone = std::thread::scope(|scope| {
        let dialog = scope.spawn(|| run_project_menu(&registry, &script, "demo", false));
        wait_for_path(&dir.path().join("started"));
        registry.remove(id).unwrap();
        std::fs::write(dir.path().join("release"), "go").unwrap();
        dialog.join().unwrap()
    });
    assert_eq!(gone.effect, None);
    assert_eq!(gone.notice.as_deref(), Some("project no longer registered"));
}

#[test]
fn panel_exit_does_not_wait_for_an_open_dialog() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let body = r#"#!/bin/sh
dir=$(dirname "$0")
sleep 30 &
child=$!
printf '%s' "$$" > "$dir/pid.tmp"
mv "$dir/pid.tmp" "$dir/pid"
wait "$child"
"#;
    let script = write_fake_rex_script(dir.path(), body);
    let _guard = RexBinGuard::set(&script);
    let (registry, _registry_dir) = test_panel_registry();
    let (wake_tx, _wake_rx) = std::sync::mpsc::channel();
    let started = std::time::Instant::now();
    std::thread::scope(|scope| {
        let worker = NativeMenuWorker::spawn(
            scope,
            &registry,
            Some("session:s".to_string()),
            wake_tx.clone(),
        );
        assert!(worker.submit(NativeMenuJob::Project {
            id: uuid::Uuid::nil(),
            project: "demo".to_string(),
            favorite: false,
        }));
        wait_for_path(&dir.path().join("pid"));
        // The panel loop has ended: dropping the worker and leaving the scope
        // must kill the in-flight dialog instead of joining for up to 5 min.
        drop(worker);
    });
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "panel exit waited {:?} for an open dialog",
        started.elapsed()
    );
    let pid: i32 = std::fs::read_to_string(dir.path().join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        // SAFETY: signal 0 only probes for the process group's existence.
        let alive = unsafe { libc::kill(-pid, 0) == 0 };
        if !alive {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "dialog child process group {pid} survived panel exit"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn second_menu_request_while_dialog_open_reports_notice() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let body = r#"#!/bin/sh
dir=$(dirname "$0")
printf x >> "$dir/started"
i=0
while [ ! -f "$dir/release" ] && [ "$i" -lt 300 ]; do
  i=$((i + 1))
  sleep 0.02
done
printf '{"id":"cancel"}'
"#;
    let script = write_fake_rex_script(dir.path(), body);
    let _guard = RexBinGuard::set(&script);
    let (registry, _registry_dir, _root) = menu_registry_with_demo();
    let (wake_tx, wake_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let worker = NativeMenuWorker::spawn(
            scope,
            &registry,
            Some("session:s".to_string()),
            wake_tx.clone(),
        );
        let mut dialog = MenuDialogState::new();
        let job = NativeMenuJob::Project {
            id: uuid::Uuid::nil(),
            project: "demo".to_string(),
            favorite: false,
        };
        assert!(dialog.submit(&worker, job.clone()).is_ok());
        let started = dir.path().join("started");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while started.metadata().map(|meta| meta.len()).unwrap_or(0) == 0
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            started.metadata().map(|meta| meta.len()).unwrap_or(0) > 0,
            "dialog never started (dir {})",
            dir.path().display()
        );
        assert_eq!(dialog.submit(&worker, job.clone()), Err(DIALOG_OPEN_NOTICE));
        assert_eq!(
            std::fs::read_to_string(&started).unwrap().len(),
            1,
            "second request never spawns a second dialog"
        );
        std::fs::write(dir.path().join("release"), "go").unwrap();
        match wake_rx.recv_timeout(std::time::Duration::from_secs(30)) {
            Ok(crate::mouse::PanelInput::Wake) => {}
            other => panic!("expected wake, got {other:?}"),
        }
        let done = worker.try_recv().expect("completion");
        assert_eq!(done.effect, None);
        dialog.finish();
        assert!(dialog.submit(&worker, job).is_ok());
    });
}

fn run_worktree_menu(
    registry: &Registry,
    bin: &std::path::Path,
    repo_root: &std::path::Path,
    path: &std::path::Path,
    name: &str,
    removable: bool,
) -> NativeMenuCompletion {
    run_native_menu_job_with_bin(
        registry,
        bin.to_str().unwrap(),
        Some("session:s"),
        NativeMenuJob::Worktree {
            repo_root: repo_root.to_path_buf(),
            path: path.to_path_buf(),
            name: name.to_string(),
            removable,
        },
    )
}

#[test]
fn worktree_menu_job_for_target_maps_row_and_removable() {
    let mut header = panel_git_repo("repo", "main", None, true);
    if let GitHeader::Repository(info) = &mut header {
        info.worktrees = vec![
            git_worktree_fixture("repo", "work", Some("main"), true, 0, 20),
            git_worktree_fixture("feat", "work", Some("feature/x"), false, 0, 10),
            git_worktree_fixture("dirty", "work", Some("dirty"), false, 2, 5),
        ];
    }
    let model = panel_git_model(header);
    assert_eq!(
        worktree_menu_job_for_target(
            &PanelTarget::OpenGitWorktree {
                repo: std::path::PathBuf::from("/work/work/feat"),
            },
            &model
        ),
        Some(NativeMenuJob::Worktree {
            repo_root: std::path::PathBuf::from("/work/repo"),
            path: std::path::PathBuf::from("/work/work/feat"),
            name: "feat".to_string(),
            removable: true,
        })
    );
    assert_eq!(
        worktree_menu_job_for_target(
            &PanelTarget::OpenGitWorktree {
                repo: std::path::PathBuf::from("/work/work/dirty"),
            },
            &model
        ),
        Some(NativeMenuJob::Worktree {
            repo_root: std::path::PathBuf::from("/work/repo"),
            path: std::path::PathBuf::from("/work/work/dirty"),
            name: "dirty".to_string(),
            removable: false,
        })
    );
    assert_eq!(
        worktree_menu_job_for_target(&PanelTarget::FileBack, &model),
        None
    );
}

#[test]
fn worktree_menu_open_remove_copy_and_cancel_paths() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = menu_rex_script(dir.path());
    let _guard = RexBinGuard::set(&script);
    let (registry, _registry_dir) = test_panel_registry();
    let repo_root = std::path::PathBuf::from("/work/repo");
    let path = std::path::PathBuf::from("/work/work/feat");

    std::fs::write(dir.path().join("pick"), r#"{"id":"open-tab"}"#).unwrap();
    let open = run_worktree_menu(&registry, &script, &repo_root, &path, "feat", true);
    assert_eq!(
        open.effect,
        Some(NativeMenuEffect::Worktree(
            WorktreeMenuEffect::OpenInNewTab {
                path: path.clone(),
                name: "feat".to_string(),
            }
        ))
    );
    assert_eq!(open.notice, None);

    std::fs::write(dir.path().join("pick"), r#"{"id":"copy-path"}"#).unwrap();
    let copy = run_worktree_menu(&registry, &script, &repo_root, &path, "feat", true);
    assert_eq!(
        copy.effect,
        Some(NativeMenuEffect::Worktree(WorktreeMenuEffect::CopyPath {
            path: path.clone(),
        }))
    );

    // Remove routes to the workspace pane; the sidebar never writes Git state.
    std::fs::write(dir.path().join("pick"), r#"{"id":"remove"}"#).unwrap();
    let remove = run_worktree_menu(&registry, &script, &repo_root, &path, "feat", true);
    assert_eq!(
        remove.effect,
        Some(NativeMenuEffect::Worktree(WorktreeMenuEffect::Remove {
            repo_root: repo_root.clone(),
            path: path.clone(),
        }))
    );

    // Non-removable worktrees omit Remove… and ignore a remove answer.
    let calls_path = dir.path().join("calls");
    let _ = std::fs::remove_file(&calls_path);
    let ignored = run_worktree_menu(&registry, &script, &repo_root, &path, "feat", false);
    assert_eq!(ignored.effect, None);
    let calls = std::fs::read_to_string(&calls_path).unwrap();
    assert!(calls.contains("Open in new tab"), "{calls}");
    assert!(!calls.contains("Remove…"), "remove omitted: {calls}");

    // Picker cancel and the Cancel item change nothing.
    std::fs::write(dir.path().join("pick"), r#"{"id":"cancel"}"#).unwrap();
    let cancel_item = run_worktree_menu(&registry, &script, &repo_root, &path, "feat", true);
    assert_eq!(cancel_item.effect, None);
    assert_eq!(cancel_item.notice, None);

    std::fs::write(dir.path().join("pick"), r#"{"id":null,"why":"cancelled"}"#).unwrap();
    let cancelled = run_worktree_menu(&registry, &script, &repo_root, &path, "feat", true);
    assert_eq!(cancelled.effect, None);
    assert_eq!(cancelled.notice, None);
}

fn submodule_fixture(
    path: &str,
    state: rex_explorer_core::git::submodule::SubmoduleState,
    dirty: bool,
    not_checked: bool,
) -> rex_explorer_core::git::submodule::SubmoduleEntry {
    use rex_explorer_core::git::repo::Oid;
    use rex_explorer_core::git::submodule::SubmoduleState;
    let recorded = Oid::new(&"a".repeat(40)).unwrap();
    let checked_out = match state {
        SubmoduleState::Uninitialized => None,
        SubmoduleState::Moved => Some(Oid::new(&"b".repeat(40)).unwrap()),
        _ => Some(recorded.clone()),
    };
    rex_explorer_core::git::submodule::SubmoduleEntry {
        path: path.to_string(),
        name: path.to_string(),
        url: None,
        recorded,
        checked_out,
        state,
        dirty,
        not_checked,
        depth: 1,
    }
}

#[test]
fn tab3_submodules_section_hidden_when_none_and_renders_all_states() {
    use rex_explorer_core::git::submodule::SubmoduleState;
    let empty = panel_git_model(panel_git_repo("repo", "main", None, false));
    let empty_frame = render_panel_frame(&empty, false, 60, &HashSet::new());
    let empty_plain = strip_panel_ansi(&empty_frame.text);
    assert!(
        !empty_plain.contains("SUBMODULES"),
        "section hidden with no submodules: {empty_plain}"
    );
    assert!(
        click_for_target(
            &empty_frame,
            &PanelTarget::FoldGit {
                section: "submodules".into(),
            }
        )
        .is_none()
    );

    let mut header = panel_git_repo("repo", "main", None, true);
    if let GitHeader::Repository(info) = &mut header {
        info.submodules = vec![
            submodule_fixture("libs/ok", SubmoduleState::UpToDate, false, false),
            submodule_fixture("libs/dirty", SubmoduleState::UpToDate, true, false),
            submodule_fixture("libs/moved", SubmoduleState::Moved, false, false),
            submodule_fixture("libs/conflict", SubmoduleState::Conflict, false, false),
            submodule_fixture("libs/gone", SubmoduleState::Uninitialized, false, false),
            submodule_fixture("libs/unchecked", SubmoduleState::Uninitialized, false, true),
            submodule_fixture("libs/slow", SubmoduleState::UpToDate, false, true),
        ];
    }
    let model = panel_git_model(header);
    let frame = render_panel_frame(&model, false, 70, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    tab3_assert_heading(&frame, "SUBMODULES", 7, 70);
    for expected in [
        "libs/ok",
        "ok",
        "libs/dirty",
        "dirty",
        "libs/moved",
        "moved",
        "aaaaaaa → bbbbbbb",
        "libs/conflict",
        "conflict",
        "libs/gone",
        "uninitialized",
        "run git submodule update --init",
        "libs/unchecked",
        "libs/slow",
        "not checked",
    ] {
        assert!(plain.contains(expected), "missing {expected:?}: {plain}");
    }
    assert_eq!(
        plain.matches("run git submodule update --init").count(),
        1,
        "init hint must be hidden on not-checked rows: {plain}"
    );

    // Initialized rows open the submodule repo on click and carry a menu
    // target; uninitialized rows only expose the menu target.
    let open = click_for_target(
        &frame,
        &PanelTarget::OpenGitSubmodule {
            repo: std::path::PathBuf::from("/work/repo/libs/ok"),
        },
    )
    .expect("initialized row click target");
    assert_eq!(
        menu_target_at(&frame, open.row, open.col),
        Some(&PanelTarget::SubmoduleMenu {
            repo: std::path::PathBuf::from("/work/repo"),
            path: "libs/ok".into(),
        })
    );
    let gone = click_for_target(
        &frame,
        &PanelTarget::SubmoduleMenu {
            repo: std::path::PathBuf::from("/work/repo"),
            path: "libs/gone".into(),
        },
    )
    .expect("uninitialized row menu target");
    assert_eq!(
        menu_target_at(&frame, gone.row, gone.col),
        Some(&PanelTarget::SubmoduleMenu {
            repo: std::path::PathBuf::from("/work/repo"),
            path: "libs/gone".into(),
        })
    );
    assert!(
        click_for_target(
            &frame,
            &PanelTarget::OpenGitSubmodule {
                repo: std::path::PathBuf::from("/work/repo/libs/gone"),
            }
        )
        .is_none(),
        "uninitialized rows do not open a workspace"
    );
    assert!(
        click_for_target(
            &frame,
            &PanelTarget::FoldGit {
                section: "submodules".into(),
            }
        )
        .is_some(),
        "heading folds the section"
    );

    // Folding hides the rows.
    let folded: HashSet<String> = ["git:submodules".to_string()].into();
    let folded_frame = render_panel_frame(&model, false, 70, &folded);
    let folded_plain = strip_panel_ansi(&folded_frame.text);
    assert!(!folded_plain.contains("libs/ok"), "{folded_plain}");

    for width in [24usize, 34, 48, 70] {
        let narrow = render_panel_frame(&model, false, width, &HashSet::new());
        tab3_assert_fits_and_hits(&narrow, width);
    }
}

#[test]
fn submodule_menu_job_for_target_maps_initialized_and_uninitialized() {
    use rex_explorer_core::git::submodule::SubmoduleState;
    let mut header = panel_git_repo("repo", "main", None, false);
    if let GitHeader::Repository(info) = &mut header {
        info.submodules = vec![
            submodule_fixture("libs/foo", SubmoduleState::UpToDate, false, false),
            submodule_fixture("libs/gone", SubmoduleState::Uninitialized, false, false),
        ];
    }
    let model = panel_git_model(header);
    assert_eq!(
        submodule_menu_job_for_target(
            &PanelTarget::SubmoduleMenu {
                repo: std::path::PathBuf::from("/work/repo"),
                path: "libs/foo".into(),
            },
            &model,
        ),
        Some(NativeMenuJob::Submodule {
            path: std::path::PathBuf::from("/work/repo/libs/foo"),
            name: "foo".into(),
            initialized: true,
        })
    );
    assert_eq!(
        submodule_menu_job_for_target(
            &PanelTarget::SubmoduleMenu {
                repo: std::path::PathBuf::from("/work/repo"),
                path: "libs/gone".into(),
            },
            &model,
        ),
        Some(NativeMenuJob::Submodule {
            path: std::path::PathBuf::from("/work/repo/libs/gone"),
            name: "gone".into(),
            initialized: false,
        })
    );
    assert_eq!(
        submodule_menu_job_for_target(
            &PanelTarget::SubmoduleMenu {
                repo: std::path::PathBuf::from("/other/repo"),
                path: "libs/foo".into(),
            },
            &model,
        ),
        None
    );
    assert_eq!(
        submodule_menu_job_for_target(&PanelTarget::FileBack, &model),
        None
    );
}

#[test]
fn submodule_menu_items_and_effects_for_initialized_and_uninitialized() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = menu_rex_script(dir.path());
    let _guard = RexBinGuard::set(&script);
    let (registry, _registry_dir) = test_panel_registry();
    let path = std::path::PathBuf::from("/work/repo/libs/foo");
    let run = |initialized: bool| {
        run_native_menu_job_with_bin(
            &registry,
            script.to_str().unwrap(),
            Some("session:s"),
            NativeMenuJob::Submodule {
                path: path.clone(),
                name: "foo".into(),
                initialized,
            },
        )
    };

    std::fs::write(dir.path().join("pick"), r#"{"id":"open"}"#).unwrap();
    let open = run(true);
    assert_eq!(
        open.effect,
        Some(NativeMenuEffect::Submodule(
            SubmoduleMenuEffect::OpenInWorkspace { path: path.clone() }
        ))
    );

    std::fs::write(dir.path().join("pick"), r#"{"id":"open-tab"}"#).unwrap();
    let open_tab = run(true);
    assert_eq!(
        open_tab.effect,
        Some(NativeMenuEffect::Submodule(
            SubmoduleMenuEffect::OpenInNewTab {
                path: path.clone(),
                name: "foo".into(),
            }
        ))
    );

    std::fs::write(dir.path().join("pick"), r#"{"id":"copy-path"}"#).unwrap();
    let copy = run(true);
    assert_eq!(
        copy.effect,
        Some(NativeMenuEffect::Submodule(SubmoduleMenuEffect::CopyPath {
            path: path.clone()
        }))
    );

    // Uninitialized rows offer only Copy path: no open entries are sent and
    // an "open" answer is ignored.
    let calls_path = dir.path().join("calls");
    let _ = std::fs::remove_file(&calls_path);
    std::fs::write(dir.path().join("pick"), r#"{"id":"open"}"#).unwrap();
    let ignored = run(false);
    assert_eq!(ignored.effect, None);
    let calls = std::fs::read_to_string(&calls_path).unwrap();
    assert!(calls.contains("Copy path"), "{calls}");
    assert!(!calls.contains("Open in Git workspace"), "{calls}");
    assert!(!calls.contains("Open in new tab"), "{calls}");

    std::fs::write(dir.path().join("pick"), r#"{"id":"copy-path"}"#).unwrap();
    let copy_uninit = run(false);
    assert_eq!(
        copy_uninit.effect,
        Some(NativeMenuEffect::Submodule(SubmoduleMenuEffect::CopyPath {
            path
        }))
    );
}

fn session_row(id: &str, label: &str) -> PanelSession {
    PanelSession {
        label: label.to_string(),
        session_id: id.to_string(),
        current: false,
        tabs: Vec::new(),
    }
}

#[test]
fn leader_wake_polls_and_writes_snapshot_before_returning() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let (script, ls) = fake_rex(dir.path());
    let _guard = RexBinGuard::set(&script);
    let sid = format!("session:leader-test-{}", std::process::id());
    std::fs::write(
        &ls,
        r#"{"sessions":[{"session_id":"session:a","label":"Alpha"}]}"#,
    )
    .unwrap();
    let mut refresh = SessionRefresh::new();
    let first = refresh.sessions(Some(&sid), dir.path()).unwrap();
    assert!(refresh.is_leader());
    assert_eq!(first[0].label, "Alpha");
    assert_eq!(cache_generation(dir.path(), &sid), Some(1));

    std::fs::write(
        &ls,
        r#"{"sessions":[{"session_id":"session:a","label":"Alpha"},{"session_id":"session:b","label":"Beta"}]}"#,
    )
    .unwrap();
    let second = refresh.sessions(Some(&sid), dir.path()).unwrap();
    assert_eq!(second.len(), 2);
    assert_eq!(second[1].label, "Beta");
    assert_eq!(cache_generation(dir.path(), &sid), Some(2));
    let snapshot = read_session_snapshot_struct(dir.path(), &sid).unwrap();
    assert_eq!(snapshot.generation, 2);
    assert!(
        snapshot
            .sessions
            .unwrap()
            .iter()
            .any(|session| session.label == "Beta")
    );
}

#[test]
fn follower_reads_new_generation_after_leader_write() {
    let dir = tempfile::tempdir().unwrap();
    let sid = format!("session:follower-test-{}", std::process::id());
    let lock_path = session_leader_lock_path(&sid).unwrap();
    let _leader = crate::lock::acquire(&lock_path, std::time::Duration::ZERO).unwrap();
    write_session_snapshot(dir.path(), &sid, Some(vec![session_row("session:a", "A")])).unwrap();
    assert_eq!(cache_generation(dir.path(), &sid), Some(1));

    let mut refresh = SessionRefresh::new();
    let first = refresh.sessions(Some(&sid), dir.path()).unwrap();
    assert!(!refresh.is_leader());
    assert_eq!(first[0].label, "A");

    write_session_snapshot(dir.path(), &sid, Some(vec![session_row("session:b", "B")])).unwrap();
    assert_eq!(cache_generation(dir.path(), &sid), Some(2));
    assert!(refresh.poll(Some(&sid), dir.path()));
    let second = refresh.sessions(Some(&sid), dir.path()).unwrap();
    assert_eq!(second[0].label, "B");
}

#[test]
fn generation_increments_without_mtime_change() {
    let dir = tempfile::tempdir().unwrap();
    let sid = format!("session:generation-test-{}", std::process::id());
    write_session_snapshot(dir.path(), &sid, None).unwrap();
    assert_eq!(cache_generation(dir.path(), &sid), Some(1));
    write_session_snapshot(dir.path(), &sid, None).unwrap();
    assert_eq!(cache_generation(dir.path(), &sid), Some(2));
}

#[test]
fn project_file_listing_sorts_recursively_and_skips_hidden_entries() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(root.join("zeta.txt"), "z").unwrap();
    std::fs::write(root.join("alpha.rs"), "a").unwrap();
    std::fs::write(root.join("src/lib.rs"), "l").unwrap();
    std::fs::write(root.join(".hidden"), "h").unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::write(root.join(".git/config"), "c").unwrap();

    let listing = super::files::list_project_files(root, None);
    assert_eq!(
        listing.files,
        vec!["alpha.rs", "src/lib.rs", "zeta.txt"],
        "sorted relative paths, hidden files and hidden directories excluded"
    );
    assert_eq!(listing.total, 3);
    assert!(!listing.truncated);
}

#[test]
fn project_file_listing_filters_case_insensitively() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(root.join("README.md"), "readme").unwrap();
    std::fs::write(root.join("src/lib.rs"), "lib").unwrap();

    let listing = super::files::list_project_files(root, Some("LIB"));
    assert_eq!(listing.files, vec!["src/lib.rs"]);
    assert_eq!(listing.total, 1);

    let empty = super::files::list_project_files(root, Some("  "));
    assert_eq!(empty.files.len(), 2, "blank query means no filter");
}

#[test]
fn project_file_listing_caps_results_and_reports_total() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for name in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(root.join(name), "x").unwrap();
    }
    let listing = super::files::list_project_files_limited(root, None, 2);
    assert_eq!(listing.files, vec!["a.txt", "b.txt"]);
    assert_eq!(listing.total, 3);
    assert!(listing.truncated);
}

#[cfg(unix)]
#[test]
fn project_file_listing_stops_at_a_directory_symlink_cycle() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("a.txt"), "a").unwrap();
    symlink(root, root.join("loop")).unwrap();

    let listing = super::files::list_project_files(root, None);
    assert_eq!(listing.files, vec!["a.txt"]);
}

#[test]
fn block_entries_find_placed_blocks_in_their_window() {
    let json = r#"{"blocks":[
        {"block_id":"b-panel","window_id":"w1","label":"rex-explorer panel","placement":"placed"},
        {"block_id":"b-viewer","window_id":"w1","label":"rex-explorer viewer","placement":"placed"},
        {"block_id":"b-detached","window_id":"w2","label":"rex-explorer viewer","placement":"detached"},
        {"block_id":"b-default","window_id":"w1","label":"shell"}
    ]}"#;
    let entries = parse_block_entries(json).unwrap();
    assert_eq!(
        find_block_window(&entries, "b-panel").as_deref(),
        Some("w1")
    );
    assert_eq!(
        find_block_window(&entries, "b-default").as_deref(),
        Some("w1"),
        "a missing placement defaults to placed"
    );
    assert_eq!(find_block_window(&entries, "b-detached"), None);
    assert_eq!(find_block_window(&entries, "missing"), None);
    assert_eq!(
        find_placed_label_in_window(&entries, "w1", crate::viewer::VIEWER_LABEL).as_deref(),
        Some("b-viewer")
    );
    assert_eq!(
        find_placed_label_in_window(&entries, "w2", crate::viewer::VIEWER_LABEL),
        None,
        "a detached viewer is not reused"
    );
    assert_eq!(
        find_placed_label_in_window(&entries, "w3", crate::viewer::VIEWER_LABEL),
        None
    );
    assert!(parse_block_entries("not json").is_none());
}

#[test]
fn window_parsers_return_window_focus_and_blocks() {
    let json = r#"{
        "active_window_id": "w2",
        "windows": [
            {"window_id":"w1","focused_block_id":"b1","layers":[
                {"blocks":[{"block_id":"b1"},{"block_id":"b2"}]}
            ]},
            {"window_id":"w2","focused_block_id":"b3","layers":[
                {"blocks":[{"block_id":"b3"}]}
            ]}
        ]
    }"#;
    assert_eq!(
        parse_window_for_block(json, "b2"),
        Some((
            "w1".to_string(),
            Some("b1".to_string()),
            vec!["b1".to_string()]
        )),
        "the window containing the block, its focus, and its siblings"
    );
    assert_eq!(
        parse_active_window(json),
        Some((
            "w2".to_string(),
            Some("b3".to_string()),
            vec!["b3".to_string()]
        )),
        "the active window's own blocks"
    );
    let fallback = r#"{"windows":[{"window_id":"w1","layers":[
        {"blocks":[{"block_id":"b1"}]}
    ]}]}"#;
    assert_eq!(
        parse_active_window(fallback),
        Some(("w1".to_string(), None, vec!["b1".to_string()])),
        "a missing active id uses the first window"
    );
    assert!(parse_window_for_block(json, "missing").is_none());
    assert!(parse_active_window("not json").is_none());
}

#[test]
fn window_parsers_ignore_floating_workspace_blocks() {
    let json = r#"{
        "active_window_id": "w1",
        "windows": [{
            "window_id": "w1",
            "focused_block_id": "b-git",
            "layers": [
                {"kind": "tiled", "blocks": [
                    {"block_id": "b-shell"}, {"block_id": "b-panel"}
                ]},
                {"kind": "floating", "blocks": [{"block_id": "b-git"}]}
            ]
        }]
    }"#;
    assert_eq!(
        parse_window_siblings(json, "b-panel"),
        Some((None, vec!["b-shell".to_string()])),
        "a focused floating block is not a terminal sibling"
    );
    assert_eq!(
        parse_active_window(json),
        Some((
            "w1".to_string(),
            None,
            vec!["b-shell".to_string(), "b-panel".to_string()]
        ))
    );
}

#[test]
fn resolve_project_file_accepts_relative_files_and_rejects_escapes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "lib").unwrap();

    let resolved = super::files::resolve_project_file(root, "src/lib.rs").unwrap();
    assert_eq!(resolved, root.join("src/lib.rs"));

    for bad in ["", "../x", "/abs", ".", "src", "src/..", "src/../x"] {
        assert!(
            super::files::resolve_project_file(root, bad).is_err(),
            "{bad:?} must be rejected"
        );
    }
}

#[test]
fn history_usage_formatters_cover_edges() {
    assert_eq!(format_tokens(0), "0");
    assert_eq!(format_tokens(999), "999");
    assert_eq!(format_tokens(1000), "1k");
    assert_eq!(format_tokens(45200), "45.2k");
    assert_eq!(format_tokens(99000), "99k");
    assert_eq!(format_tokens(999_949), "999.9k");
    assert_eq!(format_tokens(999_950), "1M");
    assert_eq!(format_tokens(1_000_000), "1M");
    assert_eq!(format_tokens(146_330_848), "146.3M");
    assert_eq!(format_cost(0.0), "$0.00");
    assert_eq!(format_cost(-1.0), "$0.00");
    assert_eq!(format_cost(f64::NAN), "$0.00");
    assert_eq!(format_cost(f64::INFINITY), "$0.00");
    assert_eq!(format_cost(0.0034), "$0");
    assert_eq!(format_cost(0.01), "$0.01");
    assert_eq!(format_cost(0.0165), "$0.02");
    assert_eq!(format_cost(4.214), "$4.21");
}

// ---------------------------------------------------------------------------
// Tab3: Repository header and RepoStamp-gated refresh.
// ---------------------------------------------------------------------------

fn panel_git_model(header: GitHeader) -> PanelModel {
    let mut model = live_model(Vec::new());
    model.view = PanelView::Git;
    model.git = header;
    model
}

fn panel_git_repo(name: &str, head: &str, upstream: Option<(u32, u32)>, dirty: bool) -> GitHeader {
    let head_kind = if head.starts_with("unborn ") {
        GitHeadKind::Unborn
    } else if head.len() == 7 && head.chars().all(|c| c.is_ascii_hexdigit()) {
        GitHeadKind::Detached
    } else {
        GitHeadKind::Branch
    };
    GitHeader::Repository(GitHeaderInfo {
        root: std::path::PathBuf::from("/work").join(name),
        name: name.to_string(),
        head: head.to_string(),
        head_kind,
        upstream,
        dirty,
        changes: Default::default(),
        commits: Vec::new(),
        branches: Vec::new(),
        worktrees: Vec::new(),
        tags: Vec::new(),
        stashes: Vec::new(),
        submodules: Vec::new(),
        selected_sha: None,
        in_progress: None,
    })
}

#[test]
fn tab3_header_marker_shows_in_progress_operation_and_conflicts() {
    let mut header = panel_git_repo("repo", "main", None, true);
    if let GitHeader::Repository(info) = &mut header {
        info.in_progress = Some(rex_explorer_core::git::in_progress::InProgressKind::CherryPick);
        info.changes.conflicted = 2;
        info.changes.unstaged = 2;
        info.dirty = true;
    }
    let model = panel_git_model(header);
    let frame = render_panel_frame(&model, false, 60, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    assert!(
        plain.contains("Cherry-pick in progress · 2 conflicts"),
        "{plain}"
    );
    let marker_row = frame
        .text
        .lines()
        .position(|line| line.contains("Cherry-pick in progress"))
        .expect("marker row");
    let target = PanelTarget::OpenGit {
        repo: std::path::PathBuf::from("/work/repo"),
    };
    assert_eq!(hit_at(&frame, marker_row, 0), Some(&target));
}

#[test]
fn tab3_renders_repository_header_with_branch_upstream_and_dirty_marker() {
    let header = panel_git_repo("sandx", "feature/x", Some((2, 1)), true);
    let model = panel_git_model(header);
    let frame = render_panel_frame(&model, false, 60, &HashSet::new());
    assert!(frame.text.contains("REPOSITORY"), "{}", frame.text);
    assert!(frame.text.contains("sandx"), "{}", frame.text);
    assert!(frame.text.contains("feature/x"), "{}", frame.text);
    assert!(frame.text.contains("↑2 ↓1"), "{}", frame.text);
    assert!(
        frame.text.contains(crate::panel::render::DIRTY_MARKER),
        "dirty marker missing: {}",
        frame.text
    );
    // The repository row is the click target for the open path.
    let target = PanelTarget::OpenGit {
        repo: std::path::PathBuf::from("/work/sandx"),
    };
    let click = click_for_target(&frame, &target).expect("git header hit");
    assert_eq!(hit_at(&frame, click.row, click.col), Some(&target));
    let plain = strip_panel_ansi(&frame.text);
    assert!(
        plain.contains("Fetch · Pull · Push"),
        "sync link row missing: {plain}"
    );
    for action in [
        crate::git_workspace::render::SyncAction::Fetch,
        crate::git_workspace::render::SyncAction::Pull,
        crate::git_workspace::render::SyncAction::Push,
    ] {
        let sync_target = PanelTarget::OpenGitSync {
            repo: std::path::PathBuf::from("/work/sandx"),
            action,
        };
        let click = click_for_target(&frame, &sync_target)
            .unwrap_or_else(|| panic!("sync link {action:?} missing"));
        assert_eq!(hit_at(&frame, click.row, click.col), Some(&sync_target));
    }
}

#[test]
fn tab3_commits_branches_tags_and_stashes_sections_render_fold_and_click() {
    let now = chrono::Utc::now().timestamp();
    let mut header = panel_git_repo("repo", "main", Some((2, 1)), false);
    if let GitHeader::Repository(info) = &mut header {
        info.commits = (0..25)
            .map(|index| GitCommitRow {
                oid: format!("{index:040x}"),
                subject: format!("subject {index}"),
                author_time: now - 7200,
                graph: if index == 0 {
                    "│ │ │ │ … ".to_string()
                } else {
                    "●         ".to_string()
                },
                graph_lanes: Vec::new(),
            })
            .collect();
        info.branches = vec![
            GitBranchRow {
                name: "main".into(),
                oid: "a".repeat(40),
                current: true,
                remote: false,
                upstream: Some((2, 1)),
                commit_time: 300,
            },
            GitBranchRow {
                name: "origin/main".into(),
                oid: "b".repeat(40),
                current: false,
                remote: true,
                upstream: None,
                commit_time: 200,
            },
        ];
        info.tags = vec![GitTagRow {
            name: "v1.0".into(),
            oid: "c".repeat(40),
            time: 100,
        }];
        info.stashes = vec![GitStashRow {
            name: "stash@{0}".into(),
            index: 0,
            sha: "d".repeat(40),
            subject: "wip stash".into(),
            author_time: now - 3600,
        }];
    }
    let model = panel_git_model(header);
    let collapsed = HashSet::new();
    let frame = render_panel_frame(&model, false, 60, &collapsed);
    let plain = strip_panel_ansi(&frame.text);
    assert!(plain.contains("COMMITS"), "{plain}");
    assert!(plain.contains("BRANCHES"), "{plain}");
    assert!(plain.contains("TAGS"), "{plain}");
    assert!(plain.contains("STASHES"), "{plain}");
    assert!(plain.contains("│ │ │ │ …"), "compact graph: {plain}");
    assert!(plain.contains("subject 0"), "{plain}");
    assert!(plain.contains("subject 4"), "{plain}");
    assert!(!plain.contains("subject 5"), "5-row preview: {plain}");
    assert!(plain.contains("+15 more in graph ›"), "{plain}");
    assert!(!plain.contains("subject 20"), "capped at 20: {plain}");
    tab3_assert_heading(&frame, "COMMITS", 20, 60);
    assert!(plain.contains("2h"), "rel-time shown when wide: {plain}");
    assert!(
        !plain.contains("Open graph ›"),
        "no separate Open graph row: {plain}"
    );
    assert!(
        plain.contains("origin/main"),
        "branches preview open by default: {plain}"
    );
    assert!(
        plain.contains("v1.0"),
        "tags preview open by default: {plain}"
    );
    assert!(!plain.contains("wip stash"), "stashes folded by default");

    let commit_target = PanelTarget::OpenGitCommit {
        repo: std::path::PathBuf::from("/work/repo"),
        oid: format!("{:040x}", 0),
    };
    let click = click_for_target(&frame, &commit_target).expect("commit row hit");
    assert_eq!(hit_at(&frame, click.row, click.col), Some(&commit_target));
    let graph_target = PanelTarget::OpenGitGraph {
        repo: std::path::PathBuf::from("/work/repo"),
    };
    let click = click_for_target(&frame, &graph_target).expect("open graph hit");
    assert_eq!(hit_at(&frame, click.row, click.col), Some(&graph_target));
    for section in ["commits", "branches", "tags", "stashes"] {
        let target = PanelTarget::FoldGit {
            section: section.to_string(),
        };
        let click = click_for_target(&frame, &target).unwrap_or_else(|| panic!("fold {section}"));
        assert_eq!(hit_at(&frame, click.row, click.col), Some(&target));
    }

    // Unfold stashes (presence in the set = open; branches/tags are open
    // by default and fold when present). The dropped commits expand state
    // has no effect.
    let mut expanded = HashSet::new();
    expanded.insert("git:stashes".to_string());
    expanded.insert("git:commits:all".to_string());
    let frame = render_panel_frame(&model, false, 60, &expanded);
    let plain = strip_panel_ansi(&frame.text);
    assert!(
        !plain.contains("subject 5"),
        "still a 5-row preview: {plain}"
    );
    assert!(plain.contains("+15 more in graph ›"), "{plain}");
    assert!(!plain.contains("◂ show less"), "{plain}");
    tab3_assert_heading(&frame, "COMMITS", 20, 60);
    let graph_target = PanelTarget::OpenGitGraph {
        repo: std::path::PathBuf::from("/work/repo"),
    };
    let graph_click = click_for_target(&frame, &graph_target).expect("open graph hit");
    assert_eq!(
        hit_at(&frame, graph_click.row, graph_click.col),
        Some(&graph_target)
    );
    let last_commit_row = frame
        .text
        .split('\n')
        .position(|line| line.contains("subject 4"))
        .expect("last preview commit row");
    assert!(
        graph_click.row > last_commit_row,
        "tail graph row is last in COMMITS"
    );
    assert!(plain.contains("● main  ↑2 ↓1"), "{plain}");
    assert!(plain.contains("origin/main"), "{plain}");
    assert!(plain.contains("v1.0  ccccccc"), "{plain}");
    assert!(plain.contains("stash@{0}  wip stash  1h"), "{plain}");
    let origin_target = PanelTarget::OpenGitCommit {
        repo: std::path::PathBuf::from("/work/repo"),
        oid: "b".repeat(40),
    };
    let click = click_for_target(&frame, &origin_target).expect("remote branch hit");
    assert_eq!(hit_at(&frame, click.row, click.col), Some(&origin_target));
    let tag_target = PanelTarget::OpenGitCommit {
        repo: std::path::PathBuf::from("/work/repo"),
        oid: "c".repeat(40),
    };
    let click = click_for_target(&frame, &tag_target).expect("tag hit");
    assert_eq!(hit_at(&frame, click.row, click.col), Some(&tag_target));
    assert_eq!(
        menu_target_at(&frame, click.row, click.col),
        Some(&PanelTarget::TagMenu {
            repo: std::path::PathBuf::from("/work/repo"),
            name: "v1.0".to_string(),
            oid: "c".repeat(40),
        })
    );
    let stash_row = frame
        .text
        .split('\n')
        .position(|line| line.contains("stash@{0}"))
        .expect("stash row");
    let stash_target = PanelTarget::OpenGitStash {
        repo: std::path::PathBuf::from("/work/repo"),
        index: 0,
        sha: "d".repeat(40),
    };
    assert_eq!(hit_at(&frame, stash_row, 0), Some(&stash_target));
    assert_eq!(
        menu_target_at(&frame, stash_row, 0),
        Some(&PanelTarget::StashMenu {
            repo: std::path::PathBuf::from("/work/repo"),
            index: 0,
            sha: "d".repeat(40),
        })
    );

    // Folded COMMITS/BRANCHES/TAGS hide their rows but keep headings.
    let folded = HashSet::from([
        "git:commits".to_string(),
        "git:branches".to_string(),
        "git:tags".to_string(),
    ]);
    let frame = render_panel_frame(&model, false, 60, &folded);
    let plain = strip_panel_ansi(&frame.text);
    assert!(!plain.contains("subject 0"), "{plain}");
    assert!(!plain.contains("+15 more in graph ›"), "{plain}");
    assert!(!plain.contains("◂ show less"), "{plain}");
    assert!(!plain.contains("open graph ›"), "{plain}");
    assert!(!plain.contains("origin/main"), "{plain}");
    assert!(!plain.contains("v1.0"), "{plain}");
    assert!(plain.contains("BRANCHES"), "{plain}");
    assert!(plain.contains("TAGS"), "{plain}");

    // Narrow hides rel-time below 26 columns.
    let narrow = render_panel_frame(&model, false, 24, &collapsed);
    let row = narrow
        .text
        .split('\n')
        .find(|line| line.contains("subject 0"))
        .expect("narrow commit row");
    assert!(!row.contains("2h"), "rel-time hidden when narrow: {row:?}");
}

fn git_commit_fixture(index: usize) -> GitCommitRow {
    let graph = match index % 3 {
        0 => "●         ",
        1 => "│ ●       ",
        _ => "│ │ ●     ",
    };
    GitCommitRow {
        oid: format!("{index:040x}"),
        subject: format!("commit {index}"),
        author_time: 1_700_000_000 - index as i64,
        graph: graph.to_string(),
        graph_lanes: Vec::new(),
    }
}

#[test]
fn tab3_commits_preview_tail_opens_graph_fold_and_widths() {
    let graph_target = PanelTarget::OpenGitGraph {
        repo: std::path::PathBuf::from("/work/repo"),
    };
    let more_commits = PanelTarget::MoreGit {
        section: "commits".into(),
    };
    for total in [0usize, 3, 5] {
        let mut header = panel_git_repo("repo", "main", None, false);
        if let GitHeader::Repository(info) = &mut header {
            info.commits = (0..total).map(git_commit_fixture).collect();
        }
        let model = panel_git_model(header);
        let frame = render_panel_frame(&model, false, 60, &HashSet::new());
        let plain = strip_panel_ansi(&frame.text);
        tab3_assert_heading(&frame, "COMMITS", total, 60);
        for index in 0..total {
            assert!(
                plain.contains(&format!("commit {index}")),
                "total {total} misses {index}: {plain}"
            );
        }
        assert!(!plain.contains("more"), "no +N more at {total}: {plain}");
        assert!(
            !plain.contains("show less"),
            "no show less at {total}: {plain}"
        );
        assert!(plain.contains("open graph ›"), "total {total}: {plain}");
        assert!(
            click_for_target(&frame, &more_commits).is_none(),
            "commits have no MoreGit toggle at {total}"
        );
        let click = click_for_target(&frame, &graph_target).expect("open graph hit");
        assert_eq!(hit_at(&frame, click.row, click.col), Some(&graph_target));
        for index in 0..total {
            let target = PanelTarget::OpenGitCommit {
                repo: std::path::PathBuf::from("/work/repo"),
                oid: format!("{index:040x}"),
            };
            let click = click_for_target(&frame, &target).expect("commit row hit");
            assert_eq!(hit_at(&frame, click.row, click.col), Some(&target));
        }
    }

    for total in [6usize, 20, 25] {
        let mut header = panel_git_repo("repo", "main", None, false);
        if let GitHeader::Repository(info) = &mut header {
            info.commits = (0..total).map(git_commit_fixture).collect();
        }
        let model = panel_git_model(header);
        let loaded = total.min(20);
        let collapsed = HashSet::new();
        let frame = render_panel_frame(&model, false, 60, &collapsed);
        let plain = strip_panel_ansi(&frame.text);
        tab3_assert_heading(&frame, "COMMITS", loaded, 60);
        for index in 0..5 {
            assert!(
                plain.contains(&format!("commit {index}")),
                "total {total} misses {index}: {plain}"
            );
        }
        assert!(
            !plain.contains("commit 5"),
            "preview stops at 5 for {total}: {plain}"
        );
        let hidden = loaded - 5;
        let tail = format!("+{hidden} more in graph ›");
        assert!(plain.contains(&tail), "total {total}: {plain}");
        assert!(!plain.contains("show less"), "{plain}");
        assert!(
            click_for_target(&frame, &more_commits).is_none(),
            "commits have no MoreGit toggle for {total}"
        );
        let graph_click = click_for_target(&frame, &graph_target).expect("tail graph hit");
        assert_eq!(
            hit_at(&frame, graph_click.row, graph_click.col),
            Some(&graph_target)
        );
        let tail_line = plain.lines().nth(graph_click.row).expect("tail row");
        assert!(tail_line.contains(&tail), "tail row: {tail_line:?}");
        let last_commit_row = plain
            .lines()
            .position(|line| line.contains("commit 4"))
            .expect("last preview commit row");
        assert!(
            graph_click.row > last_commit_row,
            "tail row follows the 5 preview commits for {total}"
        );
        for index in 0..5 {
            let target = PanelTarget::OpenGitCommit {
                repo: std::path::PathBuf::from("/work/repo"),
                oid: format!("{index:040x}"),
            };
            let click = click_for_target(&frame, &target).expect("commit row hit");
            assert_eq!(hit_at(&frame, click.row, click.col), Some(&target));
        }

        // Fold: heading stays, rows and tail hidden.
        let folded = HashSet::from(["git:commits".to_string()]);
        let frame = render_panel_frame(&model, false, 60, &folded);
        let plain = strip_panel_ansi(&frame.text);
        tab3_assert_heading(&frame, "COMMITS", loaded, 60);
        assert!(!plain.contains("commit 0"), "{plain}");
        assert!(!plain.contains("more in graph"), "{plain}");
        assert!(!plain.contains("show less"), "{plain}");
        assert!(!plain.contains("open graph ›"), "{plain}");
    }

    // Width tiers for the tail row at 20 loaded commits (+15 hidden).
    let mut header = panel_git_repo("repo", "main", None, false);
    if let GitHeader::Repository(info) = &mut header {
        info.commits = (0..20).map(git_commit_fixture).collect();
    }
    let model = panel_git_model(header);
    for (width, expected) in [
        (48usize, "+15 more in graph ›"),
        (34, "+15 more in graph ›"),
        (24, "+15 in graph ›"),
        (20, "+15 ›"),
    ] {
        let frame = render_panel_frame(&model, false, width, &HashSet::new());
        let plain = strip_panel_ansi(&frame.text);
        assert!(
            plain.contains(expected),
            "width {width} misses {expected:?}: {plain}"
        );
        let click = click_for_target(&frame, &graph_target)
            .unwrap_or_else(|| panic!("tail graph hit at width {width}"));
        assert_eq!(hit_at(&frame, click.row, click.col), Some(&graph_target));
        let tail_line = plain.lines().nth(click.row).unwrap();
        assert!(
            crate::render::visible_len(tail_line) <= width,
            "tail exceeds width {width}: {tail_line:?}"
        );
        if width >= 24 {
            tab3_assert_fits_and_hits(&frame, width);
        }
    }
}

#[test]
fn tab3_git_view_clips_to_pane_height_and_scrolls_with_hits() {
    let now = chrono::Utc::now().timestamp();
    let mut header = panel_git_repo("repo", "main", Some((2, 1)), false);
    if let GitHeader::Repository(info) = &mut header {
        info.commits = (0..25)
            .map(|index| GitCommitRow {
                oid: format!("{index:040x}"),
                subject: format!("subject {index}"),
                author_time: now - 7200,
                graph: "●         ".to_string(),
                graph_lanes: Vec::new(),
            })
            .collect();
    }
    let model = panel_git_model(header);
    let collapsed = HashSet::new();
    let full = render_panel_frame_with(&model, false, 60, None, &collapsed, &Default::default(), 0);
    let full_lines: Vec<&str> = full.text.lines().collect();
    assert!(full_lines.len() > 20, "fixture is taller than a short pane");

    for height in [8usize, 10, 14] {
        let top = render_panel_frame_with(
            &model,
            false,
            60,
            Some(height),
            &collapsed,
            &Default::default(),
            0,
        );
        let top_lines: Vec<&str> = top.text.lines().collect();
        assert!(
            top_lines.len() <= height,
            "frame must not exceed pane height {height}: {} lines",
            top_lines.len()
        );
        assert!(
            top_lines[0].starts_with(full_lines[0].trim_end()),
            "toolbar stays at line 0"
        );
        assert!(
            top.max_scroll > 0,
            "content taller than {height} rows must be scrollable"
        );
        assert!(
            matches!(hit_at(&top, 0, 1), Some(&PanelTarget::Toolbar { .. })),
            "toolbar hit stays on line 0"
        );
        assert_eq!(top_lines[2], full_lines[2], "top starts at first row");
    }

    let height = 14;
    let top = render_panel_frame_with(
        &model,
        false,
        60,
        Some(height),
        &collapsed,
        &Default::default(),
        0,
    );
    let scrolled = render_panel_frame_with(
        &model,
        false,
        60,
        Some(height),
        &collapsed,
        &Default::default(),
        3,
    );
    let full_target = PanelTarget::OpenGitCommit {
        repo: std::path::PathBuf::from("/work/repo"),
        oid: format!("{:040x}", 1),
    };
    let top_hit = top
        .hits
        .iter()
        .find(|hit| hit.target == full_target)
        .expect("visible commit hit");
    let moved = scrolled
        .hits
        .iter()
        .find(|hit| hit.target == full_target)
        .expect("same commit still visible after scrolling 3 rows");
    assert_eq!(moved.row + 3, top_hit.row, "hit row follows scroll");
    assert_eq!(
        hit_at(&scrolled, moved.row, 0),
        Some(&full_target),
        "hit maps to its scrolled row"
    );
    let scrolled_lines: Vec<&str> = scrolled.text.lines().collect();
    assert_eq!(
        scrolled_lines[moved.row], full_lines[top_hit.row],
        "rendered row and hit agree after scrolling"
    );
    assert!(
        scrolled_lines[0].contains('\u{e702}'),
        "toolbar row stays on line 0 after scrolling"
    );
    assert!(
        scrolled.hits.iter().all(|hit| hit.row < height),
        "no hit outside the pane"
    );
}

#[test]
fn tab3_header_omits_upstream_arrows_and_marker_when_absent() {
    let model = panel_git_model(panel_git_repo("clean", "main", None, false));
    let frame = render_panel_frame(&model, false, 60, &HashSet::new());
    assert!(frame.text.contains("clean"), "{}", frame.text);
    assert!(frame.text.contains("main"), "{}", frame.text);
    assert!(!frame.text.contains('↑'), "{}", frame.text);
    assert!(
        !frame.text.contains(crate::panel::render::DIRTY_MARKER),
        "{}",
        frame.text
    );
}

#[test]
fn tab3_header_renders_detached_and_unborn_labels() {
    let detached = panel_git_model(panel_git_repo("repo", "abc1234", None, false));
    let text = render_panel_frame(&detached, false, 60, &HashSet::new()).text;
    assert!(text.contains("abc1234"), "{text}");

    let unborn = panel_git_model(panel_git_repo("repo", "unborn main", None, false));
    let text = render_panel_frame(&unborn, false, 60, &HashSet::new()).text;
    assert!(text.contains("main (no commits)"), "{text}");
}

fn tab3_assert_fits_and_hits(frame: &PanelFrame, width: usize) {
    for line in frame.text.lines() {
        assert!(
            crate::render::visible_len(line) <= width,
            "row exceeds {width}: {line:?}"
        );
    }
    for hit in &frame.hits {
        let col = hit.cols.map(|(start, _)| start).unwrap_or(0);
        assert_eq!(
            hit_at(frame, hit.row, col),
            Some(&hit.target),
            "hit mismatch at row {} col {} target {:?}",
            hit.row,
            col,
            hit.target
        );
    }
}

fn tab3_assert_heading(frame: &PanelFrame, name: &str, count: usize, width: usize) {
    let expected = crate::panel::render::with_meta(
        false,
        crate::panel::render::section_header(false, name),
        &count.to_string(),
        width,
    );
    assert!(
        frame.text.lines().any(|line| line == expected),
        "missing heading {name} {count} at width {width}:\n{}",
        frame.text
    );
}

fn tab3_repo_with_everything() -> GitHeader {
    let now = chrono::Utc::now().timestamp();
    let mut header = panel_git_repo("rex-explorer", "main", Some((1, 2)), true);
    if let GitHeader::Repository(info) = &mut header {
        info.changes = GitChangesSummary {
            staged: 2,
            unstaged: 1,
            untracked: 1,
            conflicted: 1,
            files: vec![
                GitChangeRow {
                    side: GitChangeSide::Staged,
                    kind: 'A',
                    path: "staged.txt".into(),
                    old_path: None,
                    additions: Some(1),
                    deletions: None,
                    binary: false,
                },
                GitChangeRow {
                    side: GitChangeSide::Staged,
                    kind: 'M',
                    path: "assets/logo.png".into(),
                    old_path: None,
                    additions: None,
                    deletions: None,
                    binary: true,
                },
                GitChangeRow {
                    side: GitChangeSide::Unstaged,
                    kind: 'M',
                    path: "f1".into(),
                    old_path: None,
                    additions: Some(1),
                    deletions: Some(0),
                    binary: false,
                },
                GitChangeRow {
                    side: GitChangeSide::Untracked,
                    kind: '?',
                    path: "untracked.txt".into(),
                    old_path: None,
                    additions: None,
                    deletions: None,
                    binary: false,
                },
                GitChangeRow {
                    side: GitChangeSide::Conflicted,
                    kind: 'U',
                    path: "conflict.txt".into(),
                    old_path: None,
                    additions: None,
                    deletions: None,
                    binary: false,
                },
            ],
            selected_file: None,
            selected_side: None,
        };
        info.commits = vec![
            GitCommitRow {
                oid: "1".repeat(40),
                subject: "feat: gitlens-like colors for every tab".into(),
                author_time: now - 5 * 60,
                graph: "◉ ".into(),
                graph_lanes: vec![Some(0), None],
            },
            GitCommitRow {
                oid: "2".repeat(40),
                subject: "fix: drop old-frame drag events when a layer move lands".into(),
                author_time: now - 18 * 60,
                graph: "● ".into(),
                graph_lanes: vec![Some(0), None],
            },
            GitCommitRow {
                oid: "3".repeat(40),
                subject: "merge feature".into(),
                author_time: now - 2 * 3600,
                graph: "├─╮ ".into(),
                graph_lanes: vec![Some(0), Some(0), Some(1), None],
            },
        ];
        info.branches = vec![
            GitBranchRow {
                name: "main".into(),
                oid: "a".repeat(40),
                current: true,
                remote: false,
                upstream: Some((1, 2)),
                commit_time: 300,
            },
            GitBranchRow {
                name: "origin/main".into(),
                oid: "b".repeat(40),
                current: false,
                remote: true,
                upstream: None,
                commit_time: 200,
            },
        ];
        info.tags = vec![GitTagRow {
            name: "v1.0".into(),
            oid: "c".repeat(40),
            time: 100,
        }];
        info.stashes = vec![GitStashRow {
            name: "stash@{0}".into(),
            index: 0,
            sha: "d".repeat(40),
            subject: "wip stash".into(),
            author_time: now - 3600,
        }];
    }
    header
}

#[test]
fn tab3_layout_dirty_repo_groups_stats_and_commit_times() {
    let model = panel_git_model(tab3_repo_with_everything());
    let rels = ["5m", "18m", "2h"];
    let oids: Vec<String> = (1..=3).map(|n| n.to_string().repeat(40)).collect();
    for width in [24usize, 34, 48] {
        let frame = render_panel_frame(&model, false, width, &HashSet::new());
        let plain = strip_panel_ansi(&frame.text);
        tab3_assert_heading(&frame, "CHANGES", 5, width);
        tab3_assert_heading(&frame, "COMMITS", 3, width);
        tab3_assert_heading(&frame, "BRANCHES", 2, width);
        tab3_assert_heading(&frame, "TAGS", 1, width);
        tab3_assert_heading(&frame, "STASHES", 1, width);
        for group in ["  Staged", "  Unstaged", "  Untracked", "  Conflicted"] {
            assert!(
                plain.contains(group),
                "missing {group:?} at {width}:\n{plain}"
            );
        }
        assert!(plain.contains("+1"), "staged stats at {width}:\n{plain}");
        assert!(plain.contains("bin"), "binary stats at {width}:\n{plain}");
        assert!(
            plain.contains("+1 −0"),
            "unstaged stats at {width}:\n{plain}"
        );
        let untracked_row = plain
            .lines()
            .find(|line| line.contains("untracked.txt"))
            .expect("untracked row");
        assert!(
            !untracked_row.contains('+') && !untracked_row.contains("bin"),
            "untracked row has no stats: {untracked_row:?}"
        );
        let branch_line = plain
            .lines()
            .find(|line| line.contains("  main"))
            .expect("branch line");
        if width >= 34 {
            assert!(
                branch_line.contains("● 5 changes"),
                "dirty changes count at {width}: {branch_line:?}"
            );
        } else {
            assert!(
                !branch_line.contains("changes"),
                "changes dropped before branch at {width}: {branch_line:?}"
            );
            assert!(branch_line.contains("main"), "{branch_line:?}");
        }
        assert!(branch_line.contains("↑1 ↓2"), "{branch_line:?}");
        let lines: Vec<&str> = plain.lines().collect();
        for (oid, rel) in oids.iter().zip(rels) {
            let target = PanelTarget::OpenGitCommit {
                repo: std::path::PathBuf::from("/work/rex-explorer"),
                oid: oid.clone(),
            };
            let hit = click_for_target(&frame, &target).expect("commit hit");
            let line = lines[hit.row];
            if width >= 26 {
                assert!(
                    line.ends_with(rel),
                    "commit row at {width} must end with {rel}: {line:?}"
                );
            } else {
                assert!(
                    !line.ends_with(rel),
                    "time column dropped below 26 at {width}: {line:?}"
                );
            }
        }
        assert!(plain.contains("open graph ›"), "{plain}");
        tab3_assert_fits_and_hits(&frame, width);
    }
}

#[test]
fn tab3_layout_clean_repo_and_folded_counts() {
    let clean = panel_git_model(panel_git_repo("rex-explorer", "main", Some((0, 0)), false));
    for width in [24usize, 34, 48] {
        let frame = render_panel_frame(&clean, false, width, &HashSet::new());
        let plain = strip_panel_ansi(&frame.text);
        assert!(plain.contains("working tree clean"), "{plain}");
        assert!(!plain.contains("Staged 0"), "{plain}");
        assert!(!plain.contains('↑'), "zero upstream hidden: {plain}");
        assert!(
            !plain.contains(crate::panel::render::DIRTY_MARKER),
            "clean tree has no dirty marker: {plain}"
        );
        for (name, count) in [
            ("CHANGES", 0),
            ("COMMITS", 0),
            ("BRANCHES", 0),
            ("TAGS", 0),
            ("STASHES", 0),
        ] {
            tab3_assert_heading(&frame, name, count, width);
        }
        tab3_assert_fits_and_hits(&frame, width);
    }

    let model = panel_git_model(tab3_repo_with_everything());
    let collapsed: HashSet<String> = ["git:changes".to_string(), "git:commits".to_string()].into();
    for width in [24usize, 34, 48] {
        let frame = render_panel_frame(&model, false, width, &collapsed);
        let plain = strip_panel_ansi(&frame.text);
        for (name, count) in [
            ("CHANGES", 5),
            ("COMMITS", 3),
            ("BRANCHES", 2),
            ("TAGS", 1),
            ("STASHES", 1),
        ] {
            tab3_assert_heading(&frame, name, count, width);
        }
        assert!(
            !plain.contains("  Staged"),
            "folded changes hides groups: {plain}"
        );
        assert!(
            !plain.contains("gitlens"),
            "folded commits hides rows: {plain}"
        );
        assert!(
            !plain.contains("open graph"),
            "folded commits hides open graph: {plain}"
        );
        tab3_assert_fits_and_hits(&frame, width);
    }
}

#[test]
fn tab3_layout_caps_ten_file_rows_and_links_more_to_changes() {
    let mut header = panel_git_repo("repo", "main", None, true);
    if let GitHeader::Repository(info) = &mut header {
        info.changes = GitChangesSummary {
            staged: 12,
            unstaged: 0,
            untracked: 0,
            conflicted: 0,
            files: (0..12)
                .map(|index| GitChangeRow {
                    side: GitChangeSide::Staged,
                    kind: 'M',
                    path: format!("f{index}.txt"),
                    old_path: None,
                    additions: Some(10),
                    deletions: Some(2),
                    binary: false,
                })
                .collect(),
            selected_file: None,
            selected_side: None,
        };
    }
    let model = panel_git_model(header);
    for width in [24usize, 34, 48] {
        let frame = render_panel_frame(&model, false, width, &HashSet::new());
        let plain = strip_panel_ansi(&frame.text);
        tab3_assert_heading(&frame, "CHANGES", 12, width);
        assert!(plain.contains("f0.txt"), "{plain}");
        assert!(plain.contains("f9.txt"), "{plain}");
        assert!(!plain.contains("f10.txt"), "cap is 10 rows: {plain}");
        assert!(plain.contains("+2 more"), "{plain}");
        let more_row = plain
            .lines()
            .position(|line| line.contains("+2 more"))
            .expect("more row");
        let changes_target = PanelTarget::OpenGit {
            repo: std::path::PathBuf::from("/work/repo"),
        };
        assert_eq!(hit_at(&frame, more_row, 0), Some(&changes_target));
        tab3_assert_fits_and_hits(&frame, width);
    }
}

#[test]
fn tab3_layout_detached_and_unborn_head_lines() {
    for width in [24usize, 34, 48] {
        let detached = panel_git_model(panel_git_repo("repo", "abc1234", None, false));
        let frame = render_panel_frame(&detached, false, width, &HashSet::new());
        let plain = strip_panel_ansi(&frame.text);
        assert!(plain.contains("  abc1234"), "{plain}");
        tab3_assert_fits_and_hits(&frame, width);

        let unborn = panel_git_model(panel_git_repo("repo", "unborn main", None, false));
        let frame = render_panel_frame(&unborn, false, width, &HashSet::new());
        let plain = strip_panel_ansi(&frame.text);
        assert!(plain.contains("  main (no commits)"), "{plain}");
        assert!(!plain.contains("unborn"), "{plain}");
        tab3_assert_fits_and_hits(&frame, width);
    }
    let detached = panel_git_model(panel_git_repo("repo", "abc1234", None, false));
    let frame = render_panel_frame_with_logos(
        &detached,
        true,
        34,
        None,
        &HashSet::new(),
        &HashMap::new(),
        0,
        false,
        &crate::history::HistoryFeed::default(),
        crate::git_palette::Palette::new(crate::git_palette::ColorDepth::TrueColor),
    );
    assert!(
        frame
            .text
            .contains("\x1b[38;2;120;170;255m  abc1234\x1b[0m"),
        "detached SHA painted in SHA color: {:?}",
        frame.text
    );
}

#[test]
fn tab3_non_repo_shows_a_dim_note_and_no_click_target() {
    let model = panel_git_model(GitHeader::NotRepository);
    let frame = render_panel_frame(&model, false, 60, &HashSet::new());
    assert!(
        frame.text.contains("not a git repository"),
        "{}",
        frame.text
    );
    assert!(
        !frame
            .hits
            .iter()
            .any(|hit| matches!(hit.target, PanelTarget::OpenGit { .. })),
        "non-repo header must not be clickable"
    );
}

#[test]
fn tab3_changes_section_counts_cap_clicks_fold_and_highlight() {
    let mut header = panel_git_repo("repo", "main", None, true);
    let files: Vec<GitChangeRow> = (0..12)
        .map(|index| GitChangeRow {
            side: if index == 0 {
                GitChangeSide::Staged
            } else {
                GitChangeSide::Untracked
            },
            kind: if index == 0 { 'M' } else { '?' },
            path: format!("f{index}.txt"),
            old_path: None,
            additions: if index == 0 { Some(1) } else { None },
            deletions: if index == 0 { Some(0) } else { None },
            binary: false,
        })
        .collect();
    if let GitHeader::Repository(info) = &mut header {
        info.changes = GitChangesSummary {
            staged: 1,
            unstaged: 2,
            untracked: 1,
            conflicted: 0,
            files,
            selected_file: Some("f1.txt".into()),
            selected_side: Some(GitChangeSide::Untracked),
        };
    }
    let model = panel_git_model(header);
    let frame = render_panel_frame(&model, true, 60, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    let changes_heading = crate::panel::render::with_meta(
        false,
        crate::panel::render::section_header(false, "CHANGES"),
        "4",
        60,
    );
    assert!(plain.lines().any(|line| line == changes_heading), "{plain}");
    assert!(!plain.contains("Staged 1"), "no counts line: {plain}");
    assert!(plain.contains("  Staged"), "{plain}");
    assert!(plain.contains("  Unstaged"), "{plain}");
    assert!(plain.contains("  Untracked"), "{plain}");
    assert!(plain.contains("f0.txt"), "{plain}");
    assert!(plain.contains("f9.txt"), "{plain}");
    assert!(!plain.contains("f10.txt"), "10-file cap: {plain}");
    // Highlight the workspace state file's selected_file (bold).
    let selected_line = plain
        .lines()
        .find(|line| line.contains("f1.txt"))
        .expect("f1 row");
    assert!(selected_line.contains("f1.txt"));
    let raw_selected = frame
        .text
        .lines()
        .find(|line| strip_panel_ansi(line).contains("f1.txt"))
        .unwrap();
    assert!(
        raw_selected.contains("\x1b[1m"),
        "selected row bold: {raw_selected:?}"
    );

    // Click targets: file row opens File Diff with its side; title opens
    // Changes; the marker toggles the fold.
    let file_target = PanelTarget::OpenGitFile {
        repo: std::path::PathBuf::from("/work/repo"),
        path: "f1.txt".to_string(),
        side: GitChangeSide::Untracked,
    };
    let click = click_for_target(&frame, &file_target).expect("file row hit");
    assert_eq!(hit_at(&frame, click.row, click.col), Some(&file_target));
    assert!(
        click_for_target(
            &frame,
            &PanelTarget::OpenGit {
                repo: std::path::PathBuf::from("/work/repo")
            }
        )
        .is_some(),
        "title/header opens Changes"
    );
    let fold = click_for_target(
        &frame,
        &PanelTarget::FoldGit {
            section: "changes".to_string(),
        },
    )
    .expect("fold marker hit");
    assert_eq!(
        hit_at(&frame, fold.row, fold.col),
        Some(&PanelTarget::FoldGit {
            section: "changes".to_string()
        })
    );

    let mut collapsed = HashSet::new();
    collapsed.insert("git:changes".to_string());
    let folded = render_panel_frame(&model, false, 60, &collapsed);
    assert!(
        folded.text.lines().any(|line| line == changes_heading),
        "folded keeps the count: {}",
        folded.text
    );
    assert!(
        !folded.text.contains("f0.txt"),
        "folded hides files: {}",
        folded.text
    );
    assert!(
        !folded.text.contains("  Staged"),
        "folded hides groups: {}",
        folded.text
    );
}

#[test]
fn tab3_renders_truecolor_and_ansi16_git_roles() {
    use crate::git_palette::{ColorDepth, Palette};
    let now = chrono::Utc::now().timestamp();
    let mut header = panel_git_repo("repo", "main", Some((2, 1)), true);
    if let GitHeader::Repository(info) = &mut header {
        info.commits = vec![GitCommitRow {
            oid: "a".repeat(40),
            subject: "subject 0".into(),
            author_time: now - 7200,
            graph: "●         ".into(),
            graph_lanes: Vec::new(),
        }];
        info.branches = vec![
            GitBranchRow {
                name: "main".into(),
                oid: "a".repeat(40),
                current: true,
                remote: false,
                upstream: Some((2, 1)),
                commit_time: 300,
            },
            GitBranchRow {
                name: "origin/main".into(),
                oid: "b".repeat(40),
                current: false,
                remote: true,
                upstream: None,
                commit_time: 200,
            },
        ];
        info.tags = vec![GitTagRow {
            name: "v1.0".into(),
            oid: "c".repeat(40),
            time: 100,
        }];
        info.changes = GitChangesSummary {
            staged: 1,
            unstaged: 0,
            untracked: 0,
            conflicted: 0,
            files: vec![GitChangeRow {
                side: GitChangeSide::Staged,
                kind: 'M',
                path: "a.rs".into(),
                old_path: None,
                additions: Some(2),
                deletions: Some(1),
                binary: false,
            }],
            selected_file: None,
            selected_side: None,
        };
    }
    let model = panel_git_model(header);
    let render = |color: bool, palette: Palette| {
        render_panel_frame_with_logos(
            &model,
            color,
            60,
            None,
            &HashSet::new(),
            &HashMap::new(),
            0,
            false,
            &crate::history::HistoryFeed::default(),
            palette,
        )
    };
    let truecolor = render(true, Palette::new(ColorDepth::TrueColor));
    let ansi16 = render(true, Palette::new(ColorDepth::Ansi16));
    let none = render(false, Palette::new(ColorDepth::None));

    assert!(
        truecolor
            .text
            .contains("\x1b[1;38;2;68;201;140m  main\x1b[0m"),
        "header branch bold local green: {:?}",
        truecolor.text
    );
    assert!(
        truecolor
            .text
            .contains("\x1b[38;2;171;125;255morigin/main\x1b[0m"),
        "remote branch purple: {:?}",
        truecolor.text
    );
    assert!(
        truecolor.text.contains("\x1b[38;2;255;196;64mv1.0\x1b[0m"),
        "tag amber: {:?}",
        truecolor.text
    );
    assert!(
        truecolor
            .text
            .contains("\x1b[38;2;120;170;255mccccccc\x1b[0m"),
        "tag short sha blue: {:?}",
        truecolor.text
    );
    assert!(
        truecolor.text.contains("\x1b[1;38;2;232;182;80mM\x1b[0m"),
        "changed file kind amber: {:?}",
        truecolor.text
    );
    assert!(
        truecolor.text.contains("\x1b[38;2;73;156;255m●\x1b[0m"),
        "compact graph lane 0 blue: {:?}",
        truecolor.text
    );

    assert!(
        ansi16.text.contains("\x1b[1;36m  main\x1b[0m"),
        "ANSI-16 header branch: {:?}",
        ansi16.text
    );
    assert!(
        ansi16.text.contains("\x1b[2morigin/main\x1b[0m"),
        "ANSI-16 remote branch: {:?}",
        ansi16.text
    );
    assert!(
        ansi16.text.contains("\x1b[33mv1.0\x1b[0m"),
        "{:?}",
        ansi16.text
    );
    assert!(
        ansi16.text.contains("\x1b[1;33mM\x1b[0m"),
        "{:?}",
        ansi16.text
    );
    assert!(
        ansi16.text.contains("\x1b[36m●\x1b[0m"),
        "ANSI-16 graph lane: {:?}",
        ansi16.text
    );

    assert!(!none.text.contains('\x1b'), "no-color mode emits no SGR");
    assert_eq!(
        strip_panel_ansi(&truecolor.text),
        strip_panel_ansi(&ansi16.text)
    );
    assert_eq!(
        strip_panel_ansi(&truecolor.text),
        strip_panel_ansi(&none.text)
    );
    assert_eq!(
        truecolor.text.lines().count(),
        none.text.lines().count(),
        "color must not change row count"
    );
    for (colored, plain) in truecolor.text.lines().zip(none.text.lines()) {
        assert_eq!(
            crate::render::visible_len(colored),
            crate::render::visible_len(plain),
            "color must not shift visible widths"
        );
    }
}

fn strip_panel_ansi(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[test]
fn tab3_toolbar_places_the_git_icon_after_files() {
    let files = TOOLBAR
        .iter()
        .position(|(_, action)| *action == ToolbarAction::ViewFiles)
        .expect("files icon");
    let git = TOOLBAR
        .iter()
        .position(|(_, action)| *action == ToolbarAction::ViewGit)
        .expect("git icon");
    assert_eq!(git, files + 1, "git icon follows Files");
    assert_eq!(TOOLBAR[git].0, "\u{e702}");
    let (row, spans) = toolbar_row_with(false, PanelView::Git, false, false);
    assert!(row.contains("\u{e702}"), "{row}");
    assert!(
        spans
            .iter()
            .any(|(_, _, action)| *action == ToolbarAction::ViewGit),
        "git toolbar span missing"
    );
    assert_eq!("git".parse::<PanelView>().unwrap(), PanelView::Git);
}

fn git_cmd(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git spawns")
}

fn git_ok(dir: &std::path::Path, args: &[&str]) {
    let out = git_cmd(dir, args);
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn panel_git_available() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

#[test]
fn git_header_for_real_repositories_covers_branch_detached_unborn_and_non_repo() {
    if !panel_git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let plain = tmp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    assert_eq!(header_for(&plain), GitHeader::NotRepository);

    let repo = tmp.path().join("myrepo");
    std::fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    git_ok(&repo, &["add", "a.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);

    match header_for(&repo) {
        GitHeader::Repository(info) => {
            assert_eq!(info.name, "myrepo");
            assert_eq!(info.head, "main");
            assert_eq!(info.upstream, None);
            assert!(!info.dirty);
        }
        other => panic!("expected repository header, got {other:?}"),
    }

    std::fs::write(repo.join("untracked.txt"), "x\n").unwrap();
    match header_for(&repo) {
        GitHeader::Repository(info) => assert!(info.dirty, "untracked file marks dirty"),
        other => panic!("expected repository header, got {other:?}"),
    }

    git_ok(&repo, &["checkout", "-q", "--detach", "HEAD"]);
    match header_for(&repo) {
        GitHeader::Repository(info) => {
            assert_eq!(info.head.len(), 7, "detached short sha: {}", info.head);
            assert!(info.head.chars().all(|c| c.is_ascii_hexdigit()));
        }
        other => panic!("expected repository header, got {other:?}"),
    }

    let unborn = tmp.path().join("unborn");
    std::fs::create_dir_all(&unborn).unwrap();
    git_ok(&unborn, &["init", "-q", "-b", "main"]);
    match header_for(&unborn) {
        GitHeader::Repository(info) => assert_eq!(info.head, "unborn main"),
        other => panic!("expected repository header, got {other:?}"),
    }
}

#[test]
fn git_header_click_job_runs_through_the_action_worker() {
    let fake = std::sync::Arc::new(FakeRex::new());
    let (wake_tx, wake_rx) = std::sync::mpsc::channel();
    let worker = ActionWorker::spawn(fake.clone(), wake_tx);
    let mut gate = ActionGate::new();
    assert!(gate.submit(
        &worker,
        ActionJob::OpenGitWorkspace {
            repo: std::path::PathBuf::from("/work/sandx"),
            session_id: Some("session:s".to_string()),
            file: None,
            side: None,
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    assert!(
        !done.navigation,
        "opening the layer is not a session switch"
    );
    gate.complete(&done, std::time::Instant::now());
    assert!(
        fake.calls()
            .iter()
            .any(|call| call == "open-git /work/sandx Some(\"session:s\")"),
        "calls: {:?}",
        fake.calls()
    );
    assert!(gate.submit(
        &worker,
        ActionJob::OpenGitCommit {
            repo: std::path::PathBuf::from("/work/sandx"),
            session_id: Some("session:s".to_string()),
            oid: "a".repeat(40),
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    assert!(!done.navigation);
    gate.complete(&done, std::time::Instant::now());
    assert!(gate.submit(
        &worker,
        ActionJob::OpenGitGraph {
            repo: std::path::PathBuf::from("/work/sandx"),
            session_id: Some("session:s".to_string()),
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    assert!(!done.navigation);
    gate.complete(&done, std::time::Instant::now());
    assert!(
        fake.calls().iter().any(|call| call
            == &format!(
                "open-git-commit /work/sandx Some(\"session:s\") {}",
                "a".repeat(40)
            )),
        "commit call: {:?}",
        fake.calls()
    );
    assert!(
        fake.calls()
            .iter()
            .any(|call| call == "open-git-graph /work/sandx Some(\"session:s\")"),
        "graph call: {:?}",
        fake.calls()
    );
    assert!(gate.submit(
        &worker,
        ActionJob::OpenGitSync {
            repo: std::path::PathBuf::from("/work/sandx"),
            session_id: Some("session:s".to_string()),
            action: crate::git_workspace::render::SyncAction::Fetch,
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    assert!(!done.navigation, "routing a sync link is not a switch");
    gate.complete(&done, std::time::Instant::now());
    assert!(
        fake.calls()
            .iter()
            .any(|call| call == "open-git-sync /work/sandx Some(\"session:s\") fetch"),
        "sync call: {:?}",
        fake.calls()
    );
    assert!(gate.submit(
        &worker,
        ActionJob::OpenGitBranchAction {
            repo: std::path::PathBuf::from("/work/sandx"),
            session_id: Some("session:s".to_string()),
            action: crate::git_workspace::branch_action::BranchAction::Rename {
                branch: "feature".to_string(),
            },
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    assert!(!done.navigation, "routing a branch action is not a switch");
    gate.complete(&done, std::time::Instant::now());
    assert!(
        fake.calls()
            .iter()
            .any(|call| call
                .contains("open-git-branch-action /work/sandx Some(\"session:s\") Rename")),
        "branch action call: {:?}",
        fake.calls()
    );
    assert!(gate.submit(
        &worker,
        ActionJob::OpenGitCheckoutBranch {
            repo: std::path::PathBuf::from("/work/sandx"),
            session_id: Some("session:s".to_string()),
            branch: "feature".to_string(),
            oid: "b".repeat(40),
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    assert!(!done.navigation);
    gate.complete(&done, std::time::Instant::now());
    assert!(
        fake.calls().iter().any(|call| call
            == &format!(
                "open-git-checkout-branch /work/sandx Some(\"session:s\") feature {}",
                "b".repeat(40)
            )),
        "checkout branch call: {:?}",
        fake.calls()
    );
    assert!(gate.submit(
        &worker,
        ActionJob::OpenGitWorktreeRemove {
            repo_root: std::path::PathBuf::from("/work/sandx"),
            path: std::path::PathBuf::from("/work/sandx-feat"),
            session_id: Some("session:s".to_string()),
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    assert!(!done.navigation);
    gate.complete(&done, std::time::Instant::now());
    assert!(
        fake.calls().iter().any(|call| call
            == "open-git-worktree-remove /work/sandx /work/sandx-feat Some(\"session:s\")"),
        "worktree remove call: {:?}",
        fake.calls()
    );
    assert!(gate.submit(
        &worker,
        ActionJob::OpenGitNewWorktree {
            repo: std::path::PathBuf::from("/work/sandx"),
            session_id: Some("session:s".to_string()),
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    assert!(!done.navigation);
    gate.complete(&done, std::time::Instant::now());
    assert!(
        fake.calls()
            .iter()
            .any(|call| call == "open-git-new-worktree /work/sandx Some(\"session:s\")"),
        "new worktree call: {:?}",
        fake.calls()
    );
}

#[test]
fn tab3_shows_action_status_line() {
    let model = panel_git_model(tab3_repo_with_everything());
    let frame = render_panel_frame_with_logos_and_status(
        &model,
        false,
        60,
        Some(24),
        &HashSet::new(),
        &HashMap::new(),
        0,
        false,
        &crate::history::HistoryFeed::default(),
        Some("open git: boom"),
        crate::git_palette::Palette::new(crate::git_palette::ColorDepth::None),
        None,
    );
    let last = frame.text.lines().last().unwrap_or_default();
    assert!(last.contains("open git: boom"), "{last:?}");
}

#[test]
fn tab3_changes_highlight_matches_path_and_side() {
    let mut header = panel_git_repo("repo", "main", None, true);
    if let GitHeader::Repository(info) = &mut header {
        info.changes = GitChangesSummary {
            staged: 1,
            unstaged: 1,
            untracked: 0,
            conflicted: 0,
            files: vec![
                GitChangeRow {
                    side: GitChangeSide::Staged,
                    kind: 'M',
                    path: "f1".into(),
                    old_path: None,
                    additions: Some(1),
                    deletions: Some(0),
                    binary: false,
                },
                GitChangeRow {
                    side: GitChangeSide::Unstaged,
                    kind: 'M',
                    path: "f1".into(),
                    old_path: None,
                    additions: Some(2),
                    deletions: Some(0),
                    binary: false,
                },
            ],
            selected_file: Some("f1".into()),
            selected_side: Some(GitChangeSide::Unstaged),
        };
    }
    let model = panel_git_model(header);
    let frame = render_panel_frame(&model, true, 60, &HashSet::new());
    let rows: Vec<&str> = frame
        .text
        .lines()
        .filter(|line| strip_panel_ansi(line).contains("M  f1"))
        .collect();
    assert_eq!(rows.len(), 2, "staged and unstaged rows: {rows:?}");
    assert!(
        !rows[0].contains("\x1b[1m"),
        "staged row must not be highlighted: {:?}",
        rows[0]
    );
    assert!(
        rows[1].contains("\x1b[1m"),
        "unstaged row highlighted: {:?}",
        rows[1]
    );
}

#[test]
fn tab3_commits_highlight_selected_sha_and_workspace_state_mapping() {
    let now = chrono::Utc::now().timestamp();
    let mut header = panel_git_repo("repo", "main", None, true);
    if let GitHeader::Repository(info) = &mut header {
        info.commits = (0..3)
            .map(|index| GitCommitRow {
                oid: format!("{index:040x}"),
                subject: format!("subject {index}"),
                author_time: now - 60,
                graph: "● ".into(),
                graph_lanes: vec![Some(0), None],
            })
            .collect();
        info.selected_sha = Some(format!("{:040x}", 1));
    }
    let model = panel_git_model(header);
    let frame = render_panel_frame(&model, true, 60, &HashSet::new());
    let lines: Vec<&str> = frame.text.lines().collect();
    let row0 = lines.iter().find(|l| l.contains("subject 0")).unwrap();
    let row1 = lines.iter().find(|l| l.contains("subject 1")).unwrap();
    let row2 = lines.iter().find(|l| l.contains("subject 2")).unwrap();
    assert!(!row0.contains("\x1b[1m"), "row 0 not selected: {row0:?}");
    assert!(row1.contains("\x1b[1m"), "row 1 selected: {row1:?}");
    assert!(!row2.contains("\x1b[1m"), "row 2 not selected: {row2:?}");

    let mut header = panel_git_repo("repo", "main", None, true);
    let GitHeader::Repository(info) = &mut header else {
        unreachable!()
    };
    apply_workspace_state(
        info,
        &serde_json::json!({
            "repo_root": "/work/repo",
            "view": "changes",
            "selected_file": "f1",
            "selected_side": "unstaged",
            "selected_sha": null
        }),
    );
    assert_eq!(info.changes.selected_file.as_deref(), Some("f1"));
    assert_eq!(info.changes.selected_side, Some(GitChangeSide::Unstaged));
    assert!(info.selected_sha.is_none());

    // A Commit Detail selected_file must not highlight a working-tree row.
    apply_workspace_state(
        info,
        &serde_json::json!({
            "repo_root": "/work/repo",
            "view": "commit",
            "selected_file": "f1",
            "selected_side": "unstaged",
            "selected_sha": "a".repeat(40)
        }),
    );
    assert!(info.changes.selected_file.is_none());
    assert!(info.changes.selected_side.is_none());
    assert_eq!(info.selected_sha.as_deref(), Some("a".repeat(40).as_str()));

    apply_workspace_state(
        info,
        &serde_json::json!({
            "repo_root": "/work/repo",
            "view": "graph",
            "selected_sha": "b".repeat(40)
        }),
    );
    assert_eq!(info.selected_sha, Some("b".repeat(40)));

    // A workspace state for another repository is ignored.
    apply_workspace_state(
        info,
        &serde_json::json!({
            "repo_root": "/work/other",
            "view": "changes",
            "selected_file": "f1",
            "selected_side": "unstaged"
        }),
    );
    assert!(info.changes.selected_file.is_none());
    assert!(info.changes.selected_side.is_none());
    assert!(info.selected_sha.is_none());
}

#[test]
fn tab3_empty_group_heading_omitted_at_cap() {
    let mut header = panel_git_repo("repo", "main", None, true);
    if let GitHeader::Repository(info) = &mut header {
        let mut files = vec![GitChangeRow {
            side: GitChangeSide::Staged,
            kind: 'M',
            path: "s0".into(),
            old_path: None,
            additions: Some(1),
            deletions: Some(0),
            binary: false,
        }];
        for index in 0..9 {
            files.push(GitChangeRow {
                side: GitChangeSide::Unstaged,
                kind: 'M',
                path: format!("u{index}"),
                old_path: None,
                additions: Some(1),
                deletions: Some(0),
                binary: false,
            });
        }
        info.changes = GitChangesSummary {
            staged: 1,
            unstaged: 9,
            untracked: 1,
            conflicted: 0,
            files,
            selected_file: None,
            selected_side: None,
        };
    }
    let model = panel_git_model(header);
    let frame = render_panel_frame(&model, false, 60, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    assert!(plain.contains("  Staged"), "{plain}");
    assert!(plain.contains("  Unstaged"), "{plain}");
    assert!(
        !plain.contains("  Untracked"),
        "empty group heading at cap: {plain}"
    );
    assert!(plain.contains("+1 more"), "{plain}");
}

fn git_branch_fixture(name: &str, current: bool, remote: bool, commit_time: i64) -> GitBranchRow {
    let id: u32 = name.bytes().map(u32::from).sum();
    GitBranchRow {
        name: name.into(),
        oid: format!("{id:040x}"),
        current,
        remote,
        upstream: None,
        commit_time,
    }
}

fn git_tag_fixture(name: &str, time: i64) -> GitTagRow {
    let id: u32 = name.bytes().map(u32::from).sum();
    GitTagRow {
        name: name.into(),
        oid: format!("{id:040x}"),
        time,
    }
}

#[test]
fn tab3_branches_and_tags_preview_more_show_less_fold_and_hits() {
    let mut header = panel_git_repo("repo", "main", None, true);
    if let GitHeader::Repository(info) = &mut header {
        info.branches = vec![
            git_branch_fixture("main", true, false, 10),
            git_branch_fixture("old-local", false, false, 50),
            git_branch_fixture("recent-local", false, false, 100),
            git_branch_fixture("origin/main", false, true, 500),
            git_branch_fixture("origin/feature", false, true, 400),
        ];
        info.tags = vec![
            git_tag_fixture("v1", 10),
            git_tag_fixture("v2", 50),
            git_tag_fixture("v3", 100),
            git_tag_fixture("v4", 25),
            git_tag_fixture("v5", 75),
        ];
    }
    let model = panel_git_model(header);
    let frame = render_panel_frame(&model, false, 60, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    tab3_assert_heading(&frame, "BRANCHES", 5, 60);
    tab3_assert_heading(&frame, "TAGS", 5, 60);
    assert!(plain.contains("● main"), "{plain}");
    assert!(plain.contains("recent-local"), "{plain}");
    assert!(
        !plain.contains("old-local"),
        "only two preview rows: {plain}"
    );
    assert!(
        !plain.contains("origin/main"),
        "remotes wait for no other locals: {plain}"
    );
    assert!(!plain.contains("origin/feature"), "{plain}");
    assert!(plain.contains("+3 more"), "{plain}");
    assert!(
        plain.find("● main").unwrap() < plain.find("recent-local").unwrap(),
        "current branch first: {plain}"
    );
    assert!(plain.contains("v3"), "{plain}");
    assert!(plain.contains("v5"), "{plain}");
    assert!(!plain.contains("v4"), "only two preview tags: {plain}");
    assert!(
        plain.find("v3").unwrap() < plain.find("v5").unwrap(),
        "newest tag first: {plain}"
    );

    let branch_more = PanelTarget::MoreGit {
        section: "branches".into(),
    };
    let branch_click = click_for_target(&frame, &branch_more).expect("branches more hit");
    assert_eq!(
        hit_at(&frame, branch_click.row, branch_click.col),
        Some(&branch_more)
    );
    let tag_more = PanelTarget::MoreGit {
        section: "tags".into(),
    };
    let tag_click = click_for_target(&frame, &tag_more).expect("tags more hit");
    assert_eq!(
        hit_at(&frame, tag_click.row, tag_click.col),
        Some(&tag_more)
    );
    let recent_oid: u32 = "recent-local".bytes().map(u32::from).sum();
    let recent_target = PanelTarget::OpenGitCheckoutBranch {
        repo: std::path::PathBuf::from("/work/repo"),
        branch: "recent-local".into(),
        oid: format!("{recent_oid:040x}"),
    };
    let branch_click = click_for_target(&frame, &recent_target).expect("local branch checkout hit");
    assert_eq!(
        hit_at(&frame, branch_click.row, branch_click.col),
        Some(&recent_target),
        "local branch row routes checkout to the pane"
    );
    let current_oid: u32 = "main".bytes().map(u32::from).sum();
    let current_target = PanelTarget::OpenGitCommit {
        repo: std::path::PathBuf::from("/work/repo"),
        oid: format!("{current_oid:040x}"),
    };
    assert!(
        click_for_target(&frame, &current_target).is_some(),
        "current branch row remains a commit link"
    );
    let v3_oid: u32 = "v3".bytes().map(u32::from).sum();
    let v3_target = PanelTarget::OpenGitCommit {
        repo: std::path::PathBuf::from("/work/repo"),
        oid: format!("{v3_oid:040x}"),
    };
    assert!(
        click_for_target(&frame, &v3_target).is_some(),
        "tag row stays clickable"
    );

    // The more row is dim by default and turns bold (default fg) on hover.
    let palette = crate::git_palette::Palette::new(crate::git_palette::ColorDepth::Ansi16);
    let plain_frame = render_panel_frame_with_logos_and_status(
        &model,
        true,
        60,
        None,
        &HashSet::new(),
        &HashMap::new(),
        0,
        false,
        &crate::history::HistoryFeed::default(),
        None,
        palette,
        None,
    );
    let more_row = plain_frame
        .hits
        .iter()
        .find(|hit| hit.target == branch_more)
        .unwrap()
        .row;
    let more_line = plain_frame.text.lines().nth(more_row).unwrap();
    assert!(
        more_line.contains("\x1b[2m"),
        "dim by default: {more_line:?}"
    );
    assert!(
        !more_line.contains("\x1b[36m"),
        "no accent on more row: {more_line:?}"
    );
    let hover_frame = render_panel_frame_with_logos_and_status(
        &model,
        true,
        60,
        None,
        &HashSet::new(),
        &HashMap::new(),
        0,
        false,
        &crate::history::HistoryFeed::default(),
        None,
        palette,
        Some((more_row, 0)),
    );
    let hover_line = hover_frame.text.lines().nth(more_row).unwrap();
    assert!(
        hover_line.contains("\x1b[1m"),
        "bold on hover: {hover_line:?}"
    );
    assert!(
        !hover_line.contains("\x1b[36m"),
        "no accent on hover: {hover_line:?}"
    );
    assert!(
        !hover_line.contains("\x1b[2m"),
        "dim replaced by bold on hover: {hover_line:?}"
    );

    // +N more expands to the full list with a show-less row.
    let expanded: HashSet<String> =
        ["git:branches:all".to_string(), "git:tags:all".to_string()].into();
    let frame = render_panel_frame(&model, false, 60, &expanded);
    let plain = strip_panel_ansi(&frame.text);
    for name in [
        "main",
        "old-local",
        "recent-local",
        "origin/main",
        "origin/feature",
    ] {
        assert!(
            plain.contains(name),
            "expanded branches miss {name}: {plain}"
        );
    }
    for name in ["v1", "v2", "v3", "v4", "v5"] {
        assert!(plain.contains(name), "expanded tags miss {name}: {plain}");
    }
    assert!(!plain.contains("+3 more"), "{plain}");
    assert_eq!(
        plain.matches("◂ show less").count(),
        2,
        "one show-less row per section: {plain}"
    );
    let show_less_branch = click_for_target(
        &frame,
        &PanelTarget::MoreGit {
            section: "branches".into(),
        },
    )
    .expect("branches show less hit");
    assert_eq!(
        hit_at(&frame, show_less_branch.row, show_less_branch.col),
        Some(&PanelTarget::MoreGit {
            section: "branches".into()
        })
    );
    let show_less_tags = click_for_target(
        &frame,
        &PanelTarget::MoreGit {
            section: "tags".into(),
        },
    )
    .expect("tags show less hit");
    assert_eq!(
        hit_at(&frame, show_less_tags.row, show_less_tags.col),
        Some(&PanelTarget::MoreGit {
            section: "tags".into()
        })
    );

    // Heading fold hides the whole section (rows and more row), count stays.
    let folded: HashSet<String> = ["git:branches".to_string(), "git:tags".to_string()].into();
    let frame = render_panel_frame(&model, false, 60, &folded);
    let plain = strip_panel_ansi(&frame.text);
    assert!(!plain.contains("recent-local"), "{plain}");
    assert!(!plain.contains("v3"), "{plain}");
    assert!(!plain.contains("+3 more"), "{plain}");
    assert!(!plain.contains("show less"), "{plain}");
    tab3_assert_heading(&frame, "BRANCHES", 5, 60);
    tab3_assert_heading(&frame, "TAGS", 5, 60);
}

#[test]
fn tab3_branches_preview_uses_remotes_only_without_other_locals() {
    let mut header = panel_git_repo("repo", "main", None, true);
    if let GitHeader::Repository(info) = &mut header {
        info.branches = vec![
            git_branch_fixture("main", true, false, 10),
            git_branch_fixture("origin/a", false, true, 100),
            git_branch_fixture("origin/b", false, true, 200),
        ];
    }
    let model = panel_git_model(header);
    let frame = render_panel_frame(&model, false, 60, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    assert!(plain.contains("● main"), "{plain}");
    assert!(plain.contains("origin/b"), "most recent remote: {plain}");
    assert!(!plain.contains("origin/a"), "{plain}");
    assert!(plain.contains("+1 more"), "{plain}");
    assert!(
        plain.find("● main").unwrap() < plain.find("origin/b").unwrap(),
        "current branch first: {plain}"
    );
}

#[test]
fn tab3_branch_and_tag_previews_handle_zero_one_two_rows() {
    for count in 0usize..=2 {
        let mut header = panel_git_repo("repo", "main", None, true);
        if let GitHeader::Repository(info) = &mut header {
            info.branches = (0..count)
                .map(|index| {
                    git_branch_fixture(&format!("b{index}"), index == 0, false, 100 - index as i64)
                })
                .collect();
            info.tags = (0..count)
                .map(|index| git_tag_fixture(&format!("t{index}"), 100 - index as i64))
                .collect();
        }
        let model = panel_git_model(header);
        let frame = render_panel_frame(&model, false, 60, &HashSet::new());
        let plain = strip_panel_ansi(&frame.text);
        tab3_assert_heading(&frame, "BRANCHES", count, 60);
        tab3_assert_heading(&frame, "TAGS", count, 60);
        assert!(!plain.contains(" more"), "no more row at {count}: {plain}");
        assert!(!plain.contains("show less"), "{plain}");
        if count > 0 {
            assert!(plain.contains(&format!("b{}", count - 1)), "{plain}");
            assert!(plain.contains(&format!("t{}", count - 1)), "{plain}");
        }
    }
}

#[test]
fn tab3_tail_and_more_rows_avoid_accent_and_bold_on_hover_in_both_color_modes() {
    let mut header = panel_git_repo("repo", "main", None, false);
    if let GitHeader::Repository(info) = &mut header {
        info.commits = (0..20).map(git_commit_fixture).collect();
        info.branches = (0..5)
            .map(|index| {
                git_branch_fixture(&format!("b{index}"), index == 0, false, 100 - index as i64)
            })
            .collect();
        info.tags = (0..5)
            .map(|index| git_tag_fixture(&format!("t{index}"), 100 - index as i64))
            .collect();
    }
    let model = panel_git_model(header);
    let graph_target = PanelTarget::OpenGitGraph {
        repo: std::path::PathBuf::from("/work/repo"),
    };
    let branch_more = PanelTarget::MoreGit {
        section: "branches".into(),
    };
    let tag_more = PanelTarget::MoreGit {
        section: "tags".into(),
    };
    let render = |palette, collapsed: &HashSet<String>, hover| {
        render_panel_frame_with_logos_and_status(
            &model,
            true,
            60,
            None,
            collapsed,
            &HashMap::new(),
            0,
            false,
            &crate::history::HistoryFeed::default(),
            None,
            palette,
            hover,
        )
    };
    for (depth, accent) in [
        (crate::git_palette::ColorDepth::Ansi16, "\x1b[36m"),
        (
            crate::git_palette::ColorDepth::TrueColor,
            "\x1b[38;2;64;200;220m",
        ),
    ] {
        let palette = crate::git_palette::Palette::new(depth);
        for (collapsed, targets) in [
            (HashSet::new(), vec![&graph_target, &branch_more, &tag_more]),
            (
                HashSet::from(["git:branches:all".to_string(), "git:tags:all".to_string()]),
                vec![&graph_target, &branch_more, &tag_more],
            ),
        ] {
            let frame = render(palette, &collapsed, None);
            for target in targets {
                let row = frame
                    .hits
                    .iter()
                    .find(|hit| &hit.target == target)
                    .unwrap_or_else(|| panic!("missing target {target:?}"))
                    .row;
                let line = frame.text.lines().nth(row).unwrap();
                assert!(
                    line.contains("\x1b[2m"),
                    "{depth:?} {target:?} not dim: {line:?}"
                );
                assert!(
                    !line.contains(accent),
                    "{depth:?} {target:?} has accent: {line:?}"
                );
                assert!(
                    !line.contains("\x1b[1m"),
                    "{depth:?} {target:?} bold before hover: {line:?}"
                );
                assert_eq!(hit_at(&frame, row, 0), Some(target));
                let hovered = render(palette, &collapsed, Some((row, 0)));
                let hover_line = hovered.text.lines().nth(row).unwrap();
                assert!(
                    hover_line.contains("\x1b[1m"),
                    "{depth:?} {target:?} not bold on hover: {hover_line:?}"
                );
                assert!(
                    !hover_line.contains(accent),
                    "{depth:?} {target:?} accent on hover: {hover_line:?}"
                );
                assert!(
                    !hover_line.contains("\x1b[2m"),
                    "{depth:?} {target:?} still dim on hover: {hover_line:?}"
                );
            }
        }
    }
}

#[test]
fn tab3_branches_upstream_arrows_only_when_nonzero() {
    let mut header = panel_git_repo("repo", "main", None, false);
    if let GitHeader::Repository(info) = &mut header {
        let mut branches = vec![
            git_branch_fixture("no-upstream", false, false, 400),
            git_branch_fixture("even", false, false, 300),
            git_branch_fixture("ahead-only", false, false, 200),
            git_branch_fixture("behind-only", false, false, 100),
        ];
        branches[1].upstream = Some((0, 0));
        branches[2].upstream = Some((3, 0));
        branches[3].upstream = Some((0, 2));
        info.branches = branches;
    }
    let model = panel_git_model(header);
    let expanded = HashSet::from(["git:branches:all".to_string()]);
    let frame = render_panel_frame(&model, false, 60, &expanded);
    let plain = strip_panel_ansi(&frame.text);
    let line_for = |name: &str| {
        plain
            .lines()
            .find(|line| line.contains(name))
            .unwrap_or_else(|| panic!("missing branch row {name}: {plain}"))
    };
    for name in ["no-upstream", "even"] {
        let line = line_for(name);
        assert!(
            !line.contains('↑') && !line.contains('↓'),
            "{name} must hide zero upstream: {line:?}"
        );
    }
    assert!(line_for("ahead-only").contains("↑3 ↓0"));
    assert!(line_for("behind-only").contains("↑0 ↓2"));

    // The arrows use the dim meta style, like the REPOSITORY header.
    let palette = crate::git_palette::Palette::new(crate::git_palette::ColorDepth::Ansi16);
    let frame = render_panel_frame_with_logos_and_status(
        &model,
        true,
        60,
        None,
        &expanded,
        &HashMap::new(),
        0,
        false,
        &crate::history::HistoryFeed::default(),
        None,
        palette,
        None,
    );
    let ahead_row = frame
        .text
        .lines()
        .find(|line| line.contains("ahead-only"))
        .unwrap();
    assert!(
        ahead_row.contains("\x1b[2m  ↑3 ↓0\x1b[0m"),
        "upstream arrows dim: {ahead_row:?}"
    );
}

#[test]
fn scroll_offsets_are_per_view() {
    let mut offsets = ScrollOffsets::default();
    assert_eq!(offsets.get(PanelView::Terminal), 0);
    assert_eq!(offsets.get(PanelView::Files), 0);
    assert_eq!(offsets.get(PanelView::Git), 0);
    offsets.adjust(PanelView::Terminal, 10);
    assert_eq!(offsets.get(PanelView::Terminal), 10);
    assert_eq!(offsets.get(PanelView::Files), 0, "Tab2 starts at 0");
    assert_eq!(offsets.get(PanelView::Git), 0, "Tab3 starts at 0");
    offsets.adjust(PanelView::Git, 5);
    assert_eq!(offsets.get(PanelView::Git), 5);
    assert_eq!(offsets.get(PanelView::Terminal), 10);
    offsets.clamp(PanelView::Git, 2);
    assert_eq!(offsets.get(PanelView::Git), 2);
    assert_eq!(offsets.get(PanelView::Terminal), 10);
    offsets.adjust(PanelView::Files, 3);
    assert_eq!(offsets.get(PanelView::Files), 3, "Tab2 has its own offset");
    assert_eq!(offsets.get(PanelView::Terminal), 10);
    assert_eq!(offsets.get(PanelView::Git), 2);
    offsets.adjust(PanelView::Files, -2);
    assert_eq!(offsets.get(PanelView::Files), 1);
    offsets.adjust(PanelView::Files, -50);
    assert_eq!(offsets.get(PanelView::Files), 0, "clamps at the top");
    offsets.adjust(PanelView::Files, 20);
    offsets.clamp(PanelView::Files, 9);
    assert_eq!(offsets.get(PanelView::Files), 9, "clamps at max_scroll");
    assert_eq!(offsets.get(PanelView::Terminal), 10);
    assert_eq!(offsets.get(PanelView::Git), 2);
}

// ---------------------------------------------------------------------------
// Tab3: WORKTREES section and worktree context menu.
// ---------------------------------------------------------------------------

fn git_worktree_fixture(
    name: &str,
    parent: &str,
    branch: Option<&str>,
    current: bool,
    dirty: u64,
    head_time: i64,
) -> GitWorktreeRow {
    GitWorktreeRow {
        path: std::path::PathBuf::from("/work").join(parent).join(name),
        name: name.to_string(),
        parent: Some(parent.to_string()),
        head: Some("a".repeat(40)),
        branch: branch.map(str::to_string),
        detached: branch.is_none(),
        bare: false,
        locked: None,
        prunable: None,
        is_main: parent == "work" && name == "repo",
        is_current: current,
        dirty_count: dirty,
        ahead: Some(1),
        behind: Some(0),
        missing: false,
        summary_error: false,
        head_time,
    }
}

#[test]
fn tab3_worktrees_always_shown_folded_for_single_main_worktree() {
    let mut header = panel_git_repo("repo", "main", None, false);
    if let GitHeader::Repository(info) = &mut header {
        info.worktrees = vec![git_worktree_fixture(
            "repo",
            "work",
            Some("main"),
            true,
            0,
            10,
        )];
    }
    let model = panel_git_model(header);
    let folded_frame = render_panel_frame(&model, false, 60, &HashSet::new());
    let folded = strip_panel_ansi(&folded_frame.text);
    tab3_assert_heading(&folded_frame, "WORKTREES", 1, 60);
    assert!(
        !folded.contains("● repo"),
        "single worktree starts folded: {folded}"
    );
    assert!(
        !folded.contains("+ New worktree…"),
        "folded hides the new-worktree row: {folded}"
    );
    let fold_target = PanelTarget::FoldGit {
        section: "worktrees".into(),
    };
    assert!(
        click_for_target(&folded_frame, &fold_target).is_some(),
        "WORKTREES heading folds the section"
    );

    let collapsed: HashSet<String> = ["git:worktrees:open".to_string()].into();
    let expanded_frame = render_panel_frame(&model, false, 60, &collapsed);
    let expanded = strip_panel_ansi(&expanded_frame.text);
    tab3_assert_heading(&expanded_frame, "WORKTREES", 1, 60);
    assert!(expanded.contains("● repo"), "expanded row: {expanded}");
    assert!(
        expanded.contains("+ New worktree…"),
        "expanded adds the new-worktree row: {expanded}"
    );
    for width in [24usize, 34, 48] {
        let narrow = render_panel_frame(&model, false, width, &collapsed);
        tab3_assert_fits_and_hits(&narrow, width);
    }
}

#[test]
fn tab3_worktrees_rows_markers_preview_more_and_widths() {
    let mut header = panel_git_repo("repo", "main", Some((1, 0)), true);
    if let GitHeader::Repository(info) = &mut header {
        info.worktrees = vec![
            {
                let mut main = git_worktree_fixture("repo", "work", Some("main"), true, 2, 50);
                main.ahead = Some(1);
                main.behind = Some(0);
                main
            },
            {
                let mut linked =
                    git_worktree_fixture("feat", "work", Some("feature/x"), false, 0, 300);
                linked.ahead = Some(0);
                linked.behind = Some(2);
                linked
            },
            {
                let mut detached = git_worktree_fixture("detached", "work", None, false, 1, 200);
                detached.head = Some("0123456789abcdef0123456789abcdef01234567".into());
                detached.locked = Some("in use".into());
                detached.ahead = None;
                detached.behind = None;
                detached
            },
            {
                let mut prunable = git_worktree_fixture("gone", "work", Some("old"), false, 0, 100);
                prunable.prunable = Some("missing".into());
                prunable.missing = true;
                prunable.ahead = None;
                prunable.behind = None;
                prunable
            },
            {
                // Colliding name in another parent directory.
                let mut collision =
                    git_worktree_fixture("feat", "other", Some("other-branch"), false, 0, 400);
                collision.ahead = None;
                collision.behind = None;
                collision
            },
        ];
    }
    let model = panel_git_model(header);
    let frame = render_panel_frame(&model, false, 60, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    tab3_assert_heading(&frame, "WORKTREES", 5, 60);
    assert!(plain.find("WORKTREES").unwrap() < plain.find("TAGS").unwrap());
    assert!(plain.find("BRANCHES").unwrap() < plain.find("WORKTREES").unwrap());
    assert!(plain.contains("● repo"), "current marker: {plain}");
    assert!(plain.contains("main"), "{plain}");
    assert!(plain.contains("● 2"), "dirty count: {plain}");
    assert!(plain.contains("↑1 ↓0"), "upstream: {plain}");
    // Preview of 3 rows: current first, then by HEAD commit date (collision
    // 400, linked 300). The older detached/prunable rows wait behind +2 more.
    assert!(
        plain.contains("other-branch"),
        "collision row previewed: {plain}"
    );
    assert!(plain.contains("feature/x"), "{plain}");
    assert!(!plain.contains("detached"), "4th row waits: {plain}");
    assert!(!plain.contains("gone"), "prunable waits: {plain}");
    assert!(plain.contains("+2 more"), "{plain}");
    assert!(
        plain.find("● repo").unwrap() < plain.find("other-branch").unwrap(),
        "current first: {plain}"
    );
    assert!(
        plain.find("other-branch").unwrap() < plain.find("feature/x").unwrap(),
        "newest HEAD first: {plain}"
    );

    // Expanded shows every row, collision parent dirs, detached SHA, dirty,
    // locked/prunable tags.
    let mut collapsed = HashSet::new();
    collapsed.insert("git:worktrees:all".to_string());
    let expanded = render_panel_frame(&model, false, 60, &collapsed);
    let plain_expanded = strip_panel_ansi(&expanded.text);
    assert!(plain_expanded.contains("◂ show less"), "{plain_expanded}");
    assert!(
        plain_expanded.contains("other"),
        "collision parent: {plain_expanded}"
    );
    assert!(
        plain_expanded.contains("0123456"),
        "detached SHA: {plain_expanded}"
    );
    assert!(plain_expanded.contains("locked"), "{plain_expanded}");
    assert!(plain_expanded.contains("prunable"), "{plain_expanded}");
    assert!(plain_expanded.contains("↑0 ↓2"), "{plain_expanded}");

    // Row and heading hits.
    let row_target = PanelTarget::OpenGitWorktree {
        repo: std::path::PathBuf::from("/work/work/feat"),
    };
    assert!(click_for_target(&frame, &row_target).is_some(), "row hit");
    let heading_target = PanelTarget::FoldGit {
        section: "worktrees".into(),
    };
    assert!(
        click_for_target(&frame, &heading_target).is_some(),
        "heading folds the section"
    );
    assert!(
        click_for_target(
            &frame,
            &PanelTarget::OpenGitNewWorktree {
                repo: std::path::PathBuf::from("/work/repo"),
            }
        )
        .is_some(),
        "new-worktree row hit"
    );
    let more_target = PanelTarget::MoreGit {
        section: "worktrees".into(),
    };
    assert!(click_for_target(&frame, &more_target).is_some(), "more hit");

    // Widths 24/34/48: rows fit and hits stay.
    for width in [24usize, 34, 48] {
        let narrow = render_panel_frame(&model, false, width, &HashSet::new());
        tab3_assert_fits_and_hits(&narrow, width);
    }
}

#[test]
fn tab3_worktrees_probe_only_while_expanded() {
    let mut single = panel_git_repo("repo", "main", None, false);
    if let GitHeader::Repository(info) = &mut single {
        info.worktrees = vec![git_worktree_fixture(
            "repo",
            "work",
            Some("main"),
            true,
            0,
            10,
        )];
    }
    assert!(
        !worktrees_active(&single, &HashSet::new()),
        "single-main section starts folded, so summaries stay skipped"
    );
    let expanded: HashSet<String> = ["git:worktrees:open".to_string()].into();
    assert!(
        worktrees_active(&single, &expanded),
        "expanded single-main section probes summaries"
    );

    let mut multi = panel_git_repo("repo", "main", None, false);
    if let GitHeader::Repository(info) = &mut multi {
        info.worktrees = vec![
            git_worktree_fixture("repo", "work", Some("main"), true, 0, 20),
            git_worktree_fixture("feat", "work", Some("feature/x"), false, 0, 10),
        ];
    }
    assert!(
        worktrees_active(&multi, &HashSet::new()),
        "multi-worktree section starts expanded"
    );
    let folded: HashSet<String> = ["git:worktrees:folded".to_string()].into();
    assert!(
        !worktrees_active(&multi, &folded),
        "folded multi-worktree section skips summaries"
    );
}

#[test]
fn tab3_worktrees_fold_choice_survives_new_worktree_and_repo_switch() {
    let single = vec![git_worktree_fixture(
        "repo",
        "work",
        Some("main"),
        true,
        0,
        10,
    )];
    let multi = vec![
        git_worktree_fixture("repo", "work", Some("main"), true, 0, 20),
        git_worktree_fixture("feat", "work", Some("feature/x"), false, 0, 10),
    ];

    // Defaults with no stored choice: single-main folded, multi open.
    let collapsed = HashSet::new();
    assert!(worktrees_folded(&single, &collapsed));
    assert!(!worktrees_folded(&multi, &collapsed));

    // Unfold in a one-worktree repo, then create the first linked worktree:
    // the explicit open choice keeps the section open.
    let mut collapsed = HashSet::new();
    toggle_worktrees_folded(&single, &mut collapsed);
    assert!(!worktrees_folded(&single, &collapsed), "user unfolded");
    assert!(
        !worktrees_folded(&multi, &collapsed),
        "stays open after creating the first linked worktree"
    );

    // Switching repos keeps the explicit choice instead of re-deriving it
    // from the new repo's worktree count.
    let other_repo = vec![
        git_worktree_fixture("other", "work", Some("main"), true, 0, 30),
        git_worktree_fixture("linked", "work", Some("feat"), false, 0, 20),
    ];
    assert!(
        !worktrees_folded(&other_repo, &collapsed),
        "open choice carries to the other repo"
    );

    // A repo where the user folded stays folded when switching away and back.
    let mut folded = HashSet::new();
    toggle_worktrees_folded(&multi, &mut folded);
    assert!(worktrees_folded(&multi, &folded));
    assert!(worktrees_folded(&single, &folded));
    toggle_worktrees_folded(&multi, &mut folded);
    assert!(!worktrees_folded(&multi, &folded));
    assert!(!worktrees_folded(&other_repo, &folded));
}

#[test]
fn tab3_worktree_summary_error_shows_question_mark() {
    let mut header = panel_git_repo("repo", "main", None, false);
    if let GitHeader::Repository(info) = &mut header {
        let mut broken = git_worktree_fixture("broken", "work", Some("feature/x"), false, 0, 10);
        broken.summary_error = true;
        info.worktrees = vec![
            git_worktree_fixture("repo", "work", Some("main"), true, 0, 20),
            broken,
        ];
    }
    let model = panel_git_model(header);
    let frame = render_panel_frame(&model, false, 60, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    assert!(plain.contains("feature/x"), "{plain}");
    assert!(
        plain.contains(" ?"),
        "unknown summary must render as a meta question mark: {plain}"
    );
}

fn files_panel_model(root: std::path::PathBuf, expanded: &HashSet<String>) -> PanelModel {
    PanelModel {
        sessions: None,
        projects: Vec::new(),
        selected_name: Some("demo".to_string()),
        selected: None,
        view: PanelView::Files,
        files: build_file_tree(root, expanded),
        git: GitHeader::default(),
        plugin_views: PluginViewPanel::default(),
    }
}

fn dir_fixture(names: &[String], children: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in names {
        std::fs::create_dir(dir.path().join(name)).unwrap();
    }
    for name in children {
        std::fs::write(dir.path().join(name).join("child.txt"), "x\n").unwrap();
    }
    dir
}

#[test]
fn expanding_a_folder_near_the_bottom_keeps_the_clicked_row_visible() {
    let names: Vec<String> = (0..12).map(|i| format!("d{i:02}")).collect();
    let dir = dir_fixture(&names, &["d03"]);
    let root = dir.path().to_path_buf();
    let expanded = HashSet::new();
    let height = 8usize;
    let model = files_panel_model(root.clone(), &expanded);
    let top = render_panel_frame_with(
        &model,
        false,
        56,
        Some(height),
        &HashSet::new(),
        &HashMap::new(),
        0,
    );
    let target = PanelTarget::File {
        rel: "d03".to_string(),
        is_dir: true,
    };
    let clicked = top
        .hits
        .iter()
        .find(|hit| hit.target == target)
        .expect("folder near the bottom is visible");
    assert_eq!(clicked.row, height - 2, "clicked row is near the bottom");

    let mut expanded_after = expanded.clone();
    expanded_after.insert("d03".to_string());
    let expanded_model = files_panel_model(root.clone(), &expanded_after);
    let offset = files_offset_keeping_row(
        &expanded_model.files.rows,
        "d03",
        clicked.row,
        FILES_TREE_TOP_ROWS,
    )
    .expect("clicked row still exists after expansion");
    let after = render_panel_frame_with(
        &expanded_model,
        false,
        56,
        Some(height),
        &HashSet::new(),
        &HashMap::new(),
        offset,
    );
    let after_hit = after
        .hits
        .iter()
        .find(|hit| hit.target == target)
        .expect("clicked folder stays visible after expansion");
    assert_eq!(after_hit.row, clicked.row, "the row stays where it was");
    assert_eq!(hit_at(&after, after_hit.row, 0), Some(&target));
    assert!(after.text.contains("child.txt"), "{}", after.text);

    // A refresh that inserts rows above the clicked folder shifts its index;
    // the anchor adjustment moves the offset so the same screen row holds it.
    std::fs::create_dir(root.join("d00a")).unwrap();
    let shifted = files_panel_model(root.clone(), &expanded_after);
    let shifted_offset =
        files_offset_keeping_row(&shifted.files.rows, "d03", clicked.row, FILES_TREE_TOP_ROWS)
            .expect("clicked row still exists after refresh");
    assert_eq!(shifted_offset, offset + 1, "offset shifts with the row");
    let shifted_frame = render_panel_frame_with(
        &shifted,
        false,
        56,
        Some(height),
        &HashSet::new(),
        &HashMap::new(),
        shifted_offset,
    );
    let shifted_hit = shifted_frame
        .hits
        .iter()
        .find(|hit| hit.target == target)
        .expect("clicked folder is still visible");
    assert_eq!(shifted_hit.row, clicked.row, "row stays on its screen line");
}

#[test]
fn collapsing_a_folder_clamps_the_files_scroll_offset() {
    let names: Vec<String> = (0..12).map(|i| format!("d{i:02}")).collect();
    let dir = dir_fixture(&names, &["d11"]);
    let root = dir.path().to_path_buf();
    let mut expanded = HashSet::new();
    expanded.insert("d11".to_string());
    let expanded_model = files_panel_model(root.clone(), &expanded);
    let height = 8usize;
    let bottom = render_panel_frame_with(
        &expanded_model,
        false,
        56,
        Some(height),
        &HashSet::new(),
        &HashMap::new(),
        999,
    );
    assert!(bottom.max_scroll > 7, "expanded tree can scroll further");

    let mut offsets = ScrollOffsets::default();
    offsets.set(PanelView::Files, bottom.max_scroll);
    expanded.remove("d11");
    let collapsed_model = files_panel_model(root, &expanded);
    let collapsed = render_panel_frame_with(
        &collapsed_model,
        false,
        56,
        Some(height),
        &HashSet::new(),
        &HashMap::new(),
        offsets.get(PanelView::Files),
    );
    assert_eq!(collapsed.max_scroll, 7, "collapsed tree shrinks");
    offsets.clamp(PanelView::Files, collapsed.max_scroll);
    assert_eq!(offsets.get(PanelView::Files), 7);
    assert!(collapsed.text.lines().count() <= height);
    assert!(collapsed.hits.iter().all(|hit| hit.row < height));
}

#[test]
fn rerooting_the_files_tree_resets_its_scroll_offset() {
    let mut offsets = ScrollOffsets::default();
    offsets.set(PanelView::Files, 17);
    offsets.set(PanelView::Terminal, 4);
    let mut previous_root = None;
    let root_a = Some(std::path::PathBuf::from("/tmp/rex-a"));
    assert!(reset_files_scroll_on_reroot(
        &mut offsets,
        &mut previous_root,
        &root_a
    ));
    assert_eq!(offsets.get(PanelView::Files), 0);
    assert_eq!(
        offsets.get(PanelView::Terminal),
        4,
        "other views keep theirs"
    );

    offsets.set(PanelView::Files, 9);
    assert!(
        !reset_files_scroll_on_reroot(&mut offsets, &mut previous_root, &root_a),
        "same root leaves the offset alone"
    );
    assert_eq!(offsets.get(PanelView::Files), 9);

    let root_b = Some(std::path::PathBuf::from("/tmp/rex-b"));
    assert!(reset_files_scroll_on_reroot(
        &mut offsets,
        &mut previous_root,
        &root_b
    ));
    assert_eq!(offsets.get(PanelView::Files), 0, "re-root resets to top");
}

#[test]
fn branch_menu_job_for_target_maps_non_current_local_branch() {
    let mut header = panel_git_repo("repo", "main", None, false);
    if let GitHeader::Repository(info) = &mut header {
        info.branches = vec![
            git_branch_fixture("main", true, false, 20),
            git_branch_fixture("feature", false, false, 10),
            git_branch_fixture("origin/feature", false, true, 10),
        ];
    }
    let model = panel_git_model(header);
    assert_eq!(
        branch_menu_job_for_target(
            &PanelTarget::OpenGitCheckoutBranch {
                repo: std::path::PathBuf::from("/work/repo"),
                branch: "feature".to_string(),
                oid: "feature".to_string(),
            },
            &model,
        ),
        Some(NativeMenuJob::Branch {
            repo_root: std::path::PathBuf::from("/work/repo"),
            branch: "feature".to_string(),
            target: "main".to_string(),
        })
    );
    assert_eq!(
        branch_menu_job_for_target(&PanelTarget::FileBack, &model),
        None
    );
    assert_eq!(
        branch_menu_job_for_target(
            &PanelTarget::OpenGitCheckoutBranch {
                repo: std::path::PathBuf::from("/work/repo"),
                branch: "missing".to_string(),
                oid: "x".to_string(),
            },
            &model,
        ),
        None
    );
}

#[test]
fn branch_menu_compare_and_cancel_paths() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = menu_rex_script(dir.path());
    let _guard = RexBinGuard::set(&script);
    let (registry, _registry_dir) = test_panel_registry();
    let job = NativeMenuJob::Branch {
        repo_root: std::path::PathBuf::from("/work/repo"),
        branch: "feature".to_string(),
        target: "main".to_string(),
    };

    std::fs::write(dir.path().join("pick"), r#"{"id":"compare"}"#).unwrap();
    let compare = run_native_menu_job_with_bin(
        &registry,
        script.to_str().unwrap(),
        Some("session:s"),
        job.clone(),
    );
    assert_eq!(
        compare.effect,
        Some(NativeMenuEffect::Branch(
            BranchMenuEffect::CompareWithCurrent {
                repo_root: std::path::PathBuf::from("/work/repo"),
                base: "feature".to_string(),
                target: "main".to_string(),
            }
        ))
    );
    let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
    assert!(calls.contains("Compare with current…"), "{calls}");
    assert!(calls.contains("explorer_pick"), "{calls}");

    std::fs::write(dir.path().join("pick"), r#"{"id":"cancel"}"#).unwrap();
    let cancel =
        run_native_menu_job_with_bin(&registry, script.to_str().unwrap(), Some("session:s"), job);
    assert_eq!(cancel.effect, None);
    assert_eq!(cancel.notice, None);
}

#[test]
fn branch_menu_lists_and_emits_all_branch_actions() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let script = menu_rex_script(dir.path());
    let _guard = RexBinGuard::set(&script);
    let (registry, _registry_dir) = test_panel_registry();
    let repo_root = std::path::PathBuf::from("/work/repo");
    let job = NativeMenuJob::Branch {
        repo_root: repo_root.clone(),
        branch: "feature".to_string(),
        target: "main".to_string(),
    };

    let cases: [(&str, BranchMenuEffect); 6] = [
        (
            "new",
            BranchMenuEffect::CreateBranch {
                repo_root: repo_root.clone(),
                branch: "feature".to_string(),
                remote: false,
            },
        ),
        (
            "rename",
            BranchMenuEffect::RenameBranch {
                repo_root: repo_root.clone(),
                branch: "feature".to_string(),
            },
        ),
        (
            "delete",
            BranchMenuEffect::DeleteBranch {
                repo_root: repo_root.clone(),
                branch: "feature".to_string(),
            },
        ),
        (
            "set-upstream",
            BranchMenuEffect::SetUpstream {
                repo_root: repo_root.clone(),
                branch: "feature".to_string(),
            },
        ),
        (
            "merge",
            BranchMenuEffect::MergeIntoCurrent {
                repo_root: repo_root.clone(),
                branch: "feature".to_string(),
            },
        ),
        (
            "rebase",
            BranchMenuEffect::RebaseOnto {
                repo_root: repo_root.clone(),
                onto: "feature".to_string(),
            },
        ),
    ];
    for (choice, expected) in cases {
        std::fs::write(dir.path().join("pick"), format!(r#"{{"id":"{choice}"}}"#)).unwrap();
        let completion = run_native_menu_job_with_bin(
            &registry,
            script.to_str().unwrap(),
            Some("session:s"),
            job.clone(),
        );
        assert_eq!(
            completion.effect,
            Some(NativeMenuEffect::Branch(expected)),
            "choice {choice}"
        );
    }
    let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
    for label in [
        "New branch from here…",
        "Rename…",
        "Delete…",
        "Set upstream…",
        "Merge into current…",
        "Rebase current onto…",
    ] {
        assert!(calls.contains(label), "menu missing {label}: {calls}");
    }

    // Current and remote rows have their own item set and route to the pane.
    let current_job = NativeMenuJob::BranchRow {
        repo_root: repo_root.clone(),
        branch: "main".to_string(),
        remote: false,
        current: true,
    };
    std::fs::write(dir.path().join("pick"), r#"{"id":"new"}"#).unwrap();
    let current = run_native_menu_job_with_bin(
        &registry,
        script.to_str().unwrap(),
        Some("session:s"),
        current_job.clone(),
    );
    assert_eq!(
        current.effect,
        Some(NativeMenuEffect::Branch(BranchMenuEffect::CreateBranch {
            repo_root: repo_root.clone(),
            branch: "main".to_string(),
            remote: false,
        }))
    );
    std::fs::write(dir.path().join("pick"), r#"{"id":"rename"}"#).unwrap();
    let current = run_native_menu_job_with_bin(
        &registry,
        script.to_str().unwrap(),
        Some("session:s"),
        current_job,
    );
    assert_eq!(
        current.effect,
        Some(NativeMenuEffect::Branch(BranchMenuEffect::RenameBranch {
            repo_root: repo_root.clone(),
            branch: "main".to_string(),
        }))
    );
    let remote_job = NativeMenuJob::BranchRow {
        repo_root: repo_root.clone(),
        branch: "origin/feature".to_string(),
        remote: true,
        current: false,
    };
    std::fs::write(dir.path().join("pick"), r#"{"id":"new"}"#).unwrap();
    let remote = run_native_menu_job_with_bin(
        &registry,
        script.to_str().unwrap(),
        Some("session:s"),
        remote_job,
    );
    assert_eq!(
        remote.effect,
        Some(NativeMenuEffect::Branch(BranchMenuEffect::CreateBranch {
            repo_root,
            branch: "origin/feature".to_string(),
            remote: true,
        }))
    );
}

#[test]
fn tag_menu_job_for_target_maps_rows_and_routes_to_the_workspace() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut header = panel_git_repo("repo", "main", None, false);
    if let GitHeader::Repository(info) = &mut header {
        info.tags = vec![git_tag_fixture("v1.0", 100)];
    }
    let model = panel_git_model(header);
    let tag = git_tag_fixture("v1.0", 100);
    let target = PanelTarget::TagMenu {
        repo: std::path::PathBuf::from("/work/repo"),
        name: tag.name.clone(),
        oid: tag.oid.clone(),
    };
    assert_eq!(
        tag_menu_job_for_target(&target, &model),
        Some(NativeMenuJob::Tag {
            repo_root: std::path::PathBuf::from("/work/repo"),
            name: "v1.0".to_string(),
            oid: tag.oid.clone(),
        })
    );
    assert_eq!(
        tag_menu_job_for_target(
            &PanelTarget::TagMenu {
                repo: std::path::PathBuf::from("/work/repo"),
                name: "v1.0".to_string(),
                oid: "e".repeat(40),
            },
            &model,
        ),
        None
    );
    assert_eq!(
        tag_menu_job_for_target(
            &PanelTarget::TagMenu {
                repo: std::path::PathBuf::from("/work/other"),
                name: "v1.0".to_string(),
                oid: tag.oid.clone(),
            },
            &model,
        ),
        None
    );
    assert_eq!(
        tag_menu_job_for_target(&PanelTarget::FileBack, &model),
        None
    );

    let dir = tempfile::tempdir().unwrap();
    let script = menu_rex_script(dir.path());
    let _guard = RexBinGuard::set(&script);
    let (registry, _registry_dir) = test_panel_registry();
    let repo_root = std::path::PathBuf::from("/work/repo");
    let job = NativeMenuJob::Tag {
        repo_root: repo_root.clone(),
        name: "v1.0".to_string(),
        oid: tag.oid.clone(),
    };

    std::fs::write(dir.path().join("pick"), r#"{"id":"open"}"#).unwrap();
    let open = run_native_menu_job_with_bin(
        &registry,
        script.to_str().unwrap(),
        Some("session:s"),
        job.clone(),
    );
    assert_eq!(
        open.effect,
        Some(NativeMenuEffect::Tag(TagMenuEffect::OpenCommit {
            repo_root: repo_root.clone(),
            oid: tag.oid.clone(),
        }))
    );

    for (choice, action) in [
        ("push", crate::git_workspace::tag_action::TagAction::Push),
        (
            "delete",
            crate::git_workspace::tag_action::TagAction::Delete,
        ),
    ] {
        std::fs::write(dir.path().join("pick"), format!(r#"{{"id":"{choice}"}}"#)).unwrap();
        let completion = run_native_menu_job_with_bin(
            &registry,
            script.to_str().unwrap(),
            Some("session:s"),
            job.clone(),
        );
        assert_eq!(
            completion.effect,
            Some(NativeMenuEffect::Tag(TagMenuEffect::Action {
                repo_root: repo_root.clone(),
                name: "v1.0".to_string(),
                oid: tag.oid.clone(),
                action,
            })),
            "choice {choice}"
        );
    }
    let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
    for label in ["Open commit", "Push tag…", "Delete local tag", "Cancel"] {
        assert!(calls.contains(label), "menu missing {label}: {calls}");
    }
    std::fs::write(dir.path().join("pick"), r#"{"id":"cancel"}"#).unwrap();
    let cancel =
        run_native_menu_job_with_bin(&registry, script.to_str().unwrap(), Some("session:s"), job);
    assert_eq!(cancel.effect, None);
}

#[test]
fn tag_action_jobs_dispatch_through_the_action_worker() {
    let fake = std::sync::Arc::new(FakeRex::new());
    let (wake_tx, wake_rx) = std::sync::mpsc::channel();
    let worker = ActionWorker::spawn(fake.clone(), wake_tx);
    let mut gate = ActionGate::new();
    assert!(gate.submit(
        &worker,
        ActionJob::OpenGitTagAction {
            repo: std::path::PathBuf::from("/work/sandx"),
            session_id: Some("session:s".to_string()),
            name: "v1.0".to_string(),
            oid: "c".repeat(40),
            action: crate::git_workspace::tag_action::TagAction::Delete,
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    assert!(!done.navigation);
    gate.complete(&done, std::time::Instant::now());
    assert!(
        fake.calls().iter().any(|call| call
            == &format!(
                "open-git-tag-action /work/sandx Some(\"session:s\") v1.0 {} Delete",
                "c".repeat(40)
            )),
        "calls: {:?}",
        fake.calls()
    );
}

fn file_menu_model(root: &std::path::Path) -> PanelModel {
    let mut model = files_panel_model(root.to_path_buf(), &HashSet::new());
    for row in &mut model.files.rows {
        if row.rel == "secret.txt" || row.rel == "cache" {
            row.ignored = true;
        }
    }
    model
}

#[test]
fn file_menu_job_maps_rows_and_menu_entries_follow_kind_and_ignore_state() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::create_dir(root.join("docs")).unwrap();
    std::fs::create_dir(root.join("cache")).unwrap();
    std::fs::write(root.join("notes.txt"), "x\n").unwrap();
    std::fs::write(root.join("Makefile"), "x\n").unwrap();
    std::fs::write(root.join("secret.txt"), "x\n").unwrap();
    let model = file_menu_model(root);
    let canonical_root = root.canonicalize().unwrap();

    let notes = file_menu_job_for_target(
        &PanelTarget::File {
            rel: "notes.txt".into(),
            is_dir: false,
        },
        &model,
    )
    .expect("notes file is in the repo");
    match &notes {
        NativeMenuJob::File {
            is_dir,
            is_symlink,
            ignored,
            ignore: Some(ignore_target),
            ..
        } => {
            assert_eq!(ignore_target.repo_root, canonical_root);
            assert_eq!(
                ignore_target.path,
                rex_explorer_core::git::repo::RepoPath::new("notes.txt").unwrap()
            );
            assert!(!is_dir);
            assert!(!is_symlink);
            assert!(!ignored);
        }
        other => panic!("expected File job, got {other:?}"),
    }
    let labels = |items: &[PickItem]| -> Vec<String> {
        items.iter().map(|item| item.title.clone()).collect()
    };
    let notes_items = file_menu_items(
        Some(&rex_explorer_core::git::repo::RepoPath::new("notes.txt").unwrap()),
        false,
        false,
        false,
    );
    assert_eq!(
        labels(&notes_items),
        vec![
            "Open",
            "Add to .gitignore…",
            "Add to local exclude…",
            "Copy path",
            "Cancel",
        ]
    );
    let notes_options = file_ignore_options(
        &rex_explorer_core::git::repo::RepoPath::new("notes.txt").unwrap(),
        false,
        false,
        false,
    );
    assert_eq!(
        notes_options
            .iter()
            .map(|(kind, label)| (*kind, label.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (
                rex_explorer_core::git::ignore::IgnoreKind::File,
                "This file"
            ),
            (
                rex_explorer_core::git::ignore::IgnoreKind::Extension,
                "All `*.txt`"
            ),
        ]
    );

    // A directory offers only "this folder"; a file without an extension has
    // no "all *.ext" option; any ignored row hides the add entries entirely.
    let dir_options = file_ignore_options(
        &rex_explorer_core::git::repo::RepoPath::new("docs").unwrap(),
        true,
        false,
        false,
    );
    assert_eq!(
        dir_options
            .iter()
            .map(|(kind, label)| (*kind, label.as_str()))
            .collect::<Vec<_>>(),
        vec![(
            rex_explorer_core::git::ignore::IgnoreKind::Folder,
            "This folder"
        )]
    );
    let no_ext = file_ignore_options(
        &rex_explorer_core::git::repo::RepoPath::new("Makefile").unwrap(),
        false,
        false,
        false,
    );
    assert_eq!(no_ext.len(), 1);
    assert_eq!(
        no_ext[0].0,
        rex_explorer_core::git::ignore::IgnoreKind::File
    );
    let ignored_file = file_menu_items(
        Some(&rex_explorer_core::git::repo::RepoPath::new("secret.txt").unwrap()),
        false,
        false,
        true,
    );
    assert_eq!(labels(&ignored_file), vec!["Open", "Copy path", "Cancel"]);
    let ignored_dir = file_menu_items(
        Some(&rex_explorer_core::git::repo::RepoPath::new("cache").unwrap()),
        true,
        false,
        true,
    );
    assert_eq!(labels(&ignored_dir), vec!["Open", "Copy path", "Cancel"]);
    let ignored_dir_options = file_ignore_options(
        &rex_explorer_core::git::repo::RepoPath::new("cache").unwrap(),
        true,
        false,
        true,
    );
    assert!(ignored_dir_options.is_empty());

    assert!(
        file_menu_job_for_target(
            &PanelTarget::File {
                rel: "docs".into(),
                is_dir: true,
            },
            &model
        )
        .is_some()
    );
    assert_eq!(
        file_menu_job_for_target(&PanelTarget::FileBack, &model),
        None
    );
}

#[test]
fn ignore_cache_rebuilds_and_dims_the_row_after_a_gitignore_write() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::write(root.join("notes.txt"), "x\n").unwrap();
    let mut cache = IgnoreCache::new();
    let rules = cache.refresh(&root, &[]).expect("repository");
    assert!(!rules.is_ignored(&root.join("notes.txt"), false));
    let mut tree = build_file_tree(root.clone(), &HashSet::new());
    apply_ignored(&mut tree.rows, Some(&rules), &root);
    assert!(
        !tree
            .rows
            .iter()
            .find(|row| row.rel == "notes.txt")
            .unwrap()
            .ignored
    );

    std::fs::write(root.join(".gitignore"), "/notes.txt\n").unwrap();
    let rules = cache.refresh(&root, &[]).expect("repository");
    assert!(rules.is_ignored(&root.join("notes.txt"), false));
    let mut tree = build_file_tree(root.clone(), &HashSet::new());
    apply_ignored(&mut tree.rows, Some(&rules), &root);
    assert!(
        tree.rows
            .iter()
            .find(|row| row.rel == "notes.txt")
            .unwrap()
            .ignored
    );
    assert!(cache.rebuilds() >= 2);
}

#[test]
fn file_menu_outside_a_git_repo_keeps_open_and_copy_path() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "x\n").unwrap();
    let model = files_panel_model(dir.path().to_path_buf(), &HashSet::new());
    let job = file_menu_job_for_target(
        &PanelTarget::File {
            rel: "notes.txt".into(),
            is_dir: false,
        },
        &model,
    )
    .expect("files row keeps its menu outside a repository");
    match job {
        NativeMenuJob::File {
            rel,
            is_dir,
            is_symlink,
            ignore,
            ..
        } => {
            assert_eq!(rel, "notes.txt");
            assert!(!is_dir);
            assert!(!is_symlink);
            assert!(ignore.is_none());
        }
        other => panic!("expected File job, got {other:?}"),
    }
    let items = file_menu_items(None, false, false, false);
    assert_eq!(
        items
            .iter()
            .map(|item| item.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Open", "Copy path", "Cancel"]
    );
}

#[test]
fn file_menu_uses_nested_repository_for_rows_inside_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::create_dir_all(root.join("nested/.git")).unwrap();
    std::fs::write(root.join("outer.txt"), "x\n").unwrap();
    std::fs::write(root.join("nested/inner.txt"), "x\n").unwrap();
    let expanded: HashSet<String> = ["nested".to_string()].into_iter().collect();
    let model = files_panel_model(root.clone(), &expanded);

    let outer = match file_menu_job_for_target(
        &PanelTarget::File {
            rel: "outer.txt".into(),
            is_dir: false,
        },
        &model,
    )
    .expect("outer row job")
    {
        NativeMenuJob::File {
            ignore: Some(ignore),
            ..
        } => ignore,
        other => panic!("expected File job with ignore, got {other:?}"),
    };
    assert_eq!(outer.repo_root, root);
    assert_eq!(
        outer.path,
        rex_explorer_core::git::repo::RepoPath::new("outer.txt").unwrap()
    );

    let inner = match file_menu_job_for_target(
        &PanelTarget::File {
            rel: "nested/inner.txt".into(),
            is_dir: false,
        },
        &model,
    )
    .expect("nested row job")
    {
        NativeMenuJob::File {
            ignore: Some(ignore),
            ..
        } => ignore,
        other => panic!("expected File job with ignore, got {other:?}"),
    };
    assert_eq!(inner.repo_root, root.join("nested"));
    assert_eq!(
        inner.path,
        rex_explorer_core::git::repo::RepoPath::new("inner.txt").unwrap()
    );
}

#[cfg(unix)]
#[test]
fn file_menu_treats_symlinks_as_file_rules_and_skips_symlinked_ancestors() {
    if !panel_git_available() {
        return;
    }
    use rex_explorer_core::git::ignore::{
        AddStatus, IgnoreKind, IgnoreTarget, add_ignore_rule, ignore_pattern,
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    git_ok(&root, &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(root.join("a/b")).unwrap();
    std::fs::write(root.join("a/b/inner.txt"), "x\n").unwrap();
    std::os::unix::fs::symlink("a/b", root.join("linkdir")).unwrap();
    let expanded: HashSet<String> = ["linkdir".to_string()].into_iter().collect();
    let model = files_panel_model(root.clone(), &expanded);

    let link_job = file_menu_job_for_target(
        &PanelTarget::File {
            rel: "linkdir".into(),
            is_dir: true,
        },
        &model,
    )
    .expect("symlink row job");
    let ignore = match link_job {
        NativeMenuJob::File {
            is_dir,
            is_symlink,
            ignore,
            ..
        } => {
            assert!(is_dir, "a directory symlink still folds as a directory");
            assert!(is_symlink);
            ignore.expect("symlink row ignore target")
        }
        other => panic!("expected File job, got {other:?}"),
    };
    assert_eq!(
        file_ignore_options(&ignore.path, true, true, false),
        vec![(IgnoreKind::File, "This file".to_string())]
    );
    let pattern = ignore_pattern(&ignore.path, IgnoreKind::File).unwrap();
    assert_eq!(pattern, "/linkdir");
    let ctx = rex_explorer_core::git::repo::discover(&root).unwrap();
    let outcome = add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, &pattern).unwrap();
    assert_eq!(outcome.status, AddStatus::Added);
    assert!(
        git_cmd(
            &root,
            &["check-ignore", "--no-index", "-q", "--", "linkdir"]
        )
        .status
        .success(),
        "rule {pattern} matches linkdir"
    );

    let child = file_menu_job_for_target(
        &PanelTarget::File {
            rel: "linkdir/inner.txt".into(),
            is_dir: false,
        },
        &model,
    )
    .expect("row through symlinked dir job");
    match child {
        NativeMenuJob::File {
            is_symlink, ignore, ..
        } => {
            assert!(!is_symlink);
            assert!(
                ignore.is_none(),
                "rows through a symlinked directory get no ignore entries"
            );
        }
        other => panic!("expected File job, got {other:?}"),
    }
    assert_eq!(
        file_menu_items(None, false, false, false)
            .iter()
            .map(|item| item.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Open", "Copy path", "Cancel"]
    );
}

#[test]
fn file_menu_completion_routes_add_ignore_and_never_writes_from_the_sidebar() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(root.join("notes.txt"), "x\n").unwrap();
    let model = files_panel_model(root.clone(), &HashSet::new());
    let job = file_menu_job_for_target(
        &PanelTarget::File {
            rel: "notes.txt".into(),
            is_dir: false,
        },
        &model,
    )
    .expect("file row job");

    let script_root = tempfile::tempdir().unwrap();
    let body = r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/calls"
case " $* " in
  *" explorer_pick "*) ;;
  *) exit 1 ;;
esac
case " $* " in
  *"File · notes.txt"*) cat "$dir/pick1" ;;
  *"Add to .gitignore"*) cat "$dir/pick2" ;;
  *) exit 1 ;;
esac
"#;
    let script = write_fake_rex_script(script_root.path(), body);
    std::fs::write(
        script_root.path().join("pick1"),
        r#"{"id":"add-gitignore"}"#,
    )
    .unwrap();
    std::fs::write(script_root.path().join("pick2"), r#"{"id":"extension"}"#).unwrap();
    let (registry, _registry_dir) = test_panel_registry();
    let completion =
        run_native_menu_job_with_bin(&registry, script.to_str().unwrap(), Some("session:s"), job);
    assert_eq!(
        completion.effect,
        Some(NativeMenuEffect::File(FileMenuEffect::AddIgnore {
            repo_root: root.canonicalize().unwrap(),
            path: rex_explorer_core::git::repo::RepoPath::new("notes.txt").unwrap(),
            kind: rex_explorer_core::git::ignore::IgnoreKind::Extension,
            target: rex_explorer_core::git::ignore::IgnoreTarget::RepoGitignore,
        }))
    );
    assert!(
        !root.join(".gitignore").exists(),
        "the sidebar menu never writes ignore state itself"
    );
    let calls = std::fs::read_to_string(script_root.path().join("calls")).unwrap();
    assert!(calls.contains("All `*.txt`"), "{calls}");
    assert!(calls.contains("Add to local exclude"), "{calls}");
}

#[test]
fn file_menu_add_ignore_dispatches_through_the_action_worker() {
    let fake = std::sync::Arc::new(FakeRex::new());
    let (wake_tx, wake_rx) = std::sync::mpsc::channel();
    let worker = ActionWorker::spawn(fake.clone(), wake_tx);
    let mut gate = ActionGate::new();
    assert!(gate.submit(
        &worker,
        ActionJob::OpenGitAddIgnore {
            repo: std::path::PathBuf::from("/work/repo"),
            session_id: Some("session:s".to_string()),
            path: "src/a.txt".to_string(),
            kind: rex_explorer_core::git::ignore::IgnoreKind::File,
            target: rex_explorer_core::git::ignore::IgnoreTarget::RepoGitignore,
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    assert!(!done.navigation);
    gate.complete(&done, std::time::Instant::now());
    assert_eq!(
        fake.calls(),
        vec![
            "open-git-add-ignore /work/repo Some(\"session:s\") src/a.txt File RepoGitignore"
                .to_string()
        ],
        "calls: {:?}",
        fake.calls()
    );
}

#[test]
fn stash_menu_job_for_target_maps_rows_and_emits_all_actions() {
    let _lock = REX_BIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut header = panel_git_repo("repo", "main", None, false);
    if let GitHeader::Repository(info) = &mut header {
        info.stashes = vec![GitStashRow {
            name: "stash@{0}".into(),
            index: 0,
            sha: "d".repeat(40),
            subject: "wip stash".into(),
            author_time: 100,
        }];
    }
    let model = panel_git_model(header);
    let target = PanelTarget::StashMenu {
        repo: std::path::PathBuf::from("/work/repo"),
        index: 0,
        sha: "d".repeat(40),
    };
    assert_eq!(
        stash_menu_job_for_target(&target, &model),
        Some(NativeMenuJob::Stash {
            repo_root: std::path::PathBuf::from("/work/repo"),
            index: 0,
            sha: "d".repeat(40),
        })
    );
    assert_eq!(
        stash_menu_job_for_target(
            &PanelTarget::StashMenu {
                repo: std::path::PathBuf::from("/work/repo"),
                index: 0,
                sha: "e".repeat(40),
            },
            &model,
        ),
        None
    );
    assert_eq!(
        stash_menu_job_for_target(&PanelTarget::FileBack, &model),
        None
    );

    let dir = tempfile::tempdir().unwrap();
    let script = menu_rex_script(dir.path());
    let _guard = RexBinGuard::set(&script);
    let (registry, _registry_dir) = test_panel_registry();
    let repo_root = std::path::PathBuf::from("/work/repo");
    let job = NativeMenuJob::Stash {
        repo_root: repo_root.clone(),
        index: 0,
        sha: "d".repeat(40),
    };
    for (choice, action) in [
        (
            "apply",
            crate::git_workspace::stash_action::StashAction::Apply,
        ),
        ("pop", crate::git_workspace::stash_action::StashAction::Pop),
        (
            "drop",
            crate::git_workspace::stash_action::StashAction::Drop,
        ),
        (
            "branch",
            crate::git_workspace::stash_action::StashAction::Branch,
        ),
    ] {
        std::fs::write(dir.path().join("pick"), format!(r#"{{"id":"{choice}"}}"#)).unwrap();
        let completion = run_native_menu_job_with_bin(
            &registry,
            script.to_str().unwrap(),
            Some("session:s"),
            job.clone(),
        );
        assert_eq!(
            completion.effect,
            Some(NativeMenuEffect::Stash(StashMenuEffect::Action {
                repo_root: repo_root.clone(),
                index: 0,
                sha: "d".repeat(40),
                action,
            })),
            "choice {choice}"
        );
    }
    let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
    for label in ["Apply", "Pop", "Drop…", "Branch…"] {
        assert!(calls.contains(label), "menu missing {label}: {calls}");
    }
    std::fs::write(dir.path().join("pick"), r#"{"id":"cancel"}"#).unwrap();
    let cancel =
        run_native_menu_job_with_bin(&registry, script.to_str().unwrap(), Some("session:s"), job);
    assert_eq!(cancel.effect, None);
}

#[test]
fn stash_action_jobs_dispatch_through_the_action_worker() {
    let fake = std::sync::Arc::new(FakeRex::new());
    let (wake_tx, wake_rx) = std::sync::mpsc::channel();
    let worker = ActionWorker::spawn(fake.clone(), wake_tx);
    let mut gate = ActionGate::new();
    assert!(gate.submit(
        &worker,
        ActionJob::OpenGitStash {
            repo: std::path::PathBuf::from("/work/sandx"),
            session_id: Some("session:s".to_string()),
            index: 1,
            sha: "d".repeat(40),
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    assert!(!done.navigation);
    gate.complete(&done, std::time::Instant::now());
    assert!(
        fake.calls().iter().any(|call| call
            == &format!(
                "open-git-stash /work/sandx Some(\"session:s\") 1 {}",
                "d".repeat(40)
            )),
        "calls: {:?}",
        fake.calls()
    );
    assert!(gate.submit(
        &worker,
        ActionJob::OpenGitStashAction {
            repo: std::path::PathBuf::from("/work/sandx"),
            session_id: Some("session:s".to_string()),
            index: 1,
            sha: "d".repeat(40),
            action: crate::git_workspace::stash_action::StashAction::Drop,
        }
    ));
    let done = wait_completion(&worker, &wake_rx);
    assert!(!done.navigation);
    gate.complete(&done, std::time::Instant::now());
    assert!(
        fake.calls().iter().any(|call| call
            == &format!(
                "open-git-stash-action /work/sandx Some(\"session:s\") 1 {} Drop",
                "d".repeat(40)
            )),
        "calls: {:?}",
        fake.calls()
    );
}

#[test]
fn tab3_branch_rows_carry_menu_targets_for_current_and_remote_rows() {
    let mut header = panel_git_repo("repo", "main", None, false);
    if let GitHeader::Repository(info) = &mut header {
        info.branches = vec![
            git_branch_fixture("main", true, false, 20),
            git_branch_fixture("feature", false, false, 10),
            git_branch_fixture("origin/feature", false, true, 10),
        ];
    }
    let model = panel_git_model(header);
    let collapsed = HashSet::from(["git:branches:all".to_string()]);
    let frame = render_panel_frame(&model, false, 80, &collapsed);
    let menu_targets: Vec<&PanelTarget> = frame
        .hits
        .iter()
        .filter_map(|hit| hit.menu_target.as_ref())
        .collect();
    let current = menu_targets
        .iter()
        .find(|target| {
            matches!(
                target,
                PanelTarget::BranchMenu {
                    branch,
                    remote: false,
                    current: true,
                    ..
                } if branch == "main"
            )
        })
        .expect("current branch menu target");
    assert!(branch_menu_job_for_target(current, &model).is_some());
    let remote = menu_targets
        .iter()
        .find(|target| {
            matches!(
                target,
                PanelTarget::BranchMenu {
                    branch,
                    remote: true,
                    current: false,
                    ..
                } if branch == "origin/feature"
            )
        })
        .expect("remote branch menu target");
    assert!(branch_menu_job_for_target(remote, &model).is_some());
}

#[test]
fn files_size_is_hidden_on_deep_rows_when_the_name_has_fewer_than_four_cells() {
    let root = std::path::PathBuf::from("/repo");
    let size = DirSize {
        total: 4_300,
        entries: 1,
        capped: false,
        partial: false,
    };
    let mut rows = Vec::new();
    let mut rel = String::new();
    for depth in 0..=9 {
        let name = format!("d{depth}");
        rel = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        rows.push(FileRow {
            rel: rel.clone(),
            path: root.join(&rel),
            is_dir: true,
            depth,
            open: depth < 9,
            is_symlink: false,
            executable: false,
            size: None,
            dir_size: Some(size),
            ignored: false,
        });
    }
    let model = PanelModel {
        sessions: None,
        projects: Vec::new(),
        selected_name: Some("demo".to_string()),
        selected: None,
        view: PanelView::Files,
        files: FileTree {
            root: Some(root),
            rows,
            expanded: HashSet::new(),
            shown: None,
            error: None,
            files_size: FilesSize::All,
            dim_ignored: true,
        },
        git: GitHeader::default(),
        plugin_views: PluginViewPanel::default(),
    };
    let frame = render_panel_frame(&model, false, 30, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    let shallow = plain
        .lines()
        .find(|line| line.contains("d0"))
        .expect("d0 row");
    assert!(
        shallow.contains("4.2K"),
        "shallow row keeps its size: {shallow:?}"
    );
    let deep = plain
        .lines()
        .find(|line| line.contains("d9"))
        .expect("d9 row");
    assert!(deep.contains("d9"), "deep row keeps its name: {deep:?}");
    assert!(
        !deep.contains("4.2K"),
        "deep row hides the size so the name survives: {deep:?}"
    );
}

fn installed_view(
    plugin_id: &str,
    id: &str,
    title: &str,
) -> rex_explorer_plugin_api::InstalledView {
    rex_explorer_plugin_api::InstalledView {
        plugin_id: plugin_id.to_string(),
        declaration: rex_explorer_plugin_api::ViewDeclaration {
            id: id.to_string(),
            title: title.to_string(),
            refresh_secs: 60,
        },
    }
}

fn plugin_action(id: &str, label: &str) -> rex_explorer_plugin_api::ViewAction {
    rex_explorer_plugin_api::ViewAction {
        id: id.to_string(),
        label: label.to_string(),
        key: None,
        confirm: None,
        input: None,
        choices: None,
    }
}

fn plugin_row_model(view: rex_explorer_plugin_api::View, stale: Option<&str>) -> PanelModel {
    let mut model = live_model(Vec::new());
    model.view = PanelView::Plugins;
    model.plugin_views = PluginViewPanel {
        views: vec![installed_view("gh", &view.id, "Pull Requests")],
        selected: Some(0),
        entry: Some(ViewEntry {
            view: Some(view),
            stale: stale.map(str::to_string),
            fetched_at: None,
        }),
        ..Default::default()
    };
    model
}

#[test]
fn tab4_toolbar_icon_is_hidden_without_v2_views_and_shown_with_them() {
    let plain = live_model(Vec::new());
    let frame = render_panel_frame(&plain, false, 80, &HashSet::new());
    assert!(
        !frame.hits.iter().any(|hit| hit.target
            == PanelTarget::Toolbar {
                action: ToolbarAction::ViewPlugins
            }),
        "Tab4 must be hidden with no v2 views"
    );
    assert_eq!(
        frame
            .hits
            .iter()
            .filter(|hit| matches!(hit.target, PanelTarget::Toolbar { .. }))
            .count(),
        TOOLBAR.len()
    );

    let mut with_view = live_model(Vec::new());
    with_view.plugin_views.views = vec![installed_view("gh", "gh.prs", "Pull Requests")];
    let frame = render_panel_frame(&with_view, false, 80, &HashSet::new());
    assert!(
        frame
            .text
            .lines()
            .next()
            .unwrap()
            .contains(PLUGIN_TOOLBAR_ICON),
        "{}",
        frame.text
    );
    assert!(frame.hits.iter().any(|hit| hit.target
        == PanelTarget::Toolbar {
            action: ToolbarAction::ViewPlugins
        }));

    let mut installed_only = live_model(Vec::new());
    installed_only.plugin_views.installed = vec![InstalledPluginSummary {
        id: "gh".to_string(),
        version: "0.23.0".to_string(),
        enabled: false,
        valid: true,
        env_passthrough: Vec::new(),
        missing_env: Vec::new(),
    }];
    let frame = render_panel_frame(&installed_only, false, 80, &HashSet::new());
    assert!(
        frame
            .text
            .lines()
            .next()
            .unwrap()
            .contains(PLUGIN_TOOLBAR_ICON),
        "installed-but-disabled plugins keep the Tab4 toolbar icon: {}",
        frame.text
    );
    assert!(frame.hits.iter().any(|hit| hit.target
        == PanelTarget::Toolbar {
            action: ToolbarAction::ViewPlugins
        }));

    installed_only.view = PanelView::Plugins;
    let frame = render_panel_frame(&installed_only, false, 80, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    assert!(plain.contains("PLUGINS"), "{plain}");
    assert!(plain.contains("[○] gh 0.23.0 · enable"), "{plain}");
    assert!(plain.contains("No plugin views installed"), "{plain}");
    assert!(installed_only.plugin_views.selected_view().is_none());
}

#[test]
fn tab4_plugins_section_starts_folded_with_header_fold_hit() {
    let mut model = live_model(Vec::new());
    model.view = PanelView::Plugins;
    model.plugin_views.installed = vec![InstalledPluginSummary {
        id: "gh".to_string(),
        version: "0.23.0".to_string(),
        enabled: true,
        valid: true,
        env_passthrough: Vec::new(),
        missing_env: Vec::new(),
    }];
    let folded: HashSet<String> = ["plugins:installed".to_string()].into();
    let frame = render_panel_frame(&model, false, 80, &folded);
    let plain = strip_panel_ansi(&frame.text);
    assert!(plain.contains("▸ PLUGINS"), "{plain}");
    let header_line = plain
        .lines()
        .find(|line| line.contains("PLUGINS"))
        .expect("PLUGINS header");
    assert!(
        header_line.trim_end().ends_with('1'),
        "folded header keeps the count meta: {header_line:?}"
    );
    assert!(
        !plain.contains("[●] gh 0.23.0"),
        "folded hides plugin rows: {plain}"
    );
    assert!(
        !frame.hits.iter().any(
            |hit| matches!(&hit.target, PanelTarget::PluginToggle { plugin_id } if plugin_id == "gh")
        ),
        "folded plugin rows carry no hits"
    );
    let click = click_for_target(&frame, &PanelTarget::FoldPlugins).expect("header fold hit");
    assert_eq!(
        hit_at(&frame, click.row, 0),
        Some(&PanelTarget::FoldPlugins)
    );
}

#[test]
fn tab4_plugins_section_expanded_renders_toggle_rows() {
    let mut model = live_model(Vec::new());
    model.view = PanelView::Plugins;
    model.plugin_views.installed = vec![InstalledPluginSummary {
        id: "gh".to_string(),
        version: "0.23.0".to_string(),
        enabled: true,
        valid: true,
        env_passthrough: Vec::new(),
        missing_env: Vec::new(),
    }];
    let frame = render_panel_frame(&model, false, 80, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    assert!(plain.contains("▾ PLUGINS"), "{plain}");
    assert!(plain.contains("[●] gh 0.23.0 · disable"), "{plain}");
    let header = click_for_target(&frame, &PanelTarget::FoldPlugins).expect("header fold hit");
    assert_eq!(
        hit_at(&frame, header.row, 0),
        Some(&PanelTarget::FoldPlugins)
    );
    assert!(frame.hits.iter().any(|hit| hit.target
        == PanelTarget::PluginToggle {
            plugin_id: "gh".to_string(),
        }));

    let mut empty = live_model(Vec::new());
    empty.view = PanelView::Plugins;
    let frame = render_panel_frame(&empty, false, 80, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    assert!(
        !plain.contains("PLUGINS"),
        "empty installed list renders no section: {plain}"
    );
    assert!(
        !frame
            .hits
            .iter()
            .any(|hit| hit.target == PanelTarget::FoldPlugins),
        "empty installed list has no fold hit"
    );
}

#[test]
fn tab4_resolves_to_terminal_only_when_no_views_and_no_installed_plugins() {
    let empty = PluginViewPanel::default();
    assert_eq!(empty.resolve_view(PanelView::Plugins), PanelView::Terminal);
    assert_eq!(empty.resolve_view(PanelView::Git), PanelView::Git);

    let installed_only = PluginViewPanel {
        installed: vec![InstalledPluginSummary {
            id: "gh".to_string(),
            version: "0.23.0".to_string(),
            enabled: false,
            valid: true,
            env_passthrough: Vec::new(),
            missing_env: Vec::new(),
        }],
        ..Default::default()
    };
    assert_eq!(
        installed_only.resolve_view(PanelView::Plugins),
        PanelView::Plugins
    );

    let views_only = PluginViewPanel {
        views: vec![installed_view("gh", "gh.prs", "Pull Requests")],
        ..Default::default()
    };
    assert_eq!(
        views_only.resolve_view(PanelView::Plugins),
        PanelView::Plugins
    );
}

#[test]
fn tab4_renders_rows_badges_actions_with_hit_targets_and_keyboard_entries() {
    let mut open_action = plugin_action("open", "Open in browser");
    open_action.key = Some("o".to_string());
    let mut merge_action = plugin_action("merge", "Merge");
    merge_action.confirm = Some(rex_explorer_plugin_api::ActionConfirm {
        title: "Merge PR?".to_string(),
        detail: "Squash and merge".to_string(),
        danger: true,
    });
    let mut refresh = plugin_action("refresh", "Refresh");
    refresh.key = Some("R".to_string());
    let view = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "Pull Requests".to_string(),
        toolbar: vec![refresh],
        groups: vec![rex_explorer_plugin_api::ViewGroup {
            id: "open".to_string(),
            title: "Open".to_string(),
            rows: vec![
                rex_explorer_plugin_api::ViewRow {
                    id: "r1".to_string(),
                    title: "Fix the thing".to_string(),
                    subtitle: Some("#1 · alice".to_string()),
                    badges: vec![
                        rex_explorer_plugin_api::ViewBadge {
                            text: "ready".to_string(),
                            tone: rex_explorer_plugin_api::ViewTone::Ok,
                        },
                        rex_explorer_plugin_api::ViewBadge {
                            text: "wip".to_string(),
                            tone: rex_explorer_plugin_api::ViewTone::Warn,
                        },
                    ],
                    actions: vec![open_action, merge_action],
                },
                rex_explorer_plugin_api::ViewRow {
                    id: "r2".to_string(),
                    title: "No actions row".to_string(),
                    subtitle: None,
                    badges: Vec::new(),
                    actions: Vec::new(),
                },
            ],
        }],
        empty_text: Some("Nothing to review".to_string()),
        error_text: None,
    };
    let model = plugin_row_model(view, None);
    let frame = render_panel_frame(&model, false, 80, &HashSet::new());
    let text = &frame.text;
    assert!(text.contains("Pull Requests"), "{text}");
    assert!(text.contains("Fix the thing"), "{text}");
    assert!(text.contains("#1 · alice"), "{text}");
    assert!(text.contains("[ready]") && text.contains("[wip]"), "{text}");
    assert!(
        !text.contains("Open in browser") && !text.contains("(o)"),
        "row action hints are gone: {text}"
    );
    assert!(text.contains("R Refresh"), "{text}");

    // Rows are whole-row PluginRow hits (no PluginAction spans); the keyboard
    // action lookup still reaches the row actions. Toolbar resolves to
    // PluginToolbar.
    let row_hit = frame
        .hits
        .iter()
        .find(|hit| {
            matches!(
                &hit.target,
                PanelTarget::PluginRow { row_id, .. } if row_id == "r1"
            )
        })
        .expect("row hit");
    assert!(
        row_hit.cols.is_none(),
        "row target is whole-row: {row_hit:?}"
    );
    assert_eq!(
        hit_at(&frame, row_hit.row, 4),
        Some(&PanelTarget::PluginRow {
            plugin_id: "gh".to_string(),
            view_id: "gh.prs".to_string(),
            row_id: "r1".to_string(),
        })
    );
    assert!(
        hit_at(&frame, row_hit.row, 40)
            .is_some_and(|target| matches!(target, PanelTarget::PluginRow { .. })),
        "badge columns click the row"
    );
    assert!(
        !frame
            .hits
            .iter()
            .any(|hit| matches!(hit.target, PanelTarget::PluginAction { .. })),
        "no row action spans: {:?}",
        frame.hits
    );
    assert_eq!(
        plugin_action_for_key(&model.plugin_views, Some("r1"), 'o'),
        Some(PanelTarget::PluginAction {
            plugin_id: "gh".to_string(),
            view_id: "gh.prs".to_string(),
            row_id: Some("r1".to_string()),
            action_id: "open".to_string(),
        })
    );
    let toolbar_target = PanelTarget::PluginToolbar {
        plugin_id: "gh".to_string(),
        view_id: "gh.prs".to_string(),
        action_id: "refresh".to_string(),
    };
    let click = click_for_target(&frame, &toolbar_target).expect("toolbar click");
    assert_eq!(hit_at(&frame, click.row, click.col), Some(&toolbar_target));

    // Keyboard rows select rows (not action spans), including the second row.
    let entries = selectable_entries(&frame);
    let row_targets: Vec<&PanelTarget> = entries
        .iter()
        .map(|(_, _, target)| target)
        .filter(|target| matches!(target, PanelTarget::PluginRow { .. }))
        .collect();
    assert_eq!(row_targets.len(), 2, "{entries:?}");
    assert!(
        row_targets.iter().any(
            |target| matches!(target, PanelTarget::PluginRow { row_id, .. } if row_id == "r2")
        )
    );
}

#[test]
fn cut_word_breaks_on_word_boundaries_and_falls_back_to_char_cut() {
    assert_eq!(cut_word("hello", 5), "hello");
    assert_eq!(cut_word("hello", 10), "hello");
    assert_eq!(cut_word("hello", 0), "");
    assert_eq!(cut_word("hello", 1), "…");
    assert_eq!(cut_word("hello world again", 13), "hello world…");
    assert_eq!(cut_word("abcdefghij", 5), cut_to("abcdefghij", 5));
    // CJK glyphs occupy two cells and are never split in half.
    assert_eq!(cut_word("项目工程改进建议", 10), "项目工程…");
    let mixed = cut_word("项目 工程改进", 7);
    assert!(crate::render::visible_len(&mixed) <= 7, "{mixed:?}");
    assert_eq!(mixed, "项目…");
}

#[test]
fn tab4_badge_zone_is_flush_right_and_cuts_title_on_word_boundary() {
    let view = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "GitHub · bingryan/rex-explorer".to_string(),
        toolbar: Vec::new(),
        groups: vec![rex_explorer_plugin_api::ViewGroup {
            id: "approved".to_string(),
            title: "Approved".to_string(),
            rows: vec![rex_explorer_plugin_api::ViewRow {
                id: "r157".to_string(),
                title: "#157 feat: GitHub plugin rewrite".to_string(),
                subtitle: Some("legotime · feat/github-plugin-label · 2d".to_string()),
                badges: vec![rex_explorer_plugin_api::ViewBadge {
                    text: "Approved".to_string(),
                    tone: rex_explorer_plugin_api::ViewTone::Ok,
                }],
                actions: Vec::new(),
            }],
        }],
        empty_text: None,
        error_text: None,
    };
    let model = plugin_row_model(view, None);
    let frame = render_panel_frame(&model, false, 40, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    let line = plain
        .lines()
        .find(|line| line.contains("#157"))
        .expect("row line");
    assert_eq!(
        line, "  #157 feat: GitHub plugin…   [Approved]",
        "title cut at word boundary, badge flush right: {line:?}"
    );
    assert_eq!(crate::render::visible_len(line), 40, "{line:?}");
    assert!(!line.contains("rewri"), "no partial word: {line:?}");
    let row = plain.lines().position(|l| l.contains("#157")).unwrap();
    assert_eq!(
        hit_at(&frame, row, 38),
        Some(&PanelTarget::PluginRow {
            plugin_id: "gh".to_string(),
            view_id: "gh.prs".to_string(),
            row_id: "r157".to_string(),
        }),
        "badge cell clicks the row"
    );
}

/// Render a single Tab4 plugin row and return the plain row line.
fn render_tab4_single_row(title: &str, badge: &str, width: usize) -> String {
    let view = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "PRs".to_string(),
        toolbar: Vec::new(),
        groups: vec![rex_explorer_plugin_api::ViewGroup {
            id: "g".to_string(),
            title: "Open".to_string(),
            rows: vec![rex_explorer_plugin_api::ViewRow {
                id: "r1".to_string(),
                title: title.to_string(),
                subtitle: None,
                badges: vec![rex_explorer_plugin_api::ViewBadge {
                    text: badge.to_string(),
                    tone: rex_explorer_plugin_api::ViewTone::Ok,
                }],
                actions: Vec::new(),
            }],
        }],
        empty_text: None,
        error_text: None,
    };
    let model = plugin_row_model(view, None);
    let frame = render_panel_frame(&model, false, width, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    let row = frame
        .hits
        .iter()
        .find(|hit| matches!(hit.target, PanelTarget::PluginRow { .. }))
        .expect("row hit")
        .row;
    plain.lines().nth(row).expect("row line").to_string()
}

/// Assert the rendered row structurally instead of splitting it on spaces:
/// the title is `cut_word` at the budget left after the right-edge badge chip,
/// the gap is at least one column, and the 2/5 width floor holds exactly
/// (integer truncation would accept 6 columns where 6.4 is required at 16).
fn assert_tab4_row_layout(title: &str, badge: &str, width: usize, exact: Option<&str>) -> String {
    let line = render_tab4_single_row(title, badge, width);
    let zone_max = (width * 3 / 5).saturating_sub(3);
    let full_chip = format!("[{badge}]");
    let chip_text = if crate::render::visible_len(&full_chip) <= zone_max {
        badge.to_string()
    } else {
        cut_to(badge, zone_max.saturating_sub(2))
    };
    let chip = format!("[{chip_text}]");
    let zone_len = crate::render::visible_len(&chip);
    let budget = width - 2 - zone_len - 1;
    let expected_title = cut_word(title, budget);
    let gap = width - 2 - crate::render::visible_len(&expected_title) - zone_len;
    assert!(
        gap >= 1,
        "at least one gap column at width {width}: {line:?}"
    );
    let expected = format!("  {}{}{}", expected_title, " ".repeat(gap), chip);
    assert_eq!(line, expected, "exact layout at width {width}");
    if let Some(exact) = exact {
        assert_eq!(line, exact, "exact line at width {width}");
    }
    // (a) the line is exactly the requested width in visible columns.
    assert_eq!(crate::render::visible_len(&line), width, "{line:?}");
    // (b) the badge chip is flush right, ending at column `width`.
    assert!(line.ends_with(&chip), "chip at right edge: {line:?}");
    // (c) the title is a prefix of the input title and keeps the exact floor.
    let stem = expected_title.strip_suffix('…').unwrap_or(&expected_title);
    assert!(
        !stem.is_empty(),
        "non-empty title at width {width}: {line:?}"
    );
    assert!(
        title.starts_with(stem),
        "title starts with the input prefix at width {width}: {expected_title:?}"
    );
    assert!(
        crate::render::visible_len(&expected_title) * 5 >= width * 2,
        "title keeps an exact 2/5 floor at width {width}: {expected_title:?}"
    );
    line
}

#[test]
fn tab4_long_badge_shrinks_title_to_floor_and_stays_visible() {
    assert_tab4_row_layout(
        "#151 feat: merge GitHub pull request",
        "Changes requested",
        40,
        Some("  #151 feat: merge…  [Changes requested]"),
    );

    // Boundary widths around the narrowest width that renders the badge zone.
    assert_tab4_row_layout("ABCDEFGHIJKLMNOP", "okay", 16, Some("  ABCDEF… [okay]"));
    assert_tab4_row_layout("ABCDEFGHIJKLMNOP", "okay", 17, Some("  ABCDEFG… [okay]"));
}

#[test]
fn tab4_title_floor_holds_when_badge_zone_is_full() {
    let line = assert_tab4_row_layout(
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        "Supercalifragilistic",
        40,
        None,
    );
    assert!(
        line.trim_end().ends_with(']'),
        "badge stays visible: {line:?}"
    );
}

#[test]
fn tab4_multi_badge_rows_keep_order_and_drop_overflow_chips() {
    let badge = |text: &str, tone| rex_explorer_plugin_api::ViewBadge {
        text: text.to_string(),
        tone,
    };
    let view = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "PRs".to_string(),
        toolbar: Vec::new(),
        groups: vec![rex_explorer_plugin_api::ViewGroup {
            id: "g".to_string(),
            title: "Open".to_string(),
            rows: vec![
                rex_explorer_plugin_api::ViewRow {
                    id: "order".to_string(),
                    title: "Fix".to_string(),
                    subtitle: None,
                    badges: vec![
                        badge("wip", rex_explorer_plugin_api::ViewTone::Warn),
                        badge("ready", rex_explorer_plugin_api::ViewTone::Ok),
                    ],
                    actions: Vec::new(),
                },
                rex_explorer_plugin_api::ViewRow {
                    id: "overflow".to_string(),
                    title: "Overflow".to_string(),
                    subtitle: None,
                    badges: vec![
                        badge("Approved", rex_explorer_plugin_api::ViewTone::Ok),
                        badge("Checks passed", rex_explorer_plugin_api::ViewTone::Warn),
                        badge("ok", rex_explorer_plugin_api::ViewTone::Ok),
                    ],
                    actions: Vec::new(),
                },
            ],
        }],
        empty_text: None,
        error_text: None,
    };
    let model = plugin_row_model(view, None);
    let frame = render_panel_frame(&model, false, 40, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    let order = plain.lines().find(|line| line.contains("Fix")).unwrap();
    let wip = order.find("[wip]").expect("wip chip");
    let ready = order.find("[ready]").expect("ready chip");
    assert!(wip < ready, "plugin badge order preserved: {order:?}");
    let overflow = plain
        .lines()
        .find(|line| line.contains("Overflow"))
        .unwrap();
    assert!(overflow.contains("[Approved]"), "{overflow:?}");
    assert!(!overflow.contains("Checks passed"), "{overflow:?}");
    assert!(
        !overflow.contains("[ok]"),
        "overflow stops at the first non-fitting chip: {overflow:?}"
    );
    for line in plain.lines() {
        assert!(crate::render::visible_len(line) <= 40, "{line:?}");
    }

    let wide = render_panel_frame(&model, false, 56, &HashSet::new());
    let wide_plain = strip_panel_ansi(&wide.text);
    let overflow_wide = wide_plain
        .lines()
        .find(|line| line.contains("Overflow"))
        .unwrap();
    assert!(
        overflow_wide.contains("[Approved] [Checks passed]"),
        "{overflow_wide:?}"
    );
    assert!(
        !overflow_wide.contains("[ok]"),
        "the 30-cell badge zone stops before the third chip: {overflow_wide:?}"
    );
    assert_eq!(crate::render::visible_len(overflow_wide), 56);
}

#[test]
fn tab4_narrow_width_below_16_drops_badge_zone() {
    let view = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "PRs".to_string(),
        toolbar: Vec::new(),
        groups: vec![rex_explorer_plugin_api::ViewGroup {
            id: "g".to_string(),
            title: "Open".to_string(),
            rows: vec![rex_explorer_plugin_api::ViewRow {
                id: "r1".to_string(),
                title: "Fix the thing".to_string(),
                subtitle: None,
                badges: vec![rex_explorer_plugin_api::ViewBadge {
                    text: "Approved".to_string(),
                    tone: rex_explorer_plugin_api::ViewTone::Ok,
                }],
                actions: Vec::new(),
            }],
        }],
        empty_text: None,
        error_text: None,
    };
    let model = plugin_row_model(view, None);
    let frame = render_panel_frame(&model, false, 15, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    let row = plain
        .lines()
        .find(|line| line.contains("Fix the thing"))
        .expect("row line");
    assert_eq!(crate::render::visible_len(row), 15, "{row:?}");
    assert!(!plain.contains("[Approved]"), "{plain}");
}

fn keyed_action(id: &str, label: &str, key: &str) -> rex_explorer_plugin_api::ViewAction {
    let mut action = plugin_action(id, label);
    action.key = Some(key.to_string());
    action
}

#[test]
fn tab4_long_group_title_is_cut_to_one_line_and_drops_count() {
    let view = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "PRs".to_string(),
        toolbar: Vec::new(),
        groups: vec![rex_explorer_plugin_api::ViewGroup {
            id: "needs".to_string(),
            title: "Very long group name more words here".to_string(),
            rows: vec![rex_explorer_plugin_api::ViewRow {
                id: "r1".to_string(),
                title: "One".to_string(),
                subtitle: None,
                badges: Vec::new(),
                actions: Vec::new(),
            }],
        }],
        empty_text: None,
        error_text: None,
    };
    let model = plugin_row_model(view, None);
    let frame = render_panel_frame(&model, false, 24, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    let header = plain
        .lines()
        .find(|line| line.contains("Very long"))
        .expect("group header line");
    assert!(
        crate::render::visible_len(header) <= 24,
        "group header fits the pane: {header:?}"
    );
    let header_count = plain
        .lines()
        .filter(|line| line.contains("Very long"))
        .count();
    assert_eq!(header_count, 1, "group header stays on one line: {plain}");
    assert!(
        !header.trim_end().ends_with('1'),
        "count is dropped when it collides: {header:?}"
    );
    assert!(
        header.trim_end().ends_with('…'),
        "group title cut at word boundary: {header:?}"
    );
    assert!(
        frame.text.matches("Very long").count() == 1,
        "header painted once: {:?}",
        frame.text
    );
}

#[test]
fn tab4_toolbar_compact_form_fits_at_40_with_click_targets() {
    let view = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "GitHub".to_string(),
        toolbar: vec![
            keyed_action("mode", "Pull requests", "v"),
            keyed_action("mine", "Mine", "M"),
            keyed_action("refresh", "Refresh", "R"),
        ],
        groups: Vec::new(),
        empty_text: Some("No pull requests".to_string()),
        error_text: None,
    };
    let model = plugin_row_model(view, None);
    let frame = render_panel_frame(&model, true, 40, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    let line = plain
        .lines()
        .find(|line| line.contains("Pull requests"))
        .expect("toolbar line");
    assert_eq!(line, "  v Pull requests · M Mine · R Refresh", "{line:?}");
    assert!(crate::render::visible_len(line) <= 40, "{line:?}");
    let colored = frame
        .text
        .lines()
        .find(|line| line.contains("Pull requests"))
        .expect("colored toolbar line");
    assert!(
        colored.contains("\x1b[1;36mv\x1b[0m"),
        "key is painted with emphasis: {colored:?}"
    );
    assert!(
        colored.contains("\x1b[36mPull requests\x1b[0m"),
        "label keeps the toolbar color: {colored:?}"
    );
    assert!(
        !plain.contains("(v)"),
        "old parenthesised hint is gone: {plain}"
    );
    let row = plain
        .lines()
        .position(|line| line.contains("Pull requests"))
        .unwrap();
    let target = |action_id: &str| PanelTarget::PluginToolbar {
        plugin_id: "gh".to_string(),
        view_id: "gh.prs".to_string(),
        action_id: action_id.to_string(),
    };
    assert_eq!(hit_at(&frame, row, 2), Some(&target("mode")));
    assert_eq!(hit_at(&frame, row, 20), Some(&target("mine")));
    assert_eq!(hit_at(&frame, row, 29), Some(&target("refresh")));
}

#[test]
fn tab4_toolbar_falls_back_to_keys_and_stops_when_keys_do_not_fit() {
    let view = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "GitHub".to_string(),
        toolbar: vec![
            keyed_action("mode", "Pull requests", "v"),
            keyed_action("mine", "Mine", "M"),
            keyed_action("refresh", "Refresh", "R"),
        ],
        groups: Vec::new(),
        empty_text: Some("No pull requests".to_string()),
        error_text: None,
    };
    let model = plugin_row_model(view, None);
    let frame = render_panel_frame(&model, false, 10, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    let line = plain
        .lines()
        .find(|line| line.contains("v · M"))
        .expect("key-only toolbar line");
    assert_eq!(line, "  v · M", "{line:?}");
    assert!(
        !line.contains("Pull requests") && !line.contains("Mine"),
        "{line:?}"
    );
    assert!(
        line.contains('v') && line.contains('M') && !line.contains('R'),
        "first two keys present and third key absent from toolbar line: {line:?}"
    );
    let row = plain.lines().position(|line| line == "  v · M").unwrap();
    let target = |action_id: &str| PanelTarget::PluginToolbar {
        plugin_id: "gh".to_string(),
        view_id: "gh.prs".to_string(),
        action_id: action_id.to_string(),
    };
    assert_eq!(hit_at(&frame, row, 2), Some(&target("mode")));
    assert_eq!(hit_at(&frame, row, 6), Some(&target("mine")));
    assert!(click_for_target(&frame, &target("refresh")).is_none());
}

#[test]
fn tab4_group_headers_are_indented_with_right_aligned_counts() {
    let view = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "GitHub".to_string(),
        toolbar: Vec::new(),
        groups: vec![rex_explorer_plugin_api::ViewGroup {
            id: "needs".to_string(),
            title: "Needs review".to_string(),
            rows: vec![
                rex_explorer_plugin_api::ViewRow {
                    id: "r1".to_string(),
                    title: "One".to_string(),
                    subtitle: None,
                    badges: Vec::new(),
                    actions: Vec::new(),
                },
                rex_explorer_plugin_api::ViewRow {
                    id: "r2".to_string(),
                    title: "Two".to_string(),
                    subtitle: None,
                    badges: Vec::new(),
                    actions: Vec::new(),
                },
            ],
        }],
        empty_text: None,
        error_text: None,
    };
    let model = plugin_row_model(view, None);
    for width in [40usize, 56] {
        let frame = render_panel_frame(&model, false, width, &HashSet::new());
        let plain = strip_panel_ansi(&frame.text);
        let header = plain
            .lines()
            .find(|line| line.contains("Needs review"))
            .unwrap();
        assert!(header.starts_with("  Needs review"), "{header:?}");
        assert!(header.ends_with('2'), "count right-aligned: {header:?}");
        assert_eq!(
            crate::render::visible_len(header),
            width,
            "{header:?} at {width}"
        );
    }
}

#[test]
fn tab4_subtitles_drop_trailing_segments_before_truncating_words() {
    let row = |subtitle: &str| rex_explorer_plugin_api::ViewRow {
        id: "r1".to_string(),
        title: "Row".to_string(),
        subtitle: Some(subtitle.to_string()),
        badges: Vec::new(),
        actions: Vec::new(),
    };
    let render_subtitle = |subtitle: &str, width: usize| {
        let view = rex_explorer_plugin_api::View {
            id: "gh.prs".to_string(),
            title: "GitHub".to_string(),
            toolbar: Vec::new(),
            groups: vec![rex_explorer_plugin_api::ViewGroup {
                id: "g".to_string(),
                title: "Open".to_string(),
                rows: vec![row(subtitle)],
            }],
            empty_text: None,
            error_text: None,
        };
        let model = plugin_row_model(view, None);
        let frame = render_panel_frame(&model, false, width, &HashSet::new());
        strip_panel_ansi(&frame.text)
            .lines()
            .find(|line| line.starts_with("    "))
            .map(str::to_string)
            .expect("subtitle line")
    };

    let dropped_one = render_subtitle("legotime · feat/github-plugin-label · 2d", 40);
    assert_eq!(
        dropped_one, "    legotime · feat/github-plugin-label…",
        "{dropped_one:?}"
    );

    let dropped_more = render_subtitle("legotime · feat/github-plugin-label-very-long · 2d", 40);
    assert_eq!(dropped_more, "    legotime…", "{dropped_more:?}");

    let no_room_for_marker = render_subtitle("legotime · feat/x", 12);
    assert_eq!(no_room_for_marker, "    legotime", "{no_room_for_marker:?}");

    let single_segment = render_subtitle("alpha beta gamma delta", 24);
    assert_eq!(
        single_segment, "    alpha beta gamma…",
        "{single_segment:?}"
    );

    let no_separator_token = render_subtitle("supercalifragilistic", 16);
    assert!(no_separator_token.ends_with('…'), "{no_separator_token:?}");
    assert!(
        crate::render::visible_len(&no_separator_token) <= 16,
        "{no_separator_token:?}"
    );
}

#[test]
fn tab4_installed_rows_use_env_glyphs_and_drop_suffixes_whole() {
    let installed = |id: &str, version: &str, missing: Vec<String>| InstalledPluginSummary {
        id: id.to_string(),
        version: version.to_string(),
        enabled: true,
        valid: true,
        env_passthrough: vec!["GH_TOKEN".to_string()],
        missing_env: missing,
    };
    let view = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "GitHub".to_string(),
        toolbar: Vec::new(),
        groups: Vec::new(),
        empty_text: Some("No PRs".to_string()),
        error_text: None,
    };
    let mut model = plugin_row_model(view, None);
    model.plugin_views.installed = vec![
        installed("github", "0.4.0", Vec::new()),
        installed("warned", "0.1.0", vec!["GH_TOKEN".to_string()]),
    ];
    let frame = render_panel_frame(&model, false, 40, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    assert!(
        plain.contains("  [●] github 0.4.0 · env ✓ · disable"),
        "{plain}"
    );
    assert!(
        plain.contains("  [●] warned 0.1.0 · env ✗ · disable"),
        "{plain}"
    );
    assert!(!plain.contains("env approved"), "{plain}");

    let frame = render_panel_frame(&model, false, 30, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    let line = plain
        .lines()
        .find(|line| line.contains("github 0.4.0"))
        .expect("github row");
    assert_eq!(line, "  [●] github 0.4.0 · disable", "{line:?}");
    assert!(!line.contains("env"), "env glyph dropped first: {line:?}");

    let frame = render_panel_frame(&model, false, 26, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    let line = plain
        .lines()
        .find(|line| line.contains("github 0.4.0"))
        .expect("github row");
    assert_eq!(line, "  [●] github 0.4.0", "{line:?}");
    let row = plain
        .lines()
        .position(|l| l.contains("github 0.4.0"))
        .unwrap();
    let toggle = PanelTarget::PluginToggle {
        plugin_id: "github".to_string(),
    };
    assert_eq!(hit_at(&frame, row, 0), Some(&toggle));
    assert!(
        !frame
            .hits
            .iter()
            .any(|hit| hit.cols.is_some() && hit.target == toggle),
        "no partial action word span: {:?}",
        frame.hits
    );
}

#[test]
fn tab4_multiple_views_render_a_clickable_selector() {
    let view = rex_explorer_plugin_api::View {
        id: "gh.issues".to_string(),
        title: "Issues".to_string(),
        toolbar: Vec::new(),
        groups: Vec::new(),
        empty_text: Some("No issues".to_string()),
        error_text: None,
    };
    let mut model = plugin_row_model(view, None);
    model.plugin_views.views = vec![
        installed_view("gh", "gh.prs", "Pull Requests"),
        installed_view("gh", "gh.issues", "Issues"),
    ];
    model.plugin_views.selected = Some(1);
    let frame = render_panel_frame(&model, false, 80, &HashSet::new());
    assert!(frame.text.contains("Pull Requests") && frame.text.contains("Issues"));
    assert!(frame.text.contains("No issues"), "{}", frame.text);
    let target = PanelTarget::PluginView {
        plugin_id: "gh".to_string(),
        view_id: "gh.prs".to_string(),
    };
    let click = click_for_target(&frame, &target).expect("selector click");
    assert_eq!(hit_at(&frame, click.row, click.col), Some(&target));
}

#[test]
fn tab4_stale_line_keeps_rows_and_sanitizes_plugin_text() {
    let view = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "Evil \u{1b}[31mtitle\u{202e}".to_string(),
        toolbar: Vec::new(),
        groups: vec![rex_explorer_plugin_api::ViewGroup {
            id: "g".to_string(),
            title: "Group\u{2066}".to_string(),
            rows: vec![rex_explorer_plugin_api::ViewRow {
                id: "r1".to_string(),
                title: "Row \u{1b}]0;pwn\u{7}".to_string(),
                subtitle: None,
                badges: Vec::new(),
                actions: Vec::new(),
            }],
        }],
        empty_text: None,
        error_text: None,
    };
    let model = plugin_row_model(view, Some("timed out"));
    let frame = render_panel_frame(&model, false, 80, &HashSet::new());
    let text = &frame.text;
    assert!(text.contains("stale · timed out"), "{text}");
    assert!(
        text.contains("Row ]0;pwn"),
        "rows stay after a failure: {text}"
    );
    assert!(!text.contains('\u{1b}'), "no ESC survives: {text:?}");
    assert!(!text.contains('\u{202e}'));
    assert!(!text.contains('\u{2066}'));
    assert!(!text.contains('\u{7}'));
}

#[test]
fn tab4_action_keys_and_row_menu_lookup() {
    let mut open_action = plugin_action("open", "Open");
    open_action.key = Some("o".to_string());
    let mut merge_action = plugin_action("merge", "Merge");
    merge_action.confirm = Some(rex_explorer_plugin_api::ActionConfirm {
        title: "Merge?".to_string(),
        detail: String::new(),
        danger: true,
    });
    let mut refresh = plugin_action("refresh", "Refresh");
    refresh.key = Some("R".to_string());
    let view = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "PRs".to_string(),
        toolbar: vec![refresh],
        groups: vec![rex_explorer_plugin_api::ViewGroup {
            id: "g".to_string(),
            title: "Open".to_string(),
            rows: vec![rex_explorer_plugin_api::ViewRow {
                id: "r1".to_string(),
                title: "Row".to_string(),
                subtitle: None,
                badges: Vec::new(),
                actions: vec![open_action, merge_action],
            }],
        }],
        empty_text: None,
        error_text: None,
    };
    let model = plugin_row_model(view, None);
    assert_eq!(
        plugin_action_for_key(&model.plugin_views, Some("r1"), 'o'),
        Some(PanelTarget::PluginAction {
            plugin_id: "gh".to_string(),
            view_id: "gh.prs".to_string(),
            row_id: Some("r1".to_string()),
            action_id: "open".to_string(),
        })
    );
    assert_eq!(
        plugin_action_for_key(&model.plugin_views, None, 'R'),
        Some(PanelTarget::PluginToolbar {
            plugin_id: "gh".to_string(),
            view_id: "gh.prs".to_string(),
            action_id: "refresh".to_string(),
        })
    );
    assert_eq!(
        plugin_action_for_key(&model.plugin_views, Some("r1"), 'z'),
        None
    );
    assert_eq!(plugin_action_for_key(&model.plugin_views, None, 'o'), None);

    let row_target = PanelTarget::PluginRow {
        plugin_id: "gh".to_string(),
        view_id: "gh.prs".to_string(),
        row_id: "r1".to_string(),
    };
    match plugin_row_menu_job_for_target(&row_target, &model) {
        Some(NativeMenuJob::PluginRowMenu {
            actions, row_id, ..
        }) => {
            assert_eq!(row_id, "r1");
            assert_eq!(actions.len(), 2);
            assert!(actions[1].confirm.as_ref().unwrap().danger);
        }
        other => panic!("expected row menu job, got {other:?}"),
    }
    assert!(
        plugin_row_menu_job_for_target(
            &PanelTarget::PluginView {
                plugin_id: "gh".to_string(),
                view_id: "gh.prs".to_string(),
            },
            &model
        )
        .is_none()
    );
}

#[test]
fn tab4_action_keys_dispatch_from_model_without_hit_spans() {
    let mut open_action = plugin_action("open", "Open");
    open_action.key = Some("o".to_string());
    let mut merge_action = plugin_action("merge", "Merge");
    merge_action.key = Some("c".to_string());
    merge_action.confirm = Some(rex_explorer_plugin_api::ActionConfirm {
        title: "Merge?".to_string(),
        detail: String::new(),
        danger: true,
    });
    let mut close_action = plugin_action("close", "Close");
    close_action.key = Some("x".to_string());
    let mut refresh = plugin_action("refresh", "Refresh");
    refresh.key = Some("R".to_string());
    let view = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "PRs".to_string(),
        toolbar: vec![refresh],
        groups: vec![rex_explorer_plugin_api::ViewGroup {
            id: "g".to_string(),
            title: "Open".to_string(),
            rows: vec![rex_explorer_plugin_api::ViewRow {
                id: "r1".to_string(),
                title: "Row".to_string(),
                subtitle: None,
                badges: Vec::new(),
                actions: vec![open_action, merge_action, close_action],
            }],
        }],
        empty_text: None,
        error_text: None,
    };
    let model = plugin_row_model(view, None);
    let frame = render_panel_frame(&model, false, 80, &HashSet::new());
    assert!(
        !frame
            .hits
            .iter()
            .any(|hit| matches!(hit.target, PanelTarget::PluginAction { .. })),
        "rows render no action spans: {:?}",
        frame.hits
    );

    let view_worker = PluginViewWorker::fake();
    let (action_worker, jobs) = PluginActionWorker::recording();
    let (menu_worker, menu_jobs) = NativeMenuWorker::recording();
    let mut menu_dialog = MenuDialogState::new();
    let mut notice = None;
    let mut inflight = 0usize;

    // A selected row's key reaches the action worker directly.
    let target = super::run::dispatch_plugin_key(
        &model.plugin_views,
        Some("r1"),
        'o',
        &view_worker,
        &action_worker,
        &mut menu_dialog,
        &menu_worker,
        &mut notice,
        &mut inflight,
    )
    .expect("row action key resolves");
    assert_eq!(
        target,
        PanelTarget::PluginAction {
            plugin_id: "gh".to_string(),
            view_id: "gh.prs".to_string(),
            row_id: Some("r1".to_string()),
            action_id: "open".to_string(),
        }
    );
    let job = jobs
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("row key submits an action job");
    assert_eq!(job.plugin_id, "gh");
    assert_eq!(job.args.view_id, "gh.prs");
    assert_eq!(job.args.row_id.as_deref(), Some("r1"));
    assert_eq!(job.args.action_id, "open");
    assert_eq!(inflight, 1);

    // Toolbar keys dispatch without needing their rendered span clicked.
    let target = super::run::dispatch_plugin_key(
        &model.plugin_views,
        None,
        'R',
        &view_worker,
        &action_worker,
        &mut menu_dialog,
        &menu_worker,
        &mut notice,
        &mut inflight,
    )
    .expect("toolbar action key resolves");
    assert_eq!(
        target,
        PanelTarget::PluginToolbar {
            plugin_id: "gh".to_string(),
            view_id: "gh.prs".to_string(),
            action_id: "refresh".to_string(),
        }
    );
    let job = jobs
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("toolbar key submits an action job");
    assert_eq!(job.args.view_id, "gh.prs");
    assert_eq!(job.args.row_id, None);
    assert_eq!(job.args.action_id, "refresh");
    assert_eq!(inflight, 2);

    // A key bound to a confirm-style action opens the dialog, not the worker.
    let target = super::run::dispatch_plugin_key(
        &model.plugin_views,
        Some("r1"),
        'c',
        &view_worker,
        &action_worker,
        &mut menu_dialog,
        &menu_worker,
        &mut notice,
        &mut inflight,
    )
    .expect("confirm action key resolves");
    assert_eq!(
        target,
        PanelTarget::PluginAction {
            plugin_id: "gh".to_string(),
            view_id: "gh.prs".to_string(),
            row_id: Some("r1".to_string()),
            action_id: "merge".to_string(),
        }
    );
    match menu_jobs
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("confirm key opens the dialog job")
    {
        NativeMenuJob::PluginActionDialog {
            plugin_id,
            view_id,
            row_id,
            action,
        } => {
            assert_eq!(plugin_id, "gh");
            assert_eq!(view_id, "gh.prs");
            assert_eq!(row_id.as_deref(), Some("r1"));
            assert_eq!(action.id, "merge");
        }
        other => panic!("expected action dialog, got {other:?}"),
    }
    assert!(menu_dialog.is_open(), "dialog state is open");
    assert!(
        jobs.recv_timeout(std::time::Duration::from_millis(50))
            .is_err(),
        "confirm action never reaches the worker before confirmation"
    );
    assert_eq!(inflight, 2, "dialog does not count as an in-flight action");

    // Back-to-back row keys keep the row selected: the first action must not
    // drop the selection, so the second key resolves on the same row without
    // re-selecting it.
    let selected = Some(PanelTarget::PluginRow {
        plugin_id: "gh".to_string(),
        view_id: "gh.prs".to_string(),
        row_id: "r1".to_string(),
    });
    let selection = super::run::dispatch_plugin_key_for_selection(
        &model.plugin_views,
        selected.as_ref(),
        'o',
        &view_worker,
        &action_worker,
        &mut menu_dialog,
        &menu_worker,
        &mut notice,
        &mut inflight,
    )
    .expect("first row key resolves");
    assert_eq!(
        selection, selected,
        "row stays selected after its action key"
    );
    let job = jobs
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("first row key submits an action job");
    assert_eq!(job.args.action_id, "open");
    assert_eq!(job.args.row_id.as_deref(), Some("r1"));

    let selection = super::run::dispatch_plugin_key_for_selection(
        &model.plugin_views,
        selection.as_ref(),
        'x',
        &view_worker,
        &action_worker,
        &mut menu_dialog,
        &menu_worker,
        &mut notice,
        &mut inflight,
    )
    .expect("second row key resolves on the still-selected row");
    assert_eq!(
        selection, selected,
        "row stays selected after the second action key"
    );
    let job = jobs
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("second row key submits an action job");
    assert_eq!(job.args.action_id, "close");
    assert_eq!(job.args.row_id.as_deref(), Some("r1"));

    // Toolbar actions leave the selection unchanged.
    let selection = super::run::dispatch_plugin_key_for_selection(
        &model.plugin_views,
        selected.as_ref(),
        'R',
        &view_worker,
        &action_worker,
        &mut menu_dialog,
        &menu_worker,
        &mut notice,
        &mut inflight,
    )
    .expect("toolbar key resolves with a row selected");
    assert_eq!(selection, selected, "toolbar action keeps the row selected");
    let job = jobs
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("toolbar key submits an action job");
    assert_eq!(job.args.action_id, "refresh");

    // An unbound key is a no-op.
    assert!(
        super::run::dispatch_plugin_key(
            &model.plugin_views,
            Some("r1"),
            'z',
            &view_worker,
            &action_worker,
            &mut menu_dialog,
            &menu_worker,
            &mut notice,
            &mut inflight,
        )
        .is_none()
    );
    assert!(
        jobs.recv_timeout(std::time::Duration::from_millis(50))
            .is_err()
    );
}

#[test]
fn tab4_dialogs_before_execute_run_choices_input_and_confirm_in_order() {
    let (registry, _registry_dir) = test_panel_registry();
    let rex_dir = tempfile::tempdir().unwrap();
    let bin = menu_rex_script(rex_dir.path());
    std::fs::write(rex_dir.path().join("pick"), r#"{"id":"squash"}"#).unwrap();
    std::fs::write(rex_dir.path().join("input"), r#"{"text":"lgtm"}"#).unwrap();
    std::fs::write(rex_dir.path().join("confirm"), r#"{"confirmed":true}"#).unwrap();
    let action = rex_explorer_plugin_api::ViewAction {
        id: "merge".to_string(),
        label: "Merge PR".to_string(),
        key: None,
        confirm: Some(rex_explorer_plugin_api::ActionConfirm {
            title: "Merge PR?".to_string(),
            detail: "Squash and merge".to_string(),
            danger: true,
        }),
        input: Some(rex_explorer_plugin_api::ActionInput {
            prompt: "Merge message".to_string(),
            default: Some("lgtm".to_string()),
        }),
        choices: Some(vec![
            rex_explorer_plugin_api::ActionChoice {
                id: "squash".to_string(),
                label: "Squash".to_string(),
                subtitle: Some("current".to_string()),
                confirm: Some(rex_explorer_plugin_api::ActionConfirm {
                    title: "Squash merge PR?".to_string(),
                    detail: "Squashes the branch".to_string(),
                    danger: false,
                }),
            },
            rex_explorer_plugin_api::ActionChoice {
                id: "rebase".to_string(),
                label: "Rebase".to_string(),
                subtitle: None,
                confirm: None,
            },
        ]),
    };
    let done = run_native_menu_job_with_bin(
        &registry,
        bin.to_str().unwrap(),
        Some("session:s"),
        NativeMenuJob::PluginActionDialog {
            plugin_id: "gh".to_string(),
            view_id: "gh.prs".to_string(),
            row_id: Some("r1".to_string()),
            action: action.clone(),
        },
    );
    assert_eq!(
        done.effect,
        Some(NativeMenuEffect::PluginActionArgs {
            plugin_id: "gh".to_string(),
            view_id: "gh.prs".to_string(),
            row_id: Some("r1".to_string()),
            action_id: "merge".to_string(),
            input_value: Some("lgtm".to_string()),
            choice_id: Some("squash".to_string()),
            action: action.clone(),
        })
    );
    let calls = std::fs::read_to_string(rex_dir.path().join("calls")).unwrap();
    let pick = calls.find("explorer_pick").expect("pick called");
    let input = calls.find("explorer_git_input").expect("input called");
    let confirm = calls.find("explorer_git_confirm").expect("confirm called");
    assert!(pick < input && input < confirm, "{calls}");
    assert!(
        calls.contains("\\\"subtitle\\\":\\\"current\\\""),
        "{calls}"
    );
    assert!(calls.contains("Squash merge PR?"), "{calls}");
    assert!(!calls.contains("Merge PR?"), "{calls}");

    // Cancelling the confirm runs nothing.
    std::fs::write(rex_dir.path().join("confirm"), r#"{"confirmed":false}"#).unwrap();
    let cancelled = run_native_menu_job_with_bin(
        &registry,
        bin.to_str().unwrap(),
        Some("session:s"),
        NativeMenuJob::PluginActionDialog {
            plugin_id: "gh".to_string(),
            view_id: "gh.prs".to_string(),
            row_id: Some("r1".to_string()),
            action,
        },
    );
    assert_eq!(cancelled.effect, None);

    // A plain dialog-free row menu still returns the chosen action id.
    std::fs::write(rex_dir.path().join("pick"), r#"{"id":"open"}"#).unwrap();
    let chosen = run_native_menu_job_with_bin(
        &registry,
        bin.to_str().unwrap(),
        Some("session:s"),
        NativeMenuJob::PluginRowMenu {
            plugin_id: "gh".to_string(),
            view_id: "gh.prs".to_string(),
            row_id: "r1".to_string(),
            actions: vec![plugin_action("open", "Open")],
        },
    );
    assert_eq!(
        chosen.effect,
        Some(NativeMenuEffect::PluginActionChosen {
            plugin_id: "gh".to_string(),
            view_id: "gh.prs".to_string(),
            row_id: Some("r1".to_string()),
            action_id: "open".to_string(),
            action: plugin_action("open", "Open"),
        })
    );
}

fn run_comment_confirm(registry: &Registry, bin: &std::path::Path, body: &str) -> String {
    let rex_dir = bin.parent().unwrap();
    std::fs::write(
        rex_dir.join("input"),
        serde_json::json!({ "text": body }).to_string(),
    )
    .unwrap();
    std::fs::write(rex_dir.join("confirm"), r#"{"confirmed":true}"#).unwrap();
    let action = rex_explorer_plugin_api::ViewAction {
        id: "comment".to_string(),
        label: "Comment".to_string(),
        key: None,
        confirm: Some(rex_explorer_plugin_api::ActionConfirm {
            title: "Post comment?".to_string(),
            detail: "Body:".to_string(),
            danger: false,
        }),
        input: Some(rex_explorer_plugin_api::ActionInput {
            prompt: "Comment".to_string(),
            default: None,
        }),
        choices: None,
    };
    run_native_menu_job_with_bin(
        registry,
        bin.to_str().unwrap(),
        Some("session:s"),
        NativeMenuJob::PluginActionDialog {
            plugin_id: "gh".to_string(),
            view_id: "gh.prs".to_string(),
            row_id: Some("pr-1".to_string()),
            action,
        },
    );
    std::fs::read_to_string(rex_dir.join("calls")).unwrap()
}

#[test]
fn tab4_confirm_previews_the_first_80_chars_of_typed_input() {
    let (registry, _registry_dir) = test_panel_registry();
    let rex_dir = tempfile::tempdir().unwrap();
    let bin = menu_rex_script(rex_dir.path());
    let body: String = (0..100)
        .map(|index| char::from(b'a' + (index % 26) as u8))
        .collect();
    let calls = run_comment_confirm(&registry, &bin, &body);
    let preview: String = body.chars().take(80).collect();
    assert!(calls.contains(&format!("Body: {preview}")), "{calls}");
    assert!(
        !calls.contains(&body),
        "confirm must not show 100 chars: {calls}"
    );

    // Newlines, carriage returns, and ANSI escapes become spaces; the
    // preview stays single-line and carries no terminal escapes.
    let calls = run_comment_confirm(&registry, &bin, "a\nb\rc\x1b[31mred");
    assert!(calls.contains("Body: a b c [31mred"), "{calls}");
    assert!(!calls.contains('\x1b'), "{calls:?}");

    // Zero-width and bidi controls are stripped from the preview.
    let calls = run_comment_confirm(&registry, &bin, "a\u{200B}b\u{202E}c\u{2066}");
    assert!(calls.contains("Body: abc"), "{calls}");

    // Fullwidth multibyte input is truncated by chars, never mid-character.
    let wide = "Ａ".repeat(100);
    let calls = run_comment_confirm(&registry, &bin, &wide);
    let preview = "Ａ".repeat(80);
    assert!(calls.contains(&format!("Body: {preview}")), "{calls}");
    assert!(!calls.contains(&"Ａ".repeat(81)), "{calls}");

    // An all-control body has no displayable preview text.
    let calls = run_comment_confirm(&registry, &bin, "\n\r\t\x1b\u{7}");
    assert!(
        calls.contains("Body: (body contains no displayable text)"),
        "{calls}"
    );
}

#[test]
fn plugin_action_error_and_warning_notices_are_sanitized() {
    assert_eq!(
        plugin_notice_text("merge failed \x1b[31mnow\u{2028}\u{061C}"),
        "merge failed [31mnow"
    );
}

#[test]
fn tab4_error_text_is_shown_as_its_own_line_whenever_present() {
    let view = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "Pull Requests".to_string(),
        toolbar: Vec::new(),
        groups: vec![rex_explorer_plugin_api::ViewGroup {
            id: "g".to_string(),
            title: "Open".to_string(),
            rows: vec![rex_explorer_plugin_api::ViewRow {
                id: "r1".to_string(),
                title: "Row still visible".to_string(),
                subtitle: None,
                badges: Vec::new(),
                actions: Vec::new(),
            }],
        }],
        empty_text: Some("No rows".to_string()),
        error_text: Some("Could not refresh \x1b[31mnow\u{2028}".to_string()),
    };
    let model = plugin_row_model(view, None);
    let frame = render_panel_frame(&model, false, 80, &HashSet::new());
    let text = &frame.text;
    assert!(text.contains("Could not refresh [31mnow"), "{text}");
    assert!(text.contains("Row still visible"), "{text}");
    assert!(
        !text.contains('\u{1b}') && !text.contains('\u{2028}'),
        "{text:?}"
    );

    // Without rows, error_text replaces the generic "Nothing to show".
    let empty = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "Pull Requests".to_string(),
        toolbar: Vec::new(),
        groups: Vec::new(),
        empty_text: None,
        error_text: Some("Unavailable".to_string()),
    };
    let model = plugin_row_model(empty, None);
    let frame = render_panel_frame(&model, false, 80, &HashSet::new());
    assert!(frame.text.contains("Unavailable"), "{}", frame.text);
    assert!(!frame.text.contains("Nothing to show"), "{}", frame.text);
}

#[test]
fn tab4_choices_validate_ids_cap_at_50_and_verify_the_pick() {
    let (registry, _registry_dir) = test_panel_registry();
    let rex_dir = tempfile::tempdir().unwrap();
    let bin = menu_rex_script(rex_dir.path());
    let run = |choices: Vec<rex_explorer_plugin_api::ActionChoice>, picked: &str| {
        std::fs::write(
            rex_dir.path().join("pick"),
            format!(r#"{{"id":"{picked}"}}"#),
        )
        .unwrap();
        let action = rex_explorer_plugin_api::ViewAction {
            id: "merge".to_string(),
            label: "Merge".to_string(),
            key: None,
            confirm: None,
            input: None,
            choices: Some(choices),
        };
        run_native_menu_job_with_bin(
            &registry,
            bin.to_str().unwrap(),
            Some("session:s"),
            NativeMenuJob::PluginActionDialog {
                plugin_id: "gh".to_string(),
                view_id: "gh.prs".to_string(),
                row_id: None,
                action,
            },
        )
    };
    let choice = |id: &str| rex_explorer_plugin_api::ActionChoice {
        id: id.to_string(),
        label: id.to_string(),
        subtitle: None,
        confirm: None,
    };

    // Invalid choice ids never reach the picker.
    let done = run(vec![choice("bad id!"), choice("squash")], "squash");
    assert!(matches!(
        &done.effect,
        Some(NativeMenuEffect::PluginActionArgs {
            choice_id: Some(id),
            ..
        }) if id == "squash"
    ));
    let calls = std::fs::read_to_string(rex_dir.path().join("calls")).unwrap();
    assert!(!calls.contains("bad id!"), "{calls}");

    // A picker reply outside the offered list is dropped.
    let _ = std::fs::remove_file(rex_dir.path().join("calls"));
    let done = run(vec![choice("squash")], "forged");
    assert_eq!(done.effect, None);

    // At most 50 choices are offered; a pick beyond the cap is not valid.
    let _ = std::fs::remove_file(rex_dir.path().join("calls"));
    let many: Vec<_> = (0..60).map(|i| choice(&format!("c{i}"))).collect();
    let done = run(many.clone(), "c50");
    assert_eq!(done.effect, None, "choice 50 is beyond the cap");
    let calls = std::fs::read_to_string(rex_dir.path().join("calls")).unwrap();
    assert!(calls.contains("c49"), "kept through the 50th choice");
    assert!(!calls.contains("c50"), "offered list is capped: {calls}");
    let done = run(many, "c49");
    assert!(matches!(
        &done.effect,
        Some(NativeMenuEffect::PluginActionArgs {
            choice_id: Some(id),
            ..
        }) if id == "c49"
    ));
}

#[test]
fn tab4_menu_action_is_bound_to_view_and_keeps_confirm() {
    let (registry, _registry_dir) = test_panel_registry();
    let rex_dir = tempfile::tempdir().unwrap();
    let bin = menu_rex_script(rex_dir.path());
    std::fs::write(rex_dir.path().join("pick"), r#"{"id":"merge"}"#).unwrap();
    let mut action = plugin_action("merge", "Merge");
    action.confirm = Some(rex_explorer_plugin_api::ActionConfirm {
        title: "Merge?".to_string(),
        detail: String::new(),
        danger: true,
    });
    let chosen = run_native_menu_job_with_bin(
        &registry,
        bin.to_str().unwrap(),
        Some("session:s"),
        NativeMenuJob::PluginRowMenu {
            plugin_id: "gh".to_string(),
            view_id: "gh.prs".to_string(),
            row_id: "r1".to_string(),
            actions: vec![action.clone()],
        },
    );
    let NativeMenuEffect::PluginActionChosen {
        view_id,
        action: carried,
        ..
    } = chosen.effect.expect("chosen effect")
    else {
        panic!("expected PluginActionChosen");
    };
    assert_eq!(
        carried.confirm, action.confirm,
        "the full action including its host confirm travels with the effect"
    );

    // Repro: the menu was opened on view A, then Tab4 switched to view B
    // (which may even have its own action with the same id). The stale effect
    // must be dropped with a notice, not run against B or without A's confirm.
    let mut panel = PluginViewPanel {
        views: vec![
            installed_view("gh", "gh.prs", "Pull Requests"),
            installed_view("gh", "gh.issues", "Issues"),
        ],
        selected: Some(1),
        entry: None,
        ..Default::default()
    };
    let mismatch = plugin_ready_action(&panel, "gh", &view_id, carried.clone())
        .expect_err("view A action must not run while view B is selected");
    assert!(mismatch.contains("view changed"), "{mismatch}");
    assert!(!panel.shows_view("gh", &view_id));

    panel.selected = Some(0);
    let accepted = plugin_ready_action(&panel, "gh", &view_id, carried)
        .expect("matching view keeps the action");
    assert!(accepted.confirm.is_some(), "confirm is not dropped");
}

#[test]
fn tab4_menu_repro_a_to_b_same_row_and_action_id_drops_with_notice() {
    let (registry, _registry_dir) = test_panel_registry();
    let rex_dir = tempfile::tempdir().unwrap();
    let bin = menu_rex_script(rex_dir.path());

    let mut a_open = plugin_action("open", "Open A");
    a_open.confirm = Some(rex_explorer_plugin_api::ActionConfirm {
        title: "Open A?".to_string(),
        detail: "Confirm from view A".to_string(),
        danger: true,
    });
    let b_open = plugin_action("open", "Open B");
    let view_a = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "View A".to_string(),
        toolbar: Vec::new(),
        groups: vec![rex_explorer_plugin_api::ViewGroup {
            id: "g".to_string(),
            title: "A".to_string(),
            rows: vec![rex_explorer_plugin_api::ViewRow {
                id: "r1".to_string(),
                title: "Shared row".to_string(),
                subtitle: None,
                badges: Vec::new(),
                actions: vec![a_open.clone()],
            }],
        }],
        empty_text: None,
        error_text: None,
    };
    let view_b = rex_explorer_plugin_api::View {
        id: "gh.issues".to_string(),
        title: "View B".to_string(),
        toolbar: Vec::new(),
        groups: vec![rex_explorer_plugin_api::ViewGroup {
            id: "g".to_string(),
            title: "B".to_string(),
            rows: vec![rex_explorer_plugin_api::ViewRow {
                id: "r1".to_string(),
                title: "Shared row".to_string(),
                subtitle: None,
                badges: Vec::new(),
                actions: vec![b_open.clone()],
            }],
        }],
        empty_text: None,
        error_text: None,
    };
    let mut model = plugin_row_model(view_a, None);
    model.plugin_views.views = vec![
        installed_view("gh", "gh.prs", "View A"),
        installed_view("gh", "gh.issues", "View B"),
    ];
    model.plugin_views.selected = Some(0);

    // Open the row menu on view A's row and pick its "open" action.
    std::fs::write(rex_dir.path().join("pick"), r#"{"id":"open"}"#).unwrap();
    let target = PanelTarget::PluginRow {
        plugin_id: "gh".to_string(),
        view_id: "gh.prs".to_string(),
        row_id: "r1".to_string(),
    };
    let job = plugin_row_menu_job_for_target(&target, &model).expect("view A menu job");
    let chosen =
        run_native_menu_job_with_bin(&registry, bin.to_str().unwrap(), Some("session:s"), job);
    let NativeMenuEffect::PluginActionChosen {
        plugin_id,
        view_id,
        row_id,
        action: carried,
        ..
    } = chosen.effect.expect("chosen effect")
    else {
        panic!("expected PluginActionChosen");
    };
    assert_eq!(view_id, "gh.prs");
    assert_eq!(carried.confirm, a_open.confirm);

    // Switch Tab4 to view B, which has the same row/action id but a different
    // action with no confirm.
    model.plugin_views.selected = Some(1);
    model.plugin_views.entry = Some(ViewEntry {
        view: Some(view_b),
        stale: None,
        fetched_at: None,
    });
    assert_eq!(
        plugin_row_action(&model.plugin_views, "r1", "open"),
        Some(&b_open),
        "view B has its own action under the same id"
    );

    let rejected = plugin_ready_action(&model.plugin_views, &plugin_id, &view_id, carried)
        .expect_err("stale view A pick must be dropped");
    assert!(
        rejected.contains("plugin view changed; action cancelled"),
        "the drop is reported as a notice: {rejected}"
    );
    assert_eq!(row_id.as_deref(), Some("r1"));
    assert!(
        b_open.confirm.is_none(),
        "view B's action would not have run A's confirm"
    );
}

#[test]
fn plugin_action_effects_validate_against_the_job_context() {
    let job_repo = tempfile::tempdir().unwrap();
    let other_repo = tempfile::tempdir().unwrap();
    let sub = job_repo.path().join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let context = rex_explorer_plugin_api::ViewContext {
        cwd: Some(job_repo.path().display().to_string()),
        repo_root: Some(job_repo.path().display().to_string()),
        common_git_dir: None,
        branch: None,
        remotes: Vec::new(),
    };
    let completion = PluginActionCompletion {
        plugin_id: "gh".to_string(),
        view_id: "gh.prs".to_string(),
        row_id: None,
        action_id: "open".to_string(),
        pane_launch: true,
        result: Ok(serde_json::json!({})),
        context,
    };
    let value = serde_json::json!({
        "effects": [{
            "type": "run_in_pane",
            "argv": ["echo", "hi"],
            "cwd": sub,
            "label": "Pane",
            "placement": "split"
        }]
    });
    let effects = completion.validate_result(&value);
    assert_eq!(
        effects.run_in_pane.len(),
        1,
        "the action's own context accepts its cwd: {:?}",
        effects.warnings
    );

    // The same effect against a different repo root (as if the current
    // focused-terminal context were used) would be rejected.
    let outside = serde_json::json!({
        "effects": [{
            "type": "run_in_pane",
            "argv": ["echo", "hi"],
            "cwd": other_repo.path(),
            "label": "Pane",
            "placement": "split"
        }]
    });
    let rejected = completion.validate_result(&outside);
    assert!(rejected.run_in_pane.is_empty());
    assert!(!rejected.warnings.is_empty());
}

fn write_env_test_plugin(
    data_dir: &std::path::Path,
    id: &str,
    env_names: &[&str],
) -> std::path::PathBuf {
    let plugin_dir = data_dir.join("plugins").join(id);
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let mut manifest = String::new();
    if !env_names.is_empty() {
        let names = env_names
            .iter()
            .map(|name| format!("\"{name}\""))
            .collect::<Vec<_>>()
            .join(", ");
        manifest.push_str(&format!("env_passthrough = [{names}]\n\n"));
    }
    manifest.push_str(&format!(
        "[plugin]\nid = \"{id}\"\nname = \"Test {id}\"\nversion = \"1.2.3\"\napi_version = \"2\"\n\n[[plugin.views]]\nid = \"{id}.view\"\ntitle = \"View\"\n\n[entrypoint]\ncommand = \"{id}-plugin\"\n"
    ));
    std::fs::write(plugin_dir.join("plugin.toml"), manifest).unwrap();
    data_dir.join("database.sqlite")
}

fn init_test_plugin_db(data_dir: &std::path::Path, db_path: &std::path::Path) {
    let _ = scan_installed(data_dir, db_path);
}

fn set_test_plugin_enabled(db_path: &std::path::Path, id: &str, enabled: bool) {
    let mut db = rex_explorer_storage::Database::open(db_path).unwrap();
    db.migrate().unwrap();
    db.plugin_repo().set_enabled(id, enabled).unwrap();
}

fn test_plugin_enabled(db_path: &std::path::Path, id: &str) -> bool {
    let db = rex_explorer_storage::Database::open(db_path).unwrap();
    db.plugin_repo().get(id).unwrap().unwrap().enabled
}

fn test_plugin_approved(db_path: &std::path::Path, id: &str) -> Vec<String> {
    let db = rex_explorer_storage::Database::open(db_path).unwrap();
    crate::plugin_cmd::approved_env_passthrough(&db, id)
}

#[test]
fn tab4_render_shows_installed_rows_and_env_approval_row() {
    let view = rex_explorer_plugin_api::View {
        id: "gh.prs".to_string(),
        title: "Pull Requests".to_string(),
        toolbar: Vec::new(),
        groups: Vec::new(),
        empty_text: Some("No PRs".to_string()),
        error_text: None,
    };
    let mut model = plugin_row_model(view, None);
    model.plugin_views.views = vec![installed_view("gh", "gh.prs", "Pull Requests")];
    model.plugin_views.selected = Some(0);
    model.plugin_views.installed = vec![
        InstalledPluginSummary {
            id: "gh".to_string(),
            version: "0.23.0".to_string(),
            enabled: true,
            valid: true,
            env_passthrough: vec!["GH_TOKEN".to_string()],
            missing_env: Vec::new(),
        },
        InstalledPluginSummary {
            id: "zeta".to_string(),
            version: "1.0.0".to_string(),
            enabled: false,
            valid: true,
            env_passthrough: vec!["Z_TOKEN".to_string()],
            missing_env: vec!["Z_TOKEN".to_string()],
        },
        InstalledPluginSummary {
            id: "broken".to_string(),
            version: String::new(),
            enabled: false,
            valid: false,
            env_passthrough: Vec::new(),
            missing_env: Vec::new(),
        },
    ];
    model.plugin_views.unapproved_env = vec!["GH_TOKEN".to_string(), "GITHUB_TOKEN".to_string()];
    let frame = render_panel_frame(&model, true, 100, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    assert!(plain.contains("PLUGINS"), "{plain}");
    assert!(plain.contains("[●] gh 0.23.0 · env ✓ · disable"), "{plain}");
    assert!(plain.contains("[○] zeta 1.0.0 · enable"), "{plain}");
    assert!(plain.contains("(invalid)"), "{plain}");
    assert!(
        frame
            .text
            .lines()
            .any(|line| line.contains("\x1b[2m · disable")),
        "action word is dim: {}",
        frame.text
    );
    assert!(
        plain.contains("env not approved: GH_TOKEN, GITHUB_TOKEN · Enter to approve"),
        "{plain}"
    );
    let env_line = frame
        .text
        .lines()
        .find(|line| line.contains("env not approved"))
        .expect("env approval line");
    assert!(
        env_line.contains("\x1b["),
        "env approval row is colored yellow: {env_line:?}"
    );
    let gh_toggle = PanelTarget::PluginToggle {
        plugin_id: "gh".to_string(),
    };
    let hit = frame
        .hits
        .iter()
        .find(|hit| hit.target == gh_toggle)
        .expect("gh toggle hit");
    assert_eq!(hit_at(&frame, hit.row, 0), Some(&gh_toggle));
    let gh_line = plain
        .lines()
        .find(|line| line.contains("[●] gh 0.23.0"))
        .expect("gh row");
    let action_start =
        crate::render::visible_len(&gh_line[..gh_line.find("disable").expect("disable word")]);
    let action_span = frame
        .hits
        .iter()
        .find(|hit| hit.cols.is_some() && hit.target == gh_toggle)
        .expect("disable action span");
    assert_eq!(
        action_span.cols,
        Some((action_start, action_start + "disable".len()))
    );
    let zeta_toggle = PanelTarget::PluginToggle {
        plugin_id: "zeta".to_string(),
    };
    assert!(frame.hits.iter().any(|hit| hit.target == zeta_toggle));
    let zeta_line = plain
        .lines()
        .find(|line| line.contains("[○] zeta 1.0.0"))
        .expect("zeta row");
    let enable_start =
        crate::render::visible_len(&zeta_line[..zeta_line.find("enable").expect("enable word")]);
    assert!(
        frame
            .hits
            .iter()
            .any(|hit| hit.cols == Some((enable_start, enable_start + "enable".len())))
    );
    assert!(
        !frame
            .hits
            .iter()
            .any(|hit| matches!(&hit.target, PanelTarget::PluginToggle { plugin_id } if plugin_id == "broken"))
    );
    let env_target = PanelTarget::PluginEnvApprove {
        plugin_id: "gh".to_string(),
    };
    let click = click_for_target(&frame, &env_target).expect("env approval click");
    assert_eq!(hit_at(&frame, click.row, click.col), Some(&env_target));
}

#[test]
fn tab4_invalid_installed_plugin_is_not_toggleable() {
    let mut model = live_model(Vec::new());
    model.view = PanelView::Plugins;
    model.plugin_views.installed = vec![InstalledPluginSummary {
        id: "broken".to_string(),
        version: String::new(),
        enabled: false,
        valid: false,
        env_passthrough: Vec::new(),
        missing_env: Vec::new(),
    }];
    let frame = render_panel_frame(&model, false, 80, &HashSet::new());
    let plain = strip_panel_ansi(&frame.text);
    assert!(plain.contains("PLUGINS"), "{plain}");
    assert!(plain.contains("(invalid)"), "{plain}");
    assert!(
        !plain.contains("enable") && !plain.contains("disable"),
        "invalid rows carry no action word: {plain}"
    );
    assert!(
        !frame
            .hits
            .iter()
            .any(|hit| matches!(hit.target, PanelTarget::PluginToggle { .. })),
        "invalid rows carry no toggle target"
    );
    assert!(frame.hits.iter().any(|hit| hit.target
        == PanelTarget::Toolbar {
            action: ToolbarAction::ViewPlugins
        }));
}

#[test]
fn plugin_toggle_disable_is_immediate_without_prompt() {
    let (registry, _registry_dir) = test_panel_registry();
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path();
    let db_path = write_env_test_plugin(data_dir, "gh", &["GH_TOKEN"]);
    init_test_plugin_db(data_dir, &db_path);
    let rex_dir = tempfile::tempdir().unwrap();
    let bin = menu_rex_script(rex_dir.path());
    let completion = run_native_menu_job_with_bin(
        &registry,
        bin.to_str().unwrap(),
        Some("session:s"),
        NativeMenuJob::PluginToggle {
            plugin_id: "gh".to_string(),
            db_path: db_path.clone(),
        },
    );
    assert_eq!(
        completion.effect,
        Some(NativeMenuEffect::PluginSettingsChanged {
            plugin_id: "gh".to_string()
        })
    );
    assert!(!test_plugin_enabled(&db_path, "gh"));
    assert!(
        !rex_dir.path().join("calls").exists(),
        "disable must not open a picker"
    );
}

#[test]
fn plugin_toggle_enable_prompts_and_records_approval() {
    let (registry, _registry_dir) = test_panel_registry();
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path();
    let db_path = write_env_test_plugin(data_dir, "gh", &["GH_TOKEN", "GITHUB_TOKEN"]);
    init_test_plugin_db(data_dir, &db_path);
    set_test_plugin_enabled(&db_path, "gh", false);
    let rex_dir = tempfile::tempdir().unwrap();
    let bin = menu_rex_script(rex_dir.path());
    std::fs::write(rex_dir.path().join("pick"), r#"{"id":"approve"}"#).unwrap();
    let completion = run_native_menu_job_with_bin(
        &registry,
        bin.to_str().unwrap(),
        Some("session:s"),
        NativeMenuJob::PluginToggle {
            plugin_id: "gh".to_string(),
            db_path: db_path.clone(),
        },
    );
    assert_eq!(
        completion.effect,
        Some(NativeMenuEffect::PluginSettingsChanged {
            plugin_id: "gh".to_string()
        })
    );
    assert!(test_plugin_enabled(&db_path, "gh"));
    assert_eq!(
        test_plugin_approved(&db_path, "gh"),
        vec!["GH_TOKEN".to_string(), "GITHUB_TOKEN".to_string()]
    );
    let calls = std::fs::read_to_string(rex_dir.path().join("calls")).unwrap();
    assert!(calls.contains("explorer_pick"), "{calls}");
    assert!(
        calls.contains("Plugin 'gh' wants to pass environment variables"),
        "{calls}"
    );
    assert!(calls.contains("GH_TOKEN, GITHUB_TOKEN"), "{calls}");
    assert!(calls.contains("Approve"), "{calls}");
    assert!(calls.contains("Enable without env"), "{calls}");
    assert!(calls.contains("Cancel"), "{calls}");
}

#[test]
fn plugin_toggle_enable_cancel_and_without_leave_expected_state() {
    let (registry, _registry_dir) = test_panel_registry();
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path();
    let db_path = write_env_test_plugin(data_dir, "gh", &["GH_TOKEN"]);
    init_test_plugin_db(data_dir, &db_path);
    set_test_plugin_enabled(&db_path, "gh", false);
    let rex_dir = tempfile::tempdir().unwrap();
    let bin = menu_rex_script(rex_dir.path());
    std::fs::write(rex_dir.path().join("pick"), r#"{"id":"cancel"}"#).unwrap();
    let cancelled = run_native_menu_job_with_bin(
        &registry,
        bin.to_str().unwrap(),
        Some("session:s"),
        NativeMenuJob::PluginToggle {
            plugin_id: "gh".to_string(),
            db_path: db_path.clone(),
        },
    );
    assert_eq!(cancelled.effect, None);
    assert!(!test_plugin_enabled(&db_path, "gh"));
    assert!(test_plugin_approved(&db_path, "gh").is_empty());

    std::fs::write(rex_dir.path().join("pick"), r#"{"id":"without"}"#).unwrap();
    let without = run_native_menu_job_with_bin(
        &registry,
        bin.to_str().unwrap(),
        Some("session:s"),
        NativeMenuJob::PluginToggle {
            plugin_id: "gh".to_string(),
            db_path: db_path.clone(),
        },
    );
    assert_eq!(
        without.effect,
        Some(NativeMenuEffect::PluginSettingsChanged {
            plugin_id: "gh".to_string()
        })
    );
    assert!(test_plugin_enabled(&db_path, "gh"));
    assert!(
        test_plugin_approved(&db_path, "gh").is_empty(),
        "enable without env must not record an approval"
    );
}

#[test]
fn plugin_toggle_enable_without_env_is_immediate() {
    let (registry, _registry_dir) = test_panel_registry();
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path();
    let db_path = write_env_test_plugin(data_dir, "plain", &[]);
    init_test_plugin_db(data_dir, &db_path);
    set_test_plugin_enabled(&db_path, "plain", false);
    let rex_dir = tempfile::tempdir().unwrap();
    let bin = menu_rex_script(rex_dir.path());
    let completion = run_native_menu_job_with_bin(
        &registry,
        bin.to_str().unwrap(),
        Some("session:s"),
        NativeMenuJob::PluginToggle {
            plugin_id: "plain".to_string(),
            db_path: db_path.clone(),
        },
    );
    assert_eq!(
        completion.effect,
        Some(NativeMenuEffect::PluginSettingsChanged {
            plugin_id: "plain".to_string()
        })
    );
    assert!(test_plugin_enabled(&db_path, "plain"));
    assert!(
        !rex_dir.path().join("calls").exists(),
        "no env names means no permission prompt"
    );
}

fn sidebar_sections_test_model() -> PanelModel {
    PanelModel {
        sessions: Some(Vec::new()),
        projects: Vec::new(),
        selected_name: None,
        selected: None,
        view: PanelView::Terminal,
        files: FileTree::default(),
        git: GitHeader::default(),
        plugin_views: PluginViewPanel::default(),
    }
}

fn sidebar_sections_test_history() -> crate::history::HistoryFeed {
    crate::history::HistoryFeed {
        rows: vec![crate::history::HistorySession {
            id: "session:1".to_string(),
            agent: "claude".to_string(),
            cwd: None,
            title: "Earlier work".to_string(),
            last_active: 0,
            tokens: 0,
            cost: None,
            model: None,
        }],
        today: crate::history::TodaySummary {
            sessions: 1,
            tokens: 42,
            cost: None,
            magpie_credits: None,
            agents: 1,
            per_agent: vec![crate::history::AgentUsageToday {
                agent: "claude".to_string(),
                tokens: 42,
                cost: 0.0,
            }],
        },
    }
}

fn sidebar_section_headers(lines: &[String]) -> Vec<&'static str> {
    const HEADERS: [&str; 5] = ["SPACES", "AGENTS", "HISTORY", "PROJECTS", "USAGE"];
    lines
        .iter()
        .filter_map(|line| {
            HEADERS
                .iter()
                .copied()
                .find(|header| line.starts_with(header))
        })
        .collect()
}

fn render_sidebar_sections(sections: &[SidebarSection]) -> Vec<String> {
    let model = sidebar_sections_test_model();
    let history = sidebar_sections_test_history();
    workspace_content(
        &model,
        false,
        80,
        &HashSet::new(),
        &HashMap::new(),
        false,
        &history,
        crate::appearance::Theme::DARK,
        sections,
    )
    .0
}

#[test]
fn sidebar_sections_default_order_when_config_missing_or_empty() {
    let (sections, unknown) = parse_sidebar_sections(&[]);
    assert_eq!(sections, SidebarSection::ALL.to_vec());
    assert!(unknown.is_empty());

    let config: rex_explorer_core::config::GlobalConfig = toml::from_str(
        r#"
        [sidebar]
        sections = []
        "#,
    )
    .unwrap();
    let (sections, unknown) = parse_sidebar_sections(&config.sidebar.sections);
    assert_eq!(sections, SidebarSection::ALL.to_vec());
    assert!(unknown.is_empty());

    let lines = render_sidebar_sections(&SidebarSection::ALL);
    assert_eq!(
        sidebar_section_headers(&lines),
        ["SPACES", "AGENTS", "HISTORY", "PROJECTS", "USAGE"]
    );

    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        load_sidebar_sections(&dir.path().join("missing.toml")),
        SidebarSection::ALL.to_vec()
    );
}

#[test]
fn sidebar_sections_reordered_follow_config_order() {
    let ids: Vec<String> = ["usage", "projects", "spaces", "agents", "history"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let (sections, unknown) = parse_sidebar_sections(&ids);
    assert!(unknown.is_empty());
    let lines = render_sidebar_sections(&sections);
    assert_eq!(
        sidebar_section_headers(&lines),
        ["USAGE", "PROJECTS", "SPACES", "AGENTS", "HISTORY"]
    );
}

#[test]
fn sidebar_sections_hidden_when_omitted_and_spaces_agents_decoupled() {
    let (sections, unknown) = parse_sidebar_sections(&["spaces".to_string(), "usage".to_string()]);
    assert!(unknown.is_empty());
    let lines = render_sidebar_sections(&sections);
    assert_eq!(sidebar_section_headers(&lines), ["SPACES", "USAGE"]);

    // Hiding SPACES must not hide AGENTS (they no longer share one guard),
    // and hiding AGENTS must not hide SPACES.
    let (agents_only, _) = parse_sidebar_sections(&["agents".to_string()]);
    assert_eq!(
        sidebar_section_headers(&render_sidebar_sections(&agents_only)),
        ["AGENTS"]
    );
    let (spaces_only, _) = parse_sidebar_sections(&["spaces".to_string()]);
    assert_eq!(
        sidebar_section_headers(&render_sidebar_sections(&spaces_only)),
        ["SPACES"]
    );
}

#[test]
fn sidebar_sections_unknown_ids_are_ignored_and_warned() {
    let ids = vec![
        "Spaces".to_string(),
        "bogus".to_string(),
        "usage".to_string(),
    ];
    let (sections, unknown) = parse_sidebar_sections(&ids);
    assert_eq!(
        sections,
        vec![SidebarSection::Spaces, SidebarSection::Usage]
    );
    assert_eq!(unknown, vec!["bogus".to_string()]);
    assert_eq!(
        sidebar_section_headers(&render_sidebar_sections(&sections)),
        ["SPACES", "USAGE"]
    );

    // A config with only unknown ids falls back to the default order rather
    // than a blank sidebar.
    let (sections, unknown) = parse_sidebar_sections(&["bogus".to_string()]);
    assert_eq!(sections, SidebarSection::ALL.to_vec());
    assert_eq!(unknown, vec!["bogus".to_string()]);

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[sidebar]\nsections = [\"usage\", \"projects\"]\n").unwrap();
    assert_eq!(
        load_sidebar_sections(&path),
        vec![SidebarSection::Usage, SidebarSection::Projects]
    );
}

#[test]
fn plugin_env_approve_writes_only_missing_names_into_approval() {
    let (registry, _registry_dir) = test_panel_registry();
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path();
    let db_path = write_env_test_plugin(data_dir, "gh", &["GH_TOKEN", "GITHUB_TOKEN", "GH_HOST"]);
    init_test_plugin_db(data_dir, &db_path);
    let mut db = rex_explorer_storage::Database::open(&db_path).unwrap();
    db.migrate().unwrap();
    crate::plugin_cmd::approve_env_passthrough(&db, "gh", &["GH_TOKEN".to_string()]).unwrap();
    drop(db);
    let rex_dir = tempfile::tempdir().unwrap();
    let bin = menu_rex_script(rex_dir.path());
    std::fs::write(rex_dir.path().join("pick"), r#"{"id":"approve"}"#).unwrap();
    let completion = run_native_menu_job_with_bin(
        &registry,
        bin.to_str().unwrap(),
        Some("session:s"),
        NativeMenuJob::PluginEnvApprove {
            plugin_id: "gh".to_string(),
            db_path: db_path.clone(),
        },
    );
    assert_eq!(
        completion.effect,
        Some(NativeMenuEffect::PluginSettingsChanged {
            plugin_id: "gh".to_string()
        })
    );
    let approved = test_plugin_approved(&db_path, "gh");
    for name in ["GH_TOKEN", "GITHUB_TOKEN", "GH_HOST"] {
        assert!(
            approved.iter().any(|item| item == name),
            "approved now includes {name}: {approved:?}"
        );
    }
    assert_eq!(approved.len(), 3, "nothing extra is approved: {approved:?}");
    assert!(test_plugin_enabled(&db_path, "gh"));
    let calls = std::fs::read_to_string(rex_dir.path().join("calls")).unwrap();
    assert!(calls.contains("explorer_pick"), "{calls}");
    assert!(calls.contains("GITHUB_TOKEN, GH_HOST"), "{calls}");
    assert!(
        !calls.contains("GH_TOKEN, GITHUB_TOKEN, GH_HOST"),
        "already-approved names are not in the prompt: {calls}"
    );
    assert!(
        calls.contains("Approve") && calls.contains("Cancel"),
        "{calls}"
    );
    assert!(!calls.contains("Enable without env"), "{calls}");
}
