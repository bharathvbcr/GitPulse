// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Language-aware layout checks for the file editor.

use super::{off_thread, IpcError};
use waylode_explorer::guards::{check, GuardReport};

/// Checks editor text as the language `file_path` names. Judges only what it is
/// handed: it reads no file, so an unsaved draft is checked as it stands.
#[tauri::command(async)]
pub async fn cmd_check_language_guards(
    file_path: String,
    text: String,
) -> Result<GuardReport, IpcError> {
    off_thread(move || Ok(check(&file_path, &text))).await
}
