//! Waylode hook executable (desktop-bundled shim).
//!
//! All hook dispatch and execution logic lives in
//! `waylode_radar_core::cli_hook` so desktop-bundled and standalone CLI
//! binaries share one single source of truth.

fn main() {
    waylode_radar_core::cli_hook::main_entry();
}
