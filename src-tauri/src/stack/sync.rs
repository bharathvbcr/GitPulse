//! Explicit remote synchronization for stacked branches.
//!
//! Keeps [`crate::engine::GitWriter::execute_restack`] strictly local-first and
//! offline-capable while giving both `waylode-mcp` (`waylode_stack_sync`) and
//! the Tauri desktop app (`cmd_stack_sync`) one policy-gated service to:
//! 1. Push diverged stacked branches with `--force-with-lease --force-if-includes`.
//! 2. Retarget existing GitHub pull request base branches via
//!    [`crate::github::PrAction::EditBase`].

use crate::engine::git_cli::{git_text, validate_repo};
use crate::engine::git_writer::{validate_ref_name, GitWriter};
use crate::engine::GitReader;
use crate::github::{
    discover_github_remote, load_github_context, pr_action_argv, run_pr_action, PrAction,
    PullRequestInfo,
};
use crate::ipc_error::CommandError;
use crate::stack::{StackTreeEngine, StackedBranchNode};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

/// Request to push stacked branches and/or retarget their remote PR base branches.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackSyncRequest {
    pub repo_path: String,
    /// Optional subset of local branches to synchronize. When `None` or empty,
    /// synchronizes all non-default stacked branches in topological order.
    #[serde(default)]
    pub branches: Option<Vec<String>>,
    /// Remote name to push to (defaults to `"origin"`).
    #[serde(default)]
    pub remote: Option<String>,
    /// Push diverged/unpushed branches with `--force-with-lease --force-if-includes`.
    #[serde(default = "default_true")]
    pub push: bool,
    /// Retarget existing open GitHub PR base branches to match stack parent.
    #[serde(default = "default_true")]
    pub retarget_prs: bool,
    /// Compute the plan without executing pushes or PR mutations.
    #[serde(default)]
    pub dry_run: bool,
}

fn default_true() -> bool {
    true
}

/// Per-branch synchronization outcome returned by [`sync_stack`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StackSyncBranchOutcome {
    pub branch: String,
    pub parent_branch: Option<String>,
    pub push_status: String,
    pub push_error: Option<String>,
    pub pr_number: Option<u64>,
    pub pr_base_before: Option<String>,
    pub pr_base_after: Option<String>,
    pub pr_status: String,
    pub pr_error: Option<String>,
}

/// Aggregate result of synchronizing a stacked branch chain with its remote.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StackSyncResult {
    pub ok: bool,
    pub repo_path: String,
    pub remote: String,
    pub dry_run: bool,
    pub pushed_count: usize,
    pub retargeted_count: usize,
    pub failed_count: usize,
    pub branches: Vec<StackSyncBranchOutcome>,
}

/// Orders stacked branch nodes parent-before-child so parent branches are pushed
/// before dependent child branches and PR base retargets reference live parents.
fn order_nodes_topologically(
    nodes: &[StackedBranchNode],
    default_branch: &str,
) -> Vec<StackedBranchNode> {
    let mut children: HashMap<Option<&str>, Vec<&StackedBranchNode>> = HashMap::new();
    for node in nodes {
        children
            .entry(node.parent_branch_name.as_deref())
            .or_default()
            .push(node);
    }
    for list in children.values_mut() {
        list.sort_by(|a, b| a.branch_name.cmp(&b.branch_name));
    }

    let mut ordered = Vec::with_capacity(nodes.len());
    let mut seen: HashSet<&str> = HashSet::new();
    let mut queue: VecDeque<Option<&str>> = VecDeque::new();
    queue.push_back(None);
    queue.push_back(Some(default_branch));

    while let Some(parent) = queue.pop_front() {
        if let Some(kids) = children.get(&parent) {
            for kid in kids {
                if seen.insert(kid.branch_name.as_str()) {
                    ordered.push((*kid).clone());
                    queue.push_back(Some(kid.branch_name.as_str()));
                }
            }
        }
    }

    for node in nodes {
        if seen.insert(node.branch_name.as_str()) {
            ordered.push(node.clone());
        }
    }

    ordered
}

fn load_stack_nodes(
    repo_path: &str,
    repo: &Path,
) -> Result<(String, Vec<StackedBranchNode>), CommandError> {
    let branches = GitReader::list_branches(repo_path)?;
    let locals: Vec<_> = branches.iter().filter(|b| !b.is_remote).collect();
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
    let raw_commits = GitReader::read_commit_history(repo_path, 500, None).unwrap_or_default();
    let mut commit_parents = HashMap::new();
    for c in raw_commits {
        commit_parents.insert(c.id, c.parent_ids);
    }

    let mut persisted_meta = crate::engine::git_reader::config_snapshot(repo)
        .map(|cfg| crate::stack::parse_stack_metadata_from_config(&cfg))
        .unwrap_or_default();
    if let Ok(json_meta) = GitWriter::read_stack_metadata(repo) {
        persisted_meta.extend(json_meta);
    }

    let nodes = StackTreeEngine::build_stack_hierarchy_with_metadata(
        &branch_tips,
        &commit_parents,
        &default_branch,
        &persisted_meta,
    );
    Ok((default_branch, nodes))
}

fn resolve_ref_oid(repo: &Path, full_ref: &str) -> Option<String> {
    git_text(repo, &["rev-parse", "--verify", full_ref])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Synchronizes stacked branches with the remote and retargets GitHub PR bases.
///
/// Every remote `git push` and `gh pr edit --base` invocation is judged by
/// `gate` with its exact argv before execution.
pub fn sync_stack<F>(req: &StackSyncRequest, mut gate: F) -> Result<StackSyncResult, CommandError>
where
    F: FnMut(&str, &[&str]) -> Result<(), CommandError>,
{
    let repo = validate_repo(&req.repo_path)?;
    let remote = req
        .remote
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("origin")
        .to_string();
    validate_ref_name(&remote).map_err(|e| e.wrap(|m| format!("Remote name: {m}")))?;

    let (default_branch, nodes) = load_stack_nodes(&req.repo_path, &repo)?;
    let ordered = order_nodes_topologically(&nodes, &default_branch);

    let filter: Option<HashSet<String>> = req
        .branches
        .as_ref()
        .filter(|b| !b.is_empty())
        .map(|list| {
            let mut set = HashSet::with_capacity(list.len());
            for name in list {
                let trimmed = name.trim();
                validate_ref_name(trimmed)?;
                set.insert(trimmed.to_string());
            }
            Ok::<_, CommandError>(set)
        })
        .transpose()?;

    let targets: Vec<StackedBranchNode> = ordered
        .into_iter()
        .filter(|node| {
            if let Some(ref set) = filter {
                set.contains(&node.branch_name)
            } else {
                node.branch_name != default_branch && node.parent_branch_name.is_some()
            }
        })
        .collect();

    if let Some(ref set) = filter {
        let found: HashSet<&str> = targets.iter().map(|n| n.branch_name.as_str()).collect();
        for missing in set {
            if !found.contains(missing.as_str()) {
                return Err(format!("Branch {missing:?} was not found in repository stack").into());
            }
        }
    }

    let gh_state = if req.retarget_prs && !targets.is_empty() {
        match discover_github_remote(&req.repo_path)? {
            Some(gh_remote) => {
                let ctx = load_github_context(&req.repo_path);
                let mut pr_by_head: HashMap<String, PullRequestInfo> = HashMap::new();
                for pr in ctx.pull_requests {
                    if pr.state.eq_ignore_ascii_case("OPEN") {
                        pr_by_head.entry(pr.head_ref.clone()).or_insert(pr);
                    }
                }
                Some((gh_remote, pr_by_head, ctx.prs_error.or(ctx.error)))
            }
            None => None,
        }
    } else {
        None
    };

    let mut pushed_count = 0usize;
    let mut retargeted_count = 0usize;
    let mut failed_count = 0usize;
    let mut branch_outcomes = Vec::with_capacity(targets.len());

    for node in targets {
        let branch = node.branch_name;
        let parent_branch = node.parent_branch_name;
        let mut branch_failed = false;

        let (push_status, push_error) = if !req.push {
            ("skipped".to_string(), None)
        } else {
            let local_oid = resolve_ref_oid(&repo, &format!("refs/heads/{branch}"));
            let remote_oid = resolve_ref_oid(&repo, &format!("refs/remotes/{remote}/{branch}"));
            if local_oid.is_some() && local_oid == remote_oid {
                ("up_to_date".to_string(), None)
            } else {
                match GitWriter::plan_push(&req.repo_path, Some(&remote), Some(&branch), true) {
                    Ok(planned) => {
                        if req.dry_run {
                            ("would_push".to_string(), None)
                        } else {
                            let full_argv: Vec<String> = std::iter::once("git".to_string())
                                .chain(planned.iter().cloned())
                                .collect();
                            let refs: Vec<&str> = full_argv.iter().map(String::as_str).collect();
                            match gate(&req.repo_path, &refs) {
                                Ok(()) => match GitWriter::push_planned(&req.repo_path, &planned) {
                                    Ok(_) => {
                                        pushed_count += 1;
                                        ("pushed".to_string(), None)
                                    }
                                    Err(err) => {
                                        branch_failed = true;
                                        ("failed".to_string(), Some(err.into_message()))
                                    }
                                },
                                Err(err) => {
                                    branch_failed = true;
                                    ("failed".to_string(), Some(err.into_message()))
                                }
                            }
                        }
                    }
                    Err(err) => {
                        branch_failed = true;
                        ("failed".to_string(), Some(err.into_message()))
                    }
                }
            }
        };

        let mut pr_number = None;
        let mut pr_base_before = None;
        let mut pr_base_after = None;
        let (pr_status, pr_error) = if !req.retarget_prs {
            ("skipped".to_string(), None)
        } else if let Some(ref target_base) = parent_branch {
            match &gh_state {
                None => (
                    "skipped".to_string(),
                    Some("No GitHub remote configured".to_string()),
                ),
                Some((_, _, Some(ctx_err))) => {
                    branch_failed = true;
                    ("failed".to_string(), Some(ctx_err.clone()))
                }
                Some((gh_remote, pr_by_head, None)) => match pr_by_head.get(&branch) {
                    None => ("no_pr".to_string(), None),
                    Some(pr) => {
                        pr_number = Some(pr.number);
                        pr_base_before = Some(pr.base_ref.clone());
                        if pr.base_ref == *target_base {
                            pr_base_after = Some(pr.base_ref.clone());
                            ("already_aligned".to_string(), None)
                        } else {
                            let action = PrAction::EditBase {
                                number: pr.number,
                                base: target_base.clone(),
                            };
                            match pr_action_argv(gh_remote, &action, None) {
                                Ok(argv) => {
                                    if req.dry_run {
                                        pr_base_after = Some(target_base.clone());
                                        ("would_retarget".to_string(), None)
                                    } else {
                                        let refs: Vec<&str> =
                                            argv.iter().map(String::as_str).collect();
                                        match gate(&req.repo_path, &refs) {
                                            Ok(()) => match run_pr_action(&req.repo_path, &argv) {
                                                Ok(_) => {
                                                    retargeted_count += 1;
                                                    pr_base_after = Some(target_base.clone());
                                                    ("retargeted".to_string(), None)
                                                }
                                                Err(err) => {
                                                    branch_failed = true;
                                                    ("failed".to_string(), Some(err.into_message()))
                                                }
                                            },
                                            Err(err) => {
                                                branch_failed = true;
                                                ("failed".to_string(), Some(err.into_message()))
                                            }
                                        }
                                    }
                                }
                                Err(err) => {
                                    branch_failed = true;
                                    ("failed".to_string(), Some(err.into_message()))
                                }
                            }
                        }
                    }
                },
            }
        } else {
            ("skipped".to_string(), None)
        };

        if branch_failed {
            failed_count += 1;
        }

        branch_outcomes.push(StackSyncBranchOutcome {
            branch,
            parent_branch,
            push_status,
            push_error,
            pr_number,
            pr_base_before,
            pr_base_after,
            pr_status,
            pr_error,
        });
    }

    Ok(StackSyncResult {
        ok: failed_count == 0,
        repo_path: req.repo_path.clone(),
        remote,
        dry_run: req.dry_run,
        pushed_count,
        retargeted_count,
        failed_count,
        branches: branch_outcomes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::git_in;
    use std::fs;

    #[test]
    fn sync_stack_pushes_restacked_branch_through_policy_gate() {
        let dir = tempfile::tempdir().unwrap();
        let bare = dir.path().join("remote.git");
        let work = dir.path().join("work");
        fs::create_dir_all(&bare).unwrap();
        fs::create_dir_all(&work).unwrap();

        git_in(&bare, &["init", "--bare"]);
        git_in(&work, &["init", "-b", "main"]);
        git_in(&work, &["config", "user.name", "Waylode Test"]);
        git_in(&work, &["config", "user.email", "test@waylode.dev"]);
        git_in(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);

        fs::write(work.join("base.txt"), "base\n").unwrap();
        git_in(&work, &["add", "base.txt"]);
        git_in(&work, &["commit", "-m", "initial"]);
        git_in(&work, &["push", "-u", "origin", "main"]);

        git_in(&work, &["checkout", "-b", "feat/a"]);
        fs::write(work.join("a.txt"), "a\n").unwrap();
        git_in(&work, &["add", "a.txt"]);
        git_in(&work, &["commit", "-m", "feat a"]);
        git_in(&work, &["push", "-u", "origin", "feat/a"]);

        // Advance main and restack feat/a locally (diverging from origin/feat/a).
        git_in(&work, &["checkout", "main"]);
        fs::write(work.join("main2.txt"), "main2\n").unwrap();
        git_in(&work, &["add", "main2.txt"]);
        git_in(&work, &["commit", "-m", "main advances"]);
        git_in(&work, &["checkout", "feat/a"]);
        git_in(&work, &["rebase", "main"]);

        let mut judged: Vec<Vec<String>> = Vec::new();
        let result = sync_stack(
            &StackSyncRequest {
                repo_path: work.to_str().unwrap().to_string(),
                branches: Some(vec!["feat/a".to_string()]),
                remote: Some("origin".to_string()),
                push: true,
                retarget_prs: false,
                dry_run: false,
            },
            |_repo, argv| {
                judged.push(argv.iter().map(|s| (*s).to_string()).collect());
                Ok(())
            },
        )
        .expect("sync_stack");

        assert!(result.ok, "{result:?}");
        assert_eq!(result.pushed_count, 1);
        assert_eq!(result.branches.len(), 1);
        assert_eq!(result.branches[0].push_status, "pushed");
        assert_eq!(judged.len(), 1);
        assert!(judged[0].contains(&"--force-with-lease".to_string()));
        assert!(judged[0].contains(&"--force-if-includes".to_string()));
        assert!(judged[0].contains(&"feat/a".to_string()));

        // Second sync sees branch up_to_date and does not push again.
        let second = sync_stack(
            &StackSyncRequest {
                repo_path: work.to_str().unwrap().to_string(),
                branches: Some(vec!["feat/a".to_string()]),
                remote: Some("origin".to_string()),
                push: true,
                retarget_prs: false,
                dry_run: false,
            },
            |_repo, _argv| panic!("up-to-date branch must not trigger gate"),
        )
        .expect("second sync_stack");
        assert!(second.ok);
        assert_eq!(second.pushed_count, 0);
        assert_eq!(second.branches[0].push_status, "up_to_date");
    }
}
