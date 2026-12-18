use anyhow::{bail, Context, Result};
use rex_explorer_core::Project;
use std::process::Command;

/// Build the `rex window new <name> --cwd <root> --json` command without
/// spawning it. The child inherits the current environment by default.
pub fn build_command(program: &str, project: &Project) -> Command {
    let mut cmd = Command::new(program);
    cmd.arg("window")
        .arg("new")
        .arg(&project.name)
        .arg("--cwd")
        .arg(&project.root_path)
        .arg("--json");
    cmd
}

/// Open the project in a new Rex Terminal window via the `rex` CLI.
///
/// `REX_EXPLORER_REX_BIN` overrides the binary (default `rex`). Returns the
/// `window_id` from the JSON response, falling back to trimmed stdout.
pub fn open_in_rex(project: &Project) -> Result<String> {
    let program = std::env::var("REX_EXPLORER_REX_BIN")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "rex".to_string());

    let output = build_command(&program, project)
        .output()
        .with_context(|| format!("failed to run rex binary `{program}`"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("exit status {}", output.status)
        };
        bail!("rex command `{program}` failed: {detail}");
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        bail!("rex command `{program}` returned no output");
    }
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Some(id) = value
            .get("window_id")
            .and_then(|v| v.as_str())
            .filter(|id| !id.trim().is_empty())
        {
            return Ok(id.to_string());
        }
        bail!("rex command `{program}` returned JSON without window_id");
    }
    Ok(trimmed.to_string())
}
