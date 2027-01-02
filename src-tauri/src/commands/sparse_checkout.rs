// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Tauri IPC commands for inspecting and updating Git sparse checkouts.

use super::*;
use crate::engine::sparse_checkout::{
    sparse_checkout_add_with, sparse_checkout_disable_with, sparse_checkout_set_with,
    sparse_checkout_status, SparseCheckoutStatus,
};
use crate::ipc_error::CommandError;

/// Returns whether sparse checkout is enabled, whether cone mode is active,
/// and the sorted list of active directories (or raw patterns in non-cone mode).
#[tauri::command(async)]
pub async fn cmd_sparse_checkout_status(
    repo_path: String,
) -> Result<SparseCheckoutStatus, IpcError> {
    off_thread(move || {
        crate::engine::process::mark_user_action(&repo_path);
        sparse_checkout_status(&repo_path)
    })
    .await
}

/// Replaces the active cone-mode sparse-checkout directories after verifying
/// working-tree cleanliness and judging the exact `git sparse-checkout` argv.
#[tauri::command(async)]
pub async fn cmd_sparse_checkout_set(
    repo_path: String,
    paths: Vec<String>,
) -> Result<Guarded<SparseCheckoutStatus>, IpcError> {
    off_thread(move || {
        crate::engine::process::mark_user_action(&repo_path);
        let (policy, output) = sparse_checkout_set_with(&repo_path, &paths, |argv| {
            guard_argv(&repo_path, argv).map_err(CommandError::from)
        })?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Adds one or more directories to the active cone-mode sparse checkout after
/// verifying working-tree cleanliness and judging the exact `git sparse-checkout` argv.
#[tauri::command(async)]
pub async fn cmd_sparse_checkout_add(
    repo_path: String,
    paths: Vec<String>,
) -> Result<Guarded<SparseCheckoutStatus>, IpcError> {
    off_thread(move || {
        crate::engine::process::mark_user_action(&repo_path);
        let (policy, output) = sparse_checkout_add_with(&repo_path, &paths, |argv| {
            guard_argv(&repo_path, argv).map_err(CommandError::from)
        })?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Disables sparse checkout and restores the full working tree after verifying
/// working-tree cleanliness and judging `git sparse-checkout disable`.
#[tauri::command(async)]
pub async fn cmd_sparse_checkout_disable(
    repo_path: String,
) -> Result<Guarded<SparseCheckoutStatus>, IpcError> {
    off_thread(move || {
        crate::engine::process::mark_user_action(&repo_path);
        let (policy, output) = sparse_checkout_disable_with(&repo_path, |argv| {
            guard_argv(&repo_path, argv).map_err(CommandError::from)
        })?;
        Ok(Guarded { policy, output })
    })
    .await
}
