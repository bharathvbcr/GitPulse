// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Restacking a branch by hand, together with the branches below it.
//!
//! [`plan`] only reads. It says which branches would move, which stay and why,
//! so it can be shown to somebody who decides. [`apply`] does exactly that plan:
//! it asks the gate it is given about every command first, and moves all the
//! branches in one ref transaction or none. There is no other way than `git
//! replay`: a `git rebase` in its place overwrote ignored files and could leave
//! the lower branches behind. A conflict stops it, unless the person has turned on
//! that rules settle one ([`crate::engine::conflict_service`]).
//!
//! `git replay --contained` would find the lower branches itself, but it also
//! rewrites every backup and `archive/` branch that points into the range. So
//! each branch is replayed by name, from the bottom up, on the new tip of the
//! one below it, which gives the same commits.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::post_land_restack::{
    branch_tip, history_kept_because, is_ancestor, joined, require_clean, short, worktree_of,
    ByHand, Checks, PostLandRestackStep, RestackStatus,
};
use crate::engine::agent_bus::{restack_hold, same_worktree_path};
use crate::engine::conflict_service::{auto_resolved_note, AutoResolvedFile};
use crate::engine::git_cli::git_text;
use crate::engine::git_writer::{repo_mutation_lock, BranchReplay, OpAsk};
use crate::engine::restack_facts::{self, BY_HAND};
use crate::engine::GitWriter;
use crate::harness::policy::shell_quote;
use crate::ipc_error::CommandError;
use crate::stack::{StackBranchMeta, StackHierarchyPayload, StackedBranchNode};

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
    /// What is lost or stays behind, a sentence each, for whoever decides.
    pub warnings: Vec<String>,
}

/// What somebody agreed to: a [`StackRestackPlan`] as it was shown. For a step
/// after the first, `onto_tip` is where the steps before it have put `onto`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgreedRestack {
    pub base: String,
    pub onto_tip: String,
    pub moves: Vec<PlannedMove>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovedBranch {
    pub branch: String,
    pub old_tip: String,
    pub new_tip: String,
    /// Every file on `new_tip` that a rule settled. The note names only the first ones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settled: Vec<AutoResolvedFile>,
}

/// What restacking did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackRestack {
    pub branch: String,
    pub onto: String,
    pub moved: Vec<MovedBranch>,
    pub left_out: Vec<LeftOutBranch>,
    /// The record that can undo it, when branches moved.
    pub record_id: Option<String>,
    /// The snapshot that keeps the old commits, when branches moved.
    pub backup: Option<String>,
    /// What to look at although the branches moved: conflicts settled by rule, or
    /// what did not work out.
    pub note: Option<String>,
}

/// Works out the restack of `branch` onto `onto` and of everything stacked above
/// it, one plan after the other, each on what the ones before it leave.
///
/// Every fork point is found here, before anything moves: once a branch has moved,
/// nothing says any more where the ones above it were cut. A branch above that
/// must stay is named, with what sits on it, and stops nothing. One that could
/// move, but not now, refuses all of it.
pub(crate) fn plan_with_above(
    repo: &Path,
    stack: &StackHierarchyPayload,
    branch: &str,
    onto: &str,
    fork_point: Option<&str>,
) -> Result<Vec<StackRestackPlan>, CommandError> {
    let upstream = GitWriter::prepare_restack(repo, branch, onto, fork_point)?;
    let mut plans = vec![plan(repo, branch, onto, &upstream)?];
    let mut staying: Vec<LeftOutBranch> = Vec::new();
    let recorded = GitWriter::read_stack_metadata(repo)?;
    let start = stack.nodes.iter().find(|node| node.branch_name == branch);
    let mut seen: HashSet<&str> = HashSet::from([branch]);
    // A branch, and whether it moves.
    let mut queue: VecDeque<(&StackedBranchNode, bool)> =
        start.map(|n| (n, true)).into_iter().collect();
    while let Some((below, moves)) = queue.pop_front() {
        for node in &stack.nodes {
            if node.tip_commit_id == below.tip_commit_id
                && node.branch_name != onto
                && seen.insert(&node.branch_name)
            {
                staying.push(LeftOutBranch {
                    branch: node.branch_name.clone(),
                    why: marks_the_same(&below.branch_name),
                });
            }
        }
        for commit in stacked_on(&stack.nodes, below, onto, &recorded) {
            let mut here = commit.here;
            here.retain(|node| seen.insert(&node.branch_name));
            let Some(&first) = here.first() else { continue };
            if !moves {
                let why = format!("it sits on '{}', which stays", below.branch_name);
                staying.extend(here.iter().map(|node| LeftOutBranch {
                    branch: node.branch_name.clone(),
                    why: why.clone(),
                }));
                queue.push_back((first, false));
                continue;
            }
            let is_here = |name: &str| here.iter().copied().find(|node| node.branch_name == name);
            let (moving, stay) = offered(repo, &commit.names, commit.known, None)?;
            staying.extend(
                stay.into_iter()
                    .filter(|left| is_here(&left.branch).is_some()),
            );
            let Some(real) = moving.and_then(is_here) else {
                queue.push_back((first, false));
                continue;
            };
            let (cut, _) =
                super::post_land_restack::fork_point(repo, below, real, commit.base, onto)?;
            let below_moves = plans
                .iter()
                .flat_map(|plan| &plan.moves)
                .any(|step| step.branch == below.branch_name);
            plans.push(plan_onto(
                repo,
                &real.branch_name,
                &below.branch_name,
                &cut,
                below_moves,
            )?);
            queue.push_back((real, true));
        }
    }

    // One that moves along inside another plan needs none of its own.
    let covered: HashSet<String> = plans
        .iter()
        .flat_map(|plan| {
            let own = &plan.branch;
            plan.moves.iter().filter(move |step| step.branch != *own)
        })
        .map(|step| step.branch.clone())
        .collect();
    plans.retain(|plan| !covered.contains(&plan.branch));
    let mut moving = HashSet::new();
    for plan in &plans {
        for step in &plan.moves {
            if !moving.insert(step.branch.clone()) {
                return Err(plan.refused(format!(
                    "'{}' is inside the commits of more than one branch of this stack. Restack \
                     them one by one, starting with '{}'",
                    step.branch, step.branch
                )));
            }
        }
    }
    let told: HashSet<String> = plans
        .iter()
        .flat_map(|plan| plan.left_out.iter().map(|left| left.branch.clone()))
        .chain(moving)
        .collect();
    staying.retain(|left| !told.contains(&left.branch));
    plans[0].left_out.extend(staying);
    if stack.unresolved_branches > 0 || stack.walk_incomplete {
        plans[0].warnings.push(
            "What some branches are stacked on could not be found out. One that sits on these \
             would stay behind."
                .to_string(),
        );
    }
    Ok(plans)
}

/// Puts the branches on one commit in order: the branch first, then those that only
/// mark its commit, as a backup does. Answers whether the stack's record tells which
/// one is the branch. Without that, the shortest name comes first, `feat/x` before
/// `feat/x-backup`: that is for a person to look at, and nothing may move on it.
///
/// `below` are the branches this commit sits on. A record only counts while it names
/// one of them, or one on this commit: after a rename in a terminal, or when a branch
/// from elsewhere was moved here, it says nothing about this commit.
pub(super) fn branch_first(
    names: &mut [&str],
    below: &[&str],
    recorded: &HashMap<String, StackBranchMeta>,
) -> bool {
    let all: HashSet<&str> = names.iter().copied().collect();
    let parent = |name: &str| {
        let meta = recorded.get(name).filter(|meta| !meta.one_of_several);
        meta.map(|meta| meta.parent_branch.as_str())
            .filter(|parent| all.contains(parent) || below.contains(parent))
    };
    let sits_on_another = |name: &str| parent(name).is_some_and(|parent| all.contains(parent));
    names.sort_by(|a, b| {
        let order = |name: &str| (sits_on_another(name), parent(name).is_none(), name.len());
        order(a).cmp(&order(b)).then_with(|| a.cmp(b))
    });
    let lowest: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| !sits_on_another(name))
        .collect();
    let on_record = lowest.iter().filter(|name| parent(name).is_some()).count();
    // The only one there. Not if it was one of several when it was saved: that the
    // others are gone does not make it the branch.
    let alone = lowest.len() == 1
        && !recorded
            .get(lowest[0])
            .is_some_and(|meta| meta.one_of_several);
    alone || on_record == 1
}

/// The branches on one commit, which sit on another branch.
pub(super) struct StackedCommit<'a> {
    /// All branches on that commit, in the order of [`branch_first`].
    pub names: Vec<&'a str>,
    /// Whether the first one is known to be the branch.
    pub known: bool,
    /// Those that sit here, in the same order. Another one can be recorded elsewhere.
    pub here: Vec<&'a StackedBranchNode>,
    /// Where the commit was cut, if that is recorded.
    pub base: Option<&'a str>,
}

/// What sits on the commit of `below`, without `except`. A branch that the stack has
/// put on another one on the same commit sits where that one does.
pub(super) fn stacked_on<'a>(
    nodes: &'a [StackedBranchNode],
    below: &StackedBranchNode,
    except: &str,
    recorded: &'a HashMap<String, StackBranchMeta>,
) -> Vec<StackedCommit<'a>> {
    let mut commits: BTreeMap<&'a str, Vec<&'a StackedBranchNode>> = BTreeMap::new();
    for node in nodes.iter().filter(|node| node.branch_name != except) {
        commits.entry(&node.tip_commit_id).or_default().push(node);
    }
    let names_of = |on_it: Vec<&'a StackedBranchNode>| -> Vec<&'a str> {
        on_it.iter().map(|node| node.branch_name.as_str()).collect()
    };
    let bottom = names_of(
        commits
            .remove(below.tip_commit_id.as_str())
            .unwrap_or_default(),
    );
    let sits_on = |node: &StackedBranchNode, names: &[&str]| {
        let parent = node.parent_branch_name.as_deref();
        parent.is_some_and(|parent| names.contains(&parent))
    };
    let mut stacked = Vec::new();
    for on_it in commits.into_values() {
        if !on_it.iter().any(|node| sits_on(node, &bottom)) {
            continue;
        }
        let mut names = names_of(on_it.clone());
        let known = branch_first(&mut names, &bottom, recorded);
        let here = names
            .iter()
            .filter_map(|name| on_it.iter().copied().find(|node| node.branch_name == *name))
            .filter(|node| sits_on(node, &bottom) || sits_on(node, &names))
            .collect();
        let base = names
            .iter()
            .filter_map(|name| recorded.get(*name))
            .filter(|meta| bottom.contains(&meta.parent_branch.as_str()))
            .find_map(|meta| meta.base_oid.as_deref());
        stacked.push(StackedCommit {
            names,
            known,
            here,
            base,
        });
    }
    stacked.sort_by(|a, b| a.names.cmp(&b.names));
    stacked
}

/// Which of the branches on one commit a person is offered to move, and why each of
/// the others stays. `names` and `known` are from [`branch_first`]; `moving` is the
/// one that moves anyway.
fn offered<'a>(
    repo: &Path,
    names: &[&'a str],
    known: bool,
    mut moving: Option<&'a str>,
) -> Result<(Option<&'a str>, Vec<LeftOutBranch>), CommandError> {
    let mut stay = Vec::new();
    for (place, name) in names.iter().copied().enumerate() {
        let why = if let Some(why) = history_kept_because(repo, name)? {
            why
        } else if let Some(real) = moving {
            marks_the_same(real)
        } else if known && place > 0 {
            marks_the_same(names[0])
        } else {
            moving = Some(name);
            continue;
        };
        stay.push(LeftOutBranch {
            branch: name.to_string(),
            why,
        });
    }
    stay.sort_by(|a, b| a.branch.cmp(&b.branch));
    Ok((moving, stay))
}

pub(super) fn marks_the_same(real: &str) -> String {
    format!("it only marks the same commit as '{real}'")
}

/// Works out the restack of `branch` onto `onto`, whose own commits start after
/// `upstream`. An error is a refusal, with the reason.
pub(crate) fn plan(
    repo: &Path,
    branch: &str,
    onto: &str,
    upstream: &str,
) -> Result<StackRestackPlan, CommandError> {
    plan_onto(repo, branch, onto, upstream, false)
}

/// [`plan`]. With `onto_moves`, `onto` is going to be rewritten first, so
/// `branch` has to follow though it still sits on it.
fn plan_onto(
    repo: &Path,
    branch: &str,
    onto: &str,
    upstream: &str,
    onto_moves: bool,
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
    // In full, whatever it was given as: it is compared, shown and handed over.
    let base = if upstream == onto {
        onto_tip.clone()
    } else {
        let commit = format!("{upstream}^{{commit}}");
        git_text(repo, &["rev-parse", "--verify", "--quiet", &commit])
            .map_err(|_| format!("'{upstream}' does not name one commit of this repository"))?
            .trim()
            .to_string()
    };
    let mut plan = StackRestackPlan {
        branch: branch.to_string(),
        onto: onto.to_string(),
        onto_tip,
        base,
        moves: Vec::new(),
        left_out: Vec::new(),
        warnings: Vec::new(),
    };
    if !onto_moves && is_ancestor(repo, &plan.onto_tip, &top)? {
        return Ok(plan);
    }
    // Nothing comes after such a start. That is a branch without commits of its own only
    // if they are in the target; otherwise they would be left out, and nobody told.
    let lost = top == plan.base
        && !is_ancestor(repo, &plan.base, &plan.onto_tip)?
        && !restack_facts::is_contained(repo, &plan.base, &plan.onto_tip)?;
    if lost {
        return Err(plan.refused(format!(
            "it is to start after {}, which is its own newest commit, and '{onto}' does not have \
             all changes up to there. They would be left out",
            short(&top)
        )));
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
    // What the lowest commit can be recorded on, and then every branch further down,
    // because one in between need not be recorded. [`stacked_on`], and with it the
    // automatic restack, only counts what is directly below: nobody is asked there.
    let mut below = vec![onto];
    below.extend(
        refs.lines()
            .filter_map(|line| line.split_once(' '))
            .filter(|(oid, _)| *oid == plan.base)
            .map(|(_, name)| name),
    );
    let mut further_down = Vec::new();
    for (height_here, mut names) in at {
        let known = branch_first(&mut names, &below, &recorded);
        further_down.extend_from_slice(&names);
        below.clone_from(&further_down);
        let given = (height.get(top.as_str()) == Some(&height_here)).then_some(branch);
        let (moving, stay) = offered(repo, &names, known, given)?;
        plan.left_out.extend(stay);
        if let (Some(real), None) = (moving, given) {
            plan.moves.push(PlannedMove {
                branch: real.to_string(),
                old_tip: branch_tip(repo, real)?,
            });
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
             in it.{BY_HAND}`git rebase --no-update-refs --rebase-merges --onto {} {} \
             {}` keeps the merge and moves '{branch}' alone. Or merge '{onto}' into \
             '{holder}' instead.",
            short(merge),
            shell_quote(onto),
            short(&plan.base),
            shell_quote(branch),
        )
        .into());
    }
    plan.require_movable(repo)?;
    plan.warnings = plan.warnings(repo, &top)?;
    Ok(plan)
}

impl StackRestackPlan {
    /// Whether the branch has no commits of its own: it would only become the same as
    /// what it goes onto. Whoever asks about the plan says so, because it may be a
    /// backup.
    pub(crate) fn only_moves_along(&self) -> bool {
        matches!(self.moves.as_slice(), [only] if only.old_tip == self.base)
    }

    fn done(&self, moved: Vec<MovedBranch>) -> StackRestack {
        StackRestack {
            branch: self.branch.clone(),
            onto: self.onto.clone(),
            moved,
            left_out: self.left_out.clone(),
            record_id: None,
            backup: None,
            note: None,
        }
    }

    /// The same by hand, one branch after the other. Not with `--update-refs`, which
    /// moves every branch that points into the commits, the ones that must stay too.
    fn commands_by_hand(&self) -> String {
        let (mut onto, mut below) = (self.onto.as_str(), &self.base);
        let mut commands = Vec::with_capacity(self.moves.len());
        for step in &self.moves {
            commands.push(format!(
                "`git rebase --no-update-refs --onto {} {} {}`",
                shell_quote(onto),
                short(below),
                shell_quote(&step.branch)
            ));
            (onto, below) = (step.branch.as_str(), &step.old_tip);
        }
        commands.join(", then ")
    }

    fn refused(&self, why: impl std::fmt::Display) -> CommandError {
        format!(
            "'{}' was not restacked, and nothing was changed: {why}",
            self.branch
        )
        .into()
    }

    /// Refuses when Git is too old, or one of the branches is in the middle of a
    /// rebase or already pushed. One that stays would be left out of the others.
    fn require_movable(&self, repo: &Path) -> Result<(), CommandError> {
        let copies = self.moves.iter().any(|step| step.old_tip != self.base);
        if copies {
            GitWriter::require_replay(repo).map_err(|why| self.refused(why.message()))?;
        }
        let busy = restack_facts::branches_in_an_operation(repo)?;
        for step in &self.moves {
            if let Some(why) = busy.get(&step.branch) {
                return Err(self.refused(format!("'{}': {why}", step.branch)));
            }
        }
        let mut pushed = Vec::new();
        let mut below = &self.base;
        for step in &self.moves {
            let pushed_to = restack_facts::pushed_as(repo, &step.branch, &self.onto, below)
                .map_err(|why| self.refused(why.message()))?;
            if let Some(at) = pushed_to {
                pushed.push(format!("'{}' is already pushed, to {at}", step.branch));
            }
            below = &step.old_tip;
        }
        let top = self.moves.last().map_or(&self.base, |step| &step.old_tip);
        if pushed.is_empty() && restack_facts::on_a_remote(repo, &self.base, top)? {
            pushed.push("some of the commits are already on a remote".to_string());
        }
        if pushed.is_empty() {
            return Ok(());
        }
        Err(self.refused(format!(
            "{}. The pull request, and everyone who has fetched it, would keep the old commits \
             until somebody overwrites them with a forced push, and Waylode never does \
             that.{BY_HAND}{}, and then `git push --force-with-lease` for each pushed branch",
            pushed.join(", "),
            self.commands_by_hand(),
        )))
    }

    /// What whoever decides has to know besides which branches move.
    fn warnings(&self, repo: &Path, top: &str) -> Result<Vec<String>, CommandError> {
        let mut warnings = Vec::new();
        let below = format!("{}...{}", self.onto_tip, self.base);
        let not_copied =
            restack_facts::name_commits(repo, &["--cherry-pick", "--right-only", &below])?;
        if let Some((count, named)) = not_copied {
            let landed = if restack_facts::is_contained(repo, &self.base, &self.onto_tip)? {
                format!(
                    "What they changed is already in '{}', as after a squash.",
                    self.onto
                )
            } else {
                format!(
                    "'{}' does not have all of their changes. If one of them was never landed, it \
                     is left out.",
                    self.onto
                )
            };
            warnings.push(format!(
                "Not copied, because '{}' was stacked on {}: {named}. {landed}",
                self.branch,
                if count == 1 { "it" } else { "them" },
            ));
        }
        let signed = restack_facts::signed_commits(repo, &self.base, top)?;
        if signed > 0 {
            warnings.push(format!(
                "The copies are not signed: {signed} {} the signature.",
                if signed == 1 {
                    "commit loses"
                } else {
                    "commits lose"
                },
            ));
        }
        let notes = git_text(repo, &["for-each-ref", "--count=1", "refs/notes"])?;
        if !notes.trim().is_empty() {
            warnings.push("Git notes stay with the old commits.".to_string());
        }
        Ok(warnings)
    }

    /// Refuses when anything about it is not what somebody agreed to.
    pub(crate) fn require_agreed(&self, agreed: &AgreedRestack) -> Result<(), CommandError> {
        let changed = if self.moves != agreed.moves {
            "what it would move".to_string()
        } else if self.base != agreed.base {
            "where it was cut".to_string()
        } else if self.onto_tip != agreed.onto_tip {
            format!("'{}'", self.onto)
        } else {
            return Ok(());
        };
        Err(self.refused(format!(
            "{changed} has changed since it was shown. Try again"
        )))
    }

    /// What a record says about the moves, with the commit each one goes to.
    fn steps(&self, moved: &[MovedBranch]) -> Vec<PostLandRestackStep> {
        let (mut onto, mut below) = (&self.onto, &self.base);
        let mut steps = Vec::with_capacity(moved.len());
        for to in moved {
            let mut step = PostLandRestackStep {
                branch: to.branch.clone(),
                onto: onto.clone(),
                fork_point: below.clone(),
                old_tip: to.old_tip.clone(),
                new_tip: Some(to.new_tip.clone()),
                status: RestackStatus::Rewriting,
                note: None,
                settled: to.settled.clone(),
            };
            step.say(None);
            steps.push(step);
            (onto, below) = (&to.branch, &to.old_tip);
        }
        steps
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
    if plan.moves.is_empty() {
        record_bases(repo, plan, &[])?;
        return Ok(plan.done(Vec::new()));
    }
    // Every replayed commit names the configured committer.
    GitWriter::refuse_fixture_identity(repo, false)?;
    // Every branch's old tip, before the first one moves. Takes the lock itself.
    let backup = snapshot(repo_path, plan)?;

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
    let _locked = lock.lock()?;
    plan.require_current(repo)?;
    let policy = |branches: &str, error: CommandError| {
        let why = error.message();
        plan.refused(format!("policy stopped it at '{branches}': {why}"))
    };
    let failed = |branches: &str, error: CommandError| {
        plan.refused(format!("'{branches}': {}", error.message()))
    };
    let mut moved: Vec<MovedBranch> = Vec::with_capacity(plan.moves.len());
    let (mut below, mut below_new) = (plan.base.clone(), plan.onto_tip.clone());
    for step in &plan.moves {
        let mut by_rule = Vec::new();
        let new_tip = if step.old_tip == below {
            below_new
        } else {
            let replay = GitWriter::replay_branch_argv(&below_new, &below, &step.branch);
            let allowed = replay
                .args()
                .judged_in(repo, &mut |argv| checks.ask(argv))
                .map_err(|error| policy(&step.branch, error))?;
            let copied =
                GitWriter::replay_branch(repo, allowed, &below, &step.branch, &step.old_tip)
                    .map_err(|error| failed(&step.branch, error))?;
            match copied {
                BranchReplay::NewTip(tip) => tip,
                BranchReplay::Conflict => {
                    let (tip, files) = checks
                        .settle_conflicts(repo, &below_new, &below, &step.old_tip)
                        .map_err(|left| {
                            plan.refused(format!(
                                "the commits of '{}' conflict with '{}'{left}",
                                step.branch, plan.onto
                            ))
                        })?;
                    by_rule = files;
                    tip
                }
            }
        };
        below = step.old_tip.clone();
        below_new = new_tip.clone();
        moved.push(MovedBranch {
            branch: step.branch.clone(),
            old_tip: step.old_tip.clone(),
            new_tip,
            settled: by_rule,
        });
    }
    let targets: Vec<(&str, &str, &str)> = moved
        .iter()
        .map(|m| (m.branch.as_str(), m.old_tip.as_str(), m.new_tip.as_str()))
        .collect();
    let all: Vec<&str> = moved.iter().map(|m| m.branch.as_str()).collect();
    let all = all.join("', '");
    let moves = GitWriter::plan_moves(repo, &targets)
        .map_err(|error| failed(&all, error))?
        .map_err(|why| plan.refused(why))?;
    let allowed = moves
        .judged(repo, &mut |argv| checks.ask(argv))
        .map_err(|error| policy(&all, error))?;
    // Asking the gate takes time, so these are looked at once more.
    for (branch, path) in &linked {
        (checks.worktree_free)(path).map_err(|why| plan.refused(format!("'{branch}': {why}")))?;
    }
    let record = ByHand::begin(repo, &plan.onto, &backup, plan.steps(&moved)).map_err(|error| {
        plan.refused(format!(
            "the way back could not be written down: {}",
            error.message()
        ))
    })?;
    let ran = allowed.run();
    let (there, record_id) = record.finish(repo, ran.as_ref().err());
    // Only what is on a branch now.
    let settled: Vec<String> = moved
        .iter()
        .filter(|to| there.contains(&to.branch))
        .filter_map(|to| {
            let note = auto_resolved_note(&to.settled)?;
            Some(format!("'{}': {note}", to.branch))
        })
        .collect();
    let settled = (!settled.is_empty()).then(|| settled.join(" "));
    if let Err(error) = ran {
        if there.is_empty() {
            return Err(format!("{} No branch was moved.", error.message()).into());
        }
        let mut said = format!(
            "{} These branches are on their new commits all the same: {}. \"Undo restack\" in the \
             Worktrees panel puts them back. Their old commits are kept in {backup}.",
            error.message(),
            there.join(", "),
        );
        if let Some(settled) = settled {
            said.push(' ');
            said.push_str(&settled);
        }
        return Err(said.into());
    }
    // The branches have moved. Whatever goes wrong now is a note, not a failure.
    let unrecorded = record_bases(repo, plan, &moved).err().map(|error| {
        format!(
            "Where the branches start now could not be recorded. Look at the plan of the next \
             restack with care: {}",
            error.message()
        )
    });
    let mut done = plan.done(moved);
    done.note = joined(settled, unrecorded);
    if !there.is_empty() {
        done.record_id = Some(record_id);
        done.backup = Some(backup);
    }
    Ok(done)
}

fn snapshot(repo_path: &str, plan: &StackRestackPlan) -> Result<String, CommandError> {
    GitWriter::record_op_snapshot(
        repo_path,
        &format!("waylode restack {} onto {}", plan.branch, plan.onto),
        None,
        None,
        &OpAsk::default(),
    )
    .map(|snapshot| snapshot.op_ref)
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

pub(super) fn is_checked_out_here(repo: &Path, branch: &str) -> Result<bool, CommandError> {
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
