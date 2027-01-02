// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The branch stack with its deep-history repair, shared by the desktop's Stack
//! view and the MCP stack tools: both place the same branches, and both say
//! which ones the pass did not get to.

use crate::engine::git_reader::FirstParentChain;
use crate::engine::{BranchInfo, GitReader};
use crate::ipc_error::CommandError;
use crate::stack::{StackBranchMeta, StackHierarchyPayload, StackTreeEngine, StackedBranchNode};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Most rounds of the repair pass. A branch that needs more is counted as unresolved.
const STACK_REPAIR_ROUNDS: usize = 8;

/// The tips that the search for a parent of `node` goes past: its own, and those that
/// only have branches which sit on `node` themselves. `on_tip` counts the branches on
/// each tip.
///
/// Follows the child lists, so it costs one step for each branch above `node`. What is
/// above two branches without a parent never overlaps: together, all the searches of
/// one round take at most one step for each branch.
fn tips_to_pass(
    node: &StackedBranchNode,
    by_name: &HashMap<&str, &StackedBranchNode>,
    on_tip: &HashMap<&str, usize>,
) -> HashSet<String> {
    let mut above: HashMap<&str, usize> = HashMap::new();
    let mut queue = vec![node];
    while let Some(branch) = queue.pop() {
        *above.entry(&branch.tip_commit_id).or_default() += 1;
        let children = branch.child_branch_names.iter();
        queue.extend(children.filter_map(|name| by_name.get(name.as_str()).copied()));
    }
    let own = node.tip_commit_id.as_str();
    above
        .into_iter()
        .filter(|(tip, count)| *tip == own || on_tip.get(tip) == Some(count))
        .map(|(tip, _)| tip.to_string())
        .collect()
}

/// Limits on the stack's repair pass. `max_commits` bounds the commits one
/// pass may emit; `deadline` bounds how long it may run.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StackWalkBudget {
    pub max_commits: usize,
    pub deadline: Duration,
}

impl StackWalkBudget {
    /// A far-beyond-any-real-stack ceiling, and a deadline that turns a
    /// pathological history into a labelled partial answer.
    pub(crate) const PRODUCTION: Self = Self {
        max_commits: GitReader::MAX_HISTORY_COMMITS,
        deadline: Duration::from_secs(20),
    };
}

/// The stack of the local ones of `branches`. The first read takes `window` commits
/// from the global history; what it leaves without a parent goes to a first-parent
/// repair pass bounded by `budget`.
pub(crate) fn repaired_hierarchy(
    repo_path: &str,
    branches: &[BranchInfo],
    persisted_meta: &HashMap<String, StackBranchMeta>,
    window: usize,
    budget: StackWalkBudget,
) -> Result<StackHierarchyPayload, CommandError> {
    // Ground truth for the root designation comes from the backend, not a
    // frontend guess: list_branches already resolved the default branch
    // from the primary remote's HEAD (origin, gitlab, company forks all
    // resolve). A nonexistent name here would leave every node rootless.
    let locals: Vec<&BranchInfo> = branches.iter().filter(|b| !b.is_remote).collect();
    let default_branch = locals
        .iter()
        .find(|b| b.is_default)
        .or_else(|| locals.iter().find(|b| b.is_current))
        .map(|b| b.name.clone())
        .unwrap_or_else(|| "main".to_string());

    let mut branch_tips = HashMap::new();
    for b in &locals {
        branch_tips.insert(b.name.clone(), b.tip_commit_id.clone());
    }

    let raw_commits = GitReader::read_commit_history(repo_path, window, None)?;
    let mut commit_parents = HashMap::new();
    for c in raw_commits {
        commit_parents.insert(c.id, c.parent_ids);
    }

    let mut nodes = StackTreeEngine::build_stack_hierarchy_with_metadata(
        &branch_tips,
        &commit_parents,
        &default_branch,
        persisted_meta,
    );

    // Deep-history repair: the global window truncates long-lived repos,
    // which used to silently misreport deep-stacked branches as roots. Every
    // branch the window left parentless is resolved from ONE shared
    // first-parent pass that stops at any known tip; the discovered edges are
    // merged into the parent map and the hierarchy is rebuilt once. A branch
    // whose chain reaches a root without meeting a tip stays honestly
    // parentless. A branch the pass could not finish (commit cap, deadline,
    // or a failed git) also stays parentless, but is COUNTED, so "we did not
    // get to it" never reads as "it sits on nothing".
    //
    // One round is the rule. A branch that is recorded further up can make another
    // one necessary: once the branches above are placed, what is below them passes
    // it over and looks for something further down.
    let mut stop_at: HashSet<String> = branch_tips.values().cloned().collect();
    let mut unresolved_branches = 0;
    let mut cut_short = false;
    let mut settled: HashSet<String> = HashSet::new();
    // Commits of whole histories that the tree was given, over all rounds.
    let mut kept = 0usize;
    let started = Instant::now();
    for round in 0..=STACK_REPAIR_ROUNDS {
        let candidates: Vec<&StackedBranchNode> = nodes
            .iter()
            .filter(|node| node.parent_branch_name.is_none() && node.branch_name != default_branch)
            .filter(|node| !settled.contains(&node.branch_name))
            .collect();
        if candidates.is_empty() {
            break;
        }
        let left = budget.deadline.saturating_sub(started.elapsed());
        if round == STACK_REPAIR_ROUNDS || (round > 0 && left.is_zero()) {
            cut_short = true;
            unresolved_branches += candidates.len();
            break;
        }
        let tips: Vec<String> = candidates
            .iter()
            .map(|node| node.tip_commit_id.clone())
            .collect();
        let Ok(pass) = GitReader::first_parent_pass(repo_path, &tips, budget.max_commits, left)
        else {
            cut_short = true;
            unresolved_branches += candidates.len();
            break;
        };
        cut_short |= pass.truncated();
        let mut enriched = false;
        let by_name: HashMap<&str, &StackedBranchNode> = nodes
            .iter()
            .map(|node| (node.branch_name.as_str(), node))
            .collect();
        let mut on_tip: HashMap<&str, usize> = HashMap::new();
        for node in &nodes {
            *on_tip.entry(&node.tip_commit_id).or_default() += 1;
        }
        for node in &candidates {
            if started.elapsed() > budget.deadline {
                cut_short = true;
                settled.insert(node.branch_name.clone());
                unresolved_branches += 1;
                continue;
            }
            let passed = tips_to_pass(node, &by_name, &on_tip);
            for tip in &passed {
                stop_at.remove(tip);
            }
            let mut outcome = pass.chain(&node.tip_commit_id, &stop_at);
            // The commit cap is shared, and a pass is read newest
            // first across every tip, so one deep unrelated branch
            // can spend the cap before a shallow branch's fork point
            // is reached. The per-branch walks this pass replaced
            // would have placed that branch, so a chain the shared
            // cap cut gets its own pass over the time that is left.
            // Only reached once the shared cap is exhausted.
            if outcome == FirstParentChain::Unfinished && pass.truncated() {
                let left = budget.deadline.saturating_sub(started.elapsed());
                if !left.is_zero() {
                    if let Ok(own) = GitReader::first_parent_pass(
                        repo_path,
                        std::slice::from_ref(&node.tip_commit_id),
                        budget.max_commits,
                        left,
                    ) {
                        outcome = own.chain(&node.tip_commit_id, &stop_at);
                    }
                }
            }
            stop_at.extend(passed.iter().cloned());
            let chain = match outcome {
                FirstParentChain::Reached(chain) => chain,
                FirstParentChain::Rooted(chain) => {
                    settled.insert(node.branch_name.clone());
                    // It went past a branch only because that sits on this one as far
                    // as is known. This history can be what was missing: with it, that
                    // branch may turn out to be below. The tree has it from here on,
                    // so there is nothing left to search.
                    let below_it = chain.split_last().map_or(&[][..], |(_, below)| below);
                    if !below_it.iter().any(|commit| passed.contains(commit)) {
                        continue;
                    }
                    kept += chain.len();
                    if kept > budget.max_commits {
                        cut_short = true;
                        unresolved_branches += 1;
                        continue;
                    }
                    chain
                }
                FirstParentChain::Unfinished => {
                    settled.insert(node.branch_name.clone());
                    unresolved_branches += 1;
                    continue;
                }
            };
            for edge in chain.windows(2) {
                // Never overwrite richer multi-parent data
                // already present from the global window.
                commit_parents
                    .entry(edge[1].clone())
                    .or_insert_with(|| vec![edge[0].clone()]);
            }
            enriched = true;
        }
        if !enriched {
            break;
        }
        nodes = StackTreeEngine::build_stack_hierarchy_with_metadata(
            &branch_tips,
            &commit_parents,
            &default_branch,
            persisted_meta,
        );
    }

    // The breadcrumb trail describes the checked-out branch's ancestry;
    // with nothing checked out it degrades to the default branch.
    let focus = locals
        .iter()
        .find(|b| b.is_current)
        .map(|b| b.name.as_str())
        .unwrap_or(default_branch.as_str());
    let breadcrumb = StackTreeEngine::get_ancestry_breadcrumbs(&nodes, focus);

    Ok(StackHierarchyPayload {
        nodes,
        breadcrumb,
        default_branch,
        unresolved_branches,
        walk_incomplete: cut_short && unresolved_branches > 0,
    })
}

/// Commits the stack's first read takes from the global history. Older forks
/// are found by [`repaired_hierarchy`].
const STACK_HISTORY_WINDOW: usize = 2000;

#[cfg(test)]
thread_local! {
    /// Another deadline for [`stack_hierarchy_for_repo`] on this thread.
    pub(crate) static STACK_DEADLINE: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

/// Resolves the local stack hierarchy for `repo_path` with production walk budgets.
pub(crate) fn stack_hierarchy_for_repo(
    repo_path: &str,
) -> Result<StackHierarchyPayload, CommandError> {
    #[cfg(test)]
    if let Some(deadline) = STACK_DEADLINE.get() {
        let budget = StackWalkBudget {
            deadline,
            ..StackWalkBudget::PRODUCTION
        };
        return stack_hierarchy(repo_path, STACK_HISTORY_WINDOW, budget);
    }
    stack_hierarchy(repo_path, STACK_HISTORY_WINDOW, StackWalkBudget::PRODUCTION)
}

pub(crate) fn stack_hierarchy(
    repo_path: &str,
    window: usize,
    budget: StackWalkBudget,
) -> Result<StackHierarchyPayload, CommandError> {
    let branches = GitReader::list_branches(repo_path)?;
    let mut persisted_meta =
        crate::engine::git_reader::config_snapshot(std::path::Path::new(repo_path))
            .map(|cfg| crate::stack::parse_stack_metadata_from_config(&cfg))
            .unwrap_or_default();
    if let Ok(json_meta) =
        crate::engine::GitWriter::read_stack_metadata(std::path::Path::new(repo_path))
    {
        persisted_meta.extend(json_meta);
    }

    repaired_hierarchy(repo_path, &branches, &persisted_meta, window, budget)
}
