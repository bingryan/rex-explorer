//! File-type icons for the file tree.
//!
//! The glyphs and colours mirror `frex/icons.py` so the sidebar reads the
//! same as Rex's other file tree: Nerd Font symbols drawn by Rex itself,
//! with the exact RGB the terminal's truecolor path can paint. An icon is
//! decoration only — the row's relative path and click target never include
//! it.

/// The glyph and truecolor RGB for one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Icon {
    pub glyph: &'static str,
    pub rgb: (u8, u8, u8),
}

const fn icon(glyph: &'static str, rgb: (u8, u8, u8)) -> Icon {
    Icon { glyph, rgb }
}

const FOLDER: Icon = icon("\u{e5ff}", (0x7A, 0x9E, 0xC2));
const FOLDER_OPEN: Icon = icon("\u{e5fe}", (0x7A, 0x9E, 0xC2));
const DEFAULT: Icon = icon("\u{f15b}", (0x8C, 0x8C, 0x8C));

const PY: Icon = icon("\u{e606}", (0x3B, 0x7B, 0xBF));
const JAVA: Icon = icon("\u{e738}", (0xE0, 0x6C, 0x4F));
const KT: Icon = icon("\u{e634}", (0x9B, 0x6B, 0xDF));
const JS: Icon = icon("\u{e60c}", (0xD9, 0xB4, 0x2C));
const TS: Icon = icon("\u{e628}", (0x31, 0x78, 0xC6));
const JSON: Icon = icon("\u{e60b}", (0xC9, 0xA2, 0x2C));
const MD: Icon = icon("\u{e609}", (0x5B, 0x9B, 0xD5));
const HTML: Icon = icon("\u{e60e}", (0xE4, 0x6E, 0x3A));
const CSS: Icon = icon("\u{e749}", (0x42, 0x9B, 0xD6));
const GO: Icon = icon("\u{e627}", (0x2B, 0xA8, 0xC8));
const RS: Icon = icon("\u{e7a8}", (0xC8, 0x7A, 0x4E));
const C: Icon = icon("\u{e61e}", (0x55, 0x8B, 0xC8));
const CPP: Icon = icon("\u{e61d}", (0x55, 0x8B, 0xC8));
const SH: Icon = icon("\u{f489}", (0x6A, 0xA8, 0x4F));
const CONF: Icon = icon("\u{e615}", (0x8C, 0x8C, 0x8C));
const XML: Icon = icon("\u{e619}", (0xD0, 0x8A, 0x3C));
const LOCK: Icon = icon("\u{f023}", (0xB8, 0x95, 0x3A));
const IMG: Icon = icon("\u{f1c5}", (0xA0, 0x74, 0xC4));
const PDF: Icon = icon("\u{f1c1}", (0xD0, 0x4A, 0x4A));
const ZIP: Icon = icon("\u{f410}", (0xB8, 0x95, 0x3A));
const GIT: Icon = icon("\u{e702}", (0xE0, 0x5A, 0x3A));
const DOCKER: Icon = icon("\u{e7b0}", (0x2F, 0x96, 0xD8));
const RB: Icon = icon("\u{e739}", (0xCC, 0x34, 0x2D));
const PHP: Icon = icon("\u{e73d}", (0x77, 0x7B, 0xB3));
const LUA: Icon = icon("\u{e620}", (0x4C, 0x6E, 0xC8));
const SQL: Icon = icon("\u{e706}", (0xC8, 0x8E, 0x3C));
const SWIFT: Icon = icon("\u{e755}", (0xF0, 0x60, 0x3A));
const TXT: Icon = icon("\u{f15c}", (0x8C, 0x8C, 0x8C));
const CSV: Icon = icon("\u{f1c3}", (0x4E, 0x9A, 0x5A));
const VIM: Icon = icon("\u{e62b}", (0x4E, 0x9A, 0x5A));
const SCALA: Icon = icon("\u{e737}", (0xD0, 0x4A, 0x4A));
const CS: Icon = icon("\u{e648}", (0x6A, 0x5A, 0xC8));
const BAZEL: Icon = icon("\u{e63a}", (0x4E, 0x9A, 0x5A));
const VUE: Icon = icon("\u{e6a0}", (0x41, 0xB8, 0x83));
/// The program mark shown at the left of a Workspace Explorer window row,
/// echoing the native sidebar's per-window block logo. In a Rex terminal the
/// full-color-capable Kitty graphics path draws the actual asset from Rex's
/// `SuperBlockIcons` bundle; terminals without Kitty graphics fall back to
/// the verified single-cell brand glyphs (and the generic terminal glyph for
/// brands with no reliable text mark).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum WindowLogo {
    /// Generic terminal window (shells, unknown programs, or failed lookup).
    #[default]
    Terminal,
    ClaudeCode,
    Omp,
    Pi,
    Codex,
    OpenCode,
    Copilot,
    Gemini,
    Cursor,
    Amp,
    Crush,
    Goose,
    Grok,
    Kimi,
    Kiro,
    Junie,
    Devin,
    OpenClaw,
    Antigravity,
    PrimeAgent,
    Droid,
    IbmBob,
    Mistral,
}

impl WindowLogo {
    /// Every non-terminal logo, in stable order.
    pub const ALL: &'static [WindowLogo] = &[
        WindowLogo::ClaudeCode,
        WindowLogo::Omp,
        WindowLogo::Pi,
        WindowLogo::Codex,
        WindowLogo::OpenCode,
        WindowLogo::Copilot,
        WindowLogo::Gemini,
        WindowLogo::Cursor,
        WindowLogo::Amp,
        WindowLogo::Crush,
        WindowLogo::Goose,
        WindowLogo::Grok,
        WindowLogo::Kimi,
        WindowLogo::Kiro,
        WindowLogo::Junie,
        WindowLogo::Devin,
        WindowLogo::OpenClaw,
        WindowLogo::Antigravity,
        WindowLogo::PrimeAgent,
        WindowLogo::Droid,
        WindowLogo::IbmBob,
        WindowLogo::Mistral,
    ];

    /// Map a Program Status app id or foreground program name to its window
    /// logo. Program Status app ids (for example `claude-code` or `omp`) and
    /// executable names both pass through here; comparison lowercases, keeps
    /// the basename, and normalizes spaces/underscores to hyphens.
    pub fn from_program(program: &str) -> Self {
        match normalized_program_name(program).as_str() {
            "claude" | "claude-code" | "claudecode" => Self::ClaudeCode,
            "omp" | "oh-my-pi" | "ohmy-pi" | "oh-my-pi-cli" => Self::Omp,
            "pi" | "pi-cli" | "pi-coding-agent" | "pi-coding-agent-cli" => Self::Pi,
            "codex" | "codex-cli" | "openai-codex" | "codex-build" => Self::Codex,
            "opencode" | "open-code" | "opencode-cli" | "sst-opencode" => Self::OpenCode,
            "copilot" | "copilot-cli" | "github-copilot" | "gh-copilot" => Self::Copilot,
            "gemini" | "gemini-cli" | "google-gemini" => Self::Gemini,
            "cursor" | "cursor-agent" | "cursor-cli" => Self::Cursor,
            "amp" | "amp-cli" | "sourcegraph-amp" | "amp-code" => Self::Amp,
            "crush" | "crush-cli" | "charm-crush" => Self::Crush,
            "goose" | "goose-cli" | "block-goose" => Self::Goose,
            "grok" | "grok-cli" | "grok-build" => Self::Grok,
            "kimi" | "kimi-cli" | "kimi-code" | "kimi-k2" | "moonshot" => Self::Kimi,
            "kiro" | "kiro-cli" | "aws-kiro" => Self::Kiro,
            "junie" | "junie-cli" | "jetbrains-junie" => Self::Junie,
            "devin" | "devin-cli" | "cognition-devin" => Self::Devin,
            "openclaw" | "open-claw" | "openclaw-cli" => Self::OpenClaw,
            "antigravity" | "anti-gravity" | "google-antigravity" => Self::Antigravity,
            "prime-agent" | "prime" | "primeagent" | "prime-agent-cli" => Self::PrimeAgent,
            "droid" | "droid-cli" | "factory" | "factory-droid" => Self::Droid,
            "ibm-bob" | "ibmbob" | "bob" => Self::IbmBob,
            "mistral" | "mistral-cli" | "mistral-vibe" | "mistral-code" => Self::Mistral,
            _ => Self::Terminal,
        }
    }

    /// Stable Kitty image id for a non-terminal logo. Kept under 2^24 so the
    /// placeholder's 24-bit foreground color carries the whole id.
    pub fn kitty_id(self) -> Option<u32> {
        let index = Self::ALL.iter().position(|logo| *logo == self)? as u32;
        Some(0x52_5000 + index + 1)
    }

    /// The logo's bundled 128px RGBA PNG, originally extracted from Rex's
    /// `SuperBlockIcons` asset catalog and tinted white for the dark sidebar.
    pub fn png(self) -> Option<&'static [u8]> {
        Some(match self {
            Self::Terminal => return None,
            Self::ClaudeCode => include_bytes!("../assets/window-logos/claude.png"),
            Self::Omp => include_bytes!("../assets/window-logos/omp.png"),
            Self::Pi => include_bytes!("../assets/window-logos/pi.png"),
            Self::Codex => include_bytes!("../assets/window-logos/codex.png"),
            Self::OpenCode => include_bytes!("../assets/window-logos/opencode.png"),
            Self::Copilot => include_bytes!("../assets/window-logos/copilot.png"),
            Self::Gemini => include_bytes!("../assets/window-logos/gemini.png"),
            Self::Cursor => include_bytes!("../assets/window-logos/cursor.png"),
            Self::Amp => include_bytes!("../assets/window-logos/amp.png"),
            Self::Crush => include_bytes!("../assets/window-logos/crush.png"),
            Self::Goose => include_bytes!("../assets/window-logos/goose.png"),
            Self::Grok => include_bytes!("../assets/window-logos/grok.png"),
            Self::Kimi => include_bytes!("../assets/window-logos/kimi.png"),
            Self::Kiro => include_bytes!("../assets/window-logos/kiro.png"),
            Self::Junie => include_bytes!("../assets/window-logos/junie.png"),
            Self::Devin => include_bytes!("../assets/window-logos/devin.png"),
            Self::OpenClaw => include_bytes!("../assets/window-logos/openclaw.png"),
            Self::Antigravity => include_bytes!("../assets/window-logos/antigravity.png"),
            Self::PrimeAgent => include_bytes!("../assets/window-logos/prime-agent.png"),
            Self::Droid => include_bytes!("../assets/window-logos/droid.png"),
            Self::IbmBob => include_bytes!("../assets/window-logos/ibm-bob.png"),
            Self::Mistral => include_bytes!("../assets/window-logos/mistral.png"),
        })
    }

    /// The human-readable agent name shown beside a row when space allows.
    /// The terminal fallback has no agent name.
    pub fn label(self) -> Option<&'static str> {
        Some(match self {
            Self::Terminal => return None,
            Self::ClaudeCode => "Claude Code",
            Self::Omp => "omp",
            Self::Pi => "Pi",
            Self::Codex => "Codex",
            Self::OpenCode => "OpenCode",
            Self::Copilot => "Copilot",
            Self::Gemini => "Gemini",
            Self::Cursor => "Cursor",
            Self::Amp => "Amp",
            Self::Crush => "Crush",
            Self::Goose => "Goose",
            Self::Grok => "Grok",
            Self::Kimi => "Kimi",
            Self::Kiro => "Kiro",
            Self::Junie => "Junie",
            Self::Devin => "Devin",
            Self::OpenClaw => "OpenClaw",
            Self::Antigravity => "Antigravity",
            Self::PrimeAgent => "Prime Agent",
            Self::Droid => "Droid",
            Self::IbmBob => "IBM Bob",
            Self::Mistral => "Mistral",
        })
    }

    /// The colored text mark for terminals without Kitty graphics. Only brands
    /// with a real, recognizable single-cell glyph are mapped; the others
    /// return `None` and fall back to the terminal glyph rather than showing
    /// a fabricated symbol.
    pub fn mark(self) -> Option<Icon> {
        Some(match self {
            Self::Terminal => return None,
            Self::ClaudeCode => icon("\u{273b}", (0xD9, 0x77, 0x57)), // clay asterisk mark
            Self::Omp => icon("\u{03c0}", (0xC3, 0x6C, 0xF5)),        // omp pi
            Self::Pi => icon("\u{03c0}", (0x7A, 0xA2, 0xF7)),         // Pi coding agent pi
            Self::Copilot => icon("\u{ec1e}", (0xC0, 0x84, 0xFC)),    // cod-copilot glyph
            _ => return None,
        })
    }
}

/// Normalize a Program Status app id or process name the same way the logo
/// mapping does: basename, lowercase, `_`/space to `-`.
pub(crate) fn normalized_program_name(program: &str) -> String {
    let base = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .trim()
        .to_ascii_lowercase();
    base.trim_end_matches(".exe").replace(['_', ' '], "-")
}

/// The icon for a file or directory name, following frex's rule: directory
/// open/closed state first, then exact filename, then extension, then the
/// generic file glyph.
pub fn git_icon() -> Icon {
    GIT
}

pub fn icon_for(name: &str, is_dir: bool, is_open: bool) -> Icon {
    if is_dir {
        return if is_open { FOLDER_OPEN } else { FOLDER };
    }
    if let Some(icon) = by_name(name) {
        return icon;
    }
    if name.starts_with("Dockerfile") {
        return DOCKER;
    }
    let extension = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase());
    match extension.as_deref() {
        Some("py" | "pyi" | "ipynb") => PY,
        Some("java" | "class" | "jar") => JAVA,
        Some("kt" | "kts" | "gradle") => KT,
        Some("js" | "mjs" | "cjs" | "jsx") => JS,
        Some("ts" | "tsx" | "mts") => TS,
        Some("json" | "jsonc" | "json5") => JSON,
        Some("md" | "markdown" | "mdx") => MD,
        Some("rst") => TXT,
        Some("html" | "htm" | "svelte") => HTML,
        Some("vue") => VUE,
        Some("css" | "scss" | "sass" | "less") => CSS,
        Some("go") => GO,
        Some("rs") => RS,
        Some("c" | "h" | "m") => C,
        Some("cc" | "cpp" | "cxx" | "hpp") => CPP,
        Some("sh" | "bash" | "zsh" | "fish" | "ps1") => SH,
        Some(
            "yml" | "yaml" | "toml" | "ini" | "cfg" | "conf" | "properties" | "env"
            | "editorconfig",
        ) => CONF,
        Some("xml" | "xsd" | "plist") => XML,
        Some(
            "svg" | "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "heic" | "tif"
            | "tiff",
        ) => IMG,
        Some("lock") => LOCK,
        Some("pdf") => PDF,
        Some("zip" | "gz" | "tgz" | "tar" | "bz2" | "xz" | "7z") => ZIP,
        Some("rb") => RB,
        Some("php") => PHP,
        Some("lua") => LUA,
        Some("sql") => SQL,
        Some("swift") => SWIFT,
        Some("txt" | "log") => TXT,
        Some("csv" | "tsv") => CSV,
        Some("vim") => VIM,
        Some("scala" | "sc") => SCALA,
        Some("cs") => CS,
        Some("bazel" | "bzl" | "star") => BAZEL,
        _ => DEFAULT,
    }
}

fn by_name(name: &str) -> Option<Icon> {
    Some(match name {
        "Dockerfile" | "docker-compose.yml" | "compose.yaml" => DOCKER,
        ".gitignore" | ".gitattributes" | ".gitmodules" => GIT,
        "Makefile" | "CMakeLists.txt" | "Justfile" => CONF,
        "BUILD" | "WORKSPACE" | ".bazelrc" | ".bazelversion" => BAZEL,
        "pom.xml" => XML,
        "package.json" => JSON,
        "LICENSE" => TXT,
        "mvnw" => SH,
        _ => return None,
    })
}

/// Every icon and window-logo mark RGB, for exhaustive adaptation tests.
#[cfg(test)]
pub(crate) fn all_icon_rgbs() -> Vec<(u8, u8, u8)> {
    let mut all = vec![
        FOLDER.rgb,
        FOLDER_OPEN.rgb,
        DEFAULT.rgb,
        PY.rgb,
        JAVA.rgb,
        KT.rgb,
        JS.rgb,
        TS.rgb,
        JSON.rgb,
        MD.rgb,
        HTML.rgb,
        CSS.rgb,
        GO.rgb,
        RS.rgb,
        C.rgb,
        CPP.rgb,
        SH.rgb,
        CONF.rgb,
        XML.rgb,
        LOCK.rgb,
        IMG.rgb,
        PDF.rgb,
        ZIP.rgb,
        GIT.rgb,
        DOCKER.rgb,
        RB.rgb,
        PHP.rgb,
        LUA.rgb,
        SQL.rgb,
        SWIFT.rgb,
        TXT.rgb,
        CSV.rgb,
        VIM.rgb,
        SCALA.rgb,
        CS.rgb,
        BAZEL.rgb,
        VUE.rgb,
    ];
    for logo in WindowLogo::ALL {
        if let Some(mark) = logo.mark() {
            all.push(mark.rgb);
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_show_open_or_closed_state() {
        assert_eq!(icon_for("src", true, false), FOLDER);
        assert_eq!(icon_for("src", true, true), FOLDER_OPEN);
        assert_ne!(FOLDER.glyph, FOLDER_OPEN.glyph);
    }

    #[test]
    fn window_logo_marks_only_exist_for_verified_brands() {
        let claude = WindowLogo::from_program("claude")
            .mark()
            .expect("claude mark");
        assert_eq!(claude.glyph, "\u{273b}");
        let omp = WindowLogo::from_program("omp").mark().expect("omp mark");
        assert_eq!(omp.glyph, "\u{03c0}");
        assert!(WindowLogo::from_program("codex").mark().is_none());
    }

    #[test]
    fn window_logos_have_agent_names_for_text_rows() {
        assert_eq!(WindowLogo::ClaudeCode.label(), Some("Claude Code"));
        assert_eq!(WindowLogo::Codex.label(), Some("Codex"));
        assert_eq!(WindowLogo::Omp.label(), Some("omp"));
        assert_eq!(WindowLogo::Pi.label(), Some("Pi"));
        assert_eq!(WindowLogo::Terminal.label(), None);
    }

    #[test]
    fn extensions_pick_the_filetype_icon_and_colour() {
        assert_eq!(icon_for("main.rs", false, false), RS);
        assert_eq!(icon_for("init.lua", false, false), LUA);
        assert_eq!(icon_for("README.md", false, false), MD);
        assert_eq!(icon_for("Cargo.toml", false, false), CONF);
        assert_eq!(icon_for("Cargo.lock", false, false), LOCK);
        assert_eq!(icon_for("notes.txt", false, false), TXT);
        assert_eq!(icon_for("mystery.unknown", false, false), DEFAULT);
    }

    #[test]
    fn names_override_extensions() {
        assert_eq!(icon_for("Dockerfile.dev", false, false), DOCKER);
        assert_eq!(icon_for("package.json", false, false), JSON);
        assert_eq!(icon_for("pom.xml", false, false), XML);
    }
}
