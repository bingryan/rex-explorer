//! `rex-explorer upgrade`: move an install.sh install to the newest
//! release. The counterpart of `uninstall` for the "keep it current"
//! half of the lifecycle.
//!
//! Only an install.sh layout can be upgraded in place — the symlinks
//! and the version-directory root are where `install_layout` says they
//! are, and the old version directories stay for rollback, exactly like
//! re-running the one-line installer. A source build or a `cargo
//! install` binary is refused with the one-liner to re-run instead.
//!
//! Downloads go through the system `curl` or `wget` and verification
//! through `sha256sum` / `shasum`, the same tools the installer
//! assumes, so the CLI gains no HTTP or TLS dependency. When GitHub's
//! API is unavailable the answer is the one-line installer, which has
//! its own redirect-probe fallbacks.

use anyhow::{Context, Result, bail};
use std::path::Path;
use std::process::Command;

use crate::setup;

const REPO: &str = "bingryan/rex-explorer";
const API_URL: &str = "https://api.github.com/repos/bingryan/rex-explorer/releases/latest";

/// The release tag the API reports, from its JSON. Pure for tests.
pub fn parse_latest_tag(json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    value
        .get("tag_name")
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

/// The release tarball suffix for a platform, or None when no prebuilt
/// release covers it. Pure for tests.
pub fn target_triple(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("Darwin", "arm64") => Some("aarch64-apple-darwin"),
        ("Darwin", "x86_64") => Some("x86_64-apple-darwin"),
        ("Linux", "x86_64") => Some("x86_64-unknown-linux-gnu"),
        _ => None,
    }
}

/// Run a command and return its stdout, or why it could not run.
fn cmd_out(cmd: &mut Command) -> Result<String> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let out = cmd
        .output()
        .with_context(|| format!("cannot run `{program}`"))?;
    if !out.status.success() {
        bail!("`{program}` exited with {}", out.status);
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Fetch a URL to stdout with the system curl or wget.
fn fetch_text(url: &str) -> Result<String> {
    if let Ok(text) = cmd_out(Command::new("curl").args(["-fsSL", url])) {
        return Ok(text);
    }
    if let Ok(text) = cmd_out(Command::new("wget").args(["-qO-", url])) {
        return Ok(text);
    }
    bail!("need `curl` or `wget` to talk to GitHub")
}

/// Download a URL to a file.
fn fetch_to(url: &str, dest: &Path) -> Result<()> {
    let curl = Command::new("curl")
        .args(["-fsSL", url, "-o"])
        .arg(dest)
        .output();
    if let Ok(out) = &curl
        && out.status.success()
    {
        return Ok(());
    }
    let wget = Command::new("wget")
        .args(["-q", url, "-O"])
        .arg(dest)
        .output();
    if let Ok(out) = &wget
        && out.status.success()
    {
        return Ok(());
    }
    bail!("cannot download {url} with either curl or wget");
}

/// The sha256 of a file, via the system checksummer.
fn sha256(path: &Path) -> Result<String> {
    for (tool, args) in [("sha256sum", vec![]), ("shasum", vec!["-a", "256"])] {
        let mut cmd = Command::new(tool);
        cmd.args(&args).arg(path);
        if let Ok(line) = cmd_out(&mut cmd)
            && let Some(hash) = line.split_whitespace().next()
        {
            return Ok(hash.to_string());
        }
    }
    bail!("need `sha256sum` or `shasum` to verify the tarball")
}

/// The expected hash for one file name, from a SHA256SUMS text. Binary
/// mode puts a `*` before the name; either style parses. Pure for tests.
pub fn expected_checksum(sums: &str, file: &str) -> Option<String> {
    sums.lines()
        .find(|line| {
            line.split_whitespace()
                .last()
                .is_some_and(|word| word.strip_prefix('*').unwrap_or(word) == file)
        })
        .and_then(|line| line.split_whitespace().next())
        .map(str::to_string)
}

/// Verify the tarball's build-provenance attestation with `gh`.
///
/// SHA256SUMS proves the bytes match what the release carries — but the
/// sums download from the same release, so anyone who can swap the
/// tarball can swap both. The attestation is signed by GitHub's workflow
/// identity over the artifact's digest, so it survives a tampered
/// release: it proves this tarball came out of this repo's release
/// workflow. `gh attestation verify` needs `gh` on PATH (the CLI gains
/// no HTTP dependency).
///
/// Degrades, never blocks, except on rejection: no `gh`, or a verifier
/// that cannot be reached (network, rate limit, auth) means one printed
/// line and the checksum stands. But a working verifier that *rejects*
/// the artifact is fatal — "no attestation matches this digest" outranks
/// a checksum both the tarball and its sums could have been crafted to
/// pass.
fn verify_attestation(tarball: &Path) -> Result<()> {
    let out = match Command::new("gh")
        .args([
            "attestation",
            "verify",
            &tarball.display().to_string(),
            "--repo",
            REPO,
        ])
        .output()
    {
        Ok(out) => out,
        Err(_) => {
            println!("no `gh` on PATH: skipping the release-attestation check (checksum verified)");
            return Ok(());
        }
    };
    if out.status.success() {
        println!("release attestation verified");
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if attestation_rejected(&detail) {
        bail!(
            "the release attestation for {} was rejected: {detail} — \
             the artifact may have been tampered with; re-run the install one-liner instead",
            tarball.display()
        );
    }
    println!(
        "warning: could not verify the release attestation ({detail}) — checksum verified; continuing"
    );
    Ok(())
}

/// Whether a failed `gh attestation verify` rejected the artifact (no
/// attestation matches its digest) or merely could not be asked (network,
/// rate limit, auth). Only the first is the upgrade's business. Pure.
pub fn attestation_rejected(detail: &str) -> bool {
    let detail = detail.to_ascii_lowercase();
    detail.contains("not found") || detail.contains("no attestations")
}

/// Point the bin-dir symlinks at a freshly unpacked version directory.
/// Only symlinks are replaced — a real file the user put in the bin dir
/// (cargo install, a copy) survives, same rule as uninstall.
fn relink(bin_dir: &Path, version_dir: &Path) -> Result<usize> {
    let mut relinked = 0;
    for binary in setup::BINARIES {
        let link = bin_dir.join(binary);
        let target = version_dir.join("bin").join(binary);
        if !target.is_file() {
            bail!(
                "{} is missing from the release; not relinking",
                target.display()
            );
        }
        if std::fs::symlink_metadata(&link)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            std::fs::remove_file(&link)
                .with_context(|| format!("cannot remove {}", link.display()))?;
            std::os::unix::fs::symlink(&target, &link).with_context(|| {
                format!("cannot link {} -> {}", link.display(), target.display())
            })?;
            relinked += 1;
        }
    }
    Ok(relinked)
}

/// Run the upgrade: check the latest release, and when it is newer,
/// download, verify, unpack, and relink. Old version directories stay.
/// With `from_post_install` set this is the freshly installed binary
/// completing an upgrade the pre-upgrade one started — only the
/// post-relink steps run (see `do_upgrade`'s exec handoff).
pub fn run(from_post_install: Option<&str>) -> Result<()> {
    let exe = std::env::current_exe().context("cannot tell which binary is running")?;
    let Some((bin_dir, root)) = setup::install_layout(&exe) else {
        // A dev build or a copy cannot upgrade itself — but it can be the
        // exec target of an upgrade, and the freshly installed binary
        // resolves through its own symlink. The post-install steps below
        // need neither the bin dir nor the layout check.
        if let Some(from) = from_post_install {
            let current = env!("CARGO_PKG_VERSION");
            return run_post_install(Path::new(""), from, current);
        }
        bail!(
            "this binary was not placed by install.sh (source build, cargo install, or a copy) \
— upgrade by re-running the install one-liner"
        );
    };

    let current = env!("CARGO_PKG_VERSION");
    if let Some(from) = from_post_install {
        return run_post_install(&root, from, current);
    }
    let os = cmd_out(Command::new("uname").arg("-s")).context("cannot detect the OS")?;
    let arch = cmd_out(Command::new("uname").arg("-m")).context("cannot detect the CPU")?;
    let Some(triple) = target_triple(&os, &arch) else {
        bail!(
            "no prebuilt release for {os} {arch}; build from source or re-run the install one-liner"
        );
    };

    let json = fetch_text(API_URL).context(
        "cannot ask GitHub for the latest release (rate limit?) — re-run the install one-liner",
    )?;
    let Some(tag) = parse_latest_tag(&json) else {
        bail!("GitHub's release report has no tag; re-run the install one-liner");
    };
    let latest = tag.trim_start_matches('v');
    if latest == current {
        println!("already up to date: {current} is the newest release");
        return Ok(());
    }

    let tarball = format!("rex-explorer-{latest}-{triple}.tar.gz");
    let base = format!("https://github.com/{REPO}/releases/download/{tag}");
    let tmp = std::env::temp_dir().join(format!(
        "rex-explorer-upgrade-{}-{}",
        std::process::id(),
        chrono::Local::now().format("%Y%m%d%H%M%S")
    ));
    std::fs::create_dir_all(&tmp).with_context(|| format!("cannot create {}", tmp.display()))?;

    let result = do_upgrade(&bin_dir, &root, &base, &tarball, &tmp, current, latest);
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

/// The download-verify-unpack-relink pass, split from `run` so the temp
/// directory is cleaned whether it succeeds or fails.
fn do_upgrade(
    bin_dir: &Path,
    root: &Path,
    base: &str,
    tarball: &str,
    tmp: &Path,
    current: &str,
    latest: &str,
) -> Result<()> {
    println!("downloading {tarball}");
    fetch_to(&format!("{base}/SHA256SUMS"), &tmp.join("SHA256SUMS"))?;
    fetch_to(&format!("{base}/{tarball}"), &tmp.join(tarball))?;

    let sums = std::fs::read_to_string(tmp.join("SHA256SUMS")).context("cannot read SHA256SUMS")?;
    let Some(expected) = expected_checksum(&sums, tarball) else {
        bail!("{tarball} is not listed in the release's SHA256SUMS");
    };
    let actual = sha256(&tmp.join(tarball))?;
    if actual != expected {
        bail!("checksum mismatch for {tarball} (want {expected}, got {actual})");
    }
    println!("checksum ok");
    verify_attestation(&tmp.join(tarball))?;

    // Unpack flattened into the new version directory (the tarball's
    // root is one level of rex-explorer-<version>-<target>/).
    let dest = root.join(format!("v{latest}"));
    if dest.exists() {
        std::fs::remove_dir_all(&dest)
            .with_context(|| format!("cannot clear {}", dest.display()))?;
    }
    std::fs::create_dir_all(&dest).with_context(|| format!("cannot create {}", dest.display()))?;
    let status = Command::new("tar")
        .arg("-xzf")
        .arg(tmp.join(tarball))
        .arg("-C")
        .arg(&dest)
        .arg("--strip-components=1")
        .status()
        .context("cannot run `tar`")?;
    if !status.success() {
        bail!("`tar` exited with {status}");
    }

    let relinked = relink(bin_dir, &dest)?;
    println!(
        "upgraded {current} -> {latest} ({relinked} symlink(s) now point at {})",
        dest.display()
    );
    println!(
        "previous version directories under {} are kept for rollback",
        root.display()
    );
    // Hand the post-relink steps to the new binary: it runs with the
    // rewire and respawn of *its* release, not this one — the old binary's
    // versions of those steps are exactly what made first crossings need
    // manual fixes. When it cannot run at all, fall back to this binary's
    // steps with the manual hints; either way the binaries are swapped.
    let new_binary = dest.join("bin").join("rex-explorer");
    match Command::new(&new_binary)
        .args(["upgrade", "--post-install", current])
        .status()
    {
        Ok(status) if status.success() => {}
        Ok(status) => println!(
            "warning: the new binary exited with {status} during post-install — run `rex-explorer doctor`"
        ),
        Err(e) => {
            println!(
                "warning: cannot exec the new binary for post-install ({e}) — completing the post-install with this binary"
            );
            rewire_adapter(root, current, latest);
            respawn_panels(root);
        }
    }
    println!("check the result with `rex-explorer doctor`");
    Ok(())
}

/// The post-relink half of an upgrade, run by the freshly installed binary
/// (see `do_upgrade`'s handoff). `from` is the version being upgraded
/// from; the rewire rewrites `v<from>` wiring to this release, and the
/// respawn restarts the panels on it. `from == current` means this
/// binary already handled everything (or the handoff raced a second
/// upgrade) — a no-op, not an error.
fn run_post_install(root: &Path, from: &str, current: &str) -> Result<()> {
    if from == current {
        return Ok(());
    }
    println!("completing the upgrade to {current} in the new binary");
    rewire_adapter(root, from, current);
    respawn_panels(root);
    println!("check the result with `rex-explorer doctor`");
    Ok(())
}

/// The sessions a respawn must cover: every session whose block list names
/// at least one panel block. Pure for tests.
pub fn sessions_to_respawn(
    session_ids: &[String],
    panels_by_session: &std::collections::HashSet<String>,
) -> Vec<String> {
    session_ids
        .iter()
        .filter(|sid| panels_by_session.contains(*sid))
        .cloned()
        .collect()
}

/// A pid's argv names an installed binary (or does not): a dev build or a
/// hand-copied panel is not ours to kill — the respawn has no way to
/// recreate it, and a `target/debug` pane left dead would strand the
/// session's own debugging. Pure for tests.
pub fn is_installed_panel_argv(argv: &str, root: &Path) -> bool {
    let words: Vec<&str> = argv.split_whitespace().collect();
    let Some(binary) = words.first() else {
        return false;
    };
    std::path::Path::new(binary).starts_with(root)
}

/// Restart the panels the relink just orphaned so they run the new binary.
///
/// Scope discipline — only what the respawn can put back gets taken down:
///
/// - A pid is killed only when its argv names a binary under the install
///   root (a dev build or a copy is left running, with a line saying so)
///   *and* its session's block list could be read and names a panel block.
///   A session whose block list could not be read is skipped whole: the
///   respawn cannot know what it would be killing.
/// - One `rex do explorer_panel` per affected session recreates one panel;
///   with `panel_tabs` the running `--ensure-tabs` backfill fills the rest,
///   without it the toggle's find-first semantics only ever want one.
/// - Waiting for a killed panel's pane to close is bounded per session: a
///   pane that never closes gets the manual fallback, not a toggle that
///   would hide or move the half-dead block instead of creating.
///
/// The reload must precede the recreate: the config the server just
/// re-read is what the new panel runs, and `rewire_adapter` just pointed
/// it at the new version directory. Needs Rex reachable the whole way;
/// every failure prints and keeps the panels running instead of failing
/// the upgrade — the binaries are already swapped.
fn respawn_panels(root: &Path) {
    let panels = match crate::doctor::panel_processes() {
        Ok(panels) if panels.is_empty() => return,
        Ok(panels) => panels,
        Err(e) => {
            println!(
                "can't check for running panels ({e}); after `rex config reload`, toggle `explorer_panel` so panels respawn on the new binary"
            );
            return;
        }
    };
    let Some(sessions) = rex_sessions() else {
        println!(
            "can't ask Rex for its sessions; {} panel(s) left running — after `rex config reload`, toggle `explorer_panel`",
            panels.len()
        );
        return;
    };
    let mut panels_by_session = std::collections::HashSet::new();
    let mut unreadable: Vec<String> = Vec::new();
    for session_id in &sessions {
        match crate::doctor::rex_stdout(&["block", "ls", "-s", session_id, "--json"]) {
            Ok(text) if !crate::doctor::parse_panel_blocks(&text, session_id).is_empty() => {
                panels_by_session.insert(session_id.clone());
            }
            Ok(_) => {}
            Err(e) => unreadable.push(format!("{session_id} ({e})")),
        }
    }
    if !unreadable.is_empty() {
        println!(
            "can't read the block list for: {} — panels there are left running; toggle `explorer_panel` in those sessions after the upgrade",
            unreadable.join(", ")
        );
    }
    let affected = sessions_to_respawn(&sessions, &panels_by_session);
    let kill: Vec<&crate::doctor::PanelProcess> = panels
        .iter()
        .filter(|p| {
            if !is_installed_panel_argv(&p.argv, root) {
                println!(
                    "left alone (not a binary under {}): pid {} {}",
                    root.display(),
                    p.pid,
                    p.argv
                );
                return false;
            }
            true
        })
        .collect();
    if affected.is_empty() {
        println!(
            "no session with a panel block to restart; {} installed panel process(es) left running",
            kill.len()
        );
        return;
    }
    // The reload has to work for the recreated panels to run the new
    // binary when the config names the version directory; without it the
    // respawn would only reproduce the old release, so keep the panels
    // running and tell the user. `--json`: rex_stdout parses a JSON reply,
    // and the plain form prints bare `generation: N`.
    if let Err(e) = crate::doctor::rex_stdout(&["config", "reload", "--json"]) {
        println!(
            "can't reload Rex config ({e}); panels left running — run `rex config reload`, then toggle `explorer_panel`"
        );
        return;
    }
    let pids: Vec<String> = kill.iter().map(|p| p.pid.to_string()).collect();
    let _ = Command::new("kill").args(&pids).status();
    let mut respawned = 0usize;
    for session_id in &affected {
        // Panes close asynchronously; wait for this session's blocks to
        // vanish so the toggle takes create, not hide/move on a half-dead
        // block. A pane that does not close in time gets the fallback,
        // never a blind toggle.
        let mut closed = false;
        for _ in 0..30 {
            let left = crate::doctor::rex_stdout(&["block", "ls", "-s", session_id, "--json"])
                .map(|text| !crate::doctor::parse_panel_blocks(&text, session_id).is_empty())
                .unwrap_or(true);
            if !left {
                closed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if !closed {
            println!(
                "a panel pane in {session_id} did not close in time — toggle `explorer_panel` in that session"
            );
            continue;
        }
        let mut done = false;
        for attempt in 0..2 {
            match crate::doctor::rex_stdout(&["do", "explorer_panel", "-s", session_id]) {
                Ok(_) => {
                    done = true;
                    break;
                }
                Err(e) if attempt == 0 => {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    let _ = e;
                }
                Err(e) => println!(
                    "can't respawn the panel in {session_id}: {e} — toggle `explorer_panel` in that session"
                ),
            }
        }
        respawned += done as usize;
    }
    println!(
        "restarted {respawned} of {} killed panel(s) across {} session(s) on the new binary",
        kill.len(),
        affected.len()
    );
}

/// The session ids Rex reports, or None when it cannot be asked. A session
/// list that is not JSON is None too: guessing sessions would respawn
/// panels into sessions that never had one.
fn rex_sessions() -> Option<Vec<String>> {
    let text = crate::doctor::rex_stdout(&["session", "ls", "--json"]).ok()?;
    crate::doctor::parse_session_ids(&text).ok()
}

/// Point the Rex adapter's version-directory wiring at the new release.
///
/// `setup` prefers recording the stable `~/.local/bin` symlink, which
/// `relink` already re-points; but a config may instead name the version
/// directory directly (an older install, a hand-written block). Those lines
/// survive an upgrade still naming `v<current>`, and because the old
/// directory is kept for rollback the path stays alive — so `setup` reports
/// "another binary" and every panel Rex spawns keeps running the old
/// release. Rewrite only occurrences of the old version directory under
/// our own install root, adapter block or hand-written: a line naming
/// `<root>/v<current>/` is wiring this tool owns. A failure is reported,
/// not fatal: the binaries are already upgraded, and the wiring is one
/// `rex config reload` away once the user fixes it.
fn rewire_adapter(root: &Path, current: &str, latest: &str) {
    let rewired = (|| -> Result<bool> {
        let init = setup::init_lua_path()?;
        if !init.is_file() {
            return Ok(false);
        }
        let text = std::fs::read_to_string(&init)
            .with_context(|| format!("cannot read {}", init.display()))?;
        if !setup::adapter_present(&text) {
            return Ok(false);
        }
        let old_dir = format!("{}/v{current}", root.display());
        let new_dir = format!("{}/v{latest}", root.display());
        let Some(rewritten) = rewire_text(&text, &old_dir, &new_dir) else {
            return Ok(false);
        };
        let backup = setup::backup_file(&init)?;
        std::fs::write(&init, rewritten)
            .with_context(|| format!("cannot write {}", init.display()))?;
        println!(
            "rewired the Rex adapter in {}: v{current} -> v{latest}",
            init.display()
        );
        println!("backup: {}", backup.display());
        Ok(true)
    })();
    match rewired {
        Ok(true) => {
            // respawn_panels, which runs right after, reloads the config and
            // restarts the panels itself; nothing left for the user to do.
        }
        Ok(false) => {
            println!(
                "the Rex adapter wiring was left alone (it does not name v{current} directly)"
            );
        }
        Err(e) => {
            println!(
                "warning: the binaries are upgraded but the Rex adapter was not rewired: {e:#}"
            );
            println!(
                "reload picks the new version only after the wiring names it — see `rex-explorer doctor`"
            );
        }
    }
}

/// Replace every whole-path occurrence of the old version directory with
/// the new one. `None` when the text never names it. A boundary check
/// keeps a longer version (`v0.2.9` inside `v0.2.91`) from being mangled.
fn rewire_text(text: &str, old_dir: &str, new_dir: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut found = false;
    let mut rest = text;
    while let Some(at) = rest.find(old_dir) {
        let after = &rest[at + old_dir.len()..];
        let whole = after
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric() && c != '.' && c != '-');
        out.push_str(&rest[..at]);
        if whole {
            out.push_str(new_dir);
            found = true;
        } else {
            out.push_str(old_dir);
        }
        rest = after;
    }
    out.push_str(rest);
    found.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn respawn_covers_only_sessions_that_have_panel_blocks() {
        let session_a = "session:a".to_string();
        let session_b = "session:b".to_string();
        let session_c = "session:c".to_string();
        let mut panels_by_session = std::collections::HashSet::new();
        panels_by_session.insert(session_a.clone());
        let sessions = vec![session_a.clone(), session_b, session_c];
        // Only A has a panel block; an absent entry (B, C) is "never had
        // one" — guessing otherwise would spawn panels into sessions the
        // user left bare.
        assert_eq!(
            sessions_to_respawn(&sessions, &panels_by_session),
            vec![session_a.clone()]
        );
    }

    #[test]
    fn only_binaries_under_the_install_root_get_killed() {
        let root = std::path::Path::new("/Users/x/.local/share/rex-explorer");
        let installed =
            "/Users/x/.local/share/rex-explorer/v0.2.14/bin/rex-explorer panel --refresh 5";
        let dev = "/Users/x/VScode/rex-workspace/rex-explorer/target/debug/rex-explorer panel --refresh 1";
        let symlinked = "rex-explorer panel --refresh 5";
        assert!(is_installed_panel_argv(installed, root));
        // A dev build is the user's own pane to manage; killing it would
        // strand a debugging session the respawn cannot put back.
        assert!(!is_installed_panel_argv(dev, root));
        // A bare argv means `ps` gave no path — cannot prove it is ours,
        // so it stays running.
        assert!(!is_installed_panel_argv(symlinked, root));
        assert!(!is_installed_panel_argv("", root));
    }

    #[test]
    fn attestation_rejection_is_only_a_missing_digest() {
        // The live 404 gh prints for a digest with no attestation.
        assert!(attestation_rejected(
            "Error: HTTP 404: Not Found (https://api.github.com/.../attestations/sha256:...)"
        ));
        assert!(attestation_rejected(
            "no attestations found for the artifact"
        ));
        // A verifier that could not be asked is a warning, not a rejection.
        assert!(!attestation_rejected("Error: rate limit exceeded"));
        assert!(!attestation_rejected("connection refused"));
        assert!(!attestation_rejected(""));
    }

    #[test]
    fn latest_tag_comes_from_the_report_and_missing_fields_are_none() {
        let json = r#"{"tag_name": "v0.2.0", "name": "rex-explorer 0.2.0"}"#;
        assert_eq!(parse_latest_tag(json).as_deref(), Some("v0.2.0"));
        assert_eq!(parse_latest_tag(r#"{"name": "no tag"}"#), None);
        assert_eq!(parse_latest_tag("not json"), None);
    }

    #[test]
    fn triples_cover_exactly_the_prebuilt_releases() {
        assert_eq!(
            target_triple("Darwin", "arm64"),
            Some("aarch64-apple-darwin")
        );
        assert_eq!(
            target_triple("Darwin", "x86_64"),
            Some("x86_64-apple-darwin")
        );
        assert_eq!(
            target_triple("Linux", "x86_64"),
            Some("x86_64-unknown-linux-gnu")
        );
        assert_eq!(
            target_triple("Linux", "arm64"),
            None,
            "no prebuilt Linux arm64 yet"
        );
        assert_eq!(target_triple("Windows", "x86_64"), None);
    }

    #[test]
    fn checksum_lookup_matches_the_last_word_and_tolerates_spacing() {
        let sums = "abc123  rex-explorer-0.2.0-x86_64.tar.gz\ndef456  *rex-explorer-0.2.0-aarch64-apple-darwin.tar.gz\n";
        assert_eq!(
            expected_checksum(sums, "rex-explorer-0.2.0-x86_64.tar.gz").as_deref(),
            Some("abc123")
        );
        assert_eq!(
            expected_checksum(sums, "rex-explorer-0.2.0-aarch64-apple-darwin.tar.gz").as_deref(),
            Some("def456")
        );
        assert_eq!(expected_checksum(sums, "missing.tar.gz"), None);
    }

    #[test]
    fn relink_moves_symlinks_and_leaves_real_files_alone() {
        let dir = std::env::temp_dir().join(format!(
            "rex-upgrade-test-{}",
            std::process::id() as u128 * 1_000_000 + 17
        ));
        std::fs::create_dir_all(dir.join("bin_new/bin")).unwrap();
        std::fs::create_dir_all(dir.join("bin_old/bin")).unwrap();
        for name in setup::BINARIES {
            std::fs::write(dir.join("bin_new/bin").join(name), b"new").unwrap();
            std::fs::write(dir.join("bin_old/bin").join(name), b"old").unwrap();
        }
        // A symlink we placed: gets re-pointed.
        let link = dir.join("rex-explorer");
        std::os::unix::fs::symlink(dir.join("bin_old/bin/rex-explorer"), &link).unwrap();
        // A real file the user placed: untouched.
        let own = dir.join("rex-explorer-plugin-example");
        std::fs::write(&own, b"mine").unwrap();

        let relinked = relink(&dir, &dir.join("bin_new")).unwrap();
        assert_eq!(relinked, 1);
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            dir.join("bin_new/bin/rex-explorer")
        );
        assert_eq!(std::fs::read_to_string(&own).unwrap(), "mine");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn relink_refuses_a_release_without_the_cli_binary() {
        let dir = std::env::temp_dir().join(format!(
            "rex-upgrade-test-{}",
            std::process::id() as u128 * 1_000_000 + 19
        ));
        std::fs::create_dir_all(dir.join("empty/bin")).unwrap();
        let link = dir.join("rex-explorer");
        std::os::unix::fs::symlink(dir.join("empty/bin/rex-explorer"), &link).unwrap();
        assert!(relink(&dir, &dir.join("empty")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rewire_text_swaps_whole_version_paths_and_keeps_longer_versions() {
        let old = "/root/rex-explorer/v0.2.9";
        let text = concat!(
            "package.path = \"/root/rex-explorer/v0.2.9/lua/?.lua;\" .. package.path\n",
            "command = \"/root/rex-explorer/v0.2.9/bin/rex-explorer\",\n",
            "-- unrelated: /root/rex-explorer/v0.2.91/bin/x\n",
        );
        assert_eq!(
            rewire_text(text, old, "/root/rex-explorer/v0.2.11").as_deref(),
            Some(concat!(
                "package.path = \"/root/rex-explorer/v0.2.11/lua/?.lua;\" .. package.path\n",
                "command = \"/root/rex-explorer/v0.2.11/bin/rex-explorer\",\n",
                "-- unrelated: /root/rex-explorer/v0.2.91/bin/x\n",
            ))
        );
    }

    #[test]
    fn rewire_text_rejects_partial_and_absent_matches() {
        // A longer version shares the prefix; it must not be rewritten.
        let text = "command = \"/root/rex-explorer/v0.2.93/bin/rex-explorer\"";
        assert_eq!(rewire_text(text, "/root/rex-explorer/v0.2.9", "/n"), None);
        // Never named at all.
        assert_eq!(
            rewire_text("plain config", "/root/rex-explorer/v0.2.9", "/n"),
            None
        );
    }
}
