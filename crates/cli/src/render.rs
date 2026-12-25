//! Plain-text status renderer for the V3 status pane (spec §4.3).
//!
//! Line-oriented output only: no alt-screen, no cursor addressing on the
//! first print. ANSI colors are opt-in via `--color=auto|always|never`.
//! `--refresh N` re-renders every N seconds using a relative cursor-up line
//! rewrite (`ESC[<n>F` + clear-to-EOL) — still no alt-screen. Ctrl-C uses the
//! process default (SIGINT terminates the loop; there is no hidden screen
//! state to restore).

use std::io::{self, IsTerminal, Write};
use std::path::Path;

use clap::ValueEnum;
use rex_explorer_core::registry::Registry;
use rex_explorer_core::{Project, Repository, git};
use rex_explorer_plugin_api::{SectionContribution, SectionStatus};

/// Width of the horizontal rule under the header line. This is the fallback
/// for piped output; the `--refresh` loop clamps it to the terminal width
/// (minus one column) because a rule wider than the pane wraps, and a wrapped
/// line breaks the cursor-up line accounting — every redraw then leaks one
/// line and the pane accumulates headers (observed live in a 53-column pane).
pub const DIVIDER_WIDTH: usize = 56;
/// Upper bound for the refresh rule on a tty. Split panes on a 80-column
/// window are commonly 50–60 columns, and a pane's pty-reported winsize can
/// be stale-high (live-probed), so 48 keeps the rule on one line even when
/// the report lies. The cap only narrows the rule; it never widens one.
pub const RULE_WIDTH_CAP: usize = 48;
/// SGR reset, appended after every colored span.
const RESET: &str = "\x1b[0m";

/// DEC private mode 2026: begin a synchronized update. A terminal that
/// supports it holds the painted cells until the matching end marker, so a
/// full-frame redraw is presented as one update instead of line by line.
/// Terminals that do not know the mode ignore it.
pub const SYNC_BEGIN: &str = "\x1b[?2026h";
/// DEC private mode 2026: end the synchronized update (and let the terminal
/// present the frame).
pub const SYNC_END: &str = "\x1b[?2026l";

/// Whether this output should bracket frames in DEC 2026 synchronized
/// output. Only a tty gets escape sequences; Rex is known to support the
/// mode, and `REX_EXPLORER_SYNC_OUTPUT` overrides detection for other
/// terminals or to turn it off (`0/off/false` or `1/on/true`).
pub fn synchronized_output(is_tty: bool) -> bool {
    if !is_tty {
        return false;
    }
    let override_value = std::env::var("REX_EXPLORER_SYNC_OUTPUT").ok();
    let term_program = std::env::var("TERM_PROGRAM").ok();
    let term = std::env::var("TERM").ok();
    synchronized_output_from(
        override_value.as_deref(),
        term_program.as_deref(),
        term.as_deref(),
    )
}

/// Pure half of [`synchronized_output`], so the detection rules are testable
/// without touching the process environment.
pub(crate) fn synchronized_output_from(
    override_value: Option<&str>,
    term_program: Option<&str>,
    term: Option<&str>,
) -> bool {
    if let Some(raw) = override_value {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" => {}
            "0" | "false" | "no" | "off" => return false,
            "1" | "true" | "yes" | "on" => return true,
            _ => {}
        }
    }
    term_program
        .map(|program| program.eq_ignore_ascii_case("rex"))
        .unwrap_or(false)
        || term
            .map(|value| value.to_ascii_lowercase().contains("rex"))
            .unwrap_or(false)
}

/// Start a synchronized frame when `enabled`. Callers write the frame and
/// then call [`end_synchronized`] (which also flushes).
pub fn begin_synchronized(out: &mut impl Write, enabled: bool) -> io::Result<()> {
    if enabled {
        out.write_all(SYNC_BEGIN.as_bytes())?;
    }
    Ok(())
}

/// Close a synchronized frame (if enabled) and flush the underlying writer.
pub fn end_synchronized(out: &mut impl Write, enabled: bool) -> io::Result<()> {
    if enabled {
        out.write_all(SYNC_END.as_bytes())?;
    }
    out.flush()
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorMode {
    Auto,
    Always,
    Never,
}

impl ColorMode {
    /// Resolve to "emit ANSI?" — `Auto` colors only when stdout is a tty.
    pub fn resolve(self, stdout_is_tty: bool) -> bool {
        match self {
            ColorMode::Auto => stdout_is_tty,
            ColorMode::Always => true,
            ColorMode::Never => false,
        }
    }
}

/// One repository row in the `REPOSITORIES` section. `None` fields mean
/// "unknown" (see `git::repo_status`).
pub struct RepoLine {
    pub name: String,
    pub branch: Option<String>,
    pub dirty: Option<u64>,
    pub ahead: Option<u64>,
    pub behind: Option<u64>,
    /// The repository directory still exists on disk.
    pub exists: bool,
}

/// Everything the renderer needs. Gathering is done up front so `render`
/// is a pure function of this model (snapshot-testable).
pub struct StatusModel {
    pub name: String,
    pub path: String,
    pub session_label: Option<String>,
    pub repositories: Vec<RepoLine>,
    /// Plugin section contributions (V3 §4.3/§8.1), already ordered by the
    /// collector. Empty ⇒ the `EXTENSIONS` block is omitted entirely.
    pub sections: Vec<SectionContribution>,
}

/// Gather facts for `project` into a render model: active session label
/// (via the session bookkeeping API) and registered repositories.
/// Read-only; never touches the projects table. Plugin sections are supplied
/// separately by [`build_model_with_sections`].
pub fn build_model(
    registry: &Registry,
    project: &Project,
) -> rex_explorer_core::Result<StatusModel> {
    build_model_with_sections(registry, project, Vec::new())
}

/// [`build_model`] plus plugin section contributions for the `EXTENSIONS` block.
pub fn build_model_with_sections(
    registry: &Registry,
    project: &Project,
    sections: Vec<SectionContribution>,
) -> rex_explorer_core::Result<StatusModel> {
    let session_label = registry
        .sessions_for(project.id)?
        .into_iter()
        .find(|s| s.active)
        .map(|s| s.name);
    let repositories = registry
        .repositories_for(project.id)?
        .iter()
        .map(repo_line)
        .collect();
    Ok(StatusModel {
        name: project.name.clone(),
        path: contract_home(&project.root_path),
        session_label,
        repositories,
        sections,
    })
}

fn repo_line(repo: &Repository) -> RepoLine {
    let root = &repo.root_path;
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| root.to_string_lossy().to_string());
    if !root.is_dir() {
        return RepoLine {
            name,
            branch: None,
            dirty: None,
            ahead: None,
            behind: None,
            exists: false,
        };
    }
    let status = git::repo_status(root);
    RepoLine {
        name,
        branch: status.branch,
        dirty: status.dirty,
        ahead: status.ahead,
        behind: status.behind,
        exists: true,
    }
}

/// Contract the user's home directory prefix to `~` for display.
pub(crate) fn contract_home(path: &Path) -> String {
    let Some(home) = dirs::home_dir() else {
        return path.display().to_string();
    };
    match path.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// Wrap `text` in an SGR code when colors are active.
fn paint(active: bool, code: &str, text: &str) -> String {
    if active {
        format!("\x1b[{code}m{text}{RESET}")
    } else {
        text.to_string()
    }
}

/// Remove control characters (C0/C1, including ESC) from text destined for a
/// terminal frame.
///
/// External strings that reach a terminal frame (project/session names, git
/// branches, plugin contributions, transcript titles, file names and file
/// contents) pass through here first: ESC and other control characters are
/// dropped so the text cannot move the cursor, inject OSC sequences (window
/// title, clipboard), or break the row/column click mapping.
pub fn sanitize_terminal_text(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// Sanitize untrusted text coming from a plugin before it reaches a terminal
/// frame: drop C0 controls (including ESC), C1 controls, DEL, BiDi overrides
/// and isolates (U+202A–U+202E, U+2066–U+2069), line/paragraph separators
/// (U+2028, U+2029), and zero-width/format characters (U+061C, U+180E,
/// U+200B–U+200F, U+2060, U+FEFF, U+FFF9–U+FFFB).
pub fn sanitize_plugin_text(text: &str) -> String {
    text.chars()
        .filter(|c| {
            let code = *c as u32;
            if code < 0x20 || (0x7F..=0x9F).contains(&code) {
                return false;
            }
            if (0x202A..=0x202E).contains(&code)
                || (0x2066..=0x2069).contains(&code)
                || code == 0x2028
                || code == 0x2029
                || code == 0x061C
                || code == 0x180E
                || (0xFFF9..=0xFFFB).contains(&code)
            {
                return false;
            }
            if (0x200B..=0x200F).contains(&code) || code == 0x2060 || code == 0xFEFF {
                return false;
            }
            true
        })
        .collect()
}

/// Sanitize one rendered terminal line: expand tabs to four columns first
/// (the file viewer's convention), then drop control characters.
pub fn sanitize_terminal_line(line: &str) -> String {
    line.replace('\t', "    ")
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

/// Branch column content for one repository row.
fn branch_cell(repo: &RepoLine) -> String {
    if !repo.exists {
        return "(missing)".to_string();
    }
    match (&repo.branch, repo.dirty) {
        (Some(branch), _) => branch.clone(),
        (None, Some(_)) => "(detached)".to_string(),
        (None, None) => "(not a git repository)".to_string(),
    }
}

/// Status fragments (dirty / ahead / behind) with their SGR codes.
fn repo_fragments(repo: &RepoLine) -> Vec<(String, &'static str)> {
    let mut parts: Vec<(String, &'static str)> = Vec::new();
    match repo.dirty {
        Some(0) => parts.push(("clean".to_string(), "32")),
        Some(n) => parts.push((format!("{n} modified"), "33")),
        None => {}
    }
    if repo.ahead.is_some_and(|n| n > 0) {
        parts.push((format!("{} ahead", repo.ahead.unwrap()), "35"));
    }
    if repo.behind.is_some_and(|n| n > 0) {
        parts.push((format!("{} behind", repo.behind.unwrap()), "35"));
    }
    parts
}

/// SGR code for a section-line status marker (V3 §8.1: ok|warning|error).
fn status_code(status: SectionStatus) -> &'static str {
    match status {
        SectionStatus::Ok => "32",
        SectionStatus::Warning => "33",
        SectionStatus::Error => "31",
    }
}

/// Renders plugin sections into the `EXTENSIONS` block: each contribution's
/// title as a section heading, then one indented `label  value` line per
/// entry, with the value colored by status when colors are active. Sections
/// arrive already ordered by priority; the order is preserved.
fn render_extensions(lines: &mut Vec<String>, sections: &[SectionContribution], color: bool) {
    if sections.is_empty() {
        return;
    }
    lines.push(paint(color, "1", "EXTENSIONS"));
    for section in sections {
        let title = sanitize_plugin_text(&section.title);
        lines.push(format!("  {}", paint(color, "1", &title)));
        for line in &section.lines {
            let label = sanitize_plugin_text(&line.label);
            let value = sanitize_plugin_text(&line.value);
            let mut rendered = format!("    {label}");
            if !value.is_empty() {
                rendered.push_str("  ");
                rendered.push_str(&match line.status {
                    Some(status) => paint(color, status_code(status), &value),
                    None => value,
                });
            }
            lines.push(rendered.trim_end().to_string());
        }
    }
}

/// Render the model as plain line-oriented text (no trailing newline).
/// `color` decides whether ANSI SGR codes are embedded. Output never
/// contains alt-screen sequences.
pub fn render(model: &StatusModel, color: bool) -> String {
    render_with_width(model, color, DIVIDER_WIDTH)
}

/// [`render`] with an explicit rule width — `--refresh` passes the terminal
/// width minus one so the rule can never wrap the pane (see DIVIDER_WIDTH).
pub fn render_with_width(model: &StatusModel, color: bool, rule_width: usize) -> String {
    let rule_width = rule_width.max(1);
    let mut lines: Vec<String> = Vec::new();
    let name = sanitize_terminal_text(&model.name);
    let path = sanitize_terminal_text(&model.path);

    let mut header = paint(color, "1", &name);
    header.push_str(&paint(color, "2", " · "));
    header.push_str(&path);
    if let Some(label) = model.session_label.as_deref().map(sanitize_terminal_text) {
        header.push_str(&paint(color, "2", " · "));
        header.push_str(&paint(color, "32", &format!("session: {label}")));
    }
    lines.push(header);
    lines.push(paint(color, "2", &"─".repeat(rule_width)));
    lines.push(paint(color, "1", "REPOSITORIES"));
    if model.repositories.is_empty() {
        lines.push("  (no repositories)".to_string());
    } else {
        let names: Vec<String> = model
            .repositories
            .iter()
            .map(|r| sanitize_terminal_text(&r.name))
            .collect();
        let name_w = names.iter().map(|n| n.len()).max().unwrap_or(0);
        let cells: Vec<String> = model
            .repositories
            .iter()
            .map(|r| sanitize_terminal_text(&branch_cell(r)))
            .collect();
        let cell_w = cells.iter().map(|c| c.len()).max().unwrap_or(0);
        for ((repo, name), cell) in model.repositories.iter().zip(&names).zip(&cells) {
            let mut line = format!("  {:<name_w$}  ", name);
            line.push_str(&paint(color, "36", &format!("{cell:<cell_w$}")));
            let fragments = repo_fragments(repo);
            if !fragments.is_empty() {
                let painted: Vec<String> = fragments
                    .iter()
                    .map(|(text, code)| paint(color, code, text))
                    .collect();
                line.push_str("  ");
                line.push_str(&painted.join(" · "));
            }
            lines.push(line.trim_end().to_string());
        }
    }
    render_extensions(&mut lines, &model.sections, color);
    lines.join("\n")
}

/// How a refresh frame should be painted. The first print is `Fresh`
/// (nothing on screen yet). Every later frame is `HomeRedraw`: a
/// home-anchored full-frame redraw — move the cursor to the top of the
/// screen (`ESC[H`), print each line with clear-to-EOL, then clear to the
/// end of the screen (`ESC[J`).
///
/// This replaces the old cursor-up line rewrite, whose correctness relied
/// on the terminal width the process reads (`stty size`) matching the
/// pane's real rendering width. It doesn't: a pane created through the
/// server's split API can settle at a different width than the pty's
/// last-reported winsize (live-probed: pty said 55, the pane rendered 53),
/// so a divider that fit the reported width wrapped, the up-count went
/// stale, and every redraw leaked lines — the stacking the user saw. The
/// home-anchored redraw keeps no line count at all; it is correct for any
/// width, including one the process was never told about.
///
/// It is not alt-screen: the frame simply always occupies the top of the
/// primary screen, and the redraw never pushes lines into scrollback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaintPlan {
    /// Nothing printed yet: print the frame plainly.
    Fresh,
    /// Home-anchored full-frame redraw (`home_rewrite_frame`).
    HomeRedraw,
}

/// The paint decision for one refresh frame. `prev_lines` is how many
/// lines the last paint printed (0 before the first frame).
pub fn paint_plan(prev_lines: usize, _prev_width: usize, _width: usize) -> PaintPlan {
    if prev_lines == 0 {
        PaintPlan::Fresh
    } else {
        PaintPlan::HomeRedraw
    }
}

/// Terminal cell width of one character. CJK ideographs and most emoji are
/// two cells; combining marks and joiners are zero; Nerd Font private-use
/// glyphs are one, matching common terminal emulators' `wcwidth`.
fn char_cells(c: char) -> usize {
    let cp = c as u32;
    if cp == 0
        || cp < 0x20
        || (0x7f..=0x9f).contains(&cp)
        || (0x0300..=0x036f).contains(&cp)
        || (0x0483..=0x0489).contains(&cp)
        || (0x0591..=0x05bd).contains(&cp)
        || cp == 0x05bf
        || (0x05c1..=0x05c2).contains(&cp)
        || (0x05c4..=0x05c5).contains(&cp)
        || cp == 0x05c7
        || (0x0610..=0x061a).contains(&cp)
        || (0x064b..=0x065f).contains(&cp)
        || cp == 0x0670
        || (0x06d6..=0x06dc).contains(&cp)
        || (0x06df..=0x06e4).contains(&cp)
        || (0x06e7..=0x06e8).contains(&cp)
        || (0x06ea..=0x06ed).contains(&cp)
        || (0x0711..=0x0711).contains(&cp)
        || (0x0730..=0x074a).contains(&cp)
        || (0x07a6..=0x07b0).contains(&cp)
        || (0x07eb..=0x07f3).contains(&cp)
        || (0x0816..=0x0819).contains(&cp)
        || (0x081b..=0x0823).contains(&cp)
        || (0x0825..=0x0827).contains(&cp)
        || (0x0829..=0x082d).contains(&cp)
        || (0x0859..=0x085b).contains(&cp)
        || (0x08d3..=0x08e1).contains(&cp)
        || (0x08e3..=0x0902).contains(&cp)
        || (0x093a..=0x093c).contains(&cp)
        || (0x0941..=0x0948).contains(&cp)
        || (0x094d..=0x094d).contains(&cp)
        || (0x0951..=0x0957).contains(&cp)
        || (0x0962..=0x0963).contains(&cp)
        || (0x1ab0..=0x1aff).contains(&cp)
        || (0x1dc0..=0x1dff).contains(&cp)
        || (0x1f3fb..=0x1f3ff).contains(&cp)
        || (0x200b..=0x200f).contains(&cp)
        || (0x202a..=0x202e).contains(&cp)
        || (0x2060..=0x206f).contains(&cp)
        || (0x20d0..=0x20ff).contains(&cp)
        || cp == 0xfeff
        || (0xfe00..=0xfe0f).contains(&cp)
        || (0xfe20..=0xfe2f).contains(&cp)
        || (0xe0100..=0xe01ef).contains(&cp)
    {
        return 0;
    }
    let wide = (0x1100..=0x115f).contains(&cp)
        || (0x231a..=0x231b).contains(&cp)
        || (0x2329..=0x232a).contains(&cp)
        || (0x23e9..=0x23ec).contains(&cp)
        || cp == 0x23f0
        || cp == 0x23f3
        || (0x25fd..=0x25fe).contains(&cp)
        || (0x2614..=0x2615).contains(&cp)
        || (0x2648..=0x2653).contains(&cp)
        || cp == 0x267f
        || cp == 0x2693
        || cp == 0x26a1
        || (0x26aa..=0x26ab).contains(&cp)
        || (0x26bd..=0x26be).contains(&cp)
        || (0x26c4..=0x26c5).contains(&cp)
        || cp == 0x26ce
        || cp == 0x26d4
        || cp == 0x26ea
        || (0x26f2..=0x26f3).contains(&cp)
        || cp == 0x26f5
        || cp == 0x26fa
        || cp == 0x26fd
        || cp == 0x2705
        || (0x270a..=0x270b).contains(&cp)
        || cp == 0x2728
        || cp == 0x274c
        || cp == 0x274e
        || (0x2753..=0x2755).contains(&cp)
        || cp == 0x2757
        || (0x2795..=0x2797).contains(&cp)
        || cp == 0x27b0
        || cp == 0x27bf
        || (0x2b1b..=0x2b1c).contains(&cp)
        || cp == 0x2b50
        || cp == 0x2b55
        || (0x2e80..=0x303e).contains(&cp)
        || (0x3040..=0xa4cf).contains(&cp)
        || (0xa960..=0xa97f).contains(&cp)
        || (0xac00..=0xd7a3).contains(&cp)
        || (0xf900..=0xfaff).contains(&cp)
        || (0xfe10..=0xfe19).contains(&cp)
        || (0xfe30..=0xfe6f).contains(&cp)
        || (0xff00..=0xff60).contains(&cp)
        || (0xffe0..=0xffe6).contains(&cp)
        || (0x1f000..=0x1faff).contains(&cp)
        || (0x20000..=0x3fffd).contains(&cp);
    if wide { 2 } else { 1 }
}

/// Visible terminal-cell width of one line: printable characters, with SGR/
/// CSI sequences (`ESC[…m`), OSC and APC sequences skipped, zero-width
/// combining marks ignored, and wide CJK/emoji characters counted as two
/// cells. Kitty Unicode placeholders (`U+10EEEE`) count as one cell each.
/// Box-drawing characters count as one column each.
pub fn visible_len(line: &str) -> usize {
    let mut len = 0usize;
    let mut chars = line.chars().peekable();
    let mut joined = false;
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for c2 in chars.by_ref() {
                        if ('@'..='~').contains(&c2) {
                            break;
                        }
                    }
                }
                Some('_') => {
                    chars.next();
                    while let Some(c2) = chars.next() {
                        if c2 == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(c2) = chars.next() {
                        if c2 == '\u{07}' {
                            break;
                        }
                        if c2 == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        if c == '\u{200d}' {
            // Zero-width joiner: the following emoji joins this glyph and
            // adds no cells of its own.
            joined = true;
            continue;
        }
        let cells = char_cells(c);
        if joined {
            if cells > 0 {
                joined = false;
                continue;
            }
            continue;
        }
        len += cells;
    }
    len
}

/// Home-anchored full-frame redraw: cursor to the screen's top-left, print
/// `frame` clearing each line to end-of-line, then clear from the frame's
/// end to the bottom of the screen (a shrunken frame leaves no residue).
/// No newline follows the last line: a frame exactly as tall as the pane
/// would otherwise scroll on that trailing newline and shift every click
/// row up by one. Returns the number of lines printed. Never emits
/// alt-screen sequences, never relies on the pane's reported width, and
/// never pushes lines into scrollback (the frame grows down from the top,
/// so it overwrites itself).
pub fn home_rewrite_frame(out: &mut impl Write, frame: &str) -> io::Result<usize> {
    write!(out, "\x1b[H")?;
    let mut printed = 0usize;
    for line in frame.lines() {
        if printed > 0 {
            writeln!(out)?;
        }
        write!(out, "{line}\x1b[K")?;
        printed += 1;
    }
    write!(out, "\x1b[J")?;
    Ok(printed)
}

/// Cursor-up line rewrite: move up `prev_lines`, re-print `frame` clearing
/// each line to end-of-line, blank any leftover lines. Returns the number of
/// printed lines (the new `prev_lines`). Never emits alt-screen sequences.
pub fn rewrite_frame(out: &mut impl Write, prev_lines: usize, frame: &str) -> io::Result<usize> {
    write!(out, "\x1b[{prev_lines}F")?;
    let mut printed = 0usize;
    for line in frame.lines() {
        writeln!(out, "{line}\x1b[K")?;
        printed += 1;
    }
    while printed < prev_lines {
        writeln!(out, "\x1b[K")?;
        printed += 1;
    }
    Ok(printed)
}

/// CLI entry for `status --project <ID_OR_NAME> [--refresh N] [--color …]`.
/// Resolves the project, then prints the frame once — or, with `--refresh`,
/// re-gathers and re-renders every N seconds via cursor-up rewrite. Ctrl-C
/// terminates the process with nothing to restore (no alt-screen).
pub fn run_status(
    registry: &Registry,
    project_ref: &str,
    refresh: Option<u64>,
    color: ColorMode,
) -> anyhow::Result<()> {
    run_status_with_sections(registry, project_ref, refresh, color, |_| Vec::new())
}

/// Terminal width for the refresh rule, or `None` when it can't be read.
/// A tiny `stty size` child call, made once per frame while refreshing.
///
/// The reported width is not always the pane's real rendering width: a pane
/// created through the server's split API settles at a different width than
/// the pty's last-reported winsize (live-probed: pty said 55, the pane
/// rendered 51), so the value is only a hint. Two guards:
/// - [`RULE_WIDTH_CAP`]: an upper bound that fits typical split panes, so a
///   stale-high winsize still yields a divider that fits;
/// - the redraw itself is home-anchored and never trusts line counts, so a
///   wrapped line can't stack frames (the bug class the cap alone can't fix).
///
/// When `stty` is missing or stdout is piped we return `None` and callers
/// fall back to DIVIDER_WIDTH (the piped-output look).
pub(crate) fn terminal_rule_width() -> Option<usize> {
    // A width handed down by whoever created the pane wins — set
    // REX_EXPLORER_COLUMNS when the caller already knows the pane's columns.
    // `stty` is the fallback because a pty's winsize can be stale right after
    // an API-driven split or resize (live-probed: pty said 80 in a
    // 39-column pane, which wrapped the rule); it is correct once the layout
    // settles (live: 47-column pane reported 47).
    if let Some(n) = std::env::var("REX_EXPLORER_COLUMNS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        && n > 1
    {
        return Some(n - 1);
    }
    if !io::stdout().is_terminal() {
        return None;
    }
    let out = std::process::Command::new("stty")
        .arg("size")
        // stty reports the size of its *stdin's* tty: inherit ours (the pane's
        // pty). The default for stdin is null, which made stty fail silently
        // and every pane fall back to DIVIDER_WIDTH — live-caught: dividers
        // wrapped at 56 in a 51-column pane although the pty knew better.
        .stdin(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let cols = text.split_whitespace().nth(1)?.parse::<usize>().ok()?;
    Some((cols.saturating_sub(1)).clamp(1, RULE_WIDTH_CAP))
}

/// [`run_status`] with a plugin-section collector. The collector is called
/// once per frame with the resolved project, so `--refresh` picks up new
/// contributions on each redraw. A collector that fails or returns nothing
/// simply omits the `EXTENSIONS` block — status output never depends on it.
pub fn run_status_with_sections(
    registry: &Registry,
    project_ref: &str,
    refresh: Option<u64>,
    color: ColorMode,
    mut sections: impl FnMut(&Project) -> Vec<SectionContribution>,
) -> anyhow::Result<()> {
    let project = crate::commands::resolve(registry, project_ref)?;
    let is_tty = io::stdout().is_terminal();
    let colorize = color.resolve(is_tty);
    let synchronized = synchronized_output(is_tty);
    let stdout = io::stdout();
    let mut out = stdout.lock();
    match refresh {
        None => {
            let model = build_model_with_sections(registry, &project, sections(&project))?;
            begin_synchronized(&mut out, synchronized)?;
            writeln!(out, "{}", render(&model, colorize))?;
            end_synchronized(&mut out, synchronized)?;
        }
        Some(secs) => {
            let secs = secs.max(1);
            let mut prev_lines = 0usize;
            loop {
                // Read the width every frame: a pane's size is not settled
                // when the process spawns (stty reported 55 while the probe
                // pane settled at 51), and the user can resize later.
                let rule_width = terminal_rule_width().unwrap_or(DIVIDER_WIDTH);
                let model = build_model_with_sections(registry, &project, sections(&project))?;
                let frame = render_with_width(&model, colorize, rule_width);
                begin_synchronized(&mut out, synchronized)?;
                match paint_plan(prev_lines, 0, rule_width) {
                    PaintPlan::Fresh => {
                        writeln!(out, "{frame}")?;
                        prev_lines = frame.lines().count();
                    }
                    PaintPlan::HomeRedraw => {
                        prev_lines = home_rewrite_frame(&mut out, &frame)?;
                    }
                }
                end_synchronized(&mut out, synchronized)?;
                std::thread::sleep(std::time::Duration::from_secs(secs));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rex_explorer_plugin_api::SectionLine;

    #[test]
    fn strips_c0_c1_and_escape_characters() {
        let raw = "a\x1b[31mb\x1b]0;title\x07\u{9b}2Jc\n\td\x7f";
        assert_eq!(sanitize_terminal_text(raw), "a[31mb]0;title2Jcd");
    }

    #[test]
    fn line_variant_expands_tabs_before_filtering() {
        assert_eq!(sanitize_terminal_line("a\tb\x1b[0m"), "a    b[0m");
    }

    #[test]
    fn render_strips_control_characters_from_external_text() {
        let model = StatusModel {
            name: "proj\x1b[31m".to_string(),
            path: "/tmp/\x1b]0;title\x07dir".to_string(),
            session_label: Some("sess\x1b[2J".to_string()),
            repositories: vec![RepoLine {
                name: "repo\x1b[1m".to_string(),
                branch: Some("ma\x1b[31min".to_string()),
                dirty: Some(1),
                ahead: None,
                behind: None,
                exists: true,
            }],
            sections: vec![SectionContribution {
                id: "ext".to_string(),
                title: "Ext\x1b]0;t\x07".to_string(),
                priority: 10,
                lines: vec![SectionLine {
                    label: "lab\x1b[2Jel".to_string(),
                    value: "val\x1b[31mue".to_string(),
                    status: None,
                }],
            }],
        };
        let plain = render(&model, false);
        for line in plain.lines() {
            assert!(
                !line.chars().any(|c| c.is_control()),
                "control character leaked: {line:?}"
            );
        }
        let colored = render(&model, true);
        assert!(!colored.contains("\x1b]0;"), "OSC leaked: {colored:?}");
        assert!(
            !colored.contains("\x1b[2J"),
            "clear-screen leaked: {colored:?}"
        );
        assert!(colored.contains("ma[31min"), "{colored:?}");
        assert!(colored.contains("val[31mue"), "{colored:?}");
    }

    #[test]
    fn visible_len_counts_terminal_cells_for_wide_text_and_glyphs() {
        assert_eq!(visible_len("abc"), 3);
        assert_eq!(visible_len("套餐升级"), 8);
        assert_eq!(visible_len("a\u{0301}"), 1);
        assert_eq!(visible_len("👨\u{200d}👩\u{200d}👧"), 2);
        assert_eq!(visible_len("\u{f120} shell"), 7);
        assert_eq!(visible_len("\x1b[1m套餐\x1b[0m"), 4);
        assert_eq!(visible_len("\u{10eeee}"), 1);
    }

    #[test]
    fn synchronized_output_detects_rex_and_honours_the_override() {
        assert!(synchronized_output_from(
            None,
            Some("rex"),
            Some("xterm-256color")
        ));
        assert!(synchronized_output_from(None, None, Some("xterm-rex")));
        assert!(!synchronized_output_from(
            None,
            Some("Apple_Terminal"),
            Some("xterm-256color")
        ));
        assert!(!synchronized_output_from(None, None, None));
        assert!(synchronized_output_from(Some("on"), None, None));
        assert!(!synchronized_output_from(
            Some("off"),
            Some("rex"),
            Some("xterm-rex")
        ));
        assert!(synchronized_output_from(Some(""), Some("rex"), None));
        assert!(!synchronized_output_from(Some("maybe"), None, None));
    }

    #[test]
    fn synchronized_writer_wraps_a_frame_only_when_enabled() {
        let mut wrapped = Vec::new();
        begin_synchronized(&mut wrapped, true).unwrap();
        wrapped.extend_from_slice(b"frame");
        end_synchronized(&mut wrapped, true).unwrap();
        assert_eq!(wrapped, b"\x1b[?2026hframe\x1b[?2026l");

        let mut plain = Vec::new();
        begin_synchronized(&mut plain, false).unwrap();
        plain.extend_from_slice(b"frame");
        end_synchronized(&mut plain, false).unwrap();
        assert_eq!(plain, b"frame");
    }
}
