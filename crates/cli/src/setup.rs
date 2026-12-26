//! `rex-explorer setup`: wire the Lua adapter into Rex's init.lua.
//!
//! The one-line installer deliberately never touches the user's Rex
//! config; this command is the sanctioned way to add the adapter block.
//! It is idempotent in the way that matters: a config whose recorded
//! `command` is this binary is left alone, while one whose `command` has
//! died — a source build `cargo clean` removed, a version directory an
//! upgrade replaced — is rewritten instead of being declared "already
//! configured" with a path that resolves to nothing. It backs the file up
//! before the first write of either kind.
//!
//! Detection follows doctor's rule: asking Rex (`rex config check`) is
//! authoritative for the file it read; `~/.config/rex/init.lua` is only
//! the fallback when Rex cannot be asked.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

/// The comment marker that fences the block this command appends, so a
/// human can find and remove it as a unit.
const MARKER: &str = "-- rex-explorer (added by `rex-explorer setup`)";

/// The init.lua Rex read, per `rex config check --json`, or the fallback
/// path when Rex cannot be asked. `upgrade`'s adapter rewire resolves the
/// same file so the two commands can never disagree about the target.
pub(crate) fn init_lua_path() -> Result<PathBuf> {
    if let Ok((path, _)) = crate::doctor::rex_config()
        && !path.is_empty()
    {
        return Ok(PathBuf::from(path));
    }
    let home =
        std::env::var_os("HOME").context("HOME is not set; pass the config path manually")?;
    Ok(Path::new(&home).join(".config/rex/init.lua"))
}

/// Where the adapter block's `package.path` should point. Walk up from the
/// running binary: an installed layout puts the binary in
/// `<version>/bin/` with `<version>/lua/` beside it; a source build puts
/// it in `target/release/` with the checkout's `lua/` two levels up.
pub fn detect_lua_dir(exe: &Path) -> Option<PathBuf> {
    let exe = std::fs::canonicalize(exe).ok()?;
    let exe_dir = exe.parent()?;
    for ancestor in exe_dir.ancestors().take(4) {
        let candidate = ancestor.join("lua/rex-explorer/init.lua");
        if candidate.is_file() {
            return Some(ancestor.join("lua"));
        }
    }
    None
}

/// The file's text without its comment halves: the reading rule behind
/// every config question — `adapter_present`, `configured_command`, and
/// doctor's reads of the same file. A `--` inside a Lua string loses the
/// rest of that line too; a pre-existing trade this code never questions.
pub(crate) fn stripped_text(text: &str) -> String {
    text.lines()
        .map(|line| line.split("--").next().unwrap_or("").to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether a config already loads the module. Comments do not count, and
/// either quote style does — the same reading rule as doctor's
/// `panel_tabs_enabled`. A mention inside a Lua *string* also counts
/// (false positive, harmless: the safe outcome is "leave the file
/// alone", and a config that prints the require line is contrived).
pub fn adapter_present(text: &str) -> bool {
    let stripped = stripped_text(text);
    stripped.contains("require(\"rex-explorer\")") || stripped.contains("require('rex-explorer')")
}

/// The `command = "..."` (or `'...'`) path an adapter block records, if
/// the config has one. The first match wins: setup writes one block, and a
/// `command` anywhere else in a hand-written config is the human's own.
pub fn configured_command(text: &str) -> Option<String> {
    let stripped = stripped_text(text);
    let mut rest = stripped.as_str();
    while let Some(at) = rest.find("command") {
        let after_id = &rest[at + "command".len()..];
        // An identifier that merely starts with "command" (`commands =`)
        // is not the option; keep scanning from after it.
        if after_id
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            rest = after_id;
            continue;
        }
        let Some(after_eq) = after_id.trim_start().strip_prefix('=') else {
            rest = after_id;
            continue;
        };
        let after_eq = after_eq.trim_start();
        let quote = after_eq.chars().next()?;
        if quote != '"' && quote != '\'' {
            rest = after_eq;
            continue;
        }
        let inner = &after_eq[quote.len_utf8()..];
        // An unterminated string: no sane next match, stop here.
        return inner.find(quote).map(|end| inner[..end].to_string());
    }
    None
}

/// Whether two paths name the same file: canonicalized when both resolve,
/// so the ~/.local/bin symlink setup prefers and the versioned binary it
/// points at count as the same wiring.
fn same_binary(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        // A path that cannot be resolved cannot be compared: report a
        // mismatch and let the caller say what that means.
        _ => false,
    }
}

/// What `run` owes a config that already loads the module.
#[derive(Debug, PartialEq, Eq)]
enum AdapterState {
    /// No adapter at all: append the block.
    Missing,
    /// The recorded `command` is this binary (or the adapter resolves the
    /// binary another way): the wiring is current, leave the file alone.
    Current,
    /// The recorded `command` is a different, existing binary: possibly
    /// on purpose (a stable install wired up while a dev build runs), so
    /// say so and leave the file alone.
    Other(String),
    /// The recorded `command` is gone — what `cargo clean`, an upgrade,
    /// or a moved checkout leaves behind, and the state every pane Rex
    /// spawns from the config then dies on.
    Gone(String),
}

/// Decide, from the config's text and the running binary. Pure, so the
/// decisions are asserted in tests without a Rex install.
fn adapter_state(text: &str, exe: &Path) -> AdapterState {
    if !adapter_present(text) {
        return AdapterState::Missing;
    }
    // No `command` recorded: the adapter falls back to the PATH name, and
    // there is no path here to go stale.
    let Some(configured) = configured_command(text) else {
        return AdapterState::Current;
    };
    let configured_path = Path::new(&configured);
    if !configured_path.exists() {
        return AdapterState::Gone(configured);
    }
    if same_binary(configured_path, exe) {
        return AdapterState::Current;
    }
    AdapterState::Other(configured)
}

/// The block appended to init.lua. Kept as one pure function so the exact
/// bytes a user ends up with are asserted in a test.
pub fn adapter_block(lua_dir: &Path, bin: &Path) -> String {
    let lua = lua_dir.display();
    let bin = bin.display();
    format!(
        r#"
{MARKER}
package.path = "{lua}/?.lua;{lua}/?/init.lua;" .. package.path

require("rex-explorer").setup({{
  command = "{bin}",
  panel_tabs = true,
}})
"#
    )
}

/// Copy a file to `<name>.bak.<timestamp>` beside it and return the backup
/// path. Split out so `apply_block` and the removal path back up the same
/// way; `upgrade`'s adapter rewire backs up through it too.
pub(crate) fn backup_file(path: &Path) -> Result<PathBuf> {
    let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
    let target = path.with_file_name(format!(
        "{}.bak.{}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        stamp
    ));
    std::fs::copy(path, &target)
        .with_context(|| format!("cannot back up {} to {}", path.display(), target.display()))?;
    Ok(target)
}

/// Append the adapter block, backing the file up first. Split from `run`
/// so the write path is testable without a Rex install.
pub fn apply_block(path: &Path, block: &str) -> Result<PathBuf> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    let mut backup = None;
    if path.is_file() {
        backup = Some(backup_file(path)?);
    }
    let mut text = String::new();
    if path.is_file() {
        text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        if !text.ends_with('\n') {
            text.push('\n');
        }
    }
    std::fs::write(path, text + block)
        .with_context(|| format!("cannot write {}", path.display()))?;
    Ok(backup.unwrap_or_else(|| PathBuf::from("(new file)")))
}

/// Replace the block setup wrote in a config whose recorded command died:
/// back the file up, swap the block, leave every other line byte-identical.
/// Split from `run` so the write path is testable without a Rex install.
///
/// `Err` — the block is not setup's (no marker, or a broken one): a
/// hand-written config is the human's and stays theirs.
fn rewrite_block(path: &Path, text: &str, block: &str) -> Result<PathBuf> {
    let Some(base) = strip_block(text).map_err(anyhow::Error::msg)? else {
        bail!(
            "no setup-written adapter block in {} (a hand-written block is not rewritten)",
            path.display()
        );
    };
    let backup = backup_file(path)?;
    let mut new_text = base;
    if !new_text.ends_with('\n') {
        new_text.push('\n');
    }
    std::fs::write(path, new_text + block)
        .with_context(|| format!("cannot write {}", path.display()))?;
    Ok(backup)
}

/// A cargo build's output: the binary sits in `target/<profile>/`, which
/// `cargo clean` deletes. install.sh's symlinks and `cargo install`'s bin
/// dir survive a clean, so only this shape warns.
fn is_source_build(exe: &Path) -> bool {
    let components: Vec<_> = exe.components().map(|c| c.as_os_str()).collect();
    components
        .windows(2)
        .any(|pair| pair[0] == "target" && (pair[1] == "release" || pair[1] == "debug"))
}

/// Say it when the wiring this command just recorded points at a path
/// that dies with the next clean: the warning is the difference between
/// "my sidebar broke after a rebuild" and knowing why.
fn warn_if_source_build(exe: &Path) {
    if install_layout(exe).is_none() && is_source_build(exe) {
        println!(
            "warning: {} is a cargo build path; `cargo clean` removes it, and the config dies with it",
            exe.display()
        );
        println!(
            "for a stable path, install with scripts/install.sh and run setup from the installed binary"
        );
    }
}

/// Remove the block this command appends: everything from the `MARKER` line
/// through the block's closing `})` line, plus the blank line `apply_block`
/// put before the marker. Pure so the exact surgery is asserted in a test.
///
/// `Ok(None)` — no marker, nothing to do. `Err` — marker found but the
/// block end is not where `adapter_block` puts it; the file is left alone
/// for a human rather than guessed at.
pub fn strip_block(text: &str) -> std::result::Result<Option<String>, String> {
    let lines: Vec<&str> = text.split('\n').collect();
    let Some(marker_at) = lines.iter().position(|l| l.trim() == MARKER) else {
        return Ok(None);
    };
    let end_at = lines[marker_at..]
        .iter()
        .position(|l| l.trim() == "})")
        .map(|i| marker_at + i)
        .ok_or_else(|| {
            "the adapter block's marker is present but its closing `})` is not; remove the block by hand".to_string()
        })?;
    let mut kept: Vec<&str> = lines[..marker_at].to_vec();
    // Drop the one blank separator line `adapter_block` adds before the
    // marker, when there is one to drop.
    if kept.last().is_some_and(|l| l.trim().is_empty()) {
        kept.pop();
    }
    kept.extend_from_slice(&lines[end_at + 1..]);
    let mut out = kept.join("\n");
    if text.ends_with('\n') && !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(Some(out))
}

/// The binaries install.sh links into the bin dir.
pub(crate) const BINARIES: &[&str] = &[
    "rex-explorer",
    "rex-explorer-plugin-example",
    "rex-explorer-plugin-git",
    "rex-explorer-plugin-github",
    "rex-explorer-plugin-tasks",
];

/// The install.sh layout, when the running binary is one of its symlinks:
/// the bin dir holding the symlinks and the data root holding `v*`
/// version directories. `None` for a source build, `cargo install`, or
/// a copied binary — anything we did not place ourselves.
pub fn install_layout(exe: &Path) -> Option<(PathBuf, PathBuf)> {
    if !std::fs::symlink_metadata(exe)
        .ok()?
        .file_type()
        .is_symlink()
    {
        return None;
    }
    let target = std::fs::canonicalize(exe).ok()?;
    let version_dir = target.parent()?.parent()?; // <root>/v0.1.0
    let name = version_dir.file_name()?.to_str()?;
    if !name.starts_with('v') || !version_dir.join("lua").is_dir() {
        return None;
    }
    let root = version_dir.parent()?.to_path_buf();
    Some((exe.parent()?.to_path_buf(), root))
}

/// `rex-explorer uninstall`: undo `setup` and, when the running binary is
/// an install.sh symlink, the install itself. App data is never touched.
pub fn run_uninstall() -> Result<()> {
    // 1. The Rex wiring.
    run_remove()?;

    // 2. The installer's symlinks and version directories.
    let exe = std::env::current_exe().context("cannot tell which binary is running")?;
    let Some((bin_dir, root)) = install_layout(&exe) else {
        println!(
            "this binary was not placed by install.sh (source build, cargo install, or a copy)"
        );
        println!("remove the binaries by hand if you want them gone");
        println!("left in place: app data (database.sqlite, plugin manifests)");
        return Ok(());
    };

    let mut removed = 0;
    for binary in BINARIES {
        let path = bin_dir.join(binary);
        // Only symlinks we recognize: a real file the user put there
        // (cargo install, a copy) survives.
        if std::fs::symlink_metadata(&path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            std::fs::remove_file(&path)
                .with_context(|| format!("cannot remove {}", path.display()))?;
            removed += 1;
        }
    }
    println!("removed {removed} symlink(s) from {}", bin_dir.display());

    let mut versions = 0;
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let is_version = name.to_str().is_some_and(|n| {
                n.starts_with('v') && n[1..].chars().next().is_some_and(char::is_numeric)
            });
            if is_version && entry.path().is_dir() {
                std::fs::remove_dir_all(entry.path())
                    .with_context(|| format!("cannot remove {}", entry.path().display()))?;
                versions += 1;
            }
        }
    }
    println!(
        "removed {versions} version director(y|ies) under {}",
        root.display()
    );
    println!(
        "left in place: app data (database.sqlite, plugin manifests) — delete the platform application-data directory for a full purge"
    );
    Ok(())
}

/// `setup --remove`: undo `run`, reporting what happened.
pub fn run_remove() -> Result<()> {
    let init = init_lua_path()?;
    if !init.is_file() {
        println!("no init.lua at {}; nothing to remove", init.display());
        return Ok(());
    }
    let text = std::fs::read_to_string(&init)
        .with_context(|| format!("cannot read {}", init.display()))?;
    let stripped = strip_block(&text).map_err(anyhow::Error::msg)?;
    match stripped {
        None => println!("no rex-explorer adapter block in {}", init.display()),
        Some(new) => {
            let backup = backup_file(&init)?;
            std::fs::write(&init, new)
                .with_context(|| format!("cannot write {}", init.display()))?;
            println!("removed the rex-explorer adapter from {}", init.display());
            println!("backup: {}", backup.display());
            println!("reload Rex with `rex config reload`");
        }
    }
    Ok(())
}

/// Run the command: locate the config, decide, and report what happened.
pub fn run(lua_dir_override: Option<PathBuf>) -> Result<()> {
    let exe = std::env::current_exe().context("cannot tell which binary is running")?;
    let lua_dir = match lua_dir_override {
        Some(dir) => dir,
        None => detect_lua_dir(&exe).unwrap_or_default(),
    };
    let adapter = lua_dir.join("rex-explorer/init.lua");
    if !adapter.is_file() {
        bail!(
            "cannot find the Lua adapter from {} — pass --lua-dir <path>",
            exe.display()
        );
    }

    let init = init_lua_path()?;
    if init.is_file() {
        let text = std::fs::read_to_string(&init)
            .with_context(|| format!("cannot read {}", init.display()))?;
        match adapter_state(&text, &exe) {
            // The wiring names this binary: nothing to do.
            AdapterState::Current => {
                println!(
                    "already configured: {} loads the rex-explorer module",
                    init.display()
                );
                println!("reload Rex with `rex config reload`, then `rex-explorer doctor`");
                return Ok(());
            }
            // The wiring names a different, existing binary. That may be on
            // purpose (a stable install recorded while a dev build runs), so
            // the file is left alone and the difference is only said.
            AdapterState::Other(configured) => {
                println!(
                    "already configured: {} names {}, not this binary",
                    init.display(),
                    configured
                );
                println!(
                    "left the file alone; run `rex-explorer setup --remove`, then setup again, to rewire to this binary"
                );
                return Ok(());
            }
            // The recorded binary is gone — the state after `cargo clean`
            // or an upgrade removed it. Replace what setup wrote; a block
            // setup did not write is a human's and stays theirs.
            AdapterState::Gone(stale) => {
                let bin = exe.display().to_string();
                return match rewrite_block(&init, &text, &adapter_block(&lua_dir, Path::new(&bin)))
                {
                    Ok(backup) => {
                        println!(
                            "updated the adapter block in {}: {stale} did not exist; the command is now {bin}",
                            init.display()
                        );
                        println!("backup: {}", backup.display());
                        warn_if_source_build(&exe);
                        println!("reload Rex with `rex config reload`, then `rex-explorer doctor`");
                        Ok(())
                    }
                    Err(e) => {
                        println!(
                            "the command in {} names {stale}, which does not exist",
                            init.display()
                        );
                        println!(
                            "the block was not written by `setup`, so the file was left alone: {e}"
                        );
                        println!(
                            "fix the command line by hand, or run `rex-explorer setup --remove`, then `rex-explorer setup`"
                        );
                        Ok(())
                    }
                };
            }
            AdapterState::Missing => {}
        }
    }

    // Prefer the path the user's shell resolves (the ~/.local/bin
    // symlink), not the canonicalized version directory: the symlink
    // survives upgrades, the version directory does not.
    let bin = exe.display().to_string();
    let block = adapter_block(&lua_dir, Path::new(&bin));
    let backup = apply_block(&init, &block)?;
    warn_if_source_build(&exe);

    println!("added the rex-explorer adapter to {}", init.display());
    println!("backup: {}", backup.display());
    println!("reload Rex with `rex config reload`, then `rex-explorer doctor`");
    println!("toggle the sidebar with cmd+alt+p (macOS) or ctrl+alt+p (Linux)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_ignores_comments_and_accepts_both_quote_styles() {
        assert!(adapter_present("require(\"rex-explorer\").setup({})\n"));
        assert!(adapter_present("require('rex-explorer').setup({})\n"));
        // A mention in a comment is not the module loading.
        assert!(!adapter_present(
            "-- require(\"rex-explorer\")\nsetup({})\n"
        ));
        assert!(!adapter_present(""));
        // A mention inside a string counts as present: the safe outcome
        // of a false positive is "leave the file alone".
        assert!(adapter_present("print('require(\"rex-explorer\")')\n"));
    }

    #[test]
    fn configured_command_reads_both_quote_styles_and_ignores_comments() {
        // A comment is not the option; the real one after it is.
        assert_eq!(
            configured_command(
                "-- command = \"/gone/old\"\nsetup({ command = \"/bin/rex-explorer\" })\n"
            ),
            Some("/bin/rex-explorer".to_string())
        );
        assert_eq!(
            configured_command("setup({ command = '/usr/local/bin/rex-explorer' })\n"),
            Some("/usr/local/bin/rex-explorer".to_string())
        );
        // A longer identifier is not the option.
        assert_eq!(configured_command("commands = { \"a\" }\nsetup({})"), None);
        // No command at all.
        assert_eq!(
            configured_command("require(\"rex-explorer\").setup({})\n"),
            None
        );
        assert_eq!(configured_command(""), None);
    }

    #[test]
    fn adapter_state_compares_the_recorded_command_with_the_running_binary() {
        let dir = std::env::temp_dir().join(format!(
            "rex-adapter-state-test-{}",
            std::process::id() as u128 * 1_000_000 + 17
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a");
        let b = dir.join("b");
        std::fs::write(&a, b"#!/bin/sh\n").unwrap();
        std::fs::write(&b, b"#!/bin/sh\n").unwrap();

        // No adapter at all: append.
        assert_eq!(adapter_state("local x = 1\n", &a), AdapterState::Missing);

        // The recorded command is this binary: current.
        let wired_to_a = format!(
            "require(\"rex-explorer\").setup({{ command = \"{}\" }})\n",
            a.display()
        );
        assert_eq!(adapter_state(&wired_to_a, &a), AdapterState::Current);

        // A symlink to the same file is the same wiring.
        let link = dir.join("link-to-a");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        assert_eq!(
            adapter_state(&wired_to_a, &link),
            AdapterState::Current,
            "canonicalized comparison: the symlink and its target are one wiring"
        );

        // A different, existing binary: left alone, but said.
        assert_eq!(
            adapter_state(&wired_to_a, &b),
            AdapterState::Other(a.display().to_string())
        );

        // The recorded path does not exist: replace.
        let gone = dir.join("gone");
        let wired_to_gone = format!(
            "require(\"rex-explorer\").setup({{ command = \"{}\" }})\n",
            gone.display()
        );
        assert_eq!(
            adapter_state(&wired_to_gone, &a),
            AdapterState::Gone(gone.display().to_string())
        );

        // No command recorded: the adapter resolves the binary from PATH;
        // there is no path here to go stale.
        assert_eq!(
            adapter_state("require(\"rex-explorer\").setup({})\n", &a),
            AdapterState::Current
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rewrite_block_swaps_only_the_setup_written_block() {
        let dir = std::env::temp_dir().join(format!(
            "rex-rewrite-test-{}",
            std::process::id() as u128 * 1_000_000 + 19
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("init.lua");

        let old = adapter_block(Path::new("/old/lua"), Path::new("/old/bin/rex-explorer"));
        let text = format!("local keep = 1\n{old}local mine = 2\n");
        std::fs::write(&path, &text).unwrap();

        let new = adapter_block(Path::new("/new/lua"), Path::new("/new/bin/rex-explorer"));
        rewrite_block(&path, &text, &new).unwrap();
        let out = std::fs::read_to_string(&path).unwrap();
        assert!(out.starts_with("local keep = 1\n"));
        assert!(out.contains("/new/bin/rex-explorer"));
        assert!(!out.contains("/old/bin/rex-explorer"));
        assert!(
            out.find("local mine = 2").unwrap() < out.find(MARKER).unwrap(),
            "the user's lines stay, before the block the rewrite appends"
        );
        assert_eq!(out.matches(MARKER).count(), 1, "one block, not two");

        // A hand-written block (no marker): refused, file untouched.
        let hand = "require(\"rex-explorer\").setup({ command = \"/gone/rex-explorer\" })\n";
        assert!(rewrite_block(&path, hand, &new).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), out);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_source_build_recognizes_cargo_profiles_only() {
        assert!(is_source_build(Path::new(
            "/u/checkout/target/release/rex-explorer"
        )));
        assert!(is_source_build(Path::new(
            "/u/checkout/target/debug/rex-explorer"
        )));
        // An installed path never warns, whatever its directories are named.
        assert!(!is_source_build(Path::new("/u/.local/bin/rex-explorer")));
        assert!(!is_source_build(Path::new(
            "/u/.local/share/rex-explorer/v0.2.0/bin/rex-explorer"
        )));
        // `target` holding the binary directly is not a cargo layout.
        assert!(!is_source_build(Path::new("/u/bin/target/rex-explorer")));
    }

    #[test]
    fn block_contains_the_marker_paths_and_default_options() {
        let block = adapter_block(
            Path::new("/opt/lua"),
            Path::new("/usr/local/bin/rex-explorer"),
        );
        assert!(block.contains(MARKER));
        assert!(block.contains("package.path = \"/opt/lua/?.lua;/opt/lua/?/init.lua;\""));
        assert!(block.contains("command = \"/usr/local/bin/rex-explorer\""));
        assert!(block.contains("panel_tabs = true"));
    }

    #[test]
    fn strip_removes_exactly_the_added_block_and_keeps_the_rest() {
        let before = "local keep = 1\n";
        let block = adapter_block(Path::new("/opt/lua"), Path::new("/bin/rex-explorer"));
        let combined = before.to_string() + &block;
        let stripped = strip_block(&combined).unwrap().unwrap();
        assert_eq!(stripped, before);
        assert!(!adapter_present(&stripped));
        assert!(!stripped.contains(MARKER));
    }

    #[test]
    fn strip_is_a_noop_without_a_marker_and_refuses_a_broken_block() {
        assert!(
            strip_block("require(\"rex-explorer\").setup({})\n")
                .unwrap()
                .is_none()
        );
        assert!(strip_block("").unwrap().is_none());
        // A marker with no closing `})` after it: refused, not guessed.
        let broken = format!("local a = 1\n\n{MARKER}\npackage.path = ...\n");
        assert!(strip_block(&broken).is_err());
    }

    #[test]
    fn strip_survives_a_user_who_added_their_own_lines_after_the_block() {
        let block = adapter_block(Path::new("/opt/lua"), Path::new("/bin/rex-explorer"));
        let combined = format!("local keep = 1\n{block}local mine = 2\n");
        let stripped = strip_block(&combined).unwrap().unwrap();
        assert_eq!(stripped, "local keep = 1\nlocal mine = 2\n");
    }

    #[test]
    fn install_layout_recognizes_only_the_installer_symlink() {
        let dir = std::env::temp_dir().join(format!(
            "rex-uninstall-test-{}",
            std::process::id() as u128 * 1_000_000 + 13
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.join("rex-explorer");
        let version_dir = root.join("v0.1.0");
        std::fs::create_dir_all(version_dir.join("bin")).unwrap();
        std::fs::create_dir_all(version_dir.join("lua")).unwrap();
        let real = version_dir.join("bin/rex-explorer");
        std::fs::write(&real, b"#!/bin/sh\n").unwrap();

        // A symlink into the version dir: the installer layout.
        let link = dir.join("bin-link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let (bin_dir, found_root) = install_layout(&link).unwrap();
        assert_eq!(bin_dir, dir);
        // canonicalize resolves macOS's /var -> /private/var, so compare
        // against the canonical form of the expected root.
        assert_eq!(found_root, std::fs::canonicalize(&root).unwrap());

        // A regular file (source build, cargo install, a copy): not ours.
        assert!(install_layout(&real).is_none());
        // A symlink into a non-versioned dir: not ours either.
        let loose = dir.join("loose");
        std::fs::write(&loose, b"x").unwrap();
        let stray = dir.join("stray-link");
        std::os::unix::fs::symlink(&loose, &stray).unwrap();
        assert!(install_layout(&stray).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_backs_up_preserves_text_and_is_idempotent_by_presence() {
        let dir = std::env::temp_dir().join(format!(
            "rex-setup-test-{}",
            std::process::id() as u128 * 1_000_000 + 11
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("init.lua");

        // New file: no backup path, block written.
        std::fs::remove_file(&path).ok();
        let block = adapter_block(Path::new("/opt/lua"), Path::new("/bin/rex-explorer"));
        let backup = apply_block(&path, &block).unwrap();
        assert_eq!(backup, PathBuf::from("(new file)"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(adapter_present(&text));

        // Existing file without a trailing newline: kept intact, block
        // appended after it, and a backup appears beside it.
        std::fs::write(&path, "local keep = 1").unwrap();
        let before = std::fs::read_dir(&dir).unwrap().count();
        let backup = apply_block(&path, &block).unwrap();
        assert!(
            backup
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("init.lua.bak.")
        );
        assert!(std::fs::read_dir(&dir).unwrap().count() > before);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("local keep = 1\n"));
        assert!(adapter_present(&text));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
