//! Read-only repository inspection: status, diffs, file content, blame, history search, language stats.

use super::*;
use crate::engine::commit_signature::{verify_commit_signature, CommitSignatureCheck};
use crate::ipc_error::CommandError;

#[tauri::command(async)]
pub fn cmd_pick_folder() -> Option<String> {
    rfd::FileDialog::new()
        .set_title("Select Git Repository Directory")
        .pick_folder()
        .map(|p| p.to_string_lossy().to_string())
}

/// Long-running commands are `async fn`, but that alone only moves them off
/// the main thread: their bodies would still run as blocking code on the
/// shared async runtime's worker threads, starving every other command. Each
/// heavy body therefore runs through [`off_thread`], Tauri's blocking pool,
/// so an agent hammering status/fetch/graph in parallel keeps the runtime
/// responsive.
#[tauri::command(async)]
pub async fn cmd_count_branches(repo_path: String) -> Result<BranchCounts, IpcError> {
    off_thread(move || GitReader::count_branches(&repo_path)).await
}

#[tauri::command(async)]
pub async fn cmd_list_branches(
    repo_path: String,
    scope: Option<String>,
    remote: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
    query: Option<String>,
) -> Result<BranchPage, IpcError> {
    let opts = BranchListQuery {
        scope: BranchListScope::parse(scope.as_deref()),
        remote,
        offset: offset.unwrap_or(0),
        limit,
        query,
    };
    off_thread(move || GitReader::list_branches_page(&repo_path, opts)).await
}

/// Backfills per-branch churn after list_branches has rendered: the heavy
/// shortstat walks stay off the initial load and memoize through the oid-keyed
/// churn cache, so repeat calls while browsing are cheap.
#[tauri::command(async)]
pub async fn cmd_branch_stats(repo_path: String) -> Result<BranchStatsReport, IpcError> {
    off_thread(move || GitReader::branch_stats(&repo_path)).await
}

/// `skip_if_unchanged` is the status poll's: when the repository's watch can
/// show that nothing under the worktree has changed since the read it kept,
/// that read is returned and no git is spawned (see
/// [`crate::watcher::status_through_watch`]). Every other caller omits it and
/// always reads.
#[tauri::command(async)]
pub async fn cmd_get_status(
    watcher: State<'_, WatcherState>,
    repo_path: String,
    skip_if_unchanged: Option<bool>,
    request_id: Option<String>,
) -> Result<Vec<FileStatus>, IpcError> {
    get_status_through_watch(
        watcher.inner().clone(),
        repo_path,
        skip_if_unchanged.unwrap_or(false),
        request_id,
    )
    .await
}

pub(crate) async fn get_status_through_watch(
    watcher: WatcherState,
    repo_path: String,
    may_reuse: bool,
    request_id: Option<String>,
) -> Result<Vec<FileStatus>, IpcError> {
    let read = ReadScope::open(request_id.as_deref());
    off_thread_for("cmd_get_status", move || {
        let _cancellable = read.enter();
        crate::watcher::status_through_watch(&watcher, &repo_path, may_reuse, || {
            GitReader::get_status(&repo_path)
        })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_get_file_diff(
    repo_path: String,
    file_path: String,
    is_staged: bool,
    ignore_whitespace: Option<bool>,
) -> Result<DiffPayload, IpcError> {
    off_thread(move || {
        GitReader::get_file_diff(
            &repo_path,
            &file_path,
            is_staged,
            ignore_whitespace.unwrap_or(false),
        )
    })
    .await
}

/// Stops the read that was started under `request_id` (the `request_id` the
/// reads that take one were called with), because the caller that asked for it
/// has gone and no other waits. Always answers `Ok`: an id that is unknown,
/// finished or malformed changes nothing, and a cancel that loses the race
/// with the read's own end is not a failure. The answer says whether a live
/// read was signalled, which no caller needs to act on.
///
/// Reads nothing and writes nothing in the repository, so it is not guarded.
#[tauri::command(async)]
pub fn cmd_cancel_read(request_id: String) -> bool {
    crate::engine::process::read_cancel::cancel(&request_id)
}

#[tauri::command(async)]
pub async fn cmd_get_commit_diff(
    repo_path: String,
    commit_id: String,
    request_id: Option<String>,
) -> Result<DiffPayload, IpcError> {
    let read = ReadScope::open(request_id.as_deref());
    off_thread(move || {
        let _cancellable = read.enter();
        GitReader::get_commit_diff(&repo_path, &commit_id)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_get_commit_file_diff(
    repo_path: String,
    commit_id: String,
    file_path: String,
    request_id: Option<String>,
) -> Result<DiffPayload, IpcError> {
    let read = ReadScope::open(request_id.as_deref());
    off_thread(move || {
        let _cancellable = read.enter();
        GitReader::get_commit_file_diff(&repo_path, &commit_id, &file_path)
    })
    .await
}

/// The change between two revisions, `from..to` (default `two_dot`) or
/// `from...to` (`three_dot`, see [`GitReader::get_compare_diff`]); with
/// `file_path`, that one file of it.
#[tauri::command(async)]
pub async fn cmd_get_compare_diff(
    repo_path: String,
    from: String,
    to: String,
    file_path: Option<String>,
    mode: Option<CompareMode>,
    request_id: Option<String>,
) -> Result<DiffPayload, IpcError> {
    let read = ReadScope::open(request_id.as_deref());
    let mode = mode.unwrap_or_default();
    off_thread(move || {
        let _cancellable = read.enter();
        match file_path {
            Some(path) => GitReader::get_compare_file_diff(&repo_path, &from, &to, &path, mode),
            None => GitReader::get_compare_diff(&repo_path, &from, &to, mode),
        }
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_get_compare_files(
    repo_path: String,
    from: String,
    to: String,
    mode: Option<CompareMode>,
) -> Result<CompareFiles, IpcError> {
    let mode = mode.unwrap_or_default();
    off_thread(move || GitReader::get_compare_files(&repo_path, &from, &to, mode)).await
}

/// Message bodies for a batch of commits, in input order: the hover card's
/// read, which needs the message and not the patch `cmd_get_commit_details`
/// walks.
#[tauri::command(async)]
pub async fn cmd_get_commit_bodies(
    repo_path: String,
    commit_ids: Vec<String>,
) -> Result<Vec<CommitBody>, IpcError> {
    off_thread(move || GitReader::get_commit_bodies(&repo_path, &commit_ids)).await
}

/// Plain git notes for a batch of commits, in input order.
#[tauri::command(async)]
pub async fn cmd_get_commit_notes(
    repo_path: String,
    commit_ids: Vec<String>,
) -> Result<Vec<CommitNote>, IpcError> {
    off_thread(move || GitReader::get_commit_notes(&repo_path, &commit_ids)).await
}

#[tauri::command(async)]
pub async fn cmd_get_commit_files(
    repo_path: String,
    commit_id: String,
) -> Result<Vec<CommitFileChange>, IpcError> {
    off_thread(move || GitReader::get_commit_files(&repo_path, &commit_id)).await
}

#[tauri::command(async)]
pub async fn cmd_get_commit_details(
    repo_path: String,
    commit_id: String,
) -> Result<CommitDetails, IpcError> {
    off_thread(move || GitReader::get_commit_details(&repo_path, &commit_id)).await
}

/// Verifies the signature of the one commit the person selected. Separate from
/// [`cmd_get_commit_details`] because it runs their signing program, which can
/// take seconds (a keyserver, a pinentry); the details pane renders first and
/// this answers after, cached for a minute against the signing configuration.
#[tauri::command(async)]
pub async fn cmd_verify_commit_signature(
    repo_path: String,
    commit_id: String,
) -> Result<CommitSignatureCheck, IpcError> {
    off_thread(move || verify_commit_signature(&repo_path, &commit_id)).await
}

/// Reads the repository's active commit-signing settings (`commit.gpgsign`,
/// `gpg.format`, `user.signingkey`) via `git config --get` without running a
/// signing program.
#[tauri::command(async)]
pub async fn cmd_get_commit_signing_config(
    repo_path: String,
) -> Result<CommitSigningConfig, IpcError> {
    off_thread(move || GitWriter::commit_signing_config(&repo_path)).await
}

#[tauri::command(async)]
pub async fn cmd_get_file_content(
    repo_path: String,
    file_path: String,
    commit_id: Option<String>,
    from_index: Option<bool>,
) -> Result<String, IpcError> {
    off_thread(move || {
        GitReader::get_file_content_with_options(
            &repo_path,
            &file_path,
            commit_id.as_deref(),
            from_index.unwrap_or(false),
        )
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_get_file_blob(
    repo_path: String,
    file_path: String,
    commit_id: Option<String>,
    with_digest: Option<bool>,
) -> Result<FileBlob, IpcError> {
    off_thread(move || {
        // The digest names the version a save is judged against. A reader that
        // never saves (the diff viewer) asks for none and skips the hashing
        // pass; leaving the argument out keeps the digest, as before.
        if with_digest.unwrap_or(true) {
            GitReader::get_file_blob(&repo_path, &file_path, commit_id.as_deref())
        } else {
            GitReader::get_file_blob_view(&repo_path, &file_path, commit_id.as_deref())
        }
    })
    .await
}

/// Writes a file inside the repository, after the write gate has judged the
/// path. This is the file editor's save path, so it is a real edit and is
/// gated as one, and it keeps the file's CRLF endings and refuses to replace
/// bytes the editor could not decode (see `sandbox_write_edited_text`).
///
/// `expected_base` is the `disk_base` of the blob the draft was made from: the
/// save is refused as `changed_on_disk` when the file no longer has those
/// bytes. Leaving it out is an explicit overwrite. The reply's `disk_base` is
/// the base the draft carries from here on.
///
/// `overwrite` is the conflict banner's Overwrite: the buffer replaces a disk
/// file the editor could not round-trip (invalid UTF-8, mixed line endings)
/// byte-exactly instead of being refused. Leaving it out is an ordinary save.
#[tauri::command(async)]
pub async fn cmd_write_file_content(
    repo_path: String,
    file_path: String,
    content: String,
    expected_base: Option<String>,
    overwrite: Option<bool>,
) -> Result<Guarded<SavedFile>, FileWriteError> {
    super::payload::check_content("file content", &content, super::payload::MAX_CONTENT_BYTES)
        .map_err(|e| FileWriteError::from(e.to_string()))?;
    // The pool carries `String` errors; the typed one rides inside the `Ok`.
    off_thread(move || {
        Ok((|| {
            let policy = guard_file(&repo_path, &file_path, "modify")?;
            let save = if overwrite.unwrap_or(false) {
                sandbox_overwrite_edited_text
            } else {
                sandbox_save_edited_text
            };
            let output = save(&repo_path, &file_path, &content, expected_base.as_deref())?;
            crate::engine::document_buffer::global_document_buffer_service()
                .refresh_path(&repo_path, &file_path);
            Ok(Guarded { policy, output })
        })())
    })
    .await
    .map_err(|e| e.message)?
}

/// Creates an empty file that must not exist yet, for Explorer's New File.
/// Unlike [`cmd_write_file_content`] it never replaces anything: an existing
/// file, directory or link at the path is an `already_exists` error and is left
/// as it was.
#[tauri::command(async)]
pub async fn cmd_create_file(
    repo_path: String,
    file_path: String,
) -> Result<Guarded<()>, FileWriteError> {
    off_thread(move || {
        Ok((|| {
            let policy = guard_file(&repo_path, &file_path, "create")?;
            sandbox_create(&repo_path, &file_path)?;
            Ok(Guarded { policy, output: () })
        })())
    })
    .await
    .map_err(|e| e.message)?
}

/// Creates a directory that must not exist yet, for Explorer's New Folder.
/// Refuses with `already_exists` if a file, directory, or symlink already
/// occupies the target path.
#[tauri::command(async)]
pub async fn cmd_create_dir(
    repo_path: String,
    dir_path: String,
) -> Result<Guarded<()>, FileWriteError> {
    off_thread(move || {
        Ok((|| {
            let policy = guard_file(&repo_path, &dir_path, "create")?;
            sandbox_create_dir(&repo_path, &dir_path)?;
            Ok(Guarded { policy, output: () })
        })())
    })
    .await
    .map_err(|e| e.message)?
}

/// Syntax highlight spans for one document (UTF-16 offsets).
///
/// Uses MarkDev Tree-sitter grammars on the fast path and falls back to
/// `syntect` for 100+ additional languages/extensions. Unknown languages return
/// an empty list so the frontend keeps its regex tokenizer; oversized or
/// malformed input is an error so a truncated answer cannot look complete.
#[tauri::command(async)]
pub async fn cmd_syntax_highlight(
    language: String,
    code: String,
) -> Result<Vec<crate::syntax::SyntaxHighlightSpan>, IpcError> {
    off_thread(move || crate::syntax::highlight(&language, &code).map_err(CommandError::from)).await
}

#[tauri::command(async)]
pub fn cmd_detect_language(file_path: String) -> LanguageInfo {
    LanguageDetector::detect_from_path(&file_path)
}

#[tauri::command(async)]
pub async fn cmd_get_file_blame(
    repo_path: String,
    file_path: String,
    revision: Option<String>,
    options: Option<crate::engine::investigation::BlameOptions>,
) -> Result<Vec<BlameLine>, IpcError> {
    off_thread(move || {
        GitReader::get_file_blame(
            &repo_path,
            &file_path,
            revision.as_deref(),
            options.as_ref(),
        )
    })
    .await
}

/// Rename-following file history (`git log --follow`) with pagination and
/// space-safe literal pathspec handling. Supports cooperative cancellation via
/// the shared query-cancel registry.
#[tauri::command(async)]
pub async fn cmd_investigate_file_history(
    repo_path: String,
    file_path: String,
    options: Option<crate::engine::investigation::FileHistoryOptions>,
    cancel_token: Option<String>,
) -> Result<crate::engine::investigation::FileHistoryReport, IpcError> {
    off_thread(move || {
        let cancel = crate::codeintel::begin_cancellable_query(cancel_token.as_deref());
        let result = crate::engine::investigation::InvestigationEngine::file_history(
            &repo_path,
            &file_path,
            &options.unwrap_or_default(),
            &|| cancel.is_cancelled(),
        );
        crate::codeintel::finish_cancellable_query(cancel_token.as_deref());
        result
    })
    .await
}

/// Line-range evolution history (`git log -L <start>,<end>:<file_path>`).
/// Supports cooperative cancellation via the shared query-cancel registry.
#[tauri::command(async)]
pub async fn cmd_investigate_line_history(
    repo_path: String,
    file_path: String,
    start_line: usize,
    end_line: usize,
    options: Option<crate::engine::investigation::LineHistoryOptions>,
    cancel_token: Option<String>,
) -> Result<crate::engine::investigation::LineHistoryReport, IpcError> {
    off_thread(move || {
        let cancel = crate::codeintel::begin_cancellable_query(cancel_token.as_deref());
        let result = crate::engine::investigation::InvestigationEngine::line_history(
            &repo_path,
            &file_path,
            start_line,
            end_line,
            &options.unwrap_or_default(),
            &|| cancel.is_cancelled(),
        );
        crate::codeintel::finish_cancellable_query(cancel_token.as_deref());
        result
    })
    .await
}

/// Pickaxe (`-S`) or diff-regex (`-G`) search across commit history.
/// Supports cooperative cancellation via the shared query-cancel registry.
#[tauri::command(async)]
pub async fn cmd_investigate_pickaxe(
    repo_path: String,
    pattern: String,
    options: Option<crate::engine::investigation::PickaxeOptions>,
    cancel_token: Option<String>,
) -> Result<crate::engine::investigation::PickaxeReport, IpcError> {
    off_thread(move || {
        let cancel = crate::codeintel::begin_cancellable_query(cancel_token.as_deref());
        let result = crate::engine::investigation::InvestigationEngine::pickaxe(
            &repo_path,
            &pattern,
            &options.unwrap_or_default(),
            &|| cancel.is_cancelled(),
        );
        crate::codeintel::finish_cancellable_query(cancel_token.as_deref());
        result
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_list_repo_files(repo_path: String) -> Result<Vec<String>, IpcError> {
    off_thread(move || GitReader::list_repo_files(&repo_path)).await
}

#[tauri::command(async)]
pub async fn cmd_get_tree_window(
    request: crate::engine::workspace_tree::TreeWindowRequest,
) -> Result<crate::engine::workspace_tree::TreeWindowResponse, IpcError> {
    off_thread(move || {
        let cancel_token = request.cancel_token.clone();
        let cancel = crate::codeintel::begin_cancellable_query(cancel_token.as_deref());
        let result = crate::engine::workspace_tree::global_workspace_tree_service()
            .get_tree_window(&request, &|| cancel.is_cancelled());
        crate::codeintel::finish_cancellable_query(cancel_token.as_deref());
        result
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_toggle_tree_dir(
    repo_path: String,
    action: crate::engine::workspace_tree::TreeToggleAction,
    dir_path: Option<String>,
) -> Result<bool, IpcError> {
    off_thread(move || {
        crate::engine::workspace_tree::global_workspace_tree_service().toggle_dir(
            &repo_path,
            action,
            dir_path.as_deref(),
        )
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_query_workspace_files(
    repo_path: String,
    query: String,
    limit: Option<usize>,
    cancel_token: Option<String>,
) -> Result<crate::engine::workspace_tree::WorkspaceFileQueryResult, IpcError> {
    off_thread(move || {
        let cancel = crate::codeintel::begin_cancellable_query(cancel_token.as_deref());
        let result = crate::engine::workspace_tree::global_workspace_tree_service().query_files(
            &repo_path,
            &query,
            limit.unwrap_or(200),
            &|| cancel.is_cancelled(),
        );
        crate::codeintel::finish_cancellable_query(cancel_token.as_deref());
        result
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_evict_workspace_tree(repo_path: String) -> Result<bool, IpcError> {
    off_thread(move || {
        let evicted_tree =
            crate::engine::workspace_tree::global_workspace_tree_service().evict_repo(&repo_path);
        let closed_docs = crate::engine::document_buffer::global_document_buffer_service()
            .close_repo_documents(&repo_path);
        Ok(evicted_tree || closed_docs > 0)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_open_document(
    repo_path: String,
    file_path: String,
    folder_mode: Option<bool>,
) -> Result<crate::engine::document_buffer::OpenDocumentResponse, IpcError> {
    off_thread(move || {
        crate::engine::document_buffer::global_document_buffer_service().open_document(
            &repo_path,
            &file_path,
            folder_mode.unwrap_or(false),
        )
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_get_document_lines(
    handle_id: u64,
    start_line: usize,
    count: usize,
) -> Result<crate::engine::document_buffer::DocumentLinesResponse, IpcError> {
    off_thread(move || {
        crate::engine::document_buffer::global_document_buffer_service()
            .get_lines(handle_id, start_line, count)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_search_document(
    handle_id: u64,
    query: String,
    case_sensitive: Option<bool>,
    regex: Option<bool>,
    max_matches: Option<usize>,
    cancel_token: Option<String>,
) -> Result<crate::engine::document_buffer::DocumentSearchResponse, IpcError> {
    off_thread(move || {
        let cancel = crate::codeintel::begin_cancellable_query(cancel_token.as_deref());
        let result = crate::engine::document_buffer::global_document_buffer_service().search(
            handle_id,
            &query,
            case_sensitive.unwrap_or(false),
            regex.unwrap_or(false),
            max_matches,
            &|| cancel.is_cancelled(),
        );
        crate::codeintel::finish_cancellable_query(cancel_token.as_deref());
        result
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_close_document(handle_id: u64) -> Result<bool, IpcError> {
    off_thread(move || {
        Ok(
            crate::engine::document_buffer::global_document_buffer_service()
                .close_document(handle_id),
        )
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_resolve_path_target(
    path: String,
    base_dir: Option<String>,
) -> Result<crate::engine::folder_browse::ResolvedPathTarget, IpcError> {
    off_thread(move || {
        crate::engine::folder_browse::resolve_path_target(&path, base_dir.as_deref())
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_list_folder_files(
    folder_path: String,
) -> Result<crate::engine::folder_browse::FolderFileListing, IpcError> {
    off_thread(move || crate::engine::folder_browse::list_folder_files(&folder_path)).await
}

#[tauri::command(async)]
pub async fn cmd_get_folder_file_blob(
    folder_path: String,
    file_path: String,
    with_digest: Option<bool>,
) -> Result<FileBlob, IpcError> {
    off_thread(move || {
        crate::engine::folder_browse::get_folder_file_blob(
            &folder_path,
            &file_path,
            with_digest.unwrap_or(false),
        )
    })
    .await
}

/// Lists repository tags newest-first with optional offset/limit pagination.
///
/// Omitting `limit` keeps the default cap (`TAG_LIST_CAP`) so initial hydration
/// stays bounded. Passing `limit: Some(0)` requests all remaining tags from
/// `offset` onward.
#[tauri::command(async)]
pub async fn cmd_list_tags(
    repo_path: String,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<crate::engine::git_reader::TagList, IpcError> {
    let effective_limit = match limit {
        None => Some(crate::engine::git_reader::TAG_LIST_CAP),
        Some(0) => None,
        Some(n) => Some(n),
    };
    off_thread(move || GitReader::list_tags_page(&repo_path, offset.unwrap_or(0), effective_limit))
        .await
}

#[tauri::command(async)]
pub async fn cmd_get_reflog(
    repo_path: String,
    max_entries: Option<usize>,
) -> Result<Vec<ReflogEntry>, IpcError> {
    off_thread(move || GitReader::get_reflog(&repo_path, max_entries.unwrap_or(200))).await
}

#[tauri::command(async)]
pub async fn cmd_get_reflog_page(
    repo_path: String,
    limit: Option<usize>,
    offset: Option<usize>,
) -> Result<ReflogPage, IpcError> {
    off_thread(move || {
        GitReader::get_reflog_page(
            &repo_path,
            limit.unwrap_or(200).clamp(1, 1_000),
            offset.unwrap_or(0),
        )
    })
    .await
}

/// Repository-wide content search (using `dcgrep` when installed for the
/// working tree, falling back to `git grep`) over the working tree or one
/// revision. Bounded, with the reason named when the answer is partial.
/// `cancel_token` joins the shared query registry, so `cmd_codeintel_cancel`
/// stops a running search the same way it stops a code-graph query.
#[tauri::command(async)]
pub async fn cmd_search_content(
    repo_path: String,
    pattern: String,
    options: Option<crate::engine::content_search::ContentSearchOptions>,
    cancel_token: Option<String>,
) -> Result<crate::engine::content_search::ContentSearchReport, IpcError> {
    off_thread(move || {
        let cancel = crate::codeintel::begin_cancellable_query(cancel_token.as_deref());
        let result = crate::engine::content_search::search(
            &repo_path,
            &pattern,
            &options.unwrap_or_default(),
            &|| cancel.is_cancelled(),
        );
        crate::codeintel::finish_cancellable_query(cancel_token.as_deref());
        result
    })
    .await
}

/// Staged repository-wide find-and-replace over working-tree files.
///
/// Supports dry-run previews (`options.dry_run = true`), per-file/per-line
/// target filtering, UTF-8 / mixed-EOL safety checks, policy gating, and
/// atomic writes via [`sandbox_save_edited_text`].
#[tauri::command(async)]
pub async fn cmd_replace_content(
    repo_path: String,
    pattern: String,
    replacement: String,
    options: Option<crate::engine::content_search::ContentReplaceOptions>,
    targets: Vec<crate::engine::content_search::ContentReplaceFileSpec>,
) -> Result<crate::engine::content_search::ContentReplaceReport, IpcError> {
    off_thread(move || {
        let opts = options.unwrap_or_default();
        crate::engine::content_search::replace_content(
            &repo_path,
            &pattern,
            &replacement,
            &opts,
            &targets,
            |file_path| guard_file(&repo_path, file_path, "modify").map(|_| ()),
        )
    })
    .await
}

/// What resetting HEAD's branch to `target` would take off it. Read-only and
/// ungated; the reset itself goes through the guarded [`cmd_reset`].
#[tauri::command(async)]
pub async fn cmd_reset_preview(
    repo_path: String,
    target: String,
) -> Result<ResetPreview, IpcError> {
    off_thread(move || GitReader::reset_preview(&repo_path, &target)).await
}

#[tauri::command(async)]
pub async fn cmd_get_language_stats(repo_path: String) -> Result<LanguageStatsReport, IpcError> {
    off_thread(move || GitReader::get_repo_language_stats(&repo_path)).await
}

/// Fresh HEAD identity for menu copy actions, including detached HEAD.
#[tauri::command(async)]
pub async fn cmd_get_head_id(repo_path: String) -> Result<String, IpcError> {
    off_thread(move || GitReader::head_id(&repo_path)).await
}
