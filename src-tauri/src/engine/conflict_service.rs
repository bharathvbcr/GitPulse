// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Settling conflicts by rule, and landing parked conflict proposals, for every
//! surface: the desktop commands, MCP (`waylode_resolve_conflicts`,
//! `waylode_land_proposals`), `waylode-worktree`, the `waylode` command line,
//! single merges, restacks and the pull request dry run.
//!
//! The rules themselves are in [`crate::engine::conflict_resolver`]. This module
//! decides when they may be used and what is said about it:
//!
//! - A merge or a restack uses them only when the person turned that on
//!   (`land_queue.auto_resolve_conflicts` in `tools.json`, off by default), and
//!   the dry run only when it is asked to. The caller passes that in.
//! - One file no rule settles leaves the whole merge a conflict. So does any
//!   conflict git does not call one between two edits of a text file: binary,
//!   modify/delete, renames, submodules, modes.
//! - Whatever was settled is returned with its path and rule, to be shown.
//! - Files, bytes, commits and time are bounded for the operation as a whole.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::diff::conflict::ConflictResolutionChoice;
use crate::diff::conflict_session::{
    self, build_proposal_tree_for_landing, BuildProposalTreeRequest, ConflictFileChoice,
    ConflictSaveOutcome, ConflictSaveRequest, ProposalFileResolution, ProposalResolutionChoice,
};
use crate::engine::conflict_resolver::{
    resolve_with_budget, DeterministicResolution, DevMapFallbackBudget, ResolutionTier,
};
use crate::engine::git_cli::{git_captured, git_text, resolve_git_common_dir, validate_repo};
use crate::engine::git_writer::CommitSessionContext;
use crate::engine::land_proposals::{
    self, inspect_merge_conflicts_in_quarantine_with_base, is_full_lowercase_oid,
    materialize_resolved_tree_in_quarantine, read_blob_from_quarantine, run_quarantined_with_stdin,
    ConflictFileKey, ExtractedConflictFile, FileResolutionVerdict, LandAnswer, ProposedFileInput,
    ResolutionOrigin, MAX_PROPOSAL_FILES, MAX_PROPOSAL_FILE_BYTES,
};
use crate::engine::land_queue::{
    global_land_queue, migrate_quarantine, LandError, ResolvedProposalLandOutcome,
    ResolvedProposalLandRequest,
};
use crate::engine::object_quarantine::ObjectQuarantine;
use crate::engine::process::within_deadline;
use crate::harness::{GateArgv, HostCommand, HostRoute, PolicyVerdict, VerdictFold};
use crate::ipc_error::{CommandError, IpcErrorKind};

/// Most conflicted files one merge, restack or dry run settles by rule.
pub(crate) const MAX_AUTO_RESOLVE_FILES: usize = 64;
/// Most bytes of base, ours and theirs together it reads for that.
pub(crate) const MAX_AUTO_RESOLVE_BYTES: usize = 32 * 1024 * 1024;
/// Most commits of one branch a restack copies one by one.
pub(crate) const MAX_AUTO_RESOLVE_COMMITS: usize = 64;
/// How long all of it may take, each command included. A merge holds the repository
/// lock meanwhile.
const AUTO_RESOLVE_TIME: Duration = Duration::from_secs(60);
/// Most conflicted files of a checkout that are looked at in one call.
pub(crate) const MAX_CHECKOUT_CONFLICTS: usize = 512;
const MAX_CHECKOUT_BYTES: usize = 128 * 1024 * 1024;
/// How a command line and an MCP tool are judged when they settle conflicts in a
/// checkout: as the agent's own commands. Neither is on the owner's list of tools
/// whose commands are marked, and Manvi lets nobody unmarked write past `git add`.
pub(crate) const CHECKOUT_ROUTE: HostRoute =
    HostRoute::PersonsOwn("Settle the conflicts in the Waylode app instead.");

/// Whether an agent's tool or a command line may write what the rules settle in a
/// checkout. An organization that locks settling by rule stops these too. While its
/// policy cannot be applied, what it locks is not known, so nothing is written.
/// A preview and a person in the app are not asked this.
pub(crate) fn require_no_lock() -> Result<(), CommandError> {
    let locks = crate::enterprise_policy::locks::active();
    if let Some(why) = locks.blocked() {
        return Err(CommandError::plain(why));
    }
    if locks.is_locked("land_queue.auto_resolve_conflicts") {
        return Err(CommandError::plain(
            "Your organization's policy forbids settling conflicts by rule \
             (land_queue.auto_resolve_conflicts). A preview still works.",
        ));
    }
    Ok(())
}

/// Files named in a note. The structured list has all of them.
const NAMED_IN_NOTE: usize = 10;

/// What is left of the limits of one operation. Every file is charged before a
/// rule looks at it, and what does not fit stays a conflict.
#[derive(Debug)]
pub(crate) struct AutoResolveBudget {
    devmap: DevMapFallbackBudget,
    files: usize,
    bytes: usize,
    deadline: Instant,
    /// Git's `merge.default`, once it was looked up.
    default_driver: Option<Option<String>>,
}

impl AutoResolveBudget {
    fn new(files: usize, bytes: usize) -> Self {
        Self {
            devmap: DevMapFallbackBudget::per_landing(),
            files,
            bytes,
            deadline: Instant::now() + AUTO_RESOLVE_TIME,
            default_driver: None,
        }
    }

    pub(crate) fn per_operation() -> Self {
        Self::new(MAX_AUTO_RESOLVE_FILES, MAX_AUTO_RESOLVE_BYTES)
    }

    /// [`Self::per_operation`] with less time.
    pub(crate) fn lasting(time: Duration) -> Self {
        let mut budget = Self::per_operation();
        budget.deadline = Instant::now() + time.min(AUTO_RESOLVE_TIME);
        budget
    }

    fn check_time(&self) -> Result<(), String> {
        if Instant::now() >= self.deadline {
            return Err("the time allowed for it is used up".into());
        }
        Ok(())
    }

    /// Runs `body` with each of its commands stopped when the time is up, and says so
    /// instead of naming the command that was.
    fn in_time<T>(
        &mut self,
        body: impl FnOnce(&mut Self) -> Result<T, CommandError>,
    ) -> Result<T, CommandError> {
        self.check_time()?;
        within_deadline(self.deadline, || body(self)).map_err(|error| match self.check_time() {
            Err(late) if error.kind() != IpcErrorKind::DeferredUnderLoad => late.into(),
            _ => error,
        })
    }

    /// Takes one file whose versions have `size` bytes together.
    fn charge(&mut self, size: usize) -> Result<(), String> {
        self.check_time()?;
        self.files = self
            .files
            .checked_sub(1)
            .ok_or("too many files conflict to settle them in one go")?;
        self.bytes = self
            .bytes
            .checked_sub(size)
            .ok_or("the conflicting files are too large to settle them in one go")?;
        Ok(())
    }
}

/// Why the repository's own settings keep a rule away from `file`: it names a
/// merge driver, or says that the file is not to be merged as text. That covers
/// generated files and Git LFS pointers.
fn own_merge_driver(
    repo: &Path,
    file: &str,
    budget: &mut AutoResolveBudget,
) -> Result<Option<String>, CommandError> {
    let raw = git_text(repo, &["check-attr", "-z", "merge", "--", file])?;
    let value = raw.split('\0').nth(2).unwrap_or_default();
    match value {
        "set" | "text" => Ok(None),
        // Then Git takes the driver that `merge.default` names, if it does.
        "unspecified" => {
            let driver = match &budget.default_driver {
                Some(known) => known.clone(),
                None => {
                    let read = default_merge_driver(repo)?;
                    budget.default_driver.insert(read).clone()
                }
            };
            Ok(driver
                .filter(|driver| !driver.is_empty() && driver != "text")
                .map(|driver| format!("`merge.default` in Git's settings is `{driver}`")))
        }
        "" => Err(format!("The merge attribute of {file} could not be read").into()),
        driver => Ok(Some(format!(
            "its merge attribute in .gitattributes is `{driver}`"
        ))),
    }
}

fn default_merge_driver(repo: &Path) -> Result<Option<String>, CommandError> {
    let run = git_captured(repo, &["config", "--get", "merge.default"])?
        .require_complete("git config")?;
    match run.status_code {
        0 => Ok(Some(
            String::from_utf8_lossy(&run.stdout).trim().to_string(),
        )),
        1 => Ok(None),
        code => Err(format!("git config could not read merge.default (exit {code})").into()),
    }
}

/// Preview of deterministic Tier 1 / Tier 2 conflict auto-resolution for one
/// working-tree file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoResolveFilePreview {
    pub file_path: String,
    pub revision: String,
    pub resolved: bool,
    pub tier: Option<ResolutionTier>,
    pub reason: Option<String>,
    pub resolved_text: Option<String>,
}

/// Optimistic concurrency revision pin for one conflicted file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoResolveBatchFileInput {
    pub file_path: String,
    pub revision: String,
}

/// Request to preview or apply deterministic auto-resolution across conflicted
/// working-tree files.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoResolveAllRequest {
    pub apply: bool,
    #[serde(default)]
    pub expected_revisions: Vec<AutoResolveBatchFileInput>,
}

/// Per-file outcome of a preview or apply pass.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoResolveFileOutcome {
    pub file_path: String,
    pub revision: String,
    pub resolved: bool,
    pub applied: bool,
    pub staged: bool,
    pub tier: Option<ResolutionTier>,
    pub reason: Option<String>,
}

/// Summary outcome of previewing or applying deterministic conflict resolution
/// across one or all conflicted files in a worktree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoResolveAllOutcome {
    pub apply: bool,
    pub total_conflicted: usize,
    pub resolved_count: usize,
    pub applied_count: usize,
    pub unresolved_count: usize,
    pub stopped_on_error: Option<String>,
    pub policy: Option<PolicyVerdict>,
    pub files: Vec<AutoResolveFileOutcome>,
}

/// Saves a single conflict resolution while folding every file and git command
/// policy verdict into one [`PolicyVerdict`].
pub fn save_conflict_with_verdict(
    repo_path: &str,
    request: &ConflictSaveRequest,
    judge_file: impl Fn(&str, &str) -> Result<PolicyVerdict, String>,
    judge_command: impl Fn(&GateArgv<'_>) -> Result<PolicyVerdict, String>,
) -> Result<(PolicyVerdict, ConflictSaveOutcome), CommandError> {
    let fold = VerdictFold::default();
    let output = conflict_session::save_with_gate(
        repo_path,
        request,
        |file, op| {
            fold.record(judge_file(file, op)?);
            Ok(())
        },
        |argv| {
            fold.record(judge_command(argv)?);
            Ok(())
        },
    )?;
    let policy = fold
        .finish()
        .ok_or("Conflict transaction did not produce a verdict")?;
    Ok((policy, output))
}

/// What a rule makes of one conflicted file of the checkout. Changes nothing.
pub fn evaluate_auto_resolve_file(
    repo_path: &str,
    repo: &Path,
    file_path: &str,
) -> Result<AutoResolveFilePreview, CommandError> {
    let mut budget = AutoResolveBudget::new(1, MAX_CHECKOUT_BYTES);
    evaluate_within(repo_path, repo, file_path, &mut budget)
}

fn evaluate_within(
    repo_path: &str,
    repo: &Path,
    file_path: &str,
    budget: &mut AutoResolveBudget,
) -> Result<AutoResolveFilePreview, CommandError> {
    budget.in_time(|budget| evaluate_file(repo_path, repo, file_path, budget))
}

fn evaluate_file(
    repo_path: &str,
    repo: &Path,
    file_path: &str,
    budget: &mut AutoResolveBudget,
) -> Result<AutoResolveFilePreview, CommandError> {
    let snap = conflict_session::snapshot(repo_path, file_path)?;
    let settled = match budget.charge(conflict_session::stage_bytes(&snap)) {
        Err(limit) => Err(limit),
        Ok(()) => match own_merge_driver(repo, file_path, budget)? {
            Some(driver) => Err(driver),
            None => {
                let (key, base, ours, theirs) =
                    conflict_session::extract_stage_blobs(repo_path, &snap)?;
                settled_by_rule(resolve_with_budget(
                    repo,
                    &key,
                    base.as_deref(),
                    ours.as_deref(),
                    theirs.as_deref(),
                    &mut budget.devmap,
                ))
            }
        },
    };
    let settled = match settled {
        // Asked last: it merges the file once more.
        Ok(settled) => match conflict_session::edited_since_the_merge(repo_path, &snap)? {
            Some(edited) => Err(edited),
            None => String::from_utf8(settled.bytes)
                .map(|text| (settled.tier, text))
                .map_err(|_| "The settled text is not UTF-8".to_string()),
        },
        Err(why) => Err(why),
    };
    let (tier, resolved_text, reason) = match settled {
        Ok((tier, text)) => (Some(tier), Some(text), None),
        Err(why) => (None, None, Some(why)),
    };
    Ok(AutoResolveFilePreview {
        file_path: snap.file_path,
        revision: snap.revision,
        resolved: resolved_text.is_some(),
        tier,
        reason,
        resolved_text,
    })
}

/// Previews or applies the rules across the conflicted files of a checkout, or
/// the one file `file_filter` names.
///
/// With `request.apply`, every file that would be written has to be at the
/// revision the caller saw in a preview before the first one is written, and every
/// write goes through `judge_file` and `judge_command`. A file that cannot be read
/// as a conflict is reported as unresolved and does not hide the others. At most
/// [`MAX_CHECKOUT_CONFLICTS`] files are looked at; the rest are named as not
/// looked at.
pub fn auto_resolve_conflicts_with_gate(
    repo_path: &str,
    request: &AutoResolveAllRequest,
    file_filter: Option<&str>,
    judge_file: impl Fn(&str, &str) -> Result<PolicyVerdict, String>,
    judge_command: impl Fn(&GateArgv<'_>) -> Result<PolicyVerdict, String>,
) -> Result<AutoResolveAllOutcome, CommandError> {
    let repo = validate_repo(repo_path)?;
    let mut paths = conflict_session::list_conflicted_paths(repo_path)?;
    if let Some(target) = file_filter.map(str::trim).filter(|s| !s.is_empty()) {
        paths.retain(|path| path == target);
        if paths.is_empty() {
            return Err(CommandError::plain(format!(
                "File {target:?} is not currently conflicted in this worktree"
            )));
        }
    }

    let mut budget = AutoResolveBudget::new(MAX_CHECKOUT_CONFLICTS, MAX_CHECKOUT_BYTES);
    let mut previews = Vec::with_capacity(paths.len());
    for (at, path) in paths.iter().enumerate() {
        let unread = |reason: String| AutoResolveFilePreview {
            file_path: path.clone(),
            revision: String::new(),
            resolved: false,
            tier: None,
            reason: Some(reason),
            resolved_text: None,
        };
        previews.push(if at >= MAX_CHECKOUT_CONFLICTS {
            unread(format!(
                "Not looked at: only the first {MAX_CHECKOUT_CONFLICTS} of {} conflicted files are. \
                 Name it to look at it alone",
                paths.len()
            ))
        } else {
            match evaluate_within(repo_path, &repo, path, &mut budget) {
                Ok(preview) => preview,
                // Try again later is the answer for all of them, not for this file.
                Err(error) if error.kind() == IpcErrorKind::DeferredUnderLoad => return Err(error),
                Err(error) => unread(error.into_message()),
            }
        });
    }

    let mut stopped_on_error = None;
    if request.apply {
        let expected: HashMap<&str, &str> = request
            .expected_revisions
            .iter()
            .map(|entry| (entry.file_path.as_str(), entry.revision.as_str()))
            .collect();
        for preview in previews.iter_mut().filter(|preview| preview.resolved) {
            let (stop, reason) = match expected.get(preview.file_path.as_str()) {
                Some(seen) if *seen == preview.revision => continue,
                Some(_) => (
                    format!(
                        "Revision token changed for {} since preview; refresh before applying",
                        preview.file_path
                    ),
                    "Revision changed since preview",
                ),
                None => (
                    format!(
                        "Missing preview revision token for {}; preview all conflicts before applying",
                        preview.file_path
                    ),
                    "Missing expected revision token",
                ),
            };
            preview.reason = Some(reason.into());
            stopped_on_error.get_or_insert(stop);
        }
    }

    let write = request.apply && stopped_on_error.is_none();
    let resolved_count = previews.iter().filter(|preview| preview.resolved).count();
    let fold = VerdictFold::default();
    let mut files = Vec::with_capacity(previews.len());
    for mut preview in previews {
        let text = preview.resolved_text.take();
        let mut file = AutoResolveFileOutcome {
            file_path: preview.file_path,
            revision: preview.revision,
            resolved: preview.resolved,
            applied: false,
            staged: false,
            tier: preview.tier,
            reason: preview.reason,
        };
        if let Some(text) = text.filter(|_| write) {
            if stopped_on_error.is_some() {
                file.reason = Some("Skipped because an earlier file failed to apply".into());
            } else {
                let save = ConflictSaveRequest {
                    file_path: file.file_path.clone(),
                    revision: file.revision.clone(),
                    choice: ConflictFileChoice::Content(text),
                };
                match save_conflict_with_verdict(repo_path, &save, &judge_file, &judge_command) {
                    Ok((verdict, saved)) => {
                        fold.record(verdict);
                        file.applied = saved.written;
                        file.staged = saved.staged;
                        file.reason = (!saved.staged).then_some(saved.message);
                    }
                    Err(error) => file.reason = Some(error.into_message()),
                }
                if let Some(why) = file.reason.as_ref().filter(|_| !file.staged) {
                    stopped_on_error = Some(format!("{}: {why}", file.file_path));
                }
            }
        }
        files.push(file);
    }

    Ok(AutoResolveAllOutcome {
        apply: request.apply,
        total_conflicted: files.len(),
        resolved_count,
        applied_count: files.iter().filter(|file| file.staged).count(),
        unresolved_count: files.len() - resolved_count,
        stopped_on_error,
        policy: fold.finish(),
        files,
    })
}

impl AutoResolveAllOutcome {
    /// The answer of MCP and the command line.
    pub(crate) fn to_answer(&self, repo_path: &str) -> Result<serde_json::Value, String> {
        let mut answer = serde_json::to_value(self).map_err(|e| e.to_string())?;
        answer["ok"] = self.stopped_on_error.is_none().into();
        answer["repo_path"] = repo_path.into();
        answer["error"] = self.stopped_on_error.clone().into();
        Ok(answer)
    }
}

// ── Merges, restacks and the dry run ─────────────────────────────────────────

/// One conflicted file a rule settled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoResolvedFile {
    pub path: String,
    pub tier: ResolutionTier,
}

/// What to tell somebody about `files`, if there are any.
pub(crate) fn auto_resolved_note(files: &[AutoResolvedFile]) -> Option<String> {
    if files.is_empty() {
        return None;
    }
    let mut named: Vec<String> = files
        .iter()
        .take(NAMED_IN_NOTE)
        .map(|file| format!("{} ({})", file.path, file.tier.label()))
        .collect();
    if files.len() > NAMED_IN_NOTE {
        named.push(format!("and {} more", files.len() - NAMED_IN_NOTE));
    }
    Some(format!(
        "Conflicts were settled by rule, so look these over: {}.",
        named.join(", ")
    ))
}

/// The trailer a merge commit names each file with that a rule settled. It is written
/// before the target moves, so the names last whoever merged and whatever stops after.
pub(crate) const SETTLED_TRAILER: &str = "Waylode-Settled-By-Rule";

/// `message` with one [`SETTLED_TRAILER`] for each of `files`.
pub(crate) fn name_settled(
    repo: &Path,
    message: &str,
    files: &[AutoResolvedFile],
) -> Result<String, CommandError> {
    let lines = files
        .iter()
        .map(|file| {
            let path = land_proposals::sanitize_proposal_trailer_value(&file.path)?;
            Ok(format!("{SETTLED_TRAILER}: {path} ({})", file.tier.label()))
        })
        .collect::<Result<Vec<_>, CommandError>>()?;
    Ok(crate::engine::git_writer::append_trailers(
        repo, message, &lines,
    ))
}

/// Why a merge that rules settled was not made: `why` is what its check said.
/// `own_checks` when that is the check a settled merge gets because nobody asked for one.
pub(crate) fn settled_but_failed(
    files: &[AutoResolvedFile],
    own_checks: bool,
    why: &str,
) -> String {
    let Some(note) = auto_resolved_note(files) else {
        return why.to_string();
    };
    let failed = if own_checks {
        "Such a merge has to pass the repository's checks first, and it did not."
    } else {
        "The merge did not pass the check it was made with."
    };
    format!("{note} {failed} {why}")
}

struct SettledFile {
    tier: ResolutionTier,
    mode: String,
    bytes: Vec<u8>,
}

/// The rule's text for one file, or why there is none.
fn settled_by_rule(
    (outcome, reason): (DeterministicResolution, Option<String>),
) -> Result<SettledFile, String> {
    let verdict = outcome.verdict;
    let by_rule = verdict.is_resolved_by_rule();
    match (outcome.tier, verdict.resolved_mode, verdict.resolved_bytes) {
        (Some(tier), Some(mode), Some(bytes)) if by_rule => Ok(SettledFile { tier, mode, bytes }),
        _ => Err(reason.unwrap_or_else(|| "no rule settles it".into())),
    }
}

/// Reads the three versions of `conflict` out of `quarantine`, one after the
/// other, for as long as they can be read.
pub(crate) fn read_conflict_sides(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    conflict: &ExtractedConflictFile,
) -> [Option<Vec<u8>>; 3] {
    let key = &conflict.key;
    [&key.base_oid, &key.ours_oid, &key.theirs_oid].map(|oid| {
        read_blob_from_quarantine(repo, quarantine, quarantine.alternates(), oid)
            .ok()
            .flatten()
    })
}

/// The bytes of the three versions of each of `conflicts` together, without reading them.
/// What is not a blob here counts for nothing: it is not read either.
fn sizes_of_sides(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    conflicts: &[ExtractedConflictFile],
) -> Result<Vec<usize>, CommandError> {
    let sides = |conflict: &ExtractedConflictFile| {
        let key = &conflict.key;
        [&key.base_oid, &key.ours_oid, &key.theirs_oid]
            .into_iter()
            .filter(|oid| !oid.is_empty())
            .cloned()
            .collect::<Vec<_>>()
    };
    let asked: String = conflicts
        .iter()
        .flat_map(sides)
        .map(|oid| oid + "\n")
        .collect();
    let out = run_quarantined_with_stdin(
        repo,
        quarantine,
        quarantine.alternates(),
        &["cat-file", "--batch-check=%(objecttype) %(objectsize)"],
        asked.as_bytes(),
        AUTO_RESOLVE_TIME,
    )?;
    let text = String::from_utf8_lossy(&out);
    let mut answers = text.lines();
    let mut size = || -> Result<usize, CommandError> {
        let answer = answers.next().ok_or("git cat-file left out an object")?;
        Ok(answer
            .strip_prefix("blob ")
            .and_then(|size| size.parse().ok())
            .unwrap_or(0))
    };
    conflicts
        .iter()
        .map(|conflict| {
            sides(conflict)
                .iter()
                .try_fold(0usize, |sum, _| Ok(sum.saturating_add(size()?)))
        })
        .collect()
}

/// What the rules make of one merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OdbMerge {
    Clean {
        tree_oid: String,
    },
    /// Every conflicted file was settled. The tree has no conflict markers.
    Settled {
        tree_oid: String,
        files: Vec<AutoResolvedFile>,
    },
    /// At least one was not, so none is.
    Left {
        why: String,
    },
}

/// Merges two commits inside `quarantine` and settles by rule what conflicts.
/// Everything it writes stays in there.
pub(crate) fn merge_in_quarantine(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    ours: &str,
    theirs: &str,
    merge_base: Option<&str>,
    budget: &mut AutoResolveBudget,
) -> Result<OdbMerge, CommandError> {
    budget.in_time(|budget| merge_in_time(repo, quarantine, ours, theirs, merge_base, budget))
}

fn merge_in_time(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    ours: &str,
    theirs: &str,
    merge_base: Option<&str>,
    budget: &mut AutoResolveBudget,
) -> Result<OdbMerge, CommandError> {
    let alternates = quarantine.alternates();
    let inspection = inspect_merge_conflicts_in_quarantine_with_base(
        repo,
        quarantine,
        ours,
        theirs,
        merge_base,
        budget.files,
    )?;
    if inspection.clean {
        return Ok(OdbMerge::Clean {
            tree_oid: inspection.merged_tree_oid,
        });
    }
    let left = |why: String| Ok(OdbMerge::Left { why });
    if let Some(kind) = inspection.other_kind {
        return left(format!("git reports a `{kind}`, which no rule settles"));
    }
    if inspection.conflict_without_file || inspection.conflicts.is_empty() {
        return left("git reports a conflict that is in none of the files".into());
    }

    // Git takes a file for a renamed one by how alike the two are, and then calls the
    // rest a conflict of the contents.
    for commit in [ours, theirs] {
        if let Some(path) = missing_from(repo, quarantine, commit, &inspection.conflicts)? {
            return left(format!("{path}: it was renamed on one side"));
        }
    }

    let mut files = Vec::with_capacity(inspection.conflicts.len());
    let mut inputs = Vec::with_capacity(inspection.conflicts.len());
    let sizes = sizes_of_sides(repo, quarantine, &inspection.conflicts)?;
    for (conflict, size) in inspection.conflicts.iter().zip(sizes) {
        let path = &conflict.key.path;
        budget.charge(size)?;
        let sides = read_conflict_sides(repo, quarantine, conflict);
        let [base, ours, theirs] = [0, 1, 2].map(|side| sides[side].as_deref());
        if let Some(driver) = own_merge_driver(repo, path, budget)? {
            return left(format!("{path}: {driver}"));
        }
        let settled = settled_by_rule(resolve_with_budget(
            repo,
            &conflict.key,
            base,
            ours,
            theirs,
            &mut budget.devmap,
        ));
        match settled {
            Ok(SettledFile { tier, mode, bytes }) => {
                files.push(AutoResolvedFile {
                    path: path.clone(),
                    tier,
                });
                inputs.push(ProposedFileInput {
                    path: path.clone(),
                    mode,
                    bytes,
                });
            }
            Err(why) => return left(format!("{path}: {why}")),
        }
    }
    let tree_oid = materialize_resolved_tree_in_quarantine(
        repo,
        quarantine,
        alternates,
        &inspection.merged_tree_oid,
        &inputs,
    )?;
    Ok(OdbMerge::Settled { tree_oid, files })
}

/// The first conflicted file that `commit` does not have under that name.
fn missing_from<'a>(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    commit: &str,
    conflicts: &'a [ExtractedConflictFile],
) -> Result<Option<&'a str>, CommandError> {
    let mut args = vec![
        "--literal-pathspecs",
        "ls-tree",
        "-z",
        "--name-only",
        "--full-tree",
        commit,
        "--",
    ];
    args.extend(conflicts.iter().map(|conflict| conflict.key.path.as_str()));
    let listed = quarantined(repo, quarantine, &args)?;
    let has: HashSet<&str> = listed.split('\0').collect();
    let mut paths = conflicts.iter().map(|conflict| conflict.key.path.as_str());
    Ok(paths.find(|path| !has.contains(path)))
}

/// Moves what `quarantine` holds into the repository, as the land queue does. No
/// ref names it yet: that is a command of its own, which the gate is asked about.
fn keep_objects(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    budget: &AutoResolveBudget,
) -> Result<(), CommandError> {
    let objects = resolve_git_common_dir(repo)?.join("objects");
    migrate_quarantine(repo, quarantine, &objects, budget.deadline)
        .map_err(|error| CommandError::plain(error.to_string()))
}

/// Whether one merge may settle its conflicts by rule, and what it settled.
#[derive(Debug, Default)]
pub(crate) struct AutoResolve {
    on: bool,
    pub files: Vec<AutoResolvedFile>,
}

impl AutoResolve {
    pub(crate) fn when(on: bool) -> Self {
        Self {
            on,
            files: Vec::new(),
        }
    }

    pub(crate) fn is_on(&self) -> bool {
        self.on
    }

    /// The tree of `theirs` merged into `ours`, after git found conflicts there.
    /// `None` when it is off, and `Err` with the reason when it stays a conflict.
    pub(crate) fn settle(
        &mut self,
        repo: &Path,
        ours: &str,
        theirs: &str,
    ) -> Option<Result<String, String>> {
        self.on.then(|| {
            self.try_settle(repo, ours, theirs)
                .map_err(CommandError::into_message)
        })
    }

    fn try_settle(
        &mut self,
        repo: &Path,
        ours: &str,
        theirs: &str,
    ) -> Result<String, CommandError> {
        let quarantine =
            ObjectQuarantine::new(repo).map_err(|e| CommandError::plain(e.to_string()))?;
        AutoResolveBudget::per_operation().in_time(|budget| {
            match merge_in_quarantine(repo, &quarantine, ours, theirs, None, budget)? {
                OdbMerge::Settled { tree_oid, files } => {
                    keep_objects(repo, &quarantine, budget)?;
                    self.files = files;
                    Ok(tree_oid)
                }
                OdbMerge::Left { why } => Err(why.into()),
                // Git called it a conflict a moment ago.
                OdbMerge::Clean { .. } => Err("git no longer reports the conflict".into()),
            }
        })
    }
}

/// A branch copied commit by commit, with its conflicts settled by rule.
pub(crate) enum RuleReplay {
    NewTip {
        tip: String,
        files: Vec<AutoResolvedFile>,
    },
    Left {
        why: String,
    },
}

/// Copies `base..old_tip` onto `onto` after `git replay` of the same range has
/// reported a conflict. The caller has asked the gate about that replay, and asks
/// about moving the branch; until then nothing names the copies.
///
/// A copy is what `git replay` makes: the same author, date, message and extra
/// headers, without the signature, except that a message in another encoding stays
/// in it. A commit whose changes are all there already is
/// left out, as it is by `git replay`.
pub(crate) fn replay_by_rule(
    repo: &Path,
    onto: &str,
    base: &str,
    old_tip: &str,
) -> Result<RuleReplay, CommandError> {
    AutoResolveBudget::per_operation()
        .in_time(|budget| replay_in_time(repo, onto, base, old_tip, budget))
}

fn replay_in_time(
    repo: &Path,
    onto: &str,
    base: &str,
    old_tip: &str,
    budget: &mut AutoResolveBudget,
) -> Result<RuleReplay, CommandError> {
    let left = |why: String| Ok(RuleReplay::Left { why });
    let range = format!("{base}..{old_tip}");
    let most = format!("--max-count={}", MAX_AUTO_RESOLVE_COMMITS + 1);
    let listed = git_text(
        repo,
        &["rev-list", "--topo-order", "--parents", &most, &range, "--"],
    )?;
    let mut commits: Vec<&str> = listed.lines().collect();
    if commits.len() > MAX_AUTO_RESOLVE_COMMITS {
        return left(format!(
            "it has more than {MAX_AUTO_RESOLVE_COMMITS} commits"
        ));
    }
    commits.reverse();
    let committer = git_text(repo, &["var", "GIT_COMMITTER_IDENT"])?;
    let quarantine = ObjectQuarantine::new(repo).map_err(|e| CommandError::plain(e.to_string()))?;
    let mut tip = onto.to_string();
    let mut expected_parent = base;
    let mut files: Vec<AutoResolvedFile> = Vec::new();
    for line in commits {
        let Some((commit, parent)) = line.split_once(' ') else {
            return left("it has a commit without a parent".into());
        };
        if parent != expected_parent {
            return left("its commits are not one after the other".into());
        }
        expected_parent = commit;
        let merged = merge_in_quarantine(repo, &quarantine, &tip, commit, Some(parent), budget)?;
        let tree = match merged {
            OdbMerge::Clean { tree_oid } => tree_oid,
            OdbMerge::Settled {
                tree_oid,
                files: settled,
            } => {
                for file in settled {
                    if !files.contains(&file) {
                        files.push(file);
                    }
                }
                tree_oid
            }
            OdbMerge::Left { why } => {
                return left(format!("{}: {why}", commit.get(..9).unwrap_or(commit)))
            }
        };
        let tree_of = |commit: &str| {
            quarantined(
                repo,
                &quarantine,
                &["rev-parse", &format!("{commit}^{{tree}}")],
            )
        };
        if tree == tree_of(&tip)? && tree_of(commit)? != tree_of(parent)? {
            continue;
        }
        let raw = run_quarantined_with_stdin(
            repo,
            &quarantine,
            quarantine.alternates(),
            &["cat-file", "commit", commit],
            b"",
            AUTO_RESOLVE_TIME,
        )?;
        let copy = copied_commit(&raw, &tree, &tip, committer.trim())
            .ok_or_else(|| format!("Commit {commit} could not be read"))?;
        let written = run_quarantined_with_stdin(
            repo,
            &quarantine,
            quarantine.alternates(),
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            &copy,
            AUTO_RESOLVE_TIME,
        )?;
        tip = String::from_utf8_lossy(&written).trim().to_string();
        if !is_full_lowercase_oid(&tip) {
            return Err(format!("git hash-object answered {tip:?} for a copy of {commit}").into());
        }
    }
    if tip == onto {
        return left("nothing of its own would be left of it".into());
    }
    keep_objects(repo, &quarantine, budget)?;
    Ok(RuleReplay::NewTip { tip, files })
}

/// The answer of a git command that reads through `quarantine`.
fn quarantined(
    repo: &Path,
    quarantine: &ObjectQuarantine,
    args: &[&str],
) -> Result<String, CommandError> {
    let out = run_quarantined_with_stdin(
        repo,
        quarantine,
        quarantine.alternates(),
        args,
        b"",
        AUTO_RESOLVE_TIME,
    )?;
    Ok(String::from_utf8_lossy(&out).trim().to_string())
}

/// The commit object `raw` with another tree, parent and committer, and without a
/// signature. A header can go on over lines that begin with a space.
fn copied_commit(raw: &[u8], tree: &str, parent: &str, committer: &str) -> Option<Vec<u8>> {
    let end = raw.windows(2).position(|two| two == b"\n\n")?;
    let mut copy = format!("tree {tree}\nparent {parent}\n").into_bytes();
    let mut keep = false;
    let mut author = false;
    for line in raw[..end].split(|&byte| byte == b'\n') {
        if !line.starts_with(b" ") {
            let name = line.split(|&byte| byte == b' ').next()?;
            author |= name == b"author";
            keep = !matches!(
                name,
                b"tree" | b"parent" | b"committer" | b"gpgsig" | b"gpgsig-sha256" | b"mergetag"
            );
        }
        if keep {
            copy.extend_from_slice(line);
            copy.push(b'\n');
        }
        if line.starts_with(b"author ") {
            copy.extend_from_slice(format!("committer {committer}\n").as_bytes());
        }
    }
    copy.extend_from_slice(&raw[end + 1..]);
    author.then_some(copy)
}

// ── Shared Proposal Resolution & Landing Helpers ─────────────────────────────

/// Per-chunk resolution choice accepted from MCP and CLI JSON payloads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProposalChunkChoiceInput {
    pub choice: String,
    #[serde(default)]
    pub custom: Option<String>,
}

/// Per-file proposal resolution input accepted by MCP, `waylode-worktree`, and
/// the unified `waylode` CLI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProposalResolutionInput {
    pub file_path: String,
    pub choice: String,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub chunks: Option<Vec<ProposalChunkChoiceInput>>,
    #[serde(default)]
    pub hold_reason: Option<String>,
}

/// Parses a single chunk choice string + optional custom text into
/// [`ConflictResolutionChoice`].
pub fn parse_chunk_choice(
    input: &ProposalChunkChoiceInput,
) -> Result<ConflictResolutionChoice, String> {
    match input.choice.as_str() {
        "accept_ours" | "AcceptOurs" | "ours" => Ok(ConflictResolutionChoice::AcceptOurs),
        "accept_theirs" | "AcceptTheirs" | "theirs" => Ok(ConflictResolutionChoice::AcceptTheirs),
        "accept_both_ours_first" | "AcceptBothOursFirst" | "both_ours_first" => {
            Ok(ConflictResolutionChoice::AcceptBothOursFirst)
        }
        "accept_both_theirs_first" | "AcceptBothTheirsFirst" | "both_theirs_first" => {
            Ok(ConflictResolutionChoice::AcceptBothTheirsFirst)
        }
        "custom" | "Custom" => {
            let text = input
                .custom
                .clone()
                .ok_or_else(|| "chunk choice 'custom' requires a 'custom' string".to_string())?;
            if text.len() > MAX_PROPOSAL_FILE_BYTES {
                return Err(format!(
                    "custom chunk content exceeds {MAX_PROPOSAL_FILE_BYTES} bytes"
                ));
            }
            Ok(ConflictResolutionChoice::Custom(text))
        }
        other => Err(format!(
            "unsupported chunk resolution choice {other:?} (expected accept_ours, accept_theirs, accept_both_ours_first, accept_both_theirs_first, or custom)"
        )),
    }
}

/// Parses a [`ProposalResolutionInput`] into a [`ProposalFileResolution`].
pub fn parse_proposal_resolution_input(
    item: &ProposalResolutionInput,
) -> Result<ProposalFileResolution, String> {
    let choice = match item.choice.as_str() {
        "accept_proposal" => ProposalResolutionChoice::AcceptProposal,
        "ours" => ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Ours),
        "theirs" => ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Theirs),
        "content" => {
            let text = item.content.clone().ok_or_else(|| {
                format!(
                    "proposal resolution choice 'content' for {} requires a 'content' string",
                    item.file_path
                )
            })?;
            if text.len() > MAX_PROPOSAL_FILE_BYTES {
                return Err(format!(
                    "proposal resolution content for {} exceeds {MAX_PROPOSAL_FILE_BYTES} bytes",
                    item.file_path
                ));
            }
            ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Content(text))
        }
        "chunks" => {
            let raw_chunks = item.chunks.as_ref().ok_or_else(|| {
                format!(
                    "proposal resolution choice 'chunks' for {} requires a non-empty 'chunks' array",
                    item.file_path
                )
            })?;
            if raw_chunks.is_empty() {
                return Err(format!(
                    "proposal resolution choice 'chunks' for {} requires at least one chunk choice",
                    item.file_path
                ));
            }
            let mut parsed = Vec::with_capacity(raw_chunks.len());
            for chunk in raw_chunks {
                parsed.push(parse_chunk_choice(chunk)?);
            }
            ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Chunks(parsed))
        }
        other => {
            return Err(format!(
                "unsupported proposal resolution choice {other:?} (expected accept_proposal, ours, theirs, content, or chunks)"
            ));
        }
    };
    Ok(ProposalFileResolution {
        file_path: item.file_path.clone(),
        revision: item.revision.clone(),
        choice,
    })
}

/// Whether `choice` puts text into the file that is in neither side of the
/// conflict nor in the parked proposal.
fn brings_own_text(choice: &ProposalResolutionChoice) -> bool {
    match choice {
        ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Content(_)) => true,
        ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Chunks(chunks)) => chunks
            .iter()
            .any(|chunk| matches!(chunk, ConflictResolutionChoice::Custom(_))),
        _ => false,
    }
}

/// Request for landing a parked conflict proposal via the shared service.
pub struct LandProposalServiceRequest {
    pub repo_path: String,
    pub proposal_ref: String,
    pub target_branch: String,
    pub expected_proposal_commit_oid: Option<String>,
    pub expected_target_tip_oid: Option<String>,
    pub tree_oid: Option<String>,
    pub resolutions: Vec<ProposalResolutionInput>,
    pub held: bool,
    pub resolver: Option<String>,
    pub default_resolver: String,
    pub requested_by: Option<String>,
    pub default_requested_by: String,
    pub commit_message: Option<String>,
    pub session: Option<CommitSessionContext>,
    pub resolver_session: Option<CommitSessionContext>,
}

/// Why a proposal was not landed.
#[derive(Debug)]
pub(crate) enum ProposalRefusal {
    /// It never got to the land queue: the request, the gate or the proposal.
    Request(String),
    Land(LandError),
}

impl From<String> for ProposalRefusal {
    fn from(why: String) -> Self {
        Self::Request(why)
    }
}

impl From<CommandError> for ProposalRefusal {
    fn from(error: CommandError) -> Self {
        Self::Request(error.into_message())
    }
}

impl std::fmt::Display for ProposalRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Request(why) => f.write_str(why),
            Self::Land(error) => error.fmt(f),
        }
    }
}

/// Longest session, actor, transcript path or summary a caller may record.
const MAX_SESSION_FIELD_BYTES: usize = 4096;

fn check_session(name: &str, session: Option<&CommitSessionContext>) -> Result<(), String> {
    let Some(session) = session else {
        return Ok(());
    };
    if session.session_id.trim().is_empty() {
        return Err(format!("{name} needs a session_id"));
    }
    let longest = [
        Some(&session.session_id),
        Some(&session.actor_kind),
        session.transcript_path.as_ref(),
        session.summary.as_ref(),
    ]
    .into_iter()
    .flatten()
    .map(String::len)
    .max();
    if longest.is_some_and(|len| len > MAX_SESSION_FIELD_BYTES) {
        return Err(format!(
            "a field of {name} exceeds {MAX_SESSION_FIELD_BYTES} bytes"
        ));
    }
    Ok(())
}

/// Verifies, builds, gates, and CAS-lands a parked ODB conflict proposal with
/// full support for `accept_proposal`, `ours`, `theirs`, `content`, and
/// `chunks` choices plus `session` and `resolver_session` attribution.
///
/// `route` is how the caller's commands are judged.
pub(crate) fn land_proposal_with_resolutions(
    req: LandProposalServiceRequest,
    route: HostRoute,
) -> Result<ResolvedProposalLandOutcome, ProposalRefusal> {
    crate::repository_trust::require(Path::new(&req.repo_path))?;
    let repo = validate_repo(&req.repo_path)?;
    land_proposals::validate_proposal_ref(&req.proposal_ref)?;

    check_session("session", req.session.as_ref())?;
    check_session("resolver_session", req.resolver_session.as_ref())?;

    let target_branch = req
        .target_branch
        .trim()
        .strip_prefix("refs/heads/")
        .unwrap_or_else(|| req.target_branch.trim())
        .to_string();
    if target_branch.is_empty() {
        return Err("target_branch must be non-empty".to_string().into());
    }

    let pkg = land_proposals::read_proposal_by_ref(&repo, &req.proposal_ref)?
        .ok_or_else(|| format!("proposal ref {} does not exist", req.proposal_ref))?;

    if req.resolutions.is_empty() {
        return Err(
            "action 'land' requires per-file resolutions; tree_oid only checks the tree they build"
                .to_string()
                .into(),
        );
    }
    if req.resolutions.len() > MAX_PROPOSAL_FILES {
        return Err(format!(
            "{} resolutions were given, and a proposal has at most {MAX_PROPOSAL_FILES} files",
            req.resolutions.len()
        )
        .into());
    }

    let target_ref = format!("refs/heads/{target_branch}");
    route.guard(
        &req.repo_path,
        &HostCommand::git(["update-ref"])
            .reference(&target_ref)
            .line(),
    )?;

    let mut parsed_resolutions = Vec::with_capacity(req.resolutions.len());
    let mut choice_by_path: HashMap<String, (&str, Option<String>)> =
        HashMap::with_capacity(req.resolutions.len());
    for item in &req.resolutions {
        parsed_resolutions.push(parse_proposal_resolution_input(item)?);
        choice_by_path.insert(
            item.file_path.clone(),
            (item.choice.as_str(), item.hold_reason.clone()),
        );
    }

    // Text of the caller's own is judged as a write of that file, as it is when a
    // conflict is saved in a checkout. One refusal refuses the whole landing.
    for item in &parsed_resolutions {
        if brings_own_text(&item.choice) {
            crate::harness::guard_file(&req.repo_path, &item.file_path, "modify")?;
        }
    }

    let built = build_proposal_tree_for_landing(
        &req.repo_path,
        &BuildProposalTreeRequest {
            proposal_ref: req.proposal_ref.clone(),
            expected_proposal_commit_oid: req.expected_proposal_commit_oid.clone(),
            target_tip_oid: req.expected_target_tip_oid.clone(),
            resolutions: parsed_resolutions,
        },
        req.tree_oid.as_deref(),
    )?;

    let mut verdicts: Vec<FileResolutionVerdict> = built
        .keys
        .into_iter()
        .map(|key| {
            let entry = choice_by_path.get(&key.path);
            let hold = entry
                .and_then(|(_, h)| h.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(reason) = hold {
                FileResolutionVerdict::held(key, ResolutionOrigin::Model, reason.to_string())
            } else if req.held {
                FileResolutionVerdict::held(key, ResolutionOrigin::Model, "held for manual review")
            } else if matches!(entry.map(|(c, _)| *c), Some("ours" | "theirs")) {
                FileResolutionVerdict::resolved_by_rule(key, None, None)
            } else {
                // Text from the caller is a proposal, whoever wrote it: only a
                // whole side is taken as it is.
                FileResolutionVerdict::proposed_by_model(key, None, None)
            }
        })
        .collect();
    if verdicts.is_empty() {
        let dummy_key = ConflictFileKey::new(
            "proposal",
            "0".repeat(40),
            "0".repeat(40),
            "0".repeat(40),
            "100644",
            "100644",
            "100644",
        );
        let v = if req.held {
            FileResolutionVerdict::held(
                dummy_key,
                ResolutionOrigin::Model,
                "held for manual review",
            )
        } else {
            FileResolutionVerdict::proposed_by_model(dummy_key, None, None)
        };
        verdicts.push(v);
    }

    let resolver = req
        .resolver
        .filter(|s| !s.trim().is_empty())
        .or_else(|| (!pkg.summary.resolver.trim().is_empty()).then(|| pkg.summary.resolver.clone()))
        .unwrap_or(req.default_resolver);
    let requested_by = req
        .requested_by
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            (!pkg.summary.requested_by.trim().is_empty()).then(|| pkg.summary.requested_by.clone())
        })
        .unwrap_or(req.default_requested_by);

    global_land_queue()
        .land_resolved_proposal(ResolvedProposalLandRequest {
            repo,
            proposal_ref: req.proposal_ref,
            target_branch,
            expected_proposal_commit_oid: req.expected_proposal_commit_oid,
            expected_target_tip_oid: built.target_tip_oid,
            tree_oid: built.tree_oid,
            answer: LandAnswer { files: verdicts },
            resolver,
            requested_by,
            commit_message: req.commit_message,
            session: req.session,
            resolver_session: req.resolver_session,
            route,
            cancel: None,
        })
        .map_err(ProposalRefusal::Land)
}

#[cfg(test)]
#[path = "conflict_service_tests.rs"]
mod tests;
