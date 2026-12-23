//! Terminal background detection (OSC 11) and light/dark appearance.
//!
//! The panel, Git workspace and viewer are line-oriented panes: every colour
//! they paint is a truecolor RGB tuned for a dark background. Rex answers
//! OSC 11 (`ESC ] 11 ; ? ST`) with the terminal's background colour, so a
//! pane can ask once at start, switch when the reply arrives, and re-ask when
//! it regains focus (a theme switch happens while it is unfocused). The query
//! never blocks the first paint: dark is drawn first and the reply swaps the
//! appearance when it changes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

/// An 8-bit RGB triple.
pub type Rgb = (u8, u8, u8);

/// The OSC 11 query: ask the terminal for its background colour.
pub const QUERY_BACKGROUND: &[u8] = b"\x1b]11;?\x1b\\";

/// How long an unanswered query waits before the current appearance is kept.
pub const QUERY_TIMEOUT: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    Dark,
    Light,
}

/// The appearance plus the background RGB used for contrast adaptation.
/// In `Dark` the background is informational only: adaptation is identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    appearance: Appearance,
    background: Rgb,
}

impl Theme {
    pub const DARK: Theme = Theme {
        appearance: Appearance::Dark,
        background: (0, 0, 0),
    };
    pub const LIGHT_WHITE: Theme = Theme {
        appearance: Appearance::Light,
        background: (255, 255, 255),
    };

    pub fn from_background(rgb: Rgb) -> Self {
        Self {
            appearance: classify_background(rgb),
            background: rgb,
        }
    }

    pub const fn appearance(self) -> Appearance {
        self.appearance
    }

    pub const fn background(self) -> Rgb {
        self.background
    }

    pub const fn is_light(self) -> bool {
        matches!(self.appearance, Appearance::Light)
    }
}

/// How the user asked the appearance to be chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeChoice {
    Auto,
    Dark,
    Light,
}

impl ThemeChoice {
    /// The theme to use before any OSC 11 reply: explicit choices apply at
    /// once, auto starts dark and waits for the reply.
    pub const fn initial_theme(self) -> Theme {
        match self {
            ThemeChoice::Light => Theme::LIGHT_WHITE,
            ThemeChoice::Auto | ThemeChoice::Dark => Theme::DARK,
        }
    }
}

/// Parse an OSC 11 reply payload (the bytes between `ESC ]` and the
/// terminator): `11;rgb:RRRR/GGGG/BBBB` or `11;rgba:.../AAAA`. Channels may
/// have 1-4 hex digits; alpha is ignored.
pub fn parse_osc11(payload: &[u8]) -> Option<Rgb> {
    let text = std::str::from_utf8(payload).ok()?;
    let rest = text.strip_prefix("11;")?;
    let (spec, alpha) = if let Some(spec) = rest.strip_prefix("rgb:") {
        (spec, false)
    } else if let Some(spec) = rest.strip_prefix("rgba:") {
        (spec, true)
    } else {
        return None;
    };
    let mut parts = spec.split('/');
    let r = parse_channel(parts.next()?)?;
    let g = parse_channel(parts.next()?)?;
    let b = parse_channel(parts.next()?)?;
    if alpha {
        parts.next()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some((r, g, b))
}

fn parse_channel(text: &str) -> Option<u8> {
    if text.is_empty() || text.len() > 4 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(text, 16).ok()?;
    let max = (1u32 << (4 * text.len())) - 1;
    Some(((value * 255 + max / 2) / max) as u8)
}

/// WCAG relative luminance of an sRGB colour.
pub fn relative_luminance((r, g, b): Rgb) -> f64 {
    fn linear(channel: u8) -> f64 {
        let value = f64::from(channel) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

/// Classify a background colour: light when WCAG relative luminance is
/// above 0.5.
pub fn classify_background(rgb: Rgb) -> Appearance {
    if relative_luminance(rgb) > 0.5 {
        Appearance::Light
    } else {
        Appearance::Dark
    }
}

fn env_override() -> Option<ThemeChoice> {
    let value = std::env::var("REX_EXPLORER_APPEARANCE").ok()?;
    match value.trim().to_ascii_lowercase().as_str() {
        "dark" => Some(ThemeChoice::Dark),
        "light" => Some(ThemeChoice::Light),
        _ => None,
    }
}

/// Parse `general.theme`: `auto`/`dark`/`light`, with legacy `default`
/// treated as `auto`. Returns the choice and whether the value was unknown.
pub fn parse_theme(value: &str) -> (ThemeChoice, bool) {
    match value.trim().to_ascii_lowercase().as_str() {
        "auto" | "default" => (ThemeChoice::Auto, false),
        "dark" => (ThemeChoice::Dark, false),
        "light" => (ThemeChoice::Light, false),
        _ => (ThemeChoice::Auto, true),
    }
}

/// The configured appearance choice. `REX_EXPLORER_APPEARANCE=dark|light`
/// wins for tests; otherwise `general.theme` from the user config, defaulting
/// to auto. An unknown value warns once and falls back to auto.
pub fn configured_choice() -> ThemeChoice {
    if let Some(choice) = env_override() {
        return choice;
    }
    let path = crate::data_dir().join("config.toml");
    let Ok(config) = rex_explorer_core::config::GlobalConfig::load(&path) else {
        return ThemeChoice::Auto;
    };
    let (choice, unknown) = parse_theme(&config.general.theme);
    if unknown {
        warn_unknown_theme(&config.general.theme);
    }
    choice
}

/// A render-time theme for pure render helpers: the env override when set,
/// else dark (one-shot/non-interactive output never queries).
pub fn theme_from_env() -> Option<Theme> {
    env_override().map(|choice| choice.initial_theme())
}

/// Tracks the current appearance and the in-flight OSC 11 query.
///
/// `Auto` starts dark; a reply within [`QUERY_TIMEOUT`] may switch it to
/// light. An unanswered query expires and keeps the current appearance.
/// `begin_query` is called once at start and again on focus gain; each call
/// that returns `true` means exactly one query must be written.
#[derive(Debug, Clone)]
pub struct AppearanceProbe {
    choice: ThemeChoice,
    theme: Theme,
    pending: bool,
    deadline: Option<Instant>,
}

impl AppearanceProbe {
    pub fn new(choice: ThemeChoice) -> Self {
        Self {
            choice,
            theme: choice.initial_theme(),
            pending: false,
            deadline: None,
        }
    }

    pub fn theme(&self) -> Theme {
        self.theme
    }

    /// Start a query. Returns whether the caller must write
    /// [`QUERY_BACKGROUND`]; explicit choices never query.
    pub fn begin_query(&mut self, now: Instant) -> bool {
        if self.choice != ThemeChoice::Auto {
            return false;
        }
        self.pending = true;
        self.deadline = Some(now + QUERY_TIMEOUT);
        true
    }

    /// Handle an OSC 11 reply. Returns `true` only when the appearance
    /// actually changed (the caller redraws then).
    pub fn on_background(&mut self, rgb: Rgb, now: Instant) -> bool {
        if self.choice != ThemeChoice::Auto || !self.pending {
            return false;
        }
        if self.deadline.is_some_and(|deadline| now > deadline) {
            self.pending = false;
            self.deadline = None;
            return false;
        }
        self.pending = false;
        self.deadline = None;
        let next = Theme::from_background(rgb);
        let changed = next.appearance != self.theme.appearance;
        self.theme = next;
        changed
    }

    /// Expire an unanswered query, keeping the current appearance.
    pub fn poll_timeout(&mut self, now: Instant) {
        if self.pending && self.deadline.is_some_and(|deadline| now >= deadline) {
            self.pending = false;
            self.deadline = None;
        }
    }
}

/// Read one input from `rx`, expiring a pending appearance query at its
/// deadline even when the channel stays quiet.
pub fn recv_with_timeout<T>(
    rx: &std::sync::mpsc::Receiver<T>,
    timeout: Duration,
    probe: &mut AppearanceProbe,
) -> Result<T, RecvTimeoutError> {
    let now = Instant::now();
    probe.poll_timeout(now);
    let wait = match (probe.pending, probe.deadline) {
        (true, Some(deadline)) => timeout.min(deadline.saturating_duration_since(now)),
        _ => timeout,
    };
    let result = rx.recv_timeout(wait);
    probe.poll_timeout(Instant::now());
    result
}

/// Warn once about an unknown `general.theme` value.
pub fn warn_unknown_theme(value: &str) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "warning: unknown general.theme {value:?}; expected auto, dark, or light — using auto"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc11_parses_1_2_4_digit_channels_and_ignores_alpha() {
        assert_eq!(parse_osc11(b"11;rgb:0a0a/0a0a/0a0a"), Some((10, 10, 10)));
        assert_eq!(parse_osc11(b"11;rgb:f/f/f"), Some((255, 255, 255)));
        assert_eq!(parse_osc11(b"11;rgb:fa/f8/f0"), Some((250, 248, 240)));
        assert_eq!(
            parse_osc11(b"11;rgba:fdf6/e3e3/ffff/ffff"),
            Some((253, 227, 255))
        );
        assert_eq!(
            parse_osc11(b"11;rgb:12345/456/789"),
            None,
            "5 digits invalid"
        );
        assert_eq!(parse_osc11(b"11;rgb:zz/00/00"), None);
        assert_eq!(parse_osc11(b"10;rgb:ffff/ffff/ffff"), None);
        assert_eq!(parse_osc11(b"11;rgb:ffff/ffff"), None);
    }

    #[test]
    fn config_theme_values_parse_with_legacy_default_and_unknown_fallback() {
        assert_eq!(parse_theme("auto"), (ThemeChoice::Auto, false));
        assert_eq!(parse_theme("dark"), (ThemeChoice::Dark, false));
        assert_eq!(parse_theme("light"), (ThemeChoice::Light, false));
        assert_eq!(parse_theme("default"), (ThemeChoice::Auto, false));
        assert_eq!(parse_theme(" LIGHT "), (ThemeChoice::Light, false));
        assert_eq!(parse_theme("solarized"), (ThemeChoice::Auto, true));
    }

    #[test]
    fn luminance_classifies_dark_and_light_backgrounds() {
        assert_eq!(classify_background((0x0a, 0x0a, 0x0a)), Appearance::Dark);
        assert_eq!(classify_background((0xff, 0xff, 0xff)), Appearance::Light);
        assert_eq!(classify_background((0xfa, 0xf8, 0xf0)), Appearance::Light);
        assert_eq!(classify_background((0xfd, 0xf6, 0xe3)), Appearance::Light);
    }

    #[test]
    fn probe_queries_once_and_redraws_only_on_appearance_change() {
        let now = Instant::now();
        let mut probe = AppearanceProbe::new(ThemeChoice::Auto);
        assert!(probe.begin_query(now), "initial query");
        assert!(!probe.on_background((10, 10, 10), now), "same dark");
        assert!(
            !probe.on_background((255, 255, 255), now),
            "query already answered"
        );

        // Focus gain emits exactly one query.
        assert!(probe.begin_query(now + Duration::from_millis(10)));
        assert!(probe.on_background((255, 255, 255), now + Duration::from_millis(20)));
        assert_eq!(probe.theme().appearance(), Appearance::Light);

        assert!(probe.begin_query(now + Duration::from_millis(30)));
        assert!(
            !probe.on_background((250, 248, 240), now + Duration::from_millis(40)),
            "same light appearance does not redraw"
        );

        assert!(probe.begin_query(now + Duration::from_millis(50)));
        assert!(probe.on_background((10, 10, 10), now + Duration::from_millis(60)));
        assert_eq!(probe.theme().appearance(), Appearance::Dark);
    }

    #[test]
    fn explicit_choices_never_query_and_timeout_keeps_the_current_appearance() {
        let now = Instant::now();
        let mut dark = AppearanceProbe::new(ThemeChoice::Dark);
        assert!(!dark.begin_query(now));
        let mut light = AppearanceProbe::new(ThemeChoice::Light);
        assert!(!light.begin_query(now));
        assert_eq!(light.theme().appearance(), Appearance::Light);

        let mut probe = AppearanceProbe::new(ThemeChoice::Auto);
        assert!(probe.begin_query(now));
        probe.poll_timeout(now + QUERY_TIMEOUT + Duration::from_millis(1));
        assert!(!probe.on_background(
            (255, 255, 255),
            now + QUERY_TIMEOUT + Duration::from_millis(2)
        ));
        assert_eq!(probe.theme().appearance(), Appearance::Dark);
    }
}
