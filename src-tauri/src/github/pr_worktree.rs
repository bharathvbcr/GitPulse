// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Open a pull request in a new linked worktree.
//!
//! `gh pr checkout --worktree` creates the worktree itself, so it would skip
//! the post-create hooks and the copy-on-write cache copy every other added
//! worktree gets. This fetches `refs/pull/N/head` (advertised for same-repo
//! and fork pull requests) onto a staging ref, then adds the worktree through
//! [`crate::engine::worktree::make_worktree`]. The local branch is
//! `pr/N`, never the head ref name: a fork whose head is `main` must not
//! become this repository's `main`.
//!
//! Everything that decides "what is already here" and then creates it runs
//! under a lock for that pull request, and a call removes only what it made
//! itself: its own staging ref (named per call), a branch it created, a
//! worktree whose add returned. Two opens of one pull request therefore
//! cannot tear each other down.

use super::{
    bounded_error, gh_repo_flags, gh_unavailable_reason, probe_gh_cli, remote_choice, GitHubRepoRef,
};
use crate::engine::git_cli::{git_text, git_text_network, validate_repo};
use crate::engine::git_writer::validate_ref_name;
use crate::engine::process::run_command_in;
use crate::engine::worktree::{
    add_worktree_argv_configured, make_worktree, read_worktree_entries,
    resolve_worktree_path_for_branch, worktree_list_porcelain_argv, DevmapMode, ParsedWorktree,
    TargetDir, WorktreeCreated,
};
use crate::engine::worktree_hooks::HookCaller;
use crate::engine::worktree_undo::{undo_new_worktree, MadeWorktree};
use crate::harness::{GateArgv, HostCommand};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Why opening a pull request worktree stopped before anything was left behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrWorktreeRefusalCode {
    GhMissing,
    InvalidNumber,
    FetchFailed,
    TargetExists,
    BranchCheckedOut,
    WorktreeMissing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrWorktreeRefusal {
    pub code: PrWorktreeRefusalCode,
    pub message: String,
}

/// A typed refusal, or a failure that already carries its own command error
/// (repository trust, an invalid ref). Refusals stay typed until the command
/// edge, which sends only the message.
#[derive(Debug)]
pub enum PrWorktreeError {
    Refused(PrWorktreeRefusal),
    Command(CommandError),
}

impl From<PrWorktreeError> for CommandError {
    fn from(error: PrWorktreeError) -> Self {
        match error {
            PrWorktreeError::Command(error) => error,
            PrWorktreeError::Refused(refusal) => CommandError::plain(refusal.message),
        }
    }
}

/// A pull request checked out in its own worktree.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrWorktreeOpened {
    pub path: String,
    pub branch: String,
    pub reused: bool,
    pub head_oid: String,
    pub cross_repository: bool,
    pub head_ref: String,
    pub head_owner: String,
    /// Present when this call created the worktree. Absent when an existing
    /// worktree for `pr/N` was reused; hooks and cache copies do not re-run.
    pub created: Option<WorktreeCreated>,
    /// Why the branch was not brought up to the pull request head. `None`
    /// means it was updated or was already there. The worktree is still
    /// opened: this is what the person is told so a stale `pr/N` is never
    /// mistaken for the pull request's current head.
    pub update_error: Option<String>,
}

/// `gh pr view` fields this opener reads. The list is the wire contract.
#[derive(Debug, Deserialize)]
struct GhPrWorktreeView {
    number: u64,
    #[serde(rename = "isCrossRepository")]
    is_cross_repository: bool,
    #[serde(rename = "headRefName")]
    head_ref_name: String,
    #[serde(rename = "headRepositoryOwner")]
    head_repository_owner: Option<GhPrHeadOwner>,
}

#[derive(Debug, Deserialize)]
struct GhPrHeadOwner {
    login: String,
}

/// The exact argv of the `gh pr view` this opener runs, program name included.
pub fn pr_worktree_view_argv(remote: &GitHubRepoRef, number: u64) -> Vec<String> {
    let mut args = vec![
        "gh".to_string(),
        "pr".to_string(),
        "view".to_string(),
        number.to_string(),
        "--json".to_string(),
        "number,isCrossRepository,headRefName,headRepositoryOwner".to_string(),
    ];
    args.extend(gh_repo_flags(remote));
    args
}

/// Judges one command line. A refusal is a [`String`] so the command gate's
/// error passes through unchanged; the caller records the verdict.
type Gate<'a> = &'a dyn Fn(&str, &GateArgv<'_>) -> Result<(), String>;

enum StepError {
    Gate(String),
    Git(CommandError),
}

/// What this call has made so far, and so may remove if it must stop.
struct Attempt {
    repo: PathBuf,
    repo_key: String,
    target: String,
    branch: String,
    /// This call's own staging ref. Never shared with another call.
    staging: String,
    /// The worktree, once git made it, and what was put in it. A directory
    /// that was merely at the target is not this call's.
    made: Option<MadeWorktree>,
    /// This call asked git to create the branch.
    created_branch: bool,
    fetched_staging: bool,
}

/// `update-ref` old value meaning "the ref must not exist".
const ABSENT_OID: &str = "0000000000000000000000000000000000000000";

/// What is already on disk for one pull request.
enum Plan {
    Create,
    Reuse(String),
}

/// A staging ref no other call shares: the pull request number, this process
/// and a counter. Deleting it can only ever delete this call's fetch.
fn staging_ref(number: u64) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "refs/gitpulse/pr-heads/{number}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// A remote name is passed to `git fetch` after `--`, so only the one shape
/// that survives that, an empty name, or one `git remote` would never have
/// printed as a name, is refused here. A name starting with `-` is refused
/// too: older tooling around the gate reads it as an option.
fn fetchable_remote_name(name: &str) -> Result<(), PrWorktreeError> {
    if name.is_empty() || name.starts_with('-') {
        return Err(refused(
            PrWorktreeRefusalCode::FetchFailed,
            format!("The remote name {name:?} cannot be fetched from safely"),
        ));
    }
    Ok(())
}

/// Opens pull request `number` in a new worktree of `repo_path`.
///
/// `gate` judges every git and gh command this runs, in order, before it
/// starts. The exceptions are the `gh --version` probe, matching every other
/// GitHub command (a missing CLI is not a command to judge), and the reads the
/// engine makes around the add and its undo.
pub fn open_pull_request_worktree(
    repo_path: &str,
    number: u64,
    cow_caches: bool,
    run_hooks: bool,
    gate: Gate<'_>,
) -> Result<PrWorktreeOpened, PrWorktreeError> {
    if number == 0 {
        return Err(refused(
            PrWorktreeRefusalCode::InvalidNumber,
            "Invalid pull request number",
        ));
    }
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return Err(refused(PrWorktreeRefusalCode::GhMissing, reason));
    }

    let repo = validate_repo(repo_path).map_err(PrWorktreeError::Command)?;
    let repo_key = utf8_path(&repo, "repository path")?;
    let remote_text = judged_git(
        &repo,
        &repo_key,
        &GateArgv::plain_args(&["remote", "-v"]),
        gate,
    )
    .map_err(step_error)?;
    let choice = if remote_choice::has_a_choice(&remote_text) {
        let recorded = judged(
            &repo,
            &repo_key,
            &GateArgv::plain_args(&remote_choice::CHOICE_ARGS),
            gate,
            remote_choice::read_choice,
        )
        .map_err(step_error)?;
        remote_choice::RemoteChoice::parse(&recorded)
    } else {
        remote_choice::RemoteChoice::default()
    };
    let named = remote_choice::pick(&remote_text, &choice).ok_or_else(|| {
        refused(
            PrWorktreeRefusalCode::FetchFailed,
            "No GitHub remote configured",
        )
    })?;
    fetchable_remote_name(&named.name)?;

    let branch = format!("pr/{number}");
    validate_ref_name(&branch).map_err(PrWorktreeError::Command)?;
    let target_buf = resolve_worktree_path_for_branch(&repo_key, &branch, None)
        .map_err(PrWorktreeError::Command)?;
    let target = utf8_path(&target_buf, "worktree path")?;

    // One open of one pull request at a time. The engine's own
    // `add_worktree` takes the repository mutation lock, which is not
    // reentrant, so this call cannot hold that one across the add; this lock
    // is per pull request and per repository, so a second open of the same
    // pull request waits here and then finds the first one's worktree, and
    // opens of other pull requests (or other work on the repository) never
    // wait on it.
    let main_checkout = list_entries(&repo, &repo_key, gate)?
        .first()
        .map(|entry| PathBuf::from(&entry.path))
        .unwrap_or_else(|| repo.clone());
    let open_lock = pull_request_open_lock(&main_checkout, number);
    let _open_guard = open_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    // Decided under the lock, from a listing taken under the lock, so a
    // refusal or a reuse costs no `gh` call and no fetch, and what is found
    // is what exists when this call acts.
    let entries = list_entries(&repo, &repo_key, gate)?;
    if let Plan::Reuse(path) = plan(&entries, &repo, &branch, &target_buf)? {
        return reuse_worktree(
            &repo,
            &repo_key,
            &named.name,
            &named.github,
            number,
            &branch,
            path,
            gate,
        );
    }

    let view = view_pull_request(&repo, &repo_key, &named.github, number, gate)?;
    let mut attempt = Attempt {
        repo: repo.clone(),
        repo_key: repo_key.clone(),
        target: target.clone(),
        branch: branch.clone(),
        staging: staging_ref(number),
        made: None,
        created_branch: false,
        fetched_staging: false,
    };
    create_worktree(
        &mut attempt,
        &named.name,
        number,
        &view,
        cow_caches,
        run_hooks,
        gate,
    )
}

/// One lock per (main checkout, pull request number). The registry forgets
/// idle entries once it grows, as the repository mutation registry does.
fn pull_request_open_lock(main_checkout: &Path, number: u64) -> Arc<Mutex<()>> {
    type OpenLocks = Mutex<HashMap<(PathBuf, u64), Arc<Mutex<()>>>>;
    static REGISTRY: OnceLock<OpenLocks> = OnceLock::new();
    let registry = REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (
        main_checkout
            .canonicalize()
            .unwrap_or_else(|_| main_checkout.to_path_buf()),
        number,
    );
    let mut map = registry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if map.len() >= 64 {
        map.retain(|_, lock| Arc::strong_count(lock) > 1);
    }
    map.entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// Adds the worktree for a pull request that has none. The caller holds the
/// pull request's open lock. Every exit after the staging fetch deletes this
/// call's staging ref, and rolls back only what [`Attempt`] says this call
/// made.
fn create_worktree(
    attempt: &mut Attempt,
    remote_name: &str,
    number: u64,
    view: &GhPrWorktreeView,
    cow_caches: bool,
    run_hooks: bool,
    gate: Gate<'_>,
) -> Result<PrWorktreeOpened, PrWorktreeError> {
    let repo = attempt.repo.clone();
    let repo_key = attempt.repo_key.clone();
    let target = attempt.target.clone();
    let branch = attempt.branch.clone();
    let branch_ref = format!("refs/heads/{branch}");

    let mut existed = ref_exists(&repo, &repo_key, &branch_ref, gate)?;
    if !existed {
        // `fetch_staging` rolls this call back itself when it fails.
        fetch_staging(attempt, remote_name, number, gate)?;
        // Create the branch only if it is still absent. A branch somebody
        // else made in the meantime (GitHub's own `git fetch origin
        // pull/N/head:pr/N` recipe makes one at this very commit) is theirs:
        // it is attached, not created, and never deleted by this call.
        match claim_branch(attempt, gate) {
            Ok(true) => attempt.created_branch = true,
            Ok(false) => existed = true,
            Err(error) => return Err(rollback(attempt, error, gate)),
        }
    }

    // The branch exists now, created by this call or found. The add attaches
    // it without \`-b\`, and the fast-forward (for a branch found) runs only in
    // the new worktree, so a refused add cannot move it.
    let new_branch: Option<&str> = None;
    let start = Some(branch.as_str());
    let argv = add_worktree_argv_configured(&target, new_branch, start, false, false);
    if let Err(error) = judge(&repo_key, &argv, gate) {
        return Err(rollback(attempt, error, gate));
    }
    let selection = crate::engine::cow_clone::CacheSelection::for_new_worktree();
    let created = match make_worktree(
        &repo_key,
        &target,
        new_branch,
        start,
        false,
        cow_caches.then_some(&selection),
        run_hooks.then_some(HookCaller::Person),
        // A PR worktree is a review checkout: no DevMap seeding, as before the
        // engine took a mode.
        DevmapMode::None,
        TargetDir::New,
        &mut attempt.made,
    ) {
        Ok(created) => created,
        Err(error) => {
            // A failed add takes its own directory away, so one still here was
            // here first.
            let error = if attempt.made.is_none() && Path::new(&target).symlink_metadata().is_ok() {
                refused(PrWorktreeRefusalCode::TargetExists, error.into_message())
            } else {
                PrWorktreeError::Command(error)
            };
            return Err(rollback(attempt, error, gate));
        }
    };

    let mut update_error = None;
    if existed {
        match update_in_worktree(Path::new(&target), &repo_key, remote_name, number, gate) {
            Ok(outcome) => update_error = outcome,
            Err(error) => return Err(rollback(attempt, error, gate)),
        }
    }
    // The worktree is the result, including a hook that failed after the add.
    // A refused cleanup must not spawn git and must not fail the open.
    let _ = rollback_staging(attempt, gate);
    let head_oid = head_oid(&repo, &repo_key, &branch_ref, gate)?;
    let mut opened = opened_from(target, branch, false, head_oid, view, Some(created));
    opened.update_error = update_error;
    Ok(opened)
}

/// Creates `refs/heads/pr/N` at this call's staging commit, only if the branch
/// is absent (`update-ref` with an all-zero old value). `Ok(true)` means this
/// call created it; `Ok(false)` means it already existed.
fn claim_branch(attempt: &Attempt, gate: Gate<'_>) -> Result<bool, PrWorktreeError> {
    let oid =
        ref_object(&attempt.repo, &attempt.repo_key, &attempt.staging, gate)?.ok_or_else(|| {
            refused(
                PrWorktreeRefusalCode::FetchFailed,
                "The fetched pull request head is missing",
            )
        })?;
    let branch_ref = format!("refs/heads/{}", attempt.branch);
    match judged_git(
        &attempt.repo,
        &attempt.repo_key,
        &HostCommand::git(["update-ref"])
            .reference(&branch_ref)
            .oid(&oid)
            .oid(ABSENT_OID)
            .args(),
        gate,
    ) {
        Ok(_) => Ok(true),
        Err(StepError::Gate(message)) => {
            Err(PrWorktreeError::Command(CommandError::plain(message)))
        }
        Err(StepError::Git(error)) => {
            if ref_exists(&attempt.repo, &attempt.repo_key, &branch_ref, gate)? {
                Ok(false)
            } else {
                Err(PrWorktreeError::Command(error))
            }
        }
    }
}

/// Decides, from one listing, whether the pull request already has a
/// worktree, may be created, or must be refused.
fn plan(
    entries: &[ParsedWorktree],
    repo: &Path,
    branch: &str,
    target: &Path,
) -> Result<Plan, PrWorktreeError> {
    // `git worktree list` prints the main checkout first. A pull request
    // branch checked out there, or in the checkout this call was handed, is
    // somebody's own work and is never updated by this feature.
    let main = entries.first().map(|entry| Path::new(&entry.path));
    if let Some(holder) = entries
        .iter()
        .find(|entry| entry.branch.as_deref() == Some(branch))
    {
        let holder_path = Path::new(&holder.path);
        if same_path(holder_path, repo) {
            return Err(refused(
                PrWorktreeRefusalCode::BranchCheckedOut,
                format!("Branch {branch} is already checked out in this worktree"),
            ));
        }
        if main.is_some_and(|main| same_path(holder_path, main)) {
            return Err(refused(
                PrWorktreeRefusalCode::BranchCheckedOut,
                format!("Branch {branch} is already checked out in the main checkout"),
            ));
        }
        if holder.is_prunable || holder_path.symlink_metadata().is_err() {
            return Err(refused(
                PrWorktreeRefusalCode::WorktreeMissing,
                format!(
                    "The worktree for {branch} is registered at {} but its directory or its \
                     .git file is missing; if it was moved, run `git worktree repair <its new \
                     path>`, and `git worktree prune` only if it is really gone, then open the \
                     pull request again",
                    holder.path
                ),
            ));
        }
        return Ok(Plan::Reuse(holder.path.clone()));
    }
    // An existing path is the caller's. Refuse before `gh pr view` and before
    // any fetch so a retry finds the directory and the log untouched.
    if target.symlink_metadata().is_ok() {
        return Err(refused(
            PrWorktreeRefusalCode::TargetExists,
            format!("Worktree path already exists: {}", target.display()),
        ));
    }
    Ok(Plan::Create)
}

/// The worktrees of `repo`, read from the one line the gate judged.
fn list_entries(
    repo: &Path,
    repo_key: &str,
    gate: Gate<'_>,
) -> Result<Vec<ParsedWorktree>, PrWorktreeError> {
    judge(repo_key, &worktree_list_porcelain_argv(), gate)?;
    read_worktree_entries(repo).map_err(PrWorktreeError::Command)
}

#[allow(clippy::too_many_arguments)]
fn reuse_worktree(
    repo: &Path,
    repo_key: &str,
    remote_name: &str,
    github: &GitHubRepoRef,
    number: u64,
    branch: &str,
    path: String,
    gate: Gate<'_>,
) -> Result<PrWorktreeOpened, PrWorktreeError> {
    let view = view_pull_request(repo, repo_key, github, number, gate)?;
    // Update only this worktree. A gate refusal stops here; this worktree
    // already existed, so it is not removed.
    let update_error = update_in_worktree(Path::new(&path), repo_key, remote_name, number, gate)?;
    let head_oid = head_oid(repo, repo_key, &format!("refs/heads/{branch}"), gate)?;
    let mut opened = opened_from(path, branch.to_string(), true, head_oid, &view, None);
    opened.update_error = update_error;
    Ok(opened)
}

/// Fast-forward the branch checked out in `cwd` to `pull/<number>/head`.
///
/// `Ok(None)` is an update (or nothing to do). `Ok(Some(reason))` is a failed
/// fetch or a branch that cannot fast-forward; the checked-out tip stays where
/// it was and the reason reaches the person. A gate refusal is an `Err`.
///
/// The fetch names only the source, so it writes `FETCH_HEAD` in `cwd` (a
/// linked worktree has its own) and does not move remote-tracking refs.
fn update_in_worktree(
    cwd: &Path,
    repo_key: &str,
    remote_name: &str,
    number: u64,
    gate: Gate<'_>,
) -> Result<Option<String>, PrWorktreeError> {
    if let Err(refused) = crate::engine::git_writer::GitWriter::refuse_autostash_loss(
        cwd,
        crate::engine::git_writer::Autostash::Merge,
        "The branch was not updated",
    ) {
        return Ok(Some(refused.into_message()));
    }
    let pull = format!("pull/{number}/head");
    match judged_git_network(
        cwd,
        repo_key,
        &GateArgv::plain_args(&["fetch", "--no-tags", "--", remote_name, &pull]),
        gate,
    ) {
        Err(StepError::Gate(message)) => {
            Err(PrWorktreeError::Command(CommandError::plain(message)))
        }
        Err(StepError::Git(error)) => Ok(Some(format!(
            "Could not fetch the pull request head, so the branch was not updated: {}",
            bounded_error(error.message().to_string())
        ))),
        Ok(_) => match judged_git(
            cwd,
            repo_key,
            &GateArgv::plain_args(&["merge", "--ff-only", "FETCH_HEAD"]),
            gate,
        ) {
            Err(StepError::Gate(message)) => {
                Err(PrWorktreeError::Command(CommandError::plain(message)))
            }
            Err(StepError::Git(error)) => {
                // Stopped in a hook, the fast-forward has already happened and
                // an autostash has not come back.
                let error = crate::engine::stash::keep_autostash(cwd, error);
                let at = |name| git_text(cwd, &["rev-parse", "--verify", name]).ok();
                let said = match (at("HEAD"), at("FETCH_HEAD")) {
                    (Some(head), Some(fetched)) if head == fetched => {
                        "The local branch was moved to the pull request head, but Git did not finish"
                    }
                    _ => "The local branch cannot fast-forward to the pull request head and was left as it is",
                };
                Ok(Some(format!(
                    "{said}: {}",
                    bounded_error(error.message().to_string())
                )))
            }
            Ok(_) => Ok(None),
        },
    }
}

/// Fetches the pull request head onto this call's own staging ref. The ref is
/// written with `--no-write-fetch-head` so the repository's `FETCH_HEAD`, the
/// record of somebody's last fetch, is left alone (git 2.29; the supported
/// floor is 2.36).
fn fetch_staging(
    attempt: &mut Attempt,
    remote_name: &str,
    number: u64,
    gate: Gate<'_>,
) -> Result<(), PrWorktreeError> {
    let spec = format!("+pull/{number}/head:{}", attempt.staging);
    // Recorded before the fetch: a fetch that fails after creating the ref
    // must still be cleaned up, and deleting an absent ref is a no-op.
    attempt.fetched_staging = true;
    match judged_git_network(
        &attempt.repo,
        &attempt.repo_key,
        &GateArgv::plain_args(&[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--",
            remote_name,
            &spec,
        ]),
        gate,
    ) {
        Ok(_) => Ok(()),
        Err(StepError::Gate(message)) => {
            Err(PrWorktreeError::Command(CommandError::plain(message)))
        }
        Err(StepError::Git(error)) => {
            let failed = refused(
                PrWorktreeRefusalCode::FetchFailed,
                format!(
                    "Could not fetch the pull request: {}",
                    bounded_error(error.message().to_string())
                ),
            );
            Err(rollback(attempt, failed, gate))
        }
    }
}

fn view_pull_request(
    repo: &Path,
    repo_key: &str,
    github: &GitHubRepoRef,
    number: u64,
    gate: Gate<'_>,
) -> Result<GhPrWorktreeView, PrWorktreeError> {
    let argv = pr_worktree_view_argv(github, number);
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    gate(repo_key, &GateArgv::plain_line(&refs))
        .map_err(|message| PrWorktreeError::Command(CommandError::plain(message)))?;
    let args: Vec<&str> = refs.iter().skip(1).copied().collect();
    let stdout =
        run_command_in("gh", &args, Duration::from_secs(60), Some(repo)).map_err(|error| {
            refused(
                PrWorktreeRefusalCode::FetchFailed,
                format!(
                    "Could not read the pull request: {}",
                    bounded_error(error.message().to_string())
                ),
            )
        })?;
    let view: GhPrWorktreeView = serde_json::from_slice(&stdout).map_err(|error| {
        refused(
            PrWorktreeRefusalCode::FetchFailed,
            format!("Could not read the pull request: {error}"),
        )
    })?;
    if view.number != number {
        return Err(refused(
            PrWorktreeRefusalCode::FetchFailed,
            format!(
                "Could not read the pull request: gh reported {}, not {number}",
                view.number
            ),
        ));
    }
    Ok(view)
}

fn opened_from(
    path: String,
    branch: String,
    reused: bool,
    head_oid: String,
    view: &GhPrWorktreeView,
    created: Option<WorktreeCreated>,
) -> PrWorktreeOpened {
    PrWorktreeOpened {
        path,
        branch,
        reused,
        head_oid,
        cross_repository: view.is_cross_repository,
        head_ref: view.head_ref_name.clone(),
        head_owner: view
            .head_repository_owner
            .as_ref()
            .map(|owner| owner.login.clone())
            .unwrap_or_default(),
        created,
        update_error: None,
    }
}

fn head_oid(
    repo: &Path,
    repo_key: &str,
    branch_ref: &str,
    gate: Gate<'_>,
) -> Result<String, PrWorktreeError> {
    let text = judged_git(
        repo,
        repo_key,
        &GateArgv::plain_args(&["rev-parse", branch_ref]),
        gate,
    )
    .map_err(step_error)?;
    let oid = text.trim();
    if oid.is_empty() {
        return Err(PrWorktreeError::Command(CommandError::plain(format!(
            "git rev-parse {branch_ref} returned no commit"
        ))));
    }
    Ok(oid.to_string())
}

fn ref_exists(
    repo: &Path,
    repo_key: &str,
    spec: &str,
    gate: Gate<'_>,
) -> Result<bool, PrWorktreeError> {
    let text = judged_git(
        repo,
        repo_key,
        &GateArgv::plain_args(&["for-each-ref", "--format=%(refname)", spec]),
        gate,
    )
    .map_err(step_error)?;
    Ok(text.lines().any(|line| line.trim() == spec))
}

/// The object name of `spec`, or `None` when that ref is absent. A refused
/// gate is returned; a git failure is treated as absent so cleanup can stop
/// without spawning a deleting command it could not check.
fn ref_object(
    repo: &Path,
    repo_key: &str,
    spec: &str,
    gate: Gate<'_>,
) -> Result<Option<String>, PrWorktreeError> {
    match judged_git(
        repo,
        repo_key,
        &GateArgv::plain_args(&["for-each-ref", "--format=%(objectname)", spec]),
        gate,
    ) {
        Err(StepError::Gate(message)) => {
            Err(PrWorktreeError::Command(CommandError::plain(message)))
        }
        Err(StepError::Git(_)) => Ok(None),
        Ok(text) => Ok(text.lines().find_map(|line| {
            let oid = line.trim();
            if oid.is_empty() {
                None
            } else {
                Some(oid.to_string())
            }
        })),
    }
}

fn judged_git(
    cwd: &Path,
    repo_key: &str,
    args: &GateArgv<'_>,
    gate: Gate<'_>,
) -> Result<String, StepError> {
    judged(cwd, repo_key, args, gate, git_text)
}

/// [`judged_git`] under the network timeout, for the commands that talk to
/// the remote.
fn judged_git_network(
    cwd: &Path,
    repo_key: &str,
    args: &GateArgv<'_>,
    gate: Gate<'_>,
) -> Result<String, StepError> {
    judged(cwd, repo_key, args, gate, git_text_network)
}

fn judged(
    cwd: &Path,
    repo_key: &str,
    args: &GateArgv<'_>,
    gate: Gate<'_>,
    run: fn(&Path, &[&str]) -> Result<String, CommandError>,
) -> Result<String, StepError> {
    gate(repo_key, &args.as_line()).map_err(StepError::Gate)?;
    run(cwd, args).map_err(StepError::Git)
}

fn judge(repo_key: &str, argv: &HostCommand, gate: Gate<'_>) -> Result<(), PrWorktreeError> {
    gate(repo_key, &argv.line())
        .map_err(|message| PrWorktreeError::Command(CommandError::plain(message)))
}

/// Deletes `spec` when it is present. A refused gate returns the refusal and
/// does not spawn the deleting git. A git failure after an allowed gate is
/// ignored: the caller decides whether that refusal fails the open.
fn delete_ref(
    repo: &Path,
    repo_key: &str,
    spec: &str,
    delete_args: &GateArgv<'_>,
    gate: Gate<'_>,
) -> Result<(), String> {
    match judged_git(
        repo,
        repo_key,
        &GateArgv::plain_args(&["for-each-ref", "--format=%(refname)", spec]),
        gate,
    ) {
        Err(StepError::Gate(message)) => return Err(message),
        Err(StepError::Git(_)) => return Ok(()),
        Ok(text) if !text.lines().any(|line| line.trim() == spec) => return Ok(()),
        Ok(_) => {}
    }
    match judged_git(repo, repo_key, delete_args, gate) {
        Err(StepError::Gate(message)) => Err(message),
        Err(StepError::Git(_)) | Ok(_) => Ok(()),
    }
}

/// Deletes this call's staging ref, when it fetched one.
fn rollback_staging(attempt: &Attempt, gate: Gate<'_>) -> Result<(), PrWorktreeError> {
    if !attempt.fetched_staging {
        return Ok(());
    }
    delete_ref(
        &attempt.repo,
        &attempt.repo_key,
        &attempt.staging,
        &HostCommand::git(["update-ref", "-d"])
            .reference(&attempt.staging)
            .args(),
        gate,
    )
    .map_err(|message| PrWorktreeError::Command(CommandError::plain(message)))
}

/// Removes what this call made and nothing else: the worktree git made for it
/// ([`undo_new_worktree`]), the branch it created while that branch still
/// points at its own staging commit and no worktree holds it, and its own
/// staging ref. A worktree somebody has worked in is kept, and the error says
/// so.
fn rollback(attempt: &Attempt, origin: PrWorktreeError, gate: Gate<'_>) -> PrWorktreeError {
    let mut origin = origin;
    if let Some(made) = &attempt.made {
        let judge = &mut |command: &HostCommand| gate(&attempt.repo_key, &command.line());
        let new_branch =
            (attempt.created_branch && attempt.fetched_staging).then_some(attempt.branch.as_str());
        if let Err(why) = undo_new_worktree(
            &attempt.repo_key,
            made,
            new_branch,
            HookCaller::Person,
            judge,
        ) {
            origin = PrWorktreeError::Command(CommandError::plain(format!(
                "{}; the new worktree at {} was kept: {}",
                error_text(&origin),
                attempt.target,
                bounded_error(why.into_message())
            )));
        }
    }
    if attempt.created_branch && attempt.fetched_staging {
        let branch_ref = format!("refs/heads/{}", attempt.branch);
        let branch_tip = match ref_object(&attempt.repo, &attempt.repo_key, &branch_ref, gate) {
            Ok(tip) => tip,
            Err(error) => return cleanup_refused(origin, error_text(&error)),
        };
        if let Some(branch_tip) = branch_tip {
            let staging_tip =
                match ref_object(&attempt.repo, &attempt.repo_key, &attempt.staging, gate) {
                    Ok(tip) => tip,
                    Err(error) => return cleanup_refused(origin, error_text(&error)),
                };
            // A listing that cannot be read counts as held: the branch stays.
            let held = list_entries(&attempt.repo, &attempt.repo_key, gate)
                .map(|entries| {
                    entries
                        .iter()
                        .any(|entry| entry.branch.as_deref() == Some(attempt.branch.as_str()))
                })
                .unwrap_or(true);
            if staging_tip.as_deref() == Some(branch_tip.as_str()) && !held {
                if let Err(message) = delete_ref(
                    &attempt.repo,
                    &attempt.repo_key,
                    &branch_ref,
                    &GateArgv::plain_args(&["branch", "-D", &attempt.branch]),
                    gate,
                ) {
                    return cleanup_refused(origin, message);
                }
            }
        }
    }
    if let Err(error) = rollback_staging(attempt, gate) {
        return cleanup_refused(origin, error_text(&error));
    }
    origin
}

fn refused(code: PrWorktreeRefusalCode, message: impl Into<String>) -> PrWorktreeError {
    PrWorktreeError::Refused(PrWorktreeRefusal {
        code,
        message: message.into(),
    })
}

fn step_error(error: StepError) -> PrWorktreeError {
    match error {
        StepError::Gate(message) => PrWorktreeError::Command(CommandError::plain(message)),
        StepError::Git(error) => PrWorktreeError::Command(error),
    }
}

fn cleanup_refused(origin: PrWorktreeError, gate_message: String) -> PrWorktreeError {
    PrWorktreeError::Command(CommandError::plain(format!(
        "{}; cleanup was refused: {gate_message}",
        error_text(&origin)
    )))
}

fn error_text(error: &PrWorktreeError) -> String {
    match error {
        PrWorktreeError::Refused(refusal) => refusal.message.clone(),
        PrWorktreeError::Command(error) => error.message().to_string(),
    }
}

fn utf8_path(path: &Path, what: &str) -> Result<String, PrWorktreeError> {
    path.to_str().map(str::to_string).ok_or_else(|| {
        PrWorktreeError::Command(CommandError::plain(format!("{what} is not UTF-8")))
    })
}

fn same_path(left: &Path, right: &Path) -> bool {
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An existing pull request worktree may hold the person's own work.
    #[test]
    fn updating_a_worktree_refuses_an_autostash_over_swapped_places() {
        use crate::test_support::{git_in, git_repo};
        let dir = git_repo();
        let root = dir.path();
        std::fs::write(root.join("p"), "base\n").unwrap();
        git_in(root, &["add", "p"]);
        git_in(root, &["commit", "-q", "-m", "base"]);
        git_in(root, &["config", "merge.autostash", "true"]);
        std::fs::remove_file(root.join("p")).unwrap();
        std::fs::create_dir(root.join("p")).unwrap();
        std::fs::write(root.join("p/kept"), "nowhere else\n").unwrap();

        let gate = |_: &str, _: &GateArgv<'_>| -> Result<(), String> {
            panic!("refused before any git command is proposed")
        };
        let reason = update_in_worktree(root, "unused", "origin", 1, &gate)
            .unwrap_or_else(|_| panic!("a refusal is a reason, not an error"))
            .expect("the branch must not be updated");
        assert!(
            reason.starts_with("The branch was not updated. With autostash on, p is now a folder"),
            "{reason}"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("p/kept")).unwrap(),
            "nowhere else\n"
        );
    }
    /// Stopped in `post-merge`, the fast-forward has happened and the
    /// autostash has not come back.
    #[cfg(unix)]
    #[test]
    fn an_update_stopped_in_a_hook_keeps_the_autostash_and_says_that_the_branch_moved() {
        use crate::test_support::{git_in, git_repo, write_git_script};
        let origin = git_repo();
        std::fs::write(origin.path().join("f"), "base\n").unwrap();
        git_in(origin.path(), &["add", "f"]);
        git_in(origin.path(), &["commit", "-q", "-m", "base"]);
        let dir = git_repo();
        let root = dir.path();
        git_in(
            root,
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        git_in(root, &["fetch", "-q", "origin"]);
        git_in(root, &["reset", "-q", "--hard", "FETCH_HEAD"]);
        git_in(root, &["config", "merge.autostash", "true"]);
        std::fs::write(origin.path().join("theirs"), "theirs\n").unwrap();
        git_in(origin.path(), &["add", "theirs"]);
        git_in(origin.path(), &["commit", "-q", "-m", "theirs"]);
        git_in(origin.path(), &["update-ref", "refs/pull/1/head", "HEAD"]);
        std::fs::write(root.join("f"), "not committed\n").unwrap();
        write_git_script(
            &root.join(".git/hooks/post-merge"),
            "#!/bin/sh\nsleep 30\n",
            true,
        );

        let gate = |_: &str, _: &GateArgv<'_>| -> Result<(), String> { Ok(()) };
        let reason = crate::engine::git_cli::hooks::with_hook_timeout(
            std::time::Duration::from_secs(5),
            || update_in_worktree(root, "unused", "origin", 1, &gate),
        )
        .unwrap_or_else(|_| panic!("a stopped update is a reason, not an error"))
        .expect("the update did not finish");

        assert!(
            reason.contains("was moved to the pull request head"),
            "{reason}"
        );
        assert!(reason.contains("on the stash list"), "{reason}");
        git_in(root, &["stash", "pop", "-q"]);
        assert_eq!(
            std::fs::read_to_string(root.join("f")).unwrap(),
            "not committed\n"
        );
    }

    #[cfg(unix)]
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn refusal(error: &PrWorktreeError) -> &PrWorktreeRefusal {
        match error {
            PrWorktreeError::Refused(refusal) => refusal,
            PrWorktreeError::Command(error) => {
                panic!("expected a typed refusal, got {}", error.message())
            }
        }
    }

    #[test]
    fn view_argv_pins_the_host_inside_repo_and_never_passes_hostname() {
        let ghes = GitHubRepoRef {
            host: "acme.ghe.com".into(),
            owner: "o".into(),
            name: "r".into(),
        };
        let argv = pr_worktree_view_argv(&ghes, 7);
        assert_eq!(
            argv,
            [
                "gh",
                "pr",
                "view",
                "7",
                "--json",
                "number,isCrossRepository,headRefName,headRepositoryOwner",
                "--repo",
                "acme.ghe.com/o/r",
            ]
        );
        let dotcom = GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            name: "gitpulse".into(),
        };
        let argv = pr_worktree_view_argv(&dotcom, 8);
        assert!(argv
            .windows(2)
            .any(|pair| pair == ["--repo", "acme/gitpulse"]));
        assert!(!argv.iter().any(|arg| arg == "--hostname"));
    }

    #[test]
    fn a_zero_pull_request_number_is_refused_before_any_command() {
        let calls = AtomicUsize::new(0);
        let gate = |_: &str, _: &GateArgv<'_>| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        };
        let error =
            open_pull_request_worktree("/tmp/gitpulse-pr-worktree-zero", 0, false, false, &gate)
                .expect_err("zero is not a pull request");
        let refusal = refusal(&error);
        assert_eq!(refusal.code, PrWorktreeRefusalCode::InvalidNumber);
        assert_eq!(refusal.message, "Invalid pull request number");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_missing_gh_refuses_before_git_and_leaves_nothing() {
        let serial = crate::harness::sidecar::test_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .invalidating(|| super::super::GH_PROBES.clear());
        let repo = crate::test_support::git_repo();
        let repo_buf = repo.path().canonicalize().expect("canonical repo");
        let repo_s = repo_buf.to_str().expect("utf8").to_string();
        let calls = AtomicUsize::new(0);
        crate::engine::process::with_forced_spawn_failure_of("--version", || {
            super::super::GH_PROBES.clear();
            let gate = |_: &str, _: &GateArgv<'_>| {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            };
            let error = open_pull_request_worktree(&repo_s, 7, false, false, &gate)
                .expect_err("gh must be refused");
            let refusal = refusal(&error);
            assert_eq!(refusal.code, PrWorktreeRefusalCode::GhMissing);
            assert!(
                refusal.message.contains("GitHub CLI"),
                "{}",
                refusal.message
            );
        });
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(
            git_text(
                &repo_buf,
                &["show-ref", "--verify", "--quiet", "refs/heads/pr/7"]
            )
            .is_err(),
            "a missing gh must not create the branch"
        );
    }

    #[cfg(unix)]
    fn real_gate(repo: &str, argv: &GateArgv<'_>) -> Result<(), String> {
        crate::harness::host_route::app_route_for_tests()
            .guard(repo, argv)
            .map(|_| ())
    }

    #[cfg(unix)]
    fn is_worktree_add(argv: &[&str]) -> bool {
        argv.first() == Some(&"git") && argv.get(1) == Some(&"worktree") && argv.contains(&"add")
    }

    #[cfg(unix)]
    fn open_at(
        repo: &str,
        number: u64,
        cow_caches: bool,
        run_hooks: bool,
    ) -> Result<PrWorktreeOpened, PrWorktreeError> {
        open_pull_request_worktree(repo, number, cow_caches, run_hooks, &real_gate)
    }

    #[cfg(unix)]
    fn install_fake_gh(dir: &std::path::Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let log = dir.join("argv.log");
        let script = r#"#!/bin/sh
echo "$*" >> '__LOG__'
case "$1" in
  --version) echo 'gh version 2.102.0'; exit 0 ;;
esac
for a in "$@"; do
  if [ "$a" = "--hostname" ]; then
    echo 'unknown flag: --hostname' >&2
    exit 1
  fi
done
num=""
prev=""
for a in "$@"; do
  if [ "$prev" = "view" ]; then
    num="$a"
  fi
  prev="$a"
done
case "$num" in
  7) printf '%s\n' '{"number":7,"isCrossRepository":false,"headRefName":"feature","headRepositoryOwner":{"login":"acme"}}' ;;
  8) printf '%s\n' '{"number":8,"isCrossRepository":true,"headRefName":"main","headRepositoryOwner":{"login":"contrib"}}' ;;
  9) printf '%s\n' '{"number":9,"isCrossRepository":false,"headRefName":"feature","headRepositoryOwner":{"login":"acme"}}' ;;
  99) printf '%s\n' '{"number":99,"isCrossRepository":false,"headRefName":"missing","headRepositoryOwner":{"login":"acme"}}' ;;
  *) echo 'no such pull request' >&2; exit 1 ;;
esac
"#
        .replace("__LOG__", &log.display().to_string());
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let gh = bin.join("gh");
        std::fs::write(&gh, script).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        log
    }

    /// `git remote -v` prints the `insteadOf` rewrite, so a repo-local rewrite
    /// would hide the GitHub URL the opener trusts. This stands in front of
    /// git and sends only `fetch origin` at the bare repository. It is written
    /// to `dir`, a directory of its own that [`with_pr_repo`] never puts on the
    /// process `PATH`.
    #[cfg(unix)]
    fn install_fake_git(dir: &std::path::Path, bare: &str) {
        use std::os::unix::fs::PermissionsExt;
        assert!(
            !bare.contains('\'') && !bare.contains('\n'),
            "bare path must be shell-safe"
        );
        let script = r#"#!/bin/sh
real=/usr/bin/git
bare='__BARE__'
seen=0
fetch=0
set -- "$@" END
while [ "$1" != "END" ]; do
  a=$1
  shift
  if [ "$seen" -eq 0 ]; then
    case "$a" in
      -c|-C)
        b=$1
        shift
        set -- "$@" "$a" "$b"
        ;;
      --)
        seen=1
        set -- "$@" "$a"
        ;;
      -*)
        set -- "$@" "$a"
        ;;
      *)
        seen=1
        if [ "$a" = "fetch" ]; then
          fetch=1
        fi
        set -- "$@" "$a"
        ;;
    esac
  elif [ "$fetch" -eq 1 ] && [ "$a" = "origin" ]; then
    set -- "$@" "$bare"
  else
    set -- "$@" "$a"
  fi
done
shift
exec "$real" "$@"
"#
        .replace("__BARE__", bare);
        std::fs::create_dir_all(dir).unwrap();
        let git = dir.join("git");
        std::fs::write(&git, script).unwrap();
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    struct Case {
        repo: PathBuf,
        repo_s: String,
        log: PathBuf,
        oid_a: String,
        oid_b: String,
    }

    #[cfg(unix)]
    fn with_pr_repo(remote_url: &str, dirty: bool, hooks: bool, body: impl FnOnce(&Case)) {
        let serial = crate::harness::sidecar::test_serial();
        let parent = tempfile::tempdir().expect("parent");
        // The gate answers as with no harness installed. The `PATH` below names
        // none either, but the lookup is cached for the whole process: after a
        // test that found the installed Manvi, that one judged these commands,
        // and refused `git update-ref` before anything here was tried.
        let _no_harness = crate::harness::sidecar::bind_no_binary(&serial);
        let log = install_fake_gh(parent.path());
        let path = format!("{}:/usr/bin:/bin", parent.path().join("bin").display());
        let _env = crate::test_support::env::bind_env(&serial)
            .set("PATH", &path)
            .invalidating(|| super::super::GH_PROBES.clear());

        let repo = parent.path().join("repo");
        let bare = parent.path().join("origin.git");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&bare).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        // `git_in` trusts its working directory after `init`. The bare remote
        // has to be that directory; passing it as an argument trusts the parent.
        crate::test_support::git_in(&bare, &["init", "--bare", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "base\n").unwrap();
        // `.devcouncil/` is where the command gate writes its ledger. This
        // repository ignores it, so the checkout status stays the user's files.
        std::fs::write(repo.join(".gitignore"), "node_modules/\n.devcouncil/\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "README.md", ".gitignore"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "base"]);
        let oid_a = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let bare_s = bare.canonicalize().unwrap();
        let bare_s = bare_s.to_str().unwrap();
        // The stand-in git is found through `git_cli`'s search path for this
        // thread, never through the process `PATH`. Every thread of a
        // `cargo test` process reads that one, and a test that runs git
        // without the environment lock found this script there: its own
        // `fetch origin` went to this test's bare repository, or the script
        // was gone by the time the shell opened it.
        let git_shim = parent.path().join("git-shim");
        install_fake_git(&git_shim, bare_s);
        let git_path = std::env::join_paths([
            git_shim.as_path(),
            parent.path().join("bin").as_path(),
            Path::new("/usr/bin"),
            Path::new("/bin"),
        ])
        .expect("a search path");
        crate::test_support::git_in(&repo, &["remote", "add", "origin", bare_s]);
        crate::test_support::git_in(&repo, &["push", "origin", "main"]);
        crate::test_support::git_in(&repo, &["push", "origin", "main:refs/pull/7/head"]);
        crate::test_support::git_in(&repo, &["push", "origin", "main:refs/pull/9/head"]);
        crate::test_support::git_in(&repo, &["checkout", "-b", "fork-head"]);
        std::fs::write(repo.join("FORK.md"), "fork\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "FORK.md"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "fork"]);
        let oid_b = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        crate::test_support::git_in(&repo, &["push", "origin", "fork-head:refs/pull/8/head"]);
        crate::test_support::git_in(&repo, &["checkout", "main"]);
        crate::test_support::git_in(&repo, &["branch", "-D", "fork-head"]);
        crate::test_support::git_in(&repo, &["remote", "set-url", "origin", remote_url]);
        crate::test_support::trust_repo(&repo);
        if hooks {
            let hooks_json = "{\"worktree\":{\"post_create\":[\"touch ran.marker\"]}}\n";
            std::fs::create_dir_all(repo.join(".gitpulse")).unwrap();
            std::fs::write(repo.join(".gitpulse/hooks.json"), hooks_json).unwrap();
            crate::engine::approve_worktree_hooks(&repo, hooks_json).expect("approve hooks");
        }
        if dirty {
            std::fs::write(repo.join("README.md"), "dirty\n").unwrap();
            std::fs::write(repo.join("staged.txt"), "staged\n").unwrap();
            crate::test_support::git_in(&repo, &["add", "staged.txt"]);
            std::fs::write(repo.join("notes.txt"), "notes\n").unwrap();
            std::fs::create_dir_all(repo.join("node_modules/pkg")).unwrap();
            std::fs::write(repo.join("node_modules/pkg/index.js"), "cached\n").unwrap();
        }
        let repo_buf = repo.canonicalize().unwrap();
        let case = Case {
            repo_s: repo_buf.to_str().unwrap().to_string(),
            repo: repo_buf,
            log,
            oid_a,
            oid_b,
        };
        assert_ne!(
            case.oid_a, case.oid_b,
            "the fork commit must differ from main"
        );
        crate::engine::git_cli::with_test_git_path(&git_path, || body(&case));
    }

    #[cfg(unix)]
    struct Snap {
        head: String,
        branch: String,
        status: String,
        diff: String,
        cached: String,
        index: String,
        readme: Vec<u8>,
        staged: Vec<u8>,
        notes: Vec<u8>,
        cache: Vec<u8>,
    }

    #[cfg(unix)]
    fn snap(repo: &Path) -> Snap {
        Snap {
            head: git_text(repo, &["rev-parse", "HEAD"]).unwrap(),
            branch: git_text(repo, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(),
            status: git_text(repo, &["status", "--porcelain=v1", "-uall"]).unwrap(),
            diff: git_text(repo, &["diff"]).unwrap(),
            cached: git_text(repo, &["diff", "--cached"]).unwrap(),
            index: git_text(repo, &["ls-files", "-s"]).unwrap(),
            readme: std::fs::read(repo.join("README.md")).unwrap(),
            staged: std::fs::read(repo.join("staged.txt")).unwrap(),
            notes: std::fs::read(repo.join("notes.txt")).unwrap(),
            cache: std::fs::read(repo.join("node_modules/pkg/index.js")).unwrap(),
        }
    }

    #[cfg(unix)]
    fn assert_snap(before: &Snap, after: &Snap) {
        assert_eq!(before.head, after.head);
        assert_eq!(before.branch, after.branch);
        assert_eq!(before.status, after.status);
        assert_eq!(before.diff, after.diff);
        assert_eq!(before.cached, after.cached);
        assert_eq!(before.index, after.index);
        assert_eq!(before.readme, after.readme);
        assert_eq!(before.staged, after.staged);
        assert_eq!(before.notes, after.notes);
        assert_eq!(before.cache, after.cache);
    }

    #[cfg(unix)]
    fn ref_absent(repo: &Path, spec: &str) -> bool {
        git_text(repo, &["show-ref", "--verify", "--quiet", spec]).is_err()
    }

    #[cfg(unix)]
    fn worktree_count(repo: &Path) -> usize {
        read_worktree_entries(repo).unwrap().len()
    }

    #[cfg(unix)]
    #[test]
    fn opening_a_same_repo_pull_request_leaves_the_main_checkout_unchanged() {
        with_pr_repo("https://github.com/acme/gitpulse.git", true, true, |case| {
            let before = snap(&case.repo);
            let cursor = crate::ledger::latest_cursor(&case.repo_s).unwrap();
            let opened = open_at(&case.repo_s, 7, true, true).expect("open pr 7");
            assert_snap(&before, &snap(&case.repo));
            assert_eq!(opened.branch, "pr/7");
            assert!(!opened.reused);
            assert!(!opened.cross_repository);
            assert_eq!(opened.head_ref, "feature");
            assert_eq!(opened.head_owner, "acme");
            assert_eq!(opened.head_oid, case.oid_a);
            let created = opened.created.as_ref().expect("the worktree was created");
            assert!(created.hook_error.is_none(), "{:?}", created.hook_error);
            let worktree = PathBuf::from(&opened.path);
            assert_eq!(
                git_text(&worktree, &["rev-parse", "HEAD"]).unwrap().trim(),
                case.oid_a
            );
            assert_eq!(
                std::fs::read_to_string(worktree.join("README.md")).unwrap(),
                "base\n"
            );
            assert!(!worktree.join("FORK.md").exists());
            assert_eq!(
                std::fs::read_to_string(worktree.join("node_modules/pkg/index.js")).unwrap(),
                "cached\n"
            );
            assert!(
                worktree.join("ran.marker").is_file(),
                "approved post_create hook runs"
            );
            assert!(!case.repo.join("ran.marker").exists());
            assert!(ref_absent(&case.repo, "refs/heads/feature"));
            assert!(staging_refs(&case.repo).is_empty());
            assert_eq!(
                git_text(&case.repo, &["rev-parse", "refs/remotes/origin/main"])
                    .unwrap()
                    .trim(),
                case.oid_a
            );
            assert_eq!(worktree_count(&case.repo), 2);

            let calls = std::fs::read_to_string(&case.log).unwrap();
            assert!(
                calls.lines().any(|line| {
                    line.contains("pr view") && line.contains("--repo acme/gitpulse")
                }),
                "{calls}"
            );
            assert!(!calls.contains("--hostname"), "{calls}");
            assert!(!calls.contains("pr checkout"), "{calls}");

            let events = crate::ledger::tail(&case.repo_s, cursor, 200).unwrap();
            assert!(
                events.iter().any(|event| {
                    event.action == "git.fetch"
                        && event.outcome == "ok"
                        && event.argv_json.as_deref().is_some_and(|argv| {
                            argv.contains("pull/7/head")
                                && argv.contains("refs/gitpulse/pr-heads/7")
                        })
                }),
                "fetch was not judged: {events:?}"
            );
            assert!(
                events.iter().any(|event| {
                    event.action == "command.run"
                        && event.outcome == "ok"
                        && event.argv_json.as_deref().is_some_and(|argv| {
                            argv.contains("\"pr\"") && argv.contains("\"view\"")
                        })
                }),
                "gh pr view was not judged: {events:?}"
            );
            assert!(
                events.iter().any(|event| {
                    event.action == "git.worktree"
                        && event.outcome == "ok"
                        && event.argv_json.as_deref().is_some_and(|argv| {
                            argv.contains("\"add\"") && argv.contains("\"pr/7\"")
                        })
                }),
                "worktree add was not judged: {events:?}"
            );
            assert!(
                events.iter().any(|event| {
                    event.outcome == "ok"
                        && event.argv_json.as_deref().is_some_and(|argv| {
                            argv.contains("\"update-ref\"") && argv.contains("\"refs/heads/pr/7\"")
                        })
                }),
                "branch creation was not judged: {events:?}"
            );

            let again = open_at(&case.repo_s, 7, true, true).expect("reuse pr 7");
            assert!(again.reused);
            assert!(again.created.is_none());
            assert_eq!(again.branch, "pr/7");
            assert_eq!(again.head_oid, case.oid_a);
            assert_eq!(worktree_count(&case.repo), 2);
            assert_snap(&before, &snap(&case.repo));
            assert_eq!(
                git_text(&case.repo, &["rev-parse", "refs/remotes/origin/main"])
                    .unwrap()
                    .trim(),
                case.oid_a,
                "reusing the worktree must not move origin/main"
            );
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_fork_pull_request_checks_out_pr_n_at_the_fork_commit() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            true,
            false,
            |case| {
                let before = snap(&case.repo);
                let opened = open_at(&case.repo_s, 8, true, false).expect("open pr 8");
                assert_snap(&before, &snap(&case.repo));
                assert_eq!(opened.branch, "pr/8");
                assert!(opened.cross_repository);
                assert_eq!(opened.head_ref, "main");
                assert_eq!(opened.head_owner, "contrib");
                assert_eq!(opened.head_oid, case.oid_b);
                assert_ne!(opened.head_oid, case.oid_a);
                let worktree = PathBuf::from(&opened.path);
                assert_eq!(
                    git_text(&worktree, &["rev-parse", "HEAD"]).unwrap().trim(),
                    case.oid_b
                );
                assert_eq!(
                    std::fs::read_to_string(worktree.join("FORK.md")).unwrap(),
                    "fork\n"
                );
                assert_eq!(
                    git_text(&case.repo, &["rev-parse", "refs/heads/main"])
                        .unwrap()
                        .trim(),
                    case.oid_a,
                    "the fork head named main must not move local main"
                );
                assert_eq!(
                    git_text(&case.repo, &["rev-parse", "refs/remotes/origin/main"])
                        .unwrap()
                        .trim(),
                    case.oid_a
                );
            },
        );
    }

    #[cfg(unix)]
    #[test]
    fn hooks_and_cache_copies_follow_the_flags() {
        with_pr_repo("https://github.com/acme/gitpulse.git", true, true, |case| {
            let opened = open_at(&case.repo_s, 9, false, false).expect("open pr 9");
            let worktree = PathBuf::from(&opened.path);
            assert!(!worktree.join("node_modules").exists());
            assert!(!worktree.join("ran.marker").exists());
            let created = opened.created.as_ref().expect("the worktree was created");
            assert!(created.hook_error.is_none(), "{:?}", created.hook_error);
            assert!(created.hook_notice.is_none(), "{:?}", created.hook_notice);
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_view_or_fetch_leaves_no_branch_directory_or_staging_ref() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                for number in [3_u64, 99] {
                    let error =
                        open_at(&case.repo_s, number, true, false).expect_err("must refuse");
                    assert_eq!(refusal(&error).code, PrWorktreeRefusalCode::FetchFailed);
                    assert!(ref_absent(&case.repo, &format!("refs/heads/pr/{number}")));
                    assert!(staging_refs(&case.repo).is_empty());
                    let target = resolve_worktree_path_for_branch(
                        &case.repo_s,
                        &format!("pr/{number}"),
                        None,
                    )
                    .unwrap();
                    assert!(!target.exists(), "{}", target.display());
                }
                let calls = std::fs::read_to_string(&case.log).unwrap();
                assert!(
                    calls.lines().any(|line| line.contains("pr view 99")),
                    "{calls}"
                );
                assert!(
                    calls.lines().any(|line| line.contains("pr view 3")),
                    "{calls}"
                );
            },
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_target_path_is_refused_before_fetch_and_left_in_place() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let target = resolve_worktree_path_for_branch(&case.repo_s, "pr/7", None).unwrap();
                std::fs::create_dir_all(&target).unwrap();
                std::fs::write(target.join("keep-me"), "keep").unwrap();
                let error = open_at(&case.repo_s, 7, true, false).expect_err("path exists");
                assert_eq!(refusal(&error).code, PrWorktreeRefusalCode::TargetExists);
                assert_eq!(
                    std::fs::read_to_string(target.join("keep-me")).unwrap(),
                    "keep"
                );
                assert!(ref_absent(&case.repo, "refs/heads/pr/7"));
                let calls = std::fs::read_to_string(&case.log).unwrap();
                assert!(
                    !calls.lines().any(|line| line.contains("pr view")),
                    "{calls}"
                );
            },
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_branch_already_checked_out_here_is_not_moved() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                crate::test_support::git_in(&case.repo, &["switch", "-c", "pr/7"]);
                let head = git_text(&case.repo, &["rev-parse", "HEAD"]).unwrap();
                let error = open_at(&case.repo_s, 7, true, false).expect_err("checked out");
                let refusal = refusal(&error);
                assert_eq!(refusal.code, PrWorktreeRefusalCode::BranchCheckedOut);
                assert_eq!(
                    refusal.message,
                    "Branch pr/7 is already checked out in this worktree"
                );
                assert_eq!(git_text(&case.repo, &["rev-parse", "HEAD"]).unwrap(), head);
                assert_eq!(
                    git_text(&case.repo, &["rev-parse", "--abbrev-ref", "HEAD"])
                        .unwrap()
                        .trim(),
                    "pr/7"
                );
                assert_eq!(worktree_count(&case.repo), 1);
                assert!(staging_refs(&case.repo).is_empty());
                let calls = std::fs::read_to_string(&case.log).unwrap();
                assert!(
                    !calls.lines().any(|line| line.contains("pr view")),
                    "{calls}"
                );
            },
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_diverged_branch_is_attached_without_deleting_its_commits() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                std::fs::write(case.repo.join("C.txt"), "c\n").unwrap();
                crate::test_support::git_in(&case.repo, &["add", "C.txt"]);
                crate::test_support::git_in(&case.repo, &["commit", "-m", "local tip"]);
                let oid_c = git_text(&case.repo, &["rev-parse", "HEAD"]).unwrap();
                let oid_c = oid_c.trim();
                assert_ne!(oid_c, case.oid_a);
                crate::test_support::git_in(&case.repo, &["branch", "pr/7"]);
                let opened = open_at(&case.repo_s, 7, false, false).expect("attach pr/7");
                assert!(!opened.reused);
                assert_eq!(opened.branch, "pr/7");
                assert_eq!(opened.head_oid, oid_c);
                assert_eq!(
                    git_text(&case.repo, &["rev-parse", "refs/heads/pr/7"])
                        .unwrap()
                        .trim(),
                    oid_c
                );
                assert_eq!(
                    git_text(&case.repo, &["rev-parse", "--abbrev-ref", "HEAD"])
                        .unwrap()
                        .trim(),
                    "main"
                );
                let worktree = PathBuf::from(&opened.path);
                assert_eq!(
                    git_text(&worktree, &["rev-parse", "HEAD"]).unwrap().trim(),
                    oid_c
                );
                assert_eq!(
                    std::fs::read_to_string(worktree.join("C.txt")).unwrap(),
                    "c\n"
                );
                assert_eq!(
                    git_text(&case.repo, &["rev-parse", "refs/remotes/origin/main"])
                        .unwrap()
                        .trim(),
                    case.oid_a
                );
            },
        );
    }

    /// `pr/7` sits on the current main commit. The pull-request head published
    /// on the bare remote is one commit ahead of it, so a fast-forward is
    /// possible and the main checkout can stay on `main`.
    #[cfg(unix)]
    fn publish_fast_forward(case: &Case) -> String {
        crate::test_support::git_in(&case.repo, &["branch", "pr/7"]);
        crate::test_support::git_in(&case.repo, &["checkout", "-b", "ahead"]);
        std::fs::write(case.repo.join("AHEAD.md"), "ahead\n").unwrap();
        crate::test_support::git_in(&case.repo, &["add", "AHEAD.md"]);
        crate::test_support::git_in(&case.repo, &["commit", "-m", "ahead"]);
        let ahead = git_text(&case.repo, &["rev-parse", "HEAD"]).unwrap();
        let ahead = ahead.trim().to_string();
        assert_ne!(ahead, case.oid_a);
        let bare = case.repo.parent().unwrap().join("origin.git");
        let bare_s = bare.to_str().expect("bare path is utf8");
        crate::test_support::git_in(&case.repo, &["push", bare_s, "ahead:refs/pull/7/head"]);
        crate::test_support::git_in(&case.repo, &["checkout", "main"]);
        crate::test_support::git_in(&case.repo, &["branch", "-D", "ahead"]);
        assert_eq!(
            git_text(&case.repo, &["rev-parse", "refs/heads/pr/7"])
                .unwrap()
                .trim(),
            case.oid_a
        );
        assert_eq!(
            git_text(&case.repo, &["rev-parse", "HEAD"]).unwrap().trim(),
            case.oid_a
        );
        ahead
    }

    #[cfg(unix)]
    fn refuses_message(error: &PrWorktreeError, needle: &str) {
        match error {
            PrWorktreeError::Command(error) => {
                assert!(error.message().contains(needle), "{}", error.message());
            }
            PrWorktreeError::Refused(refusal) => {
                panic!("expected a command-gate refusal, got {}", refusal.message)
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_add_does_not_fast_forward_an_existing_branch() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let ahead = publish_fast_forward(case);
                let gate = |repo: &str, argv: &GateArgv<'_>| {
                    if argv.first() == Some(&"git")
                        && argv.get(1) == Some(&"worktree")
                        && argv.contains(&"add")
                    {
                        return Err("worktree add refused".into());
                    }
                    real_gate(repo, argv)
                };
                let error = open_pull_request_worktree(&case.repo_s, 7, false, false, &gate)
                    .expect_err("the add gate must refuse");
                refuses_message(&error, "worktree add refused");
                assert_eq!(
                    git_text(&case.repo, &["rev-parse", "refs/heads/pr/7"])
                        .unwrap()
                        .trim(),
                    case.oid_a,
                    "a refused add must leave the existing branch at {oid}, not {ahead}",
                    oid = case.oid_a
                );
                assert_eq!(
                    git_text(&case.repo, &["rev-parse", "HEAD"]).unwrap().trim(),
                    case.oid_a
                );
                assert_eq!(
                    git_text(&case.repo, &["rev-parse", "--abbrev-ref", "HEAD"])
                        .unwrap()
                        .trim(),
                    "main"
                );
                let target = resolve_worktree_path_for_branch(&case.repo_s, "pr/7", None).unwrap();
                assert!(!target.exists(), "{}", target.display());
                assert!(staging_refs(&case.repo).is_empty());
                assert_eq!(worktree_count(&case.repo), 1);
                assert_ne!(ahead, case.oid_a);
            },
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_branch_fast_forwards_only_inside_the_new_worktree() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let ahead = publish_fast_forward(case);
                let opened = open_at(&case.repo_s, 7, false, false).expect("fast-forward pr/7");
                assert!(!opened.reused);
                assert_eq!(opened.branch, "pr/7");
                assert_eq!(opened.head_oid, ahead);
                assert_eq!(
                    git_text(&case.repo, &["rev-parse", "refs/heads/pr/7"])
                        .unwrap()
                        .trim(),
                    ahead
                );
                assert_eq!(
                    git_text(&case.repo, &["rev-parse", "HEAD"]).unwrap().trim(),
                    case.oid_a
                );
                assert_eq!(
                    git_text(&case.repo, &["rev-parse", "--abbrev-ref", "HEAD"])
                        .unwrap()
                        .trim(),
                    "main"
                );
                assert!(!case.repo.join("AHEAD.md").exists());
                let worktree = PathBuf::from(&opened.path);
                assert_eq!(
                    git_text(&worktree, &["rev-parse", "HEAD"]).unwrap().trim(),
                    ahead
                );
                assert_eq!(
                    std::fs::read_to_string(worktree.join("AHEAD.md")).unwrap(),
                    "ahead\n"
                );
                assert!(staging_refs(&case.repo).is_empty());
            },
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_fast_forward_removes_the_new_worktree_and_leaves_the_branch() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let _ahead = publish_fast_forward(case);
                let gate = |repo: &str, argv: &GateArgv<'_>| {
                    if argv.first() == Some(&"git") && argv.get(1) == Some(&"merge") {
                        return Err("fast-forward refused".into());
                    }
                    real_gate(repo, argv)
                };
                let error = open_pull_request_worktree(&case.repo_s, 7, false, false, &gate)
                    .expect_err("the fast-forward gate must refuse");
                refuses_message(&error, "fast-forward refused");
                assert_eq!(
                    git_text(&case.repo, &["rev-parse", "refs/heads/pr/7"])
                        .unwrap()
                        .trim(),
                    case.oid_a
                );
                assert_eq!(
                    git_text(&case.repo, &["rev-parse", "--abbrev-ref", "HEAD"])
                        .unwrap()
                        .trim(),
                    "main"
                );
                let target = resolve_worktree_path_for_branch(&case.repo_s, "pr/7", None).unwrap();
                assert!(!target.exists(), "{}", target.display());
                assert_eq!(worktree_count(&case.repo), 1);
                assert!(staging_refs(&case.repo).is_empty());
            },
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_add_does_not_delete_a_branch_it_did_not_create() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let foreign = case.oid_b.clone();
                let gate = move |repo: &str, argv: &GateArgv<'_>| {
                    let adding = argv.first() == Some(&"git")
                        && argv.get(1) == Some(&"worktree")
                        && argv.contains(&"add");
                    if adding && (argv.contains(&"pr/9") || argv.contains(&"pr/7")) {
                        return Err("worktree add refused".into());
                    }
                    // The branch is created just before the add, so a foreign
                    // one lands just before that creation.
                    if argv.get(1) == Some(&"update-ref") && argv.contains(&"refs/heads/pr/7") {
                        crate::test_support::git_in(
                            Path::new(repo),
                            &["branch", "pr/7", foreign.as_str()],
                        );
                    }
                    real_gate(repo, argv)
                };
                let missing = open_pull_request_worktree(&case.repo_s, 9, false, false, &gate)
                    .expect_err("add must refuse");
                refuses_message(&missing, "worktree add refused");
                assert!(ref_absent(&case.repo, "refs/heads/pr/9"));
                assert!(staging_refs(&case.repo).is_empty());
                let missing_target =
                    resolve_worktree_path_for_branch(&case.repo_s, "pr/9", None).unwrap();
                assert!(!missing_target.exists(), "{}", missing_target.display());

                let planted = open_pull_request_worktree(&case.repo_s, 7, false, false, &gate)
                    .expect_err("add must refuse");
                refuses_message(&planted, "worktree add refused");
                assert_eq!(
                    git_text(&case.repo, &["rev-parse", "refs/heads/pr/7"])
                        .unwrap()
                        .trim(),
                    case.oid_b,
                    "rollback must not delete a branch this call did not create"
                );
                assert!(staging_refs(&case.repo).is_empty());
                let target = resolve_worktree_path_for_branch(&case.repo_s, "pr/7", None).unwrap();
                assert!(!target.exists(), "{}", target.display());
                assert_eq!(
                    git_text(&case.repo, &["rev-parse", "HEAD"]).unwrap().trim(),
                    case.oid_a
                );
                assert_eq!(worktree_count(&case.repo), 1);
            },
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_repository_without_a_github_remote_is_refused_before_a_worktree_exists() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let empty = case.repo.parent().unwrap().join("empty");
                std::fs::create_dir_all(&empty).unwrap();
                crate::test_support::git_in(&empty, &["init", "-b", "main"]);
                crate::test_support::trust_repo(&empty);
                let empty_s = empty.canonicalize().unwrap();
                let empty_s = empty_s.to_str().unwrap();
                let error = open_at(empty_s, 7, false, false).expect_err("no remote");
                let refusal = refusal(&error);
                assert_eq!(refusal.code, PrWorktreeRefusalCode::FetchFailed);
                assert_eq!(refusal.message, "No GitHub remote configured");
                assert!(ref_absent(&empty, "refs/heads/pr/7"));
            },
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_ghes_pull_request_is_pinned_with_repo_and_never_hostname() {
        with_pr_repo("https://acme.ghe.com/o/r.git", false, false, |case| {
            let opened = open_at(&case.repo_s, 7, false, false).expect("ghes open");
            assert_eq!(opened.branch, "pr/7");
            assert_eq!(opened.head_oid, case.oid_a);
            let calls = std::fs::read_to_string(&case.log).unwrap();
            assert!(
                calls.lines().any(|line| {
                    line.contains("pr view") && line.contains("--repo acme.ghe.com/o/r")
                }),
                "{calls}"
            );
            assert!(!calls.contains("--hostname"), "{calls}");
        });
    }

    /// A directory that appears at the target after the existence check and
    /// before `git worktree add` is not this call's. Rollback must not delete
    /// it.
    #[cfg(unix)]
    #[test]
    fn rollback_does_not_delete_a_directory_it_did_not_create() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let target = resolve_worktree_path_for_branch(&case.repo_s, "pr/7", None).unwrap();
                // Planting happens at the add's gate. An open that stops sooner
                // never planted anything, and must not read as a deletion.
                let planted = AtomicBool::new(false);
                let gate = |repo: &str, argv: &GateArgv<'_>| {
                    if is_worktree_add(argv) && !planted.swap(true, Ordering::SeqCst) {
                        std::fs::create_dir_all(&target).unwrap();
                        std::fs::write(target.join("keep-me"), "user work").unwrap();
                    }
                    real_gate(repo, argv)
                };
                let error = open_pull_request_worktree(&case.repo_s, 7, false, false, &gate)
                    .expect_err("a directory was already at the target");
                assert!(
                    planted.load(Ordering::SeqCst),
                    "the open stopped before `git worktree add`, so this test checked nothing: {}",
                    error_text(&error)
                );
                assert!(
                    target.join("keep-me").is_file(),
                    "rollback deleted {} which this call did not create (the open said: {})",
                    target.display(),
                    error_text(&error)
                );
                assert!(ref_absent(&case.repo, "refs/heads/pr/7"));
                assert!(staging_refs(&case.repo).is_empty());
            },
        );
    }

    /// Refuses the fast-forward, after `before_merge` has run. The new worktree
    /// is on disk by then, and has been for as long as the fetch took.
    #[cfg(unix)]
    fn refused_fast_forward(case: &Case, before_merge: impl Fn()) -> PrWorktreeError {
        refused_fast_forward_with(case, false, before_merge)
    }

    #[cfg(unix)]
    fn refused_fast_forward_with(
        case: &Case,
        cow_caches: bool,
        before_merge: impl Fn(),
    ) -> PrWorktreeError {
        let _ahead = publish_fast_forward(case);
        let gate = |_: &str, argv: &GateArgv<'_>| -> Result<(), String> {
            if argv.first() == Some(&"git") && argv.get(1) == Some(&"merge") {
                before_merge();
                return Err("fast-forward refused".into());
            }
            Ok(())
        };
        let error = open_pull_request_worktree(&case.repo_s, 7, cow_caches, false, &gate)
            .expect_err("the fast-forward gate must refuse");
        refuses_message(&error, "fast-forward refused");
        error
    }

    /// Ignores `.env`, which the main checkout holds and `.worktreeinclude`
    /// copies, beside the ignored `node_modules/` cache.
    #[cfg(unix)]
    fn with_ignored_files(case: &Case) {
        let exclude = case.repo.join(".git/info/exclude");
        std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        std::fs::write(&exclude, ".env\n.env.local\n.worktreeinclude\n").unwrap();
        std::fs::write(case.repo.join(".env"), "copied=1\n").unwrap();
        std::fs::write(case.repo.join(".worktreeinclude"), ".env\n").unwrap();
        std::fs::create_dir_all(case.repo.join("node_modules/pkg")).unwrap();
        std::fs::write(case.repo.join("node_modules/pkg/index.js"), "cached\n").unwrap();
    }

    /// Git does not count ignored files as work, so an unforced removal still
    /// deletes them. What the open copied in is its own to delete.
    #[cfg(unix)]
    #[test]
    fn rollback_removes_a_worktree_holding_only_what_the_open_copied_in() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                with_ignored_files(case);
                let target = resolve_worktree_path_for_branch(&case.repo_s, "pr/7", None).unwrap();
                refused_fast_forward_with(case, true, || {
                    assert!(target.join(".env").is_file(), "the open copied .env");
                    assert!(target.join("node_modules/pkg/index.js").is_file());
                });
                assert!(!target.exists(), "{} was left behind", target.display());
            },
        );
    }

    #[cfg(unix)]
    fn an_ignored_file_is_kept(write: impl Fn(&Path) -> PathBuf) {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                with_ignored_files(case);
                let target = resolve_worktree_path_for_branch(&case.repo_s, "pr/7", None).unwrap();
                let written = std::cell::RefCell::new(PathBuf::new());
                let error = refused_fast_forward_with(case, true, || {
                    *written.borrow_mut() = write(&target);
                });
                let written = written.into_inner();
                assert_eq!(
                    std::fs::read_to_string(&written).ok().as_deref(),
                    Some("user work"),
                    "rollback deleted {}",
                    written.display()
                );
                refuses_message(&error, "was kept");
                refuses_message(
                    &error,
                    written.strip_prefix(&target).unwrap().to_str().unwrap(),
                );
            },
        );
    }

    #[cfg(unix)]
    fn user_writes(path: PathBuf) -> PathBuf {
        std::fs::write(&path, "user work").unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn rollback_keeps_an_ignored_file_the_open_did_not_put_there() {
        an_ignored_file_is_kept(|target| user_writes(target.join(".env.local")));
    }

    #[cfg(unix)]
    #[test]
    fn rollback_keeps_a_copied_file_somebody_edited_since() {
        an_ignored_file_is_kept(|target| user_writes(target.join(".env")));
    }

    #[cfg(unix)]
    #[test]
    fn rollback_keeps_a_file_added_inside_a_copied_cache() {
        an_ignored_file_is_kept(|target| user_writes(target.join("node_modules/pkg/patch.js")));
    }

    /// The new worktree is visible while the fetch runs, and another process
    /// can start working in it. Rollback must not delete that work, and must
    /// say the worktree is still there.
    #[cfg(unix)]
    #[test]
    fn rollback_keeps_a_new_worktree_somebody_has_worked_in() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let target = resolve_worktree_path_for_branch(&case.repo_s, "pr/7", None).unwrap();
                let error = refused_fast_forward(case, || {
                    std::fs::write(target.join("keep-me"), "user work").unwrap()
                });
                assert!(
                    target.join("keep-me").is_file(),
                    "rollback deleted work in {}",
                    target.display()
                );
                refuses_message(&error, "was kept");
                assert_eq!(worktree_count(&case.repo), 2);
            },
        );
    }

    /// `git worktree add` accepts an empty directory it did not make. That
    /// directory is somebody else's: the open refuses it and leaves it.
    #[cfg(unix)]
    #[test]
    fn an_empty_directory_found_at_the_target_is_refused_and_kept() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let _ahead = publish_fast_forward(case);
                let target = resolve_worktree_path_for_branch(&case.repo_s, "pr/7", None).unwrap();
                let gate = |_: &str, argv: &GateArgv<'_>| -> Result<(), String> {
                    if is_worktree_add(argv) {
                        std::fs::create_dir_all(&target).unwrap();
                    }
                    if argv.first() == Some(&"git") && argv.get(1) == Some(&"merge") {
                        return Err("fast-forward refused".into());
                    }
                    Ok(())
                };
                let error = open_pull_request_worktree(&case.repo_s, 7, false, false, &gate)
                    .expect_err("the open must not succeed");
                assert!(
                    target.is_dir(),
                    "rollback deleted {} which this call did not create",
                    target.display()
                );
                assert_eq!(refusal(&error).code, PrWorktreeRefusalCode::TargetExists);
                assert_eq!(worktree_count(&case.repo), 1);
            },
        );
    }

    /// Another worktree whose directory is missing right now (an unmounted
    /// disk) keeps its record: a rollback removes only its own.
    #[cfg(unix)]
    #[test]
    fn rollback_keeps_the_record_of_another_worktree_that_is_away() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let other = case.repo.with_file_name("other");
                let away = case.repo.with_file_name("away");
                let other_s = other.to_str().unwrap();
                git_text(&case.repo, &["worktree", "add", "-b", "other", other_s]).unwrap();
                refused_fast_forward(case, || std::fs::rename(&other, &away).unwrap());
                let target = resolve_worktree_path_for_branch(&case.repo_s, "pr/7", None).unwrap();
                assert!(!target.exists(), "its own worktree is removed");
                assert_eq!(
                    worktree_count(&case.repo),
                    2,
                    "the other worktree's record was pruned"
                );
            },
        );
    }

    /// B reaches its `worktree add` and a second open of the same pull request
    /// starts then. A must wait for B (the pull request's open lock), and reuse
    /// B's worktree. Nothing either call does may remove the other's worktree
    /// or branch, and neither leaves a staging ref.
    #[cfg(unix)]
    #[test]
    fn a_concurrent_open_of_the_same_pull_request_keeps_one_worktree() {
        use std::sync::mpsc::channel;
        use std::sync::Mutex;
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let (done_tx, done_rx) = channel::<()>();
                let done_rx = Mutex::new(done_rx);
                let spawned = AtomicBool::new(false);
                let other: Mutex<Option<Result<PrWorktreeOpened, String>>> = Mutex::new(None);
                let repo_s = case.repo_s.as_str();
                let other_ref = &other;
                // The command gate takes the serial lock this test already
                // holds, so a second thread could never reach it.
                let allow_all = |_: &str, _: &GateArgv<'_>| -> Result<(), String> { Ok(()) };
                let first = std::thread::scope(|scope| {
                    let gate = |repo: &str, argv: &GateArgv<'_>| {
                        let adding = argv.first() == Some(&"git")
                            && argv.get(1) == Some(&"worktree")
                            && argv.contains(&"add");
                        if adding && !spawned.swap(true, Ordering::SeqCst) {
                            let tx = done_tx.clone();
                            // A new thread starts without the stand-in git
                            // that `with_pr_repo` gave this one.
                            let git_path = crate::engine::git_cli::current_test_git_path()
                                .expect("with_pr_repo set the git search path");
                            scope.spawn(move || {
                                let result =
                                    crate::engine::git_cli::with_test_git_path(&git_path, || {
                                        open_pull_request_worktree(
                                            repo_s, 7, false, false, &allow_all,
                                        )
                                        .map_err(|e| error_text(&e))
                                    });
                                *other_ref.lock().unwrap() = Some(result);
                                let _ = tx.send(());
                            });
                            // Without the open lock the other call
                            // finishes inside this window.
                            let _ = done_rx
                                .lock()
                                .unwrap()
                                .recv_timeout(std::time::Duration::from_millis(1500));
                        }
                        allow_all(repo, argv)
                    };
                    open_pull_request_worktree(repo_s, 7, false, false, &gate)
                        .map_err(|e| error_text(&e))
                });
                let second = other.lock().unwrap().take().expect("the other call ran");
                let first = first.expect("the first open succeeds");
                let second = second.expect("the second open succeeds");
                assert_eq!(first.path, second.path, "one worktree serves both");
                assert!(
                    Path::new(&first.path).is_dir(),
                    "a rollback removed the worktree {}",
                    first.path
                );
                assert!(!ref_absent(&case.repo, "refs/heads/pr/7"));
                assert_eq!(worktree_count(&case.repo), 2);
                assert_eq!(
                    [first.reused, second.reused]
                        .iter()
                        .filter(|reused| **reused)
                        .count(),
                    1,
                    "exactly one call created it"
                );
                assert!(staging_refs(&case.repo).is_empty());
            },
        );
    }

    /// Opening from a linked worktree while `pr/7` is checked out in the main
    /// checkout must neither fast-forward nor otherwise touch the main
    /// checkout.
    #[cfg(unix)]
    #[test]
    fn opening_from_a_linked_worktree_does_not_move_the_main_checkout() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let ahead = publish_fast_forward(case);
                crate::test_support::git_in(&case.repo, &["switch", "pr/7"]);
                let side = case.repo.parent().unwrap().join("side");
                let side_s = side.to_str().unwrap().to_string();
                crate::test_support::git_in(&case.repo, &["worktree", "add", "--detach", &side_s]);
                let side_s = side.canonicalize().unwrap().to_str().unwrap().to_string();
                let before = git_text(&case.repo, &["rev-parse", "HEAD"]).unwrap();
                let error = open_at(&side_s, 7, false, false)
                    .expect_err("pr/7 is checked out in the main checkout");
                assert_eq!(
                    refusal(&error).code,
                    PrWorktreeRefusalCode::BranchCheckedOut
                );
                let after = git_text(&case.repo, &["rev-parse", "HEAD"]).unwrap();
                assert_eq!(
                    before.trim(),
                    after.trim(),
                    "main checkout HEAD moved (ahead {ahead})"
                );
                assert!(!case.repo.join("AHEAD.md").exists());
                assert!(staging_refs(&case.repo).is_empty());
            },
        );
    }

    /// A worktree whose directory was deleted is listed `prunable`. It is not
    /// reusable, and the open must say so rather than report it reused.
    #[cfg(unix)]
    #[test]
    fn a_prunable_worktree_is_refused_not_reported_as_reused() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let opened = open_at(&case.repo_s, 7, false, false).expect("open pr 7");
                std::fs::remove_dir_all(&opened.path).unwrap();
                let error = open_at(&case.repo_s, 7, false, false)
                    .expect_err("a missing worktree is not reusable");
                let refusal = refusal(&error);
                assert_eq!(refusal.code, PrWorktreeRefusalCode::WorktreeMissing);
                let said = |what: &str| refusal.message.find(what);
                let repair = said("git worktree repair <its new path>");
                let prune = said("git worktree prune` only if it is really gone");
                assert!(repair.is_some() && repair < prune, "{}", refusal.message);
                assert!(!Path::new(&opened.path).exists());
                assert!(staging_refs(&case.repo).is_empty());
            },
        );
    }

    /// Reusing a worktree whose update fails (the pull request head is gone
    /// from the remote) is reported with the reason, not as a clean update.
    #[cfg(unix)]
    #[test]
    fn a_failed_update_on_reuse_is_reported() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let opened = open_at(&case.repo_s, 7, false, false).expect("open pr 7");
                assert_eq!(opened.update_error, None);
                let bare = case.repo.parent().unwrap().join("origin.git");
                crate::test_support::git_in(&bare, &["update-ref", "-d", "refs/pull/7/head"]);
                let again = open_at(&case.repo_s, 7, false, false).expect("the worktree exists");
                assert!(again.reused);
                let reason = again.update_error.expect("the failed fetch is reported");
                assert!(reason.contains("fetch"), "{reason}");
                assert_eq!(again.head_oid, opened.head_oid);
            },
        );
    }

    /// An existing local `pr/7` that cannot be fast-forwarded (it has commits
    /// the pull request does not) is attached as it is and says so.
    #[cfg(unix)]
    #[test]
    fn an_attached_branch_that_cannot_fast_forward_says_so() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                crate::test_support::git_in(&case.repo, &["checkout", "-b", "other"]);
                std::fs::write(case.repo.join("OTHER.md"), "other\n").unwrap();
                crate::test_support::git_in(&case.repo, &["add", "OTHER.md"]);
                crate::test_support::git_in(&case.repo, &["commit", "-m", "unrelated local work"]);
                let local = git_text(&case.repo, &["rev-parse", "HEAD"]).unwrap();
                let local = local.trim().to_string();
                crate::test_support::git_in(&case.repo, &["checkout", "main"]);
                crate::test_support::git_in(&case.repo, &["branch", "-f", "pr/7", &local]);
                crate::test_support::git_in(&case.repo, &["checkout", "-b", "theirs"]);
                std::fs::write(case.repo.join("THEIRS.md"), "theirs\n").unwrap();
                crate::test_support::git_in(&case.repo, &["add", "THEIRS.md"]);
                crate::test_support::git_in(&case.repo, &["commit", "-m", "the pull request"]);
                let bare = case.repo.parent().unwrap().join("origin.git");
                let bare_s = bare.to_str().unwrap();
                crate::test_support::git_in(
                    &case.repo,
                    &["push", "-f", bare_s, "theirs:refs/pull/7/head"],
                );
                crate::test_support::git_in(&case.repo, &["checkout", "main"]);
                crate::test_support::git_in(&case.repo, &["branch", "-D", "theirs"]);
                crate::test_support::git_in(&case.repo, &["branch", "-D", "other"]);
                let opened = open_at(&case.repo_s, 7, false, false).expect("attach pr/7");
                assert_eq!(opened.head_oid, local);
                let reason = opened
                    .update_error
                    .expect("an unrelated local branch is not the pull request");
                assert!(reason.contains("fast-forward"), "{reason}");
            },
        );
    }

    /// The pull request's own worktree may sit at a path holding a newline.
    /// Without `-z` the listing splits that path at the newline, so a reuse
    /// would report (and update in) a directory that does not exist.
    #[cfg(unix)]
    #[test]
    fn a_pull_request_worktree_whose_path_holds_a_newline_is_reused_at_that_path() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let odd = case.repo.parent().unwrap().join("odd\nspot");
                crate::test_support::git_in(
                    &case.repo,
                    &[
                        "worktree",
                        "add",
                        "-b",
                        "pr/7",
                        odd.to_str().unwrap(),
                        "main",
                    ],
                );
                let opened = open_at(&case.repo_s, 7, false, false).expect("reuse pr 7");
                assert!(opened.reused);
                assert_eq!(opened.branch, "pr/7");
                assert!(
                    same_path(Path::new(&opened.path), &odd),
                    "reported {:?}, not {:?}",
                    opened.path,
                    odd
                );
                // The engine refuses to run git in a directory whose name holds
                // a newline, so the update fails; it says so instead of
                // claiming success.
                assert!(opened.update_error.is_some());
            },
        );
    }

    /// The staging fetch writes a ref, not `FETCH_HEAD`: the main checkout's
    /// own `FETCH_HEAD` is somebody else's record of their last fetch.
    #[cfg(unix)]
    #[test]
    fn opening_does_not_overwrite_the_main_checkouts_fetch_head() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let fetch_head = case.repo.join(".git").join("FETCH_HEAD");
                std::fs::write(&fetch_head, "sentinel\n").unwrap();
                open_at(&case.repo_s, 7, false, false).expect("open pr 7");
                assert_eq!(std::fs::read_to_string(&fetch_head).unwrap(), "sentinel\n");
            },
        );
    }

    #[test]
    fn a_remote_name_git_would_read_as_an_option_is_refused() {
        assert!(fetchable_remote_name("origin").is_ok());
        assert!(fetchable_remote_name("team/upstream").is_ok());
        for name in ["-origin", "--upload-pack=x", ""] {
            let error = fetchable_remote_name(name).expect_err(name);
            assert_eq!(refusal(&error).code, PrWorktreeRefusalCode::FetchFailed);
        }
    }

    /// Publishes a commit on the bare remote as `refs/pull/7/head` that edits
    /// README.md and adds NEW.md, one commit ahead of main. Returns its oid.
    #[cfg(unix)]
    fn publish_readme_change(case: &Case) -> String {
        crate::test_support::git_in(&case.repo, &["checkout", "-b", "pr-ahead"]);
        std::fs::write(case.repo.join("README.md"), "pr version\n").unwrap();
        std::fs::write(case.repo.join("NEW.md"), "from the pr\n").unwrap();
        crate::test_support::git_in(&case.repo, &["add", "README.md", "NEW.md"]);
        crate::test_support::git_in(&case.repo, &["commit", "-m", "pr edits readme"]);
        let oid = git_text(&case.repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let bare = case.repo.parent().unwrap().join("origin.git");
        crate::test_support::git_in(
            &case.repo,
            &[
                "push",
                "-f",
                bare.to_str().unwrap(),
                "pr-ahead:refs/pull/7/head",
            ],
        );
        crate::test_support::git_in(&case.repo, &["checkout", "main"]);
        crate::test_support::git_in(&case.repo, &["branch", "-D", "pr-ahead"]);
        oid
    }

    /// A reused worktree with uncommitted edits to a file the pull request
    /// changes, and an untracked file the pull request adds: the fast-forward
    /// must not overwrite either, and must say it did not update.
    #[cfg(unix)]
    #[test]
    fn reuse_with_a_conflicting_dirty_tree_keeps_the_work_and_says_why() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let opened = open_at(&case.repo_s, 7, false, false).expect("open pr 7");
                let wt = PathBuf::from(&opened.path);
                std::fs::write(wt.join("README.md"), "my uncommitted edit\n").unwrap();
                std::fs::write(wt.join("NEW.md"), "my untracked notes\n").unwrap();
                let ahead = publish_readme_change(case);
                let again = open_at(&case.repo_s, 7, false, false).expect("reuse");
                assert!(again.reused);
                assert_eq!(
                    std::fs::read_to_string(wt.join("README.md")).unwrap(),
                    "my uncommitted edit\n"
                );
                assert_eq!(
                    std::fs::read_to_string(wt.join("NEW.md")).unwrap(),
                    "my untracked notes\n"
                );
                assert_ne!(again.head_oid, ahead);
                let reason = again
                    .update_error
                    .expect("a refused fast-forward must be reported");
                assert!(reason.contains("fast-forward"), "{reason}");
            },
        );
    }

    /// A reused worktree with a staged, non-conflicting change: the
    /// fast-forward proceeds and the staged change survives.
    #[cfg(unix)]
    #[test]
    fn reuse_with_a_staged_unrelated_change_keeps_it() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let opened = open_at(&case.repo_s, 7, false, false).expect("open pr 7");
                let wt = PathBuf::from(&opened.path);
                std::fs::write(wt.join("MINE.md"), "staged work\n").unwrap();
                crate::test_support::git_in(&wt, &["add", "MINE.md"]);
                let ahead = publish_readme_change(case);
                let again = open_at(&case.repo_s, 7, false, false).expect("reuse");
                assert_eq!(again.update_error, None);
                assert_eq!(
                    std::fs::read_to_string(wt.join("MINE.md")).unwrap(),
                    "staged work\n"
                );
                let cached = git_text(&wt, &["diff", "--cached", "--name-only"]).unwrap();
                assert!(cached.contains("MINE.md"), "staged change lost: {cached:?}");
                assert_eq!(again.head_oid, ahead);
            },
        );
    }

    /// Another process, or the person following GitHub's own
    /// `git fetch origin pull/7/head:pr/7` recipe, creates `pr/7` at the pull
    /// request head after this call checked it was absent. That branch is not
    /// this call's: it must survive whether the open then fails or attaches it.
    #[cfg(unix)]
    #[test]
    fn a_same_commit_branch_made_elsewhere_is_never_deleted() {
        with_pr_repo(
            "https://github.com/acme/gitpulse.git",
            false,
            false,
            |case| {
                let oid = case.oid_a.clone();
                let planted = std::cell::Cell::new(false);
                // Planted just before this call's first step that would create
                // the branch or add the worktree.
                let gate = |repo: &str, argv: &GateArgv<'_>| {
                    let creating = argv.first() == Some(&"git")
                        && ((argv.get(1) == Some(&"update-ref")
                            && argv.contains(&"refs/heads/pr/7"))
                            || (argv.get(1) == Some(&"worktree") && argv.contains(&"add")));
                    if creating && !planted.replace(true) {
                        crate::test_support::git_in(
                            Path::new(repo),
                            &["branch", "pr/7", oid.as_str()],
                        );
                    }
                    real_gate(repo, argv)
                };
                let result = open_pull_request_worktree(&case.repo_s, 7, false, false, &gate);
                assert!(planted.get(), "the branch was never planted");
                assert!(
                    !ref_absent(&case.repo, "refs/heads/pr/7"),
                    "pr/7, made elsewhere at the same commit, was deleted: {:?}",
                    result.as_ref().map(|o| &o.path).map_err(error_text)
                );
                let opened = result.expect("the branch that was there is attached");
                assert!(!opened.reused);
                assert!(Path::new(&opened.path).is_dir());
                assert!(staging_refs(&case.repo).is_empty());
            },
        );
    }

    #[cfg(unix)]
    fn staging_refs(repo: &Path) -> Vec<String> {
        git_text(
            repo,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "refs/gitpulse/pr-heads/",
            ],
        )
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
    }
}
