//! Persistent browser session.
//!
//! Launches a browser with `--remote-debugging-port` so subsequent commands
//! can attach over CDP, act, and detach — the session survives across many
//! CLI invocations until explicitly stopped.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::util::{acquire_lock, is_pid_alive, is_pid_command, pid_command, terminate_pid};

/// Default CDP remote-debugging port.
pub const DEFAULT_PORT: u16 = 9222;

#[derive(Debug, Clone)]
pub struct BrowseSession {
    pub pid: u32,
    pub port: u16,
    pub profile_dir: PathBuf,
    /// Command name of the browser process, captured at launch. `None` for
    /// state files written before comm tracking existed.
    pub comm: Option<String>,
}

impl BrowseSession {
    /// True if the recorded pid still belongs to the browser process that was
    /// launched. Pids are recycled across reboots, so a bare liveness check
    /// would trust a stale state file — and `stop` could then signal an
    /// unrelated process.
    fn is_live(&self) -> bool {
        match &self.comm {
            Some(comm) => is_pid_command(self.pid, comm),
            None => is_pid_alive(self.pid),
        }
    }
}

pub struct SessionManager {
    browse_dir: PathBuf,
    state_file: PathBuf,
    lock_file: PathBuf,
}

impl SessionManager {
    /// Create a manager rooted at `browse_dir` (typically
    /// [`crate::config::CaravelaConfig::browse_dir`]).
    pub fn new(browse_dir: impl Into<PathBuf>) -> Self {
        let browse_dir = browse_dir.into();
        Self {
            state_file: browse_dir.join("session.state"),
            lock_file: browse_dir.join("session.lock"),
            browse_dir,
        }
    }

    pub fn start(
        &self,
        binary: &Path,
        profile_dir: &Path,
        port: u16,
        launch_env: &[(String, String)],
        extra_args: &[String],
    ) -> Result<BrowseSession, String> {
        self.ensure_browse_dir()?;

        if let Some(existing) = self.read_state()? {
            if existing.is_live() {
                return Err(format!(
                    "browse session already running (pid={}, port={})",
                    existing.pid, existing.port
                ));
            }
            let _ = fs::remove_file(&self.state_file);
        }

        fs::create_dir_all(profile_dir).map_err(|err| {
            format!(
                "failed to create browser profile {}: {err}",
                profile_dir.display()
            )
        })?;

        let mut cmd = Command::new(binary);
        cmd.arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg(format!("--remote-debugging-port={port}"))
            .arg("--no-first-run")
            .arg("--no-default-browser-check");

        for (key, value) in launch_env {
            cmd.env(key, value);
        }
        for arg in extra_args {
            cmd.arg(arg);
        }

        cmd.arg("about:blank");
        cmd.stdout(Stdio::null()).stderr(Stdio::null());

        let child = cmd
            .spawn()
            .map_err(|err| format!("failed to launch browser {}: {err}", binary.display()))?;
        let pid = child.id();

        // Poll the CDP endpoint until it responds.
        let cdp_url = format!("http://127.0.0.1:{port}/json/version");
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|err| format!("failed to create HTTP client: {err}"))?;

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut cdp_ok = false;
        while Instant::now() < deadline {
            if !is_pid_alive(pid) {
                return Err("browser exited before CDP became available".to_string());
            }
            if client.get(&cdp_url).send().is_ok() {
                cdp_ok = true;
                break;
            }
            thread::sleep(Duration::from_millis(200));
        }

        if !cdp_ok {
            let _ = terminate_pid(pid);
            return Err(format!(
                "CDP endpoint {cdp_url} did not become available in time"
            ));
        }

        let session = BrowseSession {
            pid,
            port,
            profile_dir: profile_dir.to_path_buf(),
            comm: pid_command(pid),
        };
        self.write_state(&session)?;
        Ok(session)
    }

    /// Return the running session if there is one, otherwise start a new one.
    ///
    /// Concurrency-safe: the check-and-start is serialised by an advisory file
    /// lock, so concurrent callers reuse one shared browser rather than racing
    /// to launch two Chrome processes against the same profile.
    pub fn ensure_running(
        &self,
        binary: &Path,
        profile_dir: &Path,
        port: u16,
        launch_env: &[(String, String)],
        extra_args: &[String],
    ) -> Result<BrowseSession, String> {
        if let Some(session) = self.status()? {
            return Ok(session);
        }
        self.ensure_browse_dir()?;
        let _lock = acquire_lock(&self.lock_file)?;
        // Re-check under the lock in case another process started it first.
        if let Some(session) = self.status()? {
            return Ok(session);
        }
        self.start(binary, profile_dir, port, launch_env, extra_args)
    }

    pub fn stop(&self) -> Result<(), String> {
        let Some(session) = self.read_state()? else {
            return Ok(());
        };
        // Only signal the pid if it still belongs to the launched browser —
        // it may have been recycled by an unrelated process since the state
        // was written.
        if session.is_live() {
            let _ = terminate_pid(session.pid);
        }
        let _ = fs::remove_file(&self.state_file);
        Ok(())
    }

    pub fn status(&self) -> Result<Option<BrowseSession>, String> {
        let Some(session) = self.read_state()? else {
            return Ok(None);
        };
        if !session.is_live() {
            let _ = fs::remove_file(&self.state_file);
            return Ok(None);
        }
        Ok(Some(session))
    }

    /// Return the port of the running session, or an error if none is running.
    pub fn require_port(&self) -> Result<u16, String> {
        self.status()?
            .map(|s| s.port)
            .ok_or_else(|| "no browse session running; run `caravela session start`".to_string())
    }

    pub fn read_state(&self) -> Result<Option<BrowseSession>, String> {
        let text = match fs::read_to_string(&self.state_file) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(format!(
                    "failed to read {}: {err}",
                    self.state_file.display()
                ));
            }
        };

        let mut pid = None;
        let mut port = None;
        let mut profile_dir = None;
        let mut comm = None;

        for line in text.lines() {
            let mut parts = line.splitn(2, '=');
            let key = parts.next().unwrap_or("").trim();
            let value = parts.next().unwrap_or("").trim();
            match key {
                "pid" => pid = value.parse::<u32>().ok(),
                "port" => port = value.parse::<u16>().ok(),
                "profile_dir" => profile_dir = Some(PathBuf::from(value)),
                "comm" => comm = Some(value.to_string()),
                _ => {}
            }
        }

        let session = BrowseSession {
            pid: pid.ok_or_else(|| "state missing pid".to_string())?,
            port: port.ok_or_else(|| "state missing port".to_string())?,
            profile_dir: profile_dir.ok_or_else(|| "state missing profile_dir".to_string())?,
            comm,
        };
        Ok(Some(session))
    }

    fn ensure_browse_dir(&self) -> Result<(), String> {
        fs::create_dir_all(&self.browse_dir)
            .map_err(|err| format!("failed to create {}: {err}", self.browse_dir.display()))
    }

    fn write_state(&self, session: &BrowseSession) -> Result<(), String> {
        let mut body = format!(
            "pid={}\nport={}\nprofile_dir={}\n",
            session.pid,
            session.port,
            session.profile_dir.display(),
        );
        if let Some(comm) = &session.comm {
            body.push_str(&format!("comm={comm}\n"));
        }
        fs::write(&self.state_file, body)
            .map_err(|err| format!("failed to write {}: {err}", self.state_file.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::SessionManager;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time should be after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!("caravela-session-{name}-{nanos}"))
    }

    #[test]
    fn status_returns_none_without_state() {
        let dir = unique_temp_dir("status-empty");
        fs::create_dir_all(&dir).expect("dir should exist");
        let manager = SessionManager::new(&dir);
        assert!(manager.status().expect("status should work").is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_without_state_is_ok() {
        let dir = unique_temp_dir("stop-empty");
        fs::create_dir_all(&dir).expect("dir should exist");
        SessionManager::new(&dir)
            .stop()
            .expect("stop should not fail");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_state_parses_written_state() {
        let dir = unique_temp_dir("read-state");
        fs::create_dir_all(&dir).expect("dir should exist");
        let manager = SessionManager::new(&dir);
        fs::write(
            dir.join("session.state"),
            "pid=12345\nport=9222\nprofile_dir=/tmp/test-profile\n",
        )
        .expect("state should be written");

        let session = manager
            .read_state()
            .expect("read_state should succeed")
            .expect("session should exist");
        assert_eq!(session.pid, 12345);
        assert_eq!(session.port, 9222);
        assert_eq!(session.profile_dir, PathBuf::from("/tmp/test-profile"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_cleans_stale_state() {
        let dir = unique_temp_dir("stale-state");
        fs::create_dir_all(&dir).expect("dir should exist");
        let manager = SessionManager::new(&dir);
        fs::write(
            dir.join("session.state"),
            "pid=999999999\nport=9222\nprofile_dir=/tmp/test\n",
        )
        .expect("state should be written");

        assert!(manager.status().expect("status should work").is_none());
        assert!(!dir.join("session.state").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_cleans_state_when_pid_was_recycled() {
        let dir = unique_temp_dir("recycled-pid");
        fs::create_dir_all(&dir).expect("dir should exist");
        let manager = SessionManager::new(&dir);
        // The pid is alive (this test process) but its command name no longer
        // matches the recorded one — the pid was recycled, e.g. across a
        // reboot.
        fs::write(
            dir.join("session.state"),
            format!(
                "pid={}\nport=9222\nprofile_dir=/tmp/test\ncomm=chrome\n",
                std::process::id()
            ),
        )
        .expect("state should be written");

        assert!(manager.status().expect("status should work").is_none());
        assert!(!dir.join("session.state").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_falls_back_to_pid_check_without_comm() {
        let dir = unique_temp_dir("legacy-state");
        fs::create_dir_all(&dir).expect("dir should exist");
        let manager = SessionManager::new(&dir);
        // State files written before comm tracking have no comm key; a live
        // pid is then trusted as before.
        fs::write(
            dir.join("session.state"),
            format!(
                "pid={}\nport=9222\nprofile_dir=/tmp/test\n",
                std::process::id()
            ),
        )
        .expect("state should be written");

        let session = manager
            .status()
            .expect("status should work")
            .expect("legacy state with live pid should be trusted");
        assert_eq!(session.comm, None);
        let _ = fs::remove_dir_all(&dir);
    }
}
