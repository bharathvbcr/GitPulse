//! Tauri event bridge for [`waylode_core::watcher`].

use tauri::{AppHandle, Emitter, Runtime};

use waylode_core::ipc_error::CommandError;
pub use waylode_core::watcher::*;

pub fn start_watch<R: Runtime>(
    app: AppHandle<R>,
    state: &WatcherState,
    repo_path: String,
    scope: Option<WatchScope>,
) -> Result<String, CommandError> {
    let gone_app = app.clone();
    waylode_core::watcher::start_watch_scoped(
        state,
        repo_path,
        scope,
        move |payload| {
            if let Err(e) = app.emit("repo-changed", &payload) {
                log::warn!(target: "watcher", "repo-changed emit failed for {}: {e}", payload.path);
            }
        },
        move |payload| {
            if let Err(e) = gone_app.emit("repo-gone", &payload) {
                log::warn!(target: "watcher", "repo-gone emit failed for {}: {e}", payload.path);
            }
        },
    )
}
