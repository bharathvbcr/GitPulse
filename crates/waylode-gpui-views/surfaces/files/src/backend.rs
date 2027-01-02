// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the files surface needs from its host.
//!
//! Every method may block: the views call them from background tasks only.
//! Reading a file for the editor, saving it, its history and its highlighting
//! are `waylode_gpui_views::explorer::ExplorerBackend`, which has a real host
//! already; [`FilesBackend::explorer`] gives one for each checkout or folder.

use std::path::Path;
use std::sync::Arc;

use waylode_gpui_views::explorer::ExplorerBackend;

use crate::wire::*;

pub trait FilesBackend: Send + Sync + 'static {
    /// The editor's host for a checkout, or for a folder outside Git when
    /// `folder` is set. Cheap to call; it reads nothing by itself.
    fn explorer(&self, root: &Path, folder: bool) -> Arc<dyn ExplorerBackend>;

    /// `cmd_list_repo_files`.
    fn list_repo_files(&self, repo: &str) -> Result<Vec<String>, String>;

    /// `cmd_get_status`.
    fn status(&self, repo: &str) -> Result<Vec<FileStatus>, String>;

    /// `cmd_list_folder_files`.
    fn list_folder_files(&self, folder: &str) -> Result<FolderFileListing, String>;

    /// `cmd_resolve_path_target`.
    fn resolve_path_target(
        &self,
        path: &str,
        base_dir: Option<&str>,
    ) -> Result<ResolvedPathTarget, String>;

    /// `cmd_allow_folder_edits`. Asks the person; `false` when they said no.
    fn allow_folder_edits(&self, folder: &str) -> Result<bool, String>;

    /// `cmd_get_file_blob`, or `cmd_get_folder_file_blob` for a folder.
    fn file_blob(&self, root: &str, folder: bool, path: &str) -> Result<FileBlob, String>;

    /// `cmd_create_file`. Makes the folders it needs and replaces nothing.
    fn create_file(&self, repo: &str, path: &str) -> Result<Guarded<()>, FileWriteError>;

    /// `cmd_write_file_content` with no expected base, for a file that is new.
    fn write_new_file(
        &self,
        repo: &str,
        path: &str,
        content: &str,
    ) -> Result<Guarded<()>, FileWriteError>;

    /// `cmd_move_path`.
    fn move_path(&self, repo: &str, from: &str, to: &str) -> Result<Guarded<()>, String>;

    /// `cmd_delete_path`.
    fn delete_path(&self, repo: &str, path: &str) -> Result<Guarded<DeleteOutcome>, String>;

    /// `cmd_change_index`: stages or unstages, in one index write.
    fn change_index(
        &self,
        repo: &str,
        paths: &[String],
        stage: bool,
    ) -> Result<Guarded<usize>, String>;

    /// `cmd_preview_discard`.
    fn preview_discard(
        &self,
        repo: &str,
        new_only: bool,
        path: Option<&str>,
    ) -> Result<DiscardPlan, String>;

    /// `cmd_discard_changes`. Cannot be undone.
    fn discard_changes(&self, repo: &str, path: &str) -> Result<Guarded<()>, String>;

    /// `cmd_discard_changes_batch`. Takes only the content that was shown.
    fn discard_shown(&self, repo: &str, files: &[ShownFile]) -> Result<Guarded<Discarded>, String>;

    /// `cmd_stash_list`.
    fn stashes(&self, repo: &str) -> Result<Vec<StashEntry>, String>;

    /// `cmd_stash_action` with `pop`. Refused when `index` is not `oid` now.
    fn pop_stash(&self, repo: &str, entry: &StashEntry) -> Result<(), String>;

    /// `cmd_search_content`.
    fn search_content(
        &self,
        repo: &str,
        pattern: &str,
        options: &ContentSearchOptions,
        cancel_token: &str,
    ) -> Result<ContentSearchReport, String>;

    /// `cmd_codeintel_cancel`.
    fn cancel(&self, cancel_token: &str) -> Result<bool, String>;

    /// `cmd_get_file_blame`.
    fn blame(
        &self,
        repo: &str,
        path: &str,
        revision: Option<&str>,
        ignore_whitespace: bool,
        ignore_revs: bool,
    ) -> Result<Vec<BlameLine>, String>;

    /// `cmd_get_commit_file_diff`, with whitespace.
    fn commit_file_diff(&self, repo: &str, commit: &str, path: &str)
        -> Result<DiffPayload, String>;

    /// `cmd_restore_file_from_commit`, from the commit itself. An answer with a
    /// loss wrote nothing: it runs when that loss's token is given back.
    fn restore_file(
        &self,
        repo: &str,
        commit: &str,
        path: &str,
        confirmed: Option<&str>,
    ) -> Result<Guarded<Option<RestoreLoss>>, String>;

    /// `cmd_list_remotes`.
    fn remotes(&self, repo: &str) -> Result<Vec<Remote>, String>;

    /// `cmd_get_file_coverage`.
    fn file_coverage(&self, repo: &str, path: &str) -> Result<FileCoverage, String>;

    /// `cmd_codeintel_symbols_for_file`, at the commit checked out now.
    fn file_symbols(&self, repo: &str, path: &str) -> Result<FileSymbols, String>;

    /// `cmd_detect_language`.
    fn detect_language(&self, path: &str) -> Result<LanguageInfo, String>;

    /// `cmd_inspect_asset`.
    fn inspect_asset(
        &self,
        root: &str,
        folder: bool,
        path: &str,
    ) -> Result<AssetInspection, String>;

    /// `cmd_read_asset_bytes`.
    fn asset_bytes(&self, root: &str, folder: bool, path: &str) -> Result<Vec<u8>, String>;

    /// `cmd_read_asset_texture`: width and height, then RGBA.
    fn asset_texture(&self, root: &str, folder: bool, path: &str) -> Result<Vec<u8>, String>;

    /// `cmd_docs_backlinks`.
    fn backlinks(&self, repo: &str, path: &str) -> Result<Vec<Backlink>, String>;

    /// `cmd_open_in_editor`.
    fn open_in_editor(&self, repo: &str, path: &str, line: Option<usize>) -> Result<(), String>;

    /// `cmd_open_worktree_path`.
    fn open_in_default_app(&self, repo: &str, path: &str) -> Result<(), String>;

    /// The Context tray of the terminals, which the web view keeps in
    /// `contextTray.ts` and no command reaches yet. `Ok(false)` when the same
    /// lines were there already.
    fn add_to_tray(
        &self,
        repo: &str,
        path: &str,
        first: usize,
        last: usize,
    ) -> Result<bool, String>;

    /// Why [`Self::add_to_tray`] has nowhere to go, if so.
    fn tray_unavailable(&self) -> Option<String> {
        None
    }
}
