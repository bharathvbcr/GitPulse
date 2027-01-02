// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Read-only repository inspection: status, diffs, file content, blame, history search, language stats.

use super::*;
use crate::engine::commit_signature::{
    verify_commit_signature, verify_tag_signature, CommitSignatureCheck,
};
use crate::ipc_error::CommandError;
use crate::workspace::discovery::{self, LocalRepositoryScan};

/// The dialog is synchronous: it holds its thread until the person answers.
/// It always ran off the GUI thread on an async runtime worker, where it also
/// held that worker for as long as the dialog was open. It now runs on the
/// blocking pool instead — still off the GUI thread, exactly as before, but no
/// longer starving the runtime that every other command's future runs on. Not
/// [`off_thread`]: a dialog waits on a person, not on a resource, so it is no
/// work for the admission budget to shed or defer.
///
/// `any_folder` only words the title for a picker whose folder need not be a
/// repository. It picks between two fixed titles, so the page cannot write one.
#[tauri::command(async)]
pub async fn cmd_pick_folder(any_folder: Option<bool>) -> Result<Option<String>, String> {
    let title = if any_folder.unwrap_or(false) {
        "Open Folder"
    } else {
        "Select Git Repository Directory"
    };
    crate::logging::on_blocking_pool(move || {
        rfd::FileDialog::new()
            .set_title(title)
            .pick_folder()
            .map(|p| p.to_string_lossy().to_string())
    })
    .await
    .map_err(|error| format!("The folder picker stopped unexpectedly: {error}"))
}

/// Finds repositories for the welcome screen. The page names no path: either
/// the person picks a folder in this command's own dialog, or the common code
/// folders in the home folder are read. `Ok(None)` is the dialog closed without
/// a folder. See [`crate::workspace::discovery`] for what the walk reads.
#[tauri::command(async)]
pub async fn cmd_find_local_repositories(
    choose_folder: bool,
) -> Result<Option<LocalRepositoryScan>, IpcError> {
    let folder = if choose_folder {
        match cmd_pick_folder(Some(true)).await? {
            Some(folder) => Some(folder),
            None => return Ok(None),
        }
    } else {
        None
    };
    let scan = off_thread(move || {
        match folder {
            Some(folder) => discovery::scan_folder(std::path::Path::new(&folder)),
            None => discovery::scan_common_folders(),
        }
        .map(Some)
        .map_err(CommandError::plain)
    });
    // The walk checks its own deadline between entries; this answers the page
    // when one read of a stalled network drive never returns.
    tokio::time::timeout(
        discovery::SCAN_TIMEOUT + std::time::Duration::from_secs(5),
        scan,
    )
    .await
    .map_err(|_| IpcError::from("The search took too long. A drive may not be answering."))?
}

/// Long-running commands are `async fn`, but that alone only moves them off
/// the main thread: their bodies would still run as blocking code on the
/// shared async runtime's worker threads, starving every other command. Each
/// heavy body therefore runs through [`off_thread`], Tauri's blocking pool,
/// so an agent hammering status/fetch/graph in parallel keeps the runtime
/// responsive.
#[tauri::command(async)]
pub async fn cmd_list_branches(repo_path: String) -> Result<Vec<BranchInfo>, IpcError> {
    off_thread(move || GitReader::list_branches(&repo_path)).await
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
/// Also stops a Manvi action by the `run_id` it was started with
/// (`cmd_manvi_run_action`); there the caller does read the answer, and asks
/// again while its run has neither registered nor ended.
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
    ignore_whitespace: Option<bool>,
    parent_index: Option<usize>,
    request_id: Option<String>,
) -> Result<DiffPayload, IpcError> {
    let read = ReadScope::open(request_id.as_deref());
    off_thread(move || {
        let _cancellable = read.enter();
        GitReader::get_commit_diff_with_options(
            &repo_path,
            &commit_id,
            ignore_whitespace.unwrap_or(false),
            parent_index,
        )
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_get_commit_file_diff(
    repo_path: String,
    commit_id: String,
    file_path: String,
    ignore_whitespace: Option<bool>,
    parent_index: Option<usize>,
    request_id: Option<String>,
) -> Result<DiffPayload, IpcError> {
    let read = ReadScope::open(request_id.as_deref());
    off_thread(move || {
        let _cancellable = read.enter();
        GitReader::get_commit_file_diff_with_options(
            &repo_path,
            &commit_id,
            &file_path,
            ignore_whitespace.unwrap_or(false),
            parent_index,
        )
    })
    .await
}

/// What `to` changed since its merge base with `from` (`from...to`); with
/// `file_path`, that one file of it.
#[tauri::command(async)]
pub async fn cmd_get_range_diff(
    repo_path: String,
    from: String,
    to: String,
    file_path: Option<String>,
    ignore_whitespace: Option<bool>,
    request_id: Option<String>,
) -> Result<DiffPayload, IpcError> {
    let read = ReadScope::open(request_id.as_deref());
    off_thread(move || {
        let _cancellable = read.enter();
        let ignore_ws = ignore_whitespace.unwrap_or(false);
        match file_path {
            Some(path) => GitReader::get_range_file_diff_with_options(
                &repo_path, &from, &to, &path, ignore_ws,
            ),
            None => GitReader::get_range_diff_with_options(&repo_path, &from, &to, ignore_ws),
        }
    })
    .await
}

/// The files [`cmd_get_range_diff`] changes, with their counts.
#[tauri::command(async)]
pub async fn cmd_get_range_files(
    repo_path: String,
    from: String,
    to: String,
) -> Result<CompareFiles, IpcError> {
    off_thread(move || GitReader::get_range_files(&repo_path, &from, &to)).await
}

/// The direct change between two commits, `from..to` (see
/// [`GitReader::get_compare_diff`]); with `file_path`, that one file of it.
/// When `worktree_path` is provided, diffs `from` against a read-only ephemeral
/// quarantined tree snapshot of that worktree (including uncommitted edits).
#[tauri::command(async)]
pub async fn cmd_get_compare_diff(
    repo_path: String,
    from: String,
    to: String,
    file_path: Option<String>,
    ignore_whitespace: Option<bool>,
    request_id: Option<String>,
    worktree_path: Option<String>,
) -> Result<DiffPayload, IpcError> {
    let read = ReadScope::open(request_id.as_deref());
    let ignore_ws = ignore_whitespace.unwrap_or(false);
    off_thread(move || {
        let _cancellable = read.enter();
        if let Some(wt) = worktree_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return crate::engine::best_of_n::compare_worktree_diff_ephemeral(
                &repo_path,
                &from,
                wt,
                file_path.as_deref(),
                ignore_ws,
            );
        }
        match file_path {
            Some(path) => GitReader::get_compare_file_diff_with_options(
                &repo_path, &from, &to, &path, ignore_ws,
            ),
            None => GitReader::get_compare_diff_with_options(&repo_path, &from, &to, ignore_ws),
        }
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_get_compare_files(
    repo_path: String,
    from: String,
    to: String,
    worktree_path: Option<String>,
) -> Result<CompareFiles, IpcError> {
    off_thread(move || {
        if let Some(wt) = worktree_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return crate::engine::best_of_n::compare_worktree_files_ephemeral(
                &repo_path, &from, wt,
            );
        }
        GitReader::get_compare_files(&repo_path, &from, &to)
    })
    .await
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
    parent_index: Option<usize>,
) -> Result<Vec<CommitFileChange>, IpcError> {
    off_thread(move || GitReader::get_commit_files_for_parent(&repo_path, &commit_id, parent_index))
        .await
}

#[tauri::command(async)]
pub async fn cmd_get_commit_details(
    repo_path: String,
    commit_id: String,
    parent_index: Option<usize>,
) -> Result<CommitDetails, IpcError> {
    off_thread(move || {
        GitReader::get_commit_details_for_parent(&repo_path, &commit_id, parent_index)
    })
    .await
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

/// Verifies the signature of a single tag on demand. Lightweight and unsigned
/// annotated tags return [`SignatureStatus::None`] without spawning a signing
/// program; signed tags run `git verify-tag --raw` under a bounded timeout and
/// cache verdicts by `(repo, tag_oid)`.
#[tauri::command(async)]
pub async fn cmd_verify_tag_signature(
    repo_path: String,
    tag_name: String,
) -> Result<CommitSignatureCheck, IpcError> {
    off_thread(move || verify_tag_signature(&repo_path, &tag_name)).await
}

/// File text at `commit_id`, or without one from the working tree, or from the
/// index when `from_index` is set.
#[tauri::command(async)]
pub async fn cmd_get_file_content(
    repo_path: String,
    file_path: String,
    commit_id: Option<String>,
    from_index: Option<bool>,
) -> Result<String, IpcError> {
    off_thread(move || {
        if commit_id.is_none() && from_index == Some(true) {
            GitReader::get_staged_file_content(&repo_path, &file_path)
        } else {
            GitReader::get_file_content(&repo_path, &file_path, commit_id.as_deref())
        }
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
/// bytes the editor could not decode. The gate and the write are
/// [`save_file`], which the native window saves through too.
///
/// `expected_base` is the `disk_base` of the blob the draft was made from: the
/// save is refused as `changed_on_disk` when the file no longer has those
/// bytes. Leaving it out is an explicit overwrite. The reply's `disk_base` is
/// the base the draft carries from here on.
///
/// `overwrite` is the conflict banner's Overwrite: the buffer replaces a disk
/// file the editor could not round-trip (invalid UTF-8, mixed line endings)
/// byte-exactly instead of being refused. Leaving it out is an ordinary save.
///
/// `outside_text` says that the change is text somebody else wrote, such as a
/// suggestion in a pull request: one that adds a character nobody can see is
/// refused. Leaving it out is a person's own edit, which may hold any text.
#[tauri::command(async)]
pub async fn cmd_write_file_content(
    repo_path: String,
    file_path: String,
    content: String,
    expected_base: Option<String>,
    overwrite: Option<bool>,
    outside_text: Option<bool>,
) -> Result<Guarded<SavedFile>, FileWriteError> {
    super::payload::check_content("file content", &content, super::payload::MAX_CONTENT_BYTES)
        .map_err(|e| FileWriteError::from(e.to_string()))?;
    // The pool carries `String` errors; the typed one rides inside the `Ok`.
    off_thread(move || {
        Ok((|| {
            if outside_text == Some(true) {
                refuse_unseen_change(&repo_path, &file_path, &content, expected_base.as_deref())?;
            }
            let done = save_file(
                &repo_path,
                &file_path,
                &content,
                expected_base.as_deref(),
                overwrite.unwrap_or(false),
            )?;
            Ok(Guarded {
                policy: done.policy,
                output: done.saved,
            })
        })())
    })
    .await
    .map_err(|e| e.message)?
}

/// Creates an empty file that must not exist yet, for Explorer's New File and
/// the `.gitkeep` of New Folder. Unlike [`cmd_write_file_content`] it never
/// replaces anything: an existing file, directory or link at the path is an
/// `already_exists` error and is left as it was.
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
    ignore_whitespace: Option<bool>,
    ignore_revs: Option<bool>,
) -> Result<Vec<BlameLine>, IpcError> {
    let options = BlameOptions {
        ignore_whitespace: ignore_whitespace.unwrap_or(false),
        ignore_revs: ignore_revs.unwrap_or(false),
    };
    off_thread(move || {
        GitReader::get_file_blame_with(&repo_path, &file_path, revision.as_deref(), options)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_list_repo_files(repo_path: String) -> Result<Vec<String>, IpcError> {
    off_thread(move || GitReader::list_repo_files(&repo_path)).await
}

/// Has the palette's file index for `revision` ready, listing the repository
/// if it is not. Answers how many files are indexed.
#[tauri::command(async)]
pub async fn cmd_palette_warm(repo_path: String, revision: String) -> Result<usize, IpcError> {
    off_thread(move || crate::palette::warm(&repo_path, &revision)).await
}

/// One page of the files matching `query`, best first. `revision` names the
/// repository state the caller sees; an answer from an older one is `stale`.
#[tauri::command(async)]
pub async fn cmd_palette_files(
    repo_path: String,
    revision: String,
    query: String,
    context: Option<crate::palette::PaletteContext>,
    offset: usize,
    limit: usize,
) -> Result<crate::palette::PaletteFileReport, IpcError> {
    off_thread(move || {
        crate::palette::search(
            &repo_path,
            &revision,
            &query,
            &context.unwrap_or_default(),
            offset,
            limit,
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
    off_thread(move || {
        crate::engine::folder_browse::list_folder_files(
            &folder_path,
            &crate::desktop::confirm::native,
        )
    })
    .await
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

/// Asks the person, in an OS dialog, to let the editor save files in a browsed
/// folder until Waylode quits. `false` is their no. See
/// [`crate::engine::folder_write`].
#[tauri::command(async)]
pub async fn cmd_allow_folder_edits(folder_path: String) -> Result<bool, IpcError> {
    off_thread(move || {
        crate::engine::folder_write::allow_folder_edits(
            &folder_path,
            &crate::desktop::confirm::native,
        )
    })
    .await
}

/// [`cmd_write_file_content`] for a file of a browsed folder the person allowed
/// edits in. It never stands in for the repository save, nor that for it: a
/// repository, or a file of one, is refused here.
#[tauri::command(async)]
pub async fn cmd_write_folder_file(
    folder_path: String,
    file_path: String,
    content: String,
    expected_base: Option<String>,
    overwrite: Option<bool>,
) -> Result<SavedFile, FileWriteError> {
    super::payload::check_content("file content", &content, super::payload::MAX_CONTENT_BYTES)
        .map_err(|e| FileWriteError::from(e.to_string()))?;
    // The pool carries `String` errors; the typed one rides inside the `Ok`.
    off_thread(move || {
        Ok(crate::engine::folder_write::save_folder_file(
            &folder_path,
            &file_path,
            &content,
            expected_base.as_deref(),
            overwrite.unwrap_or(false),
        ))
    })
    .await
    .map_err(|e| e.message)?
}

#[tauri::command(async)]
pub async fn cmd_list_tags(
    repo_path: String,
) -> Result<crate::engine::git_reader::TagList, IpcError> {
    off_thread(move || GitReader::list_tags(&repo_path)).await
}

#[tauri::command(async)]
pub async fn cmd_get_reflog(
    repo_path: String,
    max_entries: Option<usize>,
    ref_name: Option<String>,
) -> Result<Vec<ReflogEntry>, IpcError> {
    off_thread(move || {
        let target = ref_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("HEAD");
        GitReader::get_reflog_within(&repo_path, target, max_entries.unwrap_or(200), None)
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
