use super::*;

/// A tab that is missing the sidebar, with the pane to split beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingPanel {
    pub window_id: String,
    pub anchor_block_id: String,
}

/// The tabs of `session_id` that have no block labelled `rex-explorer panel`,
/// with the block to anchor a new panel beside (the window's focused block,
/// else its first). A tab whose panel was deliberately hidden has a marker
/// from the toggle action, so it is not "missing": the detached panel can be
/// moved back. A detached panel with no marker could belong to any window,
/// so the backfill leaves the whole session alone rather than risk spawning
/// a duplicate.
///
/// Read from one `rex window ls --json` for the session's windows and one
/// `session.list_blocks` for the labels/placements. Both are best-effort;
/// any failure returns an empty list rather than a reason to create a pane
/// on a guess.
pub fn tabs_missing_panel(session_id: &str, data_dir: &std::path::Path) -> Vec<MissingPanel> {
    if session_id.trim().is_empty() {
        return Vec::new();
    }
    let program = resolve_rex_bin();
    let windows = std::process::Command::new(&program)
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
        .and_then(|o| parse_window_blocks(&String::from_utf8_lossy(&o.stdout)));
    let Some((focused, windows)) = windows else {
        return Vec::new();
    };
    let blocks = std::process::Command::new(&program)
        .args(["api", "call", "session.list_blocks", "--autostart=false"])
        .arg(serde_json::json!({ "session_id": session_id }).to_string())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| parse_block_records(&String::from_utf8_lossy(&o.stdout)));
    let Some(blocks) = blocks else {
        return Vec::new();
    };
    let Some(hidden_windows) = hidden_windows_for(data_dir, session_id, &windows, &blocks) else {
        return Vec::new();
    };
    let labels: HashMap<String, String> = blocks
        .into_iter()
        .map(|(id, block)| (id, block.label))
        .collect();
    missing_from_with_hidden(&focused, &windows, &labels, PANEL_LABEL, &hidden_windows)
}

/// The block label the panel pane carries; the same string
/// `layout.PANEL_LABEL` uses, so a layout-placed panel counts as present.
pub const PANEL_LABEL: &str = "rex-explorer panel";

/// One parsed `rex window ls --json`: the focused block per window id, and
/// the window's block ids in layout order.
pub(crate) type WindowBlocks = (
    std::collections::HashMap<String, String>,
    Vec<(String, Vec<String>)>,
);

pub(crate) fn parse_window_blocks(json: &str) -> Option<WindowBlocks> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let windows = value.get("windows")?.as_array()?;
    let mut focused = std::collections::HashMap::new();
    let mut rows = Vec::with_capacity(windows.len());
    for window in windows {
        let window_id = window.get("window_id")?.as_str()?.to_string();
        let mut ids = Vec::new();
        if let Some(layers) = window.get("layers").and_then(|v| v.as_array()) {
            for layer in layers {
                if let Some(blocks) = layer.get("blocks").and_then(|v| v.as_array()) {
                    for block in blocks {
                        if let Some(id) = block.get("block_id").and_then(|v| v.as_str()) {
                            ids.push(id.to_string());
                        }
                    }
                }
            }
        }
        if let Some(focus) = window.get("focused_block_id").and_then(|v| v.as_str()) {
            focused.insert(window_id.clone(), focus.to_string());
        }
        rows.push((window_id, ids));
    }
    Some((focused, rows))
}

/// One `session.list_blocks` entry: the label used for panel discovery and
/// the placement that distinguishes a detached panel from a placed one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BlockRecord {
    pub(crate) label: String,
    pub(crate) placement: String,
}

/// The windows whose panels are deliberately hidden. Returns `None` when a
/// detached panel has no hidden-window marker: its original window is
/// unknowable, so the caller must not backfill anywhere in the session.
pub(crate) fn hidden_windows_for(
    data_dir: &std::path::Path,
    session_id: &str,
    windows: &[(String, Vec<String>)],
    blocks: &HashMap<String, BlockRecord>,
) -> Option<HashSet<String>> {
    let mut hidden_windows = HashSet::new();
    let mut marked_detached = HashSet::new();
    for (window_id, _) in windows {
        if let Some(block_id) = read_hidden_block(data_dir, session_id, window_id)
            && blocks
                .get(&block_id)
                .is_some_and(|block| block.label == PANEL_LABEL && block.placement == "detached")
        {
            hidden_windows.insert(window_id.clone());
            marked_detached.insert(block_id);
        }
    }
    if blocks.iter().any(|(id, block)| {
        block.label == PANEL_LABEL && block.placement == "detached" && !marked_detached.contains(id)
    }) {
        return None;
    }
    Some(hidden_windows)
}

/// `session.list_blocks` pairs: block id → label/placement.
pub(crate) fn parse_block_records(json: &str) -> Option<HashMap<String, BlockRecord>> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let blocks = value.get("blocks")?.as_array()?;
    let mut records = HashMap::with_capacity(blocks.len());
    for block in blocks {
        let (Some(id), Some(label)) = (
            block.get("block_id").and_then(|v| v.as_str()),
            block.get("label").and_then(|v| v.as_str()),
        ) else {
            continue;
        };
        let placement = block
            .get("placement")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        records.insert(
            id.to_string(),
            BlockRecord {
                label: label.to_string(),
                placement,
            },
        );
    }
    Some(records)
}

/// Pure part of [`tabs_missing_panel`]: which windows lack a block whose
/// label is `panel_label`, and what to anchor a new one beside.
pub fn missing_from(
    focused: &std::collections::HashMap<String, String>,
    windows: &[(String, Vec<String>)],
    labels: &std::collections::HashMap<String, String>,
    panel_label: &str,
) -> Vec<MissingPanel> {
    missing_from_with_hidden(focused, windows, labels, panel_label, &HashSet::new())
}

/// Like [`missing_from`], with windows whose panel is deliberately hidden
/// left out of the result.
pub fn missing_from_with_hidden(
    focused: &std::collections::HashMap<String, String>,
    windows: &[(String, Vec<String>)],
    labels: &std::collections::HashMap<String, String>,
    panel_label: &str,
    hidden_windows: &HashSet<String>,
) -> Vec<MissingPanel> {
    let mut missing = Vec::new();
    for (window_id, blocks) in windows {
        if hidden_windows.contains(window_id) {
            continue;
        }
        if blocks
            .iter()
            .any(|id| labels.get(id).is_some_and(|l| l == panel_label))
        {
            continue;
        }
        let anchor = focused
            .get(window_id)
            .cloned()
            .or_else(|| blocks.first().cloned());
        let Some(anchor_block_id) = anchor else {
            continue;
        };
        missing.push(MissingPanel {
            window_id: window_id.clone(),
            anchor_block_id,
        });
    }
    missing
}

/// Start a panel in `tab` beside `anchor_block_id`, as a separate process.
///
/// This is what makes a tab that Rex's own "New Tab" created get a sidebar:
/// the new window is made by the app with a bare shell, and no server event
/// can add a pane to it. The running panel spots the gap on its next tick
/// and calls `rex split`, whose child is an independent `rex-explorer panel`
/// — a pane of its own, with its own process, exactly like the first one.
#[allow(clippy::too_many_arguments)]
pub fn start_panel_in(
    tab: &MissingPanel,
    session_id: &str,
    refresh: u64,
    share: f64,
    side: PanelSide,
    files_size: super::FilesSize,
    files_dim_ignored: bool,
) -> anyhow::Result<()> {
    let program = resolve_rex_bin();
    let cli = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "rex-explorer".to_string());
    // `rex split --ratio` is the *new* block's share (live-probed: --ratio 28
    // put the shell at 0.72 and the new pane at 0.28), not the before side's
    // — so it takes the panel's share directly. The refit below then only
    // corrects the settle; it is no longer what sets the width.
    let ratio = (share * 100.0).round().clamp(1.0, 99.0) as i64;
    let out = std::process::Command::new(&program)
        .args([
            "split",
            "--json",
            "--autostart=false",
            "--focus=false",
            "--label",
            PANEL_LABEL,
        ])
        .arg(format!("--split={}", side.cli_split()))
        .arg("--ratio")
        .arg(ratio.to_string())
        .arg("-s")
        .arg(session_id)
        .arg("-b")
        .arg(&tab.anchor_block_id)
        .arg("--")
        .arg(&cli)
        .args([
            "panel",
            "--refresh",
            &refresh.to_string(),
            "--side",
            side.as_str(),
        ])
        .args({
            let mut extra: Vec<String> = Vec::new();
            if files_size != super::FilesSize::All {
                extra.push("--files-size".to_string());
                extra.push(files_size.as_str().to_string());
            }
            if !files_dim_ignored {
                extra.push("--files-dim-ignored".to_string());
                extra.push("false".to_string());
            }
            extra
        })
        .output()
        .map_err(|e| anyhow::anyhow!("failed to run `{program} split`: {e}"))?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        anyhow::bail!(
            "can't start a panel in {}: {}",
            tab.window_id,
            if detail.is_empty() {
                format!("exit status {}", out.status)
            } else {
                detail
            }
        );
    }
    // `rex split --ratio` is ignored by the server (live-probed: every value
    // settles at 0.5), so the pane starts half the window wide. Resize it
    // afterwards, the same way the Lua toggle does — otherwise a backfilled
    // panel is visibly wider than the one a session opened with.
    if let Some(block_id) = parse_split_block(&String::from_utf8_lossy(&out.stdout)) {
        // Quiet: this runs inside the caller's refresh tick, and the loud
        // form's JSON line would land in the frame being drawn.
        let _ = fit_pane_quiet(&block_id, &tab.anchor_block_id, share, side);
    }
    Ok(())
}

/// The block a `rex split --json` result created, or None when the output
/// is not the documented shape. Best effort: a parse miss only means the
/// pane keeps the width the split gave it.
pub fn parse_split_block(json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    value
        .get("block_ids")?
        .as_array()?
        .first()?
        .as_str()
        .map(str::to_string)
}

/// Enables the tab backfill for a panel: when the panel's own tab has a
/// block labelled `PANEL_LABEL` and another tab has none, start one there.
/// Returns the tab ids it started a panel in.
///
/// Every panel of the session may call this, but only one runs at a time:
/// the work is done under a session lock (`lock::acquire`). Without it two
/// panels ticking together both read "this tab has no panel" and both split
/// one in, leaving the tab with two — which panel ticks first is not
/// something a panel can know, and a table in the Lua config cannot help,
/// since those are separate processes (the race rex-info's D12 documents).
/// The loser of the lock simply skips this tick; the winner's split is
/// visible to its next read.
#[allow(clippy::too_many_arguments)]
pub fn ensure_every_tab_has_panel(
    session_id: &str,
    data_dir: &std::path::Path,
    refresh: u64,
    share: f64,
    side: PanelSide,
    files_size: super::FilesSize,
    files_dim_ignored: bool,
) -> Vec<String> {
    // A detached panel should wait to be moved back, not fill other tabs.
    let Some(own) = own_block() else {
        return Vec::new();
    };
    if !block_is_placed(session_id, &own) {
        return Vec::new();
    }
    let Ok(dir) = prepare_lock_dir() else {
        return Vec::new();
    };
    let path = dir.join(format!("{}.lock", lock_name(session_id)));
    let Ok(_guard) = crate::lock::acquire(&path, std::time::Duration::from_secs(2)) else {
        // Another panel holds it and is already filling this session.
        return Vec::new();
    };
    let mut started = Vec::new();
    for tab in tabs_missing_panel(session_id, data_dir) {
        if start_panel_in(
            &tab,
            session_id,
            refresh,
            share,
            side,
            files_size,
            files_dim_ignored,
        )
        .is_ok()
        {
            started.push(tab.window_id);
        }
    }
    started
}
