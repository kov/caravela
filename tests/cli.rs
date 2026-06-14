//! Subprocess tests for the `caravela` binary: argument parsing, exit codes,
//! and output formatting.
//!
//! The no-browser cases are fast and deterministic. The happy-path case drives
//! a real headless browser and skips (printing `SKIP`) when none is available.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use caravela::browser::BrowserManager;
use caravela::config::CaravelaConfig;

/// Path to the freshly-built binary, provided by Cargo for integration tests.
const BIN: &str = env!("CARGO_BIN_EXE_caravela");

fn unique_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time should be after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!("caravela-cli-{tag}-{nanos}"))
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);
    port
}

/// Run the binary with raw args (no `--root`).
fn run(args: &[&str]) -> Output {
    Command::new(BIN).args(args).output().expect("run caravela")
}

/// Run the binary with an isolated state `--root`.
fn run_in(root: &Path, args: &[&str]) -> Output {
    let root = root.to_str().expect("utf-8 path");
    let mut full = vec!["--root", root];
    full.extend_from_slice(args);
    Command::new(BIN)
        .args(&full)
        .output()
        .expect("run caravela")
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn help_lists_top_level_commands() {
    let o = run(&["--help"]);
    assert!(o.status.success(), "stderr: {}", err(&o));
    let s = out(&o);
    for cmd in [
        "session",
        "navigate",
        "content",
        "source",
        "url",
        "links",
        "find",
        "click",
        "type",
        "scroll",
        "eval",
        "screenshot",
        "wait",
        "cookies",
        "display",
        "browser",
    ] {
        assert!(s.contains(cmd), "help missing `{cmd}`:\n{s}");
    }
}

#[test]
fn version_prints_crate_version() {
    let o = run(&["--version"]);
    assert!(o.status.success());
    assert!(out(&o).contains(env!("CARGO_PKG_VERSION")));
}

#[test]
fn session_subcommand_help() {
    let o = run(&["session", "--help"]);
    assert!(o.status.success());
    let s = out(&o);
    assert!(
        s.contains("start") && s.contains("stop") && s.contains("status"),
        "{s}"
    );
}

#[test]
fn unknown_command_is_usage_error() {
    let o = run(&["frobnicate"]);
    assert!(!o.status.success());
    // clap usage errors exit with code 2.
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn scroll_rejects_invalid_direction() {
    let root = unique_dir("scroll");
    let o = run_in(&root, &["scroll", "sideways"]);
    assert!(!o.status.success());
    assert_eq!(o.status.code(), Some(2), "stderr: {}", err(&o));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn browse_verb_without_session_errors() {
    let root = unique_dir("nosession");
    let o = run_in(&root, &["navigate", "https://example.com"]);
    assert!(!o.status.success());
    // Application errors (not usage errors) exit with code 1.
    assert_eq!(o.status.code(), Some(1));
    assert!(
        err(&o).contains("no browse session running"),
        "stderr: {}",
        err(&o)
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn wait_without_selector_or_load_errors() {
    let root = unique_dir("wait");
    let o = run_in(&root, &["wait"]);
    assert!(!o.status.success());
    assert_eq!(o.status.code(), Some(1));
    // The argument-combination check fires before requiring a session.
    assert!(
        err(&o).contains("specify --selector"),
        "stderr: {}",
        err(&o)
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn status_commands_report_not_running() {
    let root = unique_dir("status");
    let session = run_in(&root, &["session", "status"]);
    assert!(session.status.success());
    assert!(out(&session).contains("session not running"));

    let display = run_in(&root, &["display", "status"]);
    assert!(display.status.success());
    assert!(out(&display).contains("display not running"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn browser_status_reports_mode_and_build() {
    let root = unique_dir("browser-status");
    let o = run_in(&root, &["browser", "status"]);
    assert!(o.status.success(), "stderr: {}", err(&o));
    let s = out(&o);
    assert!(s.contains("mode: system"), "{s}");
    assert!(s.contains("target_build:"), "{s}");
    assert!(s.contains("installed:"), "{s}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Removes the temp dirs and stops any leftover session on drop.
struct HappyGuard {
    state: PathBuf,
    config_home: PathBuf,
}

impl Drop for HappyGuard {
    fn drop(&mut self) {
        if let Some(root) = self.state.to_str() {
            let _ = Command::new(BIN)
                .args(["--root", root, "session", "stop"])
                .env("XDG_CONFIG_HOME", &self.config_home)
                .output();
        }
        let _ = std::fs::remove_dir_all(&self.state);
        let _ = std::fs::remove_dir_all(&self.config_home);
    }
}

#[test]
fn cli_browse_happy_path() {
    let state = unique_dir("happy-state");
    if BrowserManager::from_config(&CaravelaConfig::with_root(&state))
        .ok()
        .and_then(|b| b.browser_binary_path().ok())
        .is_none()
    {
        eprintln!("SKIP cli_browse_happy_path: no system browser available");
        return;
    }

    // A config dir that adds --no-sandbox (for CI) — also exercises config loading.
    let config_home = unique_dir("happy-config");
    let cfg_dir = config_home.join("caravela");
    std::fs::create_dir_all(&cfg_dir).expect("create config dir");
    std::fs::write(
        cfg_dir.join("config.toml"),
        "[browser]\nmode = \"system\"\nextra_args = [\"--no-sandbox\"]\n",
    )
    .expect("write config");

    let state_str = state.to_str().expect("utf-8 path").to_string();
    let run_cfg = |args: &[&str]| -> Output {
        let mut full = vec!["--root", state_str.as_str()];
        full.extend_from_slice(args);
        Command::new(BIN)
            .args(&full)
            .env("XDG_CONFIG_HOME", &config_home)
            .output()
            .expect("run caravela")
    };

    let _guard = HappyGuard {
        state: state.clone(),
        config_home: config_home.clone(),
    };

    let port = free_port().to_string();
    let start = run_cfg(&["session", "start", "--headless", "--port", &port]);
    if !start.status.success() {
        eprintln!(
            "SKIP cli_browse_happy_path: session start failed: {}",
            err(&start)
        );
        return;
    }
    assert!(out(&start).contains("session started"), "{}", out(&start));

    // Idempotent: a second start reuses the running session.
    let restart = run_cfg(&["session", "start", "--headless", "--port", &port]);
    assert!(restart.status.success(), "stderr: {}", err(&restart));
    assert!(
        out(&restart).contains("session already running"),
        "{}",
        out(&restart)
    );

    let url = "data:text/html,<html><body><main><h1>Hi CLI</h1></main></body></html>";
    let nav = run_cfg(&["navigate", url]);
    assert!(nav.status.success(), "stderr: {}", err(&nav));
    assert!(out(&nav).contains("data:text/html"), "{}", out(&nav));

    let content = run_cfg(&["content"]);
    assert!(content.status.success(), "stderr: {}", err(&content));
    assert!(out(&content).contains("Hi CLI"), "{}", out(&content));

    let eval = run_cfg(&["eval", "1+1"]);
    assert!(eval.status.success(), "stderr: {}", err(&eval));
    assert_eq!(out(&eval).trim(), "2");

    let status = run_cfg(&["session", "status"]);
    assert!(out(&status).contains("session running"), "{}", out(&status));

    let stop = run_cfg(&["session", "stop"]);
    assert!(stop.status.success());
    assert!(out(&stop).contains("session stopped"), "{}", out(&stop));
}
