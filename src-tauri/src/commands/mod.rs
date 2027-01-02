// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::analyzer::{
    CommitFilter, CoverageReport, CoverageScanner, DepsHealthReport, DepsScanner, FileCoverage,
    LanguageDetector, LanguageInfo,
};
use crate::diff::conflict_session::{
    self, ConflictSaveOutcome, ConflictSaveRequest, ConflictSnapshot,
};
use crate::diff::{ConflictDocument, ConflictResolver, FilePatch, PatchBuilder};
use crate::engine::file_save::{refuse_unseen_change, save_file};
use crate::engine::git_cli::{
    git_text, sandbox_create, validate_repo, FileWriteError, ResolvedRepo, SavedFile,
};
use crate::engine::git_reader::{
    BlameLine, BlameOptions, CommitBody, CommitDetails, CommitFileChange, CommitNote, CompareFiles,
    ConfigEntry, DiffPayload, DoraReport, FileBlob, KnowledgeReport, LanguageStatsReport,
    PulseReport, ReflogEntry, ResetPreview,
};
pub use crate::engine::git_reader::{IndexFlagKind, IndexFlaggedFile};
pub use crate::engine::git_writer::IndexFlagAction;
use crate::engine::git_writer::{
    list_rebase_commits, reworded_message, validate_oid_or_revision, validate_ref_name,
    AutoFetchOutcome, CloneDestinationPreview, CloneOptions, CloneProgress, FetchOptions,
    GitIdentity, IdentityScope, IndexAction, MergeMode, PullOptions, PushOptions, RebaseOutcome,
    RebaseRangeCommit, RebaseStep, StashSaveOptions,
};
use crate::engine::process::read_cancel::ReadScope;
use crate::engine::{
    BranchInfo, BranchStatsReport, FileStatus, GitReader, GitWriter, OperationAction, RemoteChange,
    RemoteList, RepoOperation, ResetMode, StashAction, SubmoduleChange, SubmoduleList,
    WorktreeInfo,
};
use crate::github::avatars::{load_author_avatars, AuthorAvatarQuery, AuthorAvatarReport};
use crate::github::{
    checkout_pull_request, create_issue, issue_create_argv, load_code_scanning_alerts,
    load_dependabot_alerts, load_github_context, load_workflow_runs_report, pr_checkout_argv,
    validate_issue_payload, CodeScanningReport, DependabotReport, GitHubContext, IssueBody,
};
use crate::graph::{
    CoarsenMode, CoarsenOptions, RawCommitNode, RefDecoration, RefScope, DEFAULT_COARSEN_THRESHOLD,
};
use crate::ipc_error::CommandError;
use crate::ipc_error::IpcError;
use crate::watcher::{start_watch, unwatch, WatcherState};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use tauri::{AppHandle, State};

mod analysis;
mod app;
mod assets;
pub(crate) mod assist;
mod audit;
mod best_of_n;
pub mod boot;
mod campaigns;
mod commit_graph;
mod conflict;
mod enterprise;
mod explorer;
mod export;
mod file_history;
mod forge;
mod guards;
mod history;
mod inspect;
mod intel;
mod isolation;
mod keybindings;
mod knowledge;
mod ledger_adopt;
mod lfs;
mod mods;
mod payload;
mod policy;
mod refs;
mod remote;
mod repo;
mod restack;
mod runners;
mod settings_folder;
mod sparse_checkout;
mod staging;
mod terminals;
mod updater;
mod work_snapshot;
mod workbench;
mod worktrees;

pub use analysis::*;
pub use app::*;
pub use assets::*;
pub use assist::*;
pub use audit::*;
pub use best_of_n::*;
pub use boot::*;
pub use campaigns::*;
pub use commit_graph::*;
pub use conflict::*;
pub use enterprise::*;
pub use explorer::*;
pub use export::*;
pub use file_history::*;
pub use forge::*;
pub use guards::*;
pub use history::*;
pub use inspect::*;
pub use intel::*;
pub use isolation::*;
pub use keybindings::*;
pub use knowledge::*;
pub use ledger_adopt::*;
pub use lfs::*;
pub use mods::*;
pub use policy::*;
pub use refs::*;
pub use remote::*;
pub use repo::*;
pub use restack::*;
pub use runners::*;
pub use settings_folder::*;
pub use sparse_checkout::*;
pub use staging::*;
pub use terminals::*;
pub use updater::*;
pub use work_snapshot::*;
pub use workbench::*;
pub use worktrees::*;

/// Runs a blocking body on Tauri's blocking thread pool instead of an async
/// worker thread. Every git/gh/npm subprocess call, repository scan and
/// sidecar round trip below goes through this seam.
///
/// The error leaves as an [`IpcError`]. Its kind is the one a producer wrote
/// for exactly this text (`crate::ipc_error::run_command`); the text is never
/// searched, so a wrapped, relayed or quoted message is `unclassified`, and a
/// deferral never leaves a user action as a retryable kind.
pub(crate) async fn off_thread<F, T>(body: F) -> Result<T, IpcError>
where
    F: FnOnce() -> Result<T, crate::ipc_error::CommandError> + Send + 'static,
    T: Send + 'static,
{
    // The command this body belongs to, for the deferral retry's allowlist,
    // read from the closure's type: it names the `cmd_*` function it is
    // written in.
    let label = std::any::type_name::<F>();
    run_off_thread(label, crate::ipc_error::command_name(label), body).await
}

/// [`off_thread`] for a body written outside its `cmd_*` function, in a helper
/// the command and its tests share. The closure's type names the helper, not
/// the command, so the command is named here; without it a wrapped deferral of
/// a replay-safe read is not retried and the timing label loses the command.
/// Held by `every_off_thread_body_is_written_inside_its_command`.
async fn off_thread_for<F, T>(command: &'static str, body: F) -> Result<T, IpcError>
where
    F: FnOnce() -> Result<T, crate::ipc_error::CommandError> + Send + 'static,
    T: Send + 'static,
{
    run_off_thread(command, Some(command), body).await
}

async fn run_off_thread<F, T>(
    label: &'static str,
    command: Option<&'static str>,
    body: F,
) -> Result<T, IpcError>
where
    F: FnOnce() -> Result<T, crate::ipc_error::CommandError> + Send + 'static,
    T: Send + 'static,
{
    let mut timing = crate::logging::performance::CommandTiming::queue(label);
    // A test's governor injection is thread-local; carry it to the pool thread
    // so a test can drive the real command under pressure.
    #[cfg(test)]
    let injected = crate::sysload::injected_governor_input();
    // A test that holds the sidecar serial blocks on this command, so the pool
    // thread acts for it instead of waiting on a lock its own caller holds.
    #[cfg(test)]
    let serial_held = crate::harness::sidecar::test_serial_held_here();
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(test)]
        let _carried = injected.map(crate::sysload::inject_governor);
        #[cfg(test)]
        let _lent = crate::harness::sidecar::lend_test_serial(serial_held);
        timing.start();
        // Every command starts as a deferrable read. `guard` promotes the
        // rest of a mutation's body to a user action, and this scope is what
        // ends that promotion before the pool thread runs anything else — and
        // keeps a mutation's deferral from reading as safe to retry.
        let result = crate::ipc_error::run_command_as(command, body);
        timing.finish(&result);
        result
    })
    .await
    .map_err(|e| IpcError::from(format!("background task failed: {e}")))?
}

/// How many blocking-pool threads a class of command may hold at once, or
/// `None` for no limit of its own.
///
/// An exhaustive match so that a new [`Admission`] class has to say. Background
/// work is the live index and docs refreshes a watcher event starts for every
/// open repository; they are admitted by `git_cli` one child process at a time,
/// but until then each held a pool thread asleep, and a burst of them could
/// leave none for the commands a person is waiting on.
fn pool_limit(class: crate::engine::process::Admission) -> Option<usize> {
    use crate::engine::process::Admission;
    match class {
        Admission::Interactive | Admission::Reactive => None,
        Admission::Background => Some(2),
    }
}

/// [`off_thread`] for work whose child processes are `Admission::Background`:
/// waits for a permit first (see [`pool_limit`]) without holding a pool thread
/// while it waits.
async fn off_thread_background<F, T>(body: F) -> Result<T, IpcError>
where
    F: FnOnce() -> Result<T, CommandError> + Send + 'static,
    T: Send + 'static,
{
    use crate::engine::process::Admission;
    static PERMITS: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    let permits = PERMITS.get_or_init(|| {
        tokio::sync::Semaphore::new(
            pool_limit(Admission::Background).expect("background work is limited"),
        )
    });
    // The semaphore is never closed, so acquiring cannot fail.
    let _permit = permits
        .acquire()
        .await
        .map_err(|_| "background work is shutting down".to_string())?;
    off_thread(move || crate::engine::process::with_background_processes(body)).await
}

#[cfg(all(test, unix))]
mod app_route_tests;
#[cfg(test)]
mod assemble_tests;
#[cfg(test)]
mod graph_token_tests;
#[cfg(all(test, unix))]
mod parity_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod adv_l5_tests;
