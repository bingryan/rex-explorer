//! `rex-explorer setup`: wire the Lua adapter into Rex's init.lua.
//!
//! The one-line installer deliberately never touches the user's Rex
//! config; this command is the sanctioned way to add the adapter block.
//! It is idempotent — a config that already loads the module is left
//! alone — and it backs the file up before the first write.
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
/// path when Rex cannot be asked.
fn init_lua_path() -> Result<PathBuf> {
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

/// Whether a config already loads the module. Comments do not count, and
/// either quote style does — the same reading rule as doctor's
/// `panel_tabs_enabled`. A mention inside a Lua *string* also counts
/// (false positive, harmless: the safe outcome is "leave the file
/// alone", and a config that prints the require line is contrived).
pub fn adapter_present(text: &str) -> bool {
    let stripped: String = text
        .lines()
        .map(|line| line.split("--").next().unwrap_or("").to_string())
        .collect::<Vec<_>>()
        .join("\n");
    stripped.contains("require(\"rex-explorer\")") || stripped.contains("require('rex-explorer')")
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
/// way.
fn backup_file(path: &Path) -> Result<PathBuf> {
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
        if adapter_present(&text) {
            println!(
                "already configured: {} loads the rex-explorer module",
                init.display()
            );
            println!("reload Rex with `rex config reload`, then `rex-explorer doctor`");
            return Ok(());
        }
    }

    // Prefer the path the user's shell resolves (the ~/.local/bin
    // symlink), not the canonicalized version directory: the symlink
    // survives upgrades, the version directory does not.
    let bin = exe.display().to_string();
    let block = adapter_block(&lua_dir, Path::new(&bin));
    let backup = apply_block(&init, &block)?;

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
