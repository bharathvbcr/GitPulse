// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What happens to the branches stacked on one that has just landed.
//!
//! [`plan`] finds them and where each one was cut. [`suggest`] records that, so
//! a restack can still be done after the landed branch is gone. [`run`] rewrites
//! them, for a person who turned that on.
//!
//! Rules `run` keeps:
//!
//! - Every old tip is in an undo snapshot (`refs/gitpulse/ops/<n>`) and in a
//!   written [`RestackRecord`] before the first branch moves.
//! - A branch is rewritten only as `git replay` plus one ref update that names
//!   the expected old tip. There is no fallback to `git rebase`: whatever replay
//!   cannot do is left for the person. So no checkout is ever mid-rebase. Only for
//!   a person who turned that on as well, a conflict is settled by rule
//!   ([`crate::engine::conflict_service`]), and the step names each such file.
//! - It stays away from the main checkout, a worktree in use or with changes, a
//!   branch in a rebase or bisect, and one that moved. A branch with a merge or a
//!   signed commit, one already pushed, one whose restack would leave commits out,
//!   one with another branch inside it, and one without commits of its own are only
//!   suggested.
//! - A branch that is not rewritten holds up its own descendants, not its
//!   siblings, and nothing here changes the result of the landing.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::engine::agent_bus::restack_hold;
use crate::engine::conflict_service::{auto_resolved_note, AutoResolvedFile};
use crate::engine::git_cli::{git_captured, git_text, resolve_git_common_dir};
use crate::engine::git_writer::{
    is_full_oid, repo_mutation_lock, validate_ref_name, validate_short_ref_name, BranchMoves,
    BranchReplay, OpAsk, OP_REF_PREFIX,
};
use crate::engine::land_queue::PostLandRestackMode;
use crate::engine::restack_facts;
use crate::engine::stack_restack::{marks_the_same, stacked_on};
use crate::engine::GitWriter;
use crate::fs_entry::read_bounded_nofollow;
use crate::harness::GateArgv;
use crate::ipc_error::CommandError;
use crate::path_layout::{repo_records_dir, RESTACK_RECORDS};
use crate::stack::StackedBranchNode;

/// Under the shared Git directory, where records were before they moved to the state folder.
/// A contained agent could write there, so nothing in it is acted on.
const OLD_RECORDS_DIR: &str = "gitpulse/restacks";
const MAX_RECORD_ID_LEN: usize = 128;
pub(crate) const RECORD_CAP_BYTES: usize = 4 * 1024 * 1024;
/// Finished records kept per repository.
const MAX_RECORDS: usize = 20;

/// Why a branch without commits of its own is not moved unasked. For the list, where
/// each entry has a Restack button.
fn nothing_of_its_own(onto: &str) -> String {
    format!(
        "Nothing has been added on this branch yet. Is it a new branch? Then press Restack, and \
         it starts from the current {onto}. Is it a backup? Then leave it, or it no longer keeps \
         the old version."
    )
}

/// One branch to restack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    pub branch: String,
    /// The branch it is stacked on now: the target, or a sibling step.
    pub onto: String,
    /// What it is recorded on until it is restacked: `onto`, or another branch on the
    /// same commit as that one, if the stack already says so.
    pub sits_on: String,
    /// The last commit that belongs to what it was stacked on.
    pub fork_point: String,
    pub old_tip: String,
    /// Why it is not rewritten automatically whatever its checkout looks like.
    pub held: Option<(RestackStatus, String)>,
    /// Saved as such: see [`crate::stack::StackBranchMeta::one_of_several`].
    pub one_of_several: bool,
}

/// How a branch stacked on a landed one came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestackStatus {
    /// Not started. Only in the record of a run that was interrupted.
    Planned,
    /// The ref update was about to be made. Only in an interrupted run.
    Rewriting,
    Restacked,
    /// Left for the person to do.
    Suggested,
    /// Left alone, for the reason in `note`.
    Skipped,
    /// Protected, locked, or only marking another branch's commit: not offered.
    Kept,
    /// The policy gate said no.
    Refused,
    Conflict,
    Failed,
}

/// One branch of a [`RestackRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostLandRestackStep {
    pub branch: String,
    pub onto: String,
    pub fork_point: String,
    pub old_tip: String,
    pub new_tip: Option<String>,
    pub status: RestackStatus,
    pub note: Option<String>,
    /// The files on `new_tip` that a rule settled. Written down before the branch
    /// moves, and kept for as long as it is there: nobody has read them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settled: Vec<AutoResolvedFile>,
}

impl PostLandRestackStep {
    /// Says `note` about the step, after what was settled by rule in it.
    pub(super) fn say(&mut self, note: Option<String>) {
        self.note = joined(auto_resolved_note(&self.settled), note);
    }

    /// The branch is not on its new commits, nor on any file settled in them.
    fn did_not_move(&mut self) {
        self.new_tip = None;
        self.settled.clear();
    }

    fn planned(step: &Step) -> Self {
        Self {
            branch: step.branch.clone(),
            onto: step.onto.clone(),
            fork_point: step.fork_point.clone(),
            old_tip: step.old_tip.clone(),
            new_tip: None,
            status: step
                .held
                .as_ref()
                .map_or(RestackStatus::Planned, |(status, _)| *status),
            note: step.held.as_ref().map(|(_, why)| why.clone()),
            settled: Vec::new(),
        }
    }
}

/// What the stack knew about a branch before a restack by hand, which can put it onto
/// another parent. The undo gives exactly this back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StackBefore {
    branch: String,
    parent: String,
    base: Option<String>,
    one_of_several: bool,
}

/// The written account of one restack: made before the first branch moves, kept so
/// it can be undone, and what tells a crash from a finished run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestackRecord {
    pub id: String,
    pub created_at_ms: u64,
    pub target_branch: String,
    /// The undo snapshot that keeps every old tip.
    pub snapshot_ref: String,
    pub finished: bool,
    pub undone: bool,
    /// Started with the Restack button, and not after a landing.
    #[serde(default)]
    pub by_hand: bool,
    /// An undo was tried last, and a branch had to stay.
    #[serde(default)]
    pub undo_held: bool,
    /// What the person has to look at after the undo, though the branches are back.
    #[serde(default)]
    pub undo_left: Vec<String>,
    /// Kept in the file and not sent to a panel. Empty after a landing.
    #[serde(skip)]
    pub(crate) stack_before: Vec<StackBefore>,
    /// Not finished, and the process that ran it is gone. Set when read.
    #[serde(default)]
    pub interrupted: bool,
    pub steps: Vec<PostLandRestackStep>,
}

/// A [`RestackRecord`] as written, with the process that is working on it.
#[derive(Debug, Serialize, Deserialize)]
struct Stored {
    record: RestackRecord,
    #[serde(default)]
    stack_before: Vec<StackBefore>,
    pid: u32,
    pid_start_ns: Option<u64>,
    pid_identity: Option<String>,
}

/// The restacks this process is working on, by record.
static RUNNING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Ends with the run, a panic included: after one the process is still there and
/// nobody is working on the restack any more.
struct Running(String);

impl Running {
    fn start(id: &str) -> Self {
        let mut running = RUNNING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        running.insert(id.to_string());
        Self(id.to_string())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
    }
}

impl Stored {
    fn owner_is_gone(&self) -> bool {
        let own = self.pid == std::process::id()
            && self.pid_start_ns
                == crate::workbench::process_birth::stamp(self.pid).map(|stamp| stamp.start_ns);
        if own {
            return !RUNNING
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(&self.record.id);
        }
        use crate::workbench::process_birth::{recorded_liveness, running_since, stamp, Liveness};
        match self.pid_start_ns {
            Some(start) => matches!(
                recorded_liveness(
                    self.pid,
                    start,
                    self.pid_identity.as_deref(),
                    &running_since
                ),
                Liveness::Gone
            ),
            None => stamp(self.pid).is_none(),
        }
    }
}

/// Whether a command may run, and whether a worktree is free.
pub(crate) struct Checks<'a> {
    /// Asked about each command with the folder it runs in: see
    /// [`GateArgv::judged_in`].
    pub gate: &'a dyn Fn(&GateArgv<'_>) -> Result<(), String>,
    /// `Err` with the reason while anything works in the worktree, or when that
    /// cannot be told.
    pub worktree_free: &'a dyn Fn(&str) -> Result<(), String>,
    /// Whether conflicts may be settled by rule: the person's own setting.
    pub auto_resolve: bool,
}

impl Checks<'_> {
    pub(super) fn ask(&self, argv: &GateArgv<'_>) -> Result<(), CommandError> {
        (self.gate)(argv).map_err(CommandError::plain)
    }

    /// The new tip of a branch that `git replay` could not copy, with the files that
    /// were settled by rule. `Err` is what to add to the conflict: nothing when that
    /// is off.
    pub(super) fn settle_conflicts(
        &self,
        repo: &Path,
        onto: &str,
        base: &str,
        old_tip: &str,
    ) -> Result<(String, Vec<AutoResolvedFile>), String> {
        use crate::engine::conflict_service::{replay_by_rule, RuleReplay};
        if !self.auto_resolve {
            return Err(String::new());
        }
        let why = match replay_by_rule(repo, onto, base, old_tip) {
            Ok(RuleReplay::NewTip { tip, files }) => return Ok((tip, files)),
            Ok(RuleReplay::Left { why }) => why,
            Err(error) => error.into_message(),
        };
        Err(format!(". Nothing was settled by rule: {why}"))
    }
}

/// The branches of `stack`, or an error when some of them could not be placed: a
/// branch stacked on the landed one may then be missing, and would lose it.
pub(crate) fn complete_stack(
    stack: crate::stack::StackHierarchyPayload,
) -> Result<Vec<StackedBranchNode>, CommandError> {
    if stack.unresolved_branches > 0 || stack.walk_incomplete {
        return Err(format!(
            "what {} of the branches are stacked on could not be found out",
            match stack.unresolved_branches {
                0 => "some".to_string(),
                count => count.to_string(),
            }
        )
        .into());
    }
    Ok(stack.nodes)
}

/// The branches stacked on `landed`, nearest first, as they were before the
/// landing: `nodes` has to be read before any ref moves.
///
/// A branch without commits of its own is only suggested. It can be new, and then it
/// may move along. Or it keeps the old commits as a backup, and moving it could leave
/// them on no branch at all. Both look the same, on the landed commit as well.
///
/// Every branch on a commit is a step, so that where it was cut is saved for all of
/// them. One is the branch, the others only mark its commit, such as `feat/x-backup`:
/// those stay and say so. When the stack's record does not tell which is which, all
/// of them are only suggested. What sits on a branch that is protected or locked is
/// left out, because it stays where it is.
pub(crate) fn plan(
    repo: &Path,
    nodes: &[StackedBranchNode],
    landed: &HashSet<String>,
    target: &str,
) -> Result<Vec<Step>, CommandError> {
    let landed_tips: HashSet<&str> = nodes
        .iter()
        .filter(|n| landed.contains(&n.branch_name))
        .map(|n| n.tip_commit_id.as_str())
        .collect();
    let recorded = GitWriter::read_stack_metadata(repo)?;

    let mut roots: Vec<&StackedBranchNode> = nodes
        .iter()
        .filter(|n| landed_tips.contains(n.tip_commit_id.as_str()) && n.branch_name != target)
        .collect();
    // The landed one before a backup of it, because messages name it.
    roots.sort_by_key(|n| (!landed.contains(&n.branch_name), &n.branch_name));
    let mut seen: HashSet<&str> = roots.iter().map(|n| n.branch_name.as_str()).collect();
    let mut steps = Vec::new();
    for node in roots.iter().filter(|n| !landed.contains(&n.branch_name)) {
        let held = match history_kept_because(repo, &node.branch_name)? {
            Some(why) => (RestackStatus::Kept, why),
            None => (RestackStatus::Suggested, nothing_of_its_own(target)),
        };
        steps.push(Step {
            branch: node.branch_name.clone(),
            onto: target.to_string(),
            sits_on: target.to_string(),
            fork_point: node.tip_commit_id.clone(),
            old_tip: node.tip_commit_id.clone(),
            held: Some(held),
            one_of_several: true,
        });
    }
    // A branch, what its children can be stacked on once it is dealt with, and the
    // branches on its commit that stay after the landing.
    let mut queue: VecDeque<(&StackedBranchNode, Vec<&str>, Vec<&str>)> = roots
        .into_iter()
        .map(|n| (n, vec![target], Vec::new()))
        .collect();

    while let Some((below, bases, beside)) = queue.pop_front() {
        for commit in stacked_on(nodes, below, target, &recorded) {
            let mut here = commit.here;
            here.retain(|node| seen.insert(&node.branch_name));
            let Some(&first) = here.first() else { continue };
            let (cut, left_out) = fork_point(repo, below, first, commit.base, target)?;
            let unclear = (!commit.known).then(|| match commit.names.as_slice() {
                [alone] => format!(
                    "'{alone}' was one of several branches on the same commit, and nothing \
                     recorded says that it is the branch and not a marker"
                ),
                _ => format!(
                    "these branches are on the same commit: {}. Nothing recorded says which one \
                     is the branch and which only marks it, so none is moved without you",
                    commit.names.join(", ")
                ),
            });
            let onto = commit
                .names
                .iter()
                .filter_map(|name| recorded.get(*name))
                .map(|meta| meta.parent_branch.as_str())
                .find(|parent| bases.contains(parent))
                .unwrap_or(bases[0]);
            let empty = (cut == first.tip_commit_id).then(|| nothing_of_its_own(onto));
            let why_ask: Vec<String> = unclear.into_iter().chain(left_out).chain(empty).collect();
            let mut movable = Vec::new();
            for node in here {
                let name = node.branch_name.as_str();
                // Recorded as cut from another one on this commit. That stays true.
                let cut_from = recorded
                    .get(name)
                    .filter(|meta| !meta.one_of_several)
                    .map(|meta| meta.parent_branch.as_str())
                    .filter(|parent| commit.names.contains(parent));
                let onto = cut_from.unwrap_or(onto);
                let sits_on = recorded
                    .get(name)
                    .map(|meta| meta.parent_branch.as_str())
                    .filter(|parent| beside.contains(parent))
                    .unwrap_or(onto);
                let is_branch = commit.known && name == commit.names[0];
                let marked = cut_from.or((commit.known && !is_branch).then_some(commit.names[0]));
                let held = if let Some(why) = history_kept_because(repo, name)? {
                    Some((RestackStatus::Kept, why))
                } else if let Some(real) = marked {
                    Some((RestackStatus::Kept, marks_the_same(real)))
                } else {
                    movable.push(name);
                    (!why_ask.is_empty()).then(|| (RestackStatus::Suggested, why_ask.join(". ")))
                };
                steps.push(Step {
                    branch: name.to_string(),
                    onto: onto.to_string(),
                    sits_on: sits_on.to_string(),
                    fork_point: cut_from.map_or(&cut, |_| &node.tip_commit_id).clone(),
                    old_tip: node.tip_commit_id.clone(),
                    held,
                    one_of_several: !is_branch && cut_from.is_none(),
                });
            }
            if !movable.is_empty() {
                queue.push_back((first, movable, commit.names));
            }
        }
    }
    hold_entangled(repo, &mut steps)?;
    Ok(steps)
}

/// Holds back every step that has another branch inside its own commits, and the
/// step of that branch. One by one, they would be pulled apart. By hand they move
/// together.
fn hold_entangled(repo: &Path, steps: &mut [Step]) -> Result<(), CommandError> {
    let heads = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname:lstrip=2)",
            "refs/heads",
        ],
    )?;
    let mut held: Vec<(String, String)> = Vec::new();
    for step in steps.iter() {
        if matches!(step.held, Some((RestackStatus::Kept, _))) {
            continue;
        }
        let range = format!("{}..{}", step.fork_point, step.old_tip);
        let listed = git_text(repo, &["rev-list", &range, "--"])?;
        let commits: HashSet<&str> = listed.lines().collect();
        let mut inside = Vec::new();
        for (oid, inner) in heads.lines().filter_map(|line| line.split_once(' ')) {
            if oid != step.old_tip
                && commits.contains(oid)
                && history_kept_because(repo, inner)?.is_none()
            {
                inside.push(inner);
            }
        }
        if inside.is_empty() {
            continue;
        }
        // Then it is not restacked at all, by hand neither, and says so itself.
        let merges = GitWriter::merge_commits_since(repo, &step.fork_point, &step.old_tip)?;
        for inner in inside {
            let built_on_it = format!("'{}' is built on it", step.branch);
            if !merges.is_empty() {
                let why = format!("{built_on_it}, and has a merge commit, so it cannot move along");
                held.push((inner.to_string(), why));
                continue;
            }
            held.push((
                step.branch.clone(),
                format!(
                    "'{inner}' is a branch inside its commits. Restacked one by one the two would \
                     come apart. By hand they move together"
                ),
            ));
            let why = format!("{built_on_it}. Restack '{}' to move both", step.branch);
            held.push((inner.to_string(), why));
        }
    }
    for (branch, why) in held {
        let of_branch = steps.iter_mut().find(|step| step.branch == branch);
        if let Some(step) = of_branch.filter(|step| step.held.is_none()) {
            step.held = Some((RestackStatus::Suggested, why));
        }
    }
    Ok(())
}

/// Where `child` was cut from `parent`, and why it must not be rewritten from
/// there without asking, if so.
///
/// The recorded base when the child still contains it: once the parent was
/// amended or rebased, git alone would point below the parent's own commits.
/// But then the commits up to it are in the child alone, and may be work that
/// was never landed: an amended parent and one that was reset look the same. A
/// person has to see their names.
///
/// Otherwise the merge base. That one also wins when it is newer than the
/// recorded base, because the child has taken in more of the parent since.
pub(super) fn fork_point(
    repo: &Path,
    parent: &StackedBranchNode,
    child: &StackedBranchNode,
    recorded: Option<&str>,
    target: &str,
) -> Result<(String, Option<String>), CommandError> {
    let found = git_text(
        repo,
        &["merge-base", &parent.tip_commit_id, &child.tip_commit_id],
    )
    .map(|out| out.trim().to_string());
    let Some(recorded) = recorded else {
        return Ok((found?, None));
    };
    if !is_ancestor(repo, recorded, &child.tip_commit_id)? {
        return Ok((found?, None));
    }
    if is_ancestor(repo, recorded, &parent.tip_commit_id)? {
        return Ok((found?, None));
    }
    let landed = format!("refs/heads/{target}");
    let only_in_child = [recorded, "--not", &parent.tip_commit_id, &landed];
    let left_out = restack_facts::name_commits(repo, &only_in_child)?;
    Ok((
        recorded.to_string(),
        left_out.map(|(_, named)| {
            format!(
                "'{}' was changed after this branch was cut from it, and no longer contains \
                 {named}. A restack would leave that out here too",
                parent.branch_name
            )
        }),
    ))
}

pub(super) fn is_ancestor(repo: &Path, ancestor: &str, of: &str) -> Result<bool, CommandError> {
    let run = git_captured(repo, &["merge-base", "--is-ancestor", ancestor, of])?;
    match run.status_code {
        0 => Ok(true),
        // 1 is "no"; a commit that is not there any more cannot be a base either.
        1 | 128 => Ok(false),
        code => Err(format!("git merge-base --is-ancestor exited {code}").into()),
    }
}

/// Why nothing may rewrite `branch`: it is protected or locked.
pub(super) fn history_kept_because(
    repo: &Path,
    branch: &str,
) -> Result<Option<String>, CommandError> {
    let protected = crate::engine::deadbranch::default_protected_branches();
    if protected.iter().any(|kept| kept == branch) {
        return Ok(Some("it is a protected branch".to_string()));
    }
    if crate::engine::git_writer::is_default_branch(repo, branch)? {
        return Ok(Some("it is the default branch".to_string()));
    }
    if crate::engine::worktree::check_branch_locked_in(repo, branch)?.is_some() {
        return Ok(Some("it is locked, or under archive/".to_string()));
    }
    Ok(
        crate::engine::land_queue::ci_toml_protected_branch_reason(repo, branch)?
            .map(|why| format!("it is {why}")),
    )
}

/// What became of the branches stacked on the ones that landed.
#[derive(Debug, Default)]
pub(crate) struct AfterLanding {
    pub steps: Vec<PostLandRestackStep>,
    /// The [`RestackRecord`] to undo, when branches were rewritten.
    pub record_id: Option<String>,
    /// Why nothing, or less than was asked for, was done.
    pub note: Option<String>,
    /// Why the landed branches must not be deleted: they are the only trace of
    /// where a branch on top of them was cut.
    pub keep_landed: Option<String>,
}

/// Handles the branches stacked on `landed`, as `mode` says. Never fails: the
/// landing is done, and nothing that goes wrong here may look like it was not.
///
/// `stack` was read before the landing.
pub(crate) fn after_landing(
    repo_path: &str,
    repo: &Path,
    target: &str,
    mode: PostLandRestackMode,
    stack: Result<Vec<StackedBranchNode>, CommandError>,
    landed: &HashSet<String>,
    checks: &Checks<'_>,
) -> AfterLanding {
    if mode == PostLandRestackMode::Off || landed.is_empty() {
        return AfterLanding::default();
    }
    let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let steps = match stack.and_then(|nodes| plan(repo, &nodes, landed, target)) {
            Ok(steps) => steps,
            Err(error) => {
                return AfterLanding::unknown(format!(
                    "the stack could not be read: {}",
                    error.message()
                ))
            }
        };
        let unsaved = suggest(repo, &steps);
        let mut after = AfterLanding {
            steps: steps
                .iter()
                .map(|step| {
                    let mut shown = PostLandRestackStep::planned(step);
                    if shown.status == RestackStatus::Planned {
                        shown.status = RestackStatus::Suggested;
                    }
                    if let Some(why) = unsaved.get(&step.branch) {
                        shown.note = Some(format!("where it was cut could not be saved: {why}"));
                    }
                    shown
                })
                .collect(),
            ..AfterLanding::default()
        };
        if let Some((branch, why)) = unsaved.first_key_value() {
            after.keep_landed = Some(format!(
                "kept, because where '{branch}' was cut from it could not be saved: {why}"
            ));
            return after;
        }
        if mode == PostLandRestackMode::Auto && !steps.is_empty() {
            match run(repo_path, repo, target, &steps, checks) {
                Ok(record) => {
                    after.record_id = record
                        .steps
                        .iter()
                        .any(|step| step.new_tip.is_some())
                        .then(|| record.id.clone());
                    after.steps = record.steps;
                }
                Err(error) => {
                    after.note = Some(format!(
                        "nothing was restacked automatically: {}",
                        error.message()
                    ));
                }
            }
        }
        after
    }));
    handled.unwrap_or_else(|_| {
        AfterLanding::unknown("restacking stopped on an internal error".to_string())
    })
}

impl AfterLanding {
    fn unknown(why: String) -> Self {
        Self {
            keep_landed: Some(format!("kept, because {why}")),
            note: Some(why),
            ..Self::default()
        }
    }
}

/// Records where each branch was cut, so its restack can be done later.
/// Returns the branches that could not be recorded, with the reason.
pub(crate) fn suggest(repo: &Path, steps: &[Step]) -> BTreeMap<String, String> {
    let mut failed = BTreeMap::new();
    // Those that are never restacked too: one can be unlocked later.
    for step in steps {
        let base = Some(step.fork_point.as_str());
        let several = step.one_of_several;
        if let Err(error) =
            GitWriter::set_stack_entry(repo, &step.branch, &step.sits_on, base, several)
        {
            failed.insert(step.branch.clone(), error.message().to_string());
        }
    }
    failed
}

/// Rewrites every branch of `steps` it safely can, in order. An error means
/// nothing was started.
pub(crate) fn run(
    repo_path: &str,
    repo: &Path,
    target: &str,
    steps: &[Step],
    checks: &Checks<'_>,
) -> Result<RestackRecord, CommandError> {
    GitWriter::require_replay(repo)?;
    // Takes the repository lock itself.
    let snapshot = GitWriter::record_op_snapshot(
        repo_path,
        &format!("waylode restack after landing into {target}"),
        None,
        None,
        &OpAsk::default(),
    )
    .map_err(|error| {
        CommandError::from(format!(
            "the way back could not be prepared: {}",
            error.message()
        ))
    })?;
    let mut record = RestackRecord::begin(target, snapshot.op_ref, steps);
    let _running = Running::start(&record.id);
    let store = Store::open(repo)?;
    store.write(&record)?;

    // What each branch points at once its own step is done.
    let mut done: HashMap<String, String> = HashMap::new();
    for index in 0..record.steps.len() {
        if record.steps[index].status != RestackStatus::Planned {
            continue;
        }
        let onto = record.steps[index].onto.clone();
        let onto_oid = if onto == target {
            branch_tip(repo, target)
        } else {
            done.get(&onto).cloned().ok_or_else(|| {
                format!("'{onto}', which it is stacked on, was not restacked").into()
            })
        };
        let (status, note) = match onto_oid {
            Err(error) => (RestackStatus::Skipped, Some(error.message().to_string())),
            Ok(onto_oid) => {
                match rewrite(
                    repo_path,
                    repo,
                    &store,
                    &mut record,
                    index,
                    &onto_oid,
                    checks,
                ) {
                    Ok(note) => (RestackStatus::Restacked, note),
                    Err(Stopped { status, why }) => (status, Some(why)),
                }
            }
        };
        let step = &mut record.steps[index];
        step.status = status;
        if status == RestackStatus::Restacked {
            if let Some(tip) = &step.new_tip {
                done.insert(step.branch.clone(), tip.clone());
            }
        } else if step.new_tip != branch_tip(repo, &step.branch).ok() {
            // Kept when a failure left the branch there after all, for the undo.
            step.did_not_move();
        }
        step.say(note);
        store.write_or_log(&record);
    }
    record.finished = true;
    store.write_or_log(&record);
    Ok(record)
}

/// Why one branch was not rewritten.
pub(super) struct Stopped {
    pub status: RestackStatus,
    pub why: String,
}

fn skipped(why: impl Into<String>) -> Stopped {
    Stopped {
        status: RestackStatus::Skipped,
        why: why.into(),
    }
}

/// A question that got no answer is a reason to leave the branch alone.
fn unanswered(error: CommandError) -> Stopped {
    skipped(format!("could not be checked: {}", error.message()))
}

/// Rewrites one branch. The order is the point: the hold comes before the check
/// for an agent, that check is made again under the repository lock, and the
/// record names the new tip before the ref does.
fn rewrite(
    repo_path: &str,
    repo: &Path,
    store: &Store,
    record: &mut RestackRecord,
    index: usize,
    onto_oid: &str,
    checks: &Checks<'_>,
) -> Result<Option<String>, Stopped> {
    let PostLandRestackStep {
        branch,
        onto,
        fork_point,
        old_tip,
        ..
    } = record.steps[index].clone();
    let merges = GitWriter::merge_commits_since(repo, &fork_point, &old_tip).map_err(unanswered)?;
    if let Some(merge) = merges.first() {
        return Err(Stopped {
            status: RestackStatus::Suggested,
            why: format!(
                "it contains the merge commit {}, which an automatic restack would flatten",
                short(merge)
            ),
        });
    }
    let published = restack_facts::published(repo, &branch, &onto, &fork_point, &old_tip)
        .map_err(unanswered)?;
    if let Some(why) = published {
        return Err(Stopped {
            status: RestackStatus::Suggested,
            why: format!("{why}, and rewriting it here would leave the two apart"),
        });
    }
    let signed = restack_facts::signed_commits(repo, &fork_point, &old_tip).map_err(unanswered)?;
    if signed > 0 {
        return Err(Stopped {
            status: RestackStatus::Suggested,
            why: format!("{signed} of its commits are signed, and a restack drops signatures"),
        });
    }
    let worktree = worktree_of(repo, &branch)?;
    let _hold = restack_hold::take(repo_path, &branch, worktree.as_deref())
        .map_err(|error| skipped(error.message()))?;
    if let Some(path) = &worktree {
        require_clean(path)?;
        (checks.worktree_free)(path).map_err(skipped)?;
    }
    #[cfg(test)]
    tests::between_check_and_rewrite(repo_path, &branch);

    let lock = repo_mutation_lock(repo);
    let _locked = lock.lock().map_err(|error| skipped(error.message()))?;
    if branch_tip(repo, &branch).map_err(unanswered)? != old_tip {
        return Err(skipped("it moved after the restack was planned"));
    }
    if onto != record.target_branch && branch_tip(repo, &onto).map_err(unanswered)? != onto_oid {
        return Err(skipped(format!("'{onto}' moved after it was restacked")));
    }
    if worktree_of(repo, &branch)? != worktree {
        return Err(skipped("it was checked out somewhere else meanwhile"));
    }
    if let Some(path) = &worktree {
        require_clean(path)?;
    }

    let refused = |error: CommandError| Stopped {
        status: RestackStatus::Refused,
        why: error.into_message(),
    };
    let failed = |error: CommandError| Stopped {
        status: RestackStatus::Failed,
        why: error.message().to_string(),
    };
    let mut settled = Vec::new();
    let new_tip = if onto_oid == fork_point {
        // Already where it should be: a replay would only change its commit ids.
        old_tip.clone()
    } else {
        let replay = GitWriter::replay_branch_argv(onto_oid, &fork_point, &branch);
        let allowed = replay
            .args()
            .judged_in(repo, &mut |argv| checks.ask(argv))
            .map_err(refused)?;
        match GitWriter::replay_branch(repo, allowed, &fork_point, &branch, &old_tip)
            .map_err(failed)?
        {
            BranchReplay::NewTip(tip) => tip,
            BranchReplay::Conflict => {
                let (tip, files) = checks
                    .settle_conflicts(repo, onto_oid, &fork_point, &old_tip)
                    .map_err(|left| Stopped {
                        status: RestackStatus::Conflict,
                        why: format!("its commits conflict with '{onto}'{left}"),
                    })?;
                settled = files;
                tip
            }
        }
    };
    if new_tip != old_tip {
        let moves = GitWriter::plan_moves(repo, &[(&branch, &old_tip, &new_tip)])
            .map_err(failed)?
            .map_err(skipped)?;
        let allowed = moves
            .judged(repo, &mut |argv| checks.ask(argv))
            .map_err(refused)?;
        // Asking the gate takes time, so this is looked at once more.
        if let Some(path) = &worktree {
            (checks.worktree_free)(path).map_err(skipped)?;
        }
        record.steps[index].new_tip = Some(new_tip.clone());
        record.steps[index].settled = settled;
        record.steps[index].say(None);
        record.steps[index].status = RestackStatus::Rewriting;
        // Not known to be written is not written: then the branch stays.
        store.write(record).map_err(failed)?;
        allowed.run().map_err(failed)?;
    }
    record.steps[index].new_tip = Some(new_tip);
    Ok(
        GitWriter::set_stack_parent(repo, &branch, &onto, Some(onto_oid))
            .err()
            .map(|error| {
                format!(
                    "restacked, but its new base could not be recorded: {}",
                    error.message()
                )
            }),
    )
}

/// Two things to say about one restack, either of which there may be.
pub(crate) fn joined(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (Some(first), Some(second)) => Some(format!("{first} {second}")),
        (first, second) => first.or(second),
    }
}

/// Leaves a worktree alone that has uncommitted work or an operation under way.
pub(super) fn require_clean(path: &str) -> Result<(), Stopped> {
    if let Some(parked) = crate::engine::repo_op::detect(Path::new(path)).map_err(unanswered)? {
        return Err(skipped(format!(
            "a {} is in progress in its worktree",
            parked.kind.label()
        )));
    }
    let (changed, truncated) =
        crate::engine::worktree::user_changed_paths(path).map_err(unanswered)?;
    if truncated || !changed.is_empty() {
        return Err(skipped("its worktree has uncommitted changes"));
    }
    Ok(())
}

/// The linked worktree `branch` is checked out in, if any. The main checkout is
/// the person's, and a branch checked out twice has no single one: neither is
/// touched.
/// Neither is a branch that a rebase or bisect has taken over, in any worktree.
pub(super) fn worktree_of(repo: &Path, branch: &str) -> Result<Option<String>, Stopped> {
    if let Some(why) = restack_facts::operation_on(repo, branch).map_err(unanswered)? {
        return Err(skipped(why));
    }
    let entries = crate::engine::worktree::read_worktree_entries(repo).map_err(unanswered)?;
    let mut holders = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.branch.as_deref() == Some(branch));
    match (holders.next(), holders.next()) {
        (None, _) => Ok(None),
        (Some((0, _)), _) => Err(skipped("it is checked out in the main checkout")),
        (Some(_), Some(_)) => Err(skipped("it is checked out in more than one worktree")),
        (Some((_, entry)), None) => Ok(Some(entry.path.clone())),
    }
}

pub(super) fn branch_tip(repo: &Path, branch: &str) -> Result<String, CommandError> {
    let spec = format!("refs/heads/{branch}^{{commit}}");
    git_text(repo, &["rev-parse", "--verify", "--quiet", &spec]).map(|out| out.trim().to_string())
}

pub(super) fn short(oid: &str) -> &str {
    &oid[..oid.len().min(12)]
}

/// Why `record` cannot be undone before one of the `later` ones: a branch that was put
/// onto one of its branches afterwards would stay on commits nothing else has any more.
fn has_a_later_one_on_top(
    repo: &Path,
    record: &RestackRecord,
    later: &[RestackRecord],
) -> Result<Option<String>, CommandError> {
    for below in &record.steps {
        let Some(restacked) = &below.new_tip else {
            continue;
        };
        let on_top = later
            .iter()
            .flat_map(|record| &record.steps)
            .filter(|step| step.onto == below.branch && step.new_tip.is_some());
        for step in on_top {
            let at = format!("refs/heads/{}", step.branch);
            let tip = git_text(repo, &["for-each-ref", "--format=%(objectname)", &at])?;
            // Empty when it is gone. It can also be somewhere else by now.
            if tip.trim().is_empty() || !is_ancestor(repo, restacked, tip.trim())? {
                continue;
            }
            let (upper, lower) = (&step.branch, &below.branch);
            let why = if step.new_tip.as_deref() == Some(tip.trim()) {
                format!(
                    "'{upper}' was restacked onto '{lower}' after this and still sits on it. \
                     Undo that restack first."
                )
            } else {
                format!(
                    "'{upper}' has new commits since the restack, so the restack of '{lower}' \
                     can no longer be undone here."
                )
            };
            return Ok(Some(format!("{why} Nothing was changed.")));
        }
    }
    Ok(None)
}

/// Puts every branch of the restack `id` back, last one first. A branch that has
/// moved since, is in use, or is refused by the gate stays, and its step says why. So
/// do the ones below it: put back alone, they would no longer be part of it. With a
/// branch of a later restack on top, nothing is put back.
pub(crate) fn undo(
    repo_path: &str,
    repo: &Path,
    id: &str,
    checks: &Checks<'_>,
) -> Result<RestackRecord, CommandError> {
    validate_record_id(id)?;
    let store = Store::open(repo)?;
    let mut records = store.read_all()?;
    let Some(at) = records.iter().position(|record| record.id == id) else {
        if store.old_unfinished().iter().any(|record| record.id == id) {
            return Err("That restack was recorded in the repository by an earlier version of \
                        Waylode, where an agent could have changed the record, so Waylode does not \
                        move branches by it. Compare each branch with the commit listed for it, and \
                        choose \"Keep as it is\" when you are done."
                .into());
        }
        return Err("That restack is no longer recorded".into());
    };
    let mut record = records.swap_remove(at);
    if !record.finished && !record.interrupted {
        return Err("That restack is still running".into());
    }
    // Newest first, so the later ones are those before it.
    if let Some(why) = has_a_later_one_on_top(repo, &record, &records[..at])? {
        return Err(why.into());
    }
    let mut all_back = true;
    let mut left = Vec::new();
    let mut below_one_that_stays: HashSet<String> = HashSet::new();
    for index in (0..record.steps.len()).rev() {
        let Some(new_tip) = record.steps[index].new_tip.clone() else {
            continue;
        };
        let put_back = if below_one_that_stays.contains(&record.steps[index].branch) {
            Err(skipped("a branch that is stacked on it stays"))
        } else {
            put_back(repo_path, repo, &record, index, &new_tip, checks)
        };
        let step = &mut record.steps[index];
        match put_back {
            Ok(also) => {
                step.did_not_move();
                step.status = RestackStatus::Suggested;
                step.note = Some("put back where it was".to_string());
                left.extend(
                    also.into_iter()
                        .map(|also| format!("'{}': {also}", step.branch)),
                );
            }
            Err(Stopped { why, .. }) => {
                all_back = false;
                below_one_that_stays.insert(step.onto.clone());
                step.say(Some(format!("not put back: {why}")));
            }
        }
    }
    record.finished = true;
    record.interrupted = false;
    record.undone = all_back;
    record.undo_held = !all_back;
    record.undo_left = left;
    // The branches are where the steps say, whether that can be written down or not.
    // An undo that is asked for once more finds them there.
    if let Err(error) = store.write(&record) {
        record.undo_left.push(format!(
            "The undo could not be written down, so it can still be offered: {}",
            error.message()
        ));
    }
    Ok(record)
}

/// The checkout that has a branch, for putting it back.
struct Holder {
    path: Option<String>,
    /// Where the person works and pressed the button. Nobody else is asked there.
    persons: bool,
}

impl Holder {
    /// The checkout that has to be free.
    fn guarded(&self) -> Option<&str> {
        self.path.as_deref().filter(|_| !self.persons)
    }
}

fn holder_of(repo: &Path, branch: &str, by_hand: bool) -> Result<Holder, Stopped> {
    let here =
        by_hand && super::stack_restack::is_checked_out_here(repo, branch).map_err(unanswered)?;
    if !here {
        let path = worktree_of(repo, branch)?;
        return Ok(Holder {
            path,
            persons: false,
        });
    }
    if let Some(why) = restack_facts::operation_on(repo, branch).map_err(unanswered)? {
        return Err(skipped(why));
    }
    Ok(Holder {
        path: Some(repo.to_string_lossy().into_owned()),
        persons: true,
    })
}

/// Gives the stack back what it knew about the branch of `step`. A restack by hand only
/// changed that for branches it knew; an automatic one has saved where each was cut.
fn record_as_before(
    repo: &Path,
    record: &RestackRecord,
    step: &PostLandRestackStep,
) -> Result<(), CommandError> {
    if !record.by_hand {
        return GitWriter::set_stack_parent(repo, &step.branch, &step.onto, Some(&step.fork_point));
    }
    match record
        .stack_before
        .iter()
        .find(|known| known.branch == step.branch)
    {
        Some(known) => GitWriter::set_stack_entry(
            repo,
            &known.branch,
            &known.parent,
            known.base.as_deref(),
            known.one_of_several,
        ),
        None => Ok(()),
    }
}

/// Answers with what else there is to say once the branch is back.
fn put_back(
    repo_path: &str,
    repo: &Path,
    record: &RestackRecord,
    index: usize,
    new_tip: &str,
    checks: &Checks<'_>,
) -> Result<Vec<String>, Stopped> {
    let mut also = Vec::new();
    let step = &record.steps[index];
    // Locked or protected since: then it stays where it is.
    if let Some(why) = history_kept_because(repo, &step.branch).map_err(unanswered)? {
        return Err(skipped(why));
    }
    let worktree = holder_of(repo, &step.branch, record.by_hand)?;
    let _hold = restack_hold::take(repo_path, &step.branch, worktree.guarded())
        .map_err(|error| skipped(error.message()))?;
    let lock = repo_mutation_lock(repo);
    let _locked = lock.lock().map_err(|error| skipped(error.message()))?;
    let tip = branch_tip(repo, &step.branch).map_err(unanswered)?;
    if tip != step.old_tip && tip != new_tip {
        return Err(skipped("it has moved since"));
    }
    let files_are_at = |commit: &str| match &worktree.path {
        Some(path) => shows(path, commit, (&step.old_tip, new_tip)).map_err(unanswered),
        None => Ok(true),
    };
    let files_are_back = files_are_at(&step.old_tip)?;
    if tip == step.old_tip && !files_are_back {
        finish_undo(repo, step, new_tip, &worktree, checks).map_err(|stopped| Stopped {
            why: format!(
                "the branch is where it was, but the files in its worktree are not: {}",
                stopped.why
            ),
            ..stopped
        })?;
    } else if tip != step.old_tip {
        require_unpushed(repo, step)?;
        if worktree.path.is_some() && files_are_back && !files_are_at(new_tip)? {
            // The checkout never followed the restack.
            let moves = GitWriter::plan_ref_put_back(&step.branch, new_tip, &step.old_tip);
            run_checked(repo, &moves, &worktree, checks)?;
            // Git writes the files before the index. When it was stopped in between,
            // the index is the old one and some files are not.
            let checkout = worktree.path.as_deref().map(Path::new);
            also.extend(
                checkout.and_then(|at| {
                    GitWriter::files_a_restack_left(repo, &step.old_tip, new_tip, at)
                }),
            );
        } else {
            move_back(repo, step, new_tip, &worktree, checks)?;
        }
    }
    // The branch is back. What fails now is said beside that, and not instead of it.
    if let Err(error) = record_as_before(repo, record, step) {
        also.push(format!(
            "What it is stacked on could not be recorded, so look at the plan of the next \
             restack with care: {}",
            error.message()
        ));
    }
    Ok(also)
}

/// Finishes an undo that was cut short: the branch is back, and its worktree still
/// has the restacked files staged. They go back together with the branch, so it has
/// to go to them once more. That comes after every check, and when it does not work
/// out, the branch is put back where it was found.
fn finish_undo(
    repo: &Path,
    step: &PostLandRestackStep,
    new_tip: &str,
    worktree: &Holder,
    checks: &Checks<'_>,
) -> Result<(), Stopped> {
    let Some(path) = &worktree.path else {
        return Ok(());
    };
    if !staged_is(path, new_tip).map_err(unanswered)? {
        return Err(skipped(
            "what is staged there is neither the old nor the restacked version. Landed files can \
             be among it, so look at `git status` there",
        ));
    }
    require_unpushed(repo, step)?;
    let run = git_captured(
        Path::new(path),
        &["diff", "--no-ext-diff", "--no-textconv", "--quiet", "--"],
    )
    .map_err(unanswered)?;
    if run.status_code != 0 {
        return Err(skipped("there are changes in it that are not staged"));
    }
    let forward = GitWriter::plan_ref_put_back(&step.branch, &step.old_tip, new_tip);
    let as_found = GitWriter::plan_ref_put_back(&step.branch, new_tip, &step.old_tip);
    let back = GitWriter::plan_move_from_elsewhere(repo, &step.branch, new_tip, &step.old_tip)
        .map_err(unanswered)?
        .map_err(skipped)?;
    // Everything is asked before the branch goes anywhere. Asking takes time, and
    // being stopped in between would leave it on the restacked commit.
    let ask = &mut |argv: &GateArgv<'_>| checks.ask(argv);
    let refused = |error: CommandError| skipped(error.message());
    let forward = forward.judged(repo, ask).map_err(refused)?;
    let as_found = as_found.judged(repo, ask).map_err(refused)?;
    let back = back.judged(repo, ask).map_err(refused)?;
    if let Some(path) = worktree.guarded() {
        (checks.worktree_free)(path).map_err(skipped)?;
    }
    forward.run().map_err(refused)?;
    back.run().map_err(|error| {
        let mut why = error.into_message();
        let still_there = branch_tip(repo, &step.branch).is_ok_and(|tip| tip == new_tip);
        if still_there {
            if let Err(error) = as_found.run() {
                why = format!(
                    "{why}. The branch is on the restacked commit again: {}",
                    error.message()
                );
            }
        }
        skipped(why)
    })
}

/// Moves the branch and its checkout back together.
fn move_back(
    repo: &Path,
    step: &PostLandRestackStep,
    new_tip: &str,
    worktree: &Holder,
    checks: &Checks<'_>,
) -> Result<(), Stopped> {
    let moves = GitWriter::plan_moves(repo, &[(&step.branch, new_tip, &step.old_tip)])
        .map_err(unanswered)?
        .map_err(skipped)?;
    run_checked(repo, &moves, worktree, checks)
}

fn run_checked(
    repo: &Path,
    moves: &BranchMoves,
    worktree: &Holder,
    checks: &Checks<'_>,
) -> Result<(), Stopped> {
    let allowed = moves
        .judged(repo, &mut |argv| checks.ask(argv))
        .map_err(|error| skipped(error.message()))?;
    if let Some(path) = worktree.guarded() {
        (checks.worktree_free)(path).map_err(skipped)?;
    }
    allowed.run().map_err(|error| skipped(error.message()))
}

fn require_unpushed(repo: &Path, step: &PostLandRestackStep) -> Result<(), Stopped> {
    match restack_facts::pushed_as(repo, &step.branch, &step.onto, &step.fork_point)
        .map_err(unanswered)?
    {
        Some(at) => Err(skipped(format!("it has been pushed since, to {at}"))),
        None => Ok(()),
    }
}

/// Whether the checkout at `path` shows `commit` as far as the two commits `between`
/// differ. Whatever else is staged there says nothing about which one it is on.
fn shows(path: &str, commit: &str, between: (&str, &str)) -> Result<bool, CommandError> {
    require_full_oid("commit", commit)?;
    require_full_oid("between.0", between.0)?;
    require_full_oid("between.1", between.1)?;
    let names = |args: &[&str]| -> Result<HashSet<String>, CommandError> {
        let run = git_captured(Path::new(path), args)?.require_complete("git diff")?;
        if !run.success {
            return Err(format!("git {} exited {}", args[0], run.status_code).into());
        }
        let listed = String::from_utf8_lossy(&run.stdout);
        Ok(listed.split_terminator('\0').map(str::to_string).collect())
    };
    let differ = names(&[
        "diff-tree",
        "-r",
        "-z",
        "--name-only",
        between.0,
        between.1,
        "--",
    ])?;
    let staged = names(&["diff-index", "--cached", "-z", "--name-only", commit, "--"])?;
    Ok(differ.is_disjoint(&staged))
}

/// Whether exactly the files of `commit` are staged in the checkout at `path`.
fn staged_is(path: &str, commit: &str) -> Result<bool, CommandError> {
    require_full_oid("commit", commit)?;
    let run = git_captured(
        Path::new(path),
        &["diff-index", "--cached", "--quiet", commit, "--"],
    )?;
    match run.status_code {
        0 => Ok(true),
        1 => Ok(false),
        code => Err(format!("git diff-index exited {code}").into()),
    }
}

/// Marks an interrupted restack as seen, so it is not reported again. Changes no
/// branch, and it can still be undone.
pub(crate) fn acknowledge(repo: &Path, id: &str) -> Result<(), CommandError> {
    validate_record_id(id)?;
    let store = Store::open(repo)?;
    let mut record = records(repo)?
        .into_iter()
        .find(|record| record.id == id)
        .ok_or("That restack is no longer recorded")?;
    if !record.finished && !record.interrupted {
        return Err("That restack is still running".into());
    }
    record.finished = true;
    record.interrupted = false;
    store.write(&record)
}

/// The recorded restacks, newest first. One that a crash cut short says for each
/// branch whether it was done; nothing is ever continued from here.
pub(crate) fn records(repo: &Path) -> Result<Vec<RestackRecord>, CommandError> {
    let store = Store::open(repo)?;
    let mut records = store.read_all()?;
    for record in records.iter_mut().filter(|record| record.interrupted) {
        for step in &mut record.steps {
            let tip = branch_tip(repo, &step.branch).ok();
            match (step.status, tip.as_deref()) {
                (RestackStatus::Planned, _) => {
                    step.note = Some("not started".to_string());
                }
                (RestackStatus::Rewriting, tip) if tip == step.new_tip.as_deref() => {
                    step.status = RestackStatus::Restacked;
                    step.say(Some(
                        "restacked, but its worktree may still show the files from before"
                            .to_string(),
                    ));
                }
                (RestackStatus::Rewriting, tip) if tip == Some(step.old_tip.as_str()) => {
                    step.status = RestackStatus::Planned;
                    step.did_not_move();
                    step.note = Some("not done".to_string());
                }
                (RestackStatus::Rewriting, _) => {
                    step.say(Some("it has moved since".to_string()));
                }
                _ => {}
            }
        }
    }
    records.extend(store.old_unfinished());
    records.sort_by(|a, b| b.id.cmp(&a.id));
    Ok(records)
}

/// A restack by hand while its branches move: the same record, and with it the same
/// undo and the same report after a crash, as for one after a landing.
pub(super) struct ByHand {
    store: Store,
    record: RestackRecord,
    _running: Running,
}

impl ByHand {
    /// Written when everything has been allowed, right before the first branch moves.
    /// Each of `steps` has its new tip already.
    pub(super) fn begin(
        repo: &Path,
        onto: &str,
        snapshot_ref: &str,
        steps: Vec<PostLandRestackStep>,
    ) -> Result<Self, CommandError> {
        let mut record = RestackRecord::begin(onto, snapshot_ref.to_string(), &[]);
        record.by_hand = true;
        let known = GitWriter::read_stack_metadata(repo)?;
        record.stack_before = steps
            .iter()
            .filter_map(|step| known.get(&step.branch).map(|meta| (&step.branch, meta)))
            .map(|(branch, meta)| StackBefore {
                branch: branch.clone(),
                parent: meta.parent_branch.clone(),
                base: meta.base_oid.clone(),
                one_of_several: meta.one_of_several,
            })
            .collect();
        record.steps = steps;
        let running = Running::start(&record.id);
        let store = Store::open(repo)?;
        store.write(&record)?;
        Ok(Self {
            store,
            record,
            _running: running,
        })
    }

    /// The branches that are on their new commits now, and the record that can put them
    /// back. When there are none, there is nothing to put back and no record stays.
    pub(super) fn finish(
        mut self,
        repo: &Path,
        failed: Option<&CommandError>,
    ) -> (Vec<String>, String) {
        for step in &mut self.record.steps {
            // One that cannot be read may have moved. The undo looks again.
            let elsewhere =
                branch_tip(repo, &step.branch).is_ok_and(|tip| Some(&tip) != step.new_tip.as_ref());
            step.status = match failed {
                Some(_) => RestackStatus::Failed,
                None => RestackStatus::Restacked,
            };
            if elsewhere {
                step.did_not_move();
            }
            step.say(failed.map(|error| error.message().to_string()));
        }
        let moved: Vec<String> = self
            .record
            .steps
            .iter()
            .filter(|step| {
                step.new_tip
                    .as_ref()
                    .is_some_and(|tip| *tip != step.old_tip)
            })
            .map(|step| step.branch.clone())
            .collect();
        if moved.is_empty() {
            self.store.remove(&self.record.id);
        } else {
            self.record.finished = true;
            self.store.write_or_log(&self.record);
        }
        (moved, self.record.id.clone())
    }
}

/// The undo snapshots that a record still needs: they keep the commits that its undo
/// goes back to. An error means that this cannot be told, and then none may go.
pub(crate) fn needed_snapshots(repo: &Path) -> Result<HashSet<String>, CommandError> {
    let store = Store::open(repo)?;
    Ok(store
        .read_all()?
        .into_iter()
        .chain(store.old_unfinished())
        .filter(|record| !record.undone)
        .filter(|record| !record.finished || record.steps.iter().any(|s| s.new_tip.is_some()))
        .map(|record| record.snapshot_ref)
        .collect())
}

impl RestackRecord {
    fn begin(target: &str, snapshot_ref: String, steps: &[Step]) -> Self {
        let created_at_ms = crate::ledger::ids::now_millis();
        let serial = snapshot_ref.rsplit('/').next().unwrap_or("0");
        Self {
            id: format!("{created_at_ms}-{serial}"),
            created_at_ms,
            target_branch: target.to_string(),
            snapshot_ref: snapshot_ref.clone(),
            finished: false,
            undone: false,
            by_hand: false,
            undo_held: false,
            undo_left: Vec::new(),
            stack_before: Vec::new(),
            interrupted: false,
            steps: steps.iter().map(PostLandRestackStep::planned).collect(),
        }
    }
}

/// A record's id is one file name, so a record is only ever read, written or
/// removed inside its store.
pub(crate) fn validate_record_id(id: &str) -> Result<(), CommandError> {
    if id.is_empty()
        || id.len() > MAX_RECORD_ID_LEN
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("Invalid restack record id".into());
    }
    Ok(())
}

/// Only a full commit id goes to Git from a record.
fn require_full_oid(field: &str, oid: &str) -> Result<(), CommandError> {
    if !is_full_oid(oid) {
        return Err(format!("Invalid {field}: expected a full commit OID").into());
    }
    Ok(())
}

/// Every name and commit of a record, checked before it is written and after it is read.
fn validate_record(record: &RestackRecord) -> Result<(), CommandError> {
    validate_record_id(&record.id)?;
    validate_short_ref_name(&record.target_branch)?;
    validate_ref_name(&record.snapshot_ref)?;
    if !record.snapshot_ref.starts_with(OP_REF_PREFIX) {
        return Err(format!("Invalid snapshot_ref: must start with '{OP_REF_PREFIX}'").into());
    }
    for step in &record.steps {
        validate_short_ref_name(&step.branch)?;
        validate_short_ref_name(&step.onto)?;
        require_full_oid("step.fork_point", &step.fork_point)?;
        require_full_oid("step.old_tip", &step.old_tip)?;
        if let Some(new_tip) = &step.new_tip {
            require_full_oid("step.new_tip", new_tip)?;
        }
    }
    for entry in &record.stack_before {
        validate_short_ref_name(&entry.branch)?;
        validate_short_ref_name(&entry.parent)?;
        if let Some(base) = &entry.base {
            require_full_oid("stack_before.base", base)?;
        }
    }
    Ok(())
}

/// The records of one repository, stored in Waylode's unified SQLite database
/// (`<state_dir>/repo-records.v1.sqlite`) keyed by `portable_repo_id`, which no
/// contained agent can write.
struct Store {
    db_path: PathBuf,
    common_git_dir: PathBuf,
    /// [`OLD_RECORDS_DIR`] of this repository.
    old: PathBuf,
}

impl Store {
    fn open(repo: &Path) -> Result<Self, CommandError> {
        let common = resolve_git_common_dir(repo)?;
        let db_path = crate::repo_records_store::db_path()?;
        Ok(Self {
            db_path,
            common_git_dir: common.clone(),
            old: common.join(OLD_RECORDS_DIR),
        })
    }

    fn write(&self, record: &RestackRecord) -> Result<(), CommandError> {
        validate_record(record)?;
        let pid = std::process::id();
        let stamp = crate::workbench::process_birth::stamp(pid);
        let json = serde_json::to_string_pretty(&Stored {
            record: record.clone(),
            stack_before: record.stack_before.clone(),
            pid,
            pid_start_ns: stamp.as_ref().map(|s| s.start_ns),
            pid_identity: stamp.map(|s| s.identity),
        })
        .map_err(|e| format!("cannot serialize the restack record: {e}"))?;
        // One that cannot be read again would hide every other one as well.
        if json.len() > RECORD_CAP_BYTES {
            return Err("the restack record is too large to be read again".into());
        }
        let repo_id = crate::repo_records_store::resolve_repo_id_for_write(&self.common_git_dir)?;
        let mut conn = crate::repo_records_store::open_db(&self.db_path)?;
        // Reading the records reports this one; writing a new record must not wait for it.
        if let Err(error) = crate::repo_records_store::import_legacy_restacks(
            &mut conn,
            &repo_id,
            &self.common_git_dir,
        ) {
            log::warn!(target: "restack", "earlier records are not imported: {error}");
        }
        crate::repo_records_store::put_restack(
            &conn,
            &repo_id,
            &record.id,
            &json,
            record.created_at_ms,
        )
        .map_err(|e| format!("cannot write the restack record: {e}"))?;
        self.prune_with(&conn, &repo_id);
        Ok(())
    }

    /// For what has already happened: a record that cannot be brought up to date
    /// still names the new tip, which was written before the ref moved.
    fn write_or_log(&self, record: &RestackRecord) {
        if let Err(error) = self.write(record) {
            log::warn!(target: "restack", "{}", error.message());
        }
    }

    fn remove(&self, id: &str) {
        if let Err(error) = validate_record_id(id) {
            log::warn!(target: "restack", "not removing a record: {}", error.message());
            return;
        }
        let repo_id =
            match crate::repo_records_store::resolve_repo_id_for_write(&self.common_git_dir) {
                Ok(id) => id,
                Err(error) => {
                    log::warn!(target: "restack", "cannot resolve repo id to remove {id}: {error}");
                    return;
                }
            };
        let conn = match crate::repo_records_store::open_db(&self.db_path) {
            Ok(conn) => conn,
            Err(error) => {
                log::warn!(target: "restack", "cannot open store to remove {id}: {error}");
                return;
            }
        };
        if let Err(error) = crate::repo_records_store::delete_restack(&conn, &repo_id, id) {
            log::warn!(target: "restack", "cannot remove {id}: {error}");
        }
    }

    /// Newest first. A record that cannot be read is an error, not a gap.
    fn read_all(&self) -> Result<Vec<RestackRecord>, CommandError> {
        match crate::repo_records_store::resolve_repo_id_for_read(&self.common_git_dir) {
            crate::repo_records_store::ReadRepoIdentity::Portable(repo_id) => {
                let mut conn = crate::repo_records_store::open_db(&self.db_path)?;
                let outcome = crate::repo_records_store::import_legacy_restacks(
                    &mut conn,
                    &repo_id,
                    &self.common_git_dir,
                )?;
                if let Some((path, err)) = outcome.errors.first() {
                    return Err(format!("cannot read {}: {err}", path.display()).into());
                }
                let rows = crate::repo_records_store::list_restacks(&conn, &repo_id)?;
                rows.into_iter()
                    .map(|(id, raw)| parse_stored_record(&id, raw.as_bytes()))
                    .collect()
            }
            crate::repo_records_store::ReadRepoIdentity::ReadOnlyFallback => {
                let legacy_dir = repo_records_dir(RESTACK_RECORDS, &self.common_git_dir)?;
                json_files(&legacy_dir)?
                    .iter()
                    .map(|path| read_record(path))
                    .collect()
            }
        }
    }

    fn has_record_in_store(&self, id: &str) -> bool {
        match crate::repo_records_store::resolve_repo_id_for_read(&self.common_git_dir) {
            crate::repo_records_store::ReadRepoIdentity::Portable(repo_id) => {
                if let Ok(mut conn) = crate::repo_records_store::open_db(&self.db_path) {
                    let _ = crate::repo_records_store::import_legacy_restacks(
                        &mut conn,
                        &repo_id,
                        &self.common_git_dir,
                    );
                    return crate::repo_records_store::has_restack(&conn, &repo_id, id)
                        .unwrap_or(false);
                }
                false
            }
            crate::repo_records_store::ReadRepoIdentity::ReadOnlyFallback => {
                repo_records_dir(RESTACK_RECORDS, &self.common_git_dir)
                    .is_ok_and(|dir| dir.join(format!("{id}.json")).exists())
            }
        }
    }

    /// The restacks that a crash cut short in a version that kept its records in the
    /// repository, newest first, for the person to see and put aside. Anything an agent may
    /// have written counts for nothing here: no new tip is taken over, so there is nothing
    /// to undo, and a file that is no valid record is passed over.
    fn old_unfinished(&self) -> Vec<RestackRecord> {
        let files = json_files(&self.old).unwrap_or_else(|error| {
            log::warn!(target: "restack", "{}", error.message());
            Vec::new()
        });
        if files.len() > MAX_RECORDS {
            log::warn!(
                target: "restack",
                "looking at the newest {MAX_RECORDS} of {} records in {}",
                files.len(),
                self.old.display()
            );
        }
        files
            .iter()
            .take(MAX_RECORDS)
            .filter(|path| {
                path.file_stem()
                    .and_then(|stem| stem.to_str())
                    .is_some_and(|id| !self.has_record_in_store(id))
            })
            .filter_map(|path| {
                read_record(path)
                    .map_err(|error| log::warn!(target: "restack", "{}", error.message()))
                    .ok()
            })
            .filter(|record| record.interrupted)
            .map(|mut record| {
                for step in &mut record.steps {
                    step.did_not_move();
                    step.note = Some(format!(
                        "recorded in the repository, where an agent could have changed it, so it \
                         cannot be undone here; the record says this branch was at {} before",
                        &step.old_tip[..12]
                    ));
                }
                record
            })
            .collect()
    }

    /// Drops the oldest records past [`MAX_RECORDS`], and with each the reason to keep
    /// its snapshot. The newest are the ones an undo is for. One that was never
    /// finished stays until somebody has seen it.
    fn prune_with(&self, conn: &rusqlite::Connection, repo_id: &str) {
        let Ok(rows) = crate::repo_records_store::list_restacks(conn, repo_id) else {
            return;
        };
        for (id, raw) in rows.into_iter().skip(MAX_RECORDS) {
            if parse_stored_record(&id, raw.as_bytes()).is_ok_and(|record| record.finished) {
                let _ = crate::repo_records_store::delete_restack(conn, repo_id, &id);
            }
        }
    }
}

/// The records in `dir`, newest first. A folder that is not there has none.
fn json_files(dir: &Path) -> Result<Vec<PathBuf>, CommandError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", dir.display()).into()),
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    files.sort_unstable_by(|a, b| b.cmp(a));
    Ok(files)
}

fn parse_stored_record(expected_id: &str, bytes: &[u8]) -> Result<RestackRecord, CommandError> {
    let unreadable = |why: String| format!("cannot read restack record {expected_id}: {why}");
    if bytes.len() > RECORD_CAP_BYTES {
        return Err(unreadable("record exceeds maximum allowed size".to_string()).into());
    }
    let mut stored: Stored =
        serde_json::from_slice(bytes).map_err(|e| unreadable(e.to_string()))?;
    stored.record.interrupted = !stored.record.finished && stored.owner_is_gone();
    stored.record.stack_before = stored.stack_before;
    validate_record(&stored.record).map_err(|e| unreadable(e.message().to_string()))?;
    if expected_id != stored.record.id.as_str() {
        return Err(unreadable("record id does not match stored key".to_string()).into());
    }
    Ok(stored.record)
}

fn read_record(path: &Path) -> Result<RestackRecord, CommandError> {
    let unreadable = |why: String| format!("cannot read {}: {why}", path.display());
    let bytes =
        read_bounded_nofollow(path, RECORD_CAP_BYTES).map_err(|e| unreadable(e.to_string()))?;
    let mut stored: Stored =
        serde_json::from_slice(&bytes).map_err(|e| unreadable(e.to_string()))?;
    stored.record.interrupted = !stored.record.finished && stored.owner_is_gone();
    stored.record.stack_before = stored.stack_before;
    validate_record(&stored.record).map_err(|e| unreadable(e.message().to_string()))?;
    let stem = path.file_stem().and_then(|s| s.to_str());
    if stem != Some(stored.record.id.as_str()) {
        return Err(unreadable("record id does not match filename".to_string()).into());
    }
    Ok(stored.record)
}

/// Validates raw JSON bytes of a persisted restack `Stored` wrapper against its
/// size bound, expected record ID, and ref/OID invariants.
pub(crate) fn validate_restack_record_bytes(bytes: &[u8], expected_id: &str) -> Result<(), String> {
    if bytes.len() > RECORD_CAP_BYTES {
        return Err(format!(
            "restack record {expected_id:?} exceeds maximum size ({RECORD_CAP_BYTES} bytes)"
        ));
    }
    validate_record_id(expected_id).map_err(|e| e.into_message())?;
    let mut stored: Stored = serde_json::from_slice(bytes)
        .map_err(|e| format!("invalid restack record JSON for {expected_id:?}: {e}"))?;
    stored.record.stack_before = stored.stack_before;
    validate_record(&stored.record)
        .map_err(|e| format!("invalid restack record {expected_id:?}: {}", e.message()))?;
    if stored.record.id != expected_id {
        return Err(format!(
            "restack record id {:?} does not match filename stem {expected_id:?}",
            stored.record.id
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "post_land_restack_tests.rs"]
pub(super) mod tests;
