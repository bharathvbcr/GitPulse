// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The Best-of-N commands that change the repository: starting a race, promoting
//! a winner and cancelling. Each can remove the race's own worktrees and branches.

use super::*;
use crate::engine::best_of_n::{
    shared_coordinator, BestOfNCandidateSpec, BestOfNPromoteResponse, BestOfNRaceView,
    MaviCandidateLauncher, RaceConsent, RaceLaunch,
};
use crate::engine::land_queue::harness_policy_gate;
use crate::harness::GateArgv;
use crate::ipc_error::CommandError;

/// Wave-3 IPC helper: starts a new Best-of-N worktree race across heterogeneous
/// candidate providers/models and launches one structured Mavi session per
/// candidate worktree.
#[tauri::command(async)]
pub async fn cmd_best_of_n_start(
    app: tauri::AppHandle,
    mavi: tauri::State<'_, crate::mavi::MaviState>,
    repo_path: String,
    title: String,
    prompt: String,
    candidates: Vec<BestOfNCandidateSpec>,
    acknowledged: Option<bool>,
) -> Result<BestOfNRaceView, IpcError> {
    shared_coordinator().ensure_tauri_emitter(&app);
    let mavi = mavi.inner().clone();
    off_thread(move || {
        let consent = RaceConsent::from_acknowledgement(acknowledged)?;
        for spec in &candidates {
            MaviCandidateLauncher::resolve_backend(&spec.provider)?;
        }
        let available = mavi.available_slots();
        if candidates.len() > available {
            return Err(CommandError::plain(format!(
                "Cannot start Best-of-N race with {} candidates: only {available} of {} Manvi live session slots are available.",
                candidates.len(),
                crate::mavi::MAX_LIVE
            )));
        }
        let launcher = MaviCandidateLauncher::new(app, mavi);
        let race = shared_coordinator().start_race_with_launcher_static(
            &repo_path,
            &title,
            &prompt,
            &candidates,
            None,
            RaceLaunch {
                launcher: &launcher,
                consent,
                route: app_route(),
            },
        )?;
        Ok(race.to_view())
    })
    .await
}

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
