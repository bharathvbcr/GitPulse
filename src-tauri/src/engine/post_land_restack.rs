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
//!   cannot do is left for the person. So no checkout is ever mid-rebase.
//! - It stays away from the main checkout, a worktree in use or with changes, a
//!   branch in a rebase or bisect, and one that moved. A branch with a merge or a
//!   signed commit, one already pushed, one whose restack would leave commits out,
//!   and one with an unrecorded branch inside it are only suggested.
//! - A branch that is not rewritten holds up its own descendants, not its
//!   siblings, and nothing here changes the result of the landing.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::engine::agent_bus::restack_hold;
use crate::engine::git_cli::{git_captured, git_text, resolve_git_common_dir};
use crate::engine::git_writer::{repo_mutation_lock, BranchReplay, OpAsk};
use crate::engine::land_queue::PostLandRestackMode;
use crate::engine::restack_facts;
use crate::engine::GitWriter;
use crate::harness::HostCommand;
use crate::ipc_error::CommandError;
use crate::stack::StackedBranchNode;

const RECORDS_DIR: &str = "gitpulse/restacks";
const RECORD_CAP_BYTES: u64 = 4 * 1024 * 1024;
/// Finished records kept per repository.
const MAX_RECORDS: usize = 20;

/// One branch to restack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    pub branch: String,
    /// The branch it is stacked on now: the target, or a sibling step.
    pub onto: String,
    /// The last commit that belongs to what it was stacked on.
    pub fork_point: String,
    pub old_tip: String,
    /// Why it is not rewritten automatically whatever its checkout looks like.
    pub held: Option<(RestackStatus, String)>,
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
    /// Protected or locked: never restacked, by hand neither.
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
}

impl PostLandRestackStep {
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
        }
    }
}

/// The written account of one automatic restack: made before it starts, kept so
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
    /// Not finished, and the process that ran it is gone. Set when read.
    #[serde(default)]
    pub interrupted: bool,
    pub steps: Vec<PostLandRestackStep>,
}

/// A [`RestackRecord`] as written, with the process that is working on it.
#[derive(Debug, Serialize, Deserialize)]
struct Stored {
    record: RestackRecord,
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
    pub gate: &'a dyn Fn(&HostCommand) -> Result<(), String>,
    /// `Err` with the reason while anything works in the worktree, or when that
    /// cannot be told.
    pub worktree_free: &'a dyn Fn(&str) -> Result<(), String>,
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
/// Left out: `target`, and a branch that only marks the same commit as the one
/// below it, such as `feat/x-backup`. What is stacked on such a marker is stacked
/// on the real one. A protected or locked branch is a step that says so, without
/// what is stacked on it, because that stays where it is.
pub(crate) fn plan(
    repo: &Path,
    nodes: &[StackedBranchNode],
    landed: &HashSet<String>,
    target: &str,
) -> Result<Vec<Step>, CommandError> {
    let by_name: HashMap<&str, &StackedBranchNode> =
        nodes.iter().map(|n| (n.branch_name.as_str(), n)).collect();
    let mut children: BTreeMap<&str, Vec<&StackedBranchNode>> = BTreeMap::new();
    for node in nodes {
        if let Some(parent) = node.parent_branch_name.as_deref() {
            if parent != node.branch_name {
                children.entry(parent).or_default().push(node);
            }
        }
    }
    let landed_tips: HashSet<&str> = nodes
        .iter()
        .filter(|n| landed.contains(&n.branch_name))
        .map(|n| n.tip_commit_id.as_str())
        .collect();
    let recorded = GitWriter::read_stack_metadata(repo)?;

    let mut roots: Vec<&StackedBranchNode> = nodes
        .iter()
        .filter(|n| landed_tips.contains(n.tip_commit_id.as_str()))
        .collect();
    roots.sort_by(|a, b| a.branch_name.cmp(&b.branch_name));
    let mut seen: HashSet<&str> = roots.iter().map(|n| n.branch_name.as_str()).collect();
    // A branch, and what its children are stacked on once it is dealt with.
    let mut queue: VecDeque<(&StackedBranchNode, String)> = roots
        .into_iter()
        .filter(|n| n.branch_name != target)
        .map(|n| (n, target.to_string()))
        .collect();

    let mut steps = Vec::new();
    while let Some((parent, onto)) = queue.pop_front() {
        let mut stacked = children
            .get(parent.branch_name.as_str())
            .cloned()
            .unwrap_or_default();
        stacked.sort_by(|a, b| a.branch_name.cmp(&b.branch_name));
        for child in stacked {
            let name = child.branch_name.as_str();
            if name == target || !seen.insert(name) {
                continue;
            }
            if landed.contains(name) {
                queue.push_back((child, target.to_string()));
                continue;
            }
            if child.tip_commit_id == parent.tip_commit_id {
                queue.push_back((child, onto.clone()));
                continue;
            }
            let kept = history_kept_because(repo, name)?;
            let recorded_base = recorded
                .get(name)
                .filter(|meta| by_name.contains_key(meta.parent_branch.as_str()))
                .filter(|meta| meta.parent_branch == parent.branch_name)
                .and_then(|meta| meta.base_oid.as_deref());
            let (fork_point, left_out) = fork_point(repo, parent, child, recorded_base, target)?;
            let held = if let Some(why) = kept {
                Some((RestackStatus::Kept, why))
            } else {
                queue.push_back((child, name.to_string()));
                left_out.map(|why| (RestackStatus::Suggested, why))
            };
            steps.push(Step {
                branch: name.to_string(),
                onto: onto.clone(),
                fork_point,
                old_tip: child.tip_commit_id.clone(),
                held,
            });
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
        let merges = GitWriter::merge_commits_since(repo, &step.fork_point, &step.old_tip)?;
        for (oid, inner) in heads.lines().filter_map(|line| line.split_once(' ')) {
            if oid == step.old_tip
                || !commits.contains(oid)
                || history_kept_because(repo, inner)?.is_some()
            {
                continue;
            }
            // A branch that was merged in is not stacked below it, and no restack
            // keeps the merge: that is the reason to give.
            let why = match merges.first() {
                Some(merge) => would_flatten(merge),
                None => format!(
                    "'{inner}' is a branch inside its commits, though not recorded in its stack. \
                     Restacked one by one the two would come apart; the Restack button moves both"
                ),
            };
            held.push((step.branch.clone(), why));
            held.push((
                inner.to_string(),
                format!(
                    "'{}' is built on it without being recorded in its stack. Restack '{}' to \
                     move both",
                    step.branch, step.branch
                ),
            ));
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
fn fork_point(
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
    let movable = steps
        .iter()
        .filter(|step| !matches!(step.held, Some((RestackStatus::Kept, _))));
    for step in movable {
        if let Err(error) =
            GitWriter::set_stack_parent(repo, &step.branch, &step.onto, Some(&step.fork_point))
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
        step.note = note;
        if status == RestackStatus::Restacked {
            if let Some(tip) = &step.new_tip {
                done.insert(step.branch.clone(), tip.clone());
            }
        } else if step.new_tip != branch_tip(repo, &step.branch).ok() {
            // Kept when a failure left the branch there after all, for the undo.
            step.new_tip = None;
        }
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

fn would_flatten(merge: &str) -> String {
    format!(
        "it contains the merge commit {}, which an automatic restack would flatten",
        short(merge)
    )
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
            why: would_flatten(merge),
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
    let _locked = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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

    let refused = |why: String| Stopped {
        status: RestackStatus::Refused,
        why,
    };
    let failed = |error: CommandError| Stopped {
        status: RestackStatus::Failed,
        why: error.message().to_string(),
    };
    let new_tip = if onto_oid == fork_point {
        // Already where it should be: a replay would only change its commit ids.
        old_tip.clone()
    } else if old_tip == fork_point {
        // Nothing of its own yet, so there is nothing to copy: it only moves along.
        onto_oid.to_string()
    } else {
        let replay = GitWriter::replay_branch_argv(onto_oid, &fork_point, &branch);
        (checks.gate)(&replay).map_err(refused)?;
        match GitWriter::replay_branch(repo, &replay, &branch, &old_tip).map_err(failed)? {
            BranchReplay::NewTip(tip) => tip,
            BranchReplay::Conflict => {
                return Err(Stopped {
                    status: RestackStatus::Conflict,
                    why: format!("its commits conflict with '{onto}'"),
                })
            }
        }
    };
    if new_tip != old_tip {
        let moves = GitWriter::plan_moves(repo, &[(&branch, &old_tip, &new_tip)])
            .map_err(failed)?
            .map_err(skipped)?;
        for command in moves.commands() {
            (checks.gate)(command).map_err(refused)?;
        }
        // Asking the gate takes time, so this is looked at once more.
        if let Some(path) = &worktree {
            (checks.worktree_free)(path).map_err(skipped)?;
        }
        record.steps[index].new_tip = Some(new_tip.clone());
        record.steps[index].status = RestackStatus::Rewriting;
        // Not known to be written is not written: then the branch stays.
        store.write(record).map_err(failed)?;
        moves.run(repo).map_err(failed)?;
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

/// Puts every branch of the restack `id` back, last one first. A branch that has
/// moved since, is in use, or is refused by the gate stays, and its step says why.
pub(crate) fn undo(
    repo_path: &str,
    repo: &Path,
    id: &str,
    checks: &Checks<'_>,
) -> Result<RestackRecord, CommandError> {
    let store = Store::open(repo)?;
    let mut record = store
        .read_all()?
        .into_iter()
        .find(|record| record.id == id)
        .ok_or("That restack is no longer recorded")?;
    if !record.finished && !record.interrupted {
        return Err("That restack is still running".into());
    }
    let mut all_back = true;
    for step in record.steps.iter_mut().rev() {
        let Some(new_tip) = step.new_tip.clone() else {
            continue;
        };
        match put_back(repo_path, repo, step, &new_tip, checks) {
            Ok(()) => {
                step.new_tip = None;
                step.status = RestackStatus::Suggested;
                step.note = Some("put back where it was".to_string());
            }
            Err(Stopped { why, .. }) => {
                all_back = false;
                step.note = Some(format!("not put back: {why}"));
            }
        }
    }
    record.finished = true;
    record.interrupted = false;
    record.undone = all_back;
    store.write(&record)?;
    Ok(record)
}

fn put_back(
    repo_path: &str,
    repo: &Path,
    step: &PostLandRestackStep,
    new_tip: &str,
    checks: &Checks<'_>,
) -> Result<(), Stopped> {
    let worktree = worktree_of(repo, &step.branch)?;
    let _hold = restack_hold::take(repo_path, &step.branch, worktree.as_deref())
        .map_err(|error| skipped(error.message()))?;
    let lock = repo_mutation_lock(repo);
    let _locked = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let tip = branch_tip(repo, &step.branch).map_err(unanswered)?;
    if tip != step.old_tip {
        if tip != new_tip {
            return Err(skipped("it has moved since"));
        }
        if let Some(at) =
            restack_facts::pushed_as(repo, &step.branch, &step.onto).map_err(unanswered)?
        {
            return Err(skipped(format!("it has been pushed since, to {at}")));
        }
        let not_followed = match &worktree {
            Some(path) => still_shows(path, &step.old_tip, new_tip).map_err(unanswered)?,
            None => false,
        };
        let moves = if not_followed {
            GitWriter::plan_ref_put_back(&step.branch, new_tip, &step.old_tip)
        } else {
            GitWriter::plan_moves(repo, &[(&step.branch, new_tip, &step.old_tip)])
                .map_err(unanswered)?
                .map_err(skipped)?
        };
        for command in moves.commands() {
            (checks.gate)(command).map_err(skipped)?;
        }
        if let Some(path) = &worktree {
            (checks.worktree_free)(path).map_err(skipped)?;
        }
        moves.run(repo).map_err(|error| skipped(error.message()))?;
    }
    GitWriter::set_stack_parent(repo, &step.branch, &step.onto, Some(&step.fork_point))
        .map_err(unanswered)
}

/// Whether the checkout at `path` still has `old` staged while its branch is at
/// `new`: a crash came between the two. Then all of the landed work looks like a
/// staged change of the person's, and only the ref has to go back.
fn still_shows(path: &str, old: &str, new: &str) -> Result<bool, CommandError> {
    let staged_is = |commit: &str| -> Result<bool, CommandError> {
        let run = git_captured(
            Path::new(path),
            &["diff-index", "--cached", "--quiet", commit, "--"],
        )?;
        match run.status_code {
            0 => Ok(true),
            1 => Ok(false),
            code => Err(format!("git diff-index exited {code}").into()),
        }
    };
    Ok(!staged_is(new)? && staged_is(old)?)
}

/// Marks an interrupted restack as seen, so it is not reported again. Changes no
/// branch, and it can still be undone.
pub(crate) fn acknowledge(repo: &Path, id: &str) -> Result<(), CommandError> {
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
    let mut records = Store::open(repo)?.read_all()?;
    for record in records.iter_mut().filter(|record| record.interrupted) {
        for step in &mut record.steps {
            let tip = branch_tip(repo, &step.branch).ok();
            match (step.status, tip.as_deref()) {
                (RestackStatus::Planned, _) => {
                    step.note = Some("not started".to_string());
                }
                (RestackStatus::Rewriting, tip) if tip == step.new_tip.as_deref() => {
                    step.status = RestackStatus::Restacked;
                    step.note = Some(
                        "restacked, but its worktree may still show the files from before"
                            .to_string(),
                    );
                }
                (RestackStatus::Rewriting, tip) if tip == Some(step.old_tip.as_str()) => {
                    step.status = RestackStatus::Planned;
                    step.new_tip = None;
                    step.note = Some("not done".to_string());
                }
                (RestackStatus::Rewriting, _) => {
                    step.note = Some("it has moved since".to_string());
                }
                _ => {}
            }
        }
    }
    Ok(records)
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
            interrupted: false,
            steps: steps.iter().map(PostLandRestackStep::planned).collect(),
        }
    }
}

/// The records of one repository, a file each, beside its other Waylode state.
struct Store {
    dir: PathBuf,
}

impl Store {
    fn open(repo: &Path) -> Result<Self, CommandError> {
        Ok(Self {
            dir: resolve_git_common_dir(repo)?.join(RECORDS_DIR),
        })
    }

    fn write(&self, record: &RestackRecord) -> Result<(), CommandError> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("cannot create {}: {e}", self.dir.display()))?;
        let pid = std::process::id();
        let stamp = crate::workbench::process_birth::stamp(pid);
        let bytes = serde_json::to_vec_pretty(&Stored {
            record: record.clone(),
            pid,
            pid_start_ns: stamp.as_ref().map(|s| s.start_ns),
            pid_identity: stamp.map(|s| s.identity),
        })
        .map_err(|e| format!("cannot serialize the restack record: {e}"))?;
        let path = self.dir.join(format!("{}.json", record.id));
        crate::engine::agent_bus::write_durable_atomic_0600(&path, &bytes)
            .map_err(|e| format!("cannot write the restack record: {e}"))?;
        self.prune();
        Ok(())
    }

    /// For what has already happened: a record that cannot be brought up to date
    /// still names the new tip, which was written before the ref moved.
    fn write_or_log(&self, record: &RestackRecord) {
        if let Err(error) = self.write(record) {
            log::warn!(target: "restack", "{}", error.message());
        }
    }

    /// Newest first. A record that cannot be read is an error, not a gap.
    fn read_all(&self) -> Result<Vec<RestackRecord>, CommandError> {
        let mut records = Vec::new();
        for path in self.files()? {
            let unreadable = |why: String| format!("cannot read {}: {why}", path.display());
            let size = std::fs::metadata(&path)
                .map_err(|e| unreadable(e.to_string()))?
                .len();
            if size > RECORD_CAP_BYTES {
                return Err(unreadable(format!("it is {size} bytes long")).into());
            }
            let bytes = std::fs::read(&path).map_err(|e| unreadable(e.to_string()))?;
            let mut stored: Stored =
                serde_json::from_slice(&bytes).map_err(|e| unreadable(e.to_string()))?;
            stored.record.interrupted = !stored.record.finished && stored.owner_is_gone();
            records.push(stored.record);
        }
        Ok(records)
    }

    fn files(&self) -> Result<Vec<PathBuf>, CommandError> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("cannot read {}: {e}", self.dir.display()).into()),
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        files.sort_unstable_by(|a, b| b.cmp(a));
        Ok(files)
    }

    /// Drops the oldest records past [`MAX_RECORDS`]. The newest are the ones an
    /// undo is for; the snapshot ref expires on its own.
    fn prune(&self) {
        for old in self
            .files()
            .unwrap_or_default()
            .into_iter()
            .skip(MAX_RECORDS)
        {
            let _ = std::fs::remove_file(old);
        }
    }
}

#[cfg(test)]
#[path = "post_land_restack_tests.rs"]
pub(super) mod tests;
