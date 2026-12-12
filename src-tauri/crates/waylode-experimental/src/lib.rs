//! Standalone, unlinked experimental prototypes for Waylode.
//!
//! This crate is intentionally **not** a dependency of `waylode` (`src-tauri/Cargo.toml`)
//! so zero experimental code links into shipped desktop or headless binaries.

pub mod ci_watch_playbook;
pub mod hidden_text;
pub mod outcome;
pub mod task_source;
