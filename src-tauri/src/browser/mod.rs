//! Desktop browser pane and Tauri commands layered over [`waylode_core::browser`].

pub use waylode_core::browser::*;

pub mod commands;
#[cfg(target_os = "macos")]
mod pane;

#[cfg(target_os = "macos")]
pub use pane::{
    close, close_all, inspect_point, is_open, open, open_count, set_bounds, set_visible,
    snapshot_png, with_webview, EventSink,
};
