// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! One file's commit history for the file viewer.

use super::{off_thread, IpcError};
use crate::engine::file_commits::{get_file_history, FileHistoryPage};

/// One page of the commits that changed `file_path`, newest first, followed
/// across renames, from `revision` or HEAD.
#[tauri::command(async)]
pub async fn cmd_get_file_history(
    repo_path: String,
    file_path: String,
    revision: Option<String>,
    limit: Option<u32>,
    skip: Option<u32>,
) -> Result<FileHistoryPage, IpcError> {
    off_thread(move || get_file_history(&repo_path, &file_path, revision.as_deref(), limit, skip))
        .await
}
