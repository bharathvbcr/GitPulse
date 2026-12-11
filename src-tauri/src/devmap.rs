//! DevMap integration facade re-exporting `waylode_core::devmap` plus the GUI
//! diagnostic event handle used by the desktop shell.

pub use waylode_core::devmap::*;

#[cfg(feature = "gui")]
static BUILD_PROGRESS_HANDLE: std::sync::OnceLock<tauri::AppHandle> = std::sync::OnceLock::new();

#[cfg(feature = "gui")]
pub fn set_build_progress_handle(handle: tauri::AppHandle) {
    let _ = BUILD_PROGRESS_HANDLE.set(handle);
}

#[cfg(feature = "gui")]
pub(crate) fn emit_diagnostic_event(event: &str, payload: serde_json::Value) {
    use tauri::Emitter as _;
    if let Some(handle) = BUILD_PROGRESS_HANDLE.get() {
        let _ = handle.emit(event, payload);
    }
}

#[cfg(not(feature = "gui"))]
pub(crate) fn emit_diagnostic_event(_event: &str, _payload: serde_json::Value) {}
