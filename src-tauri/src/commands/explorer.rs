// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Structured file previews and declarative VS Code extensions.

use super::{off_thread, CommandError, IpcError};
use crate::engine::git_reader::{FileBlob, GitReader};
use crate::vscode_ext::{
    extensions_root_dir, store_lock, ExtensionStore, ExtensionsSnapshot,
    EVENT_VSCODE_EXTENSIONS_CHANGED,
};
use tauri::{AppHandle, Emitter};
use waylode_explorer::formats::{has_preview, preview, FilePreview};

/// The structured preview of a table, notebook or archive. `folder_mode` reads
/// from a plain folder the person opened for browsing instead of a repository;
/// both go through the same contained read as opening the file does.
#[tauri::command(async)]
pub async fn cmd_get_file_preview(
    repo_path: String,
    file_path: String,
    folder_mode: Option<bool>,
) -> Result<FilePreview, IpcError> {
    off_thread(move || file_preview(&repo_path, &file_path, folder_mode.unwrap_or(false))).await
}

fn file_preview(
    repo_path: &str,
    file_path: &str,
    folder_mode: bool,
) -> Result<FilePreview, CommandError> {
    if !has_preview(file_path) {
        return Ok(FilePreview::None);
    }
    let blob = if folder_mode {
        crate::engine::folder_browse::get_folder_file_blob(repo_path, file_path, false)?
    } else {
        GitReader::get_file_blob_view(repo_path, file_path, None)?
    };
    Ok(preview(file_path, &blob_bytes(blob)?))
}

/// The bytes a blob was made from. Text that was not valid UTF-8 has already
/// had its bad bytes replaced; every archive format carries NUL bytes in its
/// header, so archives arrive as base64 and are exact.
fn blob_bytes(blob: FileBlob) -> Result<Vec<u8>, CommandError> {
    use base64::Engine as _;
    match (blob.text, blob.base64) {
        (Some(text), _) => Ok(text.into_bytes()),
        (None, Some(data)) => base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|e| format!("The file could not be read: {e}").into()),
        (None, None) => Ok(Vec::new()),
    }
}

/// Runs `body` on the store as saved on disk and answers with what it left.
fn with_store(
    body: impl FnOnce(&mut ExtensionStore) -> Result<(), String>,
) -> Result<ExtensionsSnapshot, CommandError> {
    let _one_at_a_time = store_lock();
    let mut store = ExtensionStore::load(&extensions_root_dir()?);
    body(&mut store)?;
    Ok(store.snapshot()?)
}

#[tauri::command(async)]
pub async fn cmd_vscode_extensions_list() -> Result<ExtensionsSnapshot, IpcError> {
    off_thread(|| with_store(|_| Ok(()))).await
}

/// Installs a local `.vsix`, switched off. Nothing is downloaded.
#[tauri::command(async)]
pub async fn cmd_vscode_extensions_install(
    app: AppHandle,
    source: String,
) -> Result<ExtensionsSnapshot, IpcError> {
    let snapshot = off_thread(move || with_store(|store| store.install(&source).map(drop))).await?;
    let _ = app.emit(EVENT_VSCODE_EXTENSIONS_CHANGED, ());
    Ok(snapshot)
}

#[tauri::command(async)]
pub async fn cmd_vscode_extensions_set_enabled(
    app: AppHandle,
    extension_id: String,
    enabled: bool,
    expected_sha256: Option<String>,
) -> Result<ExtensionsSnapshot, IpcError> {
    let snapshot = off_thread(move || {
        with_store(|store| store.set_enabled(&extension_id, enabled, expected_sha256.as_deref()))
    })
    .await?;
    let _ = app.emit(EVENT_VSCODE_EXTENSIONS_CHANGED, ());
    Ok(snapshot)
}

#[tauri::command(async)]
pub async fn cmd_vscode_extensions_uninstall(
    app: AppHandle,
    extension_id: String,
) -> Result<ExtensionsSnapshot, IpcError> {
    let snapshot = off_thread(move || with_store(|store| store.uninstall(&extension_id))).await?;
    let _ = app.emit(EVENT_VSCODE_EXTENSIONS_CHANGED, ());
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_reader::build_file_blob;

    #[test]
    fn binary_and_text_files_reach_the_reader_as_they_are_on_disk() {
        let binary = b"PK\x05\x06\0\0\xff\xfe".to_vec();
        for (name, bytes) in [("a.zip", binary), ("a.csv", b"a,b\r\n1,2".to_vec())] {
            let blob = build_file_blob(name, &bytes, None);
            assert_eq!(blob_bytes(blob).unwrap(), bytes);
        }
    }

    #[test]
    fn a_preview_stays_inside_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q"]);
        // Windows cannot prove who owns a repository, so there an unapproved one is refused.
        crate::test_support::trust_repo(&repo);
        std::fs::write(repo.join("data.csv"), "a;b\n1;2\n").unwrap();
        std::fs::write(dir.path().join("secret.csv"), "x,y\n1,2\n").unwrap();
        let repo = repo.to_str().unwrap();

        let FilePreview::Table(table) = file_preview(repo, "data.csv", false).unwrap() else {
            panic!("expected a table");
        };
        assert_eq!(table.rows, [["1", "2"]]);
        assert!(file_preview(repo, "../secret.csv", false).is_err());
        // Folder mode needs the folder to have been opened by the person.
        assert!(file_preview(repo, "data.csv", true).is_err());
        // A file with no preview is not read at all.
        assert_eq!(
            file_preview(repo, "../x.rs", false).unwrap(),
            FilePreview::None
        );
    }
}
