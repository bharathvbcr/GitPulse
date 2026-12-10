//! Desktop shell and cross-process desktop helpers.
//!
//! Pure-Rust helpers (`actions`, `awake`, `identity_migration`, `instance`,
//! `launch_agent`) are compiled unconditionally so headless binaries can
//! coordinate with a running desktop app without any `desktop_headless.rs`
//! stand-in file. Tauri window/menu/tray shell modules live behind `gui`.

pub mod actions;
pub mod awake;
pub mod identity_migration;
#[cfg(target_os = "macos")]
pub mod instance;
pub mod launch_agent;

#[cfg(feature = "gui")]
pub mod accessibility;
#[cfg(feature = "gui")]
pub mod confirm;
#[cfg(feature = "gui")]
pub mod diagnostics;
#[cfg(feature = "gui")]
pub mod editor;
#[cfg(feature = "gui")]
pub mod exit;
#[cfg(feature = "gui")]
pub mod hibernate;
#[cfg(all(feature = "gui", target_os = "macos"))]
pub mod launch;
#[cfg(feature = "gui")]
mod menu;
#[cfg(feature = "gui")]
pub mod peer_wake;
#[cfg(feature = "gui")]
pub mod permissions;
#[cfg(feature = "gui")]
pub mod popover;
#[cfg(feature = "gui")]
pub mod pressure;
#[cfg(feature = "gui")]
pub mod shell;
#[cfg(feature = "gui")]
pub mod state;
#[cfg(all(feature = "gui", target_os = "macos"))]
pub mod terminate;
#[cfg(feature = "gui")]
mod tray;
#[cfg(all(feature = "gui", target_os = "macos"))]
pub mod webcrash;
#[cfg(feature = "gui")]
pub mod webview_perf;

#[cfg(feature = "gui")]
mod shell_app;
#[cfg(feature = "gui")]
pub use shell_app::*;
