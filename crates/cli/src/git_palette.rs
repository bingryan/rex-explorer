//! Shared color palette for the Git workspace pane and Tab3.
//!
//! Truecolor when the terminal advertises it (`COLORTERM=truecolor|24bit` or
//! Rex), otherwise the approved ANSI-16 mapping (design D5). `ColorDepth::None`
//! emits no SGR at all, matching `--color never` and piped runs. Every role
//! paints through [`Palette::paint`]; callers never inline SGR codes.

use crate::render::{sanitize_terminal_text, visible_len};

/// Truecolor lane cycle (index modulo 8). Color follows the lane, never the
/// author; author names hash into the same eight colors.
pub const LANE_RGB: [(u8, u8, u8); 8] = [
    (73, 156, 255),
    (235, 98, 159),
    (255, 171, 64),
    (68, 201, 140),
    (171, 125, 255),
    (64, 200, 220),
    (240, 110, 90),
    (200, 210, 80),
];

/// ANSI-16 lane cycle kept from the approved D5 look.
const LANE_ANSI: [&str; 10] = ["36", "35", "33", "32", "34", "31", "96", "95", "93", "92"];

/// Relative time / secondary metadata.
const META_RGB: (u8, u8, u8) = (128, 136, 150);
/// Short SHA.
const SHA_RGB: (u8, u8, u8) = (120, 170, 255);
/// Selected-row bar.
const SELECTED_BAR_RGB: (u8, u8, u8) = (180, 140, 255);
/// Primary action links (kept cyan).
const ACCENT_RGB: (u8, u8, u8) = (64, 200, 220);
/// Local / HEAD branch.
const BRANCH_RGB: (u8, u8, u8) = (68, 201, 140);
/// Remote branch (and Tab3 upstream counts).
const REMOTE_RGB: (u8, u8, u8) = (171, 125, 255);
/// Tag chip.
const TAG_RGB: (u8, u8, u8) = (255, 196, 64);
/// `+n` additions.
const PLUS_RGB: (u8, u8, u8) = (98, 209, 128);
/// `−n` deletions / errors.
const MINUS_RGB: (u8, u8, u8) = (240, 98, 98);
/// Added change kind.
const ADD_RGB: (u8, u8, u8) = (98, 209, 128);
/// Modified change kind / waiting notices.
const MOD_RGB: (u8, u8, u8) = (232, 182, 80);
/// Renamed / copied change kind.
const REN_RGB: (u8, u8, u8) = (110, 170, 255);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorDepth {
    None,
    Ansi16,
    TrueColor,
}

impl ColorDepth {
    /// Resolve from an already-resolved color toggle (`--color` / tty) plus
    /// the process environment. Pure half is [`ColorDepth::detect_from`].
    pub fn detect(color_enabled: bool) -> Self {
        let colorterm = std::env::var("COLORTERM").ok();
        let term_program = std::env::var("TERM_PROGRAM").ok();
        let term = std::env::var("TERM").ok();
        Self::detect_from(
            color_enabled,
            colorterm.as_deref(),
            term_program.as_deref(),
            term.as_deref(),
        )
    }

    /// Truecolor when the terminal advertises it: `COLORTERM` is
    /// `truecolor`/`24bit`, or it is Rex (`TERM_PROGRAM=rex` / `TERM` mentions
    /// rex), matching how the renderer detects Rex for synchronized output.
    /// Otherwise fall back to ANSI-16.
    pub fn detect_from(
        color_enabled: bool,
        colorterm: Option<&str>,
        term_program: Option<&str>,
        term: Option<&str>,
    ) -> Self {
        if !color_enabled {
            return ColorDepth::None;
        }
        let colorterm = colorterm.unwrap_or("").trim().to_ascii_lowercase();
        let rex = term_program
            .map(|program| program.eq_ignore_ascii_case("rex"))
            .unwrap_or(false)
            || term
                .map(|value| value.to_ascii_lowercase().contains("rex"))
                .unwrap_or(false);
        if colorterm == "truecolor" || colorterm == "24bit" || rex {
            ColorDepth::TrueColor
        } else {
            ColorDepth::Ansi16
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    Success,
    Error,
    Waiting,
}

/// One semantic paint role. `Default` leaves the terminal foreground.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style<'a> {
    Default,
    Bold,
    Dim,
    Meta,
    Accent,
    SelectedBar,
    Lane(u16),
    Branch { head: bool },
    Remote,
    Upstream,
    Tag,
    Author(&'a str),
    Sha,
    Change(char),
    Plus,
    Minus,
    Notice(NoticeKind),
}

/// Stable FNV-1a hash of the UTF-8 author name mapped onto the 8 lane colors.
pub fn author_lane_index(name: &str) -> usize {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in name.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (hash % LANE_RGB.len() as u64) as usize
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    depth: ColorDepth,
    theme: crate::appearance::Theme,
}

impl Palette {
    pub const fn new(depth: ColorDepth) -> Self {
        Self {
            depth,
            theme: crate::appearance::Theme::DARK,
        }
    }

    pub const fn with_theme(mut self, theme: crate::appearance::Theme) -> Self {
        self.theme = theme;
        self
    }

    pub const fn theme(self) -> crate::appearance::Theme {
        self.theme
    }

    /// Legacy mapping for callers that only carry a `bool`: `true` keeps the
    /// ANSI-16 look, `false` emits no SGR.
    pub const fn from_enabled(color: bool) -> Self {
        Self {
            depth: if color {
                ColorDepth::Ansi16
            } else {
                ColorDepth::None
            },
            theme: crate::appearance::Theme::DARK,
        }
    }

    /// Production palette: detect truecolor from the environment.
    pub fn detect(color: bool) -> Self {
        Self {
            depth: ColorDepth::detect(color),
            theme: crate::appearance::Theme::DARK,
        }
    }

    pub const fn depth(self) -> ColorDepth {
        self.depth
    }

    fn truecolor(self, rgb: (u8, u8, u8), bold: bool, text: bool) -> String {
        let rgb = if text {
            self.theme.text_rgb(rgb)
        } else {
            self.theme.icon_rgb(rgb)
        };
        let (r, g, b) = rgb;
        if bold {
            format!("1;38;2;{r};{g};{b}")
        } else {
            format!("38;2;{r};{g};{b}")
        }
    }

    fn sgr_code(self, style: Style<'_>) -> Option<String> {
        match style {
            Style::Default => None,
            Style::Bold => Some("1".to_string()),
            Style::Dim => Some("2".to_string()),
            Style::Meta => Some(match self.depth {
                ColorDepth::TrueColor => self.truecolor(META_RGB, false, true),
                _ => "2".to_string(),
            }),
            Style::Accent => Some(match self.depth {
                ColorDepth::TrueColor => self.truecolor(ACCENT_RGB, false, true),
                _ => "36".to_string(),
            }),
            Style::SelectedBar => Some(match self.depth {
                ColorDepth::TrueColor => self.truecolor(SELECTED_BAR_RGB, false, false),
                _ => "35".to_string(),
            }),
            Style::Lane(lane) => Some(match self.depth {
                ColorDepth::TrueColor => {
                    let index = lane as usize % LANE_RGB.len();
                    self.truecolor(LANE_RGB[index], false, false)
                }
                _ => LANE_ANSI[lane as usize % LANE_ANSI.len()].to_string(),
            }),
            Style::Branch { head } => Some(match self.depth {
                ColorDepth::TrueColor => self.truecolor(BRANCH_RGB, head, true),
                _ if head => "1;36".to_string(),
                _ => "36".to_string(),
            }),
            Style::Remote => Some(match self.depth {
                ColorDepth::TrueColor => self.truecolor(REMOTE_RGB, false, true),
                _ => "2".to_string(),
            }),
            Style::Upstream => Some(match self.depth {
                ColorDepth::TrueColor => self.truecolor(REMOTE_RGB, false, true),
                _ => "35".to_string(),
            }),
            Style::Tag => Some(match self.depth {
                ColorDepth::TrueColor => self.truecolor(TAG_RGB, false, true),
                _ => "33".to_string(),
            }),
            Style::Author(name) => Some(match self.depth {
                ColorDepth::TrueColor => {
                    let index = author_lane_index(name);
                    self.truecolor(LANE_RGB[index], false, true)
                }
                _ => "2".to_string(),
            }),
            Style::Sha => Some(match self.depth {
                ColorDepth::TrueColor => self.truecolor(SHA_RGB, false, true),
                _ => "2".to_string(),
            }),
            Style::Change(kind) => {
                let (rgb, ansi) = match kind {
                    'A' => (ADD_RGB, "32"),
                    'M' => (MOD_RGB, "33"),
                    'D' => (MINUS_RGB, "31"),
                    'R' | 'C' => (REN_RGB, "36"),
                    'U' => (MINUS_RGB, "31"),
                    'T' => (MOD_RGB, "33"),
                    '?' => (META_RGB, "37"),
                    _ => (META_RGB, "2"),
                };
                Some(match self.depth {
                    ColorDepth::TrueColor => self.truecolor(rgb, true, true),
                    _ => format!("1;{ansi}"),
                })
            }
            Style::Plus => Some(match self.depth {
                ColorDepth::TrueColor => self.truecolor(PLUS_RGB, false, true),
                _ => "32".to_string(),
            }),
            Style::Minus => Some(match self.depth {
                ColorDepth::TrueColor => self.truecolor(MINUS_RGB, false, true),
                _ => "31".to_string(),
            }),
            Style::Notice(kind) => Some(match self.depth {
                ColorDepth::TrueColor => match kind {
                    NoticeKind::Success => self.truecolor(ADD_RGB, false, true),
                    NoticeKind::Error => self.truecolor(MINUS_RGB, false, true),
                    NoticeKind::Waiting => self.truecolor(MOD_RGB, false, true),
                },
                ColorDepth::Ansi16 => match kind {
                    NoticeKind::Success => "32".to_string(),
                    NoticeKind::Error => "31".to_string(),
                    NoticeKind::Waiting => "33".to_string(),
                },
                ColorDepth::None => return None,
            }),
        }
    }

    /// Paint one semantic role. Text is sanitized before any SGR wrapper so
    /// dynamic values cannot smuggle escape sequences into the frame.
    pub fn paint(self, style: Style<'_>, text: &str) -> String {
        let text = sanitize_terminal_text(text);
        if self.depth == ColorDepth::None {
            return text;
        }
        let Some(code) = self.sgr_code(style) else {
            return text;
        };
        format!("\x1b[{code}m{text}\x1b[0m")
    }

    fn icon_code(
        self,
        icon_rgb: (u8, u8, u8),
        bold: bool,
        dim: bool,
        is_text: bool,
    ) -> Option<String> {
        match self.depth {
            ColorDepth::None => None,
            ColorDepth::TrueColor => Some(match (bold, dim) {
                (true, _) => self.truecolor(icon_rgb, true, is_text),
                (_, true) => format!("2;{}", self.truecolor(icon_rgb, false, is_text)),
                _ => self.truecolor(icon_rgb, false, is_text),
            }),
            ColorDepth::Ansi16 => Some(match (bold, dim) {
                (true, _) => "1;36".to_string(),
                (_, true) => "2;36".to_string(),
                _ => "36".to_string(),
            }),
        }
    }

    fn paint_icon(
        self,
        icon_rgb: (u8, u8, u8),
        bold: bool,
        dim: bool,
        is_text: bool,
        text: &str,
    ) -> String {
        let text = sanitize_terminal_text(text);
        let Some(code) = self.icon_code(icon_rgb, bold, dim, is_text) else {
            return text;
        };
        format!("\x1b[{code}m{text}\x1b[0m")
    }

    /// Paint a brand mark in its icon colour, adapted for the theme. For
    /// brand marks only; semantic roles keep using [`Style`].
    pub fn icon(self, icon_rgb: (u8, u8, u8), text: &str) -> String {
        self.paint_icon(icon_rgb, false, false, false, text)
    }

    /// Agent-name brand colour with bold emphasis (live session). Text uses
    /// the stricter text contrast floor, not the icon floor.
    pub fn icon_bold(self, icon_rgb: (u8, u8, u8), text: &str) -> String {
        self.paint_icon(icon_rgb, true, false, true, text)
    }

    /// Agent-name brand colour with dim emphasis (closed session). Text uses
    /// the stricter text contrast floor, not the icon floor.
    pub fn icon_dim(self, icon_rgb: (u8, u8, u8), text: &str) -> String {
        self.paint_icon(icon_rgb, false, true, true, text)
    }

    pub fn bold(self, text: &str) -> String {
        self.paint(Style::Bold, text)
    }

    pub fn dim(self, text: &str) -> String {
        self.paint(Style::Dim, text)
    }

    pub fn meta(self, text: &str) -> String {
        self.paint(Style::Meta, text)
    }

    pub fn accent(self, text: &str) -> String {
        self.paint(Style::Accent, text)
    }

    pub fn selected_bar(self, text: &str) -> String {
        self.paint(Style::SelectedBar, text)
    }

    pub fn lane(self, lane: u16, text: &str) -> String {
        self.paint(Style::Lane(lane), text)
    }

    pub fn branch(self, head: bool, text: &str) -> String {
        self.paint(Style::Branch { head }, text)
    }

    pub fn remote(self, text: &str) -> String {
        self.paint(Style::Remote, text)
    }

    pub fn upstream(self, text: &str) -> String {
        self.paint(Style::Upstream, text)
    }

    pub fn tag(self, text: &str) -> String {
        self.paint(Style::Tag, text)
    }

    pub fn author(self, name: &str, text: &str) -> String {
        self.paint(Style::Author(name), text)
    }

    pub fn sha(self, text: &str) -> String {
        self.paint(Style::Sha, text)
    }

    pub fn change(self, kind: char, text: &str) -> String {
        self.paint(Style::Change(kind), text)
    }

    pub fn plus(self, text: &str) -> String {
        self.paint(Style::Plus, text)
    }

    pub fn minus(self, text: &str) -> String {
        self.paint(Style::Minus, text)
    }

    pub fn notice(self, kind: NoticeKind, text: &str) -> String {
        self.paint(Style::Notice(kind), text)
    }

    /// Paint a warning (conflict markers, degraded states) in the palette's
    /// light/dark-aware warn colour.
    pub fn warn(self, text: &str) -> String {
        self.paint(Style::Notice(NoticeKind::Waiting), text)
    }

    /// Paint a sequence of plain segments with no width limit.
    pub fn segments(self, parts: &[(&str, Style<'_>)]) -> String {
        let mut out = String::new();
        for (text, style) in parts {
            out.push_str(&self.paint(*style, text));
        }
        out
    }

    /// Paint a sequence of plain segments, fitting the visible row to `width`
    /// cells and ending with `…` when it would overflow (same rule as the
    /// panel's `cut_to`). The plain concatenation is sanitized per segment.
    pub fn segments_fitted(self, width: usize, parts: &[(&str, Style<'_>)]) -> String {
        if width == 0 {
            return String::new();
        }
        let sanitized: Vec<(String, Style<'_>)> = parts
            .iter()
            .map(|(text, style)| (sanitize_terminal_text(text), *style))
            .collect();
        let plain_len: usize = sanitized.iter().map(|(text, _)| visible_len(text)).sum();
        if plain_len <= width {
            let mut out = String::new();
            for (text, style) in &sanitized {
                out.push_str(&self.paint(*style, text));
            }
            return out;
        }
        let room = width.saturating_sub(1);
        let mut out = String::new();
        let mut used = 0usize;
        for (text, style) in &sanitized {
            let mut chunk = String::new();
            let mut overflowed = false;
            for ch in text.chars() {
                let cells = visible_len(&ch.to_string());
                if used + cells > room {
                    overflowed = true;
                    break;
                }
                chunk.push(ch);
                used += cells;
            }
            if !chunk.is_empty() {
                out.push_str(&self.paint(*style, &chunk));
            }
            if overflowed || used >= room {
                break;
            }
        }
        out.push('…');
        out
    }
}

/// Palette RGB tables for exhaustive adaptation tests.
#[cfg(test)]
pub(crate) fn all_lane_rgbs() -> Vec<(u8, u8, u8)> {
    LANE_RGB.to_vec()
}

#[cfg(test)]
pub(crate) fn all_decoration_rgbs() -> Vec<(u8, u8, u8)> {
    vec![SELECTED_BAR_RGB]
}

#[cfg(test)]
pub(crate) fn all_text_rgbs() -> Vec<(u8, u8, u8)> {
    vec![
        META_RGB, SHA_RGB, ACCENT_RGB, BRANCH_RGB, REMOTE_RGB, TAG_RGB, PLUS_RGB, MINUS_RGB,
        ADD_RGB, MOD_RGB, REN_RGB,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(code: &str) -> String {
        format!("\x1b[{code}m")
    }

    #[test]
    fn truecolor_roles_match_the_approved_table() {
        let p = Palette::new(ColorDepth::TrueColor);
        assert_eq!(
            p.lane(0, "x"),
            format!("{}x\x1b[0m", rgb("38;2;73;156;255"))
        );
        assert_eq!(
            p.lane(1, "x"),
            format!("{}x\x1b[0m", rgb("38;2;235;98;159"))
        );
        assert_eq!(
            p.lane(7, "x"),
            format!("{}x\x1b[0m", rgb("38;2;200;210;80"))
        );
        assert_eq!(
            p.lane(8, "x"),
            format!("{}x\x1b[0m", rgb("38;2;73;156;255")),
            "lane cycle wraps every 8"
        );
        assert_eq!(
            p.branch(false, "main"),
            format!("{}main\x1b[0m", rgb("38;2;68;201;140"))
        );
        assert_eq!(
            p.branch(true, "main"),
            format!("{}main\x1b[0m", rgb("1;38;2;68;201;140"))
        );
        assert_eq!(
            p.remote("origin/main"),
            format!("{}origin/main\x1b[0m", rgb("38;2;171;125;255"))
        );
        assert_eq!(p.tag("v1"), format!("{}v1\x1b[0m", rgb("38;2;255;196;64")));
        assert_eq!(
            p.sha("abc1234"),
            format!("{}abc1234\x1b[0m", rgb("38;2;120;170;255"))
        );
        assert_eq!(
            p.meta("2h"),
            format!("{}2h\x1b[0m", rgb("38;2;128;136;150"))
        );
        assert_eq!(
            p.selected_bar("▎"),
            format!("{}▎\x1b[0m", rgb("38;2;180;140;255"))
        );
        assert_eq!(p.plus("+3"), format!("{}+3\x1b[0m", rgb("38;2;98;209;128")));
        assert_eq!(p.minus("−2"), format!("{}−2\x1b[0m", rgb("38;2;240;98;98")));
        assert_eq!(
            p.change('A', "A"),
            format!("{}A\x1b[0m", rgb("1;38;2;98;209;128"))
        );
        assert_eq!(
            p.change('M', "M"),
            format!("{}M\x1b[0m", rgb("1;38;2;232;182;80"))
        );
        assert_eq!(
            p.change('D', "D"),
            format!("{}D\x1b[0m", rgb("1;38;2;240;98;98"))
        );
        assert_eq!(
            p.change('R', "R"),
            format!("{}R\x1b[0m", rgb("1;38;2;110;170;255"))
        );
        assert_eq!(
            p.change('C', "C"),
            format!("{}C\x1b[0m", rgb("1;38;2;110;170;255"))
        );
        assert_eq!(
            p.change('U', "U"),
            format!("{}U\x1b[0m", rgb("1;38;2;240;98;98"))
        );
        assert_eq!(
            p.notice(NoticeKind::Success, "ok"),
            format!("{}ok\x1b[0m", rgb("38;2;98;209;128"))
        );
        assert_eq!(
            p.notice(NoticeKind::Error, "bad"),
            format!("{}bad\x1b[0m", rgb("38;2;240;98;98"))
        );
        assert_eq!(
            p.notice(NoticeKind::Waiting, "wait"),
            format!("{}wait\x1b[0m", rgb("38;2;232;182;80"))
        );
    }

    #[test]
    fn ansi16_roles_match_the_previous_mapping() {
        let p = Palette::new(ColorDepth::Ansi16);
        assert_eq!(p.lane(0, "x"), "\x1b[36mx\x1b[0m");
        assert_eq!(p.lane(5, "x"), "\x1b[31mx\x1b[0m");
        assert_eq!(p.lane(10, "x"), "\x1b[36mx\x1b[0m");
        assert_eq!(p.branch(false, "main"), "\x1b[36mmain\x1b[0m");
        assert_eq!(p.branch(true, "main"), "\x1b[1;36mmain\x1b[0m");
        assert_eq!(p.remote("origin/main"), "\x1b[2morigin/main\x1b[0m");
        assert_eq!(p.tag("v1"), "\x1b[33mv1\x1b[0m");
        assert_eq!(p.sha("abc"), "\x1b[2mabc\x1b[0m");
        assert_eq!(p.meta("2h"), "\x1b[2m2h\x1b[0m");
        assert_eq!(p.author("Ada", "Ada"), "\x1b[2mAda\x1b[0m");
        assert_eq!(p.selected_bar("▎"), "\x1b[35m▎\x1b[0m");
        assert_eq!(p.change('A', "A"), "\x1b[1;32mA\x1b[0m");
        assert_eq!(p.change('M', "M"), "\x1b[1;33mM\x1b[0m");
        assert_eq!(p.change('D', "D"), "\x1b[1;31mD\x1b[0m");
        assert_eq!(p.change('R', "R"), "\x1b[1;36mR\x1b[0m");
        assert_eq!(p.change('U', "U"), "\x1b[1;31mU\x1b[0m");
        assert_eq!(p.plus("+1"), "\x1b[32m+1\x1b[0m");
        assert_eq!(p.minus("−1"), "\x1b[31m−1\x1b[0m");
        assert_eq!(p.notice(NoticeKind::Success, "ok"), "\x1b[32mok\x1b[0m");
        assert_eq!(p.notice(NoticeKind::Error, "bad"), "\x1b[31mbad\x1b[0m");
        assert_eq!(p.notice(NoticeKind::Waiting, "wait"), "\x1b[33mwait\x1b[0m");
    }

    #[test]
    fn none_emits_no_sgr_for_any_role() {
        let p = Palette::new(ColorDepth::None);
        for text in [
            p.bold("a"),
            p.dim("a"),
            p.meta("a"),
            p.accent("a"),
            p.selected_bar("a"),
            p.lane(3, "a"),
            p.branch(true, "a"),
            p.remote("a"),
            p.upstream("a"),
            p.tag("a"),
            p.author("Ada", "a"),
            p.sha("a"),
            p.change('A', "a"),
            p.plus("a"),
            p.minus("a"),
            p.notice(NoticeKind::Error, "a"),
        ] {
            assert_eq!(text, "a");
            assert!(!text.contains('\x1b'));
        }
    }

    #[test]
    fn author_hash_is_stable_and_maps_to_a_lane_color() {
        let p = Palette::new(ColorDepth::TrueColor);
        let ada = author_lane_index("Grace Hopper");
        assert_eq!(ada, author_lane_index("Grace Hopper"));
        assert!(ada < LANE_RGB.len());
        let painted = p.author("Grace Hopper", "Ada");
        let (r, g, b) = LANE_RGB[ada];
        assert_eq!(painted, format!("\x1b[38;2;{r};{g};{b}mAda\x1b[0m"));
        // Same author paints identically regardless of the displayed text.
        assert_eq!(
            p.author("Grace Hopper", "A."),
            format!("\x1b[38;2;{r};{g};{b}mA.\x1b[0m")
        );
    }

    #[test]
    fn depth_detection_recognizes_colorterm_rex_and_none() {
        assert_eq!(
            ColorDepth::detect_from(false, Some("truecolor"), Some("rex"), Some("xterm")),
            ColorDepth::None
        );
        assert_eq!(
            ColorDepth::detect_from(true, Some("truecolor"), None, None),
            ColorDepth::TrueColor
        );
        assert_eq!(
            ColorDepth::detect_from(true, Some("24BIT"), None, None),
            ColorDepth::TrueColor
        );
        assert_eq!(
            ColorDepth::detect_from(true, None, Some("rex"), None),
            ColorDepth::TrueColor
        );
        assert_eq!(
            ColorDepth::detect_from(true, None, None, Some("xterm-rex")),
            ColorDepth::TrueColor
        );
        assert_eq!(
            ColorDepth::detect_from(true, None, Some("Apple_Terminal"), Some("xterm-256color")),
            ColorDepth::Ansi16
        );
    }

    #[test]
    fn fitted_segments_stop_after_a_wide_char_overflow() {
        let p = Palette::new(ColorDepth::None);
        let cjk = p.segments_fitted(6, &[("ab漢字", Style::Default), ("cd", Style::Meta)]);
        assert_eq!(cjk, "ab漢…", "must not pull c after 字 overflowed");
        assert!(crate::render::visible_len(&cjk) <= 6);

        let emoji = p.segments_fitted(6, &[("ab😀😀", Style::Default), ("cd", Style::Meta)]);
        assert_eq!(emoji, "ab😀…", "must not pull c after the emoji overflowed");
        assert!(crate::render::visible_len(&emoji) <= 6);
    }

    #[test]
    fn fitted_segments_keep_visible_width_and_append_ellipsis() {
        let p = Palette::new(ColorDepth::TrueColor);
        let painted = p.segments_fitted(8, &[("hello", Style::Default), (" world", Style::Meta)]);
        assert_eq!(
            crate::render::visible_len(&painted),
            8,
            "fitted row stays at width: {painted:?}"
        );
        assert!(painted.ends_with('…'), "{painted:?}");
        assert!(painted.contains("hello"), "{painted:?}");
    }
}
