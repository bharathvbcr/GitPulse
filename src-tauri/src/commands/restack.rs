// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Commands for what happens to stacked branches after a landing: the person's
//! setting, the record of restacks, and undoing one.

use super::policy::{guard_argv, VerdictFold};
use super::*;
use crate::engine::land_queue::PostLandRestackMode;
use crate::engine::post_land_restack::{self, Checks, RestackRecord};
use crate::workbench::WorkbenchState;

/// Why an automatic restack must leave the worktree at `path` alone. Lane claims
/// are not read here: the hold that is taken first has already refused them.
pub(super) fn worktree_free(
    workbench: &WorkbenchState,
    repo_path: &str,
    path: &str,
) -> Result<(), String> {
    workbench.refuse_if_run_uses(path)?;
    let in_use = crate::engine::worktree::live_process_refusal(std::path::Path::new(path))
        .or_else(|| crate::engine::worktree::agent_hold(repo_path, path, None, false));
    match in_use {
        Some(why) => Err(format!("its worktree is in use: {why}")),
        None => Ok(()),
    }
}

/// The recorded restacks, newest first.
#[tauri::command(async)]
pub async fn cmd_post_land_restacks(repo_path: String) -> Result<Vec<RestackRecord>, IpcError> {
    off_thread(move || post_land_restack::records(&crate::engine::validate_repo(&repo_path)?)).await
}

/// Puts the branches of one restack back, except those that moved since.
#[tauri::command(async)]
pub async fn cmd_undo_post_land_restack(
    repo_path: String,
    id: String,
    workbench: State<'_, WorkbenchState>,
) -> Result<Guarded<RestackRecord>, IpcError> {
    let workbench = workbench.inner().clone();
    off_thread(move || {
        post_land_restack::validate_record_id(&id)?;
        let repo = crate::engine::validate_repo(&repo_path)?;
        let fold = VerdictFold::default();
        let checks = Checks {
            gate: &|argv| guard_argv(&repo_path, argv).map(|verdict| fold.record(verdict)),
            worktree_free: &|path| worktree_free(&workbench, &repo_path, path),
            auto_resolve: false,
        };
        let output = post_land_restack::undo(&repo_path, &repo, &id, &checks)?;
        Ok(Guarded {
            policy: fold.finish().unwrap_or_else(no_git_verdict),
            output,
        })
    })
    .await
}

/// Stops reporting an interrupted restack. Changes no branch.
#[tauri::command(async)]
pub async fn cmd_acknowledge_post_land_restack(
    repo_path: String,
    id: String,
) -> Result<(), IpcError> {
    off_thread(move || {
        post_land_restack::validate_record_id(&id)?;
        post_land_restack::acknowledge(&crate::engine::validate_repo(&repo_path)?, &id)
    })
    .await
}

/// Saves the person's own choice. Turning on "auto" is confirmed in a system
/// dialog, so no page and no tool of an agent can do it alone. A program that runs
/// as the person can still write `tools.json` itself; nothing here stops that.
/// Returns what is saved.
#[tauri::command(async)]
pub async fn cmd_set_post_land_restack(
    mode: PostLandRestackMode,
) -> Result<PostLandRestackMode, IpcError> {
    off_thread(move || {
        crate::tool_config::save_post_land_restack(mode, &crate::desktop::confirm::native)
            .map_err(CommandError::from)
    })
    .await
}

/// Saves the person's own choice whether merges and restacks settle conflicts by
/// rule. Turning it on is confirmed in a system dialog, as in
/// [`cmd_set_post_land_restack`], and refused where it would do nothing. Returns what
/// is saved.
#[tauri::command(async)]
pub async fn cmd_set_auto_resolve_conflicts(on: bool) -> Result<bool, IpcError> {
    off_thread(move || {
        if let Some(why) = crate::tool_config::auto_resolve_unavailable().filter(|_| on) {
            return Err(CommandError::plain(why));
        }
        crate::tool_config::save_auto_resolve_conflicts(on, &crate::desktop::confirm::native)
            .map_err(CommandError::from)
    })
    .await
}
