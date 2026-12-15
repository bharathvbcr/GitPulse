//! Standalone Stage 1 GPUI terminal pane prototype (`crates/waylode-gpui-term`).
//!
//! Isolated from `src-tauri` with `gpui = "=0.3.0"`, reusing `waylode-vt` for
//! terminal state and speaking the `waylode-ptyd` Unix-socket binary frame
//! protocol directly without JSON IPC or base64 encoding.

pub mod a11y;
pub mod element;
pub mod metrics;
pub mod ptyd_client;
pub mod scroll_feel;
pub mod search;
pub mod selection;
pub mod state;
pub mod view;
