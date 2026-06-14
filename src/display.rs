//! Managed Weston RDP display.
//!
//! caravela can run a headed browser on a host with no physical display by
//! spawning `weston --backend=rdp`, which exposes a Wayland compositor over
//! RDP. The browser is pointed at the compositor's Wayland socket via
//! `XDG_RUNTIME_DIR` + `WAYLAND_DISPLAY`. Connect an RDP client to the listen
//! address to watch or interact with the session.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::util::{acquire_lock, is_pid_alive, terminate_pid};

/// Default RDP listen address for the managed display.
pub const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:3389";

/// Wayland socket name created by the managed compositor.
const WAYLAND_SOCKET: &str = "caravela-wayland-0";

#[derive(Debug, Clone)]
pub struct DisplaySession {
    pub weston_pid: u32,
    pub runtime_dir: PathBuf,
    pub wayland_socket: String,
    pub listen_addr: String,
}

#[derive(Debug, Clone)]
pub struct DisplayStatus {
    pub running: bool,
    pub session: Option<DisplaySession>,
}

pub struct DisplayManager {
    display_dir: PathBuf,
    state_file: PathBuf,
    weston_log: PathBuf,
    rdp_tls_cert: PathBuf,
    rdp_tls_key: PathBuf,
    lock_file: PathBuf,
}

impl DisplayManager {
    /// Create a manager rooted at `display_dir` (typically
    /// [`crate::config::CaravelaConfig::display_dir`]).
    pub fn new(display_dir: impl Into<PathBuf>) -> Self {
        let display_dir = display_dir.into();
        Self {
            state_file: display_dir.join("session.state"),
            weston_log: display_dir.join("weston.log"),
            rdp_tls_cert: display_dir.join("rdp-tls.crt"),
            rdp_tls_key: display_dir.join("rdp-tls.key"),
            lock_file: display_dir.join("display.lock"),
            display_dir,
        }
    }

    pub fn start(&self, listen_addr: &str) -> Result<DisplaySession, String> {
        self.ensure_display_dir()?;

        if let Some(existing) = self.read_state()?
            && is_pid_alive(existing.weston_pid)
        {
            return Err("display session already running".to_string());
        }

        let runtime_dir = self.display_dir.join("runtime");
        fs::create_dir_all(&runtime_dir)
            .map_err(|err| format!("failed to create {}: {err}", runtime_dir.display()))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700)).map_err(
                |err| {
                    format!(
                        "failed setting permissions on {}: {err}",
                        runtime_dir.display()
                    )
                },
            )?;
        }

        let (bind_addr, bind_port) = parse_listen_addr(listen_addr)?;
        self.ensure_rdp_tls_material()?;

        let weston_log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.weston_log)
            .map_err(|err| format!("failed to open {}: {err}", self.weston_log.display()))?;
        let weston_log_err = weston_log
            .try_clone()
            .map_err(|err| format!("failed to clone weston log handle: {err}"))?;

        let mut weston_cmd = Command::new("weston");
        weston_cmd
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .arg("--backend=rdp")
            .arg(format!("--socket={WAYLAND_SOCKET}"))
            .arg(format!("--address={bind_addr}"))
            .arg(format!("--port={bind_port}"))
            .arg(format!("--rdp-tls-cert={}", self.rdp_tls_cert.display()))
            .arg(format!("--rdp-tls-key={}", self.rdp_tls_key.display()))
            .arg("--idle-time=0")
            .stdout(Stdio::from(weston_log))
            .stderr(Stdio::from(weston_log_err));

        let weston_child = weston_cmd
            .spawn()
            .map_err(|err| format!("failed to launch weston: {err}"))?;

        let wayland_socket_path = runtime_dir.join(WAYLAND_SOCKET);
        let deadline = Instant::now() + Duration::from_secs(8);
        while !wayland_socket_path.exists() {
            if !is_pid_alive(weston_child.id()) {
                return Err(
                    "weston exited before creating wayland socket; check display logs".to_string(),
                );
            }
            if Instant::now() >= deadline {
                let _ = terminate_pid(weston_child.id());
                return Err(format!(
                    "weston socket {} was not created in time",
                    wayland_socket_path.display()
                ));
            }
            thread::sleep(Duration::from_millis(100));
        }

        thread::sleep(Duration::from_millis(250));
        if !is_pid_alive(weston_child.id()) {
            return Err("weston exited during startup; check display logs".to_string());
        }

        let session = DisplaySession {
            weston_pid: weston_child.id(),
            runtime_dir,
            wayland_socket: WAYLAND_SOCKET.to_string(),
            listen_addr: listen_addr.to_string(),
        };
        self.write_state(&session)?;
        Ok(session)
    }

    /// Return the running session if there is one, otherwise start a new one.
    ///
    /// Concurrency-safe: the check-and-start is serialised by an advisory file
    /// lock so two processes racing to start weston don't both bind the port.
    pub fn ensure_running(&self, listen_addr: &str) -> Result<DisplaySession, String> {
        // Fast path: already running, no lock needed.
        if let Some(session) = self.status()?.session {
            return Ok(session);
        }
        self.ensure_display_dir()?;
        let _lock = acquire_lock(&self.lock_file)?;
        // Re-check under the lock: another process may have started it while we
        // were waiting to acquire the lock.
        if let Some(session) = self.status()?.session {
            return Ok(session);
        }
        self.start(listen_addr)
    }

    pub fn stop(&self) -> Result<(), String> {
        let Some(session) = self.read_state()? else {
            return Ok(());
        };
        let _ = terminate_pid(session.weston_pid);
        let _ = fs::remove_file(&self.state_file);
        Ok(())
    }

    pub fn status(&self) -> Result<DisplayStatus, String> {
        let Some(session) = self.read_state()? else {
            return Ok(DisplayStatus {
                running: false,
                session: None,
            });
        };

        if !is_pid_alive(session.weston_pid) {
            let _ = fs::remove_file(&self.state_file);
            return Ok(DisplayStatus {
                running: false,
                session: None,
            });
        }

        Ok(DisplayStatus {
            running: true,
            session: Some(session),
        })
    }

    /// Environment variables a browser must inherit to render on this display.
    pub fn launch_env(session: &DisplaySession) -> Vec<(String, String)> {
        vec![
            (
                "XDG_RUNTIME_DIR".to_string(),
                session.runtime_dir.display().to_string(),
            ),
            (
                "WAYLAND_DISPLAY".to_string(),
                session.wayland_socket.clone(),
            ),
        ]
    }

    fn ensure_display_dir(&self) -> Result<(), String> {
        fs::create_dir_all(&self.display_dir)
            .map_err(|err| format!("failed to create {}: {err}", self.display_dir.display()))
    }

    fn read_state(&self) -> Result<Option<DisplaySession>, String> {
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

        let mut weston_pid = None;
        let mut runtime_dir = None;
        let mut wayland_socket = None;
        let mut listen_addr = None;

        for line in text.lines() {
            let mut parts = line.splitn(2, '=');
            let key = parts.next().unwrap_or("").trim();
            let value = parts.next().unwrap_or("").trim();
            match key {
                "weston_pid" => weston_pid = value.parse::<u32>().ok(),
                "runtime_dir" => runtime_dir = Some(PathBuf::from(value)),
                "wayland_socket" => wayland_socket = Some(value.to_string()),
                "listen_addr" => listen_addr = Some(value.to_string()),
                _ => {}
            }
        }

        let session = DisplaySession {
            weston_pid: weston_pid.ok_or_else(|| "state missing weston_pid".to_string())?,
            runtime_dir: runtime_dir.ok_or_else(|| "state missing runtime_dir".to_string())?,
            wayland_socket: wayland_socket
                .ok_or_else(|| "state missing wayland_socket".to_string())?,
            listen_addr: listen_addr.ok_or_else(|| "state missing listen_addr".to_string())?,
        };
        Ok(Some(session))
    }

    fn write_state(&self, session: &DisplaySession) -> Result<(), String> {
        let body = format!(
            "weston_pid={}\nruntime_dir={}\nwayland_socket={}\nlisten_addr={}\n",
            session.weston_pid,
            session.runtime_dir.display(),
            session.wayland_socket,
            session.listen_addr,
        );
        fs::write(&self.state_file, body)
            .map_err(|err| format!("failed to write {}: {err}", self.state_file.display()))
    }

    fn ensure_rdp_tls_material(&self) -> Result<(), String> {
        if self.rdp_tls_cert.exists() && self.rdp_tls_key.exists() {
            return Ok(());
        }

        let status = Command::new("openssl")
            .arg("req")
            .arg("-x509")
            .arg("-newkey")
            .arg("rsa:2048")
            .arg("-sha256")
            .arg("-nodes")
            .arg("-keyout")
            .arg(self.rdp_tls_key.as_os_str())
            .arg("-out")
            .arg(self.rdp_tls_cert.as_os_str())
            .arg("-days")
            .arg("3650")
            .arg("-subj")
            .arg("/CN=caravela-display")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|err| format!("failed to execute openssl for RDP TLS material: {err}"))?;
        if !status.success() {
            return Err(format!(
                "openssl failed generating RDP TLS material with status {status}"
            ));
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.rdp_tls_key, fs::Permissions::from_mode(0o600)).map_err(
                |err| {
                    format!(
                        "failed setting permissions on {}: {err}",
                        self.rdp_tls_key.display()
                    )
                },
            )?;
            fs::set_permissions(&self.rdp_tls_cert, fs::Permissions::from_mode(0o644)).map_err(
                |err| {
                    format!(
                        "failed setting permissions on {}: {err}",
                        self.rdp_tls_cert.display()
                    )
                },
            )?;
        }
        Ok(())
    }
}

fn parse_listen_addr(value: &str) -> Result<(String, u16), String> {
    let (host, port_raw) = value
        .split_once(':')
        .ok_or_else(|| "listen address must be in addr:port format".to_string())?;
    if host.is_empty() {
        return Err("listen address host must not be empty".to_string());
    }
    let port = port_raw
        .parse::<u16>()
        .map_err(|_| format!("invalid listen port `{port_raw}`"))?;
    Ok((host.to_string(), port))
}

#[cfg(test)]
mod tests {
    use super::{DisplayManager, parse_listen_addr};
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time should be after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!("caravela-display-{name}-{nanos}"))
    }

    #[test]
    fn status_returns_stopped_without_state() {
        let dir = unique_temp_dir("status-empty");
        fs::create_dir_all(&dir).expect("dir should exist");
        let manager = DisplayManager::new(&dir);
        let status = manager.status().expect("status should work");
        assert!(!status.running);
        assert!(status.session.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_without_state_is_ok() {
        let dir = unique_temp_dir("stop-empty");
        fs::create_dir_all(&dir).expect("dir should exist");
        let manager = DisplayManager::new(&dir);
        manager.stop().expect("stop should not fail");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_listen_addr_accepts_valid_pair() {
        let parsed = parse_listen_addr("127.0.0.1:3389").expect("listen address should parse");
        assert_eq!(parsed, ("127.0.0.1".to_string(), 3389));
    }

    #[test]
    fn parse_listen_addr_rejects_missing_port() {
        let err = parse_listen_addr("127.0.0.1").expect_err("missing port should fail");
        assert!(err.contains("addr:port"));
    }
}
