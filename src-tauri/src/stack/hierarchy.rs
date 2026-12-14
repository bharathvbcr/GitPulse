//! Shared stack hierarchy construction with deep-history first-parent repair.
//!
//! Used by both the desktop `cmd_get_stack_hierarchy` IPC command and the
//! `waylode_stack_info` MCP tool so both surfaces apply identical ancestry
//! resolution, repair budgeting, and `walk_incomplete` / `unresolved_branches`
//! reporting while preserving inert-repository read safety.

use crate::engine::git_reader::FirstParentChain;
use crate::engine::{BranchInfo, GitReader, GitWriter};
use crate::ipc_error::CommandError;
use crate::stack::{
    parse_stack_metadata_from_config, StackHierarchyPayload, StackTreeEngine, StackedBranchNode,
};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Commits the desktop stack's first read takes from the global history. Older
/// forks are found by the repair pass in [`stack_hierarchy`].
pub const STACK_HISTORY_WINDOW: usize = 2000;

/// Default initial history window for `waylode_stack_info` before the
/// first-parent repair pass runs.
pub const MCP_STACK_HISTORY_WINDOW: usize = 500;

/// Limits on the stack's repair pass. `max_commits` bounds the commits one
/// pass may emit; `deadline` bounds how long it may run.
#[derive(Debug, Clone, Copy)]
pub struct StackWalkBudget {
    pub max_commits: usize,
    pub deadline: Duration,
}

impl StackWalkBudget {
    /// A far-beyond-any-real-stack ceiling, and a deadline that turns a
    /// pathological history into a labelled partial answer.
    pub const PRODUCTION: Self = Self {
        max_commits: GitReader::MAX_HISTORY_COMMITS,
        deadline: Duration::from_secs(20),
    };
}

/// Builds the local branch stack hierarchy for `repo_path` using an initial
/// `window`-commit history walk followed by a shared first-parent repair pass
/// bounded by `budget`.
///
/// Admits inert repositories via [`crate::engine::git_cli::validate_repo_git_safe`]:
/// every read performed here is either a git-safe read or a bounded plain read
/// of `<common>/gitpulse/stacks.json`.
pub fn stack_hierarchy(
    repo_path: &str,
    window: usize,
    budget: StackWalkBudget,
) -> Result<StackHierarchyPayload, CommandError> {
    let repo = crate::engine::git_cli::validate_repo_git_safe(repo_path)?;
    let branches = GitReader::list_branches(repo_path)?;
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

    let mut persisted_meta = crate::engine::git_reader::config_snapshot(&repo)
        .map(|cfg| parse_stack_metadata_from_config(&cfg))
        .unwrap_or_default();
    if let Ok(json_meta) = GitWriter::read_stack_metadata(&repo) {
        persisted_meta.extend(json_meta);
    }

    let mut nodes = StackTreeEngine::build_stack_hierarchy_with_metadata(
        &branch_tips,
        &commit_parents,
        &default_branch,
        &persisted_meta,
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
    let tip_oids: HashSet<String> = branch_tips.values().cloned().collect();
    let candidates: Vec<&StackedBranchNode> = nodes
        .iter()
        .filter(|node| node.parent_branch_name.is_none() && node.branch_name != default_branch)
        .collect();
    let mut unfinished_branches: HashSet<String> = HashSet::new();
    let mut cut_short = false;
    let mut enriched = false;
    if !candidates.is_empty() {
        let tips: Vec<String> = candidates
            .iter()
            .map(|node| node.tip_commit_id.clone())
            .collect();
        let started = Instant::now();
        match GitReader::first_parent_pass(repo_path, &tips, budget.max_commits, budget.deadline) {
            Ok(pass) => {
                cut_short = pass.truncated();
                for node in &candidates {
                    let mut stop_at = tip_oids.clone();
                    stop_at.remove(&node.tip_commit_id);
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
                    match outcome {
                        FirstParentChain::Reached(chain) => {
                            for edge in chain.windows(2) {
                                // Never overwrite richer multi-parent data
                                // already present from the global window.
                                commit_parents
                                    .entry(edge[1].clone())
                                    .or_insert_with(|| vec![edge[0].clone()]);
                            }
                            enriched = true;
                        }
                        FirstParentChain::Rooted => {}
                        FirstParentChain::Unfinished => {
                            unfinished_branches.insert(node.branch_name.clone());
                        }
                    }
                }
            }
            Err(_) => {
                cut_short = true;
                for node in &candidates {
                    unfinished_branches.insert(node.branch_name.clone());
                }
            }
        }
    }
    if enriched {
        nodes = StackTreeEngine::build_stack_hierarchy_with_metadata(
            &branch_tips,
            &commit_parents,
            &default_branch,
            &persisted_meta,
        );
    }
    let unresolved_branches = if unfinished_branches.is_empty() {
        0
    } else {
        nodes
            .iter()
            .filter(|node| {
                unfinished_branches.contains(&node.branch_name) && node.parent_branch_name.is_none()
            })
            .count()
    };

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
