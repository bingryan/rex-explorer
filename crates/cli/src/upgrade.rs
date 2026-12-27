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
//! its own redirect-probe fallbacks. Setting `GITHUB_TOKEN` (or
//! `GH_TOKEN`) authenticates `api.github.com` requests only and raises
//! the anonymous API rate limit; the token travels in a private config
//! file, never on the command line.

use anyhow::{Context, Result, bail};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::setup;
use crate::spawn::output_with_txtbsy_retry;

const REPO: &str = "bingryan/rex-explorer";
const API_URL: &str = "https://api.github.com/repos/bingryan/rex-explorer/releases/latest";

/// The only host allowed to receive `GITHUB_TOKEN` / `GH_TOKEN`.
const TOKEN_HOST: &str = "api.github.com";

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A private scratch directory for auth configs and captured response metadata.
struct TempWorkspace {
    path: PathBuf,
}

impl TempWorkspace {
    fn new() -> Result<Self> {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "rex-explorer-http-{}-{seq}-{nanos}",
            std::process::id()
        ));
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder
            .create(&path)
            .with_context(|| format!("cannot create {}", path.display()))?;
        Ok(Self { path })
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Write a file readable only by its owner (0600).
fn write_private_file(path: &Path, contents: &str) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let mut file = options
        .open(path)
        .with_context(|| format!("cannot create {}", path.display()))?;
    file.write_all(contents.as_bytes())
        .with_context(|| format!("cannot write {}", path.display()))?;
    drop(file);
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("cannot secure {}", path.display()))?;
    Ok(())
}

fn write_curl_config(path: &Path, token: &str) -> Result<()> {
    // A curl config keeps the token off argv (and out of `ps`).
    let escaped = token.replace('\\', "\\\\").replace('"', "\\\"");
    write_private_file(
        path,
        &format!("header = \"Authorization: Bearer {escaped}\"\n"),
    )
}

fn write_wget_config(path: &Path, token: &str) -> Result<()> {
    write_private_file(path, &format!("header = Authorization: Bearer {token}\n"))
}

fn validate_token(key: &str, raw: &str) -> Result<Option<String>> {
    let token = raw.trim();
    if token.is_empty() {
        return Ok(None);
    }
    if token.chars().any(|c| c.is_control() || c.is_whitespace()) {
        bail!("{key} contains whitespace or control characters");
    }
    Ok(Some(token.to_string()))
}

/// The optional GitHub token, preferring `GITHUB_TOKEN` over `GH_TOKEN`.
fn configured_token() -> Result<Option<String>> {
    for key in ["GITHUB_TOKEN", "GH_TOKEN"] {
        match std::env::var(key) {
            Ok(value) => {
                if let Some(token) = validate_token(key, &value)? {
                    return Ok(Some(token));
                }
            }
            Err(std::env::VarError::NotPresent) => {}
            Err(std::env::VarError::NotUnicode(_)) => bail!("{key} is not valid UTF-8"),
        }
    }
    Ok(None)
}

fn url_scheme_and_host(url: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() {
        return None;
    }
    let hostport = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = if let Some(bracket) = hostport.strip_prefix('[') {
        bracket.split_once(']').map(|(host, _)| host)?
    } else {
        hostport.split(':').next()?
    };
    if host.is_empty() {
        None
    } else {
        Some((scheme, host))
    }
}

fn token_allowed(url: &str) -> bool {
    url_scheme_and_host(url).is_some_and(|(scheme, host)| {
        scheme.eq_ignore_ascii_case("https") && host.eq_ignore_ascii_case(TOKEN_HOST)
    })
}

fn token_for_url<'a>(url: &str, token: Option<&'a str>) -> Option<&'a str> {
    token.filter(|_| token_allowed(url))
}

fn add_curl_auth(
    cmd: &mut Command,
    url: &str,
    token: Option<&str>,
    workspace: &TempWorkspace,
) -> Result<()> {
    if let Some(token) = token_for_url(url, token) {
        let config = workspace.join("curl-auth.cfg");
        write_curl_config(&config, token)?;
        cmd.arg("--config").arg(&config);
    }
    Ok(())
}

fn tool_failure_detail(stderr: &str, status: &std::process::ExitStatus) -> String {
    let stderr = stderr.trim();
    if stderr.is_empty() {
        status.to_string()
    } else {
        stderr.lines().collect::<Vec<_>>().join("; ")
    }
}

fn header_value<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().rev().find_map(|line| {
        let (key, value) = line.trim().split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

fn human_duration(seconds: i64) -> String {
    let seconds = seconds.max(0);
    if seconds >= 3600 {
        format!("{} h", (seconds + 3599) / 3600)
    } else if seconds >= 60 {
        format!("{} min", (seconds + 59) / 60)
    } else {
        format!("{seconds} s")
    }
}

/// A short reason for non-2xx GitHub responses, with rate-limit reset time
/// when the headers carry it. Pure for tests.
pub fn http_failure_detail(status: u16, headers: &str, now_unix: i64) -> String {
    if status != 403 && status != 429 {
        return String::new();
    }
    let remaining =
        header_value(headers, "x-ratelimit-remaining").and_then(|value| value.parse::<u64>().ok());
    let reset =
        header_value(headers, "x-ratelimit-reset").and_then(|value| value.parse::<i64>().ok());
    let rate_limited = status == 429 || remaining == Some(0) || (status == 403 && reset.is_some());
    let mut parts = vec![if rate_limited {
        "rate limit exceeded".to_string()
    } else {
        "access denied".to_string()
    }];
    if rate_limited && let Some(reset) = reset {
        if reset > now_unix {
            parts.push(format!("resets in {}", human_duration(reset - now_unix)));
        } else {
            parts.push("reset time has passed".to_string());
        }
    }
    parts.join("; ")
}

fn api_error_message(status: u16, headers: &str, now_unix: i64) -> String {
    let detail = http_failure_detail(status, headers, now_unix);
    if detail.is_empty() {
        format!("GitHub API returned {status}")
    } else {
        format!("GitHub API returned {status} ({detail})")
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Pull a final HTTP status and headers out of `wget -S` stderr. Pure.
fn parse_status_and_headers(stderr: &str) -> Option<(u16, String)> {
    let mut status = None;
    let mut headers = String::new();
    for raw in stderr.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("HTTP/") {
            if let Some(code) = rest
                .split_whitespace()
                .nth(1)
                .and_then(|c| c.parse::<u16>().ok())
            {
                status = Some(code);
                headers.clear();
            }
        } else if status.is_some() && line.contains(':') {
            headers.push_str(line);
            headers.push('\n');
        }
    }
    status.map(|s| (s, headers))
}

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
    let token = configured_token()?;
    fetch_text_with(url, "curl", "wget", token.as_deref())
}

fn fetch_text_with(
    url: &str,
    curl_bin: &str,
    wget_bin: &str,
    token: Option<&str>,
) -> Result<String> {
    let workspace = TempWorkspace::new()?;
    let headers_path = workspace.join("headers.txt");
    let body_path = workspace.join("body.txt");
    let mut cmd = Command::new(curl_bin);
    cmd.args(["-sS", "-L", "-D"])
        .arg(&headers_path)
        .arg("-o")
        .arg(&body_path)
        .arg("-w")
        .arg("%{http_code}");
    add_curl_auth(&mut cmd, url, token, &workspace)?;
    cmd.arg(url);
    match output_with_txtbsy_retry(&mut cmd) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fetch_text_with_wget(url, wget_bin, token)
        }
        Err(error) => Err(error).with_context(|| format!("cannot run `{curl_bin}`")),
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            if !out.status.success() {
                bail!(
                    "`curl` could not reach {url}: {}",
                    tool_failure_detail(&stderr, &out.status)
                );
            }
            let status: u16 = String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse()
                .unwrap_or(0);
            let headers = std::fs::read_to_string(&headers_path).unwrap_or_default();
            if (200..=299).contains(&status) {
                let body = std::fs::read_to_string(&body_path)
                    .with_context(|| format!("cannot read response from {url}"))?;
                return Ok(body.trim().to_string());
            }
            bail!("{}", api_error_message(status, &headers, now_unix()));
        }
    }
}

fn fetch_text_with_wget(url: &str, wget_bin: &str, token: Option<&str>) -> Result<String> {
    let workspace = TempWorkspace::new()?;
    let mut cmd = Command::new(wget_bin);
    cmd.args(["-S", "-O", "-"]);
    if let Some(token) = token_for_url(url, token) {
        let config = workspace.join("wgetrc");
        write_wget_config(&config, token)?;
        // wget resends custom headers across redirects; API calls do not
        // redirect, so refusing redirects keeps the token on api.github.com.
        cmd.arg("--max-redirect=0");
        cmd.env("WGETRC", &config);
    }
    cmd.arg(url);
    match output_with_txtbsy_retry(&mut cmd) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            bail!("need `curl` or `wget` to talk to GitHub")
        }
        Err(error) => Err(error).with_context(|| format!("cannot run `{wget_bin}`")),
        Ok(out) if out.status.success() => {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            if let Some((status, headers)) = parse_status_and_headers(&stderr) {
                bail!("{}", api_error_message(status, &headers, now_unix()));
            }
            bail!(
                "`wget` could not reach {url}: {}",
                tool_failure_detail(&stderr, &out.status)
            );
        }
    }
}

/// Download a URL to a file.
fn fetch_to(url: &str, dest: &Path) -> Result<()> {
    let token = configured_token()?;
    fetch_to_with(url, dest, "curl", "wget", token.as_deref())
}

fn fetch_to_with(
    url: &str,
    dest: &Path,
    curl_bin: &str,
    wget_bin: &str,
    token: Option<&str>,
) -> Result<()> {
    let workspace = TempWorkspace::new()?;
    let headers_path = workspace.join("headers.txt");
    let mut cmd = Command::new(curl_bin);
    cmd.args(["-sS", "-L", "-D"])
        .arg(&headers_path)
        .arg("-o")
        .arg(dest)
        .arg("-w")
        .arg("%{http_code}");
    add_curl_auth(&mut cmd, url, token, &workspace)?;
    cmd.arg(url);
    match output_with_txtbsy_retry(&mut cmd) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fetch_to_with_wget(url, dest, wget_bin, token)
        }
        Err(error) => Err(error).with_context(|| format!("cannot run `{curl_bin}`")),
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            if !out.status.success() {
                let _ = std::fs::remove_file(dest);
                bail!(
                    "`curl` could not download {url}: {}",
                    tool_failure_detail(&stderr, &out.status)
                );
            }
            let status: u16 = String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse()
                .unwrap_or(0);
            if (200..=299).contains(&status) {
                return Ok(());
            }
            let _ = std::fs::remove_file(dest);
            let headers = std::fs::read_to_string(&headers_path).unwrap_or_default();
            let detail = http_failure_detail(status, &headers, now_unix());
            if detail.is_empty() {
                bail!("download failed: HTTP {status} for {url}");
            }
            bail!("download failed: HTTP {status} ({detail}) for {url}");
        }
    }
}

fn fetch_to_with_wget(url: &str, dest: &Path, wget_bin: &str, token: Option<&str>) -> Result<()> {
    let workspace = TempWorkspace::new()?;
    let mut cmd = Command::new(wget_bin);
    cmd.arg("-q").arg("-O").arg(dest);
    if let Some(token) = token_for_url(url, token) {
        let config = workspace.join("wgetrc");
        write_wget_config(&config, token)?;
        cmd.arg("--max-redirect=0");
        cmd.env("WGETRC", &config);
    }
    cmd.arg(url);
    match output_with_txtbsy_retry(&mut cmd) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            bail!("cannot download {url}: need `curl` or `wget`")
        }
        Err(error) => Err(error).with_context(|| format!("cannot run `{wget_bin}`")),
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let _ = std::fs::remove_file(dest);
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            bail!(
                "`wget` could not download {url}: {}",
                tool_failure_detail(&stderr, &out.status)
            );
        }
    }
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
/// Existing symlinks are replaced and missing ones are created; a real file
/// the user put in the bin dir (cargo install, a copy) survives, same rule
/// as uninstall.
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
        match std::fs::symlink_metadata(&link) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                std::fs::remove_file(&link)
                    .with_context(|| format!("cannot remove {}", link.display()))?;
                std::os::unix::fs::symlink(&target, &link).with_context(|| {
                    format!("cannot link {} -> {}", link.display(), target.display())
                })?;
                relinked += 1;
            }
            Ok(_) => {
                println!("skipping {}: a real file is in the way", link.display());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::os::unix::fs::symlink(&target, &link).with_context(|| {
                    format!("cannot link {} -> {}", link.display(), target.display())
                })?;
                relinked += 1;
            }
            Err(error) => {
                return Err(error).with_context(|| format!("cannot inspect {}", link.display()));
            }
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
    let current = env!("CARGO_PKG_VERSION");
    if let Some(from) = from_post_install {
        // The pre-upgrade binary hands off by real path, so `install_layout`
        // cannot see the installer symlink. Recover the version directory
        // from the executable itself and only relink a bin dir whose
        // `rex-explorer` symlink proves it belongs to this install.
        let layout = setup::install_layout(&exe);
        let version_dir = version_dir_for(&exe);
        let root = version_dir
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(|| layout.as_ref().map(|(_, root)| root.clone()))
            .unwrap_or_default();
        let bin_dir = layout.map(|(bin_dir, _)| bin_dir).or_else(|| {
            let bin_dir = post_install_bin_dir()?;
            let version_dir = version_dir.as_deref()?;
            link_resolves_into_install(&bin_dir, version_dir).then_some(bin_dir)
        });
        return run_post_install(
            &root,
            bin_dir.as_deref(),
            version_dir.as_deref(),
            from,
            current,
        );
    }

    let Some((bin_dir, root)) = setup::install_layout(&exe) else {
        bail!(
            "this binary was not placed by install.sh (source build, cargo install, or a copy) \
— upgrade by re-running the install one-liner"
        );
    };
    let os = cmd_out(Command::new("uname").arg("-s")).context("cannot detect the OS")?;
    let arch = cmd_out(Command::new("uname").arg("-m")).context("cannot detect the CPU")?;
    let Some(triple) = target_triple(&os, &arch) else {
        bail!(
            "no prebuilt release for {os} {arch}; build from source or re-run the install one-liner"
        );
    };

    let json = fetch_text(API_URL).context("cannot ask GitHub for the latest release")?;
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
        .env("REX_EXPLORER_BIN_DIR", bin_dir)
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
fn run_post_install(
    root: &Path,
    bin_dir: Option<&Path>,
    version_dir: Option<&Path>,
    from: &str,
    current: &str,
) -> Result<()> {
    if from == current {
        return Ok(());
    }
    println!("completing the upgrade to {current} in the new binary");
    post_install_relink(bin_dir, version_dir);
    sync_plugins_after_upgrade();
    rewire_adapter(root, from, current);
    respawn_panels(root);
    println!("check the result with `rex-explorer doctor`");
    Ok(())
}

/// Upgrade user copies of bundled plugins that the new release ships with a
/// newer manifest version. Runs best-effort during post-install; the standard
/// env opt-out and sync lock apply.
fn sync_plugins_after_upgrade() {
    let data_dir = crate::data_dir();
    let plugins_dir = data_dir.join("plugins");
    if !plugins_dir.is_dir() {
        return;
    }
    let db_path = data_dir.join("database.sqlite");
    let mut db = match rex_explorer_storage::Database::open(&db_path) {
        Ok(db) => db,
        Err(error) => {
            println!("warning: could not open the plugin database: {error}");
            return;
        }
    };
    if let Err(error) = db.migrate() {
        println!("warning: could not prepare the plugin database: {error}");
        return;
    }
    let notes = crate::plugin_cmd::sync_bundled_upgrades(&db, &plugins_dir);
    for note in &notes {
        println!("{note}");
    }
    if let Err(error) =
        crate::plugin_cmd::sync_plugins(&db, crate::plugin_cmd::scan_all_entries(&plugins_dir))
    {
        println!("warning: could not refresh plugin records: {error}");
    }
}

/// Link every binary the new release ships into the bin dir. The pre-upgrade
/// binary runs `relink` too, but its copy of the binary list predates any
/// binary a newer release added; running it again here picks those up.
/// Idempotent: existing symlinks are re-pointed, real files are left alone.
fn post_install_relink(bin_dir: Option<&Path>, version_dir: Option<&Path>) {
    let (Some(bin_dir), Some(version_dir)) = (bin_dir, version_dir) else {
        return;
    };
    match relink(bin_dir, version_dir) {
        Ok(relinked) => println!(
            "linked {relinked} binary symlink(s) from {}",
            version_dir.display()
        ),
        Err(error) => println!("warning: could not refresh the binary symlinks: {error:#}"),
    }
}

/// The `<root>/v<version>` directory when the running binary sits inside an
/// installed release (`<root>/v<version>/bin/rex-explorer`), whether it was
/// invoked through the bin-dir symlink or directly (the post-install handoff).
fn version_dir_for(exe: &Path) -> Option<PathBuf> {
    let target = std::fs::canonicalize(exe).ok()?;
    let version_dir = target.parent()?.parent()?;
    let name = version_dir.file_name()?.to_str()?;
    if !name.starts_with('v') || !version_dir.join("lua").is_dir() {
        return None;
    }
    Some(version_dir.to_path_buf())
}

/// The installer's bin dir when the post-install handoff arrived by real
/// path: the explicit override, else install.sh's `~/.local/bin` default.
fn post_install_bin_dir() -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("REX_EXPLORER_BIN_DIR").filter(|value| !value.is_empty())
    {
        return Some(PathBuf::from(value));
    }
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(|home| PathBuf::from(home).join(".local/bin"))
}

/// Whether `<bin_dir>/rex-explorer` is a symlink resolving into this
/// install's data root — that version's directory or any
/// `<data_dir>/v<version>/bin/` under it. Keeps a real-path handoff from
/// relinking into a custom unrelated bin dir just because env or HOME
/// names it.
fn link_resolves_into_install(bin_dir: &Path, version_dir: &Path) -> bool {
    let link = bin_dir.join("rex-explorer");
    let Ok(metadata) = std::fs::symlink_metadata(&link) else {
        return false;
    };
    if !metadata.file_type().is_symlink() {
        return false;
    }
    let Ok(target) = std::fs::canonicalize(&link) else {
        return false;
    };
    let Some(data_root) = version_dir.parent() else {
        return false;
    };
    let Ok(data_root) = std::fs::canonicalize(data_root) else {
        return false;
    };
    let Ok(relative) = target.strip_prefix(&data_root) else {
        return false;
    };
    let mut components = relative.components();
    let Some(version) = components.next().and_then(|c| c.as_os_str().to_str()) else {
        return false;
    };
    if !version.starts_with('v') {
        return false;
    }
    let in_version_bin = components
        .next()
        .is_some_and(|component| component.as_os_str() == "bin")
        && components.next().is_some();
    let in_this_version =
        std::fs::canonicalize(version_dir).is_ok_and(|version_dir| target.starts_with(version_dir));
    in_version_bin || in_this_version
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
    use crate::spawn::write_script;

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
        assert_eq!(relinked, 4);
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            dir.join("bin_new/bin/rex-explorer")
        );
        assert_eq!(std::fs::read_to_string(&own).unwrap(), "mine");
        for binary in setup::BINARIES {
            if *binary == "rex-explorer-plugin-example" {
                continue;
            }
            assert_eq!(
                std::fs::read_link(dir.join(binary)).unwrap(),
                dir.join("bin_new/bin").join(binary),
                "{binary} must be linked after relink"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn relink_creates_a_new_binary_symlink() {
        let dir = std::env::temp_dir().join(format!(
            "rex-upgrade-test-{}",
            std::process::id() as u128 * 1_000_000 + 23
        ));
        std::fs::create_dir_all(dir.join("bin_new/bin")).unwrap();
        for name in setup::BINARIES {
            std::fs::write(dir.join("bin_new/bin").join(name), b"new").unwrap();
        }
        let link = dir.join("rex-explorer-plugin-github");
        let relinked = relink(&dir, &dir.join("bin_new")).unwrap();
        assert_eq!(relinked, setup::BINARIES.len());
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            dir.join("bin_new/bin/rex-explorer-plugin-github")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn post_install_relinks_a_missing_plugin_binary() {
        let dir = std::env::temp_dir().join(format!(
            "rex-upgrade-test-{}",
            std::process::id() as u128 * 1_000_000 + 29
        ));
        let root = dir.join("rex-explorer");
        let version_dir = root.join("v0.3.0");
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(version_dir.join("bin")).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        for name in setup::BINARIES {
            std::fs::write(version_dir.join("bin").join(name), b"new").unwrap();
        }
        // An older release linked only the binaries it knew about.
        for name in setup::BINARIES {
            if *name == "rex-explorer-plugin-github" {
                continue;
            }
            std::os::unix::fs::symlink(version_dir.join("bin").join(name), bin_dir.join(name))
                .unwrap();
        }
        assert!(!bin_dir.join("rex-explorer-plugin-github").exists());

        post_install_relink(Some(&bin_dir), Some(&version_dir));

        let link = bin_dir.join("rex-explorer-plugin-github");
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            version_dir.join("bin/rex-explorer-plugin-github")
        );
        // Running it again is a no-op that leaves the links in place.
        post_install_relink(Some(&bin_dir), Some(&version_dir));
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            version_dir.join("bin/rex-explorer-plugin-github")
        );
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

    fn shell_quote(value: &str) -> String {
        format!("'{}'", value.replace('\'', "'\\''"))
    }

    fn fake_curl(
        dir: &Path,
        name: &str,
        status: &str,
        headers: &str,
        body: &str,
        argv_log: &Path,
        config_capture: &Path,
    ) -> PathBuf {
        let script = dir.join(name);
        let source = format!(
            r#"#!/bin/sh
: > {argv_log}
for arg in "$@"; do
  printf '%s\n' "$arg" >> {argv_log}
done
hdr=""
out=""
while [ $# -gt 0 ]; do
  case "$1" in
    -D) shift; hdr="$1" ;;
    -o) shift; out="$1" ;;
    --config) shift; cp "$1" {cfg} 2>/dev/null || true ;;
  esac
  shift
done
if [ -n "$hdr" ]; then printf '%s' {headers} > "$hdr"; fi
if [ -n "$out" ]; then printf '%s' {body} > "$out"; fi
printf '%s' {status}
exit 0
"#,
            argv_log = shell_quote(&argv_log.to_string_lossy()),
            cfg = shell_quote(&config_capture.to_string_lossy()),
            headers = shell_quote(headers),
            body = shell_quote(body),
            status = shell_quote(status),
        );
        write_script(&script, &source);
        script
    }

    fn fake_wget(
        dir: &Path,
        name: &str,
        body: &str,
        argv_log: &Path,
        called_marker: &Path,
        wgetrc_capture: &Path,
    ) -> PathBuf {
        let script = dir.join(name);
        let source = format!(
            r#"#!/bin/sh
: > {called}
: > {argv_log}
out=""
prev=""
for arg in "$@"; do
  printf '%s\n' "$arg" >> {argv_log}
  if [ "$prev" = "-O" ]; then out="$arg"; fi
  prev="$arg"
done
if [ -n "$WGETRC" ]; then cp "$WGETRC" {wgetrc} 2>/dev/null || true; else printf 'none' > {wgetrc}; fi
if [ -n "$out" ] && [ "$out" != "-" ]; then
  printf '%s' {body} > "$out"
else
  printf '%s' {body}
fi
exit 0
"#,
            called = shell_quote(&called_marker.to_string_lossy()),
            argv_log = shell_quote(&argv_log.to_string_lossy()),
            wgetrc = shell_quote(&wgetrc_capture.to_string_lossy()),
            body = shell_quote(body),
        );
        write_script(&script, &source);
        script
    }

    #[test]
    fn rate_limit_403_reports_status_and_reset() {
        let tmp = tempfile::tempdir().unwrap();
        let argv = tmp.path().join("argv.log");
        let cfg = tmp.path().join("cfg.capture");
        std::fs::write(&cfg, "none").unwrap();
        let reset = now_unix() + 37 * 60;
        let headers =
            format!("HTTP/2 403\r\nX-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: {reset}\r\n\r\n");
        let curl = fake_curl(tmp.path(), "curl", "403", &headers, "", &argv, &cfg);
        let err = fetch_text_with(
            "https://api.github.com/repos/x/y/releases/latest",
            curl.to_str().unwrap(),
            "wget",
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("GitHub API returned 403"), "{err}");
        assert!(err.contains("rate limit exceeded"), "{err}");
        assert!(err.contains("resets in 37 min"), "{err}");
    }

    #[test]
    fn rate_limit_detail_rounds_reset_and_handles_missing_headers() {
        let headers = "HTTP/2 403\r\nX-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: 100000\r\n";
        assert_eq!(
            api_error_message(403, headers, 100000 - 37 * 60),
            "GitHub API returned 403 (rate limit exceeded; resets in 37 min)"
        );
        assert_eq!(
            api_error_message(403, "HTTP/2 403\r\nX-RateLimit-Remaining: 0\r\n", 0),
            "GitHub API returned 403 (rate limit exceeded)"
        );
        assert_eq!(api_error_message(404, "", 0), "GitHub API returned 404");
    }

    #[test]
    fn missing_curl_falls_back_to_wget() {
        let tmp = tempfile::tempdir().unwrap();
        let missing_curl = tmp.path().join("no-curl");
        let argv = tmp.path().join("wget-argv.log");
        let called = tmp.path().join("called");
        let wgetrc = tmp.path().join("wgetrc.capture");
        let wget = fake_wget(
            tmp.path(),
            "wget",
            r#"{"tag_name":"v1.2.3"}"#,
            &argv,
            &called,
            &wgetrc,
        );
        let body = fetch_text_with(
            "https://api.github.com/repos/x/y/releases/latest",
            missing_curl.to_str().unwrap(),
            wget.to_str().unwrap(),
            None,
        )
        .unwrap();
        assert_eq!(body, r#"{"tag_name":"v1.2.3"}"#);
        assert!(called.exists());
    }

    #[test]
    fn failing_curl_does_not_fall_back_to_wget() {
        let tmp = tempfile::tempdir().unwrap();
        let argv = tmp.path().join("curl-argv.log");
        let cfg = tmp.path().join("cfg.capture");
        std::fs::write(&cfg, "none").unwrap();
        let curl = fake_curl(
            tmp.path(),
            "curl",
            "403",
            "HTTP/2 403\r\nX-RateLimit-Remaining: 0\r\n",
            "",
            &argv,
            &cfg,
        );
        let wget_argv = tmp.path().join("wget-argv.log");
        let called = tmp.path().join("wget-called");
        let wgetrc = tmp.path().join("wgetrc.capture");
        let wget = fake_wget(tmp.path(), "wget", "{}", &wget_argv, &called, &wgetrc);
        let err = fetch_text_with(
            "https://api.github.com/repos/x/y/releases/latest",
            curl.to_str().unwrap(),
            wget.to_str().unwrap(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("GitHub API returned 403"), "{err}");
        assert!(!called.exists(), "wget ran even though curl is installed");
    }

    #[test]
    fn missing_curl_and_wget_reports_the_installer_hint() {
        let tmp = tempfile::tempdir().unwrap();
        let missing_curl = tmp.path().join("no-curl");
        let missing_wget = tmp.path().join("no-wget");
        let err = fetch_text_with(
            "https://api.github.com/repos/x/y/releases/latest",
            missing_curl.to_str().unwrap(),
            missing_wget.to_str().unwrap(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert_eq!(err, "need `curl` or `wget` to talk to GitHub");
    }

    #[test]
    fn token_header_travels_in_private_config_not_argv() {
        let tmp = tempfile::tempdir().unwrap();
        let argv = tmp.path().join("argv.log");
        let cfg = tmp.path().join("cfg.capture");
        std::fs::write(&cfg, "none").unwrap();
        let curl = fake_curl(
            tmp.path(),
            "curl",
            "200",
            "",
            r#"{"tag_name":"v9.9.9"}"#,
            &argv,
            &cfg,
        );
        let body = fetch_text_with(
            "https://api.github.com/repos/x/y/releases/latest",
            curl.to_str().unwrap(),
            "wget",
            Some("secret-token"),
        )
        .unwrap();
        assert_eq!(body, r#"{"tag_name":"v9.9.9"}"#);
        let config = std::fs::read_to_string(&cfg).unwrap();
        assert!(
            config.contains("Authorization: Bearer secret-token"),
            "{config}"
        );
        let args = std::fs::read_to_string(&argv).unwrap();
        assert!(
            !args.contains("secret-token"),
            "token leaked onto argv: {args}"
        );
        assert!(args.contains("--config"), "{args}");
    }

    #[test]
    fn token_is_not_sent_to_non_github_hosts() {
        let tmp = tempfile::tempdir().unwrap();
        let argv = tmp.path().join("argv.log");
        let cfg = tmp.path().join("cfg.capture");
        std::fs::write(&cfg, "none").unwrap();
        let curl = fake_curl(tmp.path(), "curl", "200", "", r#"{"ok":true}"#, &argv, &cfg);
        let body = fetch_text_with(
            "https://example.com/data.json",
            curl.to_str().unwrap(),
            "wget",
            Some("secret-token"),
        )
        .unwrap();
        assert_eq!(body, r#"{"ok":true}"#);
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "none");
        let args = std::fs::read_to_string(&argv).unwrap();
        assert!(!args.contains("secret-token"), "{args}");
        assert!(!args.contains("--config"), "{args}");
    }

    #[test]
    fn token_hosts_are_exact_allowlisted_https_hosts() {
        assert!(token_allowed("https://api.github.com/repos/x"));
        assert!(!token_allowed("https://github.com/x/y/releases/download/z"));
        assert!(!token_allowed("https://objects.githubusercontent.com/foo"));
        assert!(!token_allowed("https://api.github.com.evil.example/x"));
        assert!(!token_allowed("https://example.com/x"));
        assert!(!token_allowed("http://api.github.com/x"));
    }

    #[test]
    fn wget_token_refuses_redirects_and_uses_env_config() {
        let tmp = tempfile::tempdir().unwrap();
        let missing_curl = tmp.path().join("no-curl");
        let argv = tmp.path().join("wget-argv.log");
        let called = tmp.path().join("called");
        let wgetrc = tmp.path().join("wgetrc.capture");
        let wget = fake_wget(
            tmp.path(),
            "wget",
            r#"{"tag_name":"v1.2.3"}"#,
            &argv,
            &called,
            &wgetrc,
        );
        let body = fetch_text_with(
            "https://api.github.com/repos/x/y/releases/latest",
            missing_curl.to_str().unwrap(),
            wget.to_str().unwrap(),
            Some("secret-token"),
        )
        .unwrap();
        assert_eq!(body, r#"{"tag_name":"v1.2.3"}"#);
        let args = std::fs::read_to_string(&argv).unwrap();
        assert!(args.contains("--max-redirect=0"), "{args}");
        assert!(!args.contains("secret-token"), "{args}");
        let config = std::fs::read_to_string(&wgetrc).unwrap();
        assert!(
            config.contains("Authorization: Bearer secret-token"),
            "{config}"
        );
    }

    #[test]
    fn asset_downloads_never_receive_the_token() {
        let tmp = tempfile::tempdir().unwrap();
        let token = Some("secret-token");
        let asset_url = "https://github.com/bingryan/rex-explorer/releases/download/v1/file.tar.gz";

        let curl_argv = tmp.path().join("curl-argv.log");
        let curl_cfg = tmp.path().join("curl-cfg.capture");
        std::fs::write(&curl_cfg, "none").unwrap();
        let curl = fake_curl(
            tmp.path(),
            "curl",
            "200",
            "",
            "tarball-bytes",
            &curl_argv,
            &curl_cfg,
        );
        let dest = tmp.path().join("curl-asset.tar.gz");
        fetch_to_with(asset_url, &dest, curl.to_str().unwrap(), "wget", token).unwrap();
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "tarball-bytes");
        assert_eq!(std::fs::read_to_string(&curl_cfg).unwrap(), "none");
        let curl_args = std::fs::read_to_string(&curl_argv).unwrap();
        assert!(!curl_args.contains("secret-token"), "{curl_args}");
        assert!(!curl_args.contains("--config"), "{curl_args}");

        let missing_curl = tmp.path().join("no-curl");
        let wget_argv = tmp.path().join("wget-argv.log");
        let called = tmp.path().join("wget-called");
        let wgetrc = tmp.path().join("wgetrc.capture");
        let wget = fake_wget(
            tmp.path(),
            "wget",
            "tarball-bytes",
            &wget_argv,
            &called,
            &wgetrc,
        );
        let wget_dest = tmp.path().join("wget-asset.tar.gz");
        fetch_to_with(
            asset_url,
            &wget_dest,
            missing_curl.to_str().unwrap(),
            wget.to_str().unwrap(),
            token,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&wget_dest).unwrap(),
            "tarball-bytes"
        );
        assert_eq!(std::fs::read_to_string(&wgetrc).unwrap(), "none");
        let wget_args = std::fs::read_to_string(&wget_argv).unwrap();
        assert!(!wget_args.contains("secret-token"), "{wget_args}");
        assert!(!wget_args.contains("--max-redirect=0"), "{wget_args}");
    }

    #[test]
    fn curl_config_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("auth.cfg");
        write_curl_config(&cfg, "token").unwrap();
        let mode = std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(
            std::fs::read_to_string(&cfg).unwrap(),
            "header = \"Authorization: Bearer token\"\n"
        );
    }
}
