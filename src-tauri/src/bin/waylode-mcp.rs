//! Waylode MCP Server (desktop-bundled shim).
//!
//! All transport, protocol, and CLI logic lives in
//! `waylode_radar_core::cli_mcp` so desktop-bundled and standalone CLI
//! binaries share one single source of truth.

fn main() {
    waylode_radar_core::cli_mcp::main_entry(cfg!(not(feature = "gui")));
}
