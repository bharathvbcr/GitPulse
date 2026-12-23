// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The two Best-of-N commands that change the repository: promoting a winner
//! and cancelling a race. Both remove the race's own worktrees and branches.

use super::*;
use crate::engine::best_of_n::{shared_coordinator, BestOfNPromoteResponse, BestOfNRaceView};
use crate::engine::land_queue::harness_policy_gate;
use crate::harness::GateArgv;

/// Wave-3 IPC helper: promotes the selected winning candidate into the race's
/// base branch through `LandQueueRegistry` with `ci_local` and `harness_policy_gate`
/// enforcement, and retires all losing worktrees.
#[tauri::command(async)]
pub async fn cmd_best_of_n_promote(
    app: tauri::AppHandle,
    repo_path: String,
    race_id: String,
    candidate_id: String,
    require_ci_pass: Option<bool>,
) -> Result<BestOfNPromoteResponse, IpcError> {
    shared_coordinator().ensure_tauri_emitter(&app);
    off_thread(move || {
        let (expected_repo, _) =
            shared_coordinator().hydrate_and_verify_ownership(&repo_path, &race_id)?;
        crate::repository_trust::require(&expected_repo)?;
        let route = app_route();
        let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(route, &expected_repo, argv);
        let report = shared_coordinator().promote_winner_on(
            route,
            &race_id,
            &candidate_id,
            None,
            false,
            require_ci_pass.unwrap_or(true),
            &mut gate,
        )?;
        let updated = shared_coordinator().get_race(&race_id)?;
        Ok(BestOfNPromoteResponse {
            race: updated.to_view(),
            report,
        })
    })
    .await
}

/// Wave-3 IPC helper: cancels a Best-of-N race, terminates active candidate
/// sessions, retires all candidate worktrees/branches, and returns the updated view.
#[tauri::command(async)]
pub async fn cmd_best_of_n_cancel(
    app: tauri::AppHandle,
    repo_path: String,
    race_id: String,
) -> Result<BestOfNRaceView, IpcError> {
    shared_coordinator().ensure_tauri_emitter(&app);
    off_thread(move || {
        let updated =
            shared_coordinator().cancel_race_in_repo(&repo_path, &race_id, app_route())?;
        Ok(updated.to_view())
    })
    .await
}
