//! The stash stack: listing it, and applying/popping/dropping entries safely.
//!
//! Before this module the client could only `stash push` and `stash pop`, and
//! `pop` always took entry 0 sight-unseen. That is the wrong shape for a GUI,
//! for two reasons that are the same reason:
//!
//! * **The stack is shared and it moves.** Every worktree of a repository, and
//!   every other client or agent touching it, pushes onto one stack. An index
//!   the user saw thirty seconds ago can now name someone else's work.
//! * **`pop` and `drop` are destructive and index-addressed.** `git stash drop`
//!   refuses an object id — it only takes `stash@{n}` — so an index that has
//!   shifted silently destroys the wrong entry.
//!
//! Every mutating call therefore carries the object id the caller *believed*
//! that index held. Under the repository mutation lock this module re-resolves
//! the index and refuses when the two disagree, so a stale UI can fail loudly
//! but can never discard work the user never looked at. `apply` accepts an
//! object id directly (git allows it there), so it addresses the exact commit
//! and needs no index at all.

use crate::engine::git_cli::{
    git_captured, git_text, git_text_capped, sandbox_join, validate_repo,
};
use crate::engine::git_reader::{literal_pathspec, parse_numstat_files, CompareFiles, DiffPayload};
use crate::engine::git_writer::{repo_mutation_lock, validate_oid};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// The closing sentence of both stale-stack refusals.
pub(crate) const STALE_STACK_HINT: &str = "Refresh the stash list and try again.";

/// A stale-stack refusal, typed where it is written (see `crate::ipc_error`):
/// the panel refreshes on the `StaleStash` kind and never reads the sentence.
fn stale(message: String) -> CommandError {
    CommandError::typed(crate::ipc_error::IpcErrorKind::StaleStash, message)
}

/// Upper bound on entries returned in one listing. A stash stack this deep is
/// already pathological; the bound keeps a runaway `.git` from pulling an
/// unbounded payload through the IPC boundary.
const MAX_STASH_ENTRIES: usize = 500;
const MAX_STASH_LIST_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StashList {
    pub entries: Vec<StashEntry>,
    /// More entries exist, or a byte/record limit prevented a complete read.
    pub truncated: bool,
}

/// One entry on the stash stack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StashEntry {
    /// Position on the stack right now. Valid only until the stack moves,
    /// which is exactly why `oid` travels beside it.
    pub index: usize,
    /// `stash@{n}` — the only spelling `pop` and `drop` accept.
    pub selector: String,
    /// The stash commit. Stable identity, and the guard against a stale index.
    pub oid: String,
    /// Git's own subject line, e.g. `On main: refactor the parser`.
    pub subject: String,
    /// The user's message with git's `On <branch>: ` / `WIP on <branch>: `
    /// prefix removed, or the whole subject when it carries no prefix.
    pub message: String,
    /// Branch the stash was taken on, when the subject records one.
    pub branch: Option<String>,
    /// Author timestamp, seconds since the epoch.
    pub timestamp: i64,
}

/// What to do with an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StashAction {
    /// Restore the entry's changes and leave it on the stack.
    Apply,
    /// Restore the entry's changes and remove it from the stack.
    Pop,
    /// Remove the entry without restoring anything. Destructive.
    Drop,
}

impl StashAction {
    pub fn label(self) -> &'static str {
        match self {
            StashAction::Apply => "apply",
            StashAction::Pop => "pop",
            StashAction::Drop => "drop",
        }
    }
}

/// Splits git's stash subject into its branch and the human message.
///
/// Git writes `WIP on <branch>: <sha> <subject>` for an automatic message and
/// `On <branch>: <message>` for an explicit one. Anything else is a message in
/// its own right and is returned whole — inventing a branch from an
/// unrecognized shape would attribute a stash to the wrong branch.
fn split_subject(subject: &str) -> (Option<String>, String) {
    for prefix in ["WIP on ", "On "] {
        if let Some(rest) = subject.strip_prefix(prefix) {
            if let Some((branch, message)) = rest.split_once(": ") {
                let branch = branch.trim();
                if !branch.is_empty() {
                    return (Some(branch.to_string()), message.trim().to_string());
                }
            }
        }
    }
    (None, subject.trim().to_string())
}

/// Parses the NUL-separated `stash list` stream into entries.
///
/// The format emits four fields per record and `-z` separates records with NUL
/// as well, so the stream is a flat run of 4-tuples. A trailing partial group
/// (a truncated read) is dropped rather than filled with defaults: half an
/// entry addressed by index is precisely the hazard this module exists to
/// prevent.
fn parse_stash_list(raw: &str) -> StashList {
    let fields: Vec<&str> = raw.split('\0').collect();
    let mut entries = Vec::new();
    let (groups, remainder) = fields.as_chunks::<4>();
    let mut truncated = groups.len() > MAX_STASH_ENTRIES || remainder.iter().any(|s| !s.is_empty());
    for (position, group) in groups.iter().enumerate() {
        if entries.len() >= MAX_STASH_ENTRIES {
            break;
        }
        let (selector, oid, timestamp, subject) = (group[0], group[1], group[2], group[3]);
        let selector = selector.trim();
        let oid = oid.trim();
        if selector.is_empty() || oid.is_empty() {
            truncated = true;
            continue;
        }
        if selector != format!("stash@{{{position}}}") || validate_oid(oid).is_err() {
            truncated = true;
            continue;
        }
        let (branch, message) = split_subject(subject);
        entries.push(StashEntry {
            // Git lists newest first and `stash@{n}` counts the same way, so
            // the position in this stream IS the index. Parsing it out of the
            // selector instead would trust a string git already told us.
            index: position,
            selector: selector.to_string(),
            oid: oid.to_string(),
            subject: subject.trim().to_string(),
            message,
            branch,
            timestamp: timestamp.trim().parse::<i64>().unwrap_or(0),
        });
    }
    StashList { entries, truncated }
}

/// Recorded reason a `stash::apply_oid_with_gate` call did not leave the target
/// worktree with the applied changes.
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub enum StashApplyError {
    /// Applying the stash commit conflicted (or failed), and the target
    /// worktree was reset and cleaned back to an empty porcelain status.
    Conflict(String),
    /// Applying the stash commit failed AND resetting/cleaning the target
    /// worktree failed or left non-empty porcelain status.
    RollbackFailed(String),
    /// Validation, parked-repo refusal, or gate refusal before applying.
    Git(CommandError),
}

impl std::fmt::Display for StashApplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict(msg) | Self::RollbackFailed(msg) => f.write_str(msg),
            Self::Git(err) => f.write_str(err.message()),
        }
    }
}

impl std::error::Error for StashApplyError {}

impl From<CommandError> for StashApplyError {
    fn from(err: CommandError) -> Self {
        Self::Git(err)
    }
}

impl From<StashApplyError> for CommandError {
    fn from(err: StashApplyError) -> Self {
        match err {
            StashApplyError::Git(e) => e,
            other => CommandError::from(other.to_string()),
        }
    }
}

/// Lists the stash stack, newest first.
pub fn list(repo_path: &str) -> Result<StashList, CommandError> {
    let repo = validate_repo(repo_path)?;
    list_in(&repo)
}

/// Records an anonymous `git stash create` commit capturing tracked working-tree
/// and index modifications without touching the working tree, the index, or
/// `refs/stash` (`git stash list` stays unchanged). Returns `Ok(None)` when
/// there are no tracked modifications (or on an unborn branch with no `HEAD`).
pub fn stash_create(repo_path: &str) -> Result<Option<String>, CommandError> {
    let repo = validate_repo(repo_path)?;
    stash_create_in(&repo)
}

/// Gated [`stash_create`] that also refuses when the repository is parked
/// mid-operation (merge, rebase, cherry-pick) so unmerged index state never
/// turns into a confusing snapshot error.
pub(crate) fn stash_create_with_gate(
    repo_path: &str,
    gate: crate::engine::worktree::GitWriteGate<'_>,
) -> Result<Option<String>, CommandError> {
    let repo = validate_repo(repo_path)?;
    if let Some(parked) = crate::engine::repo_op::detect(&repo)? {
        return Err(format!(
            "Cannot snapshot uncommitted changes while a {} is in progress. Finish or abort it first.",
            parked.kind.label()
        )
        .into());
    }
    let lock = repo_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    gate(&["stash", "create"])?;
    stash_create_in(&repo)
}

/// Applies an anonymous or stack stash commit `oid` into `worktree_path` with
/// `--index` preserved; on conflict, resets and cleans `worktree_path` back to
/// an empty porcelain status before returning an error.
pub fn apply_oid(worktree_path: &str, oid: &str) -> Result<(), CommandError> {
    apply_oid_with_gate(worktree_path, oid, &mut |_| Ok(())).map_err(Into::into)
}

/// Gated variant of [`apply_oid`]. Every git write (`stash apply`, and any
/// conflict rollback `reset --hard HEAD` + `clean -fd`) passes through `gate`.
pub(crate) fn apply_oid_with_gate(
    worktree_path: &str,
    oid: &str,
    mut gate: crate::engine::worktree::GitWriteGate<'_>,
) -> Result<(), StashApplyError> {
    let worktree = validate_repo(worktree_path)?;
    validate_oid(oid)?;
    if let Some(parked) = crate::engine::repo_op::detect(&worktree)? {
        return Err(StashApplyError::Git(
            format!(
                "Cannot apply stash changes while a {} is in progress. Finish or abort it first.",
                parked.kind.label()
            )
            .into(),
        ));
    }
    let lock = repo_mutation_lock(&worktree);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    gate(&["stash", "apply", "--index", oid])?;
    match git_text(&worktree, &["stash", "apply", "--index", oid]) {
        Ok(_) => Ok(()),
        Err(apply_err) => {
            let rollback_err = rollback_clean_worktree(&worktree, &mut gate);
            if let Err(rb) = rollback_err {
                return Err(StashApplyError::RollbackFailed(format!(
                    "Applying stash {oid} failed ({}); resetting the target worktree also failed ({}).",
                    apply_err.message(),
                    rb.message()
                )));
            }
            Err(StashApplyError::Conflict(format!(
                "Applying uncommitted changes from {oid} conflicted: {}. Target worktree was reset cleanly.",
                apply_err.message()
            )))
        }
    }
}

fn rollback_clean_worktree(
    worktree: &Path,
    gate: &mut dyn FnMut(&[&str]) -> Result<(), CommandError>,
) -> Result<(), CommandError> {
    gate(&["reset", "--hard", "HEAD"])?;
    git_text(worktree, &["reset", "--hard", "HEAD"])?;
    gate(&["clean", "-fd"])?;
    git_text(worktree, &["clean", "-fd"])?;
    let residual = git_text(
        worktree,
        &["status", "--porcelain", "--untracked-files=normal"],
    )?;
    if !residual.trim().is_empty() {
        return Err(format!(
            "target worktree still has residual changes after rollback: {}",
            residual.trim()
        )
        .into());
    }
    Ok(())
}

#[doc(hidden)]
pub fn stash_create_in(repo: &Path) -> Result<Option<String>, CommandError> {
    let head_check =
        crate::engine::git_cli::git_captured(repo, &["rev-parse", "--verify", "-q", "HEAD"])?;
    if !head_check.success {
        return Ok(None);
    }
    let out = git_text(
        repo,
        &[
            "-c",
            "user.name=GitPulse",
            "-c",
            "user.email=gitpulse@local",
            "-c",
            "commit.gpgsign=false",
            "stash",
            "create",
            "gitpulse-op-snapshot",
        ],
    )?;
    let oid = out.trim();
    if oid.is_empty() {
        return Ok(None);
    }
    validate_oid(oid)?;
    Ok(Some(oid.to_string()))
}

fn list_in(repo: &Path) -> Result<StashList, CommandError> {
    let (raw, incomplete) = crate::engine::ref_cache::git_text_capped(
        repo,
        &["refs/stash", "logs/refs/stash"],
        &[
            "stash",
            "list",
            "-z",
            "-n",
            &(MAX_STASH_ENTRIES + 1).to_string(),
            "--format=%gd%x00%H%x00%ct%x00%gs",
        ],
        MAX_STASH_LIST_BYTES,
    )?;
    let mut report = parse_stash_list(&raw);
    report.truncated |= incomplete.is_some();
    Ok(report)
}

/// Renders the diff a stash entry would apply.
///
/// Addressed by object id, so a shifting stack cannot make this show the wrong
/// entry — it is a read, and a read of the wrong thing is still wrong.
pub fn show(repo_path: &str, oid: &str) -> Result<DiffPayload, CommandError> {
    let repo = validate_repo(repo_path)?;
    validate_oid(oid)?;
    // `-u` includes files the stash captured as untracked, which are otherwise
    // invisible in the preview and then appear on apply.
    // Budgeted like every other diff: a stash of a large refactor is the same
    // 40 MB payload a commit diff is, and it lands in the same viewer.
    let (text, incomplete) = git_text_capped(
        repo.as_path(),
        &["stash", "show", "-p", "-u", oid],
        crate::engine::budget::MAX_DIFF_BYTES,
    )?;
    Ok(DiffPayload {
        text: if incomplete.is_some() {
            crate::engine::budget::drop_partial_last_line(text)
        } else {
            text
        },
        truncated: incomplete.is_some(),
        truncation_reason: incomplete.map(|reason| reason.describe()),
    })
}

/// Lists the files changed by a stash entry (including untracked files when
/// captured with `-u`), addressed by object id and capped at
/// [`crate::engine::budget::MAX_COMMIT_NUMSTAT_BYTES`].
pub fn files(repo_path: &str, oid: &str) -> Result<CompareFiles, CommandError> {
    let repo = validate_repo(repo_path)?;
    validate_oid(oid)?;
    let (stdout, cut) = git_text_capped(
        repo.as_path(),
        &["stash", "show", "--numstat", "-z", "-u", oid],
        crate::engine::budget::MAX_COMMIT_NUMSTAT_BYTES,
    )?;
    Ok(CompareFiles {
        files: parse_numstat_files(&stdout),
        truncated: cut.is_some(),
        truncation_reason: cut.map(|reason| reason.describe()),
    })
}

/// Renders the diff of a single file within a stash entry, addressed by object id.
///
/// `git stash show` rejects pathspecs, so this diffs `<oid>^1` against `<oid>`
/// with a literal pathspec for tracked changes; when that returns empty and the
/// stash has a third parent (`<oid>^3`, created by `git stash push -u`), it
/// falls back to `git diff-tree -p --root --no-commit-id <oid>^3` so untracked
/// stashed files remain inspectable past the monolithic 8 MiB cutoff.
pub fn show_file(repo_path: &str, oid: &str, file_path: &str) -> Result<DiffPayload, CommandError> {
    let repo = validate_repo(repo_path)?;
    validate_oid(oid)?;
    let _ = sandbox_join(&repo, file_path)?;
    let pathspec = literal_pathspec(file_path);
    let base = format!("{oid}^1");
    let (mut text, mut incomplete) = git_text_capped(
        repo.as_path(),
        &["diff", &base, oid, "--", &pathspec],
        crate::engine::budget::MAX_DIFF_BYTES,
    )?;
    if text.is_empty() && incomplete.is_none() {
        let untracked_parent = format!("{oid}^3");
        let has_untracked = git_captured(
            repo.as_path(),
            &["rev-parse", "--verify", "-q", &untracked_parent],
        )?;
        if has_untracked.success {
            let (u_text, u_incomplete) = git_text_capped(
                repo.as_path(),
                &[
                    "diff-tree",
                    "-p",
                    "--root",
                    "--no-commit-id",
                    &untracked_parent,
                    "--",
                    &pathspec,
                ],
                crate::engine::budget::MAX_DIFF_BYTES,
            )?;
            text = u_text;
            incomplete = u_incomplete;
        }
    }
    Ok(DiffPayload {
        text: if incomplete.is_some() {
            crate::engine::budget::drop_partial_last_line(text)
        } else {
            text
        },
        truncated: incomplete.is_some(),
        truncation_reason: incomplete.map(|reason| reason.describe()),
    })
}

/// The argv an action would execute against `selector`.
///
/// Shared by the write gate and the executor so the judged line is the run
/// line. `apply` is addressed by object id (git accepts one there) and the
/// index-only verbs by selector, after the selector has been proven to still
/// hold `oid`.
pub fn action_argv<'a>(action: StashAction, selector: &'a str, oid: &'a str) -> Vec<&'a str> {
    match action {
        StashAction::Apply => vec!["git", "stash", "apply", oid],
        StashAction::Pop => vec!["git", "stash", "pop", selector],
        StashAction::Drop => vec!["git", "stash", "drop", selector],
    }
}

/// Applies, pops, or drops the entry at `index`, which the caller asserts
/// currently holds `expected_oid`.
///
/// `judge` sees the exact argv about to run and is called under the repository
/// lock, after the index has been re-verified — so the gate cannot approve a
/// line computed from a stack that has since moved.
pub fn run_action_with<J, V>(
    repo_path: &str,
    action: StashAction,
    index: usize,
    expected_oid: &str,
    judge: J,
) -> Result<(V, String), CommandError>
where
    J: FnOnce(&[&str]) -> Result<V, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    validate_oid(expected_oid)?;
    let lock = repo_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    // Re-read the stack under the lock. Anything the caller believed about it
    // is a claim from before it took the lock.
    let entries = list_in(&repo)?;
    let Some(entry) = entries.entries.iter().find(|e| e.index == index) else {
        return Err(stale(format!(
            "Stash entry {index} no longer exists — the stash stack now holds {} entr{}. \
             {STALE_STACK_HINT}",
            entries.entries.len(),
            if entries.entries.len() == 1 {
                "y"
            } else {
                "ies"
            }
        )));
    };
    if !entry.oid.eq_ignore_ascii_case(expected_oid) {
        // The single failure this module exists to prevent: another worktree,
        // client or agent pushed or dropped a stash, every index shifted, and
        // `drop` would now destroy work the user never saw.
        return Err(stale(format!(
            "Stash entry {index} changed since it was listed — it now holds \"{}\". \
             {STALE_STACK_HINT}",
            entry.subject
        )));
    }

    let argv = action_argv(action, &entry.selector, &entry.oid);
    let verdict = judge(&argv)?;
    let output = match action {
        StashAction::Apply => git_text(repo.as_path(), &argv[1..])?,
        StashAction::Drop => {
            let output = git_text(repo.as_path(), &argv[1..])?;
            verify_dropped_entry(repo.as_path(), action, &entry.oid, &output)?;
            output
        }
        StashAction::Pop => pop_entry(repo.as_path(), index, entry)?,
    };
    Ok((verdict, output))
}

/// `git stash pop`, done as the two steps it is, each bound to the confirmed
/// entry.
///
/// `pop stash@{n}` applies whatever sits at `n` and only then names it, so an
/// outside `git stash push` after the listing would put someone else's changes
/// in the working tree before anything could notice. Instead:
///
/// 1. The index is re-resolved right before touching anything; a different
///    oid there refuses with nothing applied and nothing dropped.
/// 2. `git stash apply <oid>` applies the confirmed entry itself, by object id,
///    so it cannot hit the wrong one. A failure (a conflict) drops nothing, as
///    `pop` itself does not.
/// 3. Only then the verified drop: the entry git removes must be the confirmed
///    one, or it is stored back and the error says the confirmed changes were
///    applied.
///
/// The gate judges the line the user confirmed (`git stash pop <selector>`);
/// together the two steps are exactly its effect.
fn pop_entry(repo: &Path, index: usize, entry: &StashEntry) -> Result<String, CommandError> {
    let held = git_text(repo, &["rev-parse", "--verify", "--quiet", &entry.selector])
        .map(|text| text.trim().to_string())
        .unwrap_or_default();
    if !held.eq_ignore_ascii_case(&entry.oid) {
        return Err(stale(format!(
            "Stash entry {index} changed after it was listed. Nothing was applied or dropped. \
             {STALE_STACK_HINT}"
        )));
    }
    let applied = git_text(repo, &["stash", "apply", &entry.oid])?;
    let dropped = git_text(repo, &["stash", "drop", &entry.selector]).map_err(|e| {
        e.wrap(|e| {
            format!(
                "The stash entry {} was applied but could not be dropped, so it is still on the \
                 stack: {e}",
                entry.oid
            )
        })
    })?;
    verify_dropped_entry(repo, StashAction::Pop, &entry.oid, &dropped)?;
    Ok(format!("{applied}{dropped}"))
}

/// The object id git printed for the entry it just removed, from
/// `Dropped refs/stash@{0} (<oid>)` (printed by both `drop` and `pop`).
///
/// `None` when no line has that shape or the id is not a full object name.
/// Callers must treat that as "unverified", never as a match.
fn parse_dropped_oid(output: &str) -> Option<&str> {
    output.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("Dropped ")?;
        let inner = rest.strip_suffix(')')?.rsplit_once('(')?.1;
        (inner.len() >= 40 && validate_oid(inner).is_ok()).then_some(inner)
    })
}

/// Proves the entry git removed is the one the caller confirmed.
///
/// `repo_mutation_lock` fences only GitPulse writers, and `judge` is a sidecar
/// round trip, so an outside `git stash push` between the re-listing and the
/// index-addressed `drop`/`pop` shifts every index and removes a different
/// entry. Git names what it removed, so that is compared with `expected_oid`;
/// on a mismatch the removed entry is stored back and the call fails, naming
/// both ids. Output that cannot be parsed is a failure too: success is only
/// reported for an entry that was seen to be the confirmed one.
fn verify_dropped_entry(
    repo: &Path,
    action: StashAction,
    expected_oid: &str,
    output: &str,
) -> Result<(), CommandError> {
    let label = action.label();
    let Some(actual) = parse_dropped_oid(output) else {
        return Err(format!(
            "git stash {label} ran but its output did not name the entry it removed, so it \
             could not be checked against the confirmed entry {expected_oid}. Check `git stash \
             list`; if that entry is gone, `git stash store -m <message> {expected_oid}` \
             restores it. {STALE_STACK_HINT}"
        )
        .into());
    };
    if actual.eq_ignore_ascii_case(expected_oid) {
        return Ok(());
    }
    let message = git_text(repo, &["show", "-s", "--format=%s", actual])
        .map(|text| text.trim().to_string())
        .unwrap_or_default();
    let restore = if message.is_empty() {
        git_text(repo, &["stash", "store", actual])
    } else {
        git_text(repo, &["stash", "store", "-m", &message, actual])
    };
    let outcome = match restore {
        Ok(_) => "that entry was restored to the stash stack".to_string(),
        Err(e) => format!(
            "restoring it failed ({}); `git stash store {actual}` brings it back",
            e.message()
        ),
    };
    let applied = if action == StashAction::Pop {
        format!(
            " The confirmed entry's changes WERE applied to the working tree, and {expected_oid} \
             is still on the stack."
        )
    } else {
        String::new()
    };
    Err(stale(format!(
        "git stash {label} removed {actual} instead of the confirmed entry {expected_oid}: \
         the stack changed after it was listed. {outcome}.{applied} {STALE_STACK_HINT}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(selector: &str, oid: &str, ts: &str, subject: &str) -> String {
        format!("{selector}\0{oid}\0{ts}\0{subject}")
    }

    #[test]
    fn parses_a_stack_newest_first_with_indices_that_match_selectors() {
        let raw = [
            record("stash@{0}", "aaaa1111", "1700000200", "On main: second"),
            record(
                "stash@{1}",
                "bbbb2222",
                "1700000100",
                "WIP on feature: abc123 first",
            ),
        ]
        .join("\0");
        let entries = parse_stash_list(&raw).entries;
        assert_eq!(entries.len(), 2);

        assert_eq!(entries[0].index, 0);
        assert_eq!(entries[0].selector, "stash@{0}");
        assert_eq!(entries[0].oid, "aaaa1111");
        assert_eq!(entries[0].branch.as_deref(), Some("main"));
        assert_eq!(entries[0].message, "second");
        assert_eq!(entries[0].timestamp, 1_700_000_200);

        assert_eq!(entries[1].index, 1);
        assert_eq!(entries[1].branch.as_deref(), Some("feature"));
        assert_eq!(entries[1].message, "abc123 first");
    }

    #[test]
    fn an_empty_stack_lists_as_empty_rather_than_erroring() {
        assert!(parse_stash_list("").entries.is_empty());
        assert!(parse_stash_list("\0").entries.is_empty());
    }

    #[test]
    fn a_truncated_trailing_record_is_dropped_not_filled_in() {
        // Half an entry addressed by index is the exact hazard this module
        // exists to prevent; a defaulted oid would defeat the staleness guard.
        let raw = format!(
            "{}\0{}",
            record("stash@{0}", "aaaa1111", "1700000200", "On main: kept"),
            "stash@{1}\0bbbb2222"
        );
        let entries = parse_stash_list(&raw).entries;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].oid, "aaaa1111");
    }

    #[test]
    fn subjects_without_a_recognized_prefix_keep_their_whole_text() {
        // Never invent a branch: attributing a stash to the wrong branch is
        // worse than showing none.
        let (branch, message) = split_subject("a message with: a colon in it");
        assert_eq!(branch, None);
        assert_eq!(message, "a message with: a colon in it");

        let (branch, message) = split_subject("On : empty branch");
        assert_eq!(branch, None);
        assert_eq!(message, "On : empty branch");
    }

    #[test]
    fn a_message_containing_a_colon_survives_branch_extraction() {
        let (branch, message) = split_subject("On main: fix: the parser: again");
        assert_eq!(branch.as_deref(), Some("main"));
        assert_eq!(message, "fix: the parser: again");
    }

    #[test]
    fn a_branch_name_with_slashes_is_preserved() {
        let (branch, message) = split_subject("On feature/auth/oauth2: half-done");
        assert_eq!(branch.as_deref(), Some("feature/auth/oauth2"));
        assert_eq!(message, "half-done");
    }

    #[test]
    fn an_unparseable_timestamp_reads_as_zero_rather_than_failing_the_listing() {
        let raw = record("stash@{0}", "aaaa1111", "not-a-time", "On main: x");
        let entries = parse_stash_list(&raw).entries;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].timestamp, 0);
    }

    #[test]
    fn the_listing_is_bounded() {
        let raw: String = (0..MAX_STASH_ENTRIES + 50)
            .map(|i| record(&format!("stash@{{{i}}}"), "aaaa1111", "1", "On main: x"))
            .collect::<Vec<_>>()
            .join("\0");
        assert_eq!(parse_stash_list(&raw).entries.len(), MAX_STASH_ENTRIES);
    }

    const OID_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn the_oid_git_printed_is_parsed_from_drop_and_pop_output() {
        assert_eq!(
            parse_dropped_oid(&format!("Dropped refs/stash@{{0}} ({OID_A})\n")),
            Some(OID_A)
        );
        // `pop` prints the status of the restored tree before the drop line.
        let pop = format!("On branch main\nChanges not staged:\n\tmodified: a\nDropped refs/stash@{{2}} ({OID_A})\n");
        assert_eq!(parse_dropped_oid(&pop), Some(OID_A));
    }

    #[test]
    fn malformed_drop_output_is_not_a_match() {
        for raw in [
            "",
            "Dropped refs/stash@{0}\n",
            "Dropped refs/stash@{0} ()\n",
            "Dropped refs/stash@{0} (abc123)\n",
            "Dropped refs/stash@{0} (zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz)\n",
            "Dropped refs/stash@{0} (aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n",
            "dropped refs/stash@{0} (aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa)\n",
        ] {
            assert_eq!(parse_dropped_oid(raw), None, "{raw:?}");
        }
        let error = verify_dropped_entry(
            Path::new("."),
            StashAction::Drop,
            OID_A,
            "Gelöscht refs/stash@{0}\n",
        )
        .expect_err("unparseable output must fail closed");
        assert!(error.message().contains(OID_A), "{}", error.message());
    }

    mod real_git {
        use super::*;
        use crate::procguard::LockedSpawn;
        use std::process::Command;

        fn git(path: &Path, args: &[&str]) -> String {
            let mut command = Command::new("git");
            crate::test_support::pin_git(&mut command);
            let output = command
                .args(args)
                .current_dir(path)
                .env("GIT_AUTHOR_NAME", "GitPulse Test")
                .env("GIT_AUTHOR_EMAIL", "gitpulse@example.test")
                .env("GIT_COMMITTER_NAME", "GitPulse Test")
                .env("GIT_COMMITTER_EMAIL", "gitpulse@example.test")
                .output_locked()
                .expect("git should run");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }

        fn stash_of(path: &Path, content: &str, message: &str) {
            std::fs::write(path.join("a.txt"), content).unwrap();
            git(path, &["stash", "push", "-m", message]);
        }

        /// Stack `[confirmed]`; an outside `git stash push` lands while the
        /// gate is judging, so `stash@{0}` is now someone else's work.
        fn raced_action(action: StashAction) -> (tempfile::TempDir, String, String, CommandError) {
            let dir = tempfile::tempdir().expect("temp repo");
            let path = dir.path();
            git(path, &["init", "-b", "main"]);
            crate::test_support::trust_repo(path);
            std::fs::write(path.join("a.txt"), "base").unwrap();
            git(path, &["add", "a.txt"]);
            git(path, &["commit", "-m", "base"]);
            stash_of(path, "confirmed", "confirmed work");
            let confirmed = git(path, &["rev-parse", "refs/stash"]);

            let repo = path.to_str().unwrap();
            let intruder = std::cell::RefCell::new(String::new());
            let error = run_action_with(repo, action, 0, &confirmed, |_: &[&str]| {
                stash_of(path, "intruder", "outside work");
                *intruder.borrow_mut() = git(path, &["rev-parse", "refs/stash"]);
                Ok(())
            })
            .expect_err("the dropped entry was not the confirmed one");
            (dir, confirmed, intruder.into_inner(), error)
        }

        #[test]
        fn a_stash_pushed_during_the_gate_does_not_cost_the_user_either_entry() {
            let (dir, confirmed, intruder, error) = raced_action(StashAction::Drop);
            let message = error.message();
            assert!(
                message.contains(&intruder),
                "actual oid reported: {message}"
            );
            assert!(
                message.contains(&confirmed),
                "expected oid reported: {message}"
            );
            assert!(message.contains("restored"), "{message}");

            let listed = list(dir.path().to_str().unwrap()).unwrap().entries;
            let oids: Vec<&str> = listed.iter().map(|e| e.oid.as_str()).collect();
            assert_eq!(oids, vec![intruder.as_str(), confirmed.as_str()]);
            assert_eq!(
                listed[0].message, "outside work",
                "restored with its message"
            );
        }

        #[test]
        fn a_raced_pop_is_reported_and_the_popped_entry_restored() {
            let (dir, confirmed, intruder, error) = raced_action(StashAction::Pop);
            assert!(error.message().contains("applied"), "{}", error.message());
            let listed = list(dir.path().to_str().unwrap()).unwrap().entries;
            let oids: Vec<&str> = listed.iter().map(|e| e.oid.as_str()).collect();
            assert_eq!(oids, vec![intruder.as_str(), confirmed.as_str()]);
        }

        /// A repository with one committed file `a.txt` ("base") and no stash.
        fn repo_with_base() -> tempfile::TempDir {
            let dir = tempfile::tempdir().expect("temp repo");
            let path = dir.path();
            git(path, &["init", "-b", "main"]);
            crate::test_support::trust_repo(path);
            std::fs::write(path.join("a.txt"), "base").unwrap();
            git(path, &["add", "a.txt"]);
            git(path, &["commit", "-m", "base"]);
            dir
        }

        fn oids(path: &Path) -> Vec<String> {
            list(path.to_str().unwrap())
                .unwrap()
                .entries
                .into_iter()
                .map(|e| e.oid)
                .collect()
        }

        // ---- moved from the adversary review ----

        #[test]
        fn two_intruder_pushes_cost_the_user_nothing() {
            let dir = repo_with_base();
            let path = dir.path();
            stash_of(path, "confirmed", "confirmed work");
            let confirmed = git(path, &["rev-parse", "refs/stash"]);
            let seen = std::cell::RefCell::new(Vec::new());
            let error = run_action_with(
                path.to_str().unwrap(),
                StashAction::Drop,
                0,
                &confirmed,
                |_| {
                    stash_of(path, "one", "intruder one");
                    seen.borrow_mut()
                        .push(git(path, &["rev-parse", "refs/stash"]));
                    stash_of(path, "two", "intruder two");
                    seen.borrow_mut()
                        .push(git(path, &["rev-parse", "refs/stash"]));
                    Ok(())
                },
            )
            .unwrap_err();
            assert!(error.message().contains("restored"), "{}", error.message());
            let seen = seen.into_inner();
            assert_eq!(
                oids(path),
                vec![seen[1].clone(), seen[0].clone(), confirmed]
            );
        }

        #[test]
        fn an_outsider_dropping_the_confirmed_entry_does_not_drop_the_next_one() {
            let dir = repo_with_base();
            let path = dir.path();
            stash_of(path, "older", "older work");
            let older = git(path, &["rev-parse", "refs/stash"]);
            stash_of(path, "confirmed", "confirmed work");
            let confirmed = git(path, &["rev-parse", "refs/stash"]);
            let result = run_action_with(
                path.to_str().unwrap(),
                StashAction::Drop,
                0,
                &confirmed,
                |_| {
                    git(path, &["stash", "drop"]);
                    Ok(())
                },
            );
            assert!(result.is_err(), "the confirmed entry was already gone");
            assert_eq!(oids(path), vec![older], "the next entry must survive");
        }

        #[test]
        fn an_outsider_dropping_the_only_entry_is_an_error_not_a_success() {
            let dir = repo_with_base();
            let path = dir.path();
            stash_of(path, "confirmed", "confirmed work");
            let confirmed = git(path, &["rev-parse", "refs/stash"]);
            let result = run_action_with(
                path.to_str().unwrap(),
                StashAction::Drop,
                0,
                &confirmed,
                |_| {
                    git(path, &["stash", "drop"]);
                    Ok(())
                },
            );
            assert!(result.is_err());
            assert!(oids(path).is_empty());
        }

        #[test]
        fn a_dash_and_newline_message_survives_the_restore() {
            let dir = repo_with_base();
            let path = dir.path();
            stash_of(path, "confirmed", "confirmed work");
            let confirmed = git(path, &["rev-parse", "refs/stash"]);
            let seen = std::cell::RefCell::new(String::new());
            let _ = run_action_with(
                path.to_str().unwrap(),
                StashAction::Drop,
                0,
                &confirmed,
                |_| {
                    stash_of(path, "x", "-rf weird\nsecond line");
                    *seen.borrow_mut() = git(path, &["rev-parse", "refs/stash"]);
                    Ok(())
                },
            )
            .unwrap_err();
            let listed = list(path.to_str().unwrap()).unwrap().entries;
            assert_eq!(listed[0].oid, seen.into_inner());
            assert!(
                listed[0].message.starts_with("-rf weird"),
                "{:?}",
                listed[0].message
            );
        }

        /// `git stash pop stash@{0}` applies whatever sits at index 0 before the
        /// oid is compared. A raced pop must leave the working tree as it was.
        #[test]
        fn a_raced_pop_leaves_the_working_tree_untouched() {
            let dir = repo_with_base();
            let path = dir.path();
            std::fs::write(path.join("a.txt"), "confirmed").unwrap();
            git(path, &["stash", "push", "-m", "confirmed work"]);
            let confirmed = git(path, &["rev-parse", "refs/stash"]);
            let error = run_action_with(
                path.to_str().unwrap(),
                StashAction::Pop,
                0,
                &confirmed,
                |_| {
                    std::fs::write(path.join("a.txt"), "intruder").unwrap();
                    git(path, &["stash", "push", "-m", "outside work"]);
                    Ok(())
                },
            )
            .unwrap_err();
            assert!(error.message().contains("applied"), "{}", error.message());
            let on_disk = std::fs::read_to_string(path.join("a.txt")).unwrap();
            let status = git(path, &["status", "--porcelain"]);
            assert_eq!(
                (on_disk.as_str(), status.as_str()),
                ("base", ""),
                "the failed pop left the foreign entry's changes in the working tree"
            );
        }

        /// A pop applies the confirmed entry by object id, so it cannot apply
        /// another one, and a conflict drops nothing (as `git stash pop` does).
        #[test]
        fn a_pop_that_conflicts_applies_nothing_wrong_and_drops_nothing() {
            let dir = repo_with_base();
            let path = dir.path();
            stash_of(path, "confirmed", "confirmed work");
            let confirmed = git(path, &["rev-parse", "refs/stash"]);
            std::fs::write(path.join("a.txt"), "uncommitted local edit").unwrap();
            let result = run_action_with(
                path.to_str().unwrap(),
                StashAction::Pop,
                0,
                &confirmed,
                |_| Ok(()),
            );
            assert!(result.is_err(), "apply over a dirty file must fail");
            assert_eq!(oids(path), vec![confirmed], "nothing was dropped");
        }

        /// The mismatch after `apply` succeeded (the stack moved between the
        /// re-check and the drop): the dropped entry is stored back and the error
        /// says the confirmed changes WERE applied.
        #[test]
        fn a_pop_whose_drop_hits_another_entry_restores_it_and_says_what_was_applied() {
            let dir = repo_with_base();
            let path = dir.path();
            stash_of(path, "confirmed", "confirmed work");
            let confirmed = git(path, &["rev-parse", "refs/stash"]);
            stash_of(path, "intruder", "outside work");
            let intruder = git(path, &["rev-parse", "refs/stash"]);
            let dropped = git(path, &["stash", "drop"]);
            let error = verify_dropped_entry(path, StashAction::Pop, &confirmed, &dropped)
                .expect_err("the intruder was dropped, not the confirmed entry");
            let message = error.message();
            assert!(message.contains("WERE applied"), "{message}");
            assert!(
                message.contains(&intruder) && message.contains(&confirmed),
                "{message}"
            );
            assert_eq!(oids(path), vec![intruder, confirmed]);
        }

        #[test]
        fn an_unraced_drop_still_succeeds() {
            let dir = tempfile::tempdir().expect("temp repo");
            let path = dir.path();
            git(path, &["init", "-b", "main"]);
            crate::test_support::trust_repo(path);
            std::fs::write(path.join("a.txt"), "base").unwrap();
            git(path, &["add", "a.txt"]);
            git(path, &["commit", "-m", "base"]);
            stash_of(path, "mine", "mine");
            let oid = git(path, &["rev-parse", "refs/stash"]);
            let (_, output) = run_action_with(
                path.to_str().unwrap(),
                StashAction::Drop,
                0,
                &oid,
                |_: &[&str]| Ok(()),
            )
            .expect("drop");
            assert!(output.contains(&oid), "{output}");
            assert!(list(path.to_str().unwrap()).unwrap().entries.is_empty());
        }

        #[test]
        fn op_log_stash_create_returns_none_when_clean_and_commit_without_touching_worktree_or_stash_list(
        ) {
            let dir = repo_with_base();
            let path = dir.path();
            let repo_str = path.to_str().unwrap();
            let cfg_before = std::fs::read(path.join(".git/config")).unwrap();

            assert_eq!(stash_create(repo_str).unwrap(), None);
            assert!(list(repo_str).unwrap().entries.is_empty());

            std::fs::write(path.join("a.txt"), "dirty tracked edit\n").unwrap();
            let oid = stash_create(repo_str)
                .unwrap()
                .expect("dirty working tree yields a stash-create commit");
            validate_oid(&oid).unwrap();
            assert_eq!(git(path, &["cat-file", "-t", &oid]), "commit");
            assert_eq!(
                std::fs::read_to_string(path.join("a.txt")).unwrap(),
                "dirty tracked edit\n",
                "working tree must remain untouched"
            );
            assert_eq!(git(path, &["status", "--porcelain"]), "M a.txt");
            assert!(
                list(repo_str).unwrap().entries.is_empty(),
                "git stash list must remain empty"
            );
            assert_eq!(
                std::fs::read(path.join(".git/config")).unwrap(),
                cfg_before,
                "stash_create must write no git config"
            );
        }

        #[test]
        fn fork_stash_create_and_apply_oid_preserves_staged_and_unstaged_without_touching_stash_stack(
        ) {
            let dir = repo_with_base();
            let path = dir.path();
            let repo_str = path.to_str().unwrap();

            // Pre-existing stash on the stack must remain intact and unshifted.
            stash_of(path, "keep.txt", "existing stash entry\n");
            let before_stack = oids(path);
            assert_eq!(before_stack.len(), 1);

            // Track a second file so we can test staged + unstaged edits together.
            std::fs::write(path.join("b.txt"), "base b\n").unwrap();
            git(path, &["add", "b.txt"]);
            git(path, &["commit", "-m", "add b"]);
            let head_oid = git(path, &["rev-parse", "HEAD"]);

            // Stage a change to `a.txt` and leave an unstaged edit to `b.txt`.
            std::fs::write(path.join("a.txt"), "staged edit\n").unwrap();
            git(path, &["add", "a.txt"]);
            std::fs::write(path.join("b.txt"), "unstaged edit\n").unwrap();
            let source_porcelain = git(path, &["status", "--porcelain"]);

            let mut gated_create: Vec<Vec<String>> = Vec::new();
            let oid = stash_create_with_gate(repo_str, &mut |args| {
                gated_create.push(args.iter().map(|s| (*s).to_string()).collect());
                Ok(())
            })
            .expect("stash create")
            .expect("dirty worktree returns stash oid");
            assert_eq!(gated_create, vec![vec!["stash", "create"]]);
            assert_eq!(oids(path), before_stack, "refs/stash must remain unchanged");
            assert_eq!(
                git(path, &["status", "--porcelain"]),
                source_porcelain,
                "source working tree and index must stay untouched"
            );

            // Provision a linked worktree at the same HEAD and apply the stash oid.
            let fork_dir = tempfile::tempdir().expect("fork parent");
            let fork_path = fork_dir.path().join("fork");
            git(
                path,
                &[
                    "worktree",
                    "add",
                    "-b",
                    "fork-branch",
                    fork_path.to_str().unwrap(),
                    &head_oid,
                ],
            );
            crate::test_support::trust_repo(&fork_path);

            let mut gated_apply: Vec<Vec<String>> = Vec::new();
            apply_oid_with_gate(fork_path.to_str().unwrap(), &oid, &mut |args| {
                gated_apply.push(args.iter().map(|s| (*s).to_string()).collect());
                Ok(())
            })
            .expect("clean apply into fork");
            assert_eq!(gated_apply, vec![vec!["stash", "apply", "--index", &oid]]);
            assert_eq!(
                git(&fork_path, &["status", "--porcelain"]),
                source_porcelain,
                "fork must carry identical staged and unstaged porcelain"
            );
            assert_eq!(
                std::fs::read_to_string(fork_path.join("a.txt")).unwrap(),
                "staged edit\n"
            );
            assert_eq!(
                std::fs::read_to_string(fork_path.join("b.txt")).unwrap(),
                "unstaged edit\n"
            );
            assert_eq!(
                oids(path),
                before_stack,
                "source stash stack stays untouched"
            );
        }

        #[test]
        fn fork_stash_apply_oid_conflict_rolls_back_target_cleanly() {
            let dir = repo_with_base();
            let path = dir.path();
            let repo_str = path.to_str().unwrap();
            let base_oid = git(path, &["rev-parse", "HEAD"]);

            // Snapshot an edit to `a.txt` from base.
            std::fs::write(path.join("a.txt"), "fork edit on a\n").unwrap();
            let oid = stash_create(repo_str)
                .expect("stash create")
                .expect("stash oid");
            git(path, &["checkout", "--", "a.txt"]);

            // Fork worktree advances `a.txt` differently so applying `oid` conflicts.
            let fork_dir = tempfile::tempdir().expect("fork parent");
            let fork_path = fork_dir.path().join("fork-conflict");
            git(
                path,
                &[
                    "worktree",
                    "add",
                    "-b",
                    "conflict-branch",
                    fork_path.to_str().unwrap(),
                    &base_oid,
                ],
            );
            crate::test_support::trust_repo(&fork_path);
            std::fs::write(fork_path.join("a.txt"), "conflicting commit on a\n").unwrap();
            git(&fork_path, &["add", "a.txt"]);
            git(&fork_path, &["commit", "-m", "diverge"]);

            let mut gated: Vec<Vec<String>> = Vec::new();
            let err = apply_oid_with_gate(fork_path.to_str().unwrap(), &oid, &mut |args| {
                gated.push(args.iter().map(|s| (*s).to_string()).collect());
                Ok(())
            })
            .expect_err("conflicting apply must fail closed");
            assert!(
                matches!(err, StashApplyError::Conflict(_)),
                "expected Conflict variant, got {err:?}"
            );
            assert_eq!(
                git(
                    &fork_path,
                    &["status", "--porcelain", "--untracked-files=normal"]
                ),
                "",
                "target fork worktree must be left with empty porcelain after conflict"
            );
            assert_eq!(
                gated,
                vec![
                    vec!["stash", "apply", "--index", &oid],
                    vec!["reset", "--hard", "HEAD"],
                    vec!["clean", "-fd"],
                ]
            );
        }

        #[test]
        fn files_and_show_file_cover_tracked_deleted_untracked_and_binary_files() {
            let dir = repo_with_base();
            let path = dir.path();
            std::fs::write(path.join("delete_me.txt"), "to be deleted\n").unwrap();
            git(path, &["add", "delete_me.txt"]);
            git(path, &["commit", "-m", "add delete_me"]);

            // Modify tracked, delete tracked, add untracked text, add untracked binary.
            std::fs::write(path.join("a.txt"), "base\nmodified line\n").unwrap();
            std::fs::remove_file(path.join("delete_me.txt")).unwrap();
            std::fs::write(path.join("untracked.txt"), "brand new untracked\n").unwrap();
            std::fs::write(path.join("bin.dat"), [0u8, 1, 2, 0, 255, 254]).unwrap();
            git(path, &["stash", "push", "-u", "-m", "mixed stash"]);
            let oid = git(path, &["rev-parse", "refs/stash"]);
            let repo = path.to_str().unwrap();

            let listed = files(repo, &oid).expect("stash::files should succeed");
            assert!(!listed.truncated);
            let paths: Vec<&str> = listed.files.iter().map(|f| f.path.as_str()).collect();
            assert!(paths.contains(&"a.txt"), "paths: {paths:?}");
            assert!(paths.contains(&"delete_me.txt"), "paths: {paths:?}");
            assert!(paths.contains(&"untracked.txt"), "paths: {paths:?}");
            assert!(paths.contains(&"bin.dat"), "paths: {paths:?}");

            let bin = listed
                .files
                .iter()
                .find(|f| f.path == "bin.dat")
                .expect("binary file listed");
            assert_eq!(bin.status_code, "B");

            let tracked_diff = show_file(repo, &oid, "a.txt").expect("tracked file diff");
            assert!(!tracked_diff.truncated);
            assert!(tracked_diff.text.contains("+modified line"));

            let deleted_diff = show_file(repo, &oid, "delete_me.txt").expect("deleted file diff");
            assert!(!deleted_diff.truncated);
            assert!(deleted_diff.text.contains("-to be deleted"));

            let untracked_diff =
                show_file(repo, &oid, "untracked.txt").expect("untracked file diff");
            assert!(!untracked_diff.truncated);
            assert!(untracked_diff.text.contains("+brand new untracked"));
        }

        #[test]
        fn files_and_show_file_work_when_stash_has_no_third_parent() {
            let dir = repo_with_base();
            let path = dir.path();
            std::fs::write(path.join("a.txt"), "changed without -u\n").unwrap();
            git(path, &["stash", "push", "-m", "tracked only"]);
            let oid = git(path, &["rev-parse", "refs/stash"]);
            let repo = path.to_str().unwrap();

            let listed = files(repo, &oid).expect("stash::files without ^3");
            assert_eq!(listed.files.len(), 1);
            assert_eq!(listed.files[0].path, "a.txt");

            let diff = show_file(repo, &oid, "a.txt").expect("tracked file diff");
            assert!(diff.text.contains("+changed without -u"));

            // Asking for a path not in the stash returns an empty diff rather
            // than failing when `<oid>^3` does not exist.
            let missing = show_file(repo, &oid, "not_in_stash.txt").expect("absent file diff");
            assert!(missing.text.is_empty());
        }

        #[test]
        fn show_file_reaches_trailing_file_past_monolithic_8mib_cutoff() {
            let dir = repo_with_base();
            let path = dir.path();
            // Create a >8 MiB tracked change in `00_huge.txt` so it sorts before
            // `zz_trailing.txt` and exhausts `budget::MAX_DIFF_BYTES` in
            // monolithic `stash::show`.
            let chunk = "0123456789abcdef".repeat(64); // 1024 bytes per line
            let mut huge = String::with_capacity(9 * 1024 * 1024);
            for _ in 0..(9 * 1024) {
                huge.push_str(&chunk);
                huge.push('\n');
            }
            std::fs::write(path.join("00_huge.txt"), &huge).unwrap();
            std::fs::write(
                path.join("zz_trailing.txt"),
                "sentinel line past 8 MiB cutoff\n",
            )
            .unwrap();
            git(path, &["stash", "push", "-u", "-m", "over 8 mib"]);
            let oid = git(path, &["rev-parse", "refs/stash"]);
            let repo = path.to_str().unwrap();

            // Monolithic `show` is truncated and cannot reach `zz_trailing.txt`.
            let monolithic = show(repo, &oid).expect("monolithic show");
            assert!(monolithic.truncated, "monolithic show must truncate >8 MiB");
            assert!(
                !monolithic.text.contains("sentinel line past 8 MiB cutoff"),
                "trailing file must be past the monolithic cutoff"
            );

            // Per-file listing and diff reach `zz_trailing.txt` completely.
            let listed = files(repo, &oid).expect("stash::files");
            assert!(
                listed.files.iter().any(|f| f.path == "zz_trailing.txt"),
                "trailing file must appear in stash::files"
            );
            let trailing = show_file(repo, &oid, "zz_trailing.txt").expect("trailing file diff");
            assert!(!trailing.truncated);
            assert!(trailing.text.contains("+sentinel line past 8 MiB cutoff"));
        }

        #[test]
        fn files_and_show_file_reject_stale_oid_and_path_traversal() {
            let dir = repo_with_base();
            let repo = dir.path().to_str().unwrap();
            let nonexistent = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
            assert!(files(repo, nonexistent).is_err());
            assert!(show_file(repo, nonexistent, "a.txt").is_err());

            stash_of(dir.path(), "changed", "valid stash");
            let oid = git(dir.path(), &["rev-parse", "refs/stash"]);
            assert!(show_file(repo, &oid, "../outside.txt").is_err());
        }
    }

    #[test]
    fn apply_addresses_the_object_and_the_destructive_verbs_address_the_selector() {
        // `git stash drop <oid>` is rejected by git outright, so the verbs that
        // remove an entry must use the selector — which is only safe because
        // the selector is re-verified against the oid first.
        assert_eq!(
            action_argv(StashAction::Apply, "stash@{2}", "deadbeef"),
            vec!["git", "stash", "apply", "deadbeef"]
        );
        assert_eq!(
            action_argv(StashAction::Pop, "stash@{2}", "deadbeef"),
            vec!["git", "stash", "pop", "stash@{2}"]
        );
        assert_eq!(
            action_argv(StashAction::Drop, "stash@{2}", "deadbeef"),
            vec!["git", "stash", "drop", "stash@{2}"]
        );
    }
}
