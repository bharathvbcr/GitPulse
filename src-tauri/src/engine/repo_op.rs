//! The canonical owner of "what multi-step operation is this repository in the
//! middle of, and how does the user get out of it".
//!
//! Git's porcelain leaves a repository parked mid-merge, mid-rebase,
//! mid-cherry-pick, mid-revert, mid-`am` or mid-bisect whenever a step needs a
//! human. Every one of those states is recorded as a control file inside the
//! *per-worktree* git directory, and each has a different escape hatch
//! (`--abort` vs `--quit` vs `bisect reset`, `--continue` vs a plain commit).
//!
//! Before this module the codebase carried exactly one partial answer —
//! `GitWriter::rebase_or_merge_in_progress`, which probed `rebase-merge`,
//! `rebase-apply` and `MERGE_HEAD` — so a conflicted `git cherry-pick` or
//! `git revert` (which set `CHERRY_PICK_HEAD` / `REVERT_HEAD` and *nothing*
//! else) read as "no operation in progress". That predicate now delegates
//! here, so the detection lives in one place and every caller sees the whole
//! set.
//!
//! Two rules shape the implementation:
//!
//! * **Per-worktree, not per-repo.** `MERGE_HEAD` and friends live in the
//!   linked worktree's own git dir, never the common dir shared with the main
//!   checkout. The probes are joined onto the worktree's private git dir
//!   (what `git rev-parse --git-path` answers for them, checked against git in
//!   the tests). Joining the common dir instead would report the main
//!   checkout's merge inside every worktree.
//! * **Absence of evidence is never reported as evidence.** A control file
//!   that cannot be read is recorded as a warning on the detected operation,
//!   not silently treated as missing. A detection that could not run must not
//!   be indistinguishable from one that ran and found nothing.

use crate::engine::git_cli::{git_text, validate_repo};
use crate::engine::git_reader::symbolic_ref_target;
use crate::engine::git_writer::repo_mutation_lock;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Cap on any single git control file this module reads.
///
/// The sequencer todo list of a 10 000-commit rebase is the realistic maximum
/// and lands well under this; the bound exists so a corrupt or hostile
/// `.git` entry cannot pull an unbounded allocation into the UI thread pool.
const MAX_CONTROL_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Cap on conflicted paths carried in one report. A conflicted merge of two
/// large divergent trees can list tens of thousands of files; the banner only
/// ever renders a count and a handful of names, so the vector is bounded and
/// the true total is reported separately.
const MAX_LISTED_CONFLICTS: usize = 1000;

/// Which multi-step git operation is parked, waiting on the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OperationKind {
    Merge,
    /// `git merge --squash` that has staged its changes and not yet committed
    /// them: git records no `MERGE_HEAD`, only `SQUASH_MSG`. Its only escape
    /// is `git reset --merge`, because `merge --abort` needs a `MERGE_HEAD`.
    SquashMerge,
    /// `git rebase` on the merge backend, including every `rebase -i`.
    Rebase,
    /// `git rebase` on the apply backend (`--apply` / older git defaults).
    RebaseApply,
    /// `git am` — shares `rebase-apply/` with the apply-backend rebase and is
    /// told apart by the `applying` marker file.
    ApplyMailbox,
    CherryPick,
    Revert,
    Bisect,
}

impl OperationKind {
    /// The word the UI puts in "… in progress".
    pub fn label(self) -> &'static str {
        match self {
            OperationKind::Merge => "merge",
            OperationKind::SquashMerge => "squash merge",
            OperationKind::Rebase | OperationKind::RebaseApply => "rebase",
            OperationKind::ApplyMailbox => "patch application",
            OperationKind::CherryPick => "cherry-pick",
            OperationKind::Revert => "revert",
            OperationKind::Bisect => "bisect",
        }
    }

    /// The `git` subcommand that owns this operation's recovery verbs.
    fn recovery_subcommand(self) -> &'static str {
        match self {
            OperationKind::Merge | OperationKind::SquashMerge => "merge",
            OperationKind::Rebase | OperationKind::RebaseApply => "rebase",
            OperationKind::ApplyMailbox => "am",
            OperationKind::CherryPick => "cherry-pick",
            OperationKind::Revert => "revert",
            OperationKind::Bisect => "bisect",
        }
    }
}

/// What the user may do to leave the operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OperationAction {
    /// Undo the whole operation and restore the pre-operation state.
    Abort,
    /// Record the current resolution and move to the next step.
    Continue,
    /// Drop the current step and move to the next one.
    Skip,
}

impl OperationAction {
    pub fn label(self) -> &'static str {
        match self {
            OperationAction::Abort => "abort",
            OperationAction::Continue => "continue",
            OperationAction::Skip => "skip",
        }
    }
}

/// Action recorded in `BISECT_LOG`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BisectLogAction {
    Start,
    Good,
    Bad,
    Skip,
}

/// One structured entry parsed from `.git/BISECT_LOG`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BisectLogEntry {
    pub index: usize,
    pub action: BisectLogAction,
    pub oid: Option<String>,
    pub subject: Option<String>,
    pub raw: String,
}

/// Structured bisect session state derived from Git's bisect control files and refs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BisectState {
    pub start_ref: Option<String>,
    pub current_oid: Option<String>,
    pub current_subject: Option<String>,
    pub bad_ref: Option<String>,
    pub good_refs: Vec<String>,
    pub skip_refs: Vec<String>,
    pub remaining_commits: Option<usize>,
    pub estimated_steps_left: Option<usize>,
    pub first_bad_oid: Option<String>,
    pub log_entries: Vec<BisectLogEntry>,
    pub can_undo: bool,
}

/// A parked operation and everything the UI needs to describe and escape it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoOperation {
    pub kind: OperationKind,
    /// Step number the operation is parked on, 1-based. `None` when the
    /// operation is inherently single-step (a merge) or the counters were
    /// unreadable.
    pub current_step: Option<usize>,
    /// Total steps in this operation, when it is a sequence.
    pub total_steps: Option<usize>,
    /// The branch the operation is being applied *to* — the rebased branch's
    /// own name, or the checked-out branch for a merge. `None` on detached HEAD,
    /// or when reading it failed (`warnings` says so).
    pub head_ref: Option<String>,
    /// What is coming in: the merged branch, the commit being replayed, or the
    /// new base of a rebase. Short and human-facing, never used as argv.
    pub incoming_ref: Option<String>,
    /// Conflicted paths, capped at [`MAX_LISTED_CONFLICTS`].
    pub conflicted_paths: Vec<String>,
    /// True conflicted-path count, which may exceed `conflicted_paths.len()`.
    pub conflicted_total: usize,
    /// Actions git will accept for this operation right now.
    pub available: Vec<OperationAction>,
    /// True when an interactive rebase stopped on an `edit` step with no
    /// conflicts (`.git/rebase-merge/amend` is present and no unmerged files).
    #[serde(default)]
    pub paused_for_edit: bool,
    /// Probes that failed while assembling this report. A degraded field is
    /// never allowed to read as an honest empty one.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Structured bisect progress, range refs, and `BISECT_LOG` history when
    /// `kind == OperationKind::Bisect`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bisect: Option<BisectState>,
}

impl RepoOperation {
    /// True when at least one file still carries conflict markers in the index.
    pub fn has_conflicts(&self) -> bool {
        self.conflicted_total > 0
    }

    pub fn allows(&self, action: OperationAction) -> bool {
        self.available.contains(&action)
    }
}

/// Control files probed, in the precedence order `git status` itself uses.
///
/// Order matters and is not cosmetic: an interactive rebase that stops on a
/// conflicted pick can leave `CHERRY_PICK_HEAD` beside `rebase-merge/` on some
/// git versions. Reporting that as a cherry-pick would offer the user
/// `git cherry-pick --abort`, which does **not** unwind the rebase and leaves
/// the repository parked in a state the UI then claims is clean. Rebase is
/// therefore probed first, exactly as git's own `wt_status_get_state` does.
const PROBE_ORDER: &[&str] = &[
    "rebase-merge",
    "rebase-apply",
    "MERGE_HEAD",
    "SQUASH_MSG",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    // A multi-commit cherry-pick/revert keeps its remaining steps here after a
    // step is committed, when `CHERRY_PICK_HEAD`/`REVERT_HEAD` are already
    // gone. It follows them, as in git's own status, and it follows the rebase
    // and merge probes, so a rebase never reads as a cherry-pick.
    "sequencer",
    "BISECT_LOG",
];

// Named offsets into a `PROBE_ORDER`-parallel path vector. A bare numeric index
// reads a different control file the moment the list is reordered — silently,
// with no test failing. `probe_indices_match_probe_order` pins each constant
// to its string, so a reorder fails the build instead of mis-reading state.
const IDX_REBASE_MERGE: usize = 0;
const IDX_REBASE_APPLY: usize = 1;
const IDX_MERGE_HEAD: usize = 2;
const IDX_SQUASH_MSG: usize = 3;
const IDX_CHERRY_PICK_HEAD: usize = 4;
const IDX_REVERT_HEAD: usize = 5;
const IDX_SEQUENCER: usize = 6;
const IDX_BISECT_LOG: usize = 7;

/// Reports the operation `repo`'s worktree is parked in, or `None` when it is
/// idle.
///
/// `repo` must already be a validated repository path.
pub fn detect(repo: &Path) -> Result<Option<RepoOperation>, CommandError> {
    let paths = resolve_control_paths(repo)?;
    let mut warnings: Vec<String> = Vec::new();

    let Some((kind, marker)) = classify(repo, &paths, &mut warnings)? else {
        return Ok(None);
    };

    let bisect = if kind == OperationKind::Bisect {
        Some(inspect_bisect(repo, &paths[IDX_BISECT_LOG], &mut warnings))
    } else {
        None
    };

    let (current_step, total_steps) =
        progress(kind, &paths, marker, bisect.as_ref(), &mut warnings);
    let head_ref = head_ref_for(repo, kind, &paths, bisect.as_ref(), &mut warnings);
    let (conflicted_paths, conflicted_total) = conflicted_files(repo, &mut warnings);
    let paused_for_edit = kind == OperationKind::Rebase
        && conflicted_total == 0
        && paths[IDX_REBASE_MERGE].join("amend").exists();
    let incoming_ref = incoming_ref_for(
        repo,
        kind,
        &paths,
        bisect.as_ref(),
        paused_for_edit,
        &mut warnings,
    );
    let available = available_actions(kind, conflicted_total, paused_for_edit);

    Ok(Some(RepoOperation {
        kind,
        current_step,
        total_steps,
        head_ref,
        incoming_ref,
        conflicted_paths,
        conflicted_total,
        available,
        paused_for_edit,
        warnings,
        bisect,
    }))
}

/// Which operation `repo`'s worktree is parked in, and nothing else about it.
///
/// A look at the control files and no more: no process is started, except one
/// `git diff --cached` when `SQUASH_MSG` is present (a leftover message file
/// alone is not a parked squash), and none for any other kind. [`detect`] goes
/// on to name the branch, describe the incoming
/// commit and list the conflicts, which costs a child each; a caller that
/// reports only the kind (the insights snapshot, once per worktree) should not
/// pay for the rest. Same precedence, same classification.
pub fn detect_kind(repo: &Path) -> Result<Option<OperationKind>, CommandError> {
    let paths = resolve_control_paths(repo)?;
    let mut warnings: Vec<String> = Vec::new();
    Ok(classify(repo, &paths, &mut warnings)?.map(|(kind, _)| kind))
}

/// Resolves every probe path without starting git.
///
/// This used to be one `git rev-parse --git-path` per probe set — a spawn on
/// every refresh of every tab, spent on arithmetic. `--git-path` only rewrites
/// a name onto the common directory when the name is on git's shared list
/// (`refs`, `logs`, `objects`, `config`, `worktrees`, ...; `common_list` in
/// git's `path.c`). Every name in [`PROBE_ORDER`] is per-worktree state, so
/// each resolves to the worktree's own git directory — `.git/` for the main
/// worktree, `.git/worktrees/<name>/` for a linked one, the repository itself
/// when bare. `control_paths_match_git_rev_parse` holds this against git in
/// all three layouts.
fn resolve_control_paths(repo: &Path) -> Result<Vec<PathBuf>, CommandError> {
    let (private, _common) = crate::repository_trust::git_directories(repo)?;
    Ok(PROBE_ORDER
        .iter()
        .map(|probe| private.join(probe))
        .collect())
}

/// Picks the operation kind from which control paths exist.
///
/// Returns the kind together with the marker directory/file it was found
/// through, so progress and ref lookups do not re-derive it.
fn classify<'a>(
    repo: &Path,
    paths: &'a [PathBuf],
    warnings: &mut Vec<String>,
) -> Result<Option<(OperationKind, &'a Path)>, CommandError> {
    for (index, probe) in PROBE_ORDER.iter().enumerate() {
        let path = paths[index].as_path();
        if !path.exists() {
            continue;
        }
        let kind = match *probe {
            "rebase-merge" => OperationKind::Rebase,
            // `rebase-apply/` is shared by the apply-backend rebase and by
            // `git am`. git tells them apart by which marker the directory
            // carries; guessing wrong offers `git rebase --abort` for a
            // parked `am`, which errors out and strands the user.
            "rebase-apply" => {
                if path.join("applying").exists() {
                    OperationKind::ApplyMailbox
                } else if path.join("rebasing").exists() {
                    OperationKind::RebaseApply
                } else {
                    // Neither marker: git's own fallback treats a bare
                    // rebase-apply as a rebase. Record that the classification
                    // was a fallback rather than a reading.
                    warnings.push(
                        "rebase-apply/ carries neither an 'applying' nor a 'rebasing' marker; \
                         assuming a rebase"
                            .into(),
                    );
                    OperationKind::RebaseApply
                }
            }
            "MERGE_HEAD" => OperationKind::Merge,
            // `SQUASH_MSG` outlives a squash that was committed with `-m` or
            // that staged nothing. It is a parked squash only while the index
            // still differs from HEAD (staged changes or unmerged entries).
            "SQUASH_MSG" => {
                if !squash_is_staged(repo, warnings) {
                    continue;
                }
                OperationKind::SquashMerge
            }
            "CHERRY_PICK_HEAD" => OperationKind::CherryPick,
            "REVERT_HEAD" => OperationKind::Revert,
            "sequencer" => match sequencer_kind(path, warnings) {
                Some(kind) => kind,
                None => continue,
            },
            "BISECT_LOG" => OperationKind::Bisect,
            other => {
                return Err(format!("unhandled operation probe '{other}'").into());
            }
        };
        return Ok(Some((kind, path)));
    }
    Ok(None)
}

/// What a `sequencer/` directory is running, from the first step of its
/// `todo`, as git's own status reads it. `None` when no step is left (no
/// `todo`, or only comments): git reports nothing in progress then either. A
/// `todo` that cannot be read, or whose first verb is not one this reader
/// knows, is still a sequencer git will resume, so it is reported as a
/// cherry-pick with a warning: a probe that could not tell must not look idle.
fn sequencer_kind(sequencer: &Path, warnings: &mut Vec<String>) -> Option<OperationKind> {
    // Something that is not a directory sits where git keeps one. Opening
    // `<file>/todo` answers "not a directory" on Unix, a failed read, but
    // "path not found" on Windows, which reads as no step left: idle. Say it
    // here so both are the same warned cherry-pick.
    if !sequencer.is_dir() {
        warnings.push(format!(
            "{} is not a directory; assuming a cherry-pick",
            sequencer.display()
        ));
        return Some(OperationKind::CherryPick);
    }
    let before = warnings.len();
    let todo = read_control_head(&sequencer.join("todo"), SEQUENCER_HEAD_BYTES, warnings);
    let Some((todo, truncated)) = todo else {
        if warnings.len() > before {
            warnings.push("sequencer/todo is unreadable; assuming a cherry-pick".into());
            return Some(OperationKind::CherryPick);
        }
        return None;
    };
    let first = todo
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'));
    let Some(first) = first else {
        // Nothing but comments in the part that was read: only a todo that was
        // read whole can be called finished.
        if truncated {
            warnings.push(
                "sequencer/todo has no step in its first 64 KiB; assuming a cherry-pick".into(),
            );
            return Some(OperationKind::CherryPick);
        }
        return None;
    };
    match first.split_whitespace().next() {
        Some("pick" | "p") => Some(OperationKind::CherryPick),
        Some("revert") => Some(OperationKind::Revert),
        other => {
            warnings.push(format!(
                "sequencer/todo starts with an unrecognised step ({}); assuming a cherry-pick",
                other.unwrap_or("")
            ));
            Some(OperationKind::CherryPick)
        }
    }
}

/// The warning a squash probe leaves when it could not read the index, so a
/// caller can tell "a squash is parked" from "could not tell".
pub(crate) const SQUASH_READ_FAILURE: &str = "could not tell whether a squash is staged";

/// Whether the index differs from HEAD, which is what makes a `SQUASH_MSG` a
/// squash waiting to be committed. A read that could not be made counts as
/// staged, with a warning: an unreadable index must not read as idle.
fn squash_is_staged(repo: &Path, warnings: &mut Vec<String>) -> bool {
    match crate::engine::git_cli::git_captured(repo, &["diff", "--cached", "--quiet"]) {
        Ok(run) if run.success => false,
        Ok(run) if run.status_code == 1 => true,
        Ok(run) => {
            warnings.push(format!(
                "{SQUASH_READ_FAILURE} (git exit {}): {}",
                run.status_code,
                String::from_utf8_lossy(&run.stderr).trim()
            ));
            true
        }
        Err(err) => {
            warnings.push(format!("{SQUASH_READ_FAILURE}: {err}", err = err.message()));
            true
        }
    }
}

/// Reads a bounded control file, folding "absent" into `None` and a genuine
/// read failure into a warning so the two never look alike.
fn read_control(path: &Path, warnings: &mut Vec<String>) -> Option<String> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() > MAX_CONTROL_FILE_BYTES => {
            warnings.push(format!(
                "{} is {} bytes, over the {} byte control-file cap; skipped",
                path.display(),
                meta.len(),
                MAX_CONTROL_FILE_BYTES
            ));
            None
        }
        Ok(_) => match std::fs::read(path) {
            // Control files are git-written ASCII; lossy decoding keeps a
            // corrupt byte from failing the whole report.
            Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
            Err(err) => {
                warnings.push(format!("cannot read {}: {err}", path.display()));
                None
            }
        },
        // Genuinely absent: expected for most probes, not a degradation.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            warnings.push(format!("cannot stat {}: {err}", path.display()));
            None
        }
    }
}

/// How much of a sequencer `todo` is read to name the operation. The first
/// step is at the head of the file, so a todo past
/// [`MAX_CONTROL_FILE_BYTES`] still says what it is without being read whole.
const SEQUENCER_HEAD_BYTES: u64 = 64 * 1024;

/// Reads at most the first `limit` bytes of a control file. Absent is `None`
/// without a warning; any other failure is `None` with one. A file longer than
/// `limit` is truncated, which is the point: the caller wants its head.
fn read_control_head(
    path: &Path,
    limit: u64,
    warnings: &mut Vec<String>,
) -> Option<(String, bool)> {
    use std::io::Read;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            warnings.push(format!("cannot read {}: {err}", path.display()));
            return None;
        }
    };
    let mut bytes = Vec::new();
    match file.take(limit + 1).read_to_end(&mut bytes) {
        Ok(_) => {
            let truncated = bytes.len() as u64 > limit;
            bytes.truncate(limit as usize);
            Some((String::from_utf8_lossy(&bytes).into_owned(), truncated))
        }
        Err(err) => {
            warnings.push(format!("cannot read {}: {err}", path.display()));
            None
        }
    }
}

fn read_counter(path: &Path, warnings: &mut Vec<String>) -> Option<usize> {
    let raw = read_control(path, warnings)?;
    match raw.trim().parse::<usize>() {
        Ok(value) => Some(value),
        Err(_) => {
            warnings.push(format!("{} did not contain a step number", path.display()));
            None
        }
    }
}

/// Counts the executable entries of a sequencer todo/done list.
///
/// Comment and blank lines are not steps; counting them inflates "step 3 of
/// 40" into nonsense on a todo list carrying git's own commentary.
fn count_todo_steps(raw: &str) -> usize {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .count()
}

/// Parses structured entries and optional first-bad-commit OID from `BISECT_LOG`.
pub(crate) fn parse_bisect_log(raw: &str) -> (Vec<BisectLogEntry>, Option<String>) {
    let mut entries = Vec::new();
    let mut first_bad_oid: Option<String> = None;
    let mut pending_comment: Option<(BisectLogAction, String, String)> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('#') {
            let rest = rest.trim();
            if let Some(after) = rest
                .strip_prefix("first bad commit:")
                .or_else(|| rest.strip_prefix("first 'bad' commit:"))
                .or_else(|| rest.strip_prefix("first new commit:"))
                .or_else(|| rest.strip_prefix("first 'new' commit:"))
            {
                if let Some((oid, _)) = parse_bracketed_oid_and_subject(after.trim()) {
                    first_bad_oid = Some(oid);
                }
                continue;
            }
            for (prefix, action) in [
                ("bad:", BisectLogAction::Bad),
                ("new:", BisectLogAction::Bad),
                ("good:", BisectLogAction::Good),
                ("old:", BisectLogAction::Good),
                ("skip:", BisectLogAction::Skip),
            ] {
                if let Some(after) = rest.strip_prefix(prefix) {
                    if let Some((oid, subject)) = parse_bracketed_oid_and_subject(after.trim()) {
                        pending_comment = Some((action, oid, subject));
                    }
                    break;
                }
            }
            continue;
        }

        let Some(after) = trimmed.strip_prefix("git bisect ") else {
            pending_comment = None;
            continue;
        };
        let mut parts = after.split_whitespace();
        let Some(verb) = parts.next() else {
            pending_comment = None;
            continue;
        };
        let action = match verb {
            "start" => BisectLogAction::Start,
            "good" | "old" => BisectLogAction::Good,
            "bad" | "new" => BisectLogAction::Bad,
            "skip" => BisectLogAction::Skip,
            _ => {
                pending_comment = None;
                continue;
            }
        };
        let arg_oid = parts
            .find(|tok| !tok.starts_with('-'))
            .map(|tok| tok.trim_matches('\'').trim_matches('"').to_string())
            .filter(|tok| !tok.is_empty());

        let (oid, subject) = match pending_comment.take() {
            Some((comment_action, comment_oid, comment_subject)) if comment_action == action => (
                arg_oid.or(Some(comment_oid)),
                (!comment_subject.is_empty()).then_some(comment_subject),
            ),
            _ => (arg_oid, None),
        };

        entries.push(BisectLogEntry {
            index: entries.len(),
            action,
            oid,
            subject,
            raw: trimmed.to_string(),
        });
    }

    (entries, first_bad_oid)
}

fn parse_bracketed_oid_and_subject(input: &str) -> Option<(String, String)> {
    let rest = input.strip_prefix('[')?;
    let end = rest.find(']')?;
    let oid = rest[..end].trim();
    if oid.is_empty() || oid.len() > 64 || !oid.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let subject = rest[end + 1..].trim().to_string();
    Some((oid.to_string(), subject))
}

fn short_oid(oid: &str) -> String {
    oid.trim().chars().take(7).collect()
}

fn estimated_bisect_steps(remaining_commits: usize) -> usize {
    if remaining_commits <= 1 {
        0
    } else {
        (usize::BITS - (remaining_commits - 1).leading_zeros()) as usize
    }
}

/// Inspects Git's bisect control files and `refs/bisect/*` to build [`BisectState`].
fn inspect_bisect(repo: &Path, bisect_log_path: &Path, warnings: &mut Vec<String>) -> BisectState {
    let raw_log = read_control(bisect_log_path, warnings).unwrap_or_default();
    let (log_entries, first_bad_oid) = parse_bisect_log(&raw_log);

    let start_ref = bisect_log_path
        .parent()
        .map(|dir| dir.join("BISECT_START"))
        .and_then(|path| read_control(&path, warnings))
        .map(|raw| short_ref(&raw))
        .filter(|s| !s.is_empty());

    let mut bad_ref: Option<String> = None;
    let mut good_refs: Vec<String> = Vec::new();
    let mut skip_refs: Vec<String> = Vec::new();
    match git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/bisect",
        ],
    ) {
        Ok(raw) => {
            for line in raw.lines() {
                let mut parts = line.split_whitespace();
                let Some(refname) = parts.next() else {
                    continue;
                };
                let Some(oid) = parts.next() else {
                    continue;
                };
                if refname == "refs/bisect/bad" || refname == "refs/bisect/new" {
                    bad_ref = Some(oid.to_string());
                } else if refname.starts_with("refs/bisect/good-")
                    || refname.starts_with("refs/bisect/old-")
                {
                    good_refs.push(oid.to_string());
                } else if refname.starts_with("refs/bisect/skip-") {
                    skip_refs.push(oid.to_string());
                }
            }
        }
        Err(err) => {
            warnings.push(format!(
                "cannot read bisect refs: {err}",
                err = err.message()
            ));
        }
    }

    let (remaining_commits, estimated_steps_left) = if first_bad_oid.is_some() {
        (Some(0), Some(0))
    } else if let (Some(bad), false) = (bad_ref.as_deref(), good_refs.is_empty()) {
        let mut args: Vec<&str> = Vec::with_capacity(4 + good_refs.len());
        args.push("rev-list");
        args.push("--count");
        args.push(bad);
        args.push("--not");
        for good in &good_refs {
            args.push(good.as_str());
        }
        match git_text(repo, &args) {
            Ok(out) => match out.trim().parse::<usize>() {
                Ok(count) => {
                    let steps = estimated_bisect_steps(count);
                    (Some(count.saturating_sub(1)), Some(steps))
                }
                Err(_) => (None, None),
            },
            Err(err) => {
                warnings.push(format!(
                    "cannot count remaining bisect commits: {err}",
                    err = err.message()
                ));
                (None, None)
            }
        }
    } else {
        (None, None)
    };

    let (current_oid, current_subject) =
        match git_text(repo, &["log", "-1", "--format=%H%x00%s", "HEAD"]) {
            Ok(raw) => {
                let trimmed = raw.trim_end_matches(['\r', '\n']);
                if let Some((oid, subj)) = trimmed.split_once('\0') {
                    (
                        (!oid.is_empty()).then(|| oid.to_string()),
                        (!subj.is_empty()).then(|| subj.to_string()),
                    )
                } else {
                    (None, None)
                }
            }
            Err(_) => (None, None),
        };

    let can_undo = log_entries.iter().any(|entry| {
        matches!(
            entry.action,
            BisectLogAction::Good | BisectLogAction::Bad | BisectLogAction::Skip
        )
    });

    BisectState {
        start_ref,
        current_oid,
        current_subject,
        bad_ref,
        good_refs,
        skip_refs,
        remaining_commits,
        estimated_steps_left,
        first_bad_oid,
        log_entries,
        can_undo,
    }
}

/// Derives `(current, total)` for the operation.
fn progress(
    kind: OperationKind,
    paths: &[PathBuf],
    marker: &Path,
    bisect: Option<&BisectState>,
    warnings: &mut Vec<String>,
) -> (Option<usize>, Option<usize>) {
    match kind {
        // The merge backend keeps a 1-based cursor and an end count.
        OperationKind::Rebase => {
            let current = read_counter(&marker.join("msgnum"), warnings);
            let total = read_counter(&marker.join("end"), warnings);
            (current, total)
        }
        // The apply backend (and `am`) use next/last, where `next` is the
        // patch about to be applied — already 1-based for the parked step.
        OperationKind::RebaseApply | OperationKind::ApplyMailbox => {
            let current = read_counter(&marker.join("next"), warnings);
            let total = read_counter(&marker.join("last"), warnings);
            (current, total)
        }
        // A multi-commit cherry-pick/revert records its plan in the sequencer.
        // `todo` still holds the step that is currently parked, so the 1-based
        // cursor is `done + 1` and the total is `done + todo`. A single-commit
        // pick writes no sequencer at all, which correctly yields no progress
        // rather than a fake "1 of 1".
        OperationKind::CherryPick | OperationKind::Revert => {
            let sequencer = sequencer_dir(paths);
            let todo =
                read_control(&sequencer.join("todo"), warnings).map(|s| count_todo_steps(&s));
            let Some(remaining) = todo else {
                return (None, None);
            };
            let done = read_control(&sequencer.join("done"), warnings)
                .map(|s| count_todo_steps(&s))
                .unwrap_or(0);
            let total = done + remaining;
            if total == 0 {
                return (None, None);
            }
            (Some(done + 1), Some(total))
        }
        OperationKind::Bisect => {
            let Some(state) = bisect else {
                return (None, None);
            };
            let Some(steps_left) = state.estimated_steps_left else {
                return (None, None);
            };
            let verdicts = state
                .log_entries
                .iter()
                .filter(|entry| entry.action != BisectLogAction::Start)
                .count();
            if state.first_bad_oid.is_some() || steps_left == 0 {
                let done = verdicts.max(1);
                return (Some(done), Some(done));
            }
            let current = verdicts + 1;
            let total = (verdicts + steps_left).max(current);
            (Some(current), Some(total))
        }
        OperationKind::Merge | OperationKind::SquashMerge => (None, None),
    }
}

/// The sequencer lives beside the other control files in the same git dir; its
/// path is one of the probe paths, so nothing re-invokes `rev-parse`.
fn sequencer_dir(paths: &[PathBuf]) -> PathBuf {
    paths[IDX_SEQUENCER].clone()
}

/// Strips a full ref name down to what a person would call it.
fn short_ref(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("refs/heads/")
        .or_else(|| trimmed.strip_prefix("refs/remotes/"))
        .or_else(|| trimmed.strip_prefix("refs/tags/"))
        .unwrap_or(trimmed)
        .to_string()
}

/// The branch the operation is being applied to.
fn head_ref_for(
    repo: &Path,
    kind: OperationKind,
    paths: &[PathBuf],
    bisect: Option<&BisectState>,
    warnings: &mut Vec<String>,
) -> Option<String> {
    if kind == OperationKind::Bisect {
        if let Some(start) = bisect.and_then(|b| b.start_ref.as_deref()) {
            if !start.is_empty() && start != "detached HEAD" {
                return Some(start.to_string());
            }
        }
    }
    // A rebase detaches HEAD, so the checked-out "branch" during one is the
    // rebase's own `head-name` record, not what `symbolic-ref` reports.
    let marker_head_name = match kind {
        OperationKind::Rebase => Some(paths[IDX_REBASE_MERGE].join("head-name")),
        OperationKind::RebaseApply | OperationKind::ApplyMailbox => {
            Some(paths[IDX_REBASE_APPLY].join("head-name"))
        }
        _ => None,
    };
    if let Some(path) = marker_head_name {
        if let Some(raw) = read_control(&path, warnings) {
            let name = short_ref(&raw);
            if !name.is_empty() && name != "detached HEAD" {
                return Some(name);
            }
        }
    }
    // Not a rebase (or head-name unreadable): ask for the live branch.
    // A detached HEAD is a legitimate answer of "no branch" (`Ok(None)`); a
    // read that failed is a degraded field and is reported in `warnings`, so
    // the label never presents an unreadable HEAD as a detached one.
    match symbolic_ref_target(repo, "HEAD") {
        Ok(target) => target
            .map(|raw| short_ref(&raw))
            .filter(|name| !name.is_empty()),
        Err(err) => {
            warnings.push(format!(
                "cannot read the checked-out branch: {err}",
                err = err.message()
            ));
            None
        }
    }
}

/// What is being brought in by the parked step.
fn incoming_ref_for(
    repo: &Path,
    kind: OperationKind,
    paths: &[PathBuf],
    bisect: Option<&BisectState>,
    paused_for_edit: bool,
    warnings: &mut Vec<String>,
) -> Option<String> {
    match kind {
        // MERGE_MSG holds git's own "Merge branch 'x' into y" sentence; its
        // first line names the merged branch far better than a raw OID.
        OperationKind::Merge => {
            let merge_msg = paths[IDX_MERGE_HEAD]
                .parent()
                .map(|dir| dir.join("MERGE_MSG"))?;
            if let Some(raw) = read_control(&merge_msg, warnings) {
                if let Some(first) = raw.lines().next() {
                    let first = first.trim();
                    if !first.is_empty() {
                        return Some(first.to_string());
                    }
                }
            }
            read_control(&paths[IDX_MERGE_HEAD], warnings)
                .and_then(|raw| describe_oid(repo, raw.trim()))
        }
        // A rebase's "incoming" is the commit paused for editing when stopped
        // on an `edit` step, or the base it is replaying onto otherwise.
        OperationKind::Rebase => {
            if paused_for_edit {
                read_control(&paths[IDX_REBASE_MERGE].join("stopped-sha"), warnings)
                    .or_else(|| read_control(&paths[IDX_REBASE_MERGE].join("amend"), warnings))
                    .and_then(|raw| describe_oid(repo, raw.trim()))
                    .or_else(|| {
                        read_control(&paths[IDX_REBASE_MERGE].join("onto"), warnings)
                            .and_then(|raw| describe_oid(repo, raw.trim()))
                    })
            } else {
                read_control(&paths[IDX_REBASE_MERGE].join("onto"), warnings)
                    .and_then(|raw| describe_oid(repo, raw.trim()))
            }
        }
        OperationKind::RebaseApply | OperationKind::ApplyMailbox => {
            read_control(&paths[IDX_REBASE_APPLY].join("onto"), warnings)
                .and_then(|raw| describe_oid(repo, raw.trim()))
        }
        OperationKind::CherryPick => read_control(&paths[IDX_CHERRY_PICK_HEAD], warnings)
            .and_then(|raw| describe_oid(repo, raw.trim())),
        OperationKind::Revert => read_control(&paths[IDX_REVERT_HEAD], warnings)
            .and_then(|raw| describe_oid(repo, raw.trim())),
        // SQUASH_MSG lists the squashed commits, newest first; the first
        // names what was brought in.
        OperationKind::SquashMerge => {
            read_control(&paths[IDX_SQUASH_MSG], warnings).and_then(|raw| {
                raw.lines()
                    .find_map(|line| line.strip_prefix("commit "))
                    .and_then(|oid| describe_oid(repo, oid))
            })
        }
        OperationKind::Bisect => {
            let state = bisect?;
            match (state.good_refs.first(), state.bad_ref.as_deref()) {
                (Some(good), Some(bad)) => Some(format!("{}..{}", short_oid(good), short_oid(bad))),
                (None, Some(bad)) => describe_oid(repo, bad),
                (Some(good), None) => describe_oid(repo, good),
                (None, None) => None,
            }
        }
    }
}

/// Renders an OID as `abc1234 subject`, falling back to the short OID.
///
/// The OID comes from a git-written control file and is passed to git as a
/// revision, so it is shape-checked before it can reach argv.
fn describe_oid(repo: &Path, oid: &str) -> Option<String> {
    let oid = oid.trim();
    if oid.is_empty() || oid.len() > 64 || !oid.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    git_text(repo, &["log", "-1", "--format=%h %s", oid])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| Some(oid.chars().take(7).collect()))
}

/// Unmerged index entries, capped at [`MAX_LISTED_CONFLICTS`], with the true
/// total beside them. A listing that could not be read is an error, never an
/// empty list. A rename-only conflict has stage entries and no markers, so
/// the index is read rather than the working tree.
pub(crate) fn conflicted_paths(repo: &Path) -> Result<(Vec<String>, usize), CommandError> {
    let raw = git_text(repo, &["diff", "--name-only", "--diff-filter=U", "-z"])?;
    let all: Vec<&str> = raw.split('\0').filter(|s| !s.is_empty()).collect();
    let total = all.len();
    let listed = all
        .into_iter()
        .take(MAX_LISTED_CONFLICTS)
        .map(str::to_string)
        .collect();
    Ok((listed, total))
}

/// [`conflicted_paths`], with a failed listing recorded as a warning.
fn conflicted_files(repo: &Path, warnings: &mut Vec<String>) -> (Vec<String>, usize) {
    match conflicted_paths(repo) {
        Ok(found) => found,
        Err(err) => {
            // An unreadable conflict list must not render as "no conflicts",
            // which would offer `continue` on an unresolved tree.
            warnings.push(format!(
                "cannot list conflicted files: {err}",
                err = err.message()
            ));
            (Vec::new(), 0)
        }
    }
}

/// Which verbs git will accept for this kind right now.
fn available_actions(
    kind: OperationKind,
    conflicted_total: usize,
    paused_for_edit: bool,
) -> Vec<OperationAction> {
    match kind {
        // `git merge --continue` refuses while the index has conflicts, and
        // there is no such thing as skipping a merge's single step.
        OperationKind::Merge | OperationKind::SquashMerge => {
            let mut actions = vec![OperationAction::Abort];
            if conflicted_total == 0 {
                actions.push(OperationAction::Continue);
            }
            actions
        }
        OperationKind::Rebase if paused_for_edit && conflicted_total == 0 => {
            vec![OperationAction::Abort, OperationAction::Continue]
        }
        OperationKind::Rebase
        | OperationKind::RebaseApply
        | OperationKind::ApplyMailbox
        | OperationKind::CherryPick
        | OperationKind::Revert => {
            let mut actions = vec![OperationAction::Abort, OperationAction::Skip];
            if conflicted_total == 0 {
                actions.push(OperationAction::Continue);
            }
            actions
        }
        // `git bisect reset` is the only escape; there is nothing to continue
        // or skip without a good/bad verdict, which this surface does not take.
        OperationKind::Bisect => vec![OperationAction::Abort],
    }
}

/// The argv an action would execute, for the write gate to judge.
///
/// Rendering and execution share this function so the line the harness judges
/// is exactly the line that runs — the same plan-vs-execute discipline the
/// restack path already follows.
pub fn action_argv(kind: OperationKind, action: OperationAction) -> Vec<&'static str> {
    // Bisect's escape is `reset`, not `--abort`; every other kind takes the
    // long-flag form.
    if kind == OperationKind::Bisect {
        return vec!["git", "bisect", "reset"];
    }
    // A squash merge records no `MERGE_HEAD`, so `merge --abort` refuses it;
    // `reset --merge` is what restores the pre-merge tree. Concluding it is a
    // plain commit, which git takes the message of from `SQUASH_MSG`. It has
    // no step to skip, so `available_actions` never offers `Skip` and
    // `run_action_with` refuses it before this is rendered.
    if kind == OperationKind::SquashMerge {
        return match action {
            OperationAction::Continue => vec!["git", "commit", "--no-edit"],
            OperationAction::Abort | OperationAction::Skip => vec!["git", "reset", "--merge"],
        };
    }
    let sub = kind.recovery_subcommand();
    match action {
        OperationAction::Abort => vec!["git", sub, "--abort"],
        OperationAction::Skip => vec!["git", sub, "--skip"],
        OperationAction::Continue => match kind {
            // `git merge --continue` exists but opens an editor for the merge
            // message; `--no-edit` is not accepted alongside it. Concluding the
            // merge with an explicit no-edit commit is the same operation with
            // a bounded, non-interactive shape.
            OperationKind::Merge => vec!["git", "commit", "--no-edit"],
            // cherry-pick/revert take --no-edit; rebase and am do not accept
            // it on --continue and rely on the neutralized editor instead.
            OperationKind::CherryPick | OperationKind::Revert => {
                vec!["git", sub, "--continue", "--no-edit"]
            }
            _ => vec!["git", sub, "--continue"],
        },
    }
}

/// Runs a recovery verb against `repo_path`, judging it through `judge` first.
///
/// Takes the repository mutation lock for the same reason every other writer
/// does: a concurrent stage or commit landing between the detection and the
/// verb would make the verb act on an index the user never saw.
///
/// `judge` receives the exact argv that is about to run and is invoked **under
/// the lock**, closing the plan-vs-execute gap. Detecting the kind, judging it,
/// and only then taking the lock would let a concurrent abort change the
/// operation in between — so the gate would approve `git rebase --abort` while
/// `git cherry-pick --abort` is what actually ran. This mirrors the discipline
/// `prepare_restack` already documents.
///
/// `judge` is generic so this module stays free of any harness types; the
/// command layer passes the real write gate, tests pass a recorder.
pub fn run_action_with<J, V>(
    repo_path: &str,
    action: OperationAction,
    judge: J,
) -> Result<(V, String), CommandError>
where
    J: FnOnce(&[&str]) -> Result<V, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    let lock = repo_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    // Re-detect under the lock. Detecting outside it and acting inside would
    // let a concurrent abort land first, turning this call into
    // `git rebase --abort` against a repository with no rebase — which errors
    // in a way the user cannot act on.
    let Some(operation) = detect(&repo)? else {
        return Err(
            "No merge, rebase, cherry-pick, revert or bisect is in progress in this repository."
                .into(),
        );
    };
    if !operation.allows(action) {
        return Err(format!(
            "Cannot {} this {}{}.",
            action.label(),
            operation.kind.label(),
            if action == OperationAction::Continue && operation.has_conflicts() {
                format!(
                    " while {} file{} still ha{} conflict markers",
                    operation.conflicted_total,
                    if operation.conflicted_total == 1 {
                        ""
                    } else {
                        "s"
                    },
                    if operation.conflicted_total == 1 {
                        "s"
                    } else {
                        "ve"
                    },
                )
            } else {
                String::new()
            }
        )
        .into());
    }

    let argv = action_argv(operation.kind, action);
    // Judged inside the lock, from the same rendering that runs below. A
    // refusal returns before anything is executed.
    let verdict = judge(&argv)?;
    if action == OperationAction::Continue {
        // An external editor can `git add` a file that still contains markers:
        // stage zero alone does not establish a finished resolution. Ask Git
        // to check the staged changes, including its configured marker width.
        // Disable ordinary whitespace checks: resolution integrity must not
        // introduce a formatting policy into an existing repository.
        git_text(&repo, &[
            "-c", "core.whitespace=-blank-at-eol,-blank-at-eof,-space-before-tab,-indent-with-non-tab,-tab-in-indent,cr-at-eol",
            "diff", "--cached", "--check", "--no-ext-diff", "--no-color",
        ]).map_err(|error| error.wrap(|error| format!("Cannot continue: the staged integrity check failed. Review the staged changes. {error}")))?;
    }
    // argv[0] is the program name the gate judges; git itself takes the rest.
    let args: Vec<&str> = argv[1..].to_vec();
    // `rebase --continue` and `am --continue` resolve a commit message through
    // the editor and accept no `--no-edit`. They are only non-blocking because
    // `git_command` pins GIT_EDITOR to `true`; without that this call would
    // hang until the command timeout. See git_cli::git_command.
    let output = git_text(&repo, &args)?;
    Ok((verdict, output))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    #[test]
    fn probe_indices_match_probe_order() {
        // The path vector is parallel to PROBE_ORDER, and every lookup below
        // addresses it by these constants. If the list is reordered without
        // updating them, detection reads the wrong control file for refs and
        // progress — a silent wrong answer. This makes that a test failure.
        assert_eq!(PROBE_ORDER[IDX_REBASE_MERGE], "rebase-merge");
        assert_eq!(PROBE_ORDER[IDX_REBASE_APPLY], "rebase-apply");
        assert_eq!(PROBE_ORDER[IDX_MERGE_HEAD], "MERGE_HEAD");
        assert_eq!(PROBE_ORDER[IDX_SQUASH_MSG], "SQUASH_MSG");
        assert_eq!(PROBE_ORDER[IDX_CHERRY_PICK_HEAD], "CHERRY_PICK_HEAD");
        assert_eq!(PROBE_ORDER[IDX_REVERT_HEAD], "REVERT_HEAD");
        assert_eq!(PROBE_ORDER[IDX_SEQUENCER], "sequencer");
        assert_eq!(PROBE_ORDER[IDX_BISECT_LOG], "BISECT_LOG");
    }

    #[test]
    fn bisect_reports_progress_range_refs_and_structured_log() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let git = |args: &[&str]| crate::test_support::git_in(repo, args);
        git(&["init", "-q", "-b", "main", "."]);
        git(&["config", "user.email", "t@gitpulse.local"]);
        git(&["config", "user.name", "Tester"]);
        for i in 1..=6 {
            std::fs::write(repo.join("seq.txt"), format!("{i}\n")).unwrap();
            git(&["add", "."]);
            git(&["commit", "-qm", &format!("commit {i}")]);
        }
        crate::test_support::trust_repo(repo);

        let first_oid = git_text(repo, &["rev-list", "--max-parents=0", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let head_oid = git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        git(&["bisect", "start", &head_oid, &first_oid]);
        let parked = detect(repo)
            .unwrap()
            .expect("active bisect should be detected");
        assert_eq!(parked.kind, OperationKind::Bisect);
        assert_eq!(parked.head_ref.as_deref(), Some("main"));
        assert!(parked.current_step.is_some());
        assert!(parked.total_steps.is_some());
        assert!(parked.current_step.unwrap() <= parked.total_steps.unwrap());
        let expected_range = format!("{}..{}", short_oid(&first_oid), short_oid(&head_oid));
        assert_eq!(
            parked.incoming_ref.as_deref(),
            Some(expected_range.as_str())
        );

        let bisect = parked.bisect.as_ref().expect("bisect state present");
        assert_eq!(bisect.start_ref.as_deref(), Some("main"));
        assert_eq!(bisect.bad_ref.as_deref(), Some(head_oid.as_str()));
        assert_eq!(bisect.good_refs, vec![first_oid.clone()]);
        assert!(!bisect.can_undo);
        assert!(
            bisect
                .log_entries
                .iter()
                .any(|e| e.action == BisectLogAction::Start),
            "expected start entry in BISECT_LOG"
        );

        git(&["bisect", "good"]);
        let after_good = detect(repo).unwrap().expect("bisect still active");
        let bisect_after = after_good.bisect.as_ref().expect("bisect state present");
        assert!(bisect_after.can_undo);
        assert!(
            bisect_after
                .log_entries
                .iter()
                .any(|e| e.action == BisectLogAction::Good),
            "expected good entry in BISECT_LOG"
        );

        git(&["bisect", "reset"]);
        assert!(detect(repo).unwrap().is_none());
    }

    #[test]
    fn a_bare_squash_merge_is_a_parked_operation() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let git = |args: &[&str]| crate::test_support::git_in(repo, args);
        git(&["init", "-q", "-b", "main", "."]);
        git(&["config", "user.email", "t@gitpulse.local"]);
        git(&["config", "user.name", "Tester"]);
        std::fs::write(repo.join("a.txt"), "base\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        git(&["switch", "-qc", "side"]);
        std::fs::write(repo.join("b.txt"), "side\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "side"]);
        git(&["switch", "-q", "main"]);
        git(&["merge", "--squash", "side"]);
        crate::test_support::trust_repo(repo);
        let parked = detect(repo)
            .unwrap()
            .expect("a staged squash read as an idle repository");
        assert_eq!(parked.kind, OperationKind::SquashMerge);
        assert_eq!(parked.kind.label(), "squash merge");
        assert_eq!(
            parked.available,
            [OperationAction::Abort, OperationAction::Continue]
        );
        assert_eq!(
            action_argv(OperationKind::SquashMerge, OperationAction::Abort),
            ["git", "reset", "--merge"]
        );

        // Continuing is a bare commit, and git writes the squash's own message.
        let continued = action_argv(OperationKind::SquashMerge, OperationAction::Continue);
        assert_eq!(continued, ["git", "commit", "--no-edit"]);
        git(&continued[1..]);
        assert_eq!(detect(repo).unwrap(), None);
        assert!(
            git_text(repo, &["log", "-1", "--format=%B"])
                .unwrap()
                .contains("Squashed commit"),
            "the commit did not take SQUASH_MSG"
        );
    }

    /// `SQUASH_MSG` outlives a squash committed with `-m`: with the index equal
    /// to HEAD that is a leftover file, not a parked squash.
    #[test]
    fn a_leftover_squash_message_with_a_clean_index_is_idle() {
        let repo = crate::test_support::git_repo();
        let root = repo.path().canonicalize().unwrap();
        crate::test_support::git_in(&root, &["commit", "--allow-empty", "-q", "-m", "base"]);
        std::fs::write(
            root.join(".git/SQUASH_MSG"),
            "Squashed commit of the following:\n",
        )
        .unwrap();
        assert_eq!(detect_kind(&root).unwrap(), None);
        assert!(detect(&root).unwrap().is_none());
    }

    #[test]
    fn a_parked_squash_is_undone_by_reset_merge() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let git = |args: &[&str]| crate::test_support::git_in(repo, args);
        git(&["init", "-q", "-b", "main", "."]);
        git(&["config", "user.email", "t@gitpulse.local"]);
        git(&["config", "user.name", "Tester"]);
        std::fs::write(repo.join("a.txt"), "base\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        git(&["switch", "-qc", "side"]);
        std::fs::write(repo.join("b.txt"), "side\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "side"]);
        git(&["switch", "-q", "main"]);
        git(&["merge", "--squash", "side"]);
        crate::test_support::trust_repo(repo);
        let abort = action_argv(OperationKind::SquashMerge, OperationAction::Abort);
        git(&abort[1..]);
        assert_eq!(detect(repo).unwrap(), None);
        assert!(git_text(repo, &["status", "--porcelain"])
            .unwrap()
            .is_empty());
    }

    /// `git cherry-pick A B` that conflicted on A and was resolved with
    /// `git commit` has no `CHERRY_PICK_HEAD`, but `.git/sequencer` still holds
    /// B and git still reports the operation as in progress.
    #[test]
    fn a_multi_commit_cherry_pick_between_steps_is_still_parked() {
        let dir = crate::test_support::repo_parked_in_a_sequence(false);
        let repo = dir.path();
        assert!(!repo.join(".git/CHERRY_PICK_HEAD").exists());
        assert_eq!(detect_kind(repo).unwrap(), Some(OperationKind::CherryPick));
        let parked = detect(repo)
            .unwrap()
            .expect("a parked sequence read as idle");
        assert_eq!(parked.kind, OperationKind::CherryPick);
        assert!(parked.allows(OperationAction::Continue));
        assert!(parked.allows(OperationAction::Abort));
        assert_eq!(parked.total_steps, Some(2));

        let abort = action_argv(OperationKind::CherryPick, OperationAction::Abort);
        crate::test_support::git_in(repo, &abort[1..]);
        assert_eq!(detect(repo).unwrap(), None);
    }

    #[test]
    fn a_multi_commit_revert_between_steps_is_still_parked() {
        let dir = crate::test_support::repo_parked_in_a_sequence(true);
        let repo = dir.path();
        assert!(!repo.join(".git/REVERT_HEAD").exists());
        assert_eq!(detect_kind(repo).unwrap(), Some(OperationKind::Revert));
        let parked = detect(repo)
            .unwrap()
            .expect("a parked sequence read as idle");
        assert_eq!(parked.kind, OperationKind::Revert);
        assert!(parked.allows(OperationAction::Continue));
        assert!(parked.allows(OperationAction::Abort));

        let r#continue = action_argv(OperationKind::Revert, OperationAction::Continue);
        crate::test_support::git_in(repo, &r#continue[1..]);
        assert_eq!(detect(repo).unwrap(), None, "the sequence finished");
    }

    #[test]
    fn an_idle_repository_with_no_sequencer_is_idle() {
        let dir = crate::test_support::git_repo();
        crate::test_support::git_in(dir.path(), &["commit", "--allow-empty", "-q", "-m", "base"]);
        assert_eq!(detect(dir.path()).unwrap(), None);
        // An empty sequencer directory (no todo) is not an operation: git
        // itself reports nothing in progress.
        std::fs::create_dir(dir.path().join(".git/sequencer")).unwrap();
        assert_eq!(detect(dir.path()).unwrap(), None);
    }

    /// A rebase keeps the lead even when a sequencer directory sits beside it.
    #[test]
    fn a_rebase_outranks_a_sequencer_directory() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<PathBuf> = PROBE_ORDER
            .iter()
            .map(|probe| dir.path().join(probe))
            .collect();
        std::fs::create_dir_all(&paths[IDX_REBASE_MERGE]).unwrap();
        std::fs::create_dir_all(&paths[IDX_SEQUENCER]).unwrap();
        std::fs::write(paths[IDX_SEQUENCER].join("todo"), "pick abc one\n").unwrap();
        let mut warnings = Vec::new();
        let (kind, _) = classify(dir.path(), &paths, &mut warnings)
            .unwrap()
            .unwrap();
        assert_eq!(kind, OperationKind::Rebase);
    }

    #[test]
    fn the_sequencer_todo_names_the_operation_and_an_unreadable_one_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<PathBuf> = PROBE_ORDER
            .iter()
            .map(|probe| dir.path().join(probe))
            .collect();
        let sequencer = &paths[IDX_SEQUENCER];
        std::fs::create_dir_all(sequencer).unwrap();
        let todo = sequencer.join("todo");
        let kind_for = |paths: &[PathBuf]| {
            let mut warnings = Vec::new();
            let found = classify(dir.path(), paths, &mut warnings)
                .unwrap()
                .map(|(kind, _)| kind);
            (found, warnings)
        };

        std::fs::write(&todo, "# comment\n\nrevert abc one\npick def two\n").unwrap();
        assert_eq!(kind_for(&paths).0, Some(OperationKind::Revert));
        std::fs::write(&todo, "pick abc one\n").unwrap();
        assert_eq!(kind_for(&paths).0, Some(OperationKind::CherryPick));

        // Nothing left to run: not an operation.
        std::fs::write(&todo, "# only comments\n").unwrap();
        assert_eq!(kind_for(&paths).0, None);
        std::fs::remove_file(&todo).unwrap();
        assert_eq!(kind_for(&paths).0, None);

        // A verb this reader does not know is still a sequencer git will
        // resume: reported, with a warning, never as idle.
        std::fs::write(&todo, "frobnicate abc one\n").unwrap();
        let (found, warnings) = kind_for(&paths);
        assert_eq!(found, Some(OperationKind::CherryPick));
        assert!(!warnings.is_empty());
    }

    #[test]
    fn probe_order_puts_rebase_ahead_of_the_sequencer_heads() {
        // An interactive rebase parked on a conflicted pick can leave
        // CHERRY_PICK_HEAD beside rebase-merge/. Offering `cherry-pick
        // --abort` there does not unwind the rebase.
        let rebase = PROBE_ORDER
            .iter()
            .position(|p| *p == "rebase-merge")
            .unwrap();
        let cherry = PROBE_ORDER
            .iter()
            .position(|p| *p == "CHERRY_PICK_HEAD")
            .unwrap();
        let revert = PROBE_ORDER
            .iter()
            .position(|p| *p == "REVERT_HEAD")
            .unwrap();
        assert!(rebase < cherry);
        assert!(rebase < revert);
    }

    #[test]
    fn every_probe_classifies() {
        // classify() errors on an unhandled probe rather than silently
        // reporting "idle"; this pins that PROBE_ORDER and the match stay in
        // lockstep when a kind is added.
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<PathBuf> = PROBE_ORDER
            .iter()
            .map(|probe| dir.path().join(probe))
            .collect();
        for (index, probe) in PROBE_ORDER.iter().enumerate() {
            let path = &paths[index];
            if *probe == "rebase-merge" || *probe == "rebase-apply" || *probe == "sequencer" {
                std::fs::create_dir_all(path).unwrap();
                if *probe == "sequencer" {
                    // A directory in git too: a file there reads as "no todo"
                    // on Windows, which is not a classification.
                    std::fs::write(path.join("todo"), "pick deadbeef one\n").unwrap();
                }
            } else {
                std::fs::write(path, "deadbeef\n").unwrap();
            }
            let mut warnings = Vec::new();
            let found = classify(dir.path(), &paths, &mut warnings).unwrap();
            assert!(found.is_some(), "{probe} did not classify");
            std::fs::remove_dir_all(path)
                .or_else(|_| std::fs::remove_file(path))
                .unwrap();
        }
    }

    #[test]
    fn rebase_apply_is_told_apart_from_am_by_its_marker() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<PathBuf> = PROBE_ORDER
            .iter()
            .map(|probe| dir.path().join(probe))
            .collect();
        let apply = &paths[IDX_REBASE_APPLY];
        std::fs::create_dir_all(apply).unwrap();

        std::fs::write(apply.join("applying"), "").unwrap();
        let mut warnings = Vec::new();
        assert_eq!(
            classify(dir.path(), &paths, &mut warnings)
                .unwrap()
                .unwrap()
                .0,
            OperationKind::ApplyMailbox
        );
        assert!(warnings.is_empty());

        std::fs::remove_file(apply.join("applying")).unwrap();
        std::fs::write(apply.join("rebasing"), "").unwrap();
        let mut warnings = Vec::new();
        assert_eq!(
            classify(dir.path(), &paths, &mut warnings)
                .unwrap()
                .unwrap()
                .0,
            OperationKind::RebaseApply
        );
        assert!(warnings.is_empty());

        // Neither marker: falls back to rebase AND says so.
        std::fs::remove_file(apply.join("rebasing")).unwrap();
        let mut warnings = Vec::new();
        assert_eq!(
            classify(dir.path(), &paths, &mut warnings)
                .unwrap()
                .unwrap()
                .0,
            OperationKind::RebaseApply
        );
        assert_eq!(warnings.len(), 1, "fallback must be recorded, not silent");
    }

    #[test]
    fn todo_counting_ignores_comments_and_blanks() {
        let todo = "pick abc1 one\n\n# comment\npick abc2 two\n   \n#\npick abc3 three\n";
        assert_eq!(count_todo_steps(todo), 3);
        assert_eq!(count_todo_steps(""), 0);
        assert_eq!(count_todo_steps("# only a comment\n"), 0);
    }

    #[test]
    fn continue_is_withheld_while_conflicts_remain() {
        for kind in [
            OperationKind::Merge,
            OperationKind::Rebase,
            OperationKind::RebaseApply,
            OperationKind::ApplyMailbox,
            OperationKind::CherryPick,
            OperationKind::Revert,
        ] {
            let blocked = available_actions(kind, 3, false);
            assert!(
                !blocked.contains(&OperationAction::Continue),
                "{kind:?} offered continue with conflicts outstanding"
            );
            assert!(
                blocked.contains(&OperationAction::Abort),
                "{kind:?} must always abort"
            );
            let clear = available_actions(kind, 0, false);
            assert!(
                clear.contains(&OperationAction::Continue),
                "{kind:?} withheld continue on a clean index"
            );
        }
    }

    #[test]
    fn rebase_paused_for_edit_offers_continue_and_abort() {
        let actions = available_actions(OperationKind::Rebase, 0, true);
        assert_eq!(
            actions,
            vec![OperationAction::Abort, OperationAction::Continue]
        );
    }

    #[test]
    fn bisect_only_offers_abort_and_maps_to_reset() {
        assert_eq!(
            available_actions(OperationKind::Bisect, 0, false),
            vec![OperationAction::Abort]
        );
        assert_eq!(
            action_argv(OperationKind::Bisect, OperationAction::Abort),
            vec!["git", "bisect", "reset"]
        );
    }

    #[test]
    fn merge_never_offers_skip() {
        for conflicts in [0, 5] {
            assert!(!available_actions(OperationKind::Merge, conflicts, false)
                .contains(&OperationAction::Skip));
        }
    }

    #[test]
    fn action_argv_is_non_interactive_for_every_kind_and_verb() {
        // A verb that opens an editor hangs until the 90s command timeout and
        // then reports a timeout instead of a result. Every rendered line must
        // either carry --no-edit or be a form that takes no message at all.
        for kind in [
            OperationKind::Merge,
            OperationKind::Rebase,
            OperationKind::RebaseApply,
            OperationKind::ApplyMailbox,
            OperationKind::CherryPick,
            OperationKind::Revert,
            OperationKind::Bisect,
        ] {
            for action in [
                OperationAction::Abort,
                OperationAction::Continue,
                OperationAction::Skip,
            ] {
                let argv = action_argv(kind, action);
                assert_eq!(argv[0], "git", "{kind:?}/{action:?} must render a git line");
                assert!(argv.len() >= 3, "{kind:?}/{action:?} rendered {argv:?}");
                assert!(
                    !argv.iter().any(|a| a.is_empty()),
                    "{kind:?}/{action:?} rendered an empty argument"
                );
            }
        }
        // The merge conclusion is a commit, and it must be --no-edit.
        assert_eq!(
            action_argv(OperationKind::Merge, OperationAction::Continue),
            vec!["git", "commit", "--no-edit"]
        );
        assert_eq!(
            action_argv(OperationKind::CherryPick, OperationAction::Continue),
            vec!["git", "cherry-pick", "--continue", "--no-edit"]
        );
    }

    #[test]
    fn short_ref_strips_only_known_namespaces() {
        assert_eq!(short_ref("refs/heads/main\n"), "main");
        assert_eq!(short_ref("refs/remotes/origin/main"), "origin/main");
        assert_eq!(short_ref("refs/tags/v1.0"), "v1.0");
        // A branch literally named like a path keeps its shape.
        assert_eq!(short_ref("feature/refs/heads/x"), "feature/refs/heads/x");
        assert_eq!(short_ref("  detached  "), "detached");
    }

    #[test]
    fn control_reads_separate_absent_from_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let mut warnings = Vec::new();
        // Absent is not a degradation.
        assert_eq!(read_control(&dir.path().join("nope"), &mut warnings), None);
        assert!(warnings.is_empty());

        // Over-cap is a degradation, and is reported rather than read.
        let big = dir.path().join("big");
        std::fs::write(&big, vec![b'x'; (MAX_CONTROL_FILE_BYTES + 1) as usize]).unwrap();
        assert_eq!(read_control(&big, &mut warnings), None);
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn counters_reject_non_numeric_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("msgnum");
        std::fs::write(&path, "not-a-number\n").unwrap();
        let mut warnings = Vec::new();
        assert_eq!(read_counter(&path, &mut warnings), None);
        assert_eq!(warnings.len(), 1);

        std::fs::write(&path, "  7\n").unwrap();
        let mut warnings = Vec::new();
        assert_eq!(read_counter(&path, &mut warnings), Some(7));
        assert!(warnings.is_empty());
    }

    #[test]
    fn describe_oid_refuses_anything_that_is_not_an_oid() {
        let dir = tempfile::tempdir().unwrap();
        // Never reaches git: shape check fails first, so no argv injection is
        // possible through a corrupt control file.
        assert_eq!(
            describe_oid(dir.path(), "--upload-pack=touch /tmp/pwn"),
            None
        );
        assert_eq!(describe_oid(dir.path(), ""), None);
        assert_eq!(describe_oid(dir.path(), "refs/heads/main"), None);
        assert_eq!(describe_oid(dir.path(), &"a".repeat(65)), None);
    }

    /// The probe paths are computed, no longer asked of `git rev-parse
    /// --git-path`; git stays the oracle in every layout that resolves them
    /// differently.
    #[test]
    fn control_paths_match_git_rev_parse() {
        use crate::test_support::git_in;
        let main = crate::test_support::git_repo();
        // Plain, not `canonicalize`: `linked` is handed to git as an argument,
        // and git cannot create a worktree at a `\\?\` path.
        let plain =
            |path: &std::path::Path| crate::engine::process::canonicalize_plain(path).unwrap();
        let root = plain(main.path());
        git_in(&root, &["commit", "--allow-empty", "-q", "-m", "base"]);
        let holder = tempfile::tempdir().unwrap();
        let linked = plain(holder.path()).join("linked");
        git_in(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                linked.to_str().unwrap(),
            ],
        );
        let bare_dir = tempfile::tempdir().unwrap();
        let bare = plain(bare_dir.path());
        git_in(&bare, &["init", "--bare", "-q"]);

        // Probe files mostly do not exist, so compare through their parent.
        let normal = |path: PathBuf| -> PathBuf {
            let parent = path.parent().unwrap().canonicalize().unwrap();
            parent.join(path.file_name().unwrap())
        };
        for repo in [&root, &linked, &bare] {
            let ours: Vec<PathBuf> = resolve_control_paths(repo)
                .expect("computed paths")
                .into_iter()
                .map(normal)
                .collect();
            let mut args = vec!["rev-parse"];
            for probe in PROBE_ORDER {
                args.push("--git-path");
                args.push(probe);
            }
            let out = std::process::Command::new("git")
                .args(&args)
                .current_dir(repo)
                .output_locked()
                .expect("git rev-parse");
            assert!(out.status.success());
            let theirs: Vec<PathBuf> = String::from_utf8(out.stdout)
                .unwrap()
                .lines()
                .map(|line| {
                    let path = Path::new(line);
                    normal(if path.is_absolute() {
                        path.to_path_buf()
                    } else {
                        repo.join(path)
                    })
                })
                .collect();
            assert_eq!(ours, theirs, "layout at {}", repo.display());
        }
        // A linked worktree's state is its own, not the main worktree's.
        assert_ne!(
            resolve_control_paths(&linked).unwrap(),
            resolve_control_paths(&root).unwrap()
        );
    }

    /// Detection spawns nothing on an idle repository any more.
    #[test]
    fn detecting_an_idle_repository_starts_no_process() {
        let repo = crate::test_support::git_repo();
        let root = repo.path().canonicalize().unwrap();
        assert!(detect(&root).unwrap().is_none());
        // The log is keyed by working directory and this repository is fresh,
        // so nothing a concurrent test spawns can land here.
        let spawned = crate::engine::process::spawn_log::spawns_in(&root);
        assert!(spawned.is_empty(), "spawned: {spawned:?}");
    }

    /// A `sequencer` that is a file, not a directory, is still a parked
    /// operation that says why it could not be read, whatever the OS answers
    /// to opening a path beneath a file.
    #[test]
    fn a_sequencer_that_is_a_file_is_a_warned_cherry_pick() {
        let repo = crate::test_support::git_repo();
        let root = repo.path().canonicalize().unwrap();
        std::fs::write(root.join(".git").join("sequencer"), "deadbeef\n").unwrap();
        let paths = resolve_control_paths(&root).unwrap();
        let mut warnings = Vec::new();
        let (kind, _) = classify(&root, &paths, &mut warnings).unwrap().unwrap();
        assert_eq!(kind, OperationKind::CherryPick);
        assert!(
            warnings.iter().any(|w| w.contains("is not a directory")),
            "{warnings:?}"
        );
    }

    /// The kind alone is the kind the full report names, for every probe, and
    /// is read without starting a process even when an operation is parked.
    #[test]
    fn detect_kind_names_what_detect_names_without_a_process() {
        let repo = crate::test_support::git_repo();
        let root = repo.path().canonicalize().unwrap();
        assert_eq!(detect_kind(&root).unwrap(), None);
        let git_dir = root.join(".git");
        let head = "deadbeef\n";
        for probe in PROBE_ORDER {
            let path = git_dir.join(probe);
            if *probe == "rebase-merge" || *probe == "rebase-apply" {
                std::fs::create_dir_all(&path).unwrap();
            } else {
                std::fs::write(&path, head).unwrap();
            }
            // A leftover SQUASH_MSG is a parked squash only while something is
            // staged, which is the one answer that costs a process.
            let allowed = if *probe == "SQUASH_MSG" {
                std::fs::write(root.join("staged.txt"), "x\n").unwrap();
                crate::test_support::git_in(&root, &["add", "staged.txt"]);
                1
            } else {
                0
            };
            let before = crate::engine::process::spawn_log::spawns_in(&root).len();
            let kind = detect_kind(&root).unwrap();
            assert_eq!(
                crate::engine::process::spawn_log::spawns_in(&root).len(),
                before + allowed,
                "{probe}: reading the kind started the wrong number of processes"
            );
            let full = detect(&root).unwrap().map(|op| op.kind);
            assert!(kind.is_some(), "{probe} was not classified");
            assert_eq!(kind, full, "{probe}");
            if *probe == "SQUASH_MSG" {
                crate::test_support::git_in(&root, &["reset", "-q", "--", "staged.txt"]);
                std::fs::remove_file(root.join("staged.txt")).unwrap();
            }
            std::fs::remove_dir_all(&path)
                .or_else(|_| std::fs::remove_file(&path))
                .unwrap();
        }
        assert_eq!(detect_kind(&root).unwrap(), None);
    }

    fn head_ref_of(repo: &Path) -> (Option<String>, Vec<String>) {
        // A merge reads no control file, so no path is consulted.
        let paths: Vec<PathBuf> = Vec::new();
        let mut warnings = Vec::new();
        let head = head_ref_for(repo, OperationKind::Merge, &paths, None, &mut warnings);
        (head, warnings)
    }

    #[test]
    fn head_ref_names_the_checked_out_branch_without_warning() {
        let repo = crate::test_support::git_repo();
        let root = repo.path().canonicalize().unwrap();
        assert_eq!(head_ref_of(&root), (Some("main".to_string()), Vec::new()));
    }

    #[test]
    fn a_detached_head_is_no_branch_and_no_warning() {
        use crate::test_support::git_in;
        let repo = crate::test_support::git_repo();
        let root = repo.path().canonicalize().unwrap();
        git_in(&root, &["commit", "--allow-empty", "-q", "-m", "base"]);
        git_in(&root, &["checkout", "-q", "--detach"]);
        assert_eq!(head_ref_of(&root), (None, Vec::new()));
    }

    /// A HEAD that could not be read is not a detached HEAD: the label stays
    /// empty but the report says the read failed.
    #[test]
    fn a_failed_head_read_is_reported_not_taken_for_detached() {
        let dir = tempfile::tempdir().unwrap();
        let (head, warnings) = head_ref_of(dir.path());
        assert_eq!(head, None);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("cannot read the checked-out branch"),
            "{warnings:?}"
        );
    }
}

#[cfg(test)]
#[path = "repo_op_adv_tests.rs"]
mod adv_tests;
