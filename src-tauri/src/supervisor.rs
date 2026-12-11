//! Background thread supervision re-exported from `waylode_core::supervisor`.

pub use waylode_core::supervisor::*;

/// The Tauri command the diagnostics view reads.
#[cfg_attr(feature = "gui", tauri::command)]
pub fn cmd_degraded_subsystems() -> Vec<Degraded> {
    degraded()
}
