//! Diagnostic logging facade combining `waylode_core::logging` with desktop
//! crash-report handling and Tauri commands.

pub mod crash;
pub use waylode_core::logging::*;

#[cfg(feature = "gui")]
async fn on_blocking_pool<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())
}

/// Off the GUI thread: the diagnostics view polls this, and a tail read that
/// waits on a slow disk must not freeze the window.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub fn cmd_diagnostic_log_tail(max_lines: Option<usize>) -> Vec<String> {
    record_poll_skip();
    diagnostic_tail(max_lines.unwrap_or(DEFAULT_TAIL_LINES))
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_diagnostic_persisted_log(max_lines: Option<usize>) -> PersistedLog {
    let max_lines = max_lines.unwrap_or(DEFAULT_TAIL_LINES);
    on_blocking_pool(move || persisted_log(max_lines))
        .await
        .unwrap_or_else(|error| PersistedLog {
            path: String::new(),
            lines: Vec::new(),
            degraded: Some(format!("could not read the durable log: {error}")),
        })
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_diagnostic_log_files() -> LogFilesReport {
    on_blocking_pool(retention::log_files_report)
        .await
        .unwrap_or_else(|error| {
            LogFilesReport::unavailable(&format!("could not list the log files: {error}"))
        })
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_diagnostic_log_forward(entries: Vec<FrontendLogEntry>) -> ForwardOutcome {
    let offered = entries.len() as u64;
    on_blocking_pool(move || forward::forward(entries))
        .await
        .unwrap_or(ForwardOutcome {
            accepted: 0,
            dropped: offered,
        })
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_diagnostic_set_detailed(enabled: bool) -> bool {
    on_blocking_pool(move || set_detailed_logging(enabled))
        .await
        .unwrap_or_else(|_| detailed_logging())
}

#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_diagnostic_reveal_logs(app: tauri::AppHandle) -> Result<(), String> {
    let (dir, _) = sink_location().ok_or_else(|| {
        "This process keeps no durable log, so there is no folder to open".to_string()
    })?;
    on_blocking_pool(move || crate::desktop::shell::open_owned_directory(&app, &dir))
        .await
        .map_err(|error| format!("Could not open the log folder: {error}"))?
}
