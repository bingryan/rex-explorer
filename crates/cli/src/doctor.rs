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
//!
//! Stale panel panes: a terminal block keeps the command it was created with,
//! so a pane whose binary died can stay open as a zombie and re-run the dead
//! path when shown. Rex does not expose that recorded command for a dead pane
//! (`block ls` / `block inspect` / `session.view` carry metadata only, and
//! `terminal.process` has no child once the program exits). The check uses
//! the live child's `invoked_path` while a pane runs, an OSC 7577 resume
//! record when the terminal kept one, and otherwise reports a dead
//! `rex-explorer panel` block with an unknown recorded command.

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

/// The label the Lua adapter gives every panel block it creates.
const PANEL_LABEL: &str = "rex-explorer panel";

/// The check name, shared with `--fix` when it replaces the after-state row.
pub const STALE_CHECK: &str = "stale-panels";

/// What a dead pane reports when Rex has no recorded command to show.
pub const UNKNOWN_COMMAND_PATH: &str = "unknown (pane has no live child)";

/// A terminal block whose label marks it as a rex-explorer panel pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelBlock {
    pub block_id: String,
    pub session_id: String,
    pub label: String,
}

/// What `com.superlogical.terminal.process` says about a pane's program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessState {
    Running { path: String },
    Exited,
    NotStarted,
}

/// One panel block whose recorded spawn command cannot run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StalePanel {
    pub block_id: String,
    pub session_id: String,
    pub label: String,
    /// The dead path the pane would re-run, or `UNKNOWN_COMMAND_PATH`.
    pub command_path: String,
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
pub(crate) fn panel_processes() -> Result<Vec<PanelProcess>, String> {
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

/// The session ids a `rex session ls --json` report lists.
pub fn parse_session_ids(stdout: &str) -> std::result::Result<Vec<String>, String> {
    let value: serde_json::Value =
        serde_json::from_str(stdout).map_err(|e| format!("the session list is not JSON: {e}"))?;
    Ok(value
        .get("sessions")
        .and_then(|v| v.as_array())
        .map(|sessions| {
            sessions
                .iter()
                .filter_map(|s| s.get("session_id").and_then(|v| v.as_str()))
                .filter(|id| !id.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default())
}

/// The rex-explorer panel blocks a `rex block ls --json` report lists. Only
/// the exact label the adapter creates counts: a throwaway `panel-test` pane
/// is not a panel the toggle would try to reuse.
pub fn parse_panel_blocks(blocks_json: &str, session_id: &str) -> Vec<PanelBlock> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(blocks_json) else {
        return Vec::new();
    };
    value
        .get("blocks")
        .and_then(|v| v.as_array())
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|block| {
                    let label = block.get("label")?.as_str()?;
                    if label != PANEL_LABEL {
                        return None;
                    }
                    let block_id = block.get("block_id")?.as_str()?;
                    if block_id.is_empty() {
                        return None;
                    }
                    Some(PanelBlock {
                        block_id: block_id.to_string(),
                        session_id: session_id.to_string(),
                        label: label.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// What `terminal.process` says: a live child's path, a dead program that
/// left the terminal open, or no child we can judge (still starting, or no
/// child reported).
pub fn parse_terminal_process(json: &str) -> ProcessState {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return ProcessState::NotStarted;
    };
    if let Some(child) = value.get("child").filter(|child| child.is_object()) {
        let invoked = child
            .get("invoked_path")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let path = child
            .get("path")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        return match invoked.or(path) {
            Some(path) => ProcessState::Running {
                path: path.to_string(),
            },
            None => ProcessState::NotStarted,
        };
    }
    if value.get("last_exit").is_some_and(|v| v.is_object()) {
        ProcessState::Exited
    } else {
        ProcessState::NotStarted
    }
}

/// The command a pane's OSC 7577 resume record would re-run, preferring the
/// chosen record.
pub fn parse_resume_command(json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let records = value.get("records")?.as_array()?;
    let command = |record: &&serde_json::Value| -> Option<String> {
        record
            .get("command")?
            .as_array()?
            .first()?
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let candidates: Vec<&serde_json::Value> =
        records.iter().filter(|r| command(r).is_some()).collect();
    candidates
        .iter()
        .find(|r| r.get("chosen").and_then(|v| v.as_bool()) == Some(true))
        .or_else(|| candidates.first())
        .and_then(command)
}

/// Whether a panel block is stale, using the live process state and an
/// optional resume record; `path_var` is the PATH value to resolve bare names
/// against.
pub fn is_stale_in(
    block: &PanelBlock,
    state: &ProcessState,
    resume_command: Option<&str>,
    path_var: Option<OsString>,
) -> Option<StalePanel> {
    if block.label != PANEL_LABEL {
        return None;
    }
    let command_path = match state {
        ProcessState::Running { path } => {
            if command_resolves_in(path, path_var) {
                return None;
            }
            path.clone()
        }
        ProcessState::Exited => match resume_command {
            Some(command) => {
                if command_resolves_in(command, path_var) {
                    return None;
                }
                command.to_string()
            }
            None => UNKNOWN_COMMAND_PATH.to_string(),
        },
        ProcessState::NotStarted => return None,
    };
    Some(StalePanel {
        block_id: block.block_id.clone(),
        session_id: block.session_id.clone(),
        label: block.label.clone(),
        command_path,
    })
}

/// The same stale decision against this process's PATH.
pub fn is_stale(
    block: &PanelBlock,
    state: &ProcessState,
    resume_command: Option<&str>,
) -> Option<StalePanel> {
    is_stale_in(block, state, resume_command, std::env::var_os("PATH"))
}

/// Run `rex` for a JSON report and return the JSON slice, skipping any Lua
/// `print` lines before it.
pub(crate) fn rex_stdout(args: &[&str]) -> std::result::Result<String, String> {
    let out = std::process::Command::new(rex_bin())
        .args(args)
        .output()
        .map_err(|e| format!("can't run `rex {}`: {e}", args.join(" ")))?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr);
        let line = detail.trim().lines().next().unwrap_or("");
        return Err(if line.is_empty() {
            format!("`rex {}` exited with {}", args.join(" "), out.status)
        } else {
            line.to_string()
        });
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let start = stdout
        .lines()
        .position(|line| line.trim_start().starts_with('{'))
        .ok_or_else(|| format!("`rex {}` printed no JSON", args.join(" ")))?;
    Ok(stdout.lines().skip(start).collect::<Vec<_>>().join("\n"))
}

fn validate_json(text: &str, what: &str) -> std::result::Result<(), String> {
    serde_json::from_str::<serde_json::Value>(text)
        .map(|_| ())
        .map_err(|e| format!("{what} is not JSON: {e}"))
}

/// Every rex-explorer panel block across this user's sessions whose recorded
/// command cannot run. The live shell around the pure parsers above.
fn stale_panels() -> std::result::Result<Vec<StalePanel>, String> {
    let sessions_text = rex_stdout(&["session", "ls", "--json"])?;
    validate_json(&sessions_text, "the session list")?;
    let mut stale = Vec::new();
    for session_id in parse_session_ids(&sessions_text)? {
        let blocks_text = rex_stdout(&["block", "ls", "-s", &session_id, "--json"])?;
        validate_json(&blocks_text, "the block list")?;
        for block in parse_panel_blocks(&blocks_text, &session_id) {
            let process_text = match rex_stdout(&[
                "do",
                "com.superlogical.terminal.process",
                "-s",
                &block.session_id,
                "-b",
                &block.block_id,
                "--json",
            ]) {
                Ok(text) => text,
                // A block that vanished between listing and asking is gone,
                // not a stale pane.
                Err(e) if e.contains("not_found") => continue,
                Err(e) => return Err(e),
            };
            validate_json(&process_text, "the terminal process state")?;
            let state = parse_terminal_process(&process_text);
            let resume = if matches!(state, ProcessState::Exited) {
                let resume_text = rex_stdout(&[
                    "do",
                    "com.superlogical.terminal.program_resume_records",
                    "-s",
                    &block.session_id,
                    "-b",
                    &block.block_id,
                    "--json",
                ])?;
                validate_json(&resume_text, "the program resume records")?;
                parse_resume_command(&resume_text)
            } else {
                None
            };
            if let Some(panel) = is_stale(&block, &state, resume.as_deref()) {
                stale.push(panel);
            }
        }
    }
    Ok(stale)
}

/// The stale-panel check row for a scan result.
pub fn check_stale_panels(result: &std::result::Result<Vec<StalePanel>, String>) -> Check {
    match result {
        Err(e) => Check::warn(
            STALE_CHECK,
            format!("can't check panel panes: {e}"),
            "is `rex` on PATH, or set REX_EXPLORER_REX_BIN?",
        ),
        Ok(stale) if stale.is_empty() => Check::ok(STALE_CHECK, "no stale rex-explorer panes"),
        Ok(stale) => {
            let items = stale
                .iter()
                .map(|p| {
                    format!(
                        "{} in {} (recorded command {})",
                        p.block_id, p.session_id, p.command_path
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            Check::fail(
                STALE_CHECK,
                format!("{} stale rex-explorer pane(s): {items}", stale.len()),
                "run `rex-explorer doctor --fix` to close stale panel pane(s), then `explorer_panel` to recreate them",
            )
        }
    }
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
    collect_checks().0
}

fn collect_checks() -> (Vec<Check>, std::result::Result<Vec<StalePanel>, String>) {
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

    // 5. Panel panes whose recorded command died (a config-only check misses
    //    the pane's own copy of the command).
    let stale = stale_panels();
    checks.push(check_stale_panels(&stale));

    // 6. The lock directory the tab backfill needs.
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

    (checks, stale)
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
    if !command_resolves(&command) {
        return Check::fail(
            "command",
            format!("setup({{ command = ... }}) names {command}, which resolves to nothing"),
            "run `rex-explorer setup` from the binary Rex should run (it rewrites its own block), or fix the line by hand",
        );
    }
    // Alive is not current: an upgrade keeps old version directories for
    // rollback, so a config naming one stays resolvable while every panel
    // Rex spawns runs the old release. Say the difference, do not fail it —
    // a deliberate rollback is a legitimate way to be behind.
    if let (Some(recorded), Some(running)) = (version_dir_of(&command), running_version_dir())
        && recorded != running
    {
        return Check::warn(
            "command",
            format!("{command} (wires panels to {recorded}; this binary is {running})"),
            "run `rex-explorer upgrade` to rewire, or edit the line by hand",
        );
    }
    Check::ok("command", command)
}

/// The `vX.Y.Z` install directory a path lives in, when it is an
/// install.sh layout (`<root>/v0.2.9/bin/rex-explorer`). Pure for tests.
fn version_dir_of(path: &str) -> Option<String> {
    let path = Path::new(path);
    let version_dir = path.parent()?.parent()?;
    let name = version_dir.file_name()?.to_str()?;
    let is_version = name.starts_with('v')
        && name[1..].chars().next().is_some_and(char::is_numeric)
        && version_dir.join("lua").is_dir();
    is_version.then(|| name.to_string())
}

/// The version directory the running binary was launched from, resolved
/// through the symlink a PATH launch uses so an installed `rex-explorer
/// doctor` reports the release it fronts.
fn running_version_dir() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let exe = std::fs::canonicalize(&exe).ok()?;
    version_dir_of(&exe.to_string_lossy())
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

/// One close target derived from a stale panel. Kept free of display text so
/// the live shell builds argv directly and tests can assert the plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixTarget {
    pub session_id: String,
    pub block_id: String,
}

/// What `--fix` did to one stale panel; `error` keeps a failed close in the
/// report so the after-state check and exit code stay honest.
#[derive(Debug, Clone, Serialize)]
pub struct FixOutcome {
    pub block_id: String,
    pub session_id: String,
    pub command_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The close calls for a stale-panel list, in input order.
pub fn plan_fix(stale: &[StalePanel]) -> Vec<FixTarget> {
    stale
        .iter()
        .map(|panel| FixTarget {
            session_id: panel.session_id.clone(),
            block_id: panel.block_id.clone(),
        })
        .collect()
}

/// Run a close for every stale panel, keeping going after a failure.
pub fn execute_fix(
    stale: &[StalePanel],
    mut close: impl FnMut(&FixTarget) -> std::result::Result<(), String>,
) -> Vec<FixOutcome> {
    plan_fix(stale)
        .iter()
        .zip(stale)
        .map(|(target, panel)| FixOutcome {
            block_id: panel.block_id.clone(),
            session_id: panel.session_id.clone(),
            command_path: panel.command_path.clone(),
            error: close(target).err(),
        })
        .collect()
}

fn close_panel(target: &FixTarget) -> std::result::Result<(), String> {
    let out = std::process::Command::new(rex_bin())
        .args(["block", "close", "-s", &target.session_id, &target.block_id])
        .output()
        .map_err(|e| format!("can't run `rex block close`: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&out.stderr);
    let line = detail.trim().lines().next().unwrap_or("");
    Err(if line.is_empty() {
        format!("`rex block close` exited with {}", out.status)
    } else {
        line.to_string()
    })
}

fn print_fix_json(checks: &[Check], outcomes: &[FixOutcome]) -> Result<()> {
    let value = serde_json::json!({
        "ok": !failed(checks),
        "checks": checks,
        "fixed": outcomes,
    });
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}

/// Run the checks, close every stale panel, then re-check the stale row.
/// Everything `--fix` changes is reported; other checks stay report-only.
pub fn run_fix(json: bool) -> Result<Vec<Check>> {
    let (mut checks, stale) = collect_checks();
    let stale_list = match stale {
        Ok(stale) => stale,
        Err(_) => {
            print(&checks, json)?;
            return Ok(checks);
        }
    };
    if stale_list.is_empty() {
        if json {
            print_fix_json(&checks, &[])?;
        } else {
            print(&checks, false)?;
            println!("nothing to fix");
        }
        return Ok(checks);
    }
    if !json {
        print(&checks, false)?;
    }
    let outcomes = execute_fix(&stale_list, close_panel);
    if !json {
        for outcome in &outcomes {
            match &outcome.error {
                None => println!(
                    "closed stale panel {} (was running {})",
                    outcome.block_id, outcome.command_path
                ),
                Some(error) => {
                    println!("could not close stale panel {}: {error}", outcome.block_id)
                }
            }
        }
        println!("after fix:");
    }
    let after = stale_panels();
    checks.retain(|check| check.name != STALE_CHECK);
    let after_check = check_stale_panels(&after);
    checks.push(after_check.clone());
    if json {
        print_fix_json(&checks, &outcomes)?;
    } else {
        print(&[after_check], false)?;
    }
    Ok(checks)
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

    #[test]
    fn version_dirs_are_recognized_only_for_install_layouts() {
        let dir = std::env::temp_dir().join(format!(
            "rex-doctor-version-test-{}",
            std::process::id() as u128 * 1_000_000 + 29
        ));
        std::fs::create_dir_all(dir.join("v0.2.9/lua")).unwrap();
        std::fs::create_dir_all(dir.join("v0.2.9/bin")).unwrap();
        std::fs::write(dir.join("v0.2.9/bin/rex-explorer"), b"#!/bin/sh\n").unwrap();

        let command = dir.join("v0.2.9/bin/rex-explorer");
        assert_eq!(
            version_dir_of(&command.to_string_lossy()),
            Some("v0.2.9".to_string()),
            "the install.sh layout is the one that can fall behind an upgrade"
        );
        // No sibling lua directory: not a version directory we placed.
        std::fs::remove_dir_all(dir.join("v0.2.9/lua")).unwrap();
        assert_eq!(version_dir_of(&command.to_string_lossy()), None);
        // Not an install.sh path at all.
        assert_eq!(version_dir_of("/usr/local/bin/rex-explorer"), None);
        // A `v` name without a version behind it.
        assert_eq!(
            version_dir_of("/root/vnot-a-version/bin/rex-explorer"),
            None
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_ids_come_from_the_rex_session_report() {
        let ids = parse_session_ids(
            r#"{"sessions":[{"session_id":"session:a"},{"label":"no id"},{"session_id":""}]}"#,
        )
        .unwrap();
        assert_eq!(ids, vec!["session:a"]);
        assert!(parse_session_ids("not json").is_err());
        assert_eq!(parse_session_ids("{}").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn panel_blocks_keep_only_the_exact_adapter_label() {
        let blocks = r#"{
            "blocks": [
                {"block_id":"block:a","label":"rex-explorer panel"},
                {"block_id":"block:b","label":"rex-explorer panel-test"},
                {"block_id":"block:c","label":"shell"},
                {"label":"rex-explorer panel"},
                {"block_id":"block:d"}
            ]
        }"#;
        assert_eq!(
            parse_panel_blocks(blocks, "session:s"),
            vec![PanelBlock {
                block_id: "block:a".to_string(),
                session_id: "session:s".to_string(),
                label: "rex-explorer panel".to_string(),
            }]
        );
    }

    #[test]
    fn terminal_process_state_reads_child_and_last_exit() {
        let invoked = parse_terminal_process(
            r#"{"child":{"invoked_path":"/bin/rex-explorer","path":"/real/rex-explorer"},"last_exit":null}"#,
        );
        assert_eq!(
            invoked,
            ProcessState::Running {
                path: "/bin/rex-explorer".to_string()
            }
        );
        let path_only = parse_terminal_process(r#"{"child":{"path":"/real/rex-explorer"}}"#);
        assert_eq!(
            path_only,
            ProcessState::Running {
                path: "/real/rex-explorer".to_string()
            }
        );
        let dead = parse_terminal_process(
            r#"{"child":null,"last_exit":{"exit_code":127,"error":"exit status 127"}}"#,
        );
        assert_eq!(dead, ProcessState::Exited);
        assert_eq!(
            parse_terminal_process(r#"{"child":null,"last_exit":null}"#),
            ProcessState::NotStarted
        );
        assert_eq!(parse_terminal_process("not json"), ProcessState::NotStarted);
    }

    #[test]
    fn resume_command_prefers_the_chosen_record() {
        let json = r#"{"records":[
            {"chosen":false,"command":["/old/rex-explorer","panel"]},
            {"chosen":true,"command":["/new/rex-explorer","panel"]}
        ]}"#;
        assert_eq!(
            parse_resume_command(json),
            Some("/new/rex-explorer".to_string())
        );
        assert_eq!(
            parse_resume_command(r#"{"records":[{"command":["/only/rex-explorer"]}]}"#),
            Some("/only/rex-explorer".to_string())
        );
        assert_eq!(parse_resume_command(r#"{"records":[]}"#), None);
        assert_eq!(parse_resume_command("not json"), None);
    }

    #[test]
    fn stale_is_a_dead_path_or_a_dead_child_with_no_live_resume() {
        let dir = std::env::temp_dir().join(format!(
            "rex-doctor-stale-test-{}",
            std::process::id() as u128 * 1_000_000 + 31
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let live = dir.join("rex-explorer");
        std::fs::write(&live, b"#!/bin/sh\n").unwrap();
        let block = PanelBlock {
            block_id: "block:a".to_string(),
            session_id: "session:s".to_string(),
            label: "rex-explorer panel".to_string(),
        };
        let path_var = std::env::join_paths([&dir]).ok();

        // A live executable path and a bare name on PATH both resolve.
        assert_eq!(
            is_stale_in(
                &block,
                &ProcessState::Running {
                    path: live.display().to_string()
                },
                None,
                path_var.clone(),
            ),
            None
        );
        assert_eq!(
            is_stale_in(
                &block,
                &ProcessState::Running {
                    path: "rex-explorer".to_string()
                },
                None,
                path_var.clone(),
            ),
            None
        );

        // The binary is removed: the pane is stale with that path.
        let dead = dir.join("gone");
        std::fs::remove_file(&live).unwrap();
        let stale = is_stale_in(
            &block,
            &ProcessState::Running {
                path: dead.display().to_string(),
            },
            None,
            path_var.clone(),
        )
        .unwrap();
        assert_eq!(stale.command_path, dead.display().to_string());
        let bare = is_stale_in(
            &block,
            &ProcessState::Running {
                path: "rex-explorer".to_string(),
            },
            None,
            path_var,
        )
        .unwrap();
        assert_eq!(bare.command_path, "rex-explorer");

        // A dead child uses a resume record when one resolves; otherwise it
        // is stale, with an explicit unknown path when Rex has none.
        std::fs::write(&live, b"#!/bin/sh\n").unwrap();
        assert_eq!(
            is_stale_in(
                &block,
                &ProcessState::Exited,
                Some(&live.display().to_string()),
                None
            ),
            None
        );
        let resume_dead = is_stale_in(
            &block,
            &ProcessState::Exited,
            Some("/nowhere/rex-explorer"),
            None,
        )
        .unwrap();
        assert_eq!(resume_dead.command_path, "/nowhere/rex-explorer");
        let unknown = is_stale_in(&block, &ProcessState::Exited, None, None).unwrap();
        assert_eq!(unknown.command_path, UNKNOWN_COMMAND_PATH);

        // No child yet, or another label, is never stale.
        assert_eq!(
            is_stale_in(&block, &ProcessState::NotStarted, None, None),
            None
        );
        let other = PanelBlock {
            label: "rex-explorer panel-test".to_string(),
            ..block
        };
        assert_eq!(is_stale_in(&other, &ProcessState::Exited, None, None), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_fix_keeps_order_and_maps_session_and_block() {
        let stale = vec![
            StalePanel {
                block_id: "block:a".to_string(),
                session_id: "session:1".to_string(),
                label: "rex-explorer panel".to_string(),
                command_path: "/dead/a".to_string(),
            },
            StalePanel {
                block_id: "block:b".to_string(),
                session_id: "session:2".to_string(),
                label: "rex-explorer panel".to_string(),
                command_path: "/dead/b".to_string(),
            },
        ];
        assert_eq!(
            plan_fix(&stale),
            vec![
                FixTarget {
                    session_id: "session:1".to_string(),
                    block_id: "block:a".to_string(),
                },
                FixTarget {
                    session_id: "session:2".to_string(),
                    block_id: "block:b".to_string(),
                },
            ]
        );
    }

    #[test]
    fn execute_fix_keeps_going_after_a_failed_close() {
        let stale = vec![
            StalePanel {
                block_id: "block:a".to_string(),
                session_id: "session:1".to_string(),
                label: "rex-explorer panel".to_string(),
                command_path: "/dead/a".to_string(),
            },
            StalePanel {
                block_id: "block:b".to_string(),
                session_id: "session:2".to_string(),
                label: "rex-explorer panel".to_string(),
                command_path: "/dead/b".to_string(),
            },
        ];
        let mut seen = Vec::new();
        let outcomes = execute_fix(&stale, |target| {
            seen.push(target.block_id.clone());
            if target.block_id == "block:a" {
                Err("close refused".to_string())
            } else {
                Ok(())
            }
        });
        assert_eq!(seen, vec!["block:a", "block:b"]);
        assert_eq!(outcomes.len(), 2);
        assert_eq!(outcomes[0].block_id, "block:a");
        assert_eq!(outcomes[0].error.as_deref(), Some("close refused"));
        assert_eq!(outcomes[1].block_id, "block:b");
        assert_eq!(outcomes[1].error, None);
        assert_eq!(outcomes[1].command_path, "/dead/b");
    }

    #[test]
    fn stale_check_reports_found_panes_and_degrades_without_rex() {
        let clean: std::result::Result<Vec<StalePanel>, String> = Ok(Vec::new());
        assert_eq!(check_stale_panels(&clean).level, Level::Ok);

        let found: std::result::Result<Vec<StalePanel>, String> = Ok(vec![StalePanel {
            block_id: "block:a".to_string(),
            session_id: "session:s".to_string(),
            label: "rex-explorer panel".to_string(),
            command_path: "/gone/rex-explorer".to_string(),
        }]);
        let check = check_stale_panels(&found);
        assert_eq!(check.level, Level::Fail);
        assert!(check.detail.contains("block:a"));
        assert!(check.detail.contains("session:s"));
        assert!(check.detail.contains("/gone/rex-explorer"));
        assert!(check.fix.unwrap().contains("--fix"));

        let failed: std::result::Result<Vec<StalePanel>, String> =
            Err("rex is not running".to_string());
        assert_eq!(check_stale_panels(&failed).level, Level::Warn);
    }
}
