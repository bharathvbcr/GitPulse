// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Restacking a branch by hand, together with the branches below it.
//!
//! [`plan`] only reads. It says which branches would move, which stay and why,
//! so it can be shown to somebody who decides. [`apply`] does exactly that plan:
//! it asks the gate it is given about every command first, and moves all the
//! branches in one ref transaction or none.
//!
//! `git replay --contained` would find the lower branches itself, but it also
//! rewrites every backup and `archive/` branch that points into the range. So
//! each branch is replayed by name, from the bottom up, on the new tip of the
//! one below it, which gives the same commits.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::post_land_restack::{
    branch_tip, history_kept_because, is_ancestor, require_clean, short, worktree_of, Checks,
};
use crate::engine::agent_bus::{restack_hold, same_worktree_path};
use crate::engine::git_cli::{git_captured_with_env, git_text};
use crate::engine::git_writer::{repo_mutation_lock, BranchReplay, OpAsk};
use crate::engine::GitWriter;
use crate::harness::HostCommand;
use crate::ipc_error::CommandError;

/// A rebase runs the repository's hooks.
const REBASE_TIMEOUT: Duration = Duration::from_secs(600);

/// `git rebase` with this only ever does less than the line the gate was shown:
/// `rebase.updateRefs=true` would also move every other branch in the range,
/// `archive/` ones included, without a word of it in the command.
const NO_UPDATE_REFS: [(&str, &str); 3] = [
    ("GIT_CONFIG_COUNT", "1"),
    ("GIT_CONFIG_KEY_0", "rebase.updateRefs"),
    ("GIT_CONFIG_VALUE_0", "false"),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedMove {
    pub branch: String,
    pub old_tip: String,
}

/// A branch in the range that stays where it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftOutBranch {
    pub branch: String,
    pub why: String,
}

/// What restacking `branch` onto `onto` would do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackRestackPlan {
    pub branch: String,
    pub onto: String,
    pub onto_tip: String,
    /// The last commit that stays: the range starts after it.
    pub base: String,
    /// From the bottom up. Empty when `branch` already sits on `onto`.
    pub moves: Vec<PlannedMove>,
    pub left_out: Vec<LeftOutBranch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovedBranch {
    pub branch: String,
    pub old_tip: String,
    pub new_tip: String,
}

/// What restacking did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackRestack {
    pub branch: String,
    pub onto: String,
    pub moved: Vec<MovedBranch>,
    pub left_out: Vec<LeftOutBranch>,
}

/// Works out the restack of `branch` onto `onto`, whose own commits start after
/// `upstream`. An error is a refusal, with the reason.
pub(crate) fn plan(
    repo: &Path,
    branch: &str,
    onto: &str,
    upstream: &str,
) -> Result<StackRestackPlan, CommandError> {
    if let Some(parked) = crate::engine::repo_op::detect(repo)? {
        return Err(format!(
            "A {} is already in progress in this repository; finish or abort it before restacking",
            parked.kind.label()
        )
        .into());
    }
    if let Some(why) = history_kept_because(repo, branch)? {
        return Err(format!("'{branch}' was not restacked: {why}").into());
    }
    let top = branch_tip(repo, branch)?;
    let onto_tip = onto_tip(repo, onto)?;
    let base = if upstream == onto {
        onto_tip.clone()
    } else {
        upstream.to_string()
    };
    let mut plan = StackRestackPlan {
        branch: branch.to_string(),
        onto: onto.to_string(),
        onto_tip,
        base,
        moves: Vec::new(),
        left_out: Vec::new(),
    };
    if is_ancestor(repo, &plan.onto_tip, &top)? {
        return Ok(plan);
    }

    let range = format!("{}..{top}", plan.base);
    let listed = git_text(
        repo,
        &["rev-list", "--topo-order", "--reverse", &range, "--"],
    )?;
    // How far up the range each commit is.
    let height: HashMap<&str, usize> = listed.lines().zip(0..).collect();
    let refs = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname:lstrip=2)",
            "refs/heads",
        ],
    )?;
    let mut at: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
    for (oid, name) in refs.lines().filter_map(|line| line.split_once(' ')) {
        if let Some(&height) = height.get(oid) {
            if name != branch {
                at.entry(height).or_default().push(name);
            }
        }
    }
    let recorded = GitWriter::read_stack_metadata(repo)?;
    for (height_here, names) in at {
        let mut movable = Vec::new();
        for name in names {
            match history_kept_because(repo, name)? {
                Some(why) => plan.leave_out(name, why),
                None => movable.push(name),
            }
        }
        // Several on one commit: one is the branch, the others mark it. The one
        // recorded in the stack, else the shortest name: `feat/x` before
        // `feat/x-backup`.
        movable.sort_by_key(|name| (!recorded.contains_key(*name), name.len(), *name));
        let mut movable = movable.into_iter();
        let marked = if height.get(top.as_str()) == Some(&height_here) {
            branch
        } else {
            let Some(real) = movable.next() else { continue };
            plan.moves.push(PlannedMove {
                branch: real.to_string(),
                old_tip: branch_tip(repo, real)?,
            });
            real
        };
        for name in movable {
            plan.leave_out(name, format!("it only marks the same commit as '{marked}'"));
        }
    }
    plan.moves.push(PlannedMove {
        branch: branch.to_string(),
        old_tip: top.clone(),
    });

    let merges = GitWriter::merge_commits_since(repo, &plan.base, &top)?;
    let lowest = merges
        .iter()
        .min_by_key(|merge| height.get(merge.as_str()).copied());
    if let Some(merge) = lowest {
        let holder = plan
            .moves
            .iter()
            .find(|step| height.get(step.old_tip.as_str()) >= height.get(merge.as_str()))
            .map_or(branch, |step| step.branch.as_str());
        return Err(format!(
            "'{branch}' was not restacked: '{holder}' contains the merge commit {}. A restack \
             copies commits one by one, so it would drop the merge and anything resolved or added \
             in it. Run `git rebase --rebase-merges --onto {onto} {} {branch}` yourself to keep \
             the merge, or merge '{onto}' into '{holder}' instead.",
            short(merge),
            short(&plan.base),
        )
        .into());
    }
    Ok(plan)
}

impl StackRestackPlan {
    fn leave_out(&mut self, branch: &str, why: String) {
        self.left_out.push(LeftOutBranch {
            branch: branch.to_string(),
            why,
        });
    }

    fn done(&self, moved: Vec<MovedBranch>) -> StackRestack {
        StackRestack {
            branch: self.branch.clone(),
            onto: self.onto.clone(),
            moved,
            left_out: self.left_out.clone(),
        }
    }

    fn refused(&self, why: impl std::fmt::Display) -> CommandError {
        format!(
            "'{}' was not restacked, and nothing was changed: {why}",
            self.branch
        )
        .into()
    }

    /// Refuses when a branch is no longer where the plan found it. Under the
    /// repository lock, so that it still holds when the branches move.
    fn require_current(&self, repo: &Path) -> Result<(), CommandError> {
        for step in &self.moves {
            if branch_tip(repo, &step.branch)? != step.old_tip {
                return Err(self.refused(format!("'{}' moved meanwhile. Try again", step.branch)));
            }
        }
        if onto_tip(repo, &self.onto)? != self.onto_tip {
            return Err(self.refused(format!("'{}' moved meanwhile. Try again", self.onto)));
        }
        Ok(())
    }
}

/// Does `plan`. A lower branch that cannot move stops all of it: left behind, it
/// would no longer be part of the branches above it.
pub(crate) fn apply(
    repo_path: &str,
    repo: &Path,
    plan: &StackRestackPlan,
    checks: &Checks<'_>,
) -> Result<StackRestack, CommandError> {
    let Some(top) = plan.moves.last() else {
        record_bases(repo, plan, &[])?;
        return Ok(plan.done(Vec::new()));
    };
    // Every replayed commit names the configured committer.
    GitWriter::refuse_fixture_identity(repo, false)?;
    let has_commits = plan.moves.len() > 1 || top.old_tip != plan.base;
    if has_commits {
        if let Err(missing) = GitWriter::require_replay(repo) {
            return rebase_in_place(repo_path, repo, plan, checks, missing.message());
        }
    }
    // Every branch's old tip, before the first one moves. Takes the lock itself.
    snapshot(repo_path, plan)?;

    let mut holds = Vec::with_capacity(plan.moves.len());
    let mut linked = Vec::new();
    for step in &plan.moves {
        let about = |why: String| plan.refused(format!("'{}': {why}", step.branch));
        // The checkout the person is working in is theirs to restack. What it
        // holds is protected when the move is planned. Any other checkout gets
        // the rules of an automatic restack.
        let worktree = if is_checked_out_here(repo, &step.branch)? {
            None
        } else {
            worktree_of(repo, &step.branch).map_err(|stopped| about(stopped.why))?
        };
        holds.push(
            restack_hold::take(repo_path, &step.branch, worktree.as_deref())
                .map_err(|error| about(error.message().to_string()))?,
        );
        if let Some(path) = worktree {
            require_clean(&path).map_err(|stopped| about(stopped.why))?;
            (checks.worktree_free)(&path).map_err(about)?;
            linked.push((step.branch.as_str(), path));
        }
    }

    let lock = repo_mutation_lock(repo);
    let _locked = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    plan.require_current(repo)?;
    let mut moved: Vec<MovedBranch> = Vec::with_capacity(plan.moves.len());
    let (mut below, mut below_new) = (plan.base.clone(), plan.onto_tip.clone());
    for step in &plan.moves {
        let new_tip = if step.old_tip == below {
            below_new
        } else {
            let replay = GitWriter::replay_branch_argv(&below_new, &below, &step.branch);
            (checks.gate)(&replay)?;
            match GitWriter::replay_branch(repo, &replay, &step.branch, &step.old_tip)? {
                BranchReplay::NewTip(tip) => tip,
                BranchReplay::Conflict => {
                    return Err(plan.refused(format!(
                        "the commits of '{}' conflict with '{}'",
                        step.branch, plan.onto
                    )))
                }
            }
        };
        below = step.old_tip.clone();
        below_new = new_tip.clone();
        moved.push(MovedBranch {
            branch: step.branch.clone(),
            old_tip: step.old_tip.clone(),
            new_tip,
        });
    }
    let targets: Vec<(&str, &str, &str)> = moved
        .iter()
        .map(|m| (m.branch.as_str(), m.old_tip.as_str(), m.new_tip.as_str()))
        .collect();
    let moves = GitWriter::plan_moves(repo, &targets)?.map_err(|why| plan.refused(why))?;
    for command in moves.commands() {
        (checks.gate)(command)?;
    }
    // Asking the gate takes time, so these are looked at once more.
    for (branch, path) in &linked {
        (checks.worktree_free)(path).map_err(|why| plan.refused(format!("'{branch}': {why}")))?;
    }
    moves.run(repo)?;
    record_bases(repo, plan, &moved)?;
    Ok(plan.done(moved))
}

/// For a Git without `git replay --ref-action`: a rebase of one branch, where it
/// is checked out. It never checks out another branch in the person's checkout,
/// so there is none to go back to.
fn rebase_in_place(
    repo_path: &str,
    repo: &Path,
    plan: &StackRestackPlan,
    checks: &Checks<'_>,
    no_replay: &str,
) -> Result<StackRestack, CommandError> {
    let [step] = plan.moves.as_slice() else {
        let below: Vec<&str> = plan.moves[..plan.moves.len() - 1]
            .iter()
            .map(|step| step.branch.as_str())
            .collect();
        return Err(plan.refused(format!(
            "{no_replay}. A plain rebase would leave {} behind",
            below.join(", ")
        )));
    };
    let branch = step.branch.as_str();
    if !is_checked_out_here(repo, branch)? {
        let entries = crate::engine::worktree::read_worktree_entries(repo)?;
        let holder = entries.iter().find(|e| e.branch.as_deref() == Some(branch));
        return Err(plan.refused(match holder {
            Some(entry) => format!("{no_replay}, and it is checked out in {}", entry.path),
            None => format!(
                "{no_replay}, and a plain rebase would switch this checkout to it. Check it out \
                 first, or update Git"
            ),
        }));
    }
    let require_no_changes = || -> Result<(), CommandError> {
        let status = git_text(repo, &["status", "--porcelain"])?;
        if status.trim().is_empty() {
            return Ok(());
        }
        Err(plan.refused("this checkout has uncommitted changes. Commit or stash them first"))
    };
    require_no_changes()?;
    snapshot(repo_path, plan)?;
    let _hold = restack_hold::take(repo_path, branch, None)
        .map_err(|error| plan.refused(error.message()))?;
    let lock = repo_mutation_lock(repo);
    let _locked = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    plan.require_current(repo)?;

    let rebase = HostCommand::git(["rebase", "--onto"])
        .reference(&plan.onto)
        .oid(&plan.base)
        .reference(branch);
    let abort = HostCommand::git(["rebase", "--abort"]);
    (checks.gate)(&rebase)?;
    (checks.gate)(&abort)?;
    require_no_changes()?;
    let run = git_captured_with_env(repo, &rebase.args(), REBASE_TIMEOUT, &NO_UPDATE_REFS);
    let failure = match run {
        Ok(run) if run.success && run.incomplete.is_none() => None,
        Ok(run) => Some(String::from_utf8_lossy(&run.stderr).trim().to_string()),
        Err(error) => Some(error.message().to_string()),
    };
    if let Some(failure) = failure {
        if crate::engine::repo_op::detect(repo)?.is_some() {
            git_text(repo, &abort.args()).map_err(|error| {
                format!(
                    "Rebasing '{branch}' failed and could not be undone ({}). The repository is \
                     still in the middle of the rebase. What failed first: {failure}",
                    error.message()
                )
            })?;
        }
        if branch_tip(repo, branch)? != step.old_tip {
            return Err(format!(
                "Rebasing '{branch}' failed, and it is no longer where it was, {}. What failed: \
                 {failure}",
                short(&step.old_tip)
            )
            .into());
        }
        return Err(plan.refused(failure));
    }
    let moved = vec![MovedBranch {
        branch: branch.to_string(),
        old_tip: step.old_tip.clone(),
        new_tip: branch_tip(repo, branch)?,
    }];
    record_bases(repo, plan, &moved)?;
    Ok(plan.done(moved))
}

fn snapshot(repo_path: &str, plan: &StackRestackPlan) -> Result<(), CommandError> {
    GitWriter::record_op_snapshot(
        repo_path,
        &format!("waylode restack {} onto {}", plan.branch, plan.onto),
        None,
        None,
        &OpAsk::default(),
    )
    .map(|_| ())
    .map_err(|error| {
        plan.refused(format!(
            "the way back could not be prepared: {}",
            error.message()
        ))
    })
}

/// Records where each moved branch now starts, for those the stack knows.
fn record_bases(
    repo: &Path,
    plan: &StackRestackPlan,
    moved: &[MovedBranch],
) -> Result<(), CommandError> {
    let recorded = GitWriter::read_stack_metadata(repo)?;
    let new_tip = |branch: &str| {
        let found = moved.iter().find(|m| m.branch == branch);
        found.map(|m| m.new_tip.as_str())
    };
    let branches = moved.iter().map(|m| m.branch.as_str());
    let unmoved_top = moved.is_empty().then_some(plan.branch.as_str());
    for branch in branches.chain(unmoved_top) {
        let Some(meta) = recorded.get(branch) else {
            continue;
        };
        let (parent, base) = match new_tip(&meta.parent_branch) {
            Some(tip) => (meta.parent_branch.as_str(), tip),
            None if meta.parent_branch == plan.onto
                || (branch == plan.branch && !moved.is_empty()) =>
            {
                (plan.onto.as_str(), plan.onto_tip.as_str())
            }
            None => continue,
        };
        GitWriter::set_stack_parent(repo, branch, parent, Some(base))?;
    }
    Ok(())
}

fn is_checked_out_here(repo: &Path, branch: &str) -> Result<bool, CommandError> {
    let here = repo.to_string_lossy();
    Ok(crate::engine::worktree::read_worktree_entries(repo)?
        .iter()
        .any(|entry| {
            entry.branch.as_deref() == Some(branch) && same_worktree_path(&entry.path, &here)
        }))
}

/// The commit `onto` names: a local branch first, else what git makes of it.
fn onto_tip(repo: &Path, onto: &str) -> Result<String, CommandError> {
    branch_tip(repo, onto).or_else(|_| {
        git_text(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{onto}^{{commit}}"),
            ],
        )
        .map(|out| out.trim().to_string())
    })
}

#[cfg(test)]
#[path = "stack_restack_tests.rs"]
mod tests;
