//! End-to-end integration tests that drive a real browser and (optionally) a
//! real Weston RDP display.
//!
//! These need external binaries (a system Chrome/Chromium, and weston/openssl
//! for the display). When a prerequisite is missing the test prints a `SKIP`
//! line and returns rather than failing, so `cargo test` stays green on hosts
//! without them.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use caravela::actions;
use caravela::browser::BrowserManager;
use caravela::config::CaravelaConfig;
use caravela::display::DisplayManager;
use caravela::session::SessionManager;

/// Grab a currently-free localhost port (small race window, fine for tests).
fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);
    port
}

/// Is `cmd` on PATH?
fn have(cmd: &str) -> bool {
    Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {cmd} >/dev/null 2>&1"))
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn unique_root(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time should be after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!("caravela-it-{tag}-{nanos}"))
}

/// Stops a session and removes the temp root on drop, even if a test panics.
struct SessionGuard<'a> {
    manager: &'a SessionManager,
    root: &'a Path,
}

impl Drop for SessionGuard<'_> {
    fn drop(&mut self) {
        let _ = self.manager.stop();
        let _ = std::fs::remove_dir_all(self.root);
    }
}

struct DisplayGuard<'a> {
    manager: &'a DisplayManager,
    root: &'a Path,
}

impl Drop for DisplayGuard<'_> {
    fn drop(&mut self) {
        let _ = self.manager.stop();
        let _ = std::fs::remove_dir_all(self.root);
    }
}

#[test]
fn browse_session_end_to_end() {
    let root = unique_root("browse");
    let config = CaravelaConfig::with_root(&root);

    let browser = match BrowserManager::from_config(&config)
        .ok()
        .and_then(|b| b.browser_binary_path().ok())
    {
        Some(path) => path,
        None => {
            eprintln!("SKIP browse_session_end_to_end: no system browser available");
            return;
        }
    };

    let sessions = SessionManager::new(config.browse_dir());
    let profile = config.default_profile_dir();
    let port = free_port();
    let extra_args = vec!["--headless=new".to_string(), "--no-sandbox".to_string()];

    let session = match sessions.start(&browser, &profile, port, &[], &extra_args) {
        Ok(session) => session,
        Err(err) => {
            eprintln!("SKIP browse_session_end_to_end: browser failed to start ({err})");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
    };
    let _guard = SessionGuard {
        manager: &sessions,
        root: &root,
    };
    assert_eq!(session.port, port);
    assert!(sessions.status().expect("status").is_some());

    let url = concat!(
        "data:text/html,<html><body><main>",
        "<h1>Hello caravela</h1>",
        "<a href=\"https://example.com/x\">link one</a>",
        "<button>Click me</button>",
        "<input id=\"q\" name=\"q\">",
        "</main></body></html>"
    );

    let final_url = actions::navigate(port, url).expect("navigate");
    assert!(
        final_url.starts_with("data:text/html"),
        "final url: {final_url}"
    );

    // content (semantic main extraction)
    let content = actions::content(port, 16000, false).expect("content");
    assert!(
        content.text.contains("Hello caravela"),
        "content was: {:?}",
        content.text
    );
    assert!(!content.truncated);

    // content truncation
    let tiny = actions::content(port, 5, false).expect("content tiny");
    assert!(tiny.truncated);
    assert_eq!(tiny.text.chars().count(), 5);

    // current url
    assert_eq!(actions::current_url(port).expect("url"), final_url);

    // eval
    let h1 = actions::eval(port, "document.querySelector('h1').textContent").expect("eval");
    assert_eq!(h1, "Hello caravela");

    // links + region tagging + filtering
    let links = actions::links(port, None, 50).expect("links");
    assert!(
        links
            .iter()
            .any(|l| l.text == "link one" && l.href.contains("example.com") && l.region == "main"),
        "links: {links:?}"
    );
    assert!(
        links
            .iter()
            .any(|l| l.text == "Click me" && l.href == "(button)")
    );

    let filtered = actions::links(port, Some("example"), 50).expect("links filter");
    assert!(!filtered.is_empty());
    assert!(filtered.iter().all(|l| {
        l.text.to_lowercase().contains("example") || l.href.to_lowercase().contains("example")
    }));

    // find
    let found = actions::find(port, "button", 10).expect("find");
    assert_eq!(found.as_array().map(|a| a.len()), Some(1));
    assert_eq!(found[0]["tag"], "button");

    // type + read back
    actions::type_text(port, "#q", "typed value").expect("type");
    let typed = actions::eval(port, "document.getElementById('q').value").expect("eval value");
    assert_eq!(typed, "typed value");

    // wait helpers
    assert!(actions::wait_selector(port, "h1", 2000).expect("wait h1"));
    assert!(!actions::wait_selector(port, ".does-not-exist", 400).expect("wait missing"));
    actions::wait_load(port, 2000).expect("wait load");

    // source
    let html = actions::source(port).expect("source");
    assert!(html.contains("<button>Click me</button>"));

    // screenshot writes a valid PNG
    let shot = root.join("shot.png");
    actions::screenshot(port, &shot, true).expect("screenshot");
    let bytes = std::fs::read(&shot).expect("read screenshot");
    assert!(
        bytes.len() > 8,
        "screenshot too small: {} bytes",
        bytes.len()
    );
    assert_eq!(&bytes[..4], b"\x89PNG", "not a PNG");

    // cookies import -> export round-trip
    let import_path = root.join("cookies.json");
    std::fs::write(
        &import_path,
        r#"[{"name":"caravela_test","value":"42","domain":"example.com","path":"/"}]"#,
    )
    .expect("write cookies");
    let imported = actions::cookies_import(port, &import_path).expect("cookies import");
    assert_eq!(imported, 1);

    let export_path = root.join("export.json");
    let exported = actions::cookies_export(port, &export_path).expect("cookies export");
    assert!(exported >= 1, "exported {exported}");
    let dump = std::fs::read_to_string(&export_path).expect("read export");
    assert!(dump.contains("caravela_test"), "export was: {dump}");
}

#[test]
fn weston_display_lifecycle() {
    if !have("weston") || !have("openssl") {
        eprintln!("SKIP weston_display_lifecycle: weston/openssl unavailable");
        return;
    }

    let root = unique_root("display");
    let config = CaravelaConfig::with_root(&root);
    let manager = DisplayManager::new(config.display_dir());
    let _guard = DisplayGuard {
        manager: &manager,
        root: &root,
    };

    let addr = format!("127.0.0.1:{}", free_port());
    let session = match manager.start(&addr) {
        Ok(session) => session,
        Err(err) => {
            // weston present but unable to start (e.g. no RDP backend in CI).
            eprintln!("SKIP weston_display_lifecycle: display failed to start ({err})");
            return;
        }
    };

    assert_eq!(session.listen_addr, addr);
    assert_eq!(session.wayland_socket, "caravela-wayland-0");

    let status = manager.status().expect("status");
    assert!(status.running);
    assert!(config.display_dir().join("rdp-tls.crt").exists());
    assert!(config.display_dir().join("rdp-tls.key").exists());
    assert!(session.runtime_dir.join("caravela-wayland-0").exists());

    // launch_env points a browser at the compositor.
    let env = DisplayManager::launch_env(&session);
    assert!(env.iter().any(|(k, _)| k == "WAYLAND_DISPLAY"));
    assert!(env.iter().any(|(k, _)| k == "XDG_RUNTIME_DIR"));

    manager.stop().expect("stop");
    assert!(!manager.status().expect("status after stop").running);
}
