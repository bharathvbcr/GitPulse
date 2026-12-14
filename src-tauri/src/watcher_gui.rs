//! Tauri event bridge for [`waylode_core::watcher`].

use std::sync::Arc;

use tauri::{AppHandle, Emitter, Runtime};

use waylode_core::ipc_error::CommandError;
pub use waylode_core::watcher::{
    scan_watch, unwatch, WatcherState, REPO_CHANGED_EVENT,
};

pub fn start_watch<R: Runtime>(
    app: AppHandle<R>,
    state: &WatcherState,
    repo_path: String,
    scope: Option<String>,
) -> Result<(), CommandError> {
    let emit = Arc::new(move |payload: serde_json::Value| {
        let _ = app.emit(REPO_CHANGED_EVENT, payload);
    });
    waylode_core::watcher::start_watch_scoped(state, repo_path, scope, emit)
}
