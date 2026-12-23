//! Terminal background detection (OSC 11) and light/dark appearance.
//!
//! The panel, Git workspace and viewer are line-oriented panes: every colour
//! they paint is a truecolor RGB tuned for a dark background. Rex answers
//! OSC 11 (`ESC ] 11 ; ? ST`) with the terminal's background colour, so a
//! pane can ask once at start, switch when the reply arrives, and re-ask when
//! it regains focus (a theme switch happens while it is unfocused). The query
//! never blocks the first paint: dark is drawn first and the reply swaps the
//! appearance when it changes.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// An 8-bit RGB triple.
pub type Rgb = (u8, u8, u8);

/// The OSC 11 query: ask the terminal for its background colour.
pub const QUERY_BACKGROUND: &[u8] = b"\x1b]11;?\x1b\\";

/// How long an unanswered query waits before the current appearance is kept.
pub const QUERY_TIMEOUT: Duration = Duration::from_millis(300);

/// How long after a query the input parser still accepts an OSC 11 reply.
/// The 300 ms wait timeout only lets the UI stay dark; a late reply within
/// this window still applies.
pub const OSC_GRACE: Duration = Duration::from_secs(5);

/// WCAG contrast thresholds: decorative icons/marks/lanes, and text.
pub const ICON_CONTRAST: f64 = 3.0;
pub const TEXT_CONTRAST: f64 = 4.5;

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

    /// Adapt an icon/mark/lane colour for this theme.
    pub fn icon_rgb(self, rgb: Rgb) -> Rgb {
        adapt(rgb, self.appearance, self.background)
    }

    /// Adapt a text-bearing colour for this theme.
    pub fn text_rgb(self, rgb: Rgb) -> Rgb {
        adapt_text(rgb, self.appearance, self.background)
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
    let (spec, alpha) = rest
        .strip_prefix("rgb:")
        .map(|spec| (spec, false))
        .or_else(|| rest.strip_prefix("rgba:").map(|spec| (spec, true)))?;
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

/// WCAG contrast ratio between two colours (1.0 to 21.0).
pub fn contrast_ratio(a: Rgb, b: Rgb) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Adapt a dark-tuned colour to the appearance: `Dark` is the identity.
/// `Light` keeps the OKLCH hue and lowers lightness step-wise until the
/// colour reaches [`ICON_CONTRAST`] against `background` (icons, marks,
/// lanes). Results are cached per `(rgb, background)`.
pub fn adapt(rgb: Rgb, appearance: Appearance, background: Rgb) -> Rgb {
    adapt_with_contrast(rgb, appearance, background, ICON_CONTRAST)
}

/// Like [`adapt`], with the stricter [`TEXT_CONTRAST`] threshold for
/// text-bearing colours (SHA, branch, tag, meta, diff +/-).
pub fn adapt_text(rgb: Rgb, appearance: Appearance, background: Rgb) -> Rgb {
    adapt_with_contrast(rgb, appearance, background, TEXT_CONTRAST)
}

type AdaptKey = (Rgb, Rgb, u64);
type AdaptCache = Mutex<HashMap<AdaptKey, Rgb>>;

fn adapt_cache() -> &'static AdaptCache {
    static CACHE: OnceLock<AdaptCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Like [`adapt`], with a caller-chosen minimum contrast. Used by image
/// recolouring, where bright icons need [`ICON_CONTRAST`] and dim variants a
/// lower floor.
pub fn adapt_with_contrast(
    rgb: Rgb,
    appearance: Appearance,
    background: Rgb,
    min_contrast: f64,
) -> Rgb {
    if appearance == Appearance::Dark {
        return rgb;
    }
    let key = (rgb, background, min_contrast.to_bits());
    if let Ok(cache) = adapt_cache().lock()
        && let Some(&adapted) = cache.get(&key)
    {
        return adapted;
    }
    let adapted = adapt_uncached(rgb, background, min_contrast);
    if let Ok(mut cache) = adapt_cache().lock() {
        cache.insert(key, adapted);
    }
    adapted
}

fn adapt_uncached(rgb: Rgb, background: Rgb, min_contrast: f64) -> Rgb {
    if contrast_ratio(rgb, background) >= min_contrast {
        return rgb;
    }
    let (lightness, chroma, hue) = rgb_to_oklch(rgb);
    let mut candidate_lightness = lightness;
    loop {
        let candidate = oklch_to_rgb_gamut(candidate_lightness, chroma, hue);
        if contrast_ratio(candidate, background) >= min_contrast {
            return candidate;
        }
        if candidate_lightness <= 0.0 {
            return candidate;
        }
        candidate_lightness = (candidate_lightness - 0.01).max(0.0);
    }
}

/// sRGB (0-255) -> OKLCH `(L, C, h)`.
fn rgb_to_oklch((r, g, b): Rgb) -> (f64, f64, f64) {
    fn linear(channel: u8) -> f64 {
        let value = f64::from(channel) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    }
    let r = linear(r);
    let g = linear(g);
    let b = linear(b);
    let l = 0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b;
    let m = 0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b;
    let s = 0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b;
    let l_ = l.cbrt();
    let m_ = m.cbrt();
    let s_ = s.cbrt();
    let lightness = 0.2104542553 * l_ + 0.7936177850 * m_ - 0.0040720468 * s_;
    let a = 1.9779984951 * l_ - 2.4285922050 * m_ + 0.4505937099 * s_;
    let b = 0.0259040371 * l_ + 0.7827717662 * m_ - 0.8086757660 * s_;
    let chroma = (a * a + b * b).sqrt();
    let hue = if chroma < 1e-9 { 0.0 } else { b.atan2(a) };
    (lightness, chroma, hue)
}

/// OKLCH -> sRGB when the colour is inside the sRGB gamut.
fn oklab_to_rgb(lightness: f64, a: f64, b: f64) -> Option<Rgb> {
    let l_ = lightness + 0.3963377774 * a + 0.2158037573 * b;
    let m_ = lightness - 0.1055613458 * a - 0.0638541728 * b;
    let s_ = lightness - 0.0894841775 * a - 1.2914855480 * b;
    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;
    let r = 4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s;
    let g = -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s;
    let b = -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s;
    let channel = |value: f64| -> Option<u8> {
        if !value.is_finite() || value < -1e-4 || value > 1.0 + 1e-4 {
            return None;
        }
        let value = value.clamp(0.0, 1.0);
        let srgb = if value <= 0.0031308 {
            12.92 * value
        } else {
            1.055 * value.powf(1.0 / 2.4) - 0.055
        };
        Some((srgb * 255.0).round() as u8)
    };
    Some((channel(r)?, channel(g)?, channel(b)?))
}

/// Convert OKLCH to sRGB, reducing chroma (never hue) until in gamut.
fn oklch_to_rgb_gamut(lightness: f64, chroma: f64, hue: f64) -> Rgb {
    let (sin_h, cos_h) = hue.sin_cos();
    if let Some(rgb) = oklab_to_rgb(lightness, chroma * cos_h, chroma * sin_h) {
        return rgb;
    }
    let mut low = 0.0;
    let mut high = chroma;
    let mut best = oklab_to_rgb(lightness, 0.0, 0.0).unwrap_or((0, 0, 0));
    for _ in 0..24 {
        let mid = (low + high) / 2.0;
        if let Some(rgb) = oklab_to_rgb(lightness, mid * cos_h, mid * sin_h) {
            best = rgb;
            low = mid;
        } else {
            high = mid;
        }
    }
    best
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

/// Shared state between the appearance probe and the input parser: whether
/// an OSC 11 reply may still arrive, and the end of the 5 s grace window.
#[derive(Debug, Default)]
pub struct OscGuard {
    accepting: AtomicBool,
    grace_deadline: Mutex<Option<Instant>>,
}

impl OscGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin(&self, now: Instant) {
        let mut deadline = self
            .grace_deadline
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *deadline = Some(now + OSC_GRACE);
        self.accepting.store(true, Ordering::Relaxed);
    }

    pub fn clear(&self) {
        self.accepting.store(false, Ordering::Relaxed);
        let mut deadline = self
            .grace_deadline
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *deadline = None;
    }

    /// True while a reply may arrive, clearing the guard once past the
    /// grace deadline.
    pub fn is_accepting(&self, now: Instant) -> bool {
        if !self.accepting.load(Ordering::Relaxed) {
            return false;
        }
        let mut deadline = self
            .grace_deadline
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match *deadline {
            Some(end) if now <= end => true,
            Some(_) | None => {
                *deadline = None;
                self.accepting.store(false, Ordering::Relaxed);
                false
            }
        }
    }

    /// The current grace deadline, if the guard is active.
    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        if self.is_accepting(now) {
            *self
                .grace_deadline
                .lock()
                .unwrap_or_else(|error| error.into_inner())
        } else {
            None
        }
    }

    pub fn expire(&self, now: Instant) {
        let _ = self.is_accepting(now);
    }
}

/// Tracks the current appearance and the in-flight OSC 11 query.
///
/// `Auto` starts dark; any well-formed reply received while the query is
/// pending switches the theme, however long the loop took to process it.
/// The timeout only stops *waiting*: it clears pending (which also turns off
/// the parser's OSC guard) and keeps the current appearance. `begin_query`
/// is called once at start and again on focus gain; each call that returns
/// `true` means exactly one query must be written.
#[derive(Debug, Clone)]
pub struct AppearanceProbe {
    choice: ThemeChoice,
    theme: Theme,
    pending: bool,
    deadline: Option<Instant>,
    grace_deadline: Option<Instant>,
    guard: Arc<OscGuard>,
}

impl AppearanceProbe {
    pub fn new(choice: ThemeChoice) -> Self {
        Self {
            choice,
            theme: choice.initial_theme(),
            pending: false,
            deadline: None,
            grace_deadline: None,
            guard: Arc::new(OscGuard::new()),
        }
    }

    pub fn theme(&self) -> Theme {
        self.theme
    }

    /// Shared guard the input parser consults for OSC 11 replies.
    pub fn pending_flag(&self) -> Arc<OscGuard> {
        Arc::clone(&self.guard)
    }

    /// True while a reply for the last query would still be accepted.
    pub fn is_accepting(&self) -> bool {
        self.grace_deadline
            .is_some_and(|deadline| Instant::now() <= deadline)
    }

    /// Start a query. Returns whether the caller must write
    /// [`QUERY_BACKGROUND`]; explicit choices never query.
    pub fn begin_query(&mut self, now: Instant) -> bool {
        if self.choice != ThemeChoice::Auto {
            return false;
        }
        self.pending = true;
        self.deadline = Some(now + QUERY_TIMEOUT);
        self.grace_deadline = Some(now + OSC_GRACE);
        self.guard.begin(now);
        true
    }

    /// Handle an OSC 11 reply. Returns `true` when the appearance or the
    /// background RGB changed (the caller rebuilds palettes and redraws).
    /// Any well-formed reply within the grace window is accepted, even if
    /// the 300 ms wait timeout already let the UI stay dark.
    pub fn on_background(&mut self, rgb: Rgb, now: Instant) -> bool {
        let accepting = self.grace_deadline.is_some_and(|deadline| now <= deadline);
        if self.choice != ThemeChoice::Auto || !accepting {
            return false;
        }
        self.pending = false;
        self.deadline = None;
        self.grace_deadline = None;
        self.guard.clear();
        let next = Theme::from_background(rgb);
        let changed = next != self.theme;
        self.theme = next;
        changed
    }

    /// Stop waiting once the 300 ms timeout elapses, keeping the current
    /// appearance. The parser's grace window stays open until [`OSC_GRACE`]
    /// expires, then the guard is cleared.
    pub fn poll_timeout(&mut self, now: Instant) {
        if self.pending && self.deadline.is_some_and(|deadline| now >= deadline) {
            self.pending = false;
            self.deadline = None;
        }
        if self.grace_deadline.is_some_and(|deadline| now >= deadline) {
            self.grace_deadline = None;
            self.guard.clear();
        } else {
            self.guard.expire(now);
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
    let mut wait = timeout;
    if probe.pending {
        let deadline = probe.deadline.unwrap_or(now);
        if now >= deadline {
            // The wait window elapsed, but do not expire a reply that is
            // already queued: accept it and let the caller process it late.
            match rx.try_recv() {
                Ok(value) => return Ok(value),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    probe.poll_timeout(now);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    probe.poll_timeout(now);
                    return Err(RecvTimeoutError::Disconnected);
                }
            }
        } else {
            wait = timeout.min(deadline.saturating_duration_since(now));
        }
    }
    match rx.recv_timeout(wait) {
        Ok(value) => Ok(value),
        Err(error) => {
            probe.poll_timeout(Instant::now());
            Err(error)
        }
    }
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

    fn all_tables() -> Vec<((u8, u8, u8), bool)> {
        let mut all = Vec::new();
        for rgb in crate::icons::all_icon_rgbs() {
            all.push((rgb, false));
        }
        for rgb in crate::git_palette::all_lane_rgbs() {
            all.push((rgb, false));
        }
        for rgb in crate::git_palette::all_decoration_rgbs() {
            all.push((rgb, false));
        }
        for rgb in crate::git_palette::all_text_rgbs() {
            all.push((rgb, true));
        }
        for rgb in crate::viewer::all_diff_fg_rgbs() {
            all.push((rgb, true));
        }
        all
    }

    #[test]
    fn dark_adaptation_is_identity_for_every_table_colour() {
        for (rgb, text) in all_tables() {
            assert_eq!(adapt(rgb, Appearance::Dark, (255, 255, 255)), rgb);
            assert_eq!(adapt_text(rgb, Appearance::Dark, (253, 246, 227)), rgb);
            assert_eq!(
                adapt(rgb, Appearance::Dark, (255, 255, 255)),
                if text {
                    adapt_text(rgb, Appearance::Dark, (255, 255, 255))
                } else {
                    rgb
                }
            );
        }
    }

    #[test]
    fn light_adaptation_meets_contrast_for_every_table_colour() {
        for background in [(255, 255, 255), (253, 246, 227)] {
            for (rgb, text) in all_tables() {
                let (adapted, minimum) = if text {
                    (
                        adapt_text(rgb, Appearance::Light, background),
                        TEXT_CONTRAST,
                    )
                } else {
                    (adapt(rgb, Appearance::Light, background), ICON_CONTRAST)
                };
                let contrast = contrast_ratio(adapted, background);
                assert!(
                    contrast >= minimum,
                    "{rgb:?} on {background:?} adapted to {adapted:?} contrast {contrast:.2} < {minimum}"
                );
            }
        }
    }

    #[test]
    fn light_adaptation_keeps_hue_drift_small() {
        for background in [(255, 255, 255), (253, 246, 227)] {
            for (rgb, _) in all_tables() {
                let (_, before_chroma, before_hue) = rgb_to_oklch(rgb);
                let adapted = adapt_text(rgb, Appearance::Light, background);
                let (_, after_chroma, after_hue) = rgb_to_oklch(adapted);
                if before_chroma < 0.02 || after_chroma < 0.005 {
                    continue;
                }
                let mut drift = (after_hue - before_hue).abs();
                if drift > std::f64::consts::PI {
                    drift = 2.0 * std::f64::consts::PI - drift;
                }
                assert!(
                    drift < 0.12,
                    "{rgb:?} -> {adapted:?} hue drift {:.3} rad",
                    drift
                );
            }
        }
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
    fn probe_queries_once_and_redraws_on_appearance_or_background_change() {
        let now = Instant::now();
        let mut probe = AppearanceProbe::new(ThemeChoice::Auto);
        assert!(probe.begin_query(now), "initial query");
        assert!(probe.on_background((10, 10, 10), now), "dark bg changed");
        assert!(
            !probe.on_background((10, 10, 10), now),
            "query already answered"
        );

        // Focus gain emits exactly one query; same RGB does not redraw.
        assert!(probe.begin_query(now + Duration::from_millis(10)));
        assert!(!probe.on_background((10, 10, 10), now + Duration::from_millis(20)));

        // Same appearance, changed RGB redraws.
        assert!(probe.begin_query(now + Duration::from_millis(30)));
        assert!(probe.on_background((20, 20, 20), now + Duration::from_millis(40)));

        // Light flip redraws; same white RGB does not.
        assert!(probe.begin_query(now + Duration::from_millis(50)));
        assert!(probe.on_background((255, 255, 255), now + Duration::from_millis(60)));
        assert_eq!(probe.theme().appearance(), Appearance::Light);
        assert!(probe.begin_query(now + Duration::from_millis(70)));
        assert!(!probe.on_background((255, 255, 255), now + Duration::from_millis(80)));

        // Same light appearance, changed RGB redraws.
        assert!(probe.begin_query(now + Duration::from_millis(90)));
        assert!(probe.on_background((250, 248, 240), now + Duration::from_millis(100)));

        assert!(probe.begin_query(now + Duration::from_millis(110)));
        assert!(probe.on_background((10, 10, 10), now + Duration::from_millis(120)));
        assert_eq!(probe.theme().appearance(), Appearance::Dark);
    }

    #[test]
    fn late_reply_while_pending_still_switches_to_light() {
        let now = Instant::now();
        let mut probe = AppearanceProbe::new(ThemeChoice::Auto);
        assert!(probe.begin_query(now));
        assert!(probe.on_background((255, 255, 255), now + Duration::from_secs(1)));
        assert_eq!(probe.theme().appearance(), Appearance::Light);
    }

    #[test]
    fn recv_does_not_expire_a_reply_already_received() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut probe = AppearanceProbe::new(ThemeChoice::Auto);
        // Deadline already in the past, but the reply is queued.
        assert!(probe.begin_query(Instant::now() - QUERY_TIMEOUT - Duration::from_secs(1)));
        tx.send((255u8, 255u8, 255u8)).unwrap();
        let received = recv_with_timeout(&rx, Duration::from_secs(1), &mut probe).unwrap();
        assert_eq!(received, (255, 255, 255));
        assert!(probe.on_background(received, Instant::now() + Duration::from_secs(1)));
        assert_eq!(probe.theme().appearance(), Appearance::Light);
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
        // The wait timeout leaves the grace window open, so a late reply
        // still switches.
        assert!(probe.on_background(
            (255, 255, 255),
            now + QUERY_TIMEOUT + Duration::from_millis(2)
        ));
        assert_eq!(probe.theme().appearance(), Appearance::Light);
    }

    #[test]
    fn grace_window_keeps_accepting_until_five_seconds_then_clears() {
        let now = Instant::now();
        let mut probe = AppearanceProbe::new(ThemeChoice::Auto);
        assert!(probe.begin_query(now));
        probe.poll_timeout(now + QUERY_TIMEOUT + Duration::from_millis(1));
        assert!(probe.is_accepting());
        assert!(probe.on_background((255, 255, 255), now + Duration::from_millis(500)));
        assert_eq!(probe.theme().appearance(), Appearance::Light);
        assert!(!probe.is_accepting());

        assert!(probe.begin_query(now));
        assert!(probe.is_accepting());
        probe.poll_timeout(now + OSC_GRACE + Duration::from_millis(1));
        assert!(!probe.is_accepting());
        assert!(!probe.on_background((10, 10, 10), now + OSC_GRACE + Duration::from_millis(2)));
    }
}
