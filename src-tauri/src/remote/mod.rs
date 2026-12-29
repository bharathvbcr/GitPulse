// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Local-only remote control boundary and stub entrypoint for `wayloded --relay`.
//!
//! Public open-source `GitPulse` (Waylode Primary) contains no hosted relay
//! client, revocation trust-anchor store, or Enterprise policy verification.
//! Commercial or self-hosted relay runtimes can implement [`RelayRuntime`]
//! downstream without patching core local modules.

pub mod codex_app_server;
pub mod config;
pub mod mavi_chat;

#[cfg(test)]
mod tests;

pub use config::EXIT_CODE_FREE_OR_DISABLED;
use std::path::Path;

/// Pluggable boundary trait for `wayloded --relay` runtimes.
///
/// The open-source build ships only [`LocalOnlyRelayRuntime`], which refuses
/// `--relay` with [`EXIT_CODE_FREE_OR_DISABLED`] (`4`) before acquiring locks
/// or opening any sockets.
pub trait RelayRuntime: Send + Sync {
    fn run_relay(&self, config_dir: &Path, once: bool) -> i32;
}

/// Default open-source local-only stub runtime for `wayloded --relay`.
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalOnlyRelayRuntime;

impl LocalOnlyRelayRuntime {
    pub const REFUSAL_MESSAGE: &'static str = "hosted relay mode is not included in this open-source local-only build of Waylode; refusing to acquire locks or open network sockets";
}

impl RelayRuntime for LocalOnlyRelayRuntime {
    fn run_relay(&self, _config_dir: &Path, _once: bool) -> i32 {
        log::error!(target: "wayloded", "{}", Self::REFUSAL_MESSAGE);
        EXIT_CODE_FREE_OR_DISABLED
    }
}

/// Entrypoint invoked by `wayloded --relay`.
///
/// Always delegates to [`run_relay_mode_with_runtime`] with
/// [`LocalOnlyRelayRuntime`], exiting with [`EXIT_CODE_FREE_OR_DISABLED`] (`4`)
/// before acquiring any lock or opening any Unix/network socket.
pub fn run_relay_mode(config_dir: &Path, once: bool) -> i32 {
    run_relay_mode_with_runtime(&LocalOnlyRelayRuntime, config_dir, once)
}

/// Executes `--relay` through a caller-supplied [`RelayRuntime`] implementation.
pub fn run_relay_mode_with_runtime(
    runtime: &dyn RelayRuntime,
    config_dir: &Path,
    once: bool,
) -> i32 {
    runtime.run_relay(config_dir, once)
}
