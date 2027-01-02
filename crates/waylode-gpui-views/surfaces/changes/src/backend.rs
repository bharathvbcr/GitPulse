// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the diff viewer asks of the host.

use serde::Serialize;

use crate::model::selection::Selection;
use crate::wire::*;

/// The arguments of `cmd_get_commit_graph` this view uses.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct GraphQuery {
    pub max_commits: usize,
    pub query: Option<String>,
    /// A branch to start from, in place of every branch.
    pub revision: Option<String>,
    pub known_token: Option<String>,
    pub viewport_rows: Option<usize>,
}

/// Hands the list of commands to `$then`, so that the trait and the answers
/// for tests are written once.
macro_rules! with_commands {
    ($then:ident) => {
        $then! {
            fn get_status(repo_path: &str) -> Vec<FileStatus>;
            fn get_head_id(repo_path: &str) -> String;

            fn get_file_diff(repo_path: &str, file_path: &str, is_staged: bool, ignore_whitespace: bool) -> DiffPayload;
            fn get_commit_diff(repo_path: &str, commit_id: &str, ignore_whitespace: bool, parent_index: Option<usize>, request_id: &str) -> DiffPayload;
            fn get_commit_file_diff(repo_path: &str, commit_id: &str, file_path: &str, ignore_whitespace: bool, parent_index: Option<usize>, request_id: &str) -> DiffPayload;
            fn get_range_diff(repo_path: &str, from: &str, to: &str, file_path: Option<&str>, ignore_whitespace: bool, request_id: &str) -> DiffPayload;
            fn get_compare_diff(repo_path: &str, from: &str, to: &str, file_path: Option<&str>, ignore_whitespace: bool, request_id: &str) -> DiffPayload;
            fn stash_show(repo_path: &str, oid: &str, ignore_whitespace: bool, request_id: &str) -> DiffPayload;
            fn stash_file_diff(repo_path: &str, oid: &str, file_path: &str, ignore_whitespace: bool, request_id: &str) -> DiffPayload;
            /// Stops the read that was given this id; `false` when it is over.
            fn cancel_read(request_id: &str) -> bool;

            fn get_commit_details(repo_path: &str, commit_id: &str, parent_index: Option<usize>) -> CommitDetails;
            fn get_commit_files(repo_path: &str, commit_id: &str, parent_index: Option<usize>) -> Vec<CommitFileChange>;
            fn get_range_files(repo_path: &str, from: &str, to: &str) -> CompareFiles;
            fn get_compare_files(repo_path: &str, from: &str, to: &str) -> CompareFiles;
            fn stash_files(repo_path: &str, oid: &str) -> CompareFiles;

            fn get_file_content(repo_path: &str, file_path: &str, commit_id: Option<&str>, from_index: bool) -> String;
            fn get_file_blob(repo_path: &str, file_path: &str, commit_id: Option<&str>) -> FileBlob;
            fn syntax_highlight(language: &str, code: &str) -> Vec<SyntaxHighlightSpan>;

            fn stage_file(repo_path: &str, file_path: &str) -> Guarded<()>;
            fn unstage_file(repo_path: &str, file_path: &str) -> Guarded<()>;
            /// `action` is `stage` or `unstage`. The answer counts the paths.
            fn change_index(repo_path: &str, file_paths: &[String], action: &str) -> Guarded<usize>;
            fn stage_selective_patch(repo_path: &str, file_patch: &FilePatch, index_id: &str) -> ();
            fn unstage_selective_patch(repo_path: &str, file_patch: &FilePatch, index_id: &str) -> ();
            /// Answers the token that brings the lines back.
            fn discard_selective_patch(repo_path: &str, file_patch: &FilePatch, worktree_id: &str) -> Guarded<String>;
            fn undo_selective_discard(repo_path: &str, undo_token: &str) -> Guarded<()>;
            /// For a file whose changes cannot be saved first.
            fn discard_changes(repo_path: &str, file_path: &str) -> Guarded<()>;
            fn preview_discard(repo_path: &str, new_only: bool, file_path: Option<&str>) -> DiscardPlan;
            fn discard_changes_batch(repo_path: &str, files: &[ShownFile]) -> Guarded<Discarded>;
            fn stash_list(repo_path: &str) -> StashList;
            /// `action` is `apply`, `pop` or `drop`.
            fn stash_action(repo_path: &str, action: &str, index: usize, expected_oid: &str) -> Guarded<String>;

            fn get_commit_graph(repo_path: &str, query: &GraphQuery) -> CommitGraphPayload;
            fn get_commit_bodies(repo_path: &str, commit_ids: &[String]) -> Vec<CommitBody>;
            fn get_commit_notes(repo_path: &str, commit_ids: &[String]) -> Vec<CommitNote>;
            fn provenance_freshness(repo_path: &str, commit_sha: &str, base_branch: Option<&str>) -> ProvenanceFreshness;

            fn list_turn_checkpoints(repo_path: &str, limit: usize) -> TurnCheckpointList;
            fn diff_turn_checkpoint(repo_path: &str, id: &str, against: Option<&str>) -> TurnCheckpointDiff;
            fn restore_turn_checkpoint(repo_path: &str, worktree_path: Option<&str>, checkpoint_ref: &str, force: bool) -> RestoreAnswer;
            fn turn_checkpoint_settings() -> TurnCheckpointSettingsView;
            fn turn_checkpoint_settings_save(enabled: bool) -> TurnCheckpointSettingsView;

            fn lfs_read_object_preview(repo_path: &str, oid: &str, file_path: Option<&str>, include_blob: bool) -> LfsObjectPreview;

            /// Whether a model can answer, from the app's settings as well.
            fn ai_status(repo_path: &str) -> AiReadiness;
            /// `confirmed_model` names the cloud model the person agreed to
            /// send this diff to. Without it a cloud model is refused.
            fn ai_review(repo_path: &str, target: &ReviewTarget, confirmed_model: Option<&str>) -> AiReview;

            fn codeintel_symbols_for_file(repo_path: &str, file_path: &str, head_sha: &str) -> CodeintelFileSymbols;
            fn codeintel_neighbors(repo_path: &str, targets: &[String]) -> Vec<CodeintelNeighbors>;
            fn codeintel_impact_at_rung(repo_path: &str, target: &str, token_budget: u32, min_rung: Option<&str>, cancel_token: &str) -> CodeintelResponse<CodeintelEdge>;
            fn codeintel_impact_layered_many(repo_path: &str, targets: &[String], token_budget: u32, cancel_token: &str) -> Vec<CodeintelLayeredImpact>;
            fn codeintel_search(repo_path: &str, query: &str, token_budget: u32) -> CodeintelResponse<CodeintelSymbolHit>;
            /// Stops the query that was given this token.
            fn codeintel_cancel(cancel_token: &str) -> bool;

            /// Opens a file in the editor chosen in the settings.
            fn open_in_editor(repo: &str, relative: &str, line: Option<u64>) -> ();
        }
    };
}
pub(crate) use with_commands;

macro_rules! declare {
    ($($(#[$doc:meta])* fn $name:ident($($arg:ident: $type:ty),*) -> $answer:ty;)*) => {
        /// The commands of the host. Each blocks, so a view calls it from a
        /// background thread. An error is worded for the person.
        pub trait ChangesBackend: Send + Sync {
            $(
                #[doc = concat!("`cmd_", stringify!($name), "`.")]
                #[doc = ""]
                $(#[$doc])*
                #[allow(clippy::too_many_arguments)]
                fn $name(&self, $($arg: $type),*) -> Result<$answer, String>;
            )*

            /// `cmd_lfs_pull`, with the `repo-task-progress` events of this
            /// operation given to `progress` as they come.
            fn lfs_pull(
                &self,
                repo_path: &str,
                operation_id: &str,
                progress: &dyn Fn(RepoTaskProgressEvent),
            ) -> Result<Guarded<String>, String>;
        }
    };
}
with_commands!(declare);

/// The thread a change in this checkout was last opened from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginThread {
    pub key: String,
    pub title: String,
}

/// The way review comments go to an agent. The host has it, because terminals
/// and conversations are other views. Without one, no send button is drawn.
pub trait AgentOutlet: Send + Sync {
    /// Gives `text` to the agent at work in this checkout. An error says why
    /// no agent took it.
    fn send_to_terminal(&self, checkout: &str, text: &str) -> Result<(), String>;

    /// Puts `text` in a message box for the person to send: that of `thread`,
    /// else of a new one. The host then calls `ChangesView::message_sent` with
    /// what was really sent.
    fn place_in_message_box(&self, thread: Option<&str>, text: &str) -> Result<(), String>;

    fn origin_thread(&self, checkout: &str) -> Option<OriginThread>;
}

/// Reads the diff a selection names. `Ok(None)` when it names none.
pub fn read_diff(
    backend: &dyn ChangesBackend,
    repo: &str,
    selection: &Selection,
    ignore_whitespace: bool,
    request: &str,
) -> Result<Option<DiffPayload>, String> {
    let blank = ignore_whitespace;
    match selection {
        Selection::Nothing => return Ok(None),
        Selection::File { path, staged } => backend.get_file_diff(repo, path, *staged, blank),
        Selection::Commit { oid, path, parent } => match path {
            Some(path) => backend.get_commit_file_diff(repo, oid, path, blank, *parent, request),
            None => backend.get_commit_diff(repo, oid, blank, *parent, request),
        },
        Selection::Compare { base, target, path } => {
            backend.get_compare_diff(repo, base, target, path.as_deref(), blank, request)
        }
        Selection::Range { from, to, path } => {
            backend.get_range_diff(repo, from, to, path.as_deref(), blank, request)
        }
        Selection::Stash { oid, path, .. } => match path {
            Some(path) => backend.stash_file_diff(repo, oid, path, blank, request),
            None => backend.stash_show(repo, oid, blank, request),
        },
    }
    .map(Some)
}

/// The files of a change, and for a commit what it is called.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeFiles {
    pub files: Vec<CommitFileChange>,
    pub truncated: bool,
    /// How many there are in all; 0 when not known.
    pub total: usize,
    pub note: Option<String>,
    pub parents: Vec<String>,
    pub summary: String,
}

/// Lists the files of a selection that is not the working tree.
pub fn read_files(
    backend: &dyn ChangesBackend,
    repo: &str,
    selection: &Selection,
) -> Result<ChangeFiles, String> {
    let pair = |answer: CompareFiles| ChangeFiles {
        files: answer.files,
        truncated: answer.truncated,
        note: answer.truncation_reason,
        ..ChangeFiles::default()
    };
    match selection {
        Selection::Nothing | Selection::File { .. } => Ok(ChangeFiles::default()),
        Selection::Commit { oid, parent, .. } => {
            let details = backend.get_commit_details(repo, oid, *parent)?;
            Ok(ChangeFiles {
                truncated: details.files_list_truncated,
                total: details.files_total_count.unwrap_or(0),
                note: details.numstat_truncation_reason,
                files: details.changed_files,
                parents: details.parent_ids,
                summary: details.summary,
            })
        }
        Selection::Compare { base, target, .. } => {
            backend.get_compare_files(repo, base, target).map(pair)
        }
        Selection::Range { from, to, .. } => backend.get_range_files(repo, from, to).map(pair),
        Selection::Stash { oid, .. } => backend.stash_files(repo, oid).map(pair),
    }
}
