//! Shared `rex run --split` block launcher used by the viewer and editor
//! splits. Arguments are passed without a shell; the new block id is parsed
//! from `rex run --json`.

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

/// Parameters for one `rex run --split` invocation.
pub struct SplitRun<'a> {
    pub rex: &'a str,
    pub session: &'a str,
    pub anchor: &'a str,
    pub split: &'a str,
    pub ratio: Option<&'a str>,
    pub label: &'a str,
    pub cwd: &'a Path,
    pub program: &'a Path,
    pub args: &'a [OsString],
}

/// Launch `program` with `args` in a new split beside `anchor`, returning the
/// new block id when `rex run --json` succeeds.
pub fn run_split_block(launch: &SplitRun<'_>) -> Option<String> {
    let mut command = Command::new(launch.rex);
    command.args([
        "--autostart=false",
        "-s",
        launch.session,
        "run",
        "--json",
        "--focus=false",
        "--shell=none",
    ]);
    command.arg(format!("--label={}", launch.label));
    command.args(["-b", launch.anchor, "--split", launch.split]);
    if let Some(ratio) = launch.ratio {
        command.args(["--ratio", ratio]);
    }
    command
        .arg("-c")
        .arg(launch.cwd)
        .arg("--")
        .arg(launch.program)
        .args(launch.args);
    let output = crate::spawn::output_with_txtbsy_retry(&mut command).ok()?;
    if !output.status.success() {
        return None;
    }
    first_block_id(&String::from_utf8_lossy(&output.stdout))
}

/// First block id from `{"block_ids":["block:…"]}`.
pub fn first_block_id(json: &str) -> Option<String> {
    let value = serde_json::from_str::<serde_json::Value>(json).ok()?;
    value
        .get("block_ids")
        .and_then(|ids| ids.as_array())
        .and_then(|ids| ids.first())
        .and_then(|id| id.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_first_block_id() {
        assert_eq!(
            first_block_id(r#"{"block_ids":["block:1","block:2"]}"#),
            Some("block:1".to_string())
        );
        assert_eq!(first_block_id(r#"{"block_ids":[]}"#), None);
        assert_eq!(first_block_id(r#"{"block_ids":["  "]}"#), None);
        assert_eq!(first_block_id("not json"), None);
    }
}
