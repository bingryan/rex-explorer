//! Process spawns that retry transient ETXTBSY failures.
//!
//! On Linux a freshly replaced executable can briefly fail with ETXTBSY
//! (`Text file busy`, errno 26) while a forked sibling still holds the write
//! fd. Retrying with exponential backoff capped near one second avoids
//! turning that race into a failed command.

use std::process::{Child, Command, Output};
use std::time::Duration;

const TXTBSY_INITIAL_DELAY_MS: u64 = 10;
const TXTBSY_TOTAL_DELAY_CAP: Duration = Duration::from_millis(1000);

pub(crate) fn is_txtbsy(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(26)
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

/// Retry `run` while it fails with ETXTBSY, sleeping 10, 20, 40, … ms between
/// attempts until the accumulated delay would exceed one second. Any other
/// error, or the final ETXTBSY once the budget is spent, is returned unchanged.
pub(crate) fn retry_with_txtbsy<T>(
    mut run: impl FnMut() -> std::io::Result<T>,
    mut sleep: impl FnMut(Duration),
) -> std::io::Result<T> {
    let mut total = Duration::ZERO;
    let mut delay_ms = TXTBSY_INITIAL_DELAY_MS;
    loop {
        match run() {
            Ok(value) => return Ok(value),
            Err(error) if is_txtbsy(&error) => {
                let delay = Duration::from_millis(delay_ms);
                if total + delay > TXTBSY_TOTAL_DELAY_CAP {
                    return Err(error);
                }
                sleep(delay);
                total += delay;
                delay_ms *= 2;
            }
            Err(error) => return Err(error),
        }
    }
}

pub(crate) fn spawn_with_txtbsy_retry(command: &mut Command) -> std::io::Result<Child> {
    retry_with_txtbsy(|| command.spawn(), std::thread::sleep)
}

pub(crate) fn output_with_txtbsy_retry(command: &mut Command) -> std::io::Result<Output> {
    retry_with_txtbsy(|| command.output(), std::thread::sleep)
}

/// Write an executable script atomically: write and sync a temp file,
/// chmod it, then rename into place. Rename keeps the inode, so a forked
/// sibling that inherited the open write fd can still hit ETXTBSY when
/// executing the script on Linux; the production spawn retry covers that.
#[cfg(test)]
pub(crate) fn write_script(path: &std::path::Path, body: &str) {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::File::create(&tmp).unwrap();
    file.write_all(body.as_bytes()).unwrap();
    file.sync_all().unwrap();
    drop(file);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}
