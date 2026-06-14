//! `caravela` command-line interface.
//!
//! Browsing verbs are top-level; `session`, `display`, and `browser` are admin
//! subgroups. Built entirely on the `caravela` library API.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use caravela::actions::{self, ScrollDirection};
use caravela::browser::{BrowserInstallState, BrowserManager};
use caravela::config::CaravelaConfig;
use caravela::display::{DEFAULT_LISTEN_ADDR, DisplayManager};
use caravela::session::{DEFAULT_PORT, SessionManager};

#[derive(Parser)]
#[command(
    name = "caravela",
    version,
    about = "Drive a Chrome/Chromium browser over CDP, optionally inside a managed Weston RDP display"
)]
struct Cli {
    /// Override the state root directory (default: $XDG_STATE_HOME/caravela).
    #[arg(long, global = true)]
    root: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Manage the persistent browser session.
    #[command(subcommand)]
    Session(SessionCmd),

    /// Navigate to a URL.
    Navigate { url: String },
    /// Print the main-content (or full) page text.
    Content {
        /// Use the full document body instead of the main-content region.
        #[arg(long)]
        full: bool,
        /// Cap on characters returned (default: browser.max_page_chars).
        #[arg(long)]
        max_chars: Option<usize>,
    },
    /// Print the raw HTML of the current page.
    Source,
    /// Print the current page URL.
    Url,
    /// List links and buttons on the page, tagged by region.
    Links {
        /// Only show entries whose text or href contains this string.
        #[arg(long)]
        contains: Option<String>,
        #[arg(long, default_value_t = 200)]
        max: usize,
    },
    /// Find elements matching a CSS selector (JSON output).
    Find {
        selector: String,
        #[arg(long, default_value_t = 20)]
        max: usize,
    },
    /// Click the first element matching a CSS selector.
    Click { selector: String },
    /// Type text into an input matching a CSS selector.
    Type { selector: String, text: String },
    /// Scroll the page up or down.
    Scroll {
        #[arg(value_parser = ["up", "down"])]
        direction: String,
        #[arg(default_value_t = 600)]
        pixels: u32,
    },
    /// Evaluate a JavaScript expression on the page.
    Eval { expression: String },
    /// Capture a PNG screenshot of the current page.
    Screenshot {
        path: PathBuf,
        /// Capture the full scrollable page, not just the viewport.
        #[arg(long)]
        full_page: bool,
    },
    /// Wait for an element to appear or for the page to finish loading.
    Wait {
        /// Wait for an element matching this CSS selector.
        #[arg(long)]
        selector: Option<String>,
        /// Wait for document.readyState to reach `complete`.
        #[arg(long)]
        load: bool,
        #[arg(long, default_value_t = 10000)]
        timeout: u64,
    },
    /// Export or import session cookies.
    #[command(subcommand)]
    Cookies(CookiesCmd),

    /// Manage the Weston RDP display.
    #[command(subcommand)]
    Display(DisplayCmd),
    /// Manage the browser binary (bundled or system).
    #[command(subcommand)]
    Browser(BrowserCmd),
}

#[derive(Subcommand)]
enum SessionCmd {
    /// Launch a browser session with a CDP debugging port.
    Start {
        #[arg(long, default_value_t = DEFAULT_PORT)]
        port: u16,
        /// Run the browser headless (no display required).
        #[arg(long)]
        headless: bool,
        /// Use the caller's existing display rather than the managed RDP one.
        #[arg(long)]
        system_display: bool,
    },
    /// Stop the running session.
    Stop,
    /// Show whether a session is running.
    Status,
}

#[derive(Subcommand)]
enum CookiesCmd {
    /// Export cookies to a JSON file.
    Export { path: PathBuf },
    /// Import cookies from a JSON file.
    Import { path: PathBuf },
    /// Make session cookies durable so a login survives browser restarts.
    Persist {
        /// Only persist cookies whose domain contains this substring.
        #[arg(long)]
        domain: Option<String>,
        /// Lifetime to give persisted cookies, in days.
        #[arg(long, default_value_t = 30.0)]
        days: f64,
    },
}

#[derive(Subcommand)]
enum DisplayCmd {
    /// Start the managed Weston RDP display.
    Start {
        #[arg(long, default_value_t = DEFAULT_LISTEN_ADDR.to_string())]
        listen_addr: String,
    },
    /// Stop the managed display.
    Stop,
    /// Show display status.
    Status,
}

#[derive(Subcommand)]
enum BrowserCmd {
    /// Show browser install status.
    Status,
    /// Install the pinned bundled browser build.
    Install {
        #[arg(long)]
        force: bool,
    },
    /// Upgrade the bundled browser to the configured build.
    Upgrade,
    /// Roll back to the previous bundled build.
    Rollback,
    /// Wipe and recreate the default browser profile.
    ResetProfile,
}

pub fn run() -> i32 {
    let cli = Cli::parse();
    match dispatch(cli) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("error: {err}");
            1
        }
    }
}

fn dispatch(cli: Cli) -> Result<(), String> {
    let config = CaravelaConfig::load(cli.root)?;

    match cli.command {
        Commands::Session(cmd) => session(&config, cmd),
        Commands::Navigate { url } => {
            let result = actions::navigate(port(&config)?, &url)?;
            println!("{}", result.url);
            if let Some(status) = result.status {
                println!("HTTP {status}");
            }
            Ok(())
        }
        Commands::Content { full, max_chars } => {
            let max = max_chars.unwrap_or(config.browser.max_page_chars as usize);
            let result = actions::content(port(&config)?, max, full)?;
            print!("{}", result.text);
            if result.truncated {
                println!("\n[truncated at {} chars]", result.max_chars);
            } else {
                println!();
            }
            Ok(())
        }
        Commands::Source => {
            println!("{}", actions::source(port(&config)?)?);
            Ok(())
        }
        Commands::Url => {
            println!("{}", actions::current_url(port(&config)?)?);
            Ok(())
        }
        Commands::Links { contains, max } => {
            let links = actions::links(port(&config)?, contains.as_deref(), max)?;
            for link in links {
                println!("[{}] {} → {}", link.region, link.text, link.href);
            }
            Ok(())
        }
        Commands::Find { selector, max } => {
            let value = actions::find(port(&config)?, &selector, max)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
            );
            Ok(())
        }
        Commands::Click { selector } => {
            actions::click(port(&config)?, &selector)?;
            println!("ok");
            Ok(())
        }
        Commands::Type { selector, text } => {
            actions::type_text(port(&config)?, &selector, &text)?;
            println!("ok");
            Ok(())
        }
        Commands::Scroll { direction, pixels } => {
            let dir = ScrollDirection::parse(&direction)?;
            actions::scroll(port(&config)?, dir, pixels)?;
            println!("ok");
            Ok(())
        }
        Commands::Eval { expression } => {
            println!("{}", actions::eval(port(&config)?, &expression)?);
            Ok(())
        }
        Commands::Screenshot { path, full_page } => {
            actions::screenshot(port(&config)?, &path, full_page)?;
            println!("saved screenshot to {}", path.display());
            Ok(())
        }
        Commands::Wait {
            selector,
            load,
            timeout,
        } => wait(&config, selector, load, timeout),
        Commands::Cookies(cmd) => cookies(&config, cmd),
        Commands::Display(cmd) => display(&config, cmd),
        Commands::Browser(cmd) => browser(&config, cmd),
    }
}

/// Resolve the port of the running session, erroring if none is running.
fn port(config: &CaravelaConfig) -> Result<u16, String> {
    SessionManager::new(config.browse_dir()).require_port()
}

fn session(config: &CaravelaConfig, cmd: SessionCmd) -> Result<(), String> {
    let manager = SessionManager::new(config.browse_dir());
    match cmd {
        SessionCmd::Start {
            port,
            headless,
            system_display,
        } => {
            let browser = BrowserManager::from_config(config)?;
            let binary = browser.browser_binary_path()?;
            let profile = config.default_profile_dir();

            let mut extra_args = config.browser.extra_args.clone();
            let launch_env = if headless {
                extra_args.push("--headless=new".to_string());
                Vec::new()
            } else {
                display_launch_env(config, system_display)?
            };

            // When rendering on the Wayland RDP display, steer Chrome's backend.
            if launch_env.iter().any(|(k, _)| k == "WAYLAND_DISPLAY") {
                extra_args.push("--ozone-platform=wayland".to_string());
                extra_args.push("--force-device-scale-factor=1".to_string());
            }

            // Idempotent: reuse a running session rather than erroring, so
            // concurrent callers share one browser.
            let already_running = manager.status()?.is_some();
            let session =
                manager.ensure_running(&binary, &profile, port, &launch_env, &extra_args)?;
            if already_running {
                println!("session already running");
            } else {
                println!("session started");
            }
            println!("  pid: {}", session.pid);
            println!("  port: {}", session.port);
            println!("  profile: {}", session.profile_dir.display());
            Ok(())
        }
        SessionCmd::Stop => {
            manager.stop()?;
            println!("session stopped");
            Ok(())
        }
        SessionCmd::Status => {
            match manager.status()? {
                Some(s) => {
                    println!("session running");
                    println!("  pid: {}", s.pid);
                    println!("  port: {}", s.port);
                    println!("  profile: {}", s.profile_dir.display());
                }
                None => println!("session not running"),
            }
            Ok(())
        }
    }
}

fn wait(
    config: &CaravelaConfig,
    selector: Option<String>,
    load: bool,
    timeout: u64,
) -> Result<(), String> {
    // Validate the argument combination before requiring a running session.
    match (selector, load) {
        (Some(sel), _) => {
            if actions::wait_selector(port(config)?, &sel, timeout)? {
                println!("found");
                Ok(())
            } else {
                Err(format!(
                    "timed out waiting for selector `{sel}` after {timeout}ms"
                ))
            }
        }
        (None, true) => {
            actions::wait_load(port(config)?, timeout)?;
            println!("ok");
            Ok(())
        }
        (None, false) => Err("specify --selector <css> or --load".to_string()),
    }
}

fn cookies(config: &CaravelaConfig, cmd: CookiesCmd) -> Result<(), String> {
    let p = port(config)?;
    match cmd {
        CookiesCmd::Export { path } => {
            let n = actions::cookies_export(p, &path)?;
            println!("exported {n} cookies to {}", path.display());
            Ok(())
        }
        CookiesCmd::Import { path } => {
            let n = actions::cookies_import(p, &path)?;
            println!("imported {n} cookies");
            Ok(())
        }
        CookiesCmd::Persist { domain, days } => {
            let n = actions::cookies_persist(p, domain.as_deref(), days)?;
            println!("persisted {n} cookies");
            Ok(())
        }
    }
}

/// Display env for a browser launch. Empty when using the caller's own display;
/// otherwise ensures the managed Weston RDP display is running.
fn display_launch_env(
    config: &CaravelaConfig,
    system_display: bool,
) -> Result<Vec<(String, String)>, String> {
    if system_display {
        return Ok(Vec::new());
    }
    let dm = DisplayManager::new(config.display_dir());
    let session = dm.ensure_running(DEFAULT_LISTEN_ADDR)?;
    Ok(DisplayManager::launch_env(&session))
}

fn display(config: &CaravelaConfig, cmd: DisplayCmd) -> Result<(), String> {
    let manager = DisplayManager::new(config.display_dir());
    match cmd {
        DisplayCmd::Start { listen_addr } => {
            let session = manager.start(&listen_addr)?;
            println!("display started");
            println!("  listen_addr: {}", session.listen_addr);
            println!("  runtime_dir: {}", session.runtime_dir.display());
            println!("  wayland_socket: {}", session.wayland_socket);
            Ok(())
        }
        DisplayCmd::Stop => {
            manager.stop()?;
            println!("display stopped");
            Ok(())
        }
        DisplayCmd::Status => {
            let status = manager.status()?;
            if let Some(session) = status.session {
                println!("display running");
                println!("  listen_addr: {}", session.listen_addr);
                println!("  runtime_dir: {}", session.runtime_dir.display());
                println!("  wayland_socket: {}", session.wayland_socket);
            } else {
                println!("display not running");
            }
            Ok(())
        }
    }
}

fn browser(config: &CaravelaConfig, cmd: BrowserCmd) -> Result<(), String> {
    let manager = BrowserManager::from_config(config)?;
    match cmd {
        BrowserCmd::Status => {
            print_browser_status("browser status", &manager.status());
            Ok(())
        }
        BrowserCmd::Install { force } => {
            print_browser_status("browser install", &manager.install(force)?);
            Ok(())
        }
        BrowserCmd::Upgrade => {
            print_browser_status("browser upgrade", &manager.upgrade()?);
            Ok(())
        }
        BrowserCmd::Rollback => {
            print_browser_status("browser rollback", &manager.rollback()?);
            Ok(())
        }
        BrowserCmd::ResetProfile => {
            manager.reset_profile()?;
            println!(
                "browser reset-profile completed: {}",
                manager.default_profile_dir().display()
            );
            Ok(())
        }
    }
}

fn print_browser_status(title: &str, status: &BrowserInstallState) {
    println!("{title}");
    println!("  mode: {}", status.mode.as_str());
    println!("  platform: {}", status.platform.as_str());
    println!("  target_build: {}", status.target_build);
    match status.active_build {
        Some(build) => println!("  active_build: {build}"),
        None => println!("  active_build: (none)"),
    }
    println!("  installed: {}", status.is_installed);
    println!("  rollback_available: {}", status.rollback_available);
    println!("  current_path: {}", status.current_path.display());
    println!("  metadata_path: {}", status.lock_path.display());
    println!("  download_url: {}", status.download_url);
}
