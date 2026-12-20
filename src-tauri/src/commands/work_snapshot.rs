// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Composite local snapshot command for the Work view.

use super::*;

/// Builds the complete local Work view snapshot (tasks, worktrees at
/// `ScanDepth::Dirty`, parked operations, batched anchor-ledger bindings, task
/// scopes, ledger tail, and grants) in one repository authentication pass and
/// one IPC round trip.
///
/// Every facet carries its own `ok` / `error` state so a single broken facet
/// degrades only that facet without rejecting the entire command.
#[tauri::command(async)]
pub async fn cmd_work_snapshot(
    repo_path: String,
    ledger_limit: Option<u32>,
) -> Result<crate::work_snapshot::WorkSnapshot, IpcError> {
    let limit = ledger_limit.unwrap_or(crate::work_snapshot::LEDGER_WINDOW);
    off_thread(move || Ok(crate::work_snapshot::build_work_snapshot(&repo_path, limit))).await
}
