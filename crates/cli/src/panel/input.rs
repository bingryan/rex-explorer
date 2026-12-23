use super::*;

/// The rows the keyboard walks, in screen order. One entry per clickable
/// row; a row with both a fold marker and a select action yields the select
/// action, so Enter opens the row rather than folding it. Toolbar icons are
/// skipped here (they have their own single-key shortcuts); blank and
/// context rows have no hits and never appear.
pub(crate) fn selectable_entries(frame: &PanelFrame) -> Vec<(usize, usize, PanelTarget)> {
    let mut rows: Vec<usize> = frame
        .hits
        .iter()
        .filter(|hit| !matches!(hit.target, PanelTarget::Toolbar { .. }))
        .map(|hit| hit.row)
        .collect();
    rows.sort_unstable();
    rows.dedup();
    rows.into_iter()
        .filter_map(|row| {
            let row_hits: Vec<&HitRow> = frame.hits.iter().filter(|hit| hit.row == row).collect();
            let primary = row_hits
                .iter()
                .copied()
                .find(|hit| {
                    !matches!(
                        hit.target,
                        PanelTarget::Fold { .. }
                            | PanelTarget::FoldAgent { .. }
                            | PanelTarget::ToggleProject { .. }
                    )
                })
                .or_else(|| row_hits.first().copied())?;
            let col = match primary.cols {
                Some((start, _)) => start,
                None => 0,
            };
            Some((row, col, primary.target.clone()))
        })
        .collect()
}

/// Coordinates that click `target` in this frame, using its own hit span so
/// a toolbar icon or a session row's select span receives the click where it
/// expects it. The first matching hit wins.
pub(crate) fn click_for_target(
    frame: &PanelFrame,
    target: &PanelTarget,
) -> Option<crate::mouse::Click> {
    let hit = frame.hits.iter().find(|hit| &hit.target == target)?;
    let col = match hit.cols {
        Some((start, _)) => start,
        None => 0,
    };
    Some(crate::mouse::Click { row: hit.row, col })
}

/// Put a quiet selection marker in the leftmost cell of the selected row.
/// It replaces the leading space, so every column stays where it was and
/// click hit rows remain valid.
pub(crate) fn mark_selected_row(
    frame: &mut PanelFrame,
    row: usize,
    color: bool,
    theme: crate::appearance::Theme,
) {
    let mut lines: Vec<String> = frame.text.split('\n').map(str::to_string).collect();
    if let Some(line) = lines.get_mut(row)
        && line.starts_with(' ')
    {
        let marker = if color {
            super::render::paint_code(color, theme, "1;36", "›")
        } else {
            "›".to_string()
        };
        line.replace_range(0..1, &marker);
    }
    frame.text = lines.join("\n");
}

/// The target under a click at `row`/`col`, if the frame put one there.
/// `col` is not used to discriminate today: a row is one target, so the
/// whole line is the hit area (a bigger target than a ❯ glyph, and one a
/// mis-mapped row cannot turn into a wrong action).
/// The target a click at `(row, col)` lands on, or `None` for an inert
/// cell. A whole-row target matches any column; a toolbar icon matches only
/// its own span, so the icons on one line stay separate targets.
pub fn hit_at(frame: &PanelFrame, row: usize, col: usize) -> Option<&PanelTarget> {
    frame
        .hits
        .iter()
        .find(|hit| hit.covers(row, col))
        .map(|hit| &hit.target)
}

/// The context-menu target at `(row, col)`: the hit's explicit menu target
/// when present, otherwise its primary target.
pub fn menu_target_at(frame: &PanelFrame, row: usize, col: usize) -> Option<&PanelTarget> {
    frame
        .hits
        .iter()
        .find(|hit| hit.covers(row, col))
        .map(|hit| hit.menu_target.as_ref().unwrap_or(&hit.target))
}

/// The context-menu target for a keyboard-selected primary target.
pub fn menu_target_for<'a>(frame: &'a PanelFrame, target: &PanelTarget) -> Option<&'a PanelTarget> {
    let mut fallback = None;
    for hit in &frame.hits {
        if &hit.target != target {
            continue;
        }
        if let Some(menu) = &hit.menu_target {
            return Some(menu);
        }
        if fallback.is_none() {
            fallback = Some(&hit.target);
        }
    }
    fallback
}
