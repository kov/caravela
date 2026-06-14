//! Small cross-platform process helpers shared by the display and session
//! managers.

use std::process::{Command, Stdio};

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
