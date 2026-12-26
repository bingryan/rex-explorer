use super::*;

/// The lock directory, made private or refused. Best effort: a directory
/// that cannot be trusted only disables the backfill for this tick.
pub(crate) fn prepare_lock_dir() -> anyhow::Result<std::path::PathBuf> {
    let dir = crate::lock::lock_dir();
    crate::lock::ensure_private_dir(&dir)?;
    Ok(dir)
}

/// A session id as a file name: ids are `session:<uuid>`, which has a
/// separator and a colon in it, so only the id's own characters are kept.
pub(crate) fn lock_name(session_id: &str) -> String {
    session_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Whether `block_id` sits in one of the session's windows (as opposed to
/// detached). Best effort: an unreadable listing answers `false`, which only
/// disables the backfill for that tick.
pub(crate) fn block_is_placed(session_id: &str, block_id: &str) -> bool {
    let program = resolve_rex_bin();
    std::process::Command::new(&program)
        .args([
            "window",
            "ls",
            "--json",
            "--autostart=false",
            "-s",
            session_id,
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| parse_window_blocks(&String::from_utf8_lossy(&o.stdout)))
        .is_some_and(|(_, windows)| {
            windows
                .iter()
                .any(|(_, blocks)| blocks.iter().any(|id| id == block_id))
        })
}

/// Ask the Rex app to switch to `session_id` (and `window_id` when given),
/// through `client.perform` → the app's own `session.select`.
///
/// This is the only path a plain process has: switching is a *client* action,
/// and the server refuses to perform one itself (`404 client actions are
/// performed by the client`). The app refuses too until Remote Control is
/// on (`403 … Turn on Remote Control in its Settings under General`), which
/// is reported rather than retried — see `docs/panel-mouse.md`.
pub fn switch_session(session_id: &str, window_id: Option<&str>) -> anyhow::Result<()> {
    let client = app_client_id().ok_or_else(|| {
        anyhow::anyhow!(
            "no Rex app client is connected; clicks need the app that shows the sessions"
        )
    })?;
    let mut args = serde_json::json!({ "session_id": session_id });
    if let Some(window) = window_id {
        args["window_id"] = serde_json::Value::String(window.to_string());
    }
    let request = serde_json::json!({
        "client_id": client,
        "action": "session.select",
        "args": args,
        "origin": "cli",
    });
    let program = resolve_rex_bin();
    let out = std::process::Command::new(&program)
        .args(["api", "call", "client.perform"])
        .arg(request.to_string())
        .output()
        .map_err(|e| anyhow::anyhow!("failed to run `{program}`: {e}"))?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        anyhow::bail!(
            "the Rex app did not switch sessions: {}",
            if detail.is_empty() {
                format!("exit status {}", out.status)
            } else {
                detail
            }
        );
    }
    Ok(())
}

/// The command that resumes a local history transcript, if the agent has a
/// known non-interactive resume entry point.
/// The five rows shown under HISTORY, newest first, but never one-sided when
/// another agent has older transcripts: a missing agent takes the oldest
/// duplicate slot so Claude and Codex both stay reachable from the panel.
pub(crate) fn history_preview(
    history: &[crate::history::HistorySession],
    limit: usize,
) -> Vec<&crate::history::HistorySession> {
    if limit == 0 {
        return Vec::new();
    }
    let mut chosen: Vec<usize> = (0..history.len().min(limit)).collect();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for &index in &chosen {
        *counts.entry(history[index].agent.as_str()).or_default() += 1;
    }
    for (index, session) in history.iter().enumerate().skip(limit) {
        let agent = session.agent.as_str();
        if counts.contains_key(agent) {
            continue;
        }
        let Some(pos) = chosen
            .iter()
            .rposition(|&i| counts.get(history[i].agent.as_str()).copied().unwrap_or(0) > 1)
        else {
            continue;
        };
        let removed = chosen.remove(pos);
        if let Some(count) = counts.get_mut(history[removed].agent.as_str()) {
            *count -= 1;
        }
        chosen.push(index);
        counts.insert(agent, 1);
    }
    chosen.sort_unstable();
    chosen.into_iter().map(|index| &history[index]).collect()
}

pub(crate) fn history_resume_command(agent: &str, id: &str) -> Option<Vec<String>> {
    match agent {
        "claude" => Some(vec![
            "claude".to_string(),
            "--resume".to_string(),
            id.to_string(),
        ]),
        "codex" => Some(vec![
            "codex".to_string(),
            "resume".to_string(),
            id.to_string(),
        ]),
        "omp" => Some(vec![
            "omp".to_string(),
            "--resume".to_string(),
            id.to_string(),
        ]),
        "goose" => Some(vec![
            "goose".to_string(),
            "session".to_string(),
            "--resume".to_string(),
            "--session-id".to_string(),
            id.to_string(),
        ]),
        "grok" => Some(vec![
            "grok".to_string(),
            "--resume".to_string(),
            id.to_string(),
        ]),
        "droid" => Some(vec!["droid".to_string(), "-r".to_string(), id.to_string()]),
        "opencode" => Some(vec![
            "opencode".to_string(),
            "--session".to_string(),
            id.to_string(),
        ]),
        "cline" => Some(vec![
            "cline".to_string(),
            "--id".to_string(),
            id.to_string(),
        ]),
        _ => None,
    }
}

/// Remember the selected project for this panel and its session. The
/// selection still drives the panel's default project and the files view,
/// even though the bottom context block is gone.
pub(crate) fn remember_project_selection(
    name: &str,
    data_dir: &std::path::Path,
    session_id: Option<&str>,
    explicit_ref: &mut Option<String>,
) {
    *explicit_ref = Some(name.to_string());
    if let Some(sid) = session_id {
        if let Err(error) = write_selection(data_dir, sid, Some(name)) {
            eprintln!("panel: {error}");
        }
    } else {
        eprintln!("panel: selecting a project needs a Rex session id");
    }
}

/// Parse a directed `explorer_open` / `explorer_open_repo` action result for
/// the session and tab to foreground. Split from the call so the shape is
/// testable without a Rex server.
pub fn parse_open_project_reply(json: &str) -> Result<(String, Option<String>), String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("the action reply was not JSON: {e}"))?;
    if value.get("ok").and_then(|v| v.as_bool()) == Some(false) {
        return Err(value
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("the project action failed")
            .to_string());
    }
    let session_id = value
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "the project action returned no session id".to_string())?;
    let window_id = value
        .get("window_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    Ok((session_id.to_string(), window_id))
}

/// Open or switch to a project's Rex session from the panel. The project
/// row runs `explorer_open` (find-or-create the project's session with the
/// configured layout); a repository row runs `explorer_open_repo` (also
/// open or reuse the repository's tab). The Lua action owns the session
/// conventions; the panel only asks the app to show the result.
pub(crate) fn open_project_session(
    project: &str,
    repo: Option<&str>,
    panel_session: Option<&str>,
) -> anyhow::Result<()> {
    let session = panel_session
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("opening a project needs a Rex session id"))?;
    let action = if repo.is_some() {
        "explorer_open_repo"
    } else {
        "explorer_open"
    };
    let mut args = serde_json::Map::new();
    args.insert(
        "project_id".to_string(),
        serde_json::Value::String(project.to_string()),
    );
    if let Some(repo) = repo {
        args.insert(
            "repo".to_string(),
            serde_json::Value::String(repo.to_string()),
        );
    }
    let arguments = serde_json::Value::Object(args).to_string();
    let program = resolve_rex_bin();
    let out = std::process::Command::new(&program)
        .args([
            "do",
            "--autostart=false",
            "--json",
            "-s",
            session,
            action,
            "--args",
            &arguments,
        ])
        .output()
        .map_err(|e| anyhow::anyhow!("failed to run `{program}`: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let detail = stderr.trim();
        let detail = if detail.is_empty() {
            stdout.trim()
        } else {
            detail
        };
        anyhow::bail!(
            "`rex do {action}` failed: {}",
            if detail.is_empty() {
                format!("exit status {}", out.status)
            } else {
                detail.to_string()
            }
        );
    }
    let (target_session, window_id) =
        parse_open_project_reply(&stdout).map_err(|error| anyhow::anyhow!(error))?;
    switch_session(&target_session, window_id.as_deref())?;
    let _ = focus_terminal_in_window(&target_session, window_id.as_deref());
    Ok(())
}

/// Resume one local HISTORY transcript in a new Rex window of this session.
/// The command runs through `rex run`, which starts it in the transcript's
/// recorded cwd when that directory still exists; the panel then asks the
/// Rex app to select that new window and focuses its terminal block, so a
/// click jumps straight to the resumed session instead of only opening it.
/// Build the `rex run` argv for a new tab: args are passed as separate
/// `OsString`s after `--`, never through a shell.
pub(crate) fn run_tab_argv(
    session: &str,
    cwd: Option<&std::path::Path>,
    label: &str,
    argv: &[String],
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec![
        "run".into(),
        "--autostart=false".into(),
        "-s".into(),
        session.into(),
        "--json".into(),
        "--shell=none".into(),
        format!("--label={label}").into(),
    ];
    if let Some(cwd) = cwd {
        args.push("--cwd".into());
        args.push(cwd.as_os_str().to_os_string());
    }
    args.push("--".into());
    args.extend(argv.iter().map(std::ffi::OsString::from));
    args
}

fn run_in_tab(
    rex: &str,
    session: &str,
    argv: &[String],
    cwd: Option<&std::path::Path>,
    label: &str,
) -> anyhow::Result<()> {
    let out = std::process::Command::new(rex)
        .args(run_tab_argv(session, cwd, label, argv))
        .output()
        .map_err(|e| anyhow::anyhow!("failed to run `{rex}`: {e}"))?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        anyhow::bail!(
            "can't open the {label} tab: {}",
            if detail.is_empty() {
                format!("exit status {}", out.status)
            } else {
                detail
            }
        );
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let (window_id, block_id) = parse_run_target(&stdout);
    switch_session(session, window_id.as_deref())?;
    if let Some(block) = block_id.as_deref() {
        let _ = focus_block_in_session(session, block);
    } else {
        let _ = focus_terminal_in_window(session, window_id.as_deref());
    }
    Ok(())
}

pub(crate) fn open_history_session(
    agent: &str,
    id: &str,
    cwd: Option<&str>,
    session_id: Option<&str>,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|sid| !sid.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("opening a history row needs a Rex session id"))?;
    let argv = history_resume_command(agent, id)
        .ok_or_else(|| anyhow::anyhow!("don't know how to resume a {agent} session"))?;
    let dir = cwd
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
        .map(std::path::Path::new)
        .filter(|dir| dir.is_dir());
    run_in_tab(
        &resolve_rex_bin(),
        session,
        &argv,
        dir,
        &format!("{agent} resume"),
    )
}

/// Run a plugin-requested argv in a new Rex tab of the session (`run_in_pane`
/// effect, `placement = tab`). Same flow as resuming a history row; argv is
/// passed through verbatim, never through a shell.
pub(crate) fn open_command_tab(
    argv: &[String],
    cwd: &std::path::Path,
    label: &str,
    session_id: Option<&str>,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|sid| !sid.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("opening a plugin tab needs a Rex session id"))?;
    run_in_tab(&resolve_rex_bin(), session, argv, Some(cwd), label)
}

/// The terminal block to focus in a window, from `rex window ls --json`.
/// The focused block wins unless it is the panel (or the file viewer); then
/// the window's other terminal block is chosen. `window_id` selects a
/// specific tab, otherwise the session's active window is used.
pub fn terminal_block_from_window_json(json: &str, window_id: Option<&str>) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let windows = value.get("windows")?.as_array()?;
    let active = value.get("active_window_id").and_then(|v| v.as_str());
    let window = window_id
        .and_then(|wanted| {
            windows
                .iter()
                .find(|window| window.get("window_id").and_then(|v| v.as_str()) == Some(wanted))
        })
        .or_else(|| {
            active.and_then(|wanted| {
                windows
                    .iter()
                    .find(|window| window.get("window_id").and_then(|v| v.as_str()) == Some(wanted))
            })
        })
        .or_else(|| windows.first())?;
    let focused = window
        .get("focused_block_id")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let mut blocks: Vec<(String, Option<String>)> = Vec::new();
    if let Some(layers) = window.get("layers").and_then(|v| v.as_array()) {
        for layer in layers {
            if let Some(layer_blocks) = layer.get("blocks").and_then(|v| v.as_array()) {
                for block in layer_blocks {
                    if let Some(id) = block.get("block_id").and_then(|v| v.as_str()) {
                        blocks.push((
                            id.to_string(),
                            block
                                .get("label")
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                        ));
                    }
                }
            }
        }
        if blocks.is_empty() {
            let mut ids = Vec::new();
            for layer in layers {
                collect_layer_blocks(layer, &mut ids);
            }
            blocks = ids.into_iter().map(|id| (id, None)).collect();
        }
    }
    let is_chrome = |label: Option<&str>| {
        label == Some(PANEL_LABEL) || label == Some(crate::viewer::VIEWER_LABEL)
    };
    if let Some(focused) = &focused {
        let label = blocks
            .iter()
            .find(|(id, _)| id == focused)
            .and_then(|(_, label)| label.as_deref());
        // With no label metadata at all there is nothing to distinguish a
        // panel from a terminal; trust the server's focused block then.
        if blocks.iter().all(|(_, label)| label.is_none()) || !is_chrome(label) {
            return Some(focused.clone());
        }
    }
    blocks
        .into_iter()
        .find(|(_, label)| !is_chrome(label.as_deref()))
        .map(|(id, _)| id)
}

/// After a session/window jump, put focus on that window's terminal block
/// instead of leaving it on the panel, so the tab keeps the terminal's name
/// and typing goes back to the terminal. Best effort: a failure only leaves
/// the app's own focus choice in place.
pub fn focus_terminal_in_window(session_id: &str, window_id: Option<&str>) -> bool {
    let rex = resolve_rex_bin();
    let out = std::process::Command::new(&rex)
        .args([
            "--autostart=false",
            "-s",
            session_id,
            "window",
            "ls",
            "--json",
        ])
        .output()
        .ok()
        .filter(|out| out.status.success());
    let Some(out) = out else {
        return false;
    };
    let Some(block) =
        terminal_block_from_window_json(&String::from_utf8_lossy(&out.stdout), window_id)
    else {
        return false;
    };
    rex_api_call(
        &rex,
        session_id,
        "session.focus_block",
        serde_json::json!({ "session_id": session_id, "block_id": block }),
    )
}

/// Put focus on one specific block of a session through the Rex server API.
/// Used by AGENTS rows after switching to the agent's window.
pub fn focus_block_in_session(session_id: &str, block_id: &str) -> bool {
    let rex = resolve_rex_bin();
    rex_api_call(
        &rex,
        session_id,
        "session.focus_block",
        serde_json::json!({ "session_id": session_id, "block_id": block_id }),
    )
}

/// Return focus to this panel's window's terminal pane (the sibling of the
/// panel block), used when the user leaves the panel with a second Esc.
pub(crate) fn focus_own_terminal(session_id: Option<&str>) -> bool {
    let Some(own) = own_block() else {
        return false;
    };
    let Some(session) = session_id.map(str::to_string).or_else(discover_session) else {
        return false;
    };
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
        .filter(|out| out.status.success());
    let Some((focused, siblings)) =
        out.and_then(|out| parse_window_siblings(&String::from_utf8_lossy(&out.stdout), &own))
    else {
        return false;
    };
    let target = focused
        .filter(|block| block != &own)
        .or_else(|| siblings.into_iter().next());
    let Some(target) = target else {
        return false;
    };
    rex_api_call(
        &rex,
        &session,
        "session.focus_block",
        serde_json::json!({ "session_id": session, "block_id": target }),
    )
}

/// The attached Rex app's client id, or `None` when no app is connected —
/// `client.list` with a kind filter, so a CLI client is never mistaken for
/// the app that owns the window.
pub(crate) fn app_client_id() -> Option<String> {
    let program = resolve_rex_bin();
    let out = std::process::Command::new(&program)
        .args(["client", "list", "--json", "--autostart=false"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let value: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).ok()?;
    value
        .get("clients")?
        .as_array()?
        .iter()
        .find(|c| {
            c.get("info")
                .and_then(|i| i.get("kind"))
                .and_then(|k| k.as_str())
                == Some("app")
        })
        .and_then(|c| c.get("client_id"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

/// Machine-readable snapshot of one panel frame for agents and scripts.
/// Session rows keep the raw Program Status `status` string; the UI's
/// mark/label presentation is deliberately not substituted into the JSON.
pub fn panel_snapshot(model: &PanelModel, session_id: Option<&str>) -> serde_json::Value {
    let selected = model.selected.as_ref().map(|selected| {
        serde_json::json!({
            "name": selected.name,
            "path": selected.path,
            "session_label": selected.session_label,
            "repositories": selected.repositories.iter().map(|repo| serde_json::json!({
                "name": repo.name,
                "branch": repo.branch,
                "dirty": repo.dirty,
                "ahead": repo.ahead,
                "behind": repo.behind,
                "exists": repo.exists,
            })).collect::<Vec<_>>(),
        })
    });
    let agents = model
        .sessions
        .as_ref()
        .map(|sessions| {
            collect_agents(sessions)
                .into_iter()
                .map(|agent| {
                    serde_json::json!({
                        "session_id": agent.session_id,
                        "window_id": agent.window_id,
                        "block_id": agent.block_id,
                        "label": agent.label,
                        "title": agent.title,
                        "status": agent.status,
                        "logo": agent.logo,
                        "first_seen": agent.first_seen,
                        "parent_block_id": agent.parent_block_id,
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    serde_json::json!({
        "version": 1,
        "generated_at": unix_now_secs(),
        "session_id": session_id,
        "sessions": model.sessions,
        "agents": agents,
        "projects": model.projects,
        "selected_project": model.selected_name,
        "selected": selected,
    })
}

/// `panel --fit-block <BLOCK> --fit-anchor <BLOCK> --fit-share <f64>`:
/// resize an existing panel pane to `1 - share` of the split through the
/// Rex CLI. The Lua action cannot do this itself — the server refuses a
/// resize from an action's principal (the app owns the block; live-probed:
/// the call returns OK but the layout ratio stays put), while a separate
/// `rex` process has the owner's permission. Failures are reported, never
/// fatal: a panel stays usable at the wrong width.
pub fn fit_pane(block: &str, anchor: &str, share: f64, side: PanelSide) -> anyhow::Result<()> {
    let ratio = fit_pane_quiet(block, anchor, share, side)?;
    println!("{{\"ok\":true,\"ratio\":{ratio}}}");
    Ok(())
}

/// The before block, after block, and before-side ratio for a panel fit.
pub(crate) fn fit_pane_parts<'a>(
    block: &'a str,
    anchor: &'a str,
    share: f64,
    side: PanelSide,
) -> (&'a str, &'a str, f64) {
    match side {
        PanelSide::Right => (anchor, block, 1.0 - share),
        PanelSide::Left => (block, anchor, share),
    }
}

/// The work behind `--fit-block`, without the stdout report: the panel's own
/// refresh loop calls this, and writing JSON there would land in the frame it
/// is drawing. Returns the ratio it set.
pub(crate) fn fit_pane_quiet(
    block: &str,
    anchor: &str,
    share: f64,
    side: PanelSide,
) -> anyhow::Result<f64> {
    if block.is_empty() {
        anyhow::bail!("--fit-block needs a block id");
    }
    if anchor.is_empty() {
        anyhow::bail!("--fit-anchor needs the anchor pane's block id");
    }
    if !(0.05..0.9).contains(&share) {
        anyhow::bail!("--fit-share must be between 0.05 and 0.9, got {share}");
    }
    let (before, after, ratio) = fit_pane_parts(block, anchor, share, side);
    // The layout settles asynchronously after a split or move; resizing too
    // early is overwritten by the settle (live-probed: the call succeeded
    // but the ratio snapped back). A short wait first makes it stick.
    std::thread::sleep(std::time::Duration::from_millis(250));
    let args = serde_json::json!({
        "before_block_id": before,
        "after_block_id": after,
        "direction": "horizontal",
        "ratio": ratio,
    });
    let program = resolve_rex_bin();
    let out = std::process::Command::new(&program)
        .args(["api", "call", "session.resize_pane", "-s"])
        .arg(anchor)
        .arg(args.to_string())
        .output()
        .map_err(|e| anyhow::anyhow!("failed to run `{program}`: {e}"))?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        anyhow::bail!(
            "resize failed: {}",
            if detail.is_empty() {
                format!("exit status {}", out.status)
            } else {
                detail
            }
        );
    }
    Ok(ratio)
}

/// Where the `rex` CLI lives. REX_EXPLORER_REX_BIN and PATH come first; a Rex
/// app install keeps the CLI inside the app bundle, which is *not* on the
/// PATH a Rex action's child process inherits (live-caught: "failed to run
/// `rex`: No such file or directory"), so the bundle's known location is the
/// last resort.
/// The session the panel is running in, discovered from the environment when
/// the caller did not pass `--session`. Rex sets `REX_BLOCK` in every pane it
/// starts, and `rex whoami` resolves it to the owning session — a new
/// session's id does not exist when its layout is built, so the layout cannot
/// pass it and the pane must look it up itself.
///
/// Best effort: no `REX_BLOCK` (a piped run outside Rex) or a failed call
/// leaves the panel without a session, which only means no stored selection
/// and no bold "current" mark. It never fails a frame.
pub fn discover_session() -> Option<String> {
    let block = std::env::var("REX_BLOCK").ok()?;
    if block.trim().is_empty() {
        return None;
    }
    let program = resolve_rex_bin();
    let out = std::process::Command::new(&program)
        .args(["whoami", "--json", "--autostart=false"])
        .env("REX_BLOCK", &block)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_whoami_session(&String::from_utf8_lossy(&out.stdout))
}

/// Parse `rex whoami --json` for the session id. Split from the call so the
/// shape is testable without a server.
pub fn parse_whoami_session(json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    value
        .get("session_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
}

/// Runs a toolbar click. The actions that change Rex state go through the
/// app's own Lua actions (`rex do`), not a reimplementation here: the action
/// knows how to pick a project, which key opens it and how a session is
/// created, and a panel that duplicated that would drift from it.
///
/// `Refresh` is the panel's own and costs nothing. The action runs as a
/// separate `rex` process in the panel's session, so it has the user's
/// permission (the same reason `fit_pane` shells out: an app-owned block's
/// own principals are refused).
pub(crate) fn run_toolbar_action(
    action: ToolbarAction,
    session_id: Option<&str>,
) -> anyhow::Result<()> {
    if action == ToolbarAction::Refresh {
        return Ok(());
    }
    let name = action
        .rex_action()
        .ok_or_else(|| anyhow::anyhow!("no action for {action:?}"))?;
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("{name} needs a session: the panel's own is unknown"))?;
    let out = std::process::Command::new(resolve_rex_bin())
        .args(["do", "--autostart=false", "-s", session, name])
        .output()
        .map_err(|e| anyhow::anyhow!("failed to run `rex do {name}`: {e}"))?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        anyhow::bail!(
            "`rex do {name}` failed: {}",
            if detail.is_empty() {
                format!("exit status {}", out.status)
            } else {
                detail
            }
        );
    }
    Ok(())
}

/// Open or reuse the floating Git workspace for `repo` in the panel's session
/// (the B5 open path, called from the panel's action worker).
pub(crate) fn open_git_workspace(
    repo: &std::path::Path,
    session_id: Option<&str>,
    file: Option<&str>,
    side: Option<&str>,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("opening the Git workspace needs a session: the panel's own is unknown")
        })?;
    let view = if file.is_some() {
        crate::git_workspace::OpenView::FileDiff
    } else {
        crate::git_workspace::OpenView::Changes
    };
    let side = match side {
        Some("staged") => crate::git_workspace::OpenSide::Staged,
        _ => crate::git_workspace::OpenSide::Unstaged,
    };
    crate::git_workspace::open::open(session, repo, view, None, file, side)?;
    Ok(())
}

/// Open a commit in the Git workspace's Commit Detail view.
pub(crate) fn open_git_commit(
    repo: &std::path::Path,
    session_id: Option<&str>,
    oid: &str,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("opening the Git workspace needs a session: the panel's own is unknown")
        })?;
    crate::git_workspace::open::open(
        session,
        repo,
        crate::git_workspace::OpenView::Commit,
        Some(oid),
        None,
        crate::git_workspace::OpenSide::Unstaged,
    )?;
    Ok(())
}

/// Route a branch checkout confirm to the Git workspace pane.
pub(crate) fn open_git_checkout_branch(
    repo: &std::path::Path,
    session_id: Option<&str>,
    branch: &str,
    oid: &str,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("opening the Git workspace needs a session: the panel's own is unknown")
        })?;
    crate::git_workspace::open::open_checkout_branch(session, repo, branch, Some(oid))?;
    Ok(())
}

/// Open the Git workspace on a branch comparison (the Tab3 branch menu).
pub(crate) fn open_git_compare_branches(
    repo: &std::path::Path,
    session_id: Option<&str>,
    base: &str,
    target: &str,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("comparing branches needs a Rex session: the panel's own is unknown")
        })?;
    crate::git_workspace::open::open_branch_compare(session, repo, base, target)?;
    Ok(())
}

/// Open the Git workspace on a stash entry's Stash Detail view.
pub(crate) fn open_git_stash(
    repo: &std::path::Path,
    session_id: Option<&str>,
    index: usize,
    sha: &str,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("opening the Git workspace needs a session: the panel's own is unknown")
        })?;
    crate::git_workspace::open::open_stash(session, repo, index, sha)?;
    Ok(())
}

/// Route a stash action to the Git workspace pane.
pub(crate) fn open_git_stash_action(
    repo: &std::path::Path,
    session_id: Option<&str>,
    index: usize,
    sha: &str,
    action: crate::git_workspace::stash_action::StashAction,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("stash actions need a Rex session: the panel's own is unknown")
        })?;
    crate::git_workspace::open::open_stash_action(session, repo, index, sha, action)?;
    Ok(())
}

/// Route a tag action to the Git workspace pane (the sidebar never writes).
pub(crate) fn open_git_tag_action(
    repo: &std::path::Path,
    session_id: Option<&str>,
    name: &str,
    oid: &str,
    action: crate::git_workspace::tag_action::TagAction,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("tag actions need a Rex session: the panel's own is unknown")
        })?;
    crate::git_workspace::open::open_tag_action(session, repo, name, oid, action)?;
    Ok(())
}

/// Route a branch-management action to the Git workspace pane.
pub(crate) fn open_git_branch_action(
    repo: &std::path::Path,
    session_id: Option<&str>,
    action: crate::git_workspace::branch_action::BranchAction,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("branch actions need a Rex session: the panel's own is unknown")
        })?;
    crate::git_workspace::open::open_branch_action(session, repo, action)?;
    Ok(())
}

/// Route an "add to .gitignore / local exclude" write to the Git workspace
/// pane. The sidebar never writes ignore files itself.
pub(crate) fn open_git_add_ignore(
    repo: &std::path::Path,
    session_id: Option<&str>,
    path: &str,
    kind: rex_explorer_core::git::ignore::IgnoreKind,
    target: rex_explorer_core::git::ignore::IgnoreTarget,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("adding to ignore needs a Rex session: the panel's own is unknown")
        })?;
    crate::git_workspace::open::open_add_ignore(session, repo, path, kind, target)?;
    Ok(())
}

/// Open the Git workspace's Commit Graph view (selecting HEAD).
pub(crate) fn open_git_graph(
    repo: &std::path::Path,
    session_id: Option<&str>,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("opening the Git workspace needs a session: the panel's own is unknown")
        })?;
    crate::git_workspace::open::open(
        session,
        repo,
        crate::git_workspace::OpenView::Graph,
        None,
        None,
        crate::git_workspace::OpenSide::Unstaged,
    )?;
    Ok(())
}

/// Route a Fetch / Pull / Push link to the workspace pane.
pub(crate) fn open_git_sync(
    repo: &std::path::Path,
    session_id: Option<&str>,
    action: crate::git_workspace::render::SyncAction,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("syncing git needs a Rex session: the panel's own is unknown")
        })?;
    crate::git_workspace::open::open_sync(session, repo, action)?;
    Ok(())
}

/// Open the Git workspace's Worktrees view.
pub(crate) fn open_git_worktrees(
    repo: &std::path::Path,
    session_id: Option<&str>,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("opening the Git workspace needs a session: the panel's own is unknown")
        })?;
    crate::git_workspace::open::open(
        session,
        repo,
        crate::git_workspace::OpenView::Worktrees,
        None,
        None,
        crate::git_workspace::OpenSide::Unstaged,
    )?;
    Ok(())
}

/// Open the Git workspace's Worktrees view and start its New-worktree dialog
/// chain (the sidebar routes the `+ New worktree…` row).
pub(crate) fn open_git_new_worktree(
    repo: &std::path::Path,
    session_id: Option<&str>,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("opening the Git workspace needs a session: the panel's own is unknown")
        })?;
    crate::git_workspace::open::open_new_worktree(session, repo)?;
    Ok(())
}

/// Open a worktree in a new Rex tab of the same session, labeled with the
/// worktree's name and rooted at its path.
pub(crate) fn open_worktree_tab(
    path: &std::path::Path,
    name: &str,
    session_id: Option<&str>,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("opening a worktree tab needs a Rex session id"))?;
    crate::git_workspace::ops::open_worktree_tab(path, name, session).map_err(anyhow::Error::msg)
}

/// Open the workspace Worktrees view with `path` selected and its Remove
/// confirmation started. The sidebar never removes worktrees itself.
pub(crate) fn open_git_worktree_remove(
    repo_root: &std::path::Path,
    path: &std::path::Path,
    session_id: Option<&str>,
) -> anyhow::Result<()> {
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("removing a worktree needs a Rex session: the panel's own is unknown")
        })?;
    crate::git_workspace::open::open_worktree_remove(session, repo_root, path)?;
    Ok(())
}

/// The rendered column count from `rex block call --block <own> size`.
pub fn parse_block_columns(json: &str) -> Option<usize> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    value
        .get("columns")
        .and_then(|v| v.as_u64())
        .filter(|&n| n > 0)
        .map(|n| n as usize)
}

/// The true rendered width of this panel's pane, asked from Rex. The pty's
/// `stty size` can lag or disagree by a cell after an API split/resize (live:
/// pty 48 while the pane rendered 47, wrapping the last column; or a fixed
/// REX_EXPLORER_COLUMNS leaving a black band when the layout changes), so
/// the panel asks its own block size each frame and only falls back to the
/// pty/environment hint when Rex cannot be asked.
pub(crate) fn live_pane_columns() -> Option<usize> {
    let own = own_block()?;
    let rex = resolve_rex_bin();
    let out = std::process::Command::new(rex)
        .args(["--autostart=false", "block", "call", "-b", &own, "size"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    parse_block_columns(&String::from_utf8_lossy(&out.stdout))
}

pub(crate) fn panel_rule_width() -> Option<usize> {
    if let Some(cols) = live_pane_columns() {
        return Some(cols.saturating_sub(1).clamp(1, 240));
    }
    crate::render::terminal_rule_width()
}

/// The panel's own block id, from `REX_BLOCK`. Used to tell which tab this
/// panel lives in, so the tab backfill never splits inside its own window.
pub fn own_block() -> Option<String> {
    std::env::var("REX_BLOCK")
        .ok()
        .map(|b| b.trim().to_string())
        .filter(|b| !b.is_empty())
}

/// Where the `rex` CLI lives. REX_EXPLORER_REX_BIN and PATH come first; a Rex
/// app install keeps the CLI inside the app bundle, which is *not* on the
/// PATH a Rex action's child process inherits (live-caught: "failed to run
/// `rex`: No such file or directory"), so the bundle's known location is the
/// last resort.
pub fn resolve_rex_bin() -> String {
    if let Ok(v) = std::env::var("REX_EXPLORER_REX_BIN")
        && !v.trim().is_empty()
    {
        return v;
    }
    let in_path = std::process::Command::new("sh")
        .args(["-c", "command -v rex"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(found) = in_path {
        return found;
    }
    let home = dirs::home_dir().unwrap_or_default();
    let bundled = home.join(
        "Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex",
    );
    if bundled.is_file() {
        return bundled.display().to_string();
    }
    "rex".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_tab_argv_keeps_plugin_argv_separate_after_dashdash() {
        let argv = vec![
            "sh".to_string(),
            "-c".to_string(),
            "echo a b; touch /tmp/x".to_string(),
        ];
        let args = run_tab_argv(
            "session-1",
            Some(std::path::Path::new("/tmp/repo")),
            "My pane",
            &argv,
        );
        let args: Vec<String> = args
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let dash = args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(&args[dash + 1..], argv.as_slice());
        assert_eq!(
            &args[..6],
            [
                "run",
                "--autostart=false",
                "-s",
                "session-1",
                "--json",
                "--shell=none"
            ]
        );
        assert!(args.contains(&"--cwd".to_string()));
        assert!(args.contains(&"/tmp/repo".to_string()));
        assert!(args.contains(&"--label=My pane".to_string()));

        // A label starting with '-' stays a value, never a flag.
        let args = run_tab_argv("session-1", None, "-danger", &argv);
        let args: Vec<String> = args
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.contains(&"--label=-danger".to_string()));
        assert!(!args.iter().any(|arg| arg == "-danger"));
    }
}
