//! Open a pull request in a new linked worktree.
//!
//! `gh pr checkout --worktree` creates the worktree itself, so it would skip
//! the post-create hooks and the copy-on-write cache copy every other added
//! worktree gets. This fetches `refs/pull/N/head` (advertised for same-repo
//! and fork pull requests) onto a staging ref, then adds the worktree through
//! [`crate::engine::worktree::add_worktree_configured`]. The local branch is
//! `pr/N`, never the head ref name: a fork whose head is `main` must not
//! become this repository's `main`.
//!
//! Everything that decides "what is already here" and then creates it runs
//! under a lock for that pull request, and a call removes only what it made
//! itself: its own staging ref (named per call), a branch it created, a
//! worktree whose add returned. Two opens of one pull request therefore
//! cannot tear each other down.

use super::forge::{
    classify_remote_url, configured_self_hosted_gitlab_hosts, pick_forge_remote, ForgeKind,
};
use super::{
    bounded_error, gh_repo_flags, gh_unavailable_reason, pick_named_github_remote, probe_gh_cli,
    GitHubRepoRef,
};
use crate::engine::git_cli::{
    git_captured, git_captured_with_stdin, git_text, git_text_network, validate_repo,
    validate_repo_git_safe,
};
use crate::engine::git_writer::{repo_mutation_lock, validate_ref_name};
use crate::engine::process::run_command_in;
use crate::engine::worktree::{
    add_worktree_argv_configured, add_worktree_configured, prune_worktree_argv,
    read_worktree_entries, remove_worktree_argv, resolve_worktree_path_for_branch,
    worktree_list_porcelain_argv, DevmapMode, ParsedWorktree, WorktreeCreated,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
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
type Gate<'a> = &'a dyn Fn(&str, &[&str]) -> Result<(), String>;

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
    /// `git worktree add` returned. A directory that was merely at the
    /// target is not this call's.
    owns_worktree: bool,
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
/// starts. The `gh --version` probe is the exception, matching every other
/// GitHub command: a missing CLI is not a command to judge.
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
    let remote_text = judged_git(&repo, &repo_key, &["remote", "-v"], gate).map_err(step_error)?;
    let named = pick_named_github_remote(&remote_text).ok_or_else(|| {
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
        owns_worktree: false,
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
    let mut refuse_sparse = |args: &[&str]| -> Result<(), CommandError> {
        Err(CommandError::plain(format!(
            "pull-request worktrees are full checkouts; refused git {}",
            args.join(" ")
        )))
    };
    let created = match add_worktree_configured(
        &repo_key,
        &target,
        new_branch,
        start,
        false,
        cow_caches,
        run_hooks,
        // A PR worktree is a review checkout: no DevMap seeding, as before the
        // engine took a mode.
        DevmapMode::None,
        None,
        &mut refuse_sparse,
    ) {
        // Only an add that returned is this call's worktree. A failed add
        // removes nothing: git cleans up its own failed add, and a directory
        // found at the target (planted after the check, or made by another
        // process) is never this call's to delete.
        Ok(created) => {
            attempt.owns_worktree = true;
            created
        }
        Err(error) => return Err(rollback(attempt, PrWorktreeError::Command(error), gate)),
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
        &["update-ref", &branch_ref, &oid, ABSENT_OID],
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
                    "The worktree for {branch} is registered at {} but its directory is gone; \
                     run `git worktree prune`, then open the pull request again",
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
    let pull = format!("pull/{number}/head");
    match judged_git_network(
        cwd,
        repo_key,
        &["fetch", "--no-tags", "--", remote_name, &pull],
        gate,
    ) {
        Err(StepError::Gate(message)) => Err(PrWorktreeError::Command(CommandError::plain(message))),
        Err(StepError::Git(error)) => Ok(Some(format!(
            "Could not fetch the pull request head, so the branch was not updated: {}",
            bounded_error(error.message().to_string())
        ))),
        Ok(_) => match judged_git(cwd, repo_key, &["merge", "--ff-only", "FETCH_HEAD"], gate) {
            Err(StepError::Gate(message)) => {
                Err(PrWorktreeError::Command(CommandError::plain(message)))
            }
            Err(StepError::Git(error)) => Ok(Some(format!(
                "The local branch cannot fast-forward to the pull request head and was left as it is: {}",
                bounded_error(error.message().to_string())
            ))),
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
        &[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--",
            remote_name,
            &spec,
        ],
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
    gate(repo_key, &refs)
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
    let text = judged_git(repo, repo_key, &["rev-parse", branch_ref], gate).map_err(step_error)?;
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
        &["for-each-ref", "--format=%(refname)", spec],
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
        &["for-each-ref", "--format=%(objectname)", spec],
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
    args: &[&str],
    gate: Gate<'_>,
) -> Result<String, StepError> {
    judged(cwd, repo_key, args, gate, git_text)
}

/// [`judged_git`] under the network timeout, for the commands that talk to
/// the remote.
fn judged_git_network(
    cwd: &Path,
    repo_key: &str,
    args: &[&str],
    gate: Gate<'_>,
) -> Result<String, StepError> {
    judged(cwd, repo_key, args, gate, git_text_network)
}

fn judged(
    cwd: &Path,
    repo_key: &str,
    args: &[&str],
    gate: Gate<'_>,
    run: fn(&Path, &[&str]) -> Result<String, CommandError>,
) -> Result<String, StepError> {
    let mut owned = Vec::with_capacity(args.len() + 1);
    owned.push("git".to_string());
    owned.extend(args.iter().copied().map(str::to_string));
    let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
    gate(repo_key, &refs).map_err(StepError::Gate)?;
    run(cwd, args).map_err(StepError::Git)
}

fn judge(repo_key: &str, argv: &[String], gate: Gate<'_>) -> Result<(), PrWorktreeError> {
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    gate(repo_key, &refs).map_err(|message| PrWorktreeError::Command(CommandError::plain(message)))
}

fn run_git(cwd: &Path, argv: &[String]) {
    let args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    let _ = git_text(cwd, &args);
}

/// Deletes `spec` when it is present. A refused gate returns the refusal and
/// does not spawn the deleting git. A git failure after an allowed gate is
/// ignored: the caller decides whether that refusal fails the open.
fn delete_ref(
    repo: &Path,
    repo_key: &str,
    spec: &str,
    delete_args: &[&str],
    gate: Gate<'_>,
) -> Result<(), String> {
    match judged_git(
        repo,
        repo_key,
        &["for-each-ref", "--format=%(refname)", spec],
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
        &["update-ref", "-d", &attempt.staging],
        gate,
    )
    .map_err(|message| PrWorktreeError::Command(CommandError::plain(message)))
}

/// Removes what this call made and nothing else: a worktree whose add
/// returned (never a directory it merely found), the branch it created while
/// that branch still points at its own staging commit and no worktree holds
/// it, and its own staging ref.
fn rollback(attempt: &Attempt, origin: PrWorktreeError, gate: Gate<'_>) -> PrWorktreeError {
    if attempt.owns_worktree {
        let remove = remove_worktree_argv(&attempt.target, true);
        if let Err(error) = judge(&attempt.repo_key, &remove, gate) {
            return cleanup_refused(origin, error_text(&error));
        }
        run_git(&attempt.repo, &remove);
        let prune = prune_worktree_argv();
        if let Err(error) = judge(&attempt.repo_key, &prune, gate) {
            return cleanup_refused(origin, error_text(&error));
        }
        run_git(&attempt.repo, &prune);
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
                    &["branch", "-D", &attempt.branch],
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

/// Hard ceiling on pull request refs fetched and clustered in one on-demand run.
/// Prevents unbounded wildcard fetches from exhausting Git spawn budgets or memory.
pub const MAX_PR_BATCH_SIZE: usize = 250;

/// Namespace prefix for temporary on-demand batch PR staging refs.
/// Deliberately outside [`crate::graph::ref_scope::NAMED_REF_PATTERNS`] so
/// `RefScope::Named` graph walks and decoration listings stay clean.
pub const PR_TMP_REF_PREFIX: &str = "refs/waylode/pr-tmp";

/// Maximum diff bytes piped into a single `git patch-id --stable` invocation.
const PATCH_ID_STDIN_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// Maximum length of a caller-supplied batch `run_id`.
const MAX_BATCH_RUN_ID_LEN: usize = 64;

/// One pull request included in a duplicate cluster or unique result set.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrClusterMember {
    pub number: u64,
    pub head_oid: String,
    pub merge_base_oid: String,
    pub staging_ref: String,
}

/// Two or more pull requests sharing an identical canonical `git patch-id --stable` digest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrDuplicateCluster {
    pub patch_id: String,
    pub pull_requests: Vec<PrClusterMember>,
}

/// A requested pull request that could not be assigned a patch ID.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrClusterSkipped {
    pub number: u64,
    pub reason: String,
}

/// Result of an on-demand batch PR ref fetch and stateless in-memory clustering run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrClusterReport {
    pub run_id: String,
    pub remote_name: String,
    pub base_ref: String,
    pub base_oid: String,
    pub fetched_from_remote: bool,
    pub refs_retained: bool,
    pub total_requested: usize,
    pub total_analyzed: usize,
    pub duplicate_clusters: Vec<PrDuplicateCluster>,
    pub unique_pull_requests: Vec<PrClusterMember>,
    pub skipped: Vec<PrClusterSkipped>,
}

/// Input parameters for [`cluster_pull_request_duplicates`].
#[derive(Debug, Clone)]
pub struct PrClusterRequest {
    pub remote_name: Option<String>,
    pub base_ref: Option<String>,
    pub pr_numbers: Vec<u64>,
    pub retain_refs: bool,
    pub run_id: Option<String>,
    pub offline_only: bool,
}

fn next_batch_run_id() -> String {
    static NEXT_RUN: AtomicU64 = AtomicU64::new(0);
    format!(
        "p{}-{}",
        std::process::id(),
        NEXT_RUN.fetch_add(1, Ordering::Relaxed)
    )
}

fn validate_batch_run_id(run_id: &str) -> Result<(), CommandError> {
    if run_id.is_empty() || run_id.len() > MAX_BATCH_RUN_ID_LEN {
        return Err(
            format!("Invalid batch run_id: must be 1..={MAX_BATCH_RUN_ID_LEN} characters").into(),
        );
    }
    if run_id.starts_with('.') || run_id.starts_with('-') || run_id.contains("..") {
        return Err(format!("Invalid batch run_id {run_id:?}").into());
    }
    if !run_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
    {
        return Err(format!(
            "Invalid batch run_id {run_id:?}: only ASCII letters, digits, '.', '_', and '-' are allowed"
        )
        .into());
    }
    validate_ref_name(&format!("{PR_TMP_REF_PREFIX}/{run_id}/1"))?;
    Ok(())
}

/// Builds batch fetch refspecs mapping each PR head ref on `forge` onto
/// `refs/waylode/pr-tmp/<run_id>/<number>`.
pub fn build_batch_pr_refspecs(
    forge: ForgeKind,
    run_id: &str,
    pr_numbers: &[u64],
) -> Result<Vec<String>, CommandError> {
    validate_batch_run_id(run_id)?;
    if pr_numbers.is_empty() {
        return Err("At least one pull request number is required".into());
    }
    if pr_numbers.len() > MAX_PR_BATCH_SIZE {
        return Err(format!(
            "Batch size {} exceeds maximum of {MAX_PR_BATCH_SIZE} pull requests per run",
            pr_numbers.len()
        )
        .into());
    }
    let mut specs = Vec::with_capacity(pr_numbers.len());
    for &number in pr_numbers {
        if number == 0 {
            return Err("Invalid pull request number: 0".into());
        }
        let src = forge.pr_head_ref(number);
        let dst = format!("{PR_TMP_REF_PREFIX}/{run_id}/{number}");
        specs.push(format!("+{src}:{dst}"));
    }
    Ok(specs)
}

/// Fetches a batch of pull request heads in one `git fetch --no-tags --no-write-fetch-head`
/// call via [`git_text_network`] under [`repo_mutation_lock`].
pub fn fetch_pr_batch_refs(
    repo: &Path,
    remote_name: &str,
    forge: ForgeKind,
    run_id: &str,
    pr_numbers: &[u64],
) -> Result<(), CommandError> {
    if remote_name.is_empty()
        || remote_name.starts_with('-')
        || remote_name
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(
            format!("The remote name {remote_name:?} cannot be fetched from safely").into(),
        );
    }
    let specs = build_batch_pr_refspecs(forge, run_id, pr_numbers)?;
    let mut args: Vec<&str> = Vec::with_capacity(specs.len() + 5);
    args.push("fetch");
    args.push("--no-tags");
    args.push("--no-write-fetch-head");
    args.push("--");
    args.push(remote_name);
    args.extend(specs.iter().map(String::as_str));

    let lock = repo_mutation_lock(repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    git_text_network(repo, &args)?;
    Ok(())
}

/// Deletes all temporary staging refs under `refs/waylode/pr-tmp/<run_id>/`
/// in one `git update-ref --stdin` transaction under [`repo_mutation_lock`].
pub fn cleanup_pr_batch_refs(repo: &Path, run_id: &str) -> Result<usize, CommandError> {
    validate_batch_run_id(run_id)?;
    let prefix = format!("{PR_TMP_REF_PREFIX}/{run_id}/");
    let lock = repo_mutation_lock(repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let listed = git_text(repo, &["for-each-ref", "--format=%(refname)", &prefix])?;
    let refs: Vec<&str> = listed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && line.starts_with(&prefix))
        .collect();
    if refs.is_empty() {
        return Ok(0);
    }
    let mut stdin = String::new();
    for r in &refs {
        stdin.push_str("delete ");
        stdin.push_str(r);
        stdin.push('\n');
    }
    let run = git_captured_with_stdin(repo, &["update-ref", "--stdin"], stdin.as_bytes())?
        .require_complete("git update-ref --stdin")?;
    if !run.success {
        return Err(format!(
            "Could not clean up temporary PR refs under {prefix}: {}",
            bounded_error(String::from_utf8_lossy(&run.stderr).trim().to_string())
        )
        .into());
    }
    Ok(refs.len())
}

/// RAII cleanup guard that deletes all temporary staging refs under
/// `refs/waylode/pr-tmp/<run_id>/` on drop unless explicitly disarmed.
struct BatchRefCleanupGuard<'a> {
    repo: &'a Path,
    run_id: String,
    armed: bool,
}

impl<'a> BatchRefCleanupGuard<'a> {
    fn new(repo: &'a Path, run_id: &str, armed: bool) -> Self {
        Self {
            repo,
            run_id: run_id.to_string(),
            armed,
        }
    }

    fn arm(&mut self) {
        self.armed = true;
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    fn cleanup_now(&mut self) -> Result<usize, CommandError> {
        if !self.armed {
            return Ok(0);
        }
        self.armed = false;
        cleanup_pr_batch_refs(self.repo, &self.run_id)
    }
}

impl Drop for BatchRefCleanupGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = cleanup_pr_batch_refs(self.repo, &self.run_id);
        }
    }
}

fn read_batch_staging_refs(
    repo: &Path,
    run_id: &str,
) -> Result<HashMap<u64, String>, CommandError> {
    let prefix = format!("{PR_TMP_REF_PREFIX}/{run_id}/");
    let listed = git_text(
        repo,
        &["for-each-ref", "--format=%(refname) %(objectname)", &prefix],
    )?;
    let mut map = HashMap::new();
    for line in listed.lines() {
        let mut parts = line.split_whitespace();
        let (Some(refname), Some(oid)) = (parts.next(), parts.next()) else {
            continue;
        };
        if let Some(num_str) = refname.strip_prefix(&prefix) {
            if let Ok(number) = num_str.parse::<u64>() {
                map.insert(number, oid.to_string());
            }
        }
    }
    Ok(map)
}

fn resolve_batch_remote(
    repo: &Path,
    requested_remote: Option<&str>,
) -> Result<(String, ForgeKind), CommandError> {
    let remote_v = git_text(repo, &["remote", "-v"])?;
    let extra_hosts = configured_self_hosted_gitlab_hosts();

    if let Some(name) = requested_remote {
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('-')
            || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(format!("The remote name {name:?} cannot be fetched from safely").into());
        }
        let mut matched_url: Option<&str> = None;
        for line in remote_v.lines() {
            let mut parts = line.split_whitespace();
            let (Some(rname), Some(url)) = (parts.next(), parts.next()) else {
                continue;
            };
            if matches!(parts.next(), Some("(push)")) {
                continue;
            }
            if rname == trimmed {
                matched_url = Some(url);
                break;
            }
        }
        let url = matched_url.ok_or_else(|| {
            CommandError::plain(format!("Git remote {trimmed:?} is not configured"))
        })?;
        let forge = classify_remote_url(url, &extra_hosts)
            .map(|r| r.kind)
            .unwrap_or(ForgeKind::GitHub);
        return Ok((trimmed.to_string(), forge));
    }

    if let Some(named) = pick_forge_remote(&remote_v, &extra_hosts) {
        return Ok((named.remote_name, named.repo.kind));
    }

    // Fallback for local bare remotes or custom enterprise URLs not recognized by host rules.
    let mut origin: Option<String> = None;
    let mut first: Option<String> = None;
    for line in remote_v.lines() {
        let mut parts = line.split_whitespace();
        let (Some(rname), Some(_url)) = (parts.next(), parts.next()) else {
            continue;
        };
        if matches!(parts.next(), Some("(push)")) {
            continue;
        }
        if rname == "origin" {
            origin = Some(rname.to_string());
            break;
        }
        if first.is_none() {
            first = Some(rname.to_string());
        }
    }
    let fallback = origin
        .or(first)
        .ok_or_else(|| CommandError::plain("No Git remote configured"))?;
    Ok((fallback, ForgeKind::GitHub))
}

fn flush_patch_id_batch(
    repo: &Path,
    stdin_buf: &mut Vec<u8>,
    patch_ids: &mut HashMap<u64, String>,
) -> Result<(), CommandError> {
    if stdin_buf.is_empty() {
        return Ok(());
    }
    let run = git_captured_with_stdin(repo, &["patch-id", "--stable"], stdin_buf)?
        .require_complete("git patch-id")?;
    if !run.success {
        return Err(format!(
            "git patch-id --stable failed: {}",
            bounded_error(String::from_utf8_lossy(&run.stderr).trim().to_string())
        )
        .into());
    }
    for line in String::from_utf8_lossy(&run.stdout).lines() {
        let mut fields = line.split_whitespace();
        let (Some(patch_id), Some(tag)) = (fields.next(), fields.next()) else {
            continue;
        };
        if let Ok(number) = u64::from_str_radix(tag, 16) {
            patch_ids.insert(number, patch_id.to_string());
        }
    }
    stdin_buf.clear();
    Ok(())
}

/// Fetches a bounded batch of pull request refs (unless already present locally under `run_id`)
/// and groups exact duplicate pull requests in memory using canonical `git patch-id --stable`.
///
/// Zero remote writes, zero SQLite schemas, zero background timers, and zero persistent cache files.
/// Temporary staging refs live under `refs/waylode/pr-tmp/<run_id>/`, which is outside
/// `RefScope::Named`, and are automatically cleaned up on error or when `retain_refs` is `false`.
pub fn cluster_pull_request_duplicates(
    repo_path: &str,
    req: PrClusterRequest,
) -> Result<PrClusterReport, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;

    if req.pr_numbers.is_empty() {
        return Err("At least one pull request number is required".into());
    }
    let mut deduped = BTreeSet::new();
    for number in req.pr_numbers {
        if number == 0 {
            return Err("Invalid pull request number: 0".into());
        }
        deduped.insert(number);
    }
    let pr_numbers: Vec<u64> = deduped.into_iter().collect();
    if pr_numbers.len() > MAX_PR_BATCH_SIZE {
        return Err(format!(
            "Batch size {} exceeds maximum of {MAX_PR_BATCH_SIZE} pull requests per run",
            pr_numbers.len()
        )
        .into());
    }

    let run_id = match req.run_id {
        Some(ref id) => {
            validate_batch_run_id(id)?;
            id.clone()
        }
        None => next_batch_run_id(),
    };

    let base_ref = req
        .base_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("HEAD")
        .to_string();
    if base_ref.starts_with('-') || base_ref.chars().any(|c| c.is_control()) {
        return Err(format!("Invalid base ref {base_ref:?}").into());
    }

    let base_verify = format!("{base_ref}^{{commit}}");
    let base_run = git_captured(&repo, &["rev-parse", "--verify", &base_verify])?
        .require_complete("git rev-parse")?;
    if !base_run.success {
        return Err(format!(
            "Could not resolve base ref {base_ref:?}: {}",
            bounded_error(String::from_utf8_lossy(&base_run.stderr).trim().to_string())
        )
        .into());
    }
    let base_oid = String::from_utf8_lossy(&base_run.stdout).trim().to_string();

    let existing = read_batch_staging_refs(&repo, &run_id)?;
    let missing: Vec<u64> = pr_numbers
        .iter()
        .copied()
        .filter(|n| !existing.contains_key(n))
        .collect();

    let mut cleanup_guard = BatchRefCleanupGuard::new(&repo, &run_id, false);
    let (remote_name, fetched_from_remote, staging_map) = if missing.is_empty() {
        let rname = req
            .remote_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("offline")
            .to_string();
        (rname, false, existing)
    } else {
        if req.offline_only {
            return Err(format!(
                "Offline clustering requested, but {} pull request ref(s) are not present locally under {PR_TMP_REF_PREFIX}/{run_id}",
                missing.len()
            )
            .into());
        }
        let (rname, forge_kind) = resolve_batch_remote(&repo, req.remote_name.as_deref())?;
        // Arm before fetching so any partial fetch, error, or cancellation cleans up all staging refs.
        cleanup_guard.arm();
        fetch_pr_batch_refs(&repo, &rname, forge_kind, &run_id, &missing)?;
        let refreshed = read_batch_staging_refs(&repo, &run_id)?;
        (rname, true, refreshed)
    };

    let mut analyzed: BTreeMap<u64, PrClusterMember> = BTreeMap::new();
    let mut skipped: Vec<PrClusterSkipped> = Vec::new();
    let mut stdin_buf: Vec<u8> = Vec::new();
    let mut patch_ids: HashMap<u64, String> = HashMap::new();

    for &number in &pr_numbers {
        let Some(head_oid) = staging_map.get(&number) else {
            skipped.push(PrClusterSkipped {
                number,
                reason: "ref_not_found".to_string(),
            });
            continue;
        };

        let mb_run = git_captured(&repo, &["merge-base", &base_oid, head_oid])?
            .require_complete("git merge-base")?;
        let merge_base_oid = String::from_utf8_lossy(&mb_run.stdout).trim().to_string();
        if !mb_run.success || merge_base_oid.is_empty() {
            skipped.push(PrClusterSkipped {
                number,
                reason: "no_merge_base".to_string(),
            });
            continue;
        }

        let diff_run = git_captured(
            &repo,
            &[
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                &merge_base_oid,
                head_oid,
                "--",
            ],
        )?
        .require_complete("git diff")?;
        if !diff_run.success {
            return Err(format!(
                "git diff failed for PR #{number}: {}",
                bounded_error(String::from_utf8_lossy(&diff_run.stderr).trim().to_string())
            )
            .into());
        }
        if diff_run.stdout.is_empty() {
            skipped.push(PrClusterSkipped {
                number,
                reason: "empty_diff".to_string(),
            });
            continue;
        }

        analyzed.insert(
            number,
            PrClusterMember {
                number,
                head_oid: head_oid.clone(),
                merge_base_oid,
                staging_ref: format!("{PR_TMP_REF_PREFIX}/{run_id}/{number}"),
            },
        );

        let header = format!("commit {number:040x}\n");
        if !stdin_buf.is_empty()
            && stdin_buf.len() + header.len() + diff_run.stdout.len() + 1
                > PATCH_ID_STDIN_CHUNK_BYTES
        {
            flush_patch_id_batch(&repo, &mut stdin_buf, &mut patch_ids)?;
        }
        stdin_buf.extend_from_slice(header.as_bytes());
        stdin_buf.extend_from_slice(&diff_run.stdout);
        if !diff_run.stdout.ends_with(b"\n") {
            stdin_buf.push(b'\n');
        }
    }

    flush_patch_id_batch(&repo, &mut stdin_buf, &mut patch_ids)?;

    let mut groups: BTreeMap<String, Vec<PrClusterMember>> = BTreeMap::new();
    let mut total_analyzed = 0usize;
    for (number, member) in analyzed {
        if let Some(patch_id) = patch_ids.remove(&number) {
            total_analyzed += 1;
            groups.entry(patch_id).or_default().push(member);
        } else {
            skipped.push(PrClusterSkipped {
                number,
                reason: "empty_patch_id".to_string(),
            });
        }
    }

    let mut duplicate_clusters: Vec<PrDuplicateCluster> = Vec::new();
    let mut unique_pull_requests: Vec<PrClusterMember> = Vec::new();
    for (patch_id, members) in groups {
        if members.len() >= 2 {
            duplicate_clusters.push(PrDuplicateCluster {
                patch_id,
                pull_requests: members,
            });
        } else if let Some(member) = members.into_iter().next() {
            unique_pull_requests.push(member);
        }
    }

    duplicate_clusters.sort_by_key(|c| {
        (
            Reverse(c.pull_requests.len()),
            c.pull_requests.first().map_or(u64::MAX, |m| m.number),
        )
    });
    unique_pull_requests.sort_by_key(|m| m.number);
    skipped.sort_by_key(|s| s.number);

    if req.retain_refs {
        cleanup_guard.disarm();
    } else {
        // Also clean up if refs were already present locally and caller asked not to retain them.
        cleanup_guard.arm();
        cleanup_guard.cleanup_now()?;
    }

    Ok(PrClusterReport {
        run_id,
        remote_name,
        base_ref,
        base_oid,
        fetched_from_remote,
        refs_retained: req.retain_refs,
        total_requested: pr_numbers.len(),
        total_analyzed,
        duplicate_clusters,
        unique_pull_requests,
        skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let gate = |_: &str, _: &[&str]| {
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
            let gate = |_: &str, _: &[&str]| {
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
    fn real_gate(repo: &str, argv: &[&str]) -> Result<(), String> {
        crate::harness::guard_command(repo, argv).map(|_| ())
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
                let gate = |repo: &str, argv: &[&str]| {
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
                let gate = |repo: &str, argv: &[&str]| {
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
                let gate = move |repo: &str, argv: &[&str]| {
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
                let planted = target.clone();
                let gate = move |repo: &str, argv: &[&str]| {
                    let adding = argv.first() == Some(&"git")
                        && argv.get(1) == Some(&"worktree")
                        && argv.contains(&"add");
                    if adding && !planted.exists() {
                        std::fs::create_dir_all(&planted).unwrap();
                        std::fs::write(planted.join("keep-me"), "user work").unwrap();
                    }
                    real_gate(repo, argv)
                };
                let result = open_pull_request_worktree(&case.repo_s, 7, false, false, &gate);
                assert!(result.is_err(), "git cannot add into a populated directory");
                assert!(
                    target.join("keep-me").is_file(),
                    "rollback deleted {} which this call did not create",
                    target.display()
                );
                assert!(ref_absent(&case.repo, "refs/heads/pr/7"));
                assert!(staging_refs(&case.repo).is_empty());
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
        use std::sync::atomic::AtomicBool;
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
                let allow_all = |_: &str, _: &[&str]| -> Result<(), String> { Ok(()) };
                let first = std::thread::scope(|scope| {
                    let gate = |repo: &str, argv: &[&str]| {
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
                assert!(refusal.message.contains("prune"), "{}", refusal.message);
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
                let gate = |repo: &str, argv: &[&str]| {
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

    fn batch_tmp_refs(repo: &Path) -> Vec<String> {
        git_text(
            repo,
            &[
                "for-each-ref",
                "--format=%(refname)",
                &format!("{PR_TMP_REF_PREFIX}/"),
            ],
        )
        .unwrap()
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
    }

    /// Creates a bare upstream repository with `pr_specs` commits published under
    /// `refs/pull/<number>/head` and a local working repo with `origin` pointing at it.
    fn make_batch_pr_fixture(
        pr_specs: &[(u64, &str, &str, &str)],
    ) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let bare = dir.path().join("upstream.git");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&work).unwrap();

        crate::test_support::git_in(&bare, &["init", "--bare", "-q", "-b", "main"]);
        crate::test_support::git_in(&work, &["init", "-q", "-b", "main"]);
        std::fs::write(work.join("base.txt"), "base line\n").unwrap();
        crate::test_support::git_in(&work, &["add", "base.txt"]);
        crate::test_support::git_in(&work, &["commit", "-q", "-m", "initial base"]);
        crate::test_support::git_in(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
        crate::test_support::git_in(&work, &["push", "-q", "origin", "main"]);
        let base_oid = git_text(&work, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Create each PR commit off `base_oid` and publish as `refs/pull/<n>/head` on bare.
        for &(number, filename, content, message) in pr_specs {
            crate::test_support::git_in(&work, &["checkout", "-q", "--detach", &base_oid]);
            if !filename.is_empty() {
                std::fs::write(work.join(filename), content).unwrap();
                crate::test_support::git_in(&work, &["add", filename]);
                crate::test_support::git_in(&work, &["commit", "-q", "-m", message]);
            } else {
                crate::test_support::git_in(
                    &work,
                    &["commit", "-q", "--allow-empty", "-m", message],
                );
            }
            let pr_oid = git_text(&work, &["rev-parse", "HEAD"])
                .unwrap()
                .trim()
                .to_string();
            crate::test_support::git_in(
                &work,
                &[
                    "push",
                    "-q",
                    "origin",
                    &format!("{pr_oid}:refs/pull/{number}/head"),
                ],
            );
        }

        crate::test_support::git_in(&work, &["checkout", "-q", "main"]);
        (dir, bare, work)
    }

    #[test]
    fn build_batch_pr_refspecs_supports_github_gitlab_and_bitbucket() {
        let gh = build_batch_pr_refspecs(ForgeKind::GitHub, "run1", &[1, 42]).unwrap();
        assert_eq!(
            gh,
            vec![
                "+refs/pull/1/head:refs/waylode/pr-tmp/run1/1",
                "+refs/pull/42/head:refs/waylode/pr-tmp/run1/42",
            ]
        );
        let gl = build_batch_pr_refspecs(ForgeKind::GitLab, "run1", &[7]).unwrap();
        assert_eq!(
            gl,
            vec!["+refs/merge-requests/7/head:refs/waylode/pr-tmp/run1/7"]
        );
        let bb = build_batch_pr_refspecs(ForgeKind::Bitbucket, "run1", &[9]).unwrap();
        assert_eq!(
            bb,
            vec!["+refs/pull-requests/9/from:refs/waylode/pr-tmp/run1/9"]
        );
    }

    #[test]
    fn batch_fetch_over_50_prs_clusters_duplicates_without_touching_fetch_head_or_remotes() {
        // 55 PRs:
        // - PRs 1, 2, 3 share identical patch (different commit messages -> different commit SHAs)
        // - PRs 10, 20 share another identical patch
        // - PR 55 has an empty diff (skipped)
        // - Remaining 49 PRs are unique
        let mut owned_specs: Vec<(u64, String, String, String)> = Vec::new();
        for n in 1..=55u64 {
            match n {
                1 | 2 | 3 => owned_specs.push((
                    n,
                    "fix.txt".into(),
                    "duplicate patch alpha\n".into(),
                    format!("alpha submission #{n}"),
                )),
                10 | 20 => owned_specs.push((
                    n,
                    "beta.txt".into(),
                    "duplicate patch beta\n".into(),
                    format!("beta submission #{n}"),
                )),
                55 => owned_specs.push((n, String::new(), String::new(), "empty pr".into())),
                _ => owned_specs.push((
                    n,
                    format!("unique_{n}.txt"),
                    format!("unique change {n}\n"),
                    format!("unique pr #{n}"),
                )),
            }
        }
        let borrowed: Vec<(u64, &str, &str, &str)> = owned_specs
            .iter()
            .map(|(n, f, c, m)| (*n, f.as_str(), c.as_str(), m.as_str()))
            .collect();
        let (_dir, _bare, work) = make_batch_pr_fixture(&borrowed);

        // Plant a sentinel FETCH_HEAD and record refs/remotes/* before the batch run.
        let fetch_head_path = work.join(".git").join("FETCH_HEAD");
        let sentinel =
            "0000000000000000000000000000000000000000\tnot-for-merge\tbranch 'sentinel'\n";
        std::fs::write(&fetch_head_path, sentinel).unwrap();
        let remotes_before = git_text(
            &work,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/remotes/",
            ],
        )
        .unwrap();

        let report = cluster_pull_request_duplicates(
            work.to_str().unwrap(),
            PrClusterRequest {
                remote_name: Some("origin".into()),
                base_ref: Some("main".into()),
                pr_numbers: (1..=55).collect(),
                retain_refs: false,
                run_id: None,
                offline_only: false,
            },
        )
        .expect("batch clustering over 55 PRs succeeds");

        assert!(report.fetched_from_remote);
        assert!(!report.refs_retained);
        assert_eq!(report.total_requested, 55);
        assert_eq!(report.total_analyzed, 54);
        assert_eq!(report.duplicate_clusters.len(), 2);
        assert_eq!(
            report.duplicate_clusters[0]
                .pull_requests
                .iter()
                .map(|m| m.number)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(
            report.duplicate_clusters[1]
                .pull_requests
                .iter()
                .map(|m| m.number)
                .collect::<Vec<_>>(),
            vec![10, 20]
        );
        assert_eq!(report.unique_pull_requests.len(), 49);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].number, 55);
        assert_eq!(report.skipped[0].reason, "empty_diff");

        // FETCH_HEAD and refs/remotes/* must be untouched.
        assert_eq!(std::fs::read_to_string(&fetch_head_path).unwrap(), sentinel);
        let remotes_after = git_text(
            &work,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/remotes/",
            ],
        )
        .unwrap();
        assert_eq!(remotes_after, remotes_before);

        // Temporary staging refs must be cleaned up when retain_refs is false.
        assert!(batch_tmp_refs(&work).is_empty());
    }

    #[test]
    fn batch_cluster_retains_refs_for_offline_reuse_and_keeps_ref_scope_named_clean() {
        let (_dir, _bare, work) = make_batch_pr_fixture(&[
            (4, "dup.txt", "same fix\n", "pr 4"),
            (5, "dup.txt", "same fix\n", "pr 5"),
            (6, "solo.txt", "solo fix\n", "pr 6"),
        ]);

        let named_commits_before = {
            let mut args = vec!["log", "--format=%H"];
            args.extend_from_slice(crate::graph::ref_scope::history_rev_args(
                crate::graph::ref_scope::RefScope::Named,
            ));
            git_text(&work, &args).unwrap()
        };

        // Run 1: fetch and retain staging refs.
        let retained = cluster_pull_request_duplicates(
            work.to_str().unwrap(),
            PrClusterRequest {
                remote_name: Some("origin".into()),
                base_ref: Some("main".into()),
                pr_numbers: vec![4, 5, 6],
                retain_refs: true,
                run_id: Some("session-offline-1".into()),
                offline_only: false,
            },
        )
        .expect("retained clustering succeeds");

        assert!(retained.fetched_from_remote);
        assert!(retained.refs_retained);
        assert_eq!(retained.duplicate_clusters.len(), 1);
        assert_eq!(batch_tmp_refs(&work).len(), 3);

        // Verify RefScope::Named stays completely clean WHILE staging refs are present.
        for member in &retained.duplicate_clusters[0].pull_requests {
            assert!(!crate::graph::ref_scope::is_named_ref(&member.staging_ref));
        }
        let mut dec_args = vec!["for-each-ref", "--format=%(refname)"];
        dec_args.extend_from_slice(crate::graph::ref_scope::decoration_patterns(
            crate::graph::ref_scope::RefScope::Named,
        ));
        let named_refs_during = git_text(&work, &dec_args).unwrap();
        assert!(
            !named_refs_during.contains(PR_TMP_REF_PREFIX),
            "RefScope::Named leaked temporary PR refs: {named_refs_during}"
        );
        let named_commits_during = {
            let mut args = vec!["log", "--format=%H"];
            args.extend_from_slice(crate::graph::ref_scope::history_rev_args(
                crate::graph::ref_scope::RefScope::Named,
            ));
            git_text(&work, &args).unwrap()
        };
        assert_eq!(named_commits_during, named_commits_before);

        // Remove the remote completely so any network/remote fetch would fail.
        git_text(&work, &["remote", "remove", "origin"]).unwrap();

        // Run 2: offline-only re-run reuses the retained local refs and cleans them up.
        let offline = cluster_pull_request_duplicates(
            work.to_str().unwrap(),
            PrClusterRequest {
                remote_name: None,
                base_ref: Some("main".into()),
                pr_numbers: vec![4, 5, 6],
                retain_refs: false,
                run_id: Some("session-offline-1".into()),
                offline_only: true,
            },
        )
        .expect("offline re-run succeeds with zero remote access");

        assert!(!offline.fetched_from_remote);
        assert!(!offline.refs_retained);
        assert_eq!(offline.duplicate_clusters.len(), 1);
        assert_eq!(offline.unique_pull_requests.len(), 1);
        assert!(batch_tmp_refs(&work).is_empty());
    }

    #[test]
    fn batch_cluster_enforces_ceiling_and_cleans_up_on_fetch_error() {
        let (_dir, _bare, work) = make_batch_pr_fixture(&[(1, "a.txt", "a\n", "pr 1")]);

        // Ceiling enforcement (> MAX_PR_BATCH_SIZE).
        let too_many: Vec<u64> = (1..=(MAX_PR_BATCH_SIZE as u64 + 1)).collect();
        let err = cluster_pull_request_duplicates(
            work.to_str().unwrap(),
            PrClusterRequest {
                remote_name: Some("origin".into()),
                base_ref: Some("main".into()),
                pr_numbers: too_many,
                retain_refs: false,
                run_id: None,
                offline_only: false,
            },
        )
        .expect_err("over-ceiling batch must be rejected");
        assert!(err.message().contains("exceeds maximum"));

        // Failed fetch (PR 999 does not exist on remote): must leave zero orphan refs.
        let fetch_err = cluster_pull_request_duplicates(
            work.to_str().unwrap(),
            PrClusterRequest {
                remote_name: Some("origin".into()),
                base_ref: Some("main".into()),
                pr_numbers: vec![1, 999],
                retain_refs: true,
                run_id: Some("fail-cleanup-run".into()),
                offline_only: false,
            },
        )
        .expect_err("missing remote PR ref must fail");
        assert!(!fetch_err.message().is_empty());
        assert!(
            batch_tmp_refs(&work).is_empty(),
            "failed batch fetch left orphan staging refs behind"
        );

        // Offline-only with missing local refs fails without fetching.
        let offline_err = cluster_pull_request_duplicates(
            work.to_str().unwrap(),
            PrClusterRequest {
                remote_name: Some("origin".into()),
                base_ref: Some("main".into()),
                pr_numbers: vec![1],
                retain_refs: false,
                run_id: Some("missing-offline".into()),
                offline_only: true,
            },
        )
        .expect_err("offline_only with absent local refs must fail");
        assert!(offline_err
            .message()
            .contains("Offline clustering requested"));
        assert!(batch_tmp_refs(&work).is_empty());
    }
}
