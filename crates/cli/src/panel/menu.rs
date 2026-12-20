use super::*;

/// The project context menu opened by right-clicking a `PROJECTS` row.
///
/// It is a small modal overlay owned by the panel process: the frame is
/// still rendered exactly as before, then blanked rows carry the menu box and
/// the menu rows become `PanelTarget::MenuItem` hits. The state is memory-only
/// and closes on Cancel/Esc/click-outside or after an action runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectMenu {
    pub(crate) mode: ProjectMenuMode,
    /// Cell of the right-button press that opened the menu, used to place the
    /// popup near the pointer (clamped inside the pane).
    pub(crate) anchor: crate::mouse::Click,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProjectMenuMode {
    Actions {
        project: String,
        favorite: bool,
        selected: usize,
    },
    ConfirmRemove {
        project: String,
        selected: usize,
    },
    Rename {
        project: String,
        input: String,
    },
}

impl ProjectMenu {
    pub(crate) fn project(&self) -> &str {
        match &self.mode {
            ProjectMenuMode::Actions { project, .. }
            | ProjectMenuMode::ConfirmRemove { project, .. }
            | ProjectMenuMode::Rename { project, .. } => project,
        }
    }
}

/// Number of rows in the actions menu; indices follow [`project_menu_entries`].
pub(crate) const PROJECT_MENU_ACTIONS: usize = 6;

/// One selectable row of a context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MenuEntry {
    pub(crate) label: String,
    pub(crate) destructive: bool,
}

pub(crate) fn project_menu_entries(favorite: bool) -> Vec<MenuEntry> {
    let plain = |label: &str| MenuEntry {
        label: label.to_string(),
        destructive: false,
    };
    vec![
        plain("Open"),
        plain("Open in Files View"),
        plain(if favorite {
            "Remove from Favorites"
        } else {
            "Add to Favorites"
        }),
        plain("Rename…"),
        MenuEntry {
            label: "Remove Registration…".to_string(),
            destructive: true,
        },
        plain("Cancel"),
    ]
}

/// What a menu activation asks the panel loop to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProjectMenuEffect {
    Open(String),
    OpenFiles(String),
    ToggleFavorite(String),
    Rename { project: String, to: String },
    Remove(String),
}

/// Worktree right-click menu opened from a Tab3 WORKTREES row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorktreeMenu {
    pub(crate) repo_root: std::path::PathBuf,
    pub(crate) path: std::path::PathBuf,
    pub(crate) name: String,
    pub(crate) branch: Option<String>,
    pub(crate) removable: bool,
    pub(crate) selected: usize,
    pub(crate) anchor: crate::mouse::Click,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorktreeMenuEffect {
    OpenInNewTab {
        path: std::path::PathBuf,
        name: String,
    },
    Remove {
        repo_root: std::path::PathBuf,
        path: std::path::PathBuf,
        name: String,
        branch: Option<String>,
    },
    CopyPath {
        path: std::path::PathBuf,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorktreeMenuKind {
    OpenInNewTab,
    Remove,
    CopyPath,
    Cancel,
}

fn worktree_menu_items(removable: bool) -> Vec<(MenuEntry, WorktreeMenuKind)> {
    let plain = |label: &str, kind: WorktreeMenuKind| {
        (
            MenuEntry {
                label: label.to_string(),
                destructive: false,
            },
            kind,
        )
    };
    let mut items = vec![plain("Open in new tab", WorktreeMenuKind::OpenInNewTab)];
    if removable {
        items.push((
            MenuEntry {
                label: "Remove…".to_string(),
                destructive: true,
            },
            WorktreeMenuKind::Remove,
        ));
    }
    items.push(plain("Copy path", WorktreeMenuKind::CopyPath));
    items.push(plain("Cancel", WorktreeMenuKind::Cancel));
    items
}

/// Build the popup box for a worktree menu.
pub(crate) fn build_worktree_menu_box(
    menu: &WorktreeMenu,
    width: usize,
    color: bool,
) -> (Vec<String>, Vec<(usize, usize)>) {
    let items = worktree_menu_items(menu.removable);
    let entries: Vec<MenuEntry> = items.iter().map(|(entry, _)| entry.clone()).collect();
    build_menu_box_lines(
        &format!("Worktree · {}", menu.name),
        &[],
        &entries,
        Some(menu.selected),
        width,
        color,
    )
}

fn worktree_menu_activate(menu: &WorktreeMenu, index: usize) -> (Option<WorktreeMenuEffect>, bool) {
    let items = worktree_menu_items(menu.removable);
    let Some((_, kind)) = items.get(index) else {
        return (None, false);
    };
    match kind {
        WorktreeMenuKind::OpenInNewTab => (
            Some(WorktreeMenuEffect::OpenInNewTab {
                path: menu.path.clone(),
                name: menu.name.clone(),
            }),
            true,
        ),
        WorktreeMenuKind::Remove => (
            Some(WorktreeMenuEffect::Remove {
                repo_root: menu.repo_root.clone(),
                path: menu.path.clone(),
                name: menu.name.clone(),
                branch: menu.branch.clone(),
            }),
            true,
        ),
        WorktreeMenuKind::CopyPath => (
            Some(WorktreeMenuEffect::CopyPath {
                path: menu.path.clone(),
            }),
            true,
        ),
        WorktreeMenuKind::Cancel => (None, true),
    }
}

pub(crate) fn apply_worktree_menu_overlay(
    frame: &mut PanelFrame,
    menu: &WorktreeMenu,
    color: bool,
    width: usize,
) {
    let (menu_lines, item_rows) = build_worktree_menu_box(menu, width, color);
    apply_menu_overlay(frame, &menu_lines, &item_rows, menu.anchor, width);
}

/// Feed one input while a worktree context menu is open. Mirrors the project
/// menu handling: inputs never reach the panel underneath.
pub(crate) fn handle_worktree_menu_input(
    menu: &mut Option<WorktreeMenu>,
    frame: &PanelFrame,
    input: crate::mouse::PanelInput,
    mouse_at: &mut Option<crate::mouse::Click>,
    needs_redraw: &mut bool,
) -> Option<WorktreeMenuEffect> {
    let mut current = menu.take()?;
    let count = worktree_menu_items(current.removable).len();
    let mut keep = true;
    let mut effect = None;
    let is_hover = matches!(
        input,
        crate::mouse::PanelInput::Hover(_) | crate::mouse::PanelInput::Drag(_)
    );
    match input {
        crate::mouse::PanelInput::Hover(click) | crate::mouse::PanelInput::Drag(click) => {
            *mouse_at = Some(click);
        }
        crate::mouse::PanelInput::Focus(_)
        | crate::mouse::PanelInput::Release
        | crate::mouse::PanelInput::Scroll(_) => {}
        crate::mouse::PanelInput::Wake | crate::mouse::PanelInput::StructuralWake => {
            *needs_redraw = true;
        }
        crate::mouse::PanelInput::Key(key) => match key {
            crate::mouse::Key::Up | crate::mouse::Key::Char('k') => {
                current.selected = if current.selected == 0 {
                    count - 1
                } else {
                    current.selected - 1
                };
                *needs_redraw = true;
            }
            crate::mouse::Key::Down | crate::mouse::Key::Char('j') => {
                current.selected = (current.selected + 1) % count;
                *needs_redraw = true;
            }
            crate::mouse::Key::Enter => {
                let (next, close) = worktree_menu_activate(&current, current.selected);
                effect = next;
                if close {
                    keep = false;
                }
            }
            crate::mouse::Key::Escape => keep = false,
            _ => {}
        },
        crate::mouse::PanelInput::Click(click) => match hit_at(frame, click.row, click.col) {
            Some(PanelTarget::MenuItem { index }) => {
                let index = *index;
                let (next, close) = worktree_menu_activate(&current, index);
                effect = next;
                if close {
                    keep = false;
                }
            }
            _ => keep = false,
        },
        crate::mouse::PanelInput::RightClick(click) => {
            *mouse_at = Some(click);
            keep = false;
        }
    }
    if effect.is_some() {
        keep = false;
    }
    if keep {
        *menu = Some(current);
    }
    if !is_hover {
        *needs_redraw = true;
    }
    effect
}

fn build_menu_box_lines(
    title: &str,
    body: &[String],
    entries: &[MenuEntry],
    selected: Option<usize>,
    width: usize,
    color: bool,
) -> (Vec<String>, Vec<(usize, usize)>) {
    let width = width.max(1);
    let title = title.to_string();
    let body = body.to_vec();
    let entries = entries.to_vec();
    let entry_width = entries
        .iter()
        .map(|entry| 2 + crate::render::visible_len(&entry.label))
        .max()
        .unwrap_or(0);
    let body_width = body
        .iter()
        .map(|line| crate::render::visible_len(line))
        .max()
        .unwrap_or(0);
    let needed = (entry_width + 4)
        .max(body_width + 4)
        .max(title_len(&title) + 5)
        .max(24);
    let box_width = width.min(needed);
    let inner = box_width.saturating_sub(4);
    let border = paint(color, "2", "│");

    let mut lines: Vec<String> = Vec::new();
    let title_display = cut_to(&title, box_width.saturating_sub(5));
    let title_dashes = box_width.saturating_sub(5 + crate::render::visible_len(&title_display));
    let top = format!("┌─ {} {}┐", title_display, "─".repeat(title_dashes));
    lines.push(paint(color, "2", &top));
    for line in &body {
        let text = cut_to(line, inner);
        let pad = inner.saturating_sub(crate::render::visible_len(&text));
        lines.push(format!("{border} {text}{} {border}", " ".repeat(pad)));
    }
    let mut item_rows: Vec<(usize, usize)> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let is_selected = selected == Some(index);
        let marker = if is_selected { "›" } else { " " };
        let label_len = crate::render::visible_len(&entry.label);
        let pad = inner.saturating_sub(2 + label_len);
        let content = if is_selected {
            let plain = format!("{marker} {}{}", entry.label, " ".repeat(pad));
            paint(color, "1;7", &plain)
        } else if entry.destructive {
            format!(
                "{marker} {}{}{}",
                paint(color, "31", &entry.label),
                "",
                " ".repeat(pad)
            )
        } else {
            format!("{marker} {}{}", entry.label, " ".repeat(pad))
        };
        item_rows.push((lines.len(), index));
        lines.push(format!("{border} {content} {border}"));
    }
    lines.push(paint(
        color,
        "2",
        &format!("╰{}╯", "─".repeat(box_width.saturating_sub(2))),
    ));
    (lines, item_rows)
}

fn title_len(title: &str) -> usize {
    crate::render::visible_len(title)
}

fn apply_menu_overlay(
    frame: &mut PanelFrame,
    menu_lines: &[String],
    item_rows: &[(usize, usize)],
    anchor: crate::mouse::Click,
    width: usize,
) {
    let mut lines: Vec<String> = frame.text.split('\n').map(str::to_string).collect();
    let height = lines.len();
    if height == 0 || menu_lines.is_empty() {
        return;
    }
    let cols = width.max(1);
    let box_width = crate::render::visible_len(&menu_lines[0]);
    let visible_count = menu_lines.len().min(height);
    let start_row = anchor.row.min(height.saturating_sub(visible_count));
    let start_col = anchor.col.min(cols.saturating_sub(box_width));
    frame
        .hits
        .retain(|hit| hit.row < start_row || hit.row >= start_row + visible_count);
    for (local, line) in menu_lines.iter().take(visible_count).enumerate() {
        let row = start_row + local;
        let right_pad = cols.saturating_sub(start_col + box_width);
        lines[row] = format!("{}{}{}", " ".repeat(start_col), line, " ".repeat(right_pad));
    }
    frame.text = lines.join("\n");
    for &(local, index) in item_rows {
        if local < visible_count {
            frame.hits.push(HitRow::span(
                start_row + local,
                start_col,
                (start_col + box_width).min(cols.max(start_col + 1)),
                PanelTarget::MenuItem { index },
            ));
        }
    }
}

/// Build the popup box for `menu`: colored/plain rows, plus the local row
/// indices of every selectable entry and the entry's index in that menu.
/// All rows are the same visible width and fit `width`.
pub(crate) fn build_project_menu_box(
    menu: &ProjectMenu,
    width: usize,
    color: bool,
) -> (Vec<String>, Vec<(usize, usize)>) {
    let (title, body, entries, selected): (String, Vec<String>, Vec<MenuEntry>, Option<usize>) =
        match &menu.mode {
            ProjectMenuMode::Actions {
                project,
                favorite,
                selected,
            } => (
                format!("Actions · {project}"),
                Vec::new(),
                project_menu_entries(*favorite),
                Some(*selected),
            ),
            ProjectMenuMode::ConfirmRemove { project, selected } => (
                "Remove project".to_string(),
                vec![
                    format!("Remove \"{project}\"?"),
                    "Files on disk are NOT deleted.".to_string(),
                ],
                vec![
                    MenuEntry {
                        label: "Cancel".to_string(),
                        destructive: false,
                    },
                    MenuEntry {
                        label: "Remove Registration".to_string(),
                        destructive: true,
                    },
                ],
                Some(*selected),
            ),
            ProjectMenuMode::Rename { project, input } => (
                "Rename project".to_string(),
                vec![
                    format!("Current: {project}"),
                    format!("> {input}_"),
                    "Enter save · Esc cancel".to_string(),
                ],
                Vec::new(),
                None,
            ),
        };
    build_menu_box_lines(&title, &body, &entries, selected, width, color)
}

/// Draw `menu` over `frame` and replace the covered hits with menu-item
/// targets. Rows the popup covers are blanked so stale clicks cannot fire
/// through it; the popup is clamped to the pane's current width and height.
pub(crate) fn apply_project_menu_overlay(
    frame: &mut PanelFrame,
    menu: &ProjectMenu,
    color: bool,
    width: usize,
) {
    let (menu_lines, item_rows) = build_project_menu_box(menu, width, color);
    apply_menu_overlay(frame, &menu_lines, &item_rows, menu.anchor, width);
}

/// Activate a selectable menu row. Returns the panel effect (if any) and
/// whether the menu should close.
pub(crate) fn activate_project_menu_item(
    current: &mut ProjectMenu,
    index: usize,
) -> (Option<ProjectMenuEffect>, bool) {
    let mode = current.mode.clone();
    match mode {
        ProjectMenuMode::Actions { project, .. } => {
            if index >= PROJECT_MENU_ACTIONS {
                return (None, false);
            }
            if let ProjectMenuMode::Actions { selected, .. } = &mut current.mode {
                *selected = index;
            }
            match index {
                0 => (Some(ProjectMenuEffect::Open(project)), true),
                1 => (Some(ProjectMenuEffect::OpenFiles(project)), true),
                2 => (Some(ProjectMenuEffect::ToggleFavorite(project)), true),
                3 => {
                    let input = project.clone();
                    current.mode = ProjectMenuMode::Rename { project, input };
                    (None, false)
                }
                4 => {
                    current.mode = ProjectMenuMode::ConfirmRemove {
                        project,
                        selected: 0,
                    };
                    (None, false)
                }
                5 => (None, true),
                _ => (None, false),
            }
        }
        ProjectMenuMode::ConfirmRemove { project, .. } => match index {
            0 => (None, true),
            1 => (Some(ProjectMenuEffect::Remove(project)), true),
            _ => (None, false),
        },
        ProjectMenuMode::Rename { .. } => (None, false),
    }
}

/// Feed one input while a context menu is open. Menu inputs never reach the
/// panel underneath: clicks outside close the menu instead of activating the
/// row behind it. Returns an effect for the panel loop to apply.
pub(crate) fn handle_project_menu_input(
    menu: &mut Option<ProjectMenu>,
    frame: &PanelFrame,
    input: crate::mouse::PanelInput,
    mouse_at: &mut Option<crate::mouse::Click>,
    needs_redraw: &mut bool,
) -> Option<ProjectMenuEffect> {
    let mut current = menu.take()?;
    let mut keep = true;
    let mut effect = None;
    let is_hover = matches!(
        input,
        crate::mouse::PanelInput::Hover(_) | crate::mouse::PanelInput::Drag(_)
    );
    match input {
        crate::mouse::PanelInput::Hover(click) | crate::mouse::PanelInput::Drag(click) => {
            *mouse_at = Some(click);
        }
        crate::mouse::PanelInput::Focus(_)
        | crate::mouse::PanelInput::Release
        | crate::mouse::PanelInput::Scroll(_) => {}
        crate::mouse::PanelInput::Wake | crate::mouse::PanelInput::StructuralWake => {
            *needs_redraw = true;
        }
        crate::mouse::PanelInput::Key(key) => match &mut current.mode {
            ProjectMenuMode::Actions { selected, .. } => match key {
                crate::mouse::Key::Up | crate::mouse::Key::Char('k') => {
                    *selected = if *selected == 0 {
                        PROJECT_MENU_ACTIONS - 1
                    } else {
                        *selected - 1
                    };
                    *needs_redraw = true;
                }
                crate::mouse::Key::Down | crate::mouse::Key::Char('j') => {
                    *selected = (*selected + 1) % PROJECT_MENU_ACTIONS;
                    *needs_redraw = true;
                }
                crate::mouse::Key::Enter => {
                    let index = *selected;
                    let (next, close) = activate_project_menu_item(&mut current, index);
                    effect = next;
                    if close {
                        keep = false;
                    }
                }
                crate::mouse::Key::Escape => keep = false,
                _ => {}
            },
            ProjectMenuMode::ConfirmRemove { selected, .. } => match key {
                crate::mouse::Key::Up
                | crate::mouse::Key::Down
                | crate::mouse::Key::Char('j')
                | crate::mouse::Key::Char('k') => {
                    *selected = if *selected == 0 { 1 } else { 0 };
                    *needs_redraw = true;
                }
                crate::mouse::Key::Enter => {
                    let index = *selected;
                    let (next, close) = activate_project_menu_item(&mut current, index);
                    effect = next;
                    if close {
                        keep = false;
                    }
                }
                crate::mouse::Key::Escape => keep = false,
                _ => {}
            },
            ProjectMenuMode::Rename { project, input } => match key {
                crate::mouse::Key::Escape => keep = false,
                crate::mouse::Key::Enter => {
                    let name = input.trim().to_string();
                    if !name.is_empty() {
                        if name == *project {
                            keep = false;
                        } else {
                            effect = Some(ProjectMenuEffect::Rename {
                                project: project.clone(),
                                to: name,
                            });
                            keep = false;
                        }
                    }
                }
                crate::mouse::Key::Backspace => {
                    if input.pop().is_some() {
                        *needs_redraw = true;
                    }
                }
                crate::mouse::Key::Char(ch) if input.chars().count() < 120 => {
                    input.push(ch);
                    *needs_redraw = true;
                }
                _ => {}
            },
        },
        crate::mouse::PanelInput::Click(click) => match hit_at(frame, click.row, click.col) {
            Some(PanelTarget::MenuItem { index }) => {
                if !matches!(current.mode, ProjectMenuMode::Rename { .. }) {
                    let index = *index;
                    let (next, close) = activate_project_menu_item(&mut current, index);
                    effect = next;
                    if close {
                        keep = false;
                    }
                } else {
                    keep = false;
                }
            }
            _ => keep = false,
        },
        crate::mouse::PanelInput::RightClick(click) => {
            *mouse_at = Some(click);
            keep = false;
        }
    }
    if effect.is_some() {
        keep = false;
    }
    if keep {
        *menu = Some(current);
    }
    if !is_hover {
        *needs_redraw = true;
    }
    effect
}

/// Find the registered project a context-menu action names. The panel model
/// carries display rows, while writes use the authoritative registry row.
pub(crate) fn registered_project(registry: &Registry, name: &str) -> Option<Project> {
    registry
        .list()
        .ok()?
        .into_iter()
        .find(|project| project.name == name)
}
