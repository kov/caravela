//! caravela — drive a Chrome/Chromium browser over CDP, optionally inside a
//! managed Weston RDP display, for doing things online.
//!
//! The crate is usable two ways:
//! - as a **library**: construct a [`config::CaravelaConfig`] (or use
//!   [`config::CaravelaConfig::with_root`] to point it anywhere), then drive
//!   [`display::DisplayManager`], [`browser::BrowserManager`],
//!   [`session::SessionManager`], and the [`actions`] functions;
//! - as the **`caravela` CLI** built on top of the same API.

pub mod actions;
pub mod browser;
pub mod cdp;
pub mod config;
pub mod display;
pub mod session;
mod util;

pub use browser::BrowserManager;
pub use config::{BrowserConfig, BrowserMode, CaravelaConfig};
pub use display::{DEFAULT_LISTEN_ADDR, DisplayManager, DisplaySession};
pub use session::{BrowseSession, DEFAULT_PORT, SessionManager};
