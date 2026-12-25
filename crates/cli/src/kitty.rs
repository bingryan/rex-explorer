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

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::appearance::{self, ICON_CONTRAST, Rgb, Theme};
use crate::icons::WindowLogo;

/// Kitty's placeholder code point for virtual image placements.
pub const PLACEHOLDER: char = '\u{10EEEE}';

/// Frames between unconditional retransmissions. One tick is one painted
/// frame, so the wall-clock period scales with `--refresh` (6 ticks is
/// about 30 s when idle at the default 5 s refresh).
pub const PERIOD_TICKS: u32 = 6;

/// Whether the image payloads must be retransmitted before this frame:
/// immediately when the pane geometry or appearance changed, or after
/// `PERIOD_TICKS` frames since the last upload as a catch-all for losses the
/// panel cannot observe (pane re-attach, terminal screen reset).
pub fn should_reupload(size_changed: bool, theme_changed: bool, ticks_since_upload: u32) -> bool {
    size_changed || theme_changed || ticks_since_upload >= PERIOD_TICKS
}

/// Tracks what the last image upload was for (pane size and theme) plus the
/// painted frames since then, so the render loop retransmits exactly once on
/// each size or theme change.
#[derive(Debug, Clone)]
pub struct UploadState {
    size: Option<(usize, usize)>,
    theme: Option<Theme>,
    ticks: u32,
}

impl Default for UploadState {
    fn default() -> Self {
        Self {
            size: None,
            theme: None,
            ticks: PERIOD_TICKS,
        }
    }
}

impl UploadState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Account for one painted frame and report whether its images must be
    /// retransmitted before drawing it.
    pub fn should_upload(&mut self, size: Option<(usize, usize)>, theme: Theme) -> bool {
        let size_changed = size != self.size;
        let theme_changed = self.theme != Some(theme);
        if should_reupload(size_changed, theme_changed, self.ticks) {
            self.size = size;
            self.theme = Some(theme);
            self.ticks = 0;
            true
        } else {
            self.ticks = self.ticks.saturating_add(1);
            false
        }
    }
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

/// Dark-tuned tint for bright icons and logos on a light background.
const LIGHT_BRIGHT_TINT: Rgb = (0x1F, 0x23, 0x28);
/// Dark-tuned tint for dim toolbar variants on a light background.
const LIGHT_DIM_TINT: Rgb = (0x6E, 0x77, 0x81);
/// Dim variants may sit below the icon floor but still need to read.
pub(crate) const DIM_CONTRAST: f64 = 2.0;

/// The tint that replaces every pixel's RGB on a light background. Bright
/// images keep [`ICON_CONTRAST`]; dim variants use [`DIM_CONTRAST`].
pub(crate) fn light_tint(bright: bool, theme: Theme) -> Rgb {
    let (tint, minimum) = if bright {
        (LIGHT_BRIGHT_TINT, ICON_CONTRAST)
    } else {
        (LIGHT_DIM_TINT, DIM_CONTRAST)
    };
    appearance::adapt_with_contrast(tint, theme.appearance(), theme.background(), minimum)
}

/// Decode one of the bundled 128px RGBA PNGs to straight RGBA bytes.
pub(crate) fn decode_rgba(png: &[u8]) -> (u32, u32, Vec<u8>) {
    let decoder = png::Decoder::new(std::io::Cursor::new(png));
    let mut reader = decoder.read_info().expect("bundled PNG header");
    let mut buffer = vec![
        0;
        reader
            .output_buffer_size()
            .expect("bundled PNG buffer size")
    ];
    let info = reader.next_frame(&mut buffer).expect("bundled PNG frame");
    assert_eq!(info.color_type, png::ColorType::Rgba, "bundled PNG is RGBA");
    assert_eq!(info.bit_depth, png::BitDepth::Eight, "bundled PNG is 8-bit");
    buffer.truncate(info.buffer_size());
    (info.width, info.height, buffer)
}

fn encode_rgba(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::High);
        encoder.set_filter(png::Filter::Adaptive);
        let mut writer = encoder.write_header().expect("PNG header");
        writer.write_image_data(pixels).expect("PNG data");
    }
    out
}

/// Replace every pixel's RGB with `tint`, leaving each alpha byte untouched.
pub(crate) fn recolour_png(png: &[u8], tint: Rgb) -> Vec<u8> {
    let (width, height, mut pixels) = decode_rgba(png);
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel[0] = tint.0;
        pixel[1] = tint.1;
        pixel[2] = tint.2;
    }
    encode_rgba(width, height, &pixels)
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

fn upload_asset(out: &mut String, id: u32, png: &'static [u8], bright: bool, theme: Theme) {
    if theme.is_light() {
        let tint = light_tint(bright, theme);
        upload_image(out, id, &recolour_png(png, tint));
    } else {
        upload_image(out, id, png);
    }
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

type UploadCacheKey = Option<Rgb>;

fn upload_cache() -> &'static Mutex<HashMap<UploadCacheKey, Arc<str>>> {
    static CACHE: OnceLock<Mutex<HashMap<UploadCacheKey, Arc<str>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Transmit every bundled logo PNG as a virtual 2x1 placement. The output
/// uses quiet mode (`q=2`) so terminals do not reply into the panel's input.
/// Dark uploads the original white PNG bytes; Light uploads recoloured copies
/// with dark tints adapted against the theme background. Payloads are cached
/// per theme/background; image ids never change. Callers retransmit the same
/// ids on the first frame, on geometry or theme changes, and every
/// `PERIOD_TICKS` frames; placeholders then refer to the image id in their
/// foreground color.
pub fn upload_commands(theme: Theme) -> Arc<str> {
    let key = theme.is_light().then(|| theme.background());
    if let Ok(cache) = upload_cache().lock()
        && let Some(commands) = cache.get(&key)
    {
        return commands.clone();
    }
    let commands: Arc<str> = Arc::from(build_upload_commands(theme));
    if let Ok(mut cache) = upload_cache().lock() {
        cache.insert(key, commands.clone());
    }
    commands
}

fn build_upload_commands(theme: Theme) -> String {
    let mut out = String::new();
    for logo in WindowLogo::ALL {
        let (Some(id), Some(png)) = (logo.kitty_id(), logo.png()) else {
            continue;
        };
        upload_asset(&mut out, id, png, true, theme);
    }
    for (index, pair) in TOOLBAR_ICONS.iter().enumerate() {
        for (variant, png) in pair.iter().enumerate() {
            let bright = variant == 0;
            upload_asset(&mut out, toolbar_icon_id(index, bright), png, bright, theme);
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
    use crate::appearance::{Theme, contrast_ratio};

    fn all_assets() -> Vec<(bool, &'static [u8])> {
        let mut assets: Vec<(bool, &'static [u8])> = WindowLogo::ALL
            .iter()
            .filter_map(|logo| logo.png().map(|png| (true, png)))
            .collect();
        for pair in TOOLBAR_ICONS {
            assets.push((true, pair[0]));
            assets.push((false, pair[1]));
        }
        assets
    }

    fn reference_upload() -> String {
        let mut out = String::new();
        for logo in WindowLogo::ALL {
            let (Some(id), Some(png)) = (logo.kitty_id(), logo.png()) else {
                continue;
            };
            upload_image(&mut out, id, png);
        }
        for (index, pair) in TOOLBAR_ICONS.iter().enumerate() {
            for (variant, png) in pair.iter().enumerate() {
                upload_image(&mut out, toolbar_icon_id(index, variant == 0), png);
            }
        }
        out
    }

    fn reference_light_upload(theme: Theme) -> String {
        let mut out = String::new();
        for logo in WindowLogo::ALL {
            let (Some(id), Some(png)) = (logo.kitty_id(), logo.png()) else {
                continue;
            };
            let recoloured = recolour_png(png, light_tint(true, theme));
            upload_image(&mut out, id, &recoloured);
        }
        for (index, pair) in TOOLBAR_ICONS.iter().enumerate() {
            for (variant, png) in pair.iter().enumerate() {
                let bright = variant == 0;
                let recoloured = recolour_png(png, light_tint(bright, theme));
                upload_image(&mut out, toolbar_icon_id(index, bright), &recoloured);
            }
        }
        out
    }

    #[test]
    fn uploads_every_logo_png_with_virtual_placement() {
        let commands = upload_commands(Theme::DARK);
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
    fn reupload_policy_respects_resize_theme_and_period() {
        assert!(should_reupload(true, false, 0));
        assert!(should_reupload(true, false, PERIOD_TICKS - 1));
        assert!(should_reupload(false, true, 0));
        assert!(!should_reupload(false, false, 0));
        assert!(!should_reupload(false, false, PERIOD_TICKS - 1));
        assert!(should_reupload(false, false, PERIOD_TICKS));
        assert!(should_reupload(false, false, PERIOD_TICKS + 1));
        assert!(should_reupload(false, false, u32::MAX));
    }

    #[test]
    fn dark_upload_is_byte_identical_to_the_bundled_pngs() {
        assert_eq!(&*upload_commands(Theme::DARK), reference_upload());
    }

    #[test]
    fn recolour_preserves_alpha_and_uses_adapted_tint_for_every_asset() {
        let assets = all_assets();
        assert_eq!(assets.len(), WindowLogo::ALL.len() + TOOLBAR_ICON_COUNT * 2);
        let backgrounds = [(255, 255, 255), (240, 240, 240), (214, 226, 240)];
        for (bright, png) in assets {
            let (width, height, original) = decode_rgba(png);
            for background in backgrounds {
                let theme = Theme::from_background(background);
                assert!(theme.is_light());
                let tint = light_tint(bright, theme);
                let minimum = if bright { ICON_CONTRAST } else { DIM_CONTRAST };
                assert!(
                    contrast_ratio(tint, background) >= minimum,
                    "tint {tint:?} vs {background:?} below {minimum}"
                );
                let recoloured = recolour_png(png, tint);
                let (out_width, out_height, pixels) = decode_rgba(&recoloured);
                assert_eq!((out_width, out_height), (width, height));
                assert_eq!(pixels.len(), original.len());
                for (before, after) in original
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(pixels.as_chunks::<4>().0.iter())
                {
                    assert_eq!(before[3], after[3], "alpha must be byte-identical");
                    if after[3] != 0 {
                        assert_eq!((after[0], after[1], after[2]), tint);
                    }
                }
            }
        }
    }

    #[test]
    fn light_upload_does_not_keep_white_payloads_and_keeps_ids() {
        let dark = upload_commands(Theme::DARK);
        let light = upload_commands(Theme::LIGHT_WHITE);
        assert_ne!(&*dark, &*light);
        assert_eq!(&*light, reference_light_upload(Theme::LIGHT_WHITE));
        for logo in WindowLogo::ALL {
            let id = logo.kitty_id().expect("id");
            assert_eq!(
                dark.matches(&format!("i={id}")).count(),
                light.matches(&format!("i={id}")).count()
            );
            assert!(light.contains(&format!("a=p,U=1,q=2,i={id},c=2,r=1")));
        }
        for (bright, png) in all_assets() {
            let (_, _, original) = decode_rgba(png);
            let (_, _, uploaded) =
                decode_rgba(&recolour_png(png, light_tint(bright, Theme::LIGHT_WHITE)));
            for (before, after) in original
                .as_chunks::<4>()
                .0
                .iter()
                .zip(uploaded.as_chunks::<4>().0.iter())
            {
                if before[3] != 0 {
                    assert_ne!((after[0], after[1], after[2]), (255, 255, 255));
                }
            }
        }
    }

    #[test]
    fn light_upload_is_no_more_than_fifteen_percent_larger_than_dark() {
        let dark = upload_commands(Theme::DARK);
        let light = upload_commands(Theme::LIGHT_WHITE);
        assert!(
            light.len() * 100 <= dark.len() * 115,
            "light upload {} bytes vs dark {} bytes",
            light.len(),
            dark.len()
        );
    }

    #[test]
    fn theme_change_triggers_exactly_one_retransmit() {
        let mut state = UploadState::new();
        let size = Some((40, 120));
        assert!(state.should_upload(size, Theme::DARK));
        assert!(!state.should_upload(size, Theme::DARK));
        assert!(!state.should_upload(size, Theme::DARK));
        assert!(state.should_upload(size, Theme::LIGHT_WHITE));
        assert!(!state.should_upload(size, Theme::LIGHT_WHITE));
        assert!(!state.should_upload(size, Theme::LIGHT_WHITE));
        assert!(state.should_upload(Some((40, 121)), Theme::LIGHT_WHITE));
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
