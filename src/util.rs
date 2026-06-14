//! Small cross-platform process and locking helpers shared by the display and
//! session managers.

use std::fs::{File, OpenOptions};
use std::path::Path;
use std::process::{Command, Stdio};

/// Holds an exclusive advisory lock on a file; released when dropped.
///
/// Used to serialise "start the shared resource if it isn't running" so two
/// processes racing to launch (e.g. weston, or the browser) don't both spawn.
pub struct FileLock {
    _file: File,
}

/// Acquire an exclusive advisory lock on `path`, blocking until it is free.
///
/// The lock is advisory (other lockers cooperate) and is released when the
/// returned guard is dropped or the process exits.
pub fn acquire_lock(path: &Path) -> Result<FileLock, String> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(|err| format!("failed to open lock file {}: {err}", path.display()))?;
    file.lock()
        .map_err(|err| format!("failed to acquire lock {}: {err}", path.display()))?;
    Ok(FileLock { _file: file })
}

/// Returns true if a process with `pid` exists and is signalable.
///
/// Uses `kill -0` rather than `/proc` so it works on both Linux and macOS.
pub fn is_pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Send SIGTERM to `pid`.
pub fn terminate_pid(pid: u32) -> Result<(), String> {
    let status = Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .status()
        .map_err(|err| format!("failed to execute kill for pid {pid}: {err}"))?;
    if !status.success() {
        return Err(format!("kill failed for pid {pid} with status {status}"));
    }
    Ok(())
}
