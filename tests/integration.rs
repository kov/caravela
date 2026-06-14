//! End-to-end integration tests that drive a real browser and (optionally) a
//! real Weston RDP display.
//!
//! These need external binaries (a system Chrome/Chromium, and weston/openssl
//! for the display). When a prerequisite is missing the test prints a `SKIP`
//! line and returns rather than failing, so `cargo test` stays green on hosts
//! without them.

use std::io::{Read, Write};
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

/// Minimal localhost HTTP server for navigate-status / cookie tests. Returns
/// 404 for paths containing "missing", else 200, and sets a session cookie on
/// every response. Runs (as a daemon thread) until the process exits.
fn spawn_http_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind http server");
    let port = listener.local_addr().expect("local addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]);
            let first_line = request.lines().next().unwrap_or("");
            let (status_line, body) = if first_line.contains("missing") {
                ("404 Not Found", "<html><body>nope</body></html>")
            } else {
                (
                    "200 OK",
                    "<html><body><main><h1>served page</h1></main></body></html>",
                )
            };
            let response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: text/html\r\n\
                 Set-Cookie: caravela_it=1; Path=/\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    port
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

    let nav = actions::navigate(port, url).expect("navigate");
    assert!(
        nav.url.starts_with("data:text/html"),
        "final url: {}",
        nav.url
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
    assert_eq!(actions::current_url(port).expect("url"), nav.url);

    // exists
    assert!(actions::exists(port, "h1").expect("exists h1"));
    assert!(!actions::exists(port, ".nope").expect("exists missing"));

    // eval_value returns structured JSON
    let val = actions::eval_value(port, "({a: 1, b: [2, 3]})").expect("eval_value");
    assert_eq!(val["a"], 1);
    assert_eq!(val["b"][1], 3);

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

    // Real HTTP: navigate returns status codes, and cookies persist.
    let http = spawn_http_server();
    let ok = actions::navigate(port, &format!("http://127.0.0.1:{http}/ok")).expect("nav ok");
    assert_eq!(ok.status, Some(200), "status was {:?}", ok.status);
    let served = actions::content(port, 16000, false).expect("served content");
    assert!(served.text.contains("served page"), "{:?}", served.text);

    let missing =
        actions::navigate(port, &format!("http://127.0.0.1:{http}/missing")).expect("nav 404");
    assert_eq!(missing.status, Some(404), "status was {:?}", missing.status);

    // The server sets a session cookie; persist should make it durable.
    let persisted = actions::cookies_persist(port, Some("127.0.0.1"), 30.0).expect("persist");
    assert!(persisted >= 1, "persisted {persisted}");

    let persisted_path = root.join("persisted.json");
    actions::cookies_export(port, &persisted_path).expect("export persisted");
    let stored: Vec<actions::StoredCookie> =
        serde_json::from_str(&std::fs::read_to_string(&persisted_path).expect("read persisted"))
            .expect("parse persisted");
    let it = stored
        .iter()
        .find(|c| c.name == "caravela_it")
        .expect("served cookie should be present");
    assert!(
        it.expires.is_some(),
        "cookie should be durable after persist"
    );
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
