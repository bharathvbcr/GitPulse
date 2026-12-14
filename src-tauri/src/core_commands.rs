//! Thin `#[tauri::command]` wrappers delegating to pure-Rust logic in [`waylode_core`].
//!
//! Keeping Tauri IPC command macros in `src-tauri` allows `waylode-core` to stay
//! completely free of Tauri/GUI dependencies while preserving every desktop IPC
//! command name and argument contract.

use std::path::Path;

use tauri::State;

use waylode_core::daemon_lock::DaemonStatus;
use waylode_core::engine::best_of_n::{shared_coordinator, BestOfNCandidateSpec, BestOfNRaceView};
use waylode_core::engine::git_cli::validate_repo;
use waylode_core::ipc_error::{CommandError, IpcError};
use waylode_core::ledger::transcript_fts::{
    search_repo_provenance, TranscriptFtsHit, DEFAULT_FTS_LIMIT, MAX_FTS_LIMIT,
};
use waylode_core::logging::crash::{
    clear_crash_safe_mode, comment_crash_report, crash_safe_mode_status, pending_crash_report,
    post_crash_report, preflight_crash_report, prepare_crash_bundle_path, prune_crash_bundles,
    resolve_crash_report, CrashBundle, CrashReportView, PostOutcome, Preflight, SafeModeStatus,
};
use waylode_core::logging::forward::{self, ForwardOutcome, FrontendLogEntry};
use waylode_core::logging::retention::{self, LogFilesReport};
use waylode_core::logging::{
    detailed_logging, diagnostic_tail, persisted_log, record_poll_skip, set_detailed_logging,
    sink_location, PersistedLog, DEFAULT_TAIL_LINES,
};
use waylode_core::mcp::inspector::{McpCallInspector, McpInspectorSnapshot};
use waylode_core::repository_trust::TrustedRepositoryEntry;
use waylode_core::supervisor::Degraded;
use waylode_core::tool_config::{custom_launchers, set_custom_launchers, CustomLauncherProfile};
use waylode_core::workbench::{InboxDecomposeReceipt, WorkbenchError, WorkbenchState};
use waylode_core::workspace::importers::{preview_workspace_imports, WorkspaceImportPreview};

async fn on_blocking_pool<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| format!("diagnostic worker failed: {error}"))
}

// ---------------------------------------------------------------------------
// Repository trust, supervisor, daemon lock
// ---------------------------------------------------------------------------

#[tauri::command(async)]
pub fn cmd_list_trusted_repositories() -> Result<Vec<TrustedRepositoryEntry>, String> {
    waylode_core::repository_trust::cmd_list_trusted_repositories()
}

#[tauri::command]
pub fn cmd_degraded_subsystems() -> Vec<Degraded> {
    waylode_core::supervisor::cmd_degraded_subsystems()
}

#[tauri::command]
pub fn cmd_daemon_status() -> DaemonStatus {
    waylode_core::daemon_lock::cmd_daemon_status()
}

// ---------------------------------------------------------------------------
// Wave-3 pure-core IPC wrappers
// ---------------------------------------------------------------------------

#[tauri::command(async)]
pub async fn cmd_custom_launchers_list() -> Result<Vec<CustomLauncherProfile>, IpcError> {
    crate::commands::off_thread(move || Ok(custom_launchers())).await
}

#[tauri::command(async)]
pub async fn cmd_custom_launchers_save(
    profiles: Vec<CustomLauncherProfile>,
) -> Result<Vec<CustomLauncherProfile>, IpcError> {
    crate::commands::off_thread(move || set_custom_launchers(profiles).map_err(CommandError::plain))
        .await
}

#[tauri::command(async)]
pub async fn cmd_best_of_n_list(repo_path: String) -> Result<Vec<BestOfNRaceView>, IpcError> {
    crate::commands::off_thread(move || {
        let races = shared_coordinator().list_races(Some(&repo_path));
        Ok(races.into_iter().map(|r| r.to_view()).collect())
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_best_of_n_start(
    repo_path: String,
    title: String,
    prompt: String,
    candidates: Vec<BestOfNCandidateSpec>,
) -> Result<BestOfNRaceView, IpcError> {
    crate::commands::off_thread(move || {
        let race =
            shared_coordinator().create_race(&repo_path, &title, &prompt, &candidates, None)?;
        Ok(race.to_view())
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_best_of_n_promote(
    repo_path: String,
    race_id: String,
    candidate_id: String,
) -> Result<BestOfNRaceView, IpcError> {
    crate::commands::off_thread(move || {
        let race = shared_coordinator().get_race(&race_id)?;
        let expected_repo = validate_repo(&repo_path)?;
        if Path::new(&race.repo_path) != expected_repo.as_path() {
            return Err(CommandError::plain(
                "Race does not belong to the requested repository.",
            ));
        }
        let mut gate = |_argv: &[&str]| Ok(());
        shared_coordinator().promote_winner(
            &race_id,
            &candidate_id,
            None,
            false,
            false,
            &mut gate,
        )?;
        let updated = shared_coordinator().get_race(&race_id)?;
        Ok(updated.to_view())
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_transcript_fts_search(
    repo_path: String,
    query: String,
    limit: Option<usize>,
) -> Result<Vec<TranscriptFtsHit>, IpcError> {
    crate::commands::off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        let repo_str = repo.to_string_lossy().into_owned();
        let lim = limit.unwrap_or(DEFAULT_FTS_LIMIT).clamp(1, MAX_FTS_LIMIT);
        search_repo_provenance(&repo_str, &query, lim).map_err(CommandError::plain)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_mcp_inspector_recent(
    tool_filter: Option<String>,
    limit: Option<usize>,
) -> Result<McpInspectorSnapshot, IpcError> {
    crate::commands::off_thread(move || {
        Ok(McpCallInspector::global().snapshot(tool_filter.as_deref(), limit))
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_workspace_import_preview(
    source_kind: Option<String>,
    custom_path: Option<String>,
) -> Result<WorkspaceImportPreview, IpcError> {
    crate::commands::off_thread(move || {
        preview_workspace_imports(source_kind.as_deref(), custom_path.as_deref())
    })
    .await
}

// ---------------------------------------------------------------------------
// Diagnostic logging & crash report commands
// ---------------------------------------------------------------------------

#[tauri::command(async)]
pub fn cmd_diagnostic_log_tail(max_lines: Option<usize>) -> Vec<String> {
    record_poll_skip();
    diagnostic_tail(max_lines.unwrap_or(DEFAULT_TAIL_LINES))
}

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

#[tauri::command(async)]
pub async fn cmd_diagnostic_log_files() -> LogFilesReport {
    on_blocking_pool(retention::log_files_report)
        .await
        .unwrap_or_else(|error| {
            LogFilesReport::unavailable(&format!("could not list the log files: {error}"))
        })
}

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

#[tauri::command(async)]
pub async fn cmd_diagnostic_set_detailed(enabled: bool) -> bool {
    on_blocking_pool(move || set_detailed_logging(enabled))
        .await
        .unwrap_or_else(|_| detailed_logging())
}

#[tauri::command(async)]
pub async fn cmd_diagnostic_reveal_logs(app: tauri::AppHandle) -> Result<(), String> {
    let (dir, _) = sink_location().ok_or_else(|| {
        "This process keeps no durable log, so there is no folder to open".to_string()
    })?;
    on_blocking_pool(move || crate::desktop::shell::open_owned_directory(&app, &dir))
        .await
        .map_err(|error| format!("Could not open the log folder: {error}"))?
}

#[tauri::command(async)]
pub async fn cmd_crash_report_pending() -> Result<Option<CrashReportView>, String> {
    on_blocking_pool(pending_crash_report).await?
}

#[tauri::command(async)]
pub async fn cmd_crash_report_resolve(
    signature: String,
    dont_ask_again: bool,
) -> Result<(), String> {
    on_blocking_pool(move || resolve_crash_report(&signature, dont_ask_again)).await?
}

#[tauri::command(async)]
pub async fn cmd_crash_report_preflight(signature: String) -> Result<Preflight, String> {
    on_blocking_pool(move || preflight_crash_report(&signature)).await?
}

#[tauri::command(async)]
pub async fn cmd_crash_report_post(
    signature: String,
    title: String,
    body: String,
) -> Result<PostOutcome, String> {
    on_blocking_pool(move || post_crash_report(&signature, &title, &body)).await?
}

#[tauri::command(async)]
pub async fn cmd_crash_report_comment(
    signature: String,
    issue_number: u64,
    body: String,
) -> Result<String, String> {
    on_blocking_pool(move || comment_crash_report(&signature, issue_number, &body)).await?
}

#[tauri::command(async)]
pub async fn cmd_crash_report_bundle(
    app: tauri::AppHandle,
    signature: String,
) -> Result<CrashBundle, String> {
    on_blocking_pool(move || {
        let (dir, destination) = prepare_crash_bundle_path(&signature)?;
        let outcome = crate::desktop::diagnostics::export_diagnostics_bundle(
            None,
            Some(&destination.to_string_lossy()),
        )
        .map_err(|error| error.message().to_string())?;
        prune_crash_bundles(&dir);
        let _ = crate::desktop::shell::open_owned_directory(&app, &dir);
        Ok(CrashBundle {
            path: destination.to_string_lossy().into_owned(),
            redacted_count: outcome.redacted_count,
        })
    })
    .await?
}

#[tauri::command(async)]
pub async fn cmd_crash_safe_mode_status() -> Result<SafeModeStatus, String> {
    on_blocking_pool(crash_safe_mode_status).await
}

#[tauri::command(async)]
pub async fn cmd_crash_safe_mode_clear() -> Result<SafeModeStatus, String> {
    on_blocking_pool(|| {
        let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
        let requested = crate::mods::safe_mode_requested_in_env_or_args(&args);
        clear_crash_safe_mode(requested.as_deref())
    })
    .await?
}

// ---------------------------------------------------------------------------
// Workbench commands
// ---------------------------------------------------------------------------

pub(crate) fn announce_workbench<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    response: &serde_json::Value,
) {
    use tauri::Emitter as _;
    if let Some(sequence) = response["sequence"].as_u64() {
        if let Err(error) = app.emit(
            "workbench-changed",
            serde_json::json!({ "sequence": sequence }),
        ) {
            log::warn!(target: "workbench", "change notification failed: {error}");
        }
    }
}

#[tauri::command]
pub async fn cmd_workbench_launch_terminal(
    state: State<'_, WorkbenchState>,
    terminals: State<'_, crate::terminal::TerminalSessions>,
    app: tauri::AppHandle,
    input: String,
    on_output: crate::terminal_gui::OutputChannel,
) -> Result<crate::terminal::TerminalSpawned, WorkbenchError> {
    let launch = crate::workbench::terminal_run::parse(&input)?;
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    let terminals = terminals.inner().clone();
    let output = crate::terminal_gui::output_sink_from_channel(on_output);
    tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        crate::workbench::terminal_run::spawn(&app, &terminals, &state, launch, output)
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))?
}

#[tauri::command]
pub async fn cmd_workbench_request(
    state: State<'_, WorkbenchState>,
    app: tauri::AppHandle,
    method: String,
    input: String,
) -> Result<String, WorkbenchError> {
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    let response = tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        state.request(&method, &input)
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))??;
    announce_workbench(&app, &response);
    Ok(response.to_string())
}

#[tauri::command]
pub async fn cmd_workbench_register_repository(
    state: State<'_, WorkbenchState>,
    app: tauri::AppHandle,
    repo_path: String,
    id: String,
    request_id: String,
) -> Result<String, WorkbenchError> {
    if repo_path.len() > 16_384 || id.len() > 128 || request_id.len() > 128 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Repository request exceeds the size limit.",
        ));
    }
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    let response = tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        state.register(&repo_path, &id, &request_id)
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))??;
    announce_workbench(&app, &response);
    Ok(response.to_string())
}

#[tauri::command]
pub async fn cmd_workbench_relink_repository(
    state: State<'_, WorkbenchState>,
    app: tauri::AppHandle,
    repository_id: String,
    expected_revision: i64,
    repo_path: String,
    request_id: String,
) -> Result<String, WorkbenchError> {
    if repo_path.len() > 16_384 || repository_id.len() > 128 || request_id.len() > 128 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Repository request exceeds the size limit.",
        ));
    }
    if expected_revision < 1 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Only a registered repository can be relinked.",
        ));
    }
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    let response = tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        state.relink(&repository_id, expected_revision, &repo_path, &request_id)
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))??;
    announce_workbench(&app, &response);
    Ok(response.to_string())
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_inbox_decompose_task(
    state: State<'_, WorkbenchState>,
    app: tauri::AppHandle,
    repo_path: String,
    title: String,
    description: Option<String>,
    subtasks: Vec<String>,
    assign_agent: Option<String>,
    branch: Option<String>,
) -> Result<InboxDecomposeReceipt, WorkbenchError> {
    if repo_path.len() > 16_384 || title.trim().is_empty() || subtasks.len() > 32 {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Task decomposition request is empty or exceeds bounds.",
        ));
    }
    let reservation = state.admit().await?;
    let state = state.inner().clone();
    let (parent_res, receipt) = tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        state.decompose_task(
            repo_path,
            title,
            description,
            subtasks,
            assign_agent,
            branch,
        )
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))??;
    announce_workbench(&app, &parent_res);
    Ok(receipt)
}
