use super::*;

/// The viewer block already open in the panel's window, if any. Looks for a
/// placed block labelled `rex-explorer viewer` that shares the panel's
/// `window_id` in `rex block ls --json`. Split from the call so the shape is
/// testable without a server.
pub fn parse_viewer_block(json: &str, own: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let blocks = value.get("blocks")?.as_array()?;
    let find = |id: &str| {
        blocks.iter().find(|b| {
            b.get("block_id")
                .and_then(|v| v.as_str())
                .is_some_and(|b_id| b_id == id)
        })
    };
    let own_window = find(own)?
        .get("window_id")
        .and_then(|v| v.as_str())?
        .to_string();
    blocks.iter().find_map(|block| {
        if block
            .get("placement")
            .and_then(|v| v.as_str())
            .unwrap_or("placed")
            != "placed"
        {
            return None;
        }
        if block.get("label").and_then(|v| v.as_str()) != Some(crate::viewer::VIEWER_LABEL) {
            return None;
        }
        if block.get("window_id").and_then(|v| v.as_str()) != Some(own_window.as_str()) {
            return None;
        }
        let id = block.get("block_id").and_then(|v| v.as_str())?;
        (id != own).then(|| id.to_string())
    })
}

/// One row of `rex block ls --json`: what quick-open needs to choose the
/// viewer, the panel, and their window without the panel process's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockEntry {
    pub block_id: String,
    pub window_id: Option<String>,
    pub label: Option<String>,
    pub placement: String,
}

pub fn parse_block_entries(json: &str) -> Option<Vec<BlockEntry>> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let blocks = value.get("blocks")?.as_array()?;
    let mut out = Vec::with_capacity(blocks.len());
    for block in blocks {
        let Some(block_id) = block.get("block_id").and_then(|v| v.as_str()) else {
            continue;
        };
        let window_id = block
            .get("window_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|window| !window.is_empty())
            .map(str::to_string);
        let label = block
            .get("label")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let placement = block
            .get("placement")
            .and_then(|v| v.as_str())
            .unwrap_or("placed")
            .to_string();
        out.push(BlockEntry {
            block_id: block_id.to_string(),
            window_id,
            label,
            placement,
        });
    }
    Some(out)
}

/// The window holding a placed block, if the listing knows the block.
pub fn find_block_window(entries: &[BlockEntry], block_id: &str) -> Option<String> {
    entries
        .iter()
        .find(|entry| entry.block_id == block_id && entry.placement == "placed")
        .and_then(|entry| entry.window_id.clone())
}

/// The first placed block with this label in the given window.
pub fn find_placed_label_in_window(
    entries: &[BlockEntry],
    window_id: &str,
    label: &str,
) -> Option<String> {
    entries
        .iter()
        .find(|entry| {
            entry.placement == "placed"
                && entry.window_id.as_deref() == Some(window_id)
                && entry.label.as_deref() == Some(label)
        })
        .map(|entry| entry.block_id.clone())
}

/// The new block's id from `rex run --json`: `{"block_ids":["block:…"]}`.
pub fn parse_run_block(json: &str) -> Option<String> {
    parse_run_target(json).1
}

/// The new window and block ids from `rex run --json`:
/// `{"window_id":"window:…","block_ids":["block:…"],"revision":…}`.
pub fn parse_run_target(json: &str) -> (Option<String>, Option<String>) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return (None, None);
    };
    let window_id = value
        .get("window_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let block_id = value
        .get("block_ids")
        .and_then(|v| v.as_array())
        .and_then(|ids| ids.first())
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    (window_id, block_id)
}

/// Hand a file to a viewer block over its socket, retrying while the pane
/// finishes starting. Returns whether the request was written; a false lets
/// the caller fall back to the sidebar's inline view.
pub(crate) fn send_view_request(
    block: &str,
    request: &crate::viewer::ViewRequest,
    wait_ms: u64,
) -> bool {
    use std::io::Write;
    let socket = crate::viewer::socket_path(block);
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
    let line = request.to_json();
    loop {
        if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&socket)
            && stream.write_all(line.as_bytes()).is_ok()
            && stream.write_all(b"\n").is_ok()
            && stream.flush().is_ok()
        {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Wait until the viewer's socket accepts a connection, which says the pane
/// process is up and listening. The initial file was passed on its command
/// line, so no request needs sending — and skipping it avoids a second paint
/// before the pane is sized.
pub(crate) fn wait_for_viewer(block: &str, wait_ms: u64) -> bool {
    let socket = crate::viewer::socket_path(block);
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
    loop {
        if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// How much of the window the content area gets when it is split from the
/// sidebar (the sidebar keeps the other 28%).
pub(crate) const CONTENT_RATIO: f64 = 0.72;

/// A detached terminal block left over in `session.list_blocks --json`, if
/// any. Used to put the terminal back when the panel lost its in-memory
/// `hidden_terminal` (a panel restart while the viewer is open) and to keep
/// the file tree rooted at the terminal's cwd while the viewer covers it.
pub fn parse_detached_terminal(json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let blocks = value.get("blocks")?.as_array()?;
    blocks.iter().find_map(|block| {
        if block.get("placement").and_then(|v| v.as_str()) != Some("detached") {
            return None;
        }
        let label = block.get("label").and_then(|v| v.as_str()).unwrap_or("");
        if label == PANEL_LABEL
            || label == crate::viewer::VIEWER_LABEL
            || label == crate::git_workspace::layer::WORKSPACE_LABEL
        {
            return None;
        }
        let is_terminal = block
            .get("creator_name")
            .and_then(|v| v.as_str())
            .is_some_and(|c| c == "com.superlogical.terminal");
        if !is_terminal {
            return None;
        }
        block
            .get("block_id")
            .and_then(|v| v.as_str())
            .map(str::to_string)
    })
}

pub(crate) fn rex_session_list_blocks(rex: &str, session: &str) -> Option<String> {
    let out = std::process::Command::new(rex)
        .args([
            "--autostart=false",
            "-s",
            session,
            "api",
            "call",
            "session.list_blocks",
        ])
        .arg(serde_json::json!({ "session_id": session }).to_string())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub(crate) fn detached_terminal(rex: &str, session: &str) -> Option<String> {
    rex_session_list_blocks(rex, session).and_then(|json| parse_detached_terminal(&json))
}

pub(crate) fn rex_api_call(
    rex: &str,
    session: &str,
    method: &str,
    args: serde_json::Value,
) -> bool {
    std::process::Command::new(rex)
        .args(["--autostart=false", "-s", session, "api", "call", method])
        .arg(args.to_string())
        .output()
        .ok()
        .is_some_and(|o| o.status.success())
}

pub(crate) fn close_block(rex: &str, session: &str, block: &str) -> bool {
    rex_api_call(
        rex,
        session,
        "block.close",
        serde_json::json!({ "session_id": session, "block_id": block }),
    )
}

/// The before-side share that leaves the content area `CONTENT_RATIO` when
/// the panel is on `side`.
pub(crate) fn content_ratio(side: PanelSide) -> f64 {
    match side {
        PanelSide::Right => CONTENT_RATIO,
        PanelSide::Left => 1.0 - CONTENT_RATIO,
    }
}

/// The before/after blocks around the content area for `side`.
pub(crate) fn content_panes<'a>(
    side: PanelSide,
    own: &'a str,
    terminal: &'a str,
) -> (&'a str, &'a str) {
    match side {
        PanelSide::Right => (terminal, own),
        PanelSide::Left => (own, terminal),
    }
}

/// Put a detached terminal back beside the panel, filling the content area.
pub(crate) fn place_terminal_beside_panel(
    rex: &str,
    session: &str,
    own: &str,
    terminal: &str,
    side: PanelSide,
) -> bool {
    let ratio = content_ratio(side);
    let moved = rex_api_call(
        rex,
        session,
        "session.move_block",
        serde_json::json!({
            "session_id": session,
            "block_id": terminal,
            "anchor_block_id": own,
            "side": side.content_split_side(),
            "direction": "horizontal",
            "ratio": ratio,
        }),
    );
    if moved {
        // The move's ratio lands at 50/50 in practice; set the visible
        // border explicitly so the terminal keeps the wide content area.
        let (before, after) = content_panes(side, own, terminal);
        let _ = settle_pane_ratio(rex, session, before, after, ratio);
        let _ = rex_api_call(
            rex,
            session,
            "session.focus_block",
            serde_json::json!({ "session_id": session, "block_id": terminal }),
        );
    }
    moved
}

/// Set the split between `before` and `after` to `target`, polling and
/// retrying until the layout reports it. A freshly created split can settle
/// after the first resize call, so a single fire-and-forget call is not
/// enough (observed live: the viewer landed at 50/50 while the restore path
/// kept 72/28).
pub(crate) fn settle_pane_ratio(
    rex: &str,
    session: &str,
    before: &str,
    after: &str,
    target: f64,
) -> bool {
    let ratio_now = || {
        std::process::Command::new(rex)
            .args(["--autostart=false", "-s", session, "window", "ls", "--json"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| parse_pane_ratio(&String::from_utf8_lossy(&o.stdout), before, after))
    };
    for _ in 0..8 {
        if ratio_now().is_some_and(|r| (r - target).abs() < 0.02) {
            return true;
        }
        let _ = rex_api_call(
            rex,
            session,
            "session.resize_pane",
            serde_json::json!({
                "session_id": session,
                "direction": "horizontal",
                "before_block_id": before,
                "after_block_id": after,
                "ratio": target,
            }),
        );
        std::thread::sleep(std::time::Duration::from_millis(60));
    }
    ratio_now().is_some_and(|r| (r - target).abs() < 0.02)
}

/// VS Code's content-area rule for the terminal icon: close the viewer pane
/// and bring the terminal back in the whole content area (the sidebar keeps
/// its share). Returns false only when a move that was needed failed; a
/// session with neither viewer nor hidden terminal is already "terminal
/// showing".
pub fn restore_terminal_content(
    session_id: Option<&str>,
    hidden_terminal: &mut Option<String>,
    side: PanelSide,
) -> bool {
    let Some(own) = own_block() else {
        return false;
    };
    let Some(session) = session_id.map(str::to_string).or_else(discover_session) else {
        return false;
    };
    let rex = resolve_rex_bin();
    let viewer = std::process::Command::new(&rex)
        .args(["--autostart=false", "block", "ls", "--json"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| parse_viewer_block(&String::from_utf8_lossy(&o.stdout), &own));
    if let Some(viewer) = viewer {
        let _ = close_block(&rex, &session, &viewer);
    }
    let terminal = hidden_terminal
        .take()
        .or_else(|| detached_terminal(&rex, &session));
    let Some(terminal) = terminal else {
        return true;
    };
    let placed = place_terminal_beside_panel(&rex, &session, &own, &terminal, side);
    if placed {
        // The window's shell block is the terminal again.
        let _ = &terminal;
    } else {
        *hidden_terminal = Some(terminal);
    }
    placed
}

/// What the viewer open attempt produced. The panel wrapper only looks at
/// whether a block id came back; quick-open reports the id and reuse state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewerOpened {
    pub viewer_block_id: Option<String>,
    pub reused: bool,
    pub hidden_terminal: Option<String>,
}

struct ViewerLaunch<'a> {
    rex: &'a str,
    session: &'a str,
    anchor: &'a str,
    split: &'a str,
    ratio: &'a str,
    root: &'a std::path::Path,
    path: &'a std::path::Path,
    exe: &'a std::path::Path,
}

/// One `rex run` launch: argv is always passed after `--` as separate
/// arguments, never interpolated into a shell.
struct PaneLaunch<'a> {
    rex: &'a str,
    session: &'a str,
    anchor: Option<&'a str>,
    split: Option<&'a str>,
    ratio: Option<&'a str>,
    cwd: &'a std::path::Path,
    label: &'a str,
    argv: &'a [std::ffi::OsString],
}

fn launch_run_block(launch: &PaneLaunch<'_>) -> Option<String> {
    let mut command = std::process::Command::new(launch.rex);
    command.args([
        "--autostart=false",
        "-s",
        launch.session,
        "run",
        "--json",
        "--focus=false",
        "--shell=none",
    ]);
    command.arg(format!("--label={}", launch.label));
    if let Some(anchor) = launch.anchor {
        command.args(["-b", anchor]);
    }
    if let Some(split) = launch.split {
        command.args(["--split", split]);
    }
    if let Some(ratio) = launch.ratio {
        command.args(["--ratio", ratio]);
    }
    command
        .arg("-c")
        .arg(launch.cwd)
        .arg("--")
        .args(launch.argv)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| parse_run_block(&String::from_utf8_lossy(&output.stdout)))
}

fn launch_viewer_block(launch: &ViewerLaunch<'_>) -> Option<String> {
    let argv: Vec<std::ffi::OsString> = vec![
        launch.exe.as_os_str().to_os_string(),
        "view".into(),
        "--diff".into(),
        "--root".into(),
        launch.root.as_os_str().to_os_string(),
        launch.path.as_os_str().to_os_string(),
    ];
    launch_run_block(&PaneLaunch {
        rex: launch.rex,
        session: launch.session,
        anchor: Some(launch.anchor),
        split: Some(launch.split),
        ratio: Some(launch.ratio),
        cwd: launch.root,
        label: crate::viewer::VIEWER_LABEL,
        argv: &argv,
    })
}

/// Launch a plugin-requested process (`run_in_pane` effect, `split`) beside
/// the panel, as a split on the content side. `argv` is passed through
/// verbatim; nothing is interpreted by a shell.
pub(crate) fn launch_pane_split(
    rex: &str,
    session: &str,
    panel_block: &str,
    side: PanelSide,
    cwd: &std::path::Path,
    label: &str,
    argv: &[String],
) -> Option<String> {
    let argv: Vec<std::ffi::OsString> = argv.iter().map(std::ffi::OsString::from).collect();
    launch_run_block(&PaneLaunch {
        rex,
        session,
        anchor: Some(panel_block),
        split: Some(side.content_cli_split()),
        ratio: Some("72"),
        cwd,
        label,
        argv: &argv,
    })
}

fn restore_terminal_after_failed_viewer_open(
    rex: &str,
    session: &str,
    panel_block: &str,
    anchor: Option<String>,
    hidden_terminal: &mut Option<String>,
    side: PanelSide,
) {
    if let Some(anchor) = anchor {
        if place_terminal_beside_panel(rex, session, panel_block, &anchor, side) {
            *hidden_terminal = None;
        } else {
            *hidden_terminal = Some(anchor);
        }
    }
}

/// Open a file in the panel's content-area viewer, taking its panel block
/// and side explicitly so both the panel process and a palette action can
/// use the same path. The viewer is reused through its socket when already
/// placed in the panel's window.
pub(crate) fn open_panel_viewer(
    root: &std::path::Path,
    rel: &str,
    session: &str,
    panel_block: &str,
    hidden_terminal: &mut Option<String>,
    side: PanelSide,
) -> ViewerOpened {
    let failed = |hidden: &Option<String>| ViewerOpened {
        viewer_block_id: None,
        reused: false,
        hidden_terminal: hidden.clone(),
    };
    let path = root.join(rel);
    if path.to_str().is_none() {
        return failed(hidden_terminal);
    }
    let request = crate::viewer::ViewRequest {
        path: path.clone(),
        root: Some(root.to_path_buf()),
        diff: true,
    };
    let rex = resolve_rex_bin();
    let viewer = std::process::Command::new(&rex)
        .args(["--autostart=false", "block", "ls", "-s", session, "--json"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| {
            parse_viewer_block(&String::from_utf8_lossy(&output.stdout), panel_block)
        });
    if let Some(viewer) = viewer {
        if send_view_request(&viewer, &request, 3000) {
            return ViewerOpened {
                viewer_block_id: Some(viewer),
                reused: true,
                hidden_terminal: hidden_terminal.clone(),
            };
        }
        return failed(hidden_terminal);
    }
    // Hide the terminal currently filling the content area (focused pane, or
    // the window's other pane when the panel has focus). A terminal already
    // detached from an earlier open stays recorded in `hidden_terminal`.
    let anchor = if hidden_terminal.is_some() {
        None
    } else {
        std::process::Command::new(&rex)
            .args(["--autostart=false", "-s", session, "window", "ls", "--json"])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| {
                parse_window_siblings(&String::from_utf8_lossy(&output.stdout), panel_block)
            })
            .and_then(|(focused, siblings)| {
                focused
                    .filter(|block| block != panel_block)
                    .or_else(|| siblings.into_iter().next())
            })
    };
    if let Some(anchor) = &anchor {
        let detached = rex_api_call(
            &rex,
            session,
            "session.detach_block",
            serde_json::json!({ "session_id": session, "block_id": anchor }),
        );
        if !detached {
            return failed(hidden_terminal);
        }
    }
    let Ok(exe) = std::env::current_exe() else {
        return failed(hidden_terminal);
    };
    let out = launch_viewer_block(&ViewerLaunch {
        rex: &rex,
        session,
        anchor: panel_block,
        split: side.content_cli_split(),
        ratio: "72",
        root,
        path: &path,
        exe: &exe,
    });
    let Some(block) = out else {
        restore_terminal_after_failed_viewer_open(
            &rex,
            session,
            panel_block,
            anchor,
            hidden_terminal,
            side,
        );
        return failed(hidden_terminal);
    };
    if !wait_for_viewer(&block, 5000) {
        let _ = close_block(&rex, session, &block);
        restore_terminal_after_failed_viewer_open(
            &rex,
            session,
            panel_block,
            anchor,
            hidden_terminal,
            side,
        );
        return failed(hidden_terminal);
    }
    // `rex run --ratio` landed at 50/50 here; set the content area's share
    // explicitly and confirm it stuck so the sidebar keeps its narrow column.
    let (before, after) = content_panes(side, panel_block, &block);
    let _ = settle_pane_ratio(&rex, session, before, after, content_ratio(side));
    if let Some(anchor) = anchor {
        *hidden_terminal = Some(anchor);
    }
    ViewerOpened {
        viewer_block_id: Some(block),
        reused: false,
        hidden_terminal: hidden_terminal.clone(),
    }
}

/// Open a clicked file in the content-area viewer, VS Code-style: the viewer
/// takes the whole content area (a 72/28 split before the panel) and the
/// terminal is detached — it keeps running, hidden — until the terminal icon
/// brings it back. The viewer is reused through the socket when already
/// open. Returns false when Rex cannot be asked or the pane cannot be
/// reached, so the caller can fall back to showing the file in place.
pub fn open_in_viewer(
    root: &std::path::Path,
    rel: &str,
    session_id: Option<&str>,
    hidden_terminal: &mut Option<String>,
    side: PanelSide,
) -> bool {
    let Some(own) = own_block() else {
        return false;
    };
    let Some(session) = session_id.map(str::to_string).or_else(discover_session) else {
        return false;
    };
    open_panel_viewer(root, rel, &session, &own, hidden_terminal, side)
        .viewer_block_id
        .is_some()
}

/// Open a file from a palette action in the action's session. Finds the
/// panel in the action's window when there is one (reusing the viewer or
/// opening it exactly as a panel click does); without a panel it splits a
/// viewer beside the action's block and leaves the terminal in place.
/// Open a working-tree file in a new read-only viewer split beside `anchor`.
/// This is the same `rex-explorer view --diff --root <root> <path>` launch
/// the panel viewer uses.
pub(crate) fn open_working_file_in_viewer(
    root: &std::path::Path,
    path: &std::path::Path,
    session: &str,
    anchor: &str,
    rex: &str,
) -> Option<String> {
    let path = root.join(path);
    let exe = std::env::current_exe().ok()?;
    launch_viewer_block(&ViewerLaunch {
        rex,
        session,
        anchor,
        split: "right",
        ratio: "50",
        root,
        path: &path,
        exe: &exe,
    })
}

pub fn open_file_in_viewer(
    root: &std::path::Path,
    rel: &str,
    session: &str,
    anchor: Option<&str>,
    side: PanelSide,
) -> anyhow::Result<ViewerOpened> {
    let path = root.join(rel);
    if path.to_str().is_none() {
        anyhow::bail!("the file path is not valid UTF-8");
    }
    let request = crate::viewer::ViewRequest {
        path: path.clone(),
        root: Some(root.to_path_buf()),
        diff: true,
    };
    let rex = resolve_rex_bin();
    let listed = std::process::Command::new(&rex)
        .args(["--autostart=false", "block", "ls", "-s", session, "--json"])
        .output()
        .map_err(|error| anyhow::anyhow!("failed to run `{rex} block ls`: {error}"))?;
    if !listed.status.success() {
        let detail = String::from_utf8_lossy(&listed.stderr).trim().to_string();
        anyhow::bail!(
            "can't list the session's blocks: {}",
            if detail.is_empty() {
                format!("exit status {}", listed.status)
            } else {
                detail
            }
        );
    }
    let entries = parse_block_entries(&String::from_utf8_lossy(&listed.stdout))
        .ok_or_else(|| anyhow::anyhow!("the block listing was not valid JSON"))?;
    let anchor_window = anchor.and_then(|block| find_block_window(&entries, block));
    let (window_id, focused, window_blocks) = match anchor_window.clone() {
        Some(window_id) => (window_id, None, Vec::new()),
        None => {
            let listed_windows = std::process::Command::new(&rex)
                .args(["--autostart=false", "-s", session, "window", "ls", "--json"])
                .output()
                .map_err(|error| anyhow::anyhow!("failed to run `{rex} window ls`: {error}"))?;
            if !listed_windows.status.success() {
                let detail = String::from_utf8_lossy(&listed_windows.stderr)
                    .trim()
                    .to_string();
                anyhow::bail!(
                    "can't list the session's windows: {}",
                    if detail.is_empty() {
                        format!("exit status {}", listed_windows.status)
                    } else {
                        detail
                    }
                );
            }
            parse_active_window(&String::from_utf8_lossy(&listed_windows.stdout))
                .ok_or_else(|| anyhow::anyhow!("can't find the session's active window"))?
        }
    };
    if let Some(panel_block) = find_placed_label_in_window(&entries, &window_id, PANEL_LABEL) {
        let mut hidden = None;
        let opened = open_panel_viewer(root, rel, session, &panel_block, &mut hidden, side);
        if opened.viewer_block_id.is_some() {
            return Ok(opened);
        }
        anyhow::bail!("couldn't open the viewer pane");
    }
    if let Some(viewer) =
        find_placed_label_in_window(&entries, &window_id, crate::viewer::VIEWER_LABEL)
    {
        if send_view_request(&viewer, &request, 3000) {
            return Ok(ViewerOpened {
                viewer_block_id: Some(viewer),
                reused: true,
                hidden_terminal: None,
            });
        }
        anyhow::bail!("the open viewer pane {viewer} did not accept the file");
    }
    let split_anchor = if anchor_window.is_some() {
        anchor.map(str::to_string)
    } else {
        focused
            .filter(|block| !block.is_empty())
            .or_else(|| window_blocks.into_iter().find(|block| !block.is_empty()))
    };
    let Some(split_anchor) = split_anchor else {
        anyhow::bail!("no pane to open the viewer beside");
    };
    let exe = std::env::current_exe()
        .map_err(|error| anyhow::anyhow!("can't find the rex-explorer executable: {error}"))?;
    let block = launch_viewer_block(&ViewerLaunch {
        rex: &rex,
        session,
        anchor: &split_anchor,
        split: "right",
        ratio: "50",
        root,
        path: &path,
        exe: &exe,
    })
    .ok_or_else(|| anyhow::anyhow!("couldn't open the viewer pane"))?;
    if !wait_for_viewer(&block, 5000) {
        let _ = close_block(&rex, session, &block);
        anyhow::bail!("the viewer pane didn't start");
    }
    Ok(ViewerOpened {
        viewer_block_id: Some(block),
        reused: false,
        hidden_terminal: None,
    })
}

/// The directory the file view is rooted at: the working directory of the
/// terminal the panel sits beside — the same rule frex's tree uses (it shows
/// the directory the terminal is in, not a registered project). The panel is
/// a pane, so its own process cwd (Rex starts it in the home directory) is
/// not the answer: the focused pane of the panel's window is, falling back
/// to the window's other pane when the panel itself has focus. Resolved
/// every tick, so changing directory in the terminal re-roots the tree.
/// Falls back to the selected project's registered root, then the process's
/// own cwd, when Rex cannot be asked (a piped `panel --view files`, or the
/// panel run by hand in a terminal).
pub fn workspace_root(
    registry: &Registry,
    project_ref: Option<&str>,
    session_id: Option<&str>,
) -> Option<std::path::PathBuf> {
    live_terminal_dir(session_id)
        .or_else(|| project_root(registry, project_ref))
        .or_else(|| std::env::current_dir().ok())
}

/// The focused terminal's cwd of the panel's window, from Rex. `None` when
/// there is no panel block (`REX_BLOCK` unset), no session, or the lookup
/// fails at any step — the caller falls back.
pub(crate) fn live_terminal_dir(session_id: Option<&str>) -> Option<std::path::PathBuf> {
    let own = own_block()?;
    let session = session_id.map(str::to_string).or_else(discover_session)?;
    let rex = resolve_rex_bin();
    let out = std::process::Command::new(&rex)
        .args([
            "--autostart=false",
            "-s",
            &session,
            "window",
            "ls",
            "--json",
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let (focused, siblings) = parse_window_siblings(&String::from_utf8_lossy(&out.stdout), &own)?;
    let mut candidates: Vec<String> = Vec::new();
    if let Some(focused) = focused
        && focused != own
    {
        candidates.push(focused);
    }
    for block in siblings {
        if block != own && !candidates.contains(&block) {
            candidates.push(block);
        }
    }
    if let Some(detached) = detached_terminal(&rex, &session)
        && !candidates.contains(&detached)
    {
        candidates.push(detached);
    }
    for block in candidates {
        let Ok(out) = std::process::Command::new(&rex)
            .args([
                "--autostart=false",
                "-s",
                &session,
                "api",
                "call",
                "com.superlogical.terminal.process",
            ])
            .arg(serde_json::json!({ "block_id": block }).to_string())
            .output()
        else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        if let Some(cwd) = parse_process_cwd(&String::from_utf8_lossy(&out.stdout))
            && cwd.is_dir()
        {
            return Some(cwd);
        }
    }
    None
}

/// The window id, focused block, and placed block ids from one
/// `rex window ls --json` window object.
fn window_parts(window: &serde_json::Value) -> Option<(String, Option<String>, Vec<String>)> {
    let window_id = window
        .get("window_id")
        .and_then(|v| v.as_str())?
        .to_string();
    let mut ids = Vec::new();
    if let Some(layers) = window.get("layers").and_then(|v| v.as_array()) {
        for layer in layers {
            // Floating layers (the Git workspace) never take the content
            // area's terminal slot; only the tiled layout's blocks are
            // viewer anchors or terminal siblings.
            if crate::git_workspace::is_floating_layer(layer) {
                continue;
            }
            collect_layer_blocks(layer, &mut ids);
        }
    }
    let focused = window
        .get("focused_block_id")
        .and_then(|v| v.as_str())
        .filter(|id| ids.iter().any(|candidate| candidate == id))
        .map(str::to_string);
    Some((window_id, focused, ids))
}

/// The window containing `block`, its focused block id, and every other block
/// in that window. Split from the call so the shape is testable without a
/// server.
pub fn parse_window_for_block(
    json: &str,
    block: &str,
) -> Option<(String, Option<String>, Vec<String>)> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let windows = value.get("windows")?.as_array()?;
    for window in windows {
        let Some((window_id, focused, ids)) = window_parts(window) else {
            continue;
        };
        if !ids.iter().any(|id| id == block) {
            continue;
        }
        let siblings = ids.into_iter().filter(|id| id != block).collect();
        return Some((window_id, focused, siblings));
    }
    None
}

/// The session's active window (or the first window when no active id is
/// known): its window id, focused block id, and all block ids.
pub fn parse_active_window(json: &str) -> Option<(String, Option<String>, Vec<String>)> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let windows = value.get("windows")?.as_array()?;
    let active = value.get("active_window_id").and_then(|v| v.as_str());
    let window = active
        .and_then(|wanted| {
            windows
                .iter()
                .find(|window| window.get("window_id").and_then(|v| v.as_str()) == Some(wanted))
        })
        .or_else(|| windows.first())?;
    window_parts(window)
}

/// For the panel's own block in `rex window ls --json`: the window's focused
/// block id and every other block in that same window. Split from the call
/// so the shape is testable without a server.
pub fn parse_window_siblings(json: &str, own: &str) -> Option<(Option<String>, Vec<String>)> {
    parse_window_for_block(json, own).map(|(_, focused, siblings)| (focused, siblings))
}

/// Collect block ids from a layer: either a flat `blocks` array, or the
/// layout tree `window ls --json` actually sends (`layout.split` with
/// `before`/`after` nodes, each carrying a `block_id`).
pub(crate) fn collect_layer_blocks(layer: &serde_json::Value, ids: &mut Vec<String>) {
    if let Some(blocks) = layer.get("blocks").and_then(|v| v.as_array()) {
        for block in blocks {
            if let Some(id) = block.get("block_id").and_then(|v| v.as_str()) {
                ids.push(id.to_string());
            }
        }
    }
    if let Some(layout) = layer.get("layout") {
        collect_layout(layout, ids);
    }
}

pub(crate) fn collect_layout(node: &serde_json::Value, ids: &mut Vec<String>) {
    if let Some(id) = node.get("block_id").and_then(|v| v.as_str()) {
        ids.push(id.to_string());
        return;
    }
    if let Some(layout) = node.get("layout") {
        collect_layout(layout, ids);
    }
    if let Some(split) = node.get("split") {
        for key in ["before", "after", "first", "second", "child"] {
            if let Some(child) = split.get(key) {
                collect_layout(child, ids);
            }
        }
    }
}

/// The horizontal split ratio between `before` and `after` in a
/// `rex window ls --json` reply, if that split exists. Used to confirm the
/// content-area share after a resize: `rex run --split` can settle its split
/// after the first resize call, so the panel polls instead of assuming one
/// call stuck.
pub fn parse_pane_ratio(json: &str, before: &str, after: &str) -> Option<f64> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    for window in value.get("windows")?.as_array()? {
        let Some(layers) = window.get("layers").and_then(|v| v.as_array()) else {
            continue;
        };
        for layer in layers {
            if let Some(ratio) = layer
                .get("layout")
                .and_then(|layout| ratio_in_layout(layout, before, after))
            {
                return Some(ratio);
            }
        }
    }
    None
}

pub(crate) fn layout_has(node: &serde_json::Value, id: &str) -> bool {
    if node.get("block_id").and_then(|v| v.as_str()) == Some(id) {
        return true;
    }
    if let Some(layout) = node.get("layout")
        && layout_has(layout, id)
    {
        return true;
    }
    if let Some(split) = node.get("split") {
        for key in ["before", "after", "first", "second", "child"] {
            if split.get(key).is_some_and(|child| layout_has(child, id)) {
                return true;
            }
        }
    }
    false
}

pub(crate) fn ratio_in_layout(node: &serde_json::Value, before: &str, after: &str) -> Option<f64> {
    if let Some(split) = node.get("split") {
        if split.get("direction").and_then(|v| v.as_str()) == Some("horizontal")
            && let (Some(left), Some(right)) = (split.get("before"), split.get("after"))
            && layout_has(left, before)
            && layout_has(right, after)
            && let Some(ratio) = split.get("ratio").and_then(|v| v.as_f64())
        {
            return Some(ratio);
        }
        for key in ["before", "after", "first", "second", "child"] {
            if let Some(ratio) = split
                .get(key)
                .and_then(|child| ratio_in_layout(child, before, after))
            {
                return Some(ratio);
            }
        }
    }
    if let Some(layout) = node.get("layout") {
        return ratio_in_layout(layout, before, after);
    }
    None
}

/// The working directory from a `com.superlogical.terminal.process` reply:
/// the foreground process's cwd, else the first ancestor that has one (the
/// shell above a running program).
pub fn parse_process_cwd(json: &str) -> Option<std::path::PathBuf> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    if let Some(cwd) = value
        .get("foreground")
        .and_then(|f| f.get("cwd"))
        .and_then(|c| c.as_str())
        .filter(|c| !c.trim().is_empty())
    {
        return Some(std::path::PathBuf::from(cwd));
    }
    value
        .get("ancestors")
        .and_then(|a| a.as_array())
        .and_then(|list| {
            list.iter().find_map(|ancestor| {
                ancestor
                    .get("cwd")
                    .and_then(|c| c.as_str())
                    .filter(|c| !c.trim().is_empty())
                    .map(std::path::PathBuf::from)
            })
        })
}
