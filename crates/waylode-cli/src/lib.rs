//! Headless CLI and companion binary implementations for Waylode.
//!
//! This crate owns the standalone headless binaries (`waylode`, `waylode-mcp`,
//! `waylode-hook`, `wayloded`, `waylode-ptyd`) and depends only on
//! [`waylode_core`] — never on Tauri, GTK, WebKit, or any GUI crate.
//!
//! The desktop shell (`src-tauri`) depends on this crate with
//! `default-features = false` (disabling `trust-cli`) so its bundled companion
//! binaries delegate here without shipping `waylode-mcp trust`.

pub mod cli;
pub mod daemon_bin;
pub mod hook_bin;
pub mod mcp_bin;
pub mod ptyd_bin;

#[cfg(test)]
#[path = "../../waylode-core/src/test_support/env.rs"]
pub(crate) mod test_env;
