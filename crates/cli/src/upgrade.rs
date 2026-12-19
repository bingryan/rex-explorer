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
pub fn run() -> Result<()> {
    let exe = std::env::current_exe().context("cannot tell which binary is running")?;
    let Some((bin_dir, root)) = setup::install_layout(&exe) else {
        bail!(
            "this binary was not placed by install.sh (source build, cargo install, or a copy) \
— upgrade by re-running the install one-liner"
        );
    };

    let current = env!("CARGO_PKG_VERSION");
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
    rewire_adapter(root, current, latest);
    respawn_panels();
    println!("check the result with `rex-explorer doctor`");
    Ok(())
}

/// The sessions a respawn must cover: every session whose block list names
/// at least one panel block. Pure for tests.
pub fn sessions_to_respawn(
    session_ids: &[String],
    blocks_by_session: &std::collections::HashMap<String, Vec<crate::doctor::PanelBlock>>,
) -> Vec<String> {
    session_ids
        .iter()
        .filter(|sid| {
            blocks_by_session
                .get(*sid)
                .is_some_and(|blocks| !blocks.is_empty())
        })
        .cloned()
        .collect()
}

/// Restart the panels the relink just orphaned so they run the new binary.
///
/// Every `rex-explorer panel` process alive at this moment was started
/// before the relink, so it runs a pre-upgrade release. Killing the process
/// lets Rex close the pane (live-verified: the block disappears, nothing
/// is orphaned), which puts each affected session on the toggle's
/// no-panel → create path; `rex do explorer_panel -s <session>` then
/// recreates it with the adapter's recorded command — which
/// `rewire_adapter` just pointed at the new version directory, and the
/// `config reload` makes the running server re-read.
///
/// Needs Rex reachable the whole way: without it there is no respawn, so
/// the panels are left running and the manual hint stands. Best effort —
/// the binaries are already swapped, so every failure here prints instead
/// of failing the upgrade.
fn respawn_panels() {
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
    let mut blocks_by_session = std::collections::HashMap::new();
    for session_id in &sessions {
        if let Ok(text) = crate::doctor::rex_stdout(&["block", "ls", "-s", session_id, "--json"]) {
            let blocks = crate::doctor::parse_panel_blocks(&text, session_id);
            if !blocks.is_empty() {
                blocks_by_session.insert(session_id.clone(), blocks);
            }
        }
    }
    let affected = sessions_to_respawn(&sessions, &blocks_by_session);
    // The reload has to work for the recreated panels to run the new
    // binary when the config names the version directory; without it the
    // respawn would only reproduce the old release, so keep the panels
    // running and tell the user.
    if let Err(e) = crate::doctor::rex_stdout(&["config", "reload"]) {
        println!(
            "can't reload Rex config ({e}); panels left running — run `rex config reload`, then toggle `explorer_panel`"
        );
        return;
    }
    let pids: Vec<String> = panels.iter().map(|p| p.pid.to_string()).collect();
    let _ = Command::new("kill").args(&pids).status();
    // Panes close asynchronously; wait for the blocks to vanish so the
    // toggle takes create, not hide/move on a half-dead block.
    for _ in 0..30 {
        let panels_left = affected.iter().any(|session_id| {
            crate::doctor::rex_stdout(&["block", "ls", "-s", session_id, "--json"])
                .map(|text| !crate::doctor::parse_panel_blocks(&text, session_id).is_empty())
                .unwrap_or(true)
        });
        if !panels_left {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let mut respawned = 0usize;
    for session_id in &affected {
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
        "restarted {respawned} of {} panel(s) across {} session(s) on the new binary",
        panels.len(),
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
        let block = |sid: &str| crate::doctor::PanelBlock {
            block_id: "block:1".to_string(),
            session_id: sid.to_string(),
            label: "rex-explorer panel".to_string(),
        };
        let mut blocks = std::collections::HashMap::new();
        blocks.insert(session_a.clone(), vec![block(&session_a)]);
        blocks.insert(session_b.clone(), Vec::new());
        let sessions = vec![session_a.clone(), session_b, session_c];
        // Only A has a panel block; an empty list (B) and an absent entry
        // (C) are both "never had one" — guessing otherwise would spawn
        // panels into sessions the user left bare.
        assert_eq!(
            sessions_to_respawn(&sessions, &blocks),
            vec![session_a.clone()]
        );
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
