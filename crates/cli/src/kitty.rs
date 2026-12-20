//! Kitty graphics support for the right-sidebar window logos.
//!
//! Rex's terminal speaks the Kitty graphics protocol, including Unicode
//! placeholders. The panel draws the native logo PNGs by uploading them as
//! virtual 2x1 placements and emitting two `U+10EEEE` placeholder cells per
//! window row. The same image ids are retransmitted when the pane geometry
//! changes or periodically, because terminals drop image state on pane
//! lifecycle events. Placeholders are ordinary text, so they scroll and clip
//! with the panel frame. Terminals without this support keep the old glyph
//! fallback.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::icons::WindowLogo;

/// Kitty's placeholder code point for virtual image placements.
pub const PLACEHOLDER: char = '\u{10EEEE}';

/// Frames between unconditional retransmissions. One tick is one painted
/// frame, so the wall-clock period scales with `--refresh` (6 ticks is
/// about 30 s when idle at the default 5 s refresh).
pub const PERIOD_TICKS: u32 = 6;

/// Whether the image payloads must be retransmitted before this frame:
/// immediately when the pane geometry changed, or after `PERIOD_TICKS`
/// frames since the last upload as a catch-all for losses the panel cannot
/// observe (pane re-attach, terminal screen reset).
pub fn should_reupload(size_changed: bool, ticks_since_upload: u32) -> bool {
    size_changed || ticks_since_upload >= PERIOD_TICKS
}

/// Row/column combining diacritics for the first two cells of the 2x1 logo
/// placement: (row 0, col 0) and (row 0, col 1).
const DIACRITIC_ROW_0: char = '\u{0305}';
const DIACRITIC_COL_0: char = '\u{0305}';
const DIACRITIC_COL_1: char = '\u{030D}';

/// Whether this process should draw logo images: an interactive, colored
/// terminal running Rex (or an explicit test override). `REX_EXPLORER_KITTY_LOGOS`
/// accepts `0/off/false` and `1/on/true`.
pub fn enabled(is_tty: bool, colorize: bool) -> bool {
    is_tty && colorize && supported()
}

/// Whether the terminal advertises Kitty graphics support. Rex sets
/// `TERM_PROGRAM=rex`; `xterm-rex` is also recognized. The env override lets
/// the renderer be switched off without changing configuration.
pub fn supported() -> bool {
    let override_value = std::env::var("REX_EXPLORER_KITTY_LOGOS").ok();
    let term_program = std::env::var("TERM_PROGRAM").ok();
    let term = std::env::var("TERM").ok();
    supported_from(
        override_value.as_deref(),
        term_program.as_deref(),
        term.as_deref(),
    )
}

/// Pure half of [`supported`]. Apple's Terminal is never assumed to speak
/// Kitty graphics (it does not, and a stray `rex` in a title or profile name
/// must not turn placeholders into garbage); an explicit override still
/// wins for tests and unusual setups.
pub(crate) fn supported_from(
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
    if term_program
        .map(|program| program.eq_ignore_ascii_case("Apple_Terminal"))
        .unwrap_or(false)
    {
        return false;
    }
    term_program
        .map(|program| program.eq_ignore_ascii_case("rex"))
        .unwrap_or(false)
        || term
            .map(|value| value.to_ascii_lowercase().contains("rex"))
            .unwrap_or(false)
}

fn apc(control: &str, payload: &str) -> String {
    format!("\x1b_G{control};{payload}\x1b\\")
}

/// Toolbar icons rendered as bright/dim white 128px PNGs for the Kitty
/// graphics path. Order matches `panel::TOOLBAR` (terminal, folder, git,
/// plus, menu, refresh); the second image in each pair is the dim variant.
const TOOLBAR_ICONS: [[&[u8]; 2]; 6] = [
    [
        include_bytes!("../assets/toolbar/terminal.png"),
        include_bytes!("../assets/toolbar/terminal-dim.png"),
    ],
    [
        include_bytes!("../assets/toolbar/folder.png"),
        include_bytes!("../assets/toolbar/folder-dim.png"),
    ],
    [
        include_bytes!("../assets/toolbar/git.png"),
        include_bytes!("../assets/toolbar/git-dim.png"),
    ],
    [
        include_bytes!("../assets/toolbar/plus.png"),
        include_bytes!("../assets/toolbar/plus-dim.png"),
    ],
    [
        include_bytes!("../assets/toolbar/menu.png"),
        include_bytes!("../assets/toolbar/menu-dim.png"),
    ],
    [
        include_bytes!("../assets/toolbar/refresh.png"),
        include_bytes!("../assets/toolbar/refresh-dim.png"),
    ],
];

/// First Kitty image id for toolbar icons; each icon uses two consecutive
/// ids (bright, dim). Kept clear of the `0x52_5000` window-logo range.
const TOOLBAR_ICON_ID_BASE: u32 = 0x52_7000;

/// Number of toolbar icon slots that [`toolbar_placeholder`] accepts.
pub const TOOLBAR_ICON_COUNT: usize = TOOLBAR_ICONS.len();

fn toolbar_icon_id(index: usize, bright: bool) -> u32 {
    TOOLBAR_ICON_ID_BASE + (index as u32) * 2 + u32::from(!bright)
}

fn upload_image(out: &mut String, id: u32, png: &[u8]) {
    let encoded = STANDARD.encode(png);
    let chunks: Vec<&[u8]> = encoded.as_bytes().chunks(4096).collect();
    for (index, chunk) in chunks.iter().enumerate() {
        let more = index + 1 < chunks.len();
        let control = if index == 0 {
            format!("a=t,f=100,t=d,q=2,i={id},m={}", if more { 1 } else { 0 })
        } else {
            format!("m={}", if more { 1 } else { 0 })
        };
        let chunk = std::str::from_utf8(chunk).expect("base64 is ascii");
        out.push_str(&apc(&control, chunk));
    }
    out.push_str(&apc(&format!("a=p,U=1,q=2,i={id},c=2,r=1"), ""));
}

/// Transmit every bundled logo PNG as a virtual 2x1 placement. The output
/// uses quiet mode (`q=2`) so terminals do not reply into the panel's input.
/// Callers retransmit the same image ids on the first frame, on geometry
/// changes, and every `PERIOD_TICKS` frames; placeholders then refer to the
/// image id in their foreground color.
pub fn upload_commands() -> String {
    let mut out = String::new();
    for logo in WindowLogo::ALL {
        let (Some(id), Some(png)) = (logo.kitty_id(), logo.png()) else {
            continue;
        };
        upload_image(&mut out, id, png);
    }
    for (index, pair) in TOOLBAR_ICONS.iter().enumerate() {
        for (variant, png) in pair.iter().enumerate() {
            let bright = variant == 0;
            upload_image(&mut out, toolbar_icon_id(index, bright), png);
        }
    }
    out
}

/// Two placeholder cells for a toolbar icon (2x1), with the requested
/// brightness variant encoded in the placeholder's foreground image id.
pub fn toolbar_placeholder(index: usize, bright: bool) -> String {
    placeholder(toolbar_icon_id(index, bright))
}

/// Two adjacent placeholder cells for a 2x1 virtual placement, with the
/// image id encoded as a 24-bit foreground color (`38;2;r;g;b`).
pub fn placeholder(id: u32) -> String {
    let r = (id >> 16) & 0xFF;
    let g = (id >> 8) & 0xFF;
    let b = id & 0xFF;
    format!(
        "\x1b[38;2;{r};{g};{b}m{PLACEHOLDER}{DIACRITIC_ROW_0}{DIACRITIC_COL_0}\
{PLACEHOLDER}{DIACRITIC_ROW_0}{DIACRITIC_COL_1}\x1b[39m"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uploads_every_logo_png_with_virtual_placement() {
        let commands = upload_commands();
        assert!(commands.starts_with("\x1b_G"));
        for logo in WindowLogo::ALL {
            let id = logo.kitty_id().expect("id");
            assert!(commands.contains(&format!("i={id}")));
            assert!(commands.contains(&format!("a=p,U=1,q=2,i={id},c=2,r=1")));
        }
        assert_eq!(
            commands.matches("a=p,U=1").count(),
            WindowLogo::ALL.len() + TOOLBAR_ICON_COUNT * 2
        );
        for index in 0..TOOLBAR_ICON_COUNT {
            for bright in [true, false] {
                let id = toolbar_icon_id(index, bright);
                assert!(id <= 0xFF_FF_FF);
                assert!(commands.contains(&format!("a=p,U=1,q=2,i={id},c=2,r=1")));
            }
        }
    }

    #[test]
    fn support_detection_recognizes_rex_and_refuses_apple_terminal() {
        assert!(supported_from(None, Some("rex"), Some("xterm-256color")));
        assert!(supported_from(None, None, Some("xterm-rex")));
        assert!(!supported_from(
            None,
            Some("Apple_Terminal"),
            Some("xterm-rex")
        ));
        assert!(!supported_from(
            None,
            Some("iTerm.app"),
            Some("xterm-256color")
        ));
        assert!(supported_from(Some("on"), Some("Apple_Terminal"), None));
        assert!(!supported_from(Some("off"), Some("rex"), Some("xterm-rex")));
        assert!(!supported_from(Some(""), None, None));
    }

    #[test]
    fn reupload_policy_respects_resize_and_period() {
        assert!(should_reupload(true, 0));
        assert!(should_reupload(true, PERIOD_TICKS - 1));
        assert!(!should_reupload(false, 0));
        assert!(!should_reupload(false, PERIOD_TICKS - 1));
        assert!(should_reupload(false, PERIOD_TICKS));
        assert!(should_reupload(false, PERIOD_TICKS + 1));
        assert!(should_reupload(false, u32::MAX));
    }

    #[test]
    fn placeholder_encodes_id_and_uses_two_cells() {
        let id = WindowLogo::ClaudeCode.kitty_id().unwrap();
        let text = placeholder(id);
        assert_eq!(text.matches(PLACEHOLDER).count(), 2);
        assert!(text.contains("38;2;82;80;1m"));
        assert!(text.contains(DIACRITIC_ROW_0));
        assert!(text.contains(DIACRITIC_COL_1));
    }
}
