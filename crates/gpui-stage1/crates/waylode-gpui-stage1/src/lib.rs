//! Isolated Stage 1 GPUI terminal pane and parity gate harness.
//!
//! Evaluates `gpui = "=0.3.0"` against Waylode's existing `waylode-vt` state
//! engine and headless `waylode-ptyd` daemon without touching the shipping
//! Tauri application (`src-tauri/Cargo.toml`).

pub mod a11y_harness;
pub mod ime_harness;
pub mod parity_report;
pub mod ptyd_client;
pub mod terminal_view;
