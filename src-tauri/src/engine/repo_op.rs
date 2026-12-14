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

/// Verdict passed to `git bisect <verdict>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BisectVerdict {
    Good,
    Bad,
    Skip,
}

impl BisectVerdict {
    /// The git subcommand argument for this verdict.
    pub fn as_str(self) -> &'static str {
        match self {
            BisectVerdict::Good => "good",
            BisectVerdict::Bad => "bad",
            BisectVerdict::Skip => "skip",
        }
    }
}

/// Summary of a commit referenced by git bisect (e.g., culprit or candidate).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BisectCommitSummary {
    pub oid: String,
    pub subject: String,
}

/// One structured entry parsed from `BISECT_LOG`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BisectLogEntry {
    /// Bisect verb recorded in the log (`start`, `good`, `bad`, `skip`).
    pub action: String,
    /// Commit OID associated with this step, if any.
    pub oid: Option<String>,
    /// Commit subject captured from git's preceding comment line, if any.
    pub subject: Option<String>,
}

/// Structured state of a per-worktree git bisect session.
///
/// Read directly from the worktree's private git directory (`BISECT_LOG`,
/// `BISECT_START`, `BISECT_EXPECTED_REV`) and `refs/bisect/*` so the UI never
/// scrapes raw terminal output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BisectStatus {
    pub active: bool,
    /// Branch name or commit OID recorded in `BISECT_START`.
    pub start_ref: Option<String>,
    /// Commit OID currently checked out for testing (`BISECT_EXPECTED_REV`).
    pub current_oid: Option<String>,
    /// Short human-facing description (`abc1234 subject`) of `current_oid`.
    pub current_commit: Option<String>,
    /// 1-based step counter when both good and bad bounds are set.
    pub current_step: Option<usize>,
    /// Estimated total steps for the bisect when both bounds are set.
    pub total_steps: Option<usize>,
    /// Number of untested commits remaining in the suspect range.
    pub remaining_commits: Option<usize>,
    /// Rough remaining step count (`ceil(log2(remaining_commits))`).
    pub estimated_steps_remaining: Option<usize>,
    /// Current `refs/bisect/bad` OID, if set.
    pub bad_oid: Option<String>,
    /// Current `refs/bisect/good-*` OIDs.
    pub good_oids: Vec<String>,
    /// Current `refs/bisect/skip-*` OIDs.
    pub skipped_oids: Vec<String>,
    /// First bad commit identified by git bisect, when concluded.
    pub culprit: Option<BisectCommitSummary>,
    /// Possible first bad commits when only skipped commits remain.
    pub possible_culprits: Vec<BisectCommitSummary>,
    /// True when git reported that only skipped commits are left to test.
    pub only_skipped_left: bool,
    /// Structured entries parsed from `BISECT_LOG` in chronological order.
    pub log: Vec<BisectLogEntry>,
    /// Non-fatal read degradations encountered while inspecting bisect state.
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl BisectStatus {
    fn inactive() -> Self {
        Self {
            active: false,
            start_ref: None,
            current_oid: None,
            current_commit: None,
            current_step: None,
            total_steps: None,
            remaining_commits: None,
            estimated_steps_remaining: None,
            bad_oid: None,
            good_oids: Vec::new(),
            skipped_oids: Vec::new(),
            culprit: None,
            possible_culprits: Vec::new(),
            only_skipped_left: false,
            log: Vec::new(),
            warnings: Vec::new(),
        }
    }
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
    /// Probes that failed while assembling this report. A degraded field is
    /// never allowed to read as an honest empty one.
    #[serde(default)]
    pub warnings: Vec<String>,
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

    let (current_step, total_steps) = progress(repo, kind, &paths, marker, &mut warnings);
    let head_ref = head_ref_for(repo, kind, &paths, &mut warnings);
    let incoming_ref = incoming_ref_for(repo, kind, &paths, &mut warnings);
    let (conflicted_paths, conflicted_total) = conflicted_files(repo, &mut warnings);
    let available = available_actions(kind, conflicted_total);

    Ok(Some(RepoOperation {
        kind,
        current_step,
        total_steps,
        head_ref,
        incoming_ref,
        conflicted_paths,
        conflicted_total,
        available,
        warnings,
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

/// Derives `(current, total)` for the operation.
fn progress(
    repo: &Path,
    kind: OperationKind,
    paths: &[PathBuf],
    marker: &Path,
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
            let Some(private) = paths[IDX_BISECT_LOG].parent() else {
                return (None, None);
            };
            let status = bisect_status_from_private(repo, private);
            warnings.extend(status.warnings);
            (status.current_step, status.total_steps)
        }
        OperationKind::Merge | OperationKind::SquashMerge => (None, None),
    }
}

fn is_hex_oid(value: &str) -> bool {
    let trimmed = value.trim();
    (trimmed.len() == 40 || trimmed.len() == 64) && trimmed.chars().all(|c| c.is_ascii_hexdigit())
}

/// Parses a `[<oid>] <subject>` fragment written by git into `BISECT_LOG`.
fn parse_bracketed_commit(raw: &str) -> Option<BisectCommitSummary> {
    let rest = raw.trim().strip_prefix('[')?;
    let (oid, subject) = rest.split_once(']')?;
    let oid = oid.trim();
    if oid.is_empty() || oid.len() > 64 || !oid.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(BisectCommitSummary {
        oid: oid.to_string(),
        subject: subject.trim().to_string(),
    })
}

/// Parses `BISECT_LOG` into structured entries, culprit, and skipped-only candidates.
fn parse_bisect_log(
    raw: &str,
) -> (
    Vec<BisectLogEntry>,
    Option<BisectCommitSummary>,
    Vec<BisectCommitSummary>,
    bool,
    usize,
) {
    let mut entries: Vec<BisectLogEntry> = Vec::new();
    let mut culprit: Option<BisectCommitSummary> = None;
    let mut possible_culprits: Vec<BisectCommitSummary> = Vec::new();
    let mut only_skipped_left = false;
    let mut verdict_steps: usize = 0;
    let mut last_comment_subject: Option<(String, String)> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(comment) = trimmed.strip_prefix('#') {
            let comment = comment.trim();
            if comment.eq_ignore_ascii_case("only skipped commits left to test") {
                only_skipped_left = true;
                continue;
            }
            if let Some(rest) = comment
                .strip_prefix("first 'bad' commit:")
                .or_else(|| comment.strip_prefix("first bad commit:"))
            {
                if let Some(summary) = parse_bracketed_commit(rest) {
                    culprit = Some(summary);
                }
                continue;
            }
            if let Some(rest) = comment
                .strip_prefix("possible first 'bad' commit:")
                .or_else(|| comment.strip_prefix("possible first bad commit:"))
            {
                if let Some(summary) = parse_bracketed_commit(rest) {
                    if !possible_culprits.iter().any(|c| c.oid == summary.oid) {
                        possible_culprits.push(summary);
                    }
                }
                continue;
            }
            for prefix in ["bad:", "good:", "skip:"] {
                if let Some(rest) = comment.strip_prefix(prefix) {
                    if let Some(summary) = parse_bracketed_commit(rest) {
                        last_comment_subject = Some((summary.oid, summary.subject));
                    }
                    break;
                }
            }
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("git bisect ") {
            let mut parts = rest.split_whitespace();
            let Some(verb) = parts.next() else {
                continue;
            };
            match verb {
                "start" => {
                    entries.push(BisectLogEntry {
                        action: "start".to_string(),
                        oid: None,
                        subject: None,
                    });
                    last_comment_subject = None;
                }
                "good" | "bad" | "skip" => {
                    verdict_steps += 1;
                    let raw_oid = parts
                        .next()
                        .map(|s| s.trim_matches('\'').trim_matches('"').to_string());
                    let subject = match (&raw_oid, &last_comment_subject) {
                        (Some(oid), Some((comment_oid, subj))) if comment_oid == oid => {
                            Some(subj.clone())
                        }
                        _ => None,
                    };
                    entries.push(BisectLogEntry {
                        action: verb.to_string(),
                        oid: raw_oid,
                        subject,
                    });
                    last_comment_subject = None;
                }
                _ => {}
            }
        }
    }

    if !possible_culprits.is_empty() {
        only_skipped_left = true;
    }

    (
        entries,
        culprit,
        possible_culprits,
        only_skipped_left,
        verdict_steps,
    )
}

/// Reads `refs/bisect/*` for the current worktree into `(bad, goods, skips)`.
fn read_bisect_refs(
    repo: &Path,
    warnings: &mut Vec<String>,
) -> (Option<String>, Vec<String>, Vec<String>) {
    let raw = match git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/bisect/",
        ],
    ) {
        Ok(text) => text,
        Err(err) => {
            warnings.push(format!(
                "cannot read refs/bisect/: {err}",
                err = err.message()
            ));
            return (None, Vec::new(), Vec::new());
        }
    };

    let mut bad = None;
    let mut goods = Vec::new();
    let mut skips = Vec::new();
    for line in raw.lines() {
        let Some((refname, oid)) = line.trim().split_once(' ') else {
            continue;
        };
        let oid = oid.trim();
        if !is_hex_oid(oid) {
            continue;
        }
        if refname == "refs/bisect/bad" {
            bad = Some(oid.to_string());
        } else if refname.starts_with("refs/bisect/good-") {
            goods.push(oid.to_string());
        } else if refname.starts_with("refs/bisect/skip-") {
            skips.push(oid.to_string());
        }
    }
    (bad, goods, skips)
}

/// Counts untested commits in `(good, bad]` excluding `bad` itself and skipped OIDs.
fn count_remaining_bisect_commits(
    repo: &Path,
    bad_oid: &str,
    good_oids: &[String],
    skipped_oids: &[String],
    warnings: &mut Vec<String>,
) -> Option<usize> {
    if good_oids.is_empty() {
        return None;
    }
    let mut args: Vec<&str> = Vec::with_capacity(good_oids.len() + 3);
    args.push("rev-list");
    args.push(bad_oid);
    args.push("--not");
    for good in good_oids {
        args.push(good.as_str());
    }
    match git_text(repo, &args) {
        Ok(raw) => {
            let count = raw
                .lines()
                .map(str::trim)
                .filter(|oid| {
                    !oid.is_empty()
                        && *oid != bad_oid
                        && !skipped_oids.iter().any(|skip| skip == oid)
                })
                .count();
            Some(count)
        }
        Err(err) => {
            warnings.push(format!(
                "cannot count remaining bisect commits: {err}",
                err = err.message()
            ));
            None
        }
    }
}

/// Reads structured bisect status from a worktree's private git directory.
fn bisect_status_from_private(repo: &Path, private: &Path) -> BisectStatus {
    let bisect_log_path = private.join("BISECT_LOG");
    if !bisect_log_path.exists() {
        return BisectStatus::inactive();
    }

    let mut warnings: Vec<String> = Vec::new();
    let log_raw = read_control(&bisect_log_path, &mut warnings);
    let start_ref = read_control(&private.join("BISECT_START"), &mut warnings)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let current_oid = read_control(&private.join("BISECT_EXPECTED_REV"), &mut warnings)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            git_text(repo, &["rev-parse", "HEAD"])
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| is_hex_oid(s))
        });
    let current_commit = current_oid
        .as_deref()
        .and_then(|oid| describe_oid(repo, oid));

    let (log, culprit, possible_culprits, only_skipped_left, verdict_steps) = match log_raw {
        Some(raw) => parse_bisect_log(&raw),
        None => (Vec::new(), None, Vec::new(), false, 0),
    };

    let (bad_oid, good_oids, skipped_oids) = read_bisect_refs(repo, &mut warnings);

    let (remaining_commits, estimated_steps_remaining, current_step, total_steps) =
        if culprit.is_some() || only_skipped_left {
            let done = verdict_steps.max(1);
            (Some(0), Some(0), Some(done), Some(done))
        } else if let Some(ref bad) = bad_oid {
            if let Some(untested) =
                count_remaining_bisect_commits(repo, bad, &good_oids, &skipped_oids, &mut warnings)
            {
                let est_after = if untested <= 1 {
                    0
                } else {
                    ((untested - 1) as f64).log2().ceil() as usize
                };
                let steps_including_current = if untested == 0 {
                    1
                } else {
                    (untested as f64).log2().ceil().max(1.0) as usize
                };
                let current = verdict_steps + 1;
                let total = verdict_steps + steps_including_current;
                (
                    Some(untested.saturating_sub(1)),
                    Some(est_after),
                    Some(current),
                    Some(total.max(current)),
                )
            } else {
                (None, None, None, None)
            }
        } else {
            (None, None, None, None)
        };

    BisectStatus {
        active: true,
        start_ref,
        current_oid,
        current_commit,
        current_step,
        total_steps,
        remaining_commits,
        estimated_steps_remaining,
        bad_oid,
        good_oids,
        skipped_oids,
        culprit,
        possible_culprits,
        only_skipped_left,
        log,
        warnings,
    }
}

/// Returns the structured state of an active git bisect in `repo`, or an
/// inactive [`BisectStatus`] when no bisect is in progress.
///
/// `repo` must already be a validated repository path. Reads bisect control
/// files from the worktree's private git directory so linked worktrees stay
/// isolated.
pub fn bisect_status(repo: &Path) -> Result<BisectStatus, CommandError> {
    let (private, _common) = crate::repository_trust::git_directories(repo)?;
    Ok(bisect_status_from_private(repo, &private))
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
    warnings: &mut Vec<String>,
) -> Option<String> {
    // A rebase detaches HEAD, so the checked-out "branch" during one is the
    // rebase's own `head-name` record, not what `symbolic-ref` reports.
    let marker_head_name = match kind {
        OperationKind::Rebase => Some(paths[IDX_REBASE_MERGE].join("head-name")),
        OperationKind::RebaseApply | OperationKind::ApplyMailbox => {
            Some(paths[IDX_REBASE_APPLY].join("head-name"))
        }
        OperationKind::Bisect => paths[IDX_BISECT_LOG]
            .parent()
            .map(|dir| dir.join("BISECT_START")),
        _ => None,
    };
    if let Some(path) = marker_head_name {
        if let Some(raw) = read_control(&path, warnings) {
            let name = short_ref(&raw);
            if !name.is_empty() && name != "detached HEAD" && !is_hex_oid(&name) {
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
        // A rebase's "incoming" is the base it is replaying onto.
        OperationKind::Rebase => read_control(&paths[IDX_REBASE_MERGE].join("onto"), warnings)
            .and_then(|raw| describe_oid(repo, raw.trim())),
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
            let expected = paths[IDX_BISECT_LOG]
                .parent()
                .map(|dir| dir.join("BISECT_EXPECTED_REV"))?;
            read_control(&expected, warnings).and_then(|raw| describe_oid(repo, raw.trim()))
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
fn available_actions(kind: OperationKind, conflicted_total: usize) -> Vec<OperationAction> {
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
            let blocked = available_actions(kind, 3);
            assert!(
                !blocked.contains(&OperationAction::Continue),
                "{kind:?} offered continue with conflicts outstanding"
            );
            assert!(
                blocked.contains(&OperationAction::Abort),
                "{kind:?} must always abort"
            );
            let clear = available_actions(kind, 0);
            assert!(
                clear.contains(&OperationAction::Continue),
                "{kind:?} withheld continue on a clean index"
            );
        }
    }

    #[test]
    fn bisect_only_offers_abort_and_maps_to_reset() {
        assert_eq!(
            available_actions(OperationKind::Bisect, 0),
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
            assert!(!available_actions(OperationKind::Merge, conflicts)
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
        let head = head_ref_for(repo, OperationKind::Merge, &paths, &mut warnings);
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

    fn make_bisect_fixture(count: usize) -> (tempfile::TempDir, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let git = |args: &[&str]| crate::test_support::git_in(repo, args);
        git(&["init", "-q", "-b", "main", "."]);
        git(&["config", "user.email", "t@gitpulse.local"]);
        git(&["config", "user.name", "Tester"]);
        let mut oids = Vec::with_capacity(count);
        for i in 1..=count {
            std::fs::write(repo.join("f.txt"), format!("{i}\n")).unwrap();
            git(&["add", "f.txt"]);
            git(&["commit", "-qm", &format!("commit {i}")]);
            let oid = git_text(repo, &["rev-parse", "HEAD"])
                .unwrap()
                .trim()
                .to_string();
            oids.push(oid);
        }
        crate::test_support::trust_repo(repo);
        (dir, oids)
    }

    #[test]
    fn bisect_status_reports_progress_incoming_ref_log_and_culprit() {
        let (dir, oids) = make_bisect_fixture(5);
        let repo = dir.path();
        let git = |args: &[&str]| crate::test_support::git_in(repo, args);

        let idle = bisect_status(repo).unwrap();
        assert!(!idle.active);

        git(&["bisect", "start", &oids[4], &oids[0]]);
        let op = detect(repo).unwrap().expect("bisect detected");
        assert_eq!(op.kind, OperationKind::Bisect);
        assert_eq!(op.head_ref.as_deref(), Some("main"));
        assert!(op.current_step.is_some());
        assert!(op.total_steps.is_some());
        assert!(op.current_step.unwrap() <= op.total_steps.unwrap());
        assert!(
            op.incoming_ref
                .as_deref()
                .is_some_and(|s| s.contains("commit 3")),
            "expected incoming_ref to describe commit 3, got {:?}",
            op.incoming_ref
        );

        let status = bisect_status(repo).unwrap();
        assert!(status.active);
        assert_eq!(status.start_ref.as_deref(), Some("main"));
        assert_eq!(status.current_oid.as_deref(), Some(oids[2].as_str()));
        assert_eq!(status.remaining_commits, Some(2));
        assert!(status.culprit.is_none());
        assert_eq!(status.log.len(), 1);
        assert_eq!(status.log[0].action, "start");

        // Mark commit 3 bad, then commit 2 good -> commit 3 is first bad commit.
        git(&["bisect", "bad"]);
        git(&["bisect", "good"]);
        let done = bisect_status(repo).unwrap();
        assert!(done.active);
        let culprit = done.culprit.as_ref().expect("culprit should be identified");
        assert_eq!(culprit.oid, oids[2]);
        assert_eq!(culprit.subject, "commit 3");
        assert_eq!(done.remaining_commits, Some(0));
        assert!(done.log.iter().any(|e| e.action == "bad"));
        assert!(done.log.iter().any(|e| e.action == "good"));

        git(&["bisect", "reset"]);
        assert!(!bisect_status(repo).unwrap().active);
    }

    #[test]
    fn bisect_status_reports_skipped_only_ambiguity() {
        let (dir, oids) = make_bisect_fixture(4);
        let repo = dir.path();
        let git = |args: &[&str]| crate::test_support::git_in(repo, args);

        git(&["bisect", "start", &oids[3], &oids[0]]);
        git(&["bisect", "skip"]);
        // Final skip exits 2 when only skipped commits remain.
        let run = crate::engine::git_cli::git_captured(repo, &["bisect", "skip"]).unwrap();
        assert_eq!(run.status_code, 2);

        let status = bisect_status(repo).unwrap();
        assert!(status.active);
        assert!(status.only_skipped_left);
        assert!(status.culprit.is_none());
        assert!(
            status.possible_culprits.len() >= 2,
            "expected multiple possible culprits, got {:?}",
            status.possible_culprits
        );
    }

    #[test]
    fn bisect_status_is_isolated_per_worktree() {
        let (dir, oids) = make_bisect_fixture(4);
        let repo = dir.path();
        let wt_parent = tempfile::tempdir().unwrap();
        let wt = wt_parent.path().join("linked");
        crate::test_support::git_in(
            repo,
            &["worktree", "add", "-b", "side", wt.to_str().unwrap()],
        );
        crate::test_support::trust_repo(&wt);

        crate::test_support::git_in(&wt, &["bisect", "start", &oids[3], &oids[0]]);
        assert!(bisect_status(&wt).unwrap().active);
        assert!(
            !bisect_status(repo).unwrap().active,
            "main worktree must not see linked worktree bisect"
        );
        crate::test_support::git_in(&wt, &["bisect", "reset"]);
    }

    #[test]
    fn oversized_bisect_log_records_warning_instead_of_panicking() {
        let (dir, oids) = make_bisect_fixture(3);
        let repo = dir.path();
        crate::test_support::git_in(repo, &["bisect", "start", &oids[2], &oids[0]]);
        // Overwrite BISECT_LOG with a file exceeding MAX_CONTROL_FILE_BYTES.
        let oversized = vec![b'#'; (MAX_CONTROL_FILE_BYTES as usize) + 16];
        std::fs::write(repo.join(".git/BISECT_LOG"), oversized).unwrap();

        let status = bisect_status(repo).unwrap();
        assert!(status.active);
        assert!(
            status
                .warnings
                .iter()
                .any(|w| w.contains("control-file cap")),
            "expected cap warning, got {:?}",
            status.warnings
        );
    }
}

#[cfg(test)]
#[path = "repo_op_adv_tests.rs"]
mod adv_tests;
