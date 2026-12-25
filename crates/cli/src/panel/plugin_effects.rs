//! Host-side validation and execution of plugin API v2 action effects.
//!
//! Plugin results are untrusted: every effect is validated here before it can
//! touch the host. Invalid effects are dropped with a warning notice; URLs
//! must be `https://`; `run_in_pane` requires the `pane_launch` capability and
//! a cwd that canonicalizes inside the context's repository root; processes
//! are always spawned as argv, never through a shell.

use std::path::{Path, PathBuf};

use rex_explorer_plugin_api::view::{ViewContext, ViewEffect, ViewTone};
use serde_json::Value;
use tracing::warn;

/// Maximum characters kept in a plugin notice or label.
pub const MAX_NOTICE_CHARS: usize = 200;
/// Maximum length of an opened URL.
pub const MAX_URL_CHARS: usize = 2048;
/// Maximum arguments of one `run_in_pane` process.
pub const MAX_PANE_ARGS: usize = 64;
/// Maximum length of one `run_in_pane` argument.
pub const MAX_PANE_ARG_CHARS: usize = 4096;

/// A validated notice effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewNotice {
    pub text: String,
    pub tone: ViewTone,
}

/// A validated `run_in_pane` effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunInPaneRequest {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub label: String,
    pub placement: rex_explorer_plugin_api::view::PanePlacement,
}

/// Effects accepted after host validation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ValidatedEffects {
    pub notices: Vec<ViewNotice>,
    pub open_urls: Vec<String>,
    pub run_in_pane: Vec<RunInPaneRequest>,
    pub refresh: bool,
    pub warnings: Vec<String>,
}

fn truncate_chars(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

/// Strict `https://` URL check: exact scheme, non-empty host, no whitespace
/// or control characters, no userinfo credentials, reasonable length.
pub fn validate_https_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("empty url".to_string());
    }
    if trimmed.chars().count() > MAX_URL_CHARS {
        return Err("url too long".to_string());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("url contains whitespace or control characters".to_string());
    }
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| {
            let prefix = "https://";
            trimmed
                .get(..prefix.len())
                .filter(|scheme| scheme.eq_ignore_ascii_case(prefix))
                .map(|_| &trimmed[prefix.len()..])
        })
        .ok_or_else(|| "only https:// URLs are allowed".to_string())?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err("url has no host".to_string());
    }
    if authority.contains('@') {
        return Err("url must not contain credentials".to_string());
    }
    let host = authority.split(':').next().unwrap_or("");
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') {
        return Err("url has an invalid host".to_string());
    }
    Ok(trimmed.to_string())
}

/// Validate a raw `command.execute` result: a sanitized `message` (if any)
/// becomes a notice, and each `effects` entry is validated independently —
/// invalid effects are dropped with a warning, never failing the action.
pub fn validate_action_result(
    result: &Value,
    has_pane_launch: bool,
    context: &ViewContext,
) -> ValidatedEffects {
    let mut out = ValidatedEffects::default();
    // v1 plugins wrap their payload as `{ "result": { "message", ... } }`;
    // v2 plugins may return `message`/`effects` at the top level or nested.
    let body = if result.get("effects").is_some() || result.get("message").is_some() {
        result
    } else if result.get("result").is_some_and(Value::is_object) {
        &result["result"]
    } else {
        result
    };
    if let Some(message) = body.get("message").and_then(Value::as_str) {
        let cleaned = crate::render::sanitize_plugin_text(message);
        let text = truncate_chars(cleaned.trim(), MAX_NOTICE_CHARS);
        if !text.is_empty() {
            out.notices.push(ViewNotice {
                text,
                tone: ViewTone::Muted,
            });
        }
    }
    let raw_effects = match body.get("effects") {
        None => return out,
        Some(Value::Array(items)) => items.clone(),
        Some(_) => {
            out.warnings
                .push("dropped invalid effect: effects must be an array".to_string());
            return out;
        }
    };
    let mut effects = validate_effects(&raw_effects, has_pane_launch, context);
    out.notices.append(&mut effects.notices);
    out.open_urls.append(&mut effects.open_urls);
    out.run_in_pane.append(&mut effects.run_in_pane);
    out.refresh |= effects.refresh;
    out.warnings.append(&mut effects.warnings);
    out
}

/// Validate each effect value, dropping invalid ones with a warning.
pub fn validate_effects(
    raw_effects: &[Value],
    has_pane_launch: bool,
    context: &ViewContext,
) -> ValidatedEffects {
    let mut out = ValidatedEffects::default();
    let repo_root = context
        .repo_root
        .as_deref()
        .and_then(|root| std::fs::canonicalize(root).ok());
    for raw in raw_effects {
        let effect: ViewEffect = match serde_json::from_value(raw.clone()) {
            Ok(effect) => effect,
            Err(error) => {
                let warning = format!("dropped invalid effect: {error}");
                warn!(%warning, "plugin effect rejected");
                out.warnings.push(warning);
                continue;
            }
        };
        match effect {
            ViewEffect::Notice { text, tone } => {
                let cleaned = crate::render::sanitize_plugin_text(&text);
                let text = truncate_chars(cleaned.trim(), MAX_NOTICE_CHARS);
                if text.is_empty() {
                    let warning = "dropped invalid effect: empty notice text".to_string();
                    warn!(%warning, "plugin effect rejected");
                    out.warnings.push(warning);
                } else {
                    out.notices.push(ViewNotice { text, tone });
                }
            }
            ViewEffect::OpenUrl { url } => match validate_https_url(&url) {
                Ok(url) => out.open_urls.push(url),
                Err(reason) => {
                    let warning = format!("dropped invalid effect: open_url {reason}");
                    warn!(%warning, "plugin effect rejected");
                    out.warnings.push(warning);
                }
            },
            ViewEffect::RunInPane {
                argv,
                cwd,
                label,
                placement,
            } => match validate_run_in_pane(&argv, &cwd, &label, repo_root.as_deref()) {
                Ok((argv, cwd, label)) if has_pane_launch => {
                    out.run_in_pane.push(RunInPaneRequest {
                        argv,
                        cwd,
                        label,
                        placement,
                    });
                }
                Ok(_) => {
                    let warning =
                        "dropped invalid effect: run_in_pane requires the pane_launch capability"
                            .to_string();
                    warn!(%warning, "plugin effect rejected");
                    out.warnings.push(warning);
                }
                Err(reason) => {
                    let warning = format!("dropped invalid effect: run_in_pane {reason}");
                    warn!(%warning, "plugin effect rejected");
                    out.warnings.push(warning);
                }
            },
            ViewEffect::Refresh => out.refresh = true,
        }
    }
    out
}

fn validate_run_in_pane(
    argv: &[String],
    cwd: &str,
    label: &str,
    repo_root: Option<&Path>,
) -> Result<(Vec<String>, PathBuf, String), String> {
    if argv.is_empty() {
        return Err("argv must not be empty".to_string());
    }
    if argv.len() > MAX_PANE_ARGS {
        return Err(format!("argv exceeds {MAX_PANE_ARGS} arguments"));
    }
    for arg in argv {
        if arg.contains('\0') {
            return Err("argv contains NUL".to_string());
        }
        if arg.chars().count() > MAX_PANE_ARG_CHARS {
            return Err("argv argument too long".to_string());
        }
    }
    if argv[0].trim().is_empty() || argv[0].contains('\0') {
        return Err("empty program".to_string());
    }
    let Some(repo_root) = repo_root else {
        return Err("context has no repository root".to_string());
    };
    if cwd.contains('\0') {
        return Err("cwd contains NUL".to_string());
    }
    let cwd_path = std::fs::canonicalize(cwd).map_err(|error| format!("invalid cwd: {error}"))?;
    if !cwd_path.starts_with(repo_root) {
        return Err("cwd is outside the repository root".to_string());
    }
    if !cwd_path.is_dir() {
        return Err("cwd is not a directory".to_string());
    }
    let cleaned = crate::render::sanitize_plugin_text(label);
    let label = truncate_chars(cleaned.trim(), MAX_NOTICE_CHARS);
    let label = if label.is_empty() {
        "plugin".to_string()
    } else {
        label
    };
    Ok((argv.to_vec(), cwd_path, label))
}

/// Program used to open a URL with no shell involved.
pub fn url_opener() -> Option<&'static str> {
    #[cfg(target_os = "macos")]
    {
        Some("open")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Some("xdg-open")
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Open a validated https URL with the platform opener as an argv call. The
/// child is detached; failures are returned for a notice.
pub fn open_url(url: &str) -> Result<(), String> {
    let validated = validate_https_url(url)?;
    let program = url_opener().ok_or_else(|| "no URL opener on this platform".to_string())?;
    std::process::Command::new(program)
        .arg(&validated)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("could not open URL: {error}"))
}

/// Execute one validated `run_in_pane` effect through the panel's Rex
/// plumbing: `split` reuses the viewer launch path beside the panel, `tab`
/// reuses the history-resume tab path.
pub(crate) fn execute_run_in_pane(
    request: &RunInPaneRequest,
    session_id: Option<&str>,
    side: super::PanelSide,
) -> anyhow::Result<()> {
    use rex_explorer_plugin_api::view::PanePlacement;
    let session = session_id
        .filter(|id| !id.trim().is_empty())
        .map(str::to_string)
        .or_else(super::discover_session)
        .ok_or_else(|| anyhow::anyhow!("running a plugin pane needs a Rex session id"))?;
    match request.placement {
        PanePlacement::Split => {
            let own = super::own_block()
                .ok_or_else(|| anyhow::anyhow!("running a plugin pane needs the panel block"))?;
            let rex = super::resolve_rex_bin();
            super::viewer_bridge::launch_pane_split(
                &rex,
                &session,
                &own,
                side,
                &request.cwd,
                &request.label,
                &request.argv,
            )
            .map(|_| ())
            .ok_or_else(|| anyhow::anyhow!("could not open the plugin pane"))
        }
        PanePlacement::Tab => super::actions::open_command_tab(
            &request.argv,
            &request.cwd,
            &request.label,
            Some(&session),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rex_explorer_plugin_api::view::PanePlacement;
    use serde_json::json;

    fn context_with_repo(repo: &Path) -> ViewContext {
        ViewContext {
            cwd: Some(repo.display().to_string()),
            repo_root: Some(repo.display().to_string()),
            common_git_dir: None,
            branch: None,
            remotes: Vec::new(),
        }
    }

    #[test]
    fn https_url_validation_rejects_other_schemes_and_credentials() {
        assert_eq!(
            validate_https_url(" https://github.com/org/repo/pull/1 ").unwrap(),
            "https://github.com/org/repo/pull/1"
        );
        assert!(validate_https_url("HTTPS://Example.com/path").is_ok());
        for bad in [
            "http://example.com",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,hi",
            "https://",
            "https:///path",
            "https://user:secret@example.com/x",
            "https://example.com/a b",
            "https://example.com/\x1b[31m",
            "ftp://example.com",
            "",
        ] {
            assert!(
                validate_https_url(bad).is_err(),
                "url should be rejected: {bad:?}"
            );
        }
    }

    #[test]
    fn effects_validate_open_url_notice_refresh_and_drop_invalid() {
        let raw = vec![
            json!({ "type": "notice", "text": "merged \x1b[31mok\x1b[0m\u{202E}!", "tone": "ok" }),
            json!({ "type": "open_url", "url": "https://github.com/org/repo/pull/1" }),
            json!({ "type": "open_url", "url": "http://example.com" }),
            json!({ "type": "open_url", "url": "javascript:alert(1)" }),
            json!({ "type": "refresh" }),
            json!({ "type": "unknown_effect" }),
            json!({ "type": "notice", "text": "\x1b\u{202E}" }),
        ];
        let effects = validate_effects(&raw, false, &ViewContext::default());
        assert_eq!(
            effects.notices,
            vec![ViewNotice {
                text: "merged [31mok[0m!".to_string(),
                tone: ViewTone::Ok
            }]
        );
        assert_eq!(
            effects.open_urls,
            vec!["https://github.com/org/repo/pull/1".to_string()]
        );
        assert!(effects.refresh);
        assert_eq!(effects.warnings.len(), 4, "{:?}", effects.warnings);
        assert!(effects.run_in_pane.is_empty());
    }

    #[test]
    fn run_in_pane_requires_capability_and_cwd_inside_repo_root() {
        let repo = tempfile::tempdir().unwrap();
        let sub = repo.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let context = context_with_repo(repo.path());
        let good = json!({
            "type": "run_in_pane",
            "argv": ["sh", "-c", "echo hi; rm -rf /"],
            "cwd": sub,
            "label": "Test pane",
            "placement": "split"
        });

        // Missing capability: dropped with a warning.
        let denied = validate_effects(std::slice::from_ref(&good), false, &context);
        assert!(denied.run_in_pane.is_empty());
        assert_eq!(denied.warnings.len(), 1);
        assert!(denied.warnings[0].contains("pane_launch"));

        // With capability: accepted and argv kept intact as separate args.
        let allowed = validate_effects(std::slice::from_ref(&good), true, &context);
        assert_eq!(allowed.run_in_pane.len(), 1);
        let request = &allowed.run_in_pane[0];
        assert_eq!(request.argv, ["sh", "-c", "echo hi; rm -rf /"]);
        assert_eq!(request.cwd, std::fs::canonicalize(&sub).unwrap());
        assert_eq!(request.placement, PanePlacement::Split);
        assert_eq!(request.label, "Test pane");

        // cwd outside the repo root is rejected.
        let outside_effect = json!({
            "type": "run_in_pane",
            "argv": ["echo"],
            "cwd": outside.path(),
            "label": "x",
            "placement": "tab"
        });
        let rejected = validate_effects(&[outside_effect], true, &context);
        assert!(rejected.run_in_pane.is_empty());
        assert!(rejected.warnings[0].contains("outside"));
        // No repo root in context -> rejected.
        let rejected = validate_effects(std::slice::from_ref(&good), true, &ViewContext::default());
        assert!(rejected.run_in_pane.is_empty());
        assert!(rejected.warnings[0].contains("repository root"));

        // Bad argv and placement are rejected.
        for bad in [
            json!({ "type": "run_in_pane", "argv": [], "cwd": sub, "label": "x", "placement": "split" }),
            json!({ "type": "run_in_pane", "argv": ["a\0b"], "cwd": sub, "label": "x", "placement": "split" }),
            json!({ "type": "run_in_pane", "argv": ["echo"], "cwd": sub, "label": "x", "placement": "floating" }),
        ] {
            let rejected = validate_effects(&[bad], true, &context);
            assert!(rejected.run_in_pane.is_empty());
            assert!(!rejected.warnings.is_empty());
        }
    }

    #[test]
    fn action_result_message_is_sanitized_and_effects_collected() {
        let repo = tempfile::tempdir().unwrap();
        let result = json!({
            "message": "done \x1b[2J\u{2066}now",
            "effects": [
                { "type": "notice", "text": "second", "tone": "accent" },
                { "type": "refresh" }
            ]
        });
        let validated = validate_action_result(&result, false, &context_with_repo(repo.path()));
        assert_eq!(validated.notices[0].text, "done [2Jnow");
        assert_eq!(validated.notices[1].text, "second");
        assert!(validated.refresh);
        assert!(validated.warnings.is_empty());
    }

    #[test]
    fn sanitize_plugin_text_drops_controls_bidi_and_zero_width() {
        let dirty = "a\u{0000}b\u{001b}[31mc\u{007f}d\u{0085}e\u{202E}f\u{2066}g\u{200D}h\u{FEFF}i\u{2028}j\u{2029}k\u{061C}l\u{180E}m\u{FFF9}n\u{FFFA}o\u{FFFB}p";
        assert_eq!(
            crate::render::sanitize_plugin_text(dirty),
            "ab[31mcdefghijklmnop"
        );
    }

    #[test]
    fn split_launch_passes_plugin_argv_verbatim_as_separate_args() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("args.log");
        let rex = tmp.path().join("fake-rex");
        std::fs::write(
            &rex,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nprintf '{{\"block_ids\":[\"block:test\"]}}\\n'\n",
                log.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&rex).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&rex, perms).unwrap();
        let repo = tempfile::tempdir().unwrap();
        let argv = vec![
            "sh".to_string(),
            "-c".to_string(),
            "echo a b; touch should-not-run".to_string(),
        ];
        let block = super::super::viewer_bridge::launch_pane_split(
            rex.to_str().unwrap(),
            "session-1",
            "panel-block",
            super::super::PanelSide::Right,
            repo.path(),
            "My pane",
            &argv,
        );
        assert_eq!(block.as_deref(), Some("block:test"));
        let logged = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = logged.lines().collect();
        let dash = lines.iter().position(|line| *line == "--").unwrap();
        assert_eq!(&lines[dash + 1..dash + 4], argv.as_slice());
        assert_eq!(lines.len(), dash + 4, "nothing after the verbatim argv");
        assert!(lines.contains(&"-b") && lines.contains(&"panel-block"));
        assert!(lines.contains(&"--split") && lines.contains(&"left"));
        assert!(lines.contains(&"--label=My pane"), "{lines:?}");
        assert!(lines.contains(&"--shell=none"), "{lines:?}");
        assert!(
            !logged.contains("should-not-run;"),
            "argv is not shell-interpreted"
        );
    }

    #[test]
    fn url_opener_is_platform_opener_or_none() {
        #[cfg(target_os = "macos")]
        assert_eq!(url_opener(), Some("open"));
        #[cfg(all(unix, not(target_os = "macos")))]
        assert_eq!(url_opener(), Some("xdg-open"));
    }
}
