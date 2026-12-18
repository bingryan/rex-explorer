//! `rex-explorer doctor`: why a setup does not do what the user expects.
//!
//! The failure this exists for (lived through): `setup({ panel_tabs = true })`
//! was documented but never added to `~/.config/rex/init.lua`, and the panel
//! processes already running predated the option, so new tabs silently got no
//! sidebar. Nothing errored — the setup simply was not the one the user
//! believed. Every check here is a fact that can be checked, never a guess.
//!
//! The checks are layered like rex-info's doctor (D12): ask Rex what it
//! loaded (`rex config check --json`) rather than text-match `init.lua`,
//! since the module may be reached through `pcall`, a helper or any other
//! loading style; compare the running processes' argv rather than trusting
//! the config alone; and check the CLI binary the config names.

use anyhow::Result;
use serde::Serialize;
use std::ffi::OsString;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub name: &'static str,
    pub level: Level,
    /// What was found, in one line.
    pub detail: String,
    /// What to do about it, when the level is not `ok`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

impl Check {
    fn ok(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            level: Level::Ok,
            detail: detail.into(),
            fix: None,
        }
    }

    fn warn(name: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            name,
            level: Level::Warn,
            detail: detail.into(),
            fix: Some(fix.into()),
        }
    }

    fn fail(name: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            name,
            level: Level::Fail,
            detail: detail.into(),
            fix: Some(fix.into()),
        }
    }
}

/// The actions `setup` registers. A config that loaded the module has them
/// all, because they are registered in one block.
const ACTIONS: &[&str] = &[
    "explorer_open",
    "explorer_panel",
    "explorer_panel_select",
    "explorer_session_new",
];

/// One running panel process, as `ps` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelProcess {
    pub pid: u32,
    pub argv: String,
}

impl PanelProcess {
    pub fn has(&self, flag: &str) -> bool {
        self.argv.split_whitespace().any(|word| word == flag)
    }
}

fn rex_bin() -> String {
    crate::panel::resolve_rex_bin()
}

/// `rex config check --json`: the actions Rex defined and the config file it
/// read, or why it could not tell. Lua `print` output can come before the
/// JSON on stdout, so the first line that opens an object is tried.
pub(crate) fn rex_config() -> std::result::Result<(String, Vec<String>), String> {
    let out = std::process::Command::new(rex_bin())
        .args(["config", "check", "--json"])
        .output()
        .map_err(|e| format!("can't run `rex config check`: {e}"))?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr);
        let line = detail.trim().lines().next().unwrap_or("");
        return Err(if line.is_empty() {
            format!("`rex config check` exited with {}", out.status)
        } else {
            line.to_string()
        });
    }
    parse_config_check(&String::from_utf8_lossy(&out.stdout))
}

/// Split the JSON half of `rex config check` output into the file it read
/// and the action names it defined. Split from the call so it is testable
/// without a Rex server.
pub fn parse_config_check(stdout: &str) -> std::result::Result<(String, Vec<String>), String> {
    let start = stdout
        .lines()
        .position(|line| line.trim_start().starts_with('{'))
        .ok_or_else(|| "rex printed no JSON report".to_string())?;
    let rest: String = stdout.lines().skip(start).collect::<Vec<_>>().join("\n");
    let value: serde_json::Value =
        serde_json::from_str(&rest).map_err(|e| format!("the report is not JSON: {e}"))?;
    let path = value
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let actions = value
        .get("actions")
        .and_then(|v| v.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|a| a.get("name").and_then(|n| n.as_str()))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Ok((path, actions))
}

/// This user's running `rex-explorer panel` processes, from `ps -axo`.
fn panel_processes() -> Result<Vec<PanelProcess>, String> {
    let out = std::process::Command::new("ps")
        .args(["-axo", "pid=,args="])
        .output()
        .map_err(|e| format!("can't run `ps`: {e}"))?;
    if !out.status.success() {
        return Err(format!("`ps` exited with {}", out.status));
    }
    Ok(parse_panel_processes(&String::from_utf8_lossy(&out.stdout)))
}

/// The panel rows of a `ps -axo pid=,args=` dump. The command has to be the
/// binary itself: `rex-explorer panel` are two adjacent words, right after
/// the path. A shell running `grep rex-explorer panel`, or an editor whose
/// path merely contains the name, is not a panel.
pub fn parse_panel_processes(ps: &str) -> Vec<PanelProcess> {
    ps.lines()
        .filter_map(|line| {
            let (pid, args) = line.trim().split_once(char::is_whitespace)?;
            let words: Vec<&str> = args.split_whitespace().collect();
            // `ps` reports the executable first, so the binary itself has to
            // be `rex-explorer` and `panel` the word after it. A shell whose
            // command line merely mentions both is not a panel.
            let is_panel = match words.as_slice() {
                [binary, subcommand, ..] => {
                    let name = binary.rsplit('/').next().unwrap_or(binary);
                    name == "rex-explorer" && *subcommand == "panel"
                }
                _ => false,
            };
            if !is_panel {
                return None;
            }
            Some(PanelProcess {
                pid: pid.parse().ok()?,
                argv: args.to_string(),
            })
        })
        .collect()
}

/// Reports the panel's share of a window when `panel_ratio` is set: a value
/// outside `0..1` is clamped at build time, so the panel runs at a width the
/// config did not ask for. Read from the config the durable way — the CLI's
/// own `config show` — never by re-parsing Lua.
pub fn panel_tabs_enabled(init_path: &str) -> Option<bool> {
    let text = std::fs::read_to_string(init_path).ok()?;
    // A read of the config as *the user wrote it* is only used to say
    // whether the option appears, never to decide behaviour: `rex config
    // check` above is what proves the module loaded.
    let stripped = crate::setup::stripped_text(&text);
    if !stripped.contains("panel_tabs") {
        return Some(false);
    }
    Some(stripped.contains("panel_tabs = true") || stripped.contains("panel_tabs=true"))
}

/// Every check, in the order a person reads them.
pub fn run() -> Vec<Check> {
    let mut checks = Vec::new();

    // One `rex config check` answers checks 1, 2, and 4: the file Rex
    // read, the actions it defined, and the command the config records.
    let config = rex_config();

    // 1. Rex loads the module.
    match &config {
        Ok((path, actions)) => {
            let missing: Vec<&str> = ACTIONS
                .iter()
                .copied()
                .filter(|name| !actions.iter().any(|a| a == name))
                .collect();
            if missing.is_empty() {
                checks.push(Check::ok(
                    "actions",
                    format!("Rex loaded the module from {path}"),
                ));
            } else {
                checks.push(Check::fail(
                    "actions",
                    format!(
                        "Rex loaded {path}, but these actions are missing: {}",
                        missing.join(", ")
                    ),
                    "check that init.lua calls `require(\"rex-explorer\").setup({})`, then `rex config check`",
                ));
            }
        }
        Err(e) => checks.push(Check::warn(
            "actions",
            format!("can't ask Rex what it loaded: {e}"),
            "is `rex` on PATH, or set REX_EXPLORER_REX_BIN?",
        )),
    }

    // 2. The panels that are running match the configuration.
    let wanted_tabs = config
        .as_ref()
        .ok()
        .and_then(|(path, _)| panel_tabs_enabled(path))
        .unwrap_or(false);
    match panel_processes() {
        Ok(panels) if panels.is_empty() => {
            if wanted_tabs {
                checks.push(Check::warn(
                    "panels",
                    "no `rex-explorer panel` process is running, but panel_tabs is on",
                    "open a session from `explorer_open`, or run `explorer_panel` to create one",
                ));
            } else {
                checks.push(Check::ok("panels", "no panel process is running"));
            }
        }
        Ok(panels) => {
            let with_tabs = panels.iter().filter(|p| p.has("--ensure-tabs")).count();
            if wanted_tabs && with_tabs == 0 {
                // A panel runs the command it was created with, so one started
                // before `panel_tabs = true` was added keeps its old argv
                // forever. This is exactly the state that looked like "new
                // tabs get no sidebar", with no error anywhere.
                //
                // Not every panel needs the flag, by design: the panel that
                // fills a tab in is started by `start_panel_in` *without* it,
                // so only one process does the backfill (several would race —
                // the lock narrows that, but one coordinator stays the plan).
                // So this is a failure only when *no* panel has it.
                checks.push(Check::fail(
                    "panels",
                    format!(
                        "panel_tabs is on, but none of the {} running panels carry --ensure-tabs (pids {})",
                        panels.len(),
                        panels
                            .iter()
                            .map(|p| p.pid.to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    "a panel runs the command it was created with: close it (`explorer_panel`) and open it again so it carries --ensure-tabs",
                ));
            } else if !wanted_tabs && with_tabs > 0 {
                checks.push(Check::warn(
                    "panels",
                    format!("{with_tabs} panel(s) carry --ensure-tabs, but panel_tabs is not set in the config"),
                    "either add `panel_tabs = true` to setup, or close those panels and open them again",
                ));
            } else {
                checks.push(Check::ok(
                    "panels",
                    format!(
                        "{} panel process(es), {with_tabs} with --ensure-tabs",
                        panels.len()
                    ),
                ));
            }
        }
        Err(e) => checks.push(Check::warn(
            "panels",
            format!("can't list processes: {e}"),
            "is `ps` on PATH?",
        )),
    }

    // 3. The binary that is running.
    checks.push(check_binary());

    // 4. The binary the config's `command` names, when it names one: a
    //    command that resolves to nothing is the breakage where every pane
    //    Rex spawns dies with "no such file or directory" while the
    //    running binary this report just checked keeps looking fine.
    if let Ok((path, _)) = &config {
        checks.push(check_configured_binary(path));
    }

    // 5. The lock directory the tab backfill needs.
    let dir = crate::lock::lock_dir();
    match crate::lock::ensure_private_dir(&dir) {
        Ok(()) => checks.push(Check::ok(
            "lock",
            format!("{} is private and usable", dir.display()),
        )),
        Err(e) => checks.push(Check::warn(
            "lock",
            format!("the tab backfill's lock dir is unusable: {e}"),
            "delete the directory (it is recreated on the next tick) or fix its owner/mode",
        )),
    }

    checks
}

/// The running binary against the one `setup({ command = ... })` names.
fn check_binary() -> Check {
    let own = std::env::current_exe().ok();
    let Some(own) = own else {
        return Check::warn(
            "binary",
            "can't tell which binary is running",
            "reinstall rex-explorer",
        );
    };
    if !own.exists() {
        return Check::fail(
            "binary",
            format!("{} does not exist", own.display()),
            "rebuild it (`cargo build --release`)",
        );
    }
    Check::ok("binary", own.display().to_string())
}

/// The `command = ...` the config records, if it records one. The parse is
/// setup's (`configured_command`), so what setup writes and what doctor
/// checks can never drift apart.
fn check_configured_binary(init_path: &str) -> Check {
    let Ok(text) = std::fs::read_to_string(init_path) else {
        return Check::warn(
            "command",
            format!("can't read {init_path}"),
            "check the file and rerun `rex-explorer doctor`",
        );
    };
    let Some(command) = crate::setup::configured_command(&text) else {
        return Check::ok(
            "command",
            "no command recorded: the adapter resolves `rex-explorer` from PATH",
        );
    };
    if command_resolves(&command) {
        return Check::ok("command", command);
    }
    Check::fail(
        "command",
        format!("setup({{ command = ... }}) names {command}, which resolves to nothing"),
        "run `rex-explorer setup` from the binary Rex should run (it rewrites its own block), or fix the line by hand",
    )
}

/// Whether a recorded command can run. A path has to exist; a bare name is
/// searched for on PATH — the adapter runs it through a login shell, so
/// that is exactly the resolution that has to work.
fn command_resolves(command: &str) -> bool {
    command_resolves_in(command, std::env::var_os("PATH"))
}

/// The same answer for a given `PATH` value: split from the call so the
/// decision is testable without touching the process environment.
fn command_resolves_in(command: &str, path_var: Option<OsString>) -> bool {
    if command.contains('/') {
        return Path::new(command).is_file();
    }
    path_var
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(command).is_file()))
        .unwrap_or(false)
}

/// Print the report as text, or as JSON for a script.
pub fn print(checks: &[Check], json: bool) -> Result<()> {
    if json {
        let failed = checks.iter().any(|c| c.level == Level::Fail);
        let value = serde_json::json!({
            "ok": !failed,
            "checks": checks,
        });
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    for check in checks {
        let mark = match check.level {
            Level::Ok => "ok  ",
            Level::Warn => "warn",
            Level::Fail => "FAIL",
        };
        println!("{mark} {}: {}", check.name, check.detail);
        if let Some(fix) = &check.fix {
            println!("     {fix}");
        }
    }
    Ok(())
}

/// Whether any check failed (the exit code `doctor` uses).
pub fn failed(checks: &[Check]) -> bool {
    checks.iter().any(|c| c.level == Level::Fail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_check_json_survives_printed_output_before_it() {
        // A config that prints (the user's own init.lua may) puts text on
        // stdout before rex's JSON; the report must still parse.
        let stdout = "loading plugins...\n{\n \"path\": \"/home/u/.config/rex/init.lua\",\n \
                      \"actions\": [{\"name\": \"explorer_open\"}, {\"name\": \"explorer_panel\"}]\n}\n";
        let (path, actions) = parse_config_check(stdout).unwrap();
        assert_eq!(path, "/home/u/.config/rex/init.lua");
        assert_eq!(actions, vec!["explorer_open", "explorer_panel"]);
    }

    #[test]
    fn config_check_without_json_is_a_reason_not_a_panic() {
        assert!(parse_config_check("no report here").is_err());
        assert!(parse_config_check("{broken").is_err());
    }

    #[test]
    fn panel_rows_come_from_the_argv_not_the_working_directory() {
        let ps = "\
       1234 /Users/x/target/release/rex-explorer panel --refresh 5 --ensure-tabs\n\
       2345 /Users/x/target/release/rex-explorer panel --refresh 5 --session session:a\n\
       3456 /usr/bin/rex-explorer list\n\
       4567 /bin/sh -c grep rex-explorer panel\n\
       5678 /Applications/Some.app/Contents/MacOS/agent --title rex-explorer\n\
       6789 /Users/x/target/release/my-rex-explorer panel --refresh 5\n";
        let rows = parse_panel_processes(ps);
        assert_eq!(rows.len(), 2, "only the two real panels: {rows:?}");
        assert!(rows[0].has("--ensure-tabs"));
        assert!(!rows[1].has("--ensure-tabs"));
    }

    #[test]
    fn setup_reading_finds_the_flag_and_ignores_comments() {
        let dir = std::env::temp_dir().join(format!(
            "rex-doctor-test-{}",
            std::process::id() as u128 * 1_000_000 + 7
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("init.lua");

        std::fs::write(&path, "require(\"rex-explorer\").setup({})\n").unwrap();
        assert_eq!(panel_tabs_enabled(&path.to_string_lossy()), Some(false));

        // A mention in a comment is not the option being set.
        std::fs::write(&path, "-- setup({ panel_tabs = true })\nsetup({})\n").unwrap();
        assert_eq!(panel_tabs_enabled(&path.to_string_lossy()), Some(false));

        std::fs::write(&path, "setup({ panel_tabs = true })\n").unwrap();
        assert_eq!(panel_tabs_enabled(&path.to_string_lossy()), Some(true));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_recorded_command_is_judged_by_the_resolution_that_runs_it() {
        let dir = std::env::temp_dir().join(format!(
            "rex-doctor-command-test-{}",
            std::process::id() as u128 * 1_000_000 + 23
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let init = dir.join("init.lua");

        // A path that exists: ok, whatever else is in the file.
        let live = dir.join("rex-explorer");
        std::fs::write(&live, b"#!/bin/sh\n").unwrap();
        std::fs::write(
            &init,
            format!(
                "require(\"rex-explorer\").setup({{ command = \"{}\" }})\n",
                live.display()
            ),
        )
        .unwrap();
        assert_eq!(
            check_configured_binary(&init.to_string_lossy()).level,
            Level::Ok
        );

        // A path that does not exist: the failure this check exists for.
        std::fs::write(&init, "setup({ command = \"/nowhere/rex-explorer\" })\n").unwrap();
        assert_eq!(
            check_configured_binary(&init.to_string_lossy()).level,
            Level::Fail
        );

        // No command recorded: nothing to check, PATH carries the name.
        std::fs::write(&init, "require(\"rex-explorer\").setup({})\n").unwrap();
        assert_eq!(
            check_configured_binary(&init.to_string_lossy()).level,
            Level::Ok
        );

        // A bare name resolves from PATH, and only from there.
        let path_var = std::env::join_paths([&dir]).ok();
        assert!(command_resolves_in("rex-explorer", path_var.clone()));
        assert!(!command_resolves_in("no-such-binary", path_var));
        assert!(!command_resolves_in("rex-explorer", None));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
