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

/// Return the command name (basename) of the process `pid`, or `None` if no
/// such process exists.
///
/// Uses `ps` rather than `kill -0`: `ps` only reports real process ids (not
/// thread ids), and the command name lets callers detect a pid that was
/// recycled by an unrelated process, e.g. across a reboot.
pub fn pid_command(pid: u32) -> Option<String> {
    let output = Command::new("ps")
        .arg("-p")
        .arg(pid.to_string())
        .arg("-o")
        .arg("comm=")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let comm = String::from_utf8_lossy(&output.stdout);
    // macOS reports the full executable path; Linux reports the bare name.
    let name = Path::new(comm.trim()).file_name()?.to_string_lossy();
    Some(name.into_owned())
}

/// Returns true if `pid` is a live process whose command name is `expected`.
///
/// A bare pid check ([`is_pid_alive`]) is not enough to validate a pid
/// recorded in a state file: pids are recycled across reboots, and `kill -0`
/// even succeeds on thread ids of unrelated processes.
pub fn is_pid_command(pid: u32, expected: &str) -> bool {
    pid_command(pid).is_some_and(|comm| comm == expected)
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

#[cfg(test)]
mod tests {
    use super::{is_pid_alive, is_pid_command, pid_command};
    use std::process::Command;

    #[test]
    fn pid_command_reports_spawned_process_name() {
        let mut child = Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("sleep should spawn");
        assert_eq!(pid_command(child.id()).as_deref(), Some("sleep"));
        assert!(is_pid_command(child.id(), "sleep"));
        assert!(!is_pid_command(child.id(), "weston"));
        child.kill().expect("sleep should be killable");
        child.wait().expect("sleep should be reaped");
    }

    #[test]
    fn is_pid_command_rejects_alive_but_mismatched_process() {
        // The recycled-pid case: the pid is alive (it is this very test
        // process) but does not belong to the expected command.
        let pid = std::process::id();
        assert!(is_pid_alive(pid));
        assert!(!is_pid_command(pid, "weston"));
    }
}
