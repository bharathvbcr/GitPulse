// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The task board's one request command. It is here, and not in
//! `crate::workbench`, because preparing and cancelling an attempt make and
//! remove a worktree for the person who clicked.

use super::policy::app_route;
use crate::workbench::{announce, WorkbenchError, WorkbenchState};
use tauri::State;

/// A task board request from the app's own window: the git commands it leads to
/// are Waylode's own.
pub(crate) fn request_from_window(
    state: &WorkbenchState,
    method: &str,
    input: &str,
) -> Result<serde_json::Value, WorkbenchError> {
    state.request_on(app_route(), method, input)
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
        request_from_window(&state, &method, &input)
    })
    .await
    .map_err(|e| WorkbenchError::new("worker_error", e.to_string()))??;
    announce(&app, &response);
    Ok(response.to_string())
}
