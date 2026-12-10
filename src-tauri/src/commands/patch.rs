//! Patch export, preview, session management, and guarded patch/mailbox apply commands.
//!
//! All file and folder selections happen inside Rust via `rfd::AsyncFileDialog` and
//! return opaque session IDs or filenames — the webview never supplies arbitrary
//! filesystem paths.

use super::*;
use crate::engine::patch_session::{
    PatchApplyMode, PatchApplyResult, PatchExportOptions, PatchExportPreview,
    PatchFolderExportResult, PatchSessionSnapshot, PatchSessionStore, MAX_PATCH_BYTES,
};
use crate::ipc_error::CommandError;

// Keep PatchSession's byte cap pinned to export.rs's MAX_EXPORT_BYTES (16 MiB).
const _: () = assert!(MAX_PATCH_BYTES == MAX_EXPORT_BYTES);

/// Previews a single commit, commit range, or local diff export as formatted patches.
#[tauri::command(async)]
pub async fn cmd_patch_preview_export(
    repo_path: String,
    options: PatchExportOptions,
) -> Result<PatchExportPreview, IpcError> {
    off_thread(move || GitWriter::preview_export_patch(&repo_path, &options)).await
}

/// Opens a native folder picker and writes a numbered `git format-patch` series there.
/// Returns `Ok(None)` when the folder dialog is cancelled.
#[tauri::command(async)]
pub async fn cmd_patch_export_folder(
    repo_path: String,
    options: PatchExportOptions,
) -> Result<Option<PatchFolderExportResult>, IpcError> {
    crate::engine::patch_session::validate_export_options(&options)
        .map_err(|e| IpcError::from(e.message().to_string()))?;
    let Some(handle) = rfd::AsyncFileDialog::new()
        .set_title("Export patch series to folder")
        .pick_folder()
        .await
    else {
        return Ok(None);
    };
    let dir = handle.path().to_path_buf();
    let folder_name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "folder".to_string());
    let files =
        off_thread(move || GitWriter::format_patch_to_dir(&repo_path, &options, &dir)).await?;
    Ok(Some(PatchFolderExportResult { folder_name, files }))
}

/// Opens a native file picker for `.patch` / `.mbox` files, parses and dry-runs each
/// patch against `repo_path`, and returns an opaque session ID + summaries.
/// Returns `Ok(None)` when the file dialog is cancelled.
#[tauri::command(async)]
pub async fn cmd_patch_open_session(
    state: State<'_, PatchSessionStore>,
    repo_path: String,
) -> Result<Option<PatchSessionSnapshot>, IpcError> {
    let Some(handles) = rfd::AsyncFileDialog::new()
        .set_title("Open patch or mailbox files")
        .add_filter("Git patches", &["patch", "mbox", "diff"])
        .pick_files()
        .await
    else {
        return Ok(None);
    };
    let paths: Vec<std::path::PathBuf> = handles
        .into_iter()
        .map(|h| h.path().to_path_buf())
        .collect();
    if paths.is_empty() {
        return Ok(None);
    }
    let store = state.inner().clone();
    let snapshot = off_thread(move || store.open_from_files(&repo_path, &paths)).await?;
    Ok(Some(snapshot))
}

/// Explicitly closes an active patch session and frees its in-memory buffers.
#[tauri::command(async)]
pub async fn cmd_patch_close_session(
    state: State<'_, PatchSessionStore>,
    session_id: String,
) -> Result<(), IpcError> {
    let store = state.inner().clone();
    off_thread(move || {
        store.close_session(&session_id);
        Ok(())
    })
    .await
}

/// Core implementation shared by [`cmd_patch_apply_session`] and guard parity tests.
#[allow(clippy::too_many_arguments)]
pub(super) fn execute_patch_apply_session(
    store: &PatchSessionStore,
    repo_path: &str,
    session_id: &str,
    selected_indices: &[usize],
    mode: PatchApplyMode,
    three_way: bool,
    reject: bool,
    signoff: bool,
) -> Result<Guarded<PatchApplyResult>, CommandError> {
    let (payload, selected_count) =
        store.build_selected_payload(repo_path, session_id, selected_indices, mode)?;

    match mode {
        PatchApplyMode::WorkingTree | PatchApplyMode::Index => {
            let index_only = mode == PatchApplyMode::Index;
            let argv = GitWriter::apply_patch_argv(index_only, three_way, reject);
            let policy = guard(repo_path, &argv)?;
            GitWriter::apply_patch_content(repo_path, &payload, index_only, three_way, reject)?;
            Ok(Guarded {
                policy,
                output: PatchApplyResult {
                    applied_count: selected_count,
                    mode,
                    stopped_on_conflict: false,
                    message: format!(
                        "Applied {selected_count} {} to {}.",
                        if selected_count == 1 {
                            "patch"
                        } else {
                            "patches"
                        },
                        if index_only { "index" } else { "working tree" }
                    ),
                },
            })
        }
        PatchApplyMode::Mailbox => {
            let argv = GitWriter::apply_mailbox_argv(three_way, signoff);
            let policy = guard(repo_path, &argv)?;
            let output = GitWriter::apply_mailbox_content(
                repo_path,
                &payload,
                selected_count,
                three_way,
                signoff,
            )?;
            Ok(Guarded { policy, output })
        }
    }
}

/// Applies the selected subset of patches from an open session using `git apply` or `git am`.
/// Every mutation passes through `guard` and `repo_mutation_lock`.
#[allow(clippy::too_many_arguments)]
#[tauri::command(async)]
pub async fn cmd_patch_apply_session(
    state: State<'_, PatchSessionStore>,
    repo_path: String,
    session_id: String,
    selected_indices: Vec<usize>,
    mode: PatchApplyMode,
    three_way: bool,
    reject: bool,
    signoff: bool,
) -> Result<Guarded<PatchApplyResult>, IpcError> {
    let store = state.inner().clone();
    off_thread(move || {
        execute_patch_apply_session(
            &store,
            &repo_path,
            &session_id,
            &selected_indices,
            mode,
            three_way,
            reject,
            signoff,
        )
    })
    .await
}
