//! Stacked PR computation, deterministic Markdown stack tables, safe `--force-with-lease`
//! push plans, base-ref chaining, and automatic child PR retargeting when a parent merges
//! or squashes upstream.

use crate::engine::git_cli::{git_text, validate_repo};
use crate::engine::git_writer::{validate_oid, validate_ref_name};
use crate::github::inbox_cache::{InboxPullRequest, PersistedStackLink};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// HTML comment markers delimiting the Waylode stack navigation block in PR descriptions.
pub const STACK_MARKER_START: &str = "<!-- waylode:stack -->";
pub const STACK_MARKER_END: &str = "<!-- /waylode:stack -->";

/// Status of a pull request attached to a branch in the stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StackPrState {
    NotCreated,
    Draft,
    Open,
    Merged,
    Closed,
}

impl StackPrState {
    pub fn badge(self) -> &'static str {
        match self {
            Self::NotCreated => "pending",
            Self::Draft => "draft",
            Self::Open => "open",
            Self::Merged => "merged",
            Self::Closed => "closed",
        }
    }

    pub fn from_pr(state: &str, is_draft: bool) -> Self {
        match state.trim().to_ascii_uppercase().as_str() {
            "MERGED" => Self::Merged,
            "CLOSED" => Self::Closed,
            "OPEN" if is_draft => Self::Draft,
            "OPEN" => Self::Open,
            _ => Self::NotCreated,
        }
    }
}

/// One branch entry in an ordered stack from `base_branch` -> `tip_branch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackBranchEntry {
    pub branch: String,
    pub parent_branch: String,
    pub tip_oid: String,
    pub commits_ahead: usize,
    pub pr_number: Option<u64>,
    pub pr_url: Option<String>,
    pub pr_state: StackPrState,
    pub title: String,
}

/// One safe `--force-with-lease` push step in a stack sync plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForceLeasePushStep {
    pub remote: String,
    pub branch: String,
    pub expected_remote_oid: Option<String>,
    pub git_args: Vec<String>,
}

/// A retarget operation for a child PR whose parent branch has merged (or been rebased out).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackRetargetAction {
    pub pr_number: Option<u64>,
    pub branch: String,
    pub old_base: String,
    pub new_base: String,
    pub reason: String,
}

/// One local rebase step in a stack recovery plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackRestackStep {
    pub branch: String,
    pub onto: String,
    pub fork_point: Option<String>,
}

/// Complete confirmed recovery plan when a parent branch in a stack is merged or squashed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackRecoveryPlan {
    pub repo_path: String,
    pub remote: String,
    pub root_base: String,
    pub merged_parent_branch: String,
    pub merged_parent_pr: Option<u64>,
    pub restack_steps: Vec<StackRestackStep>,
    pub push_plan: Vec<ForceLeasePushStep>,
    pub retarget_actions: Vec<StackRetargetAction>,
}

/// Full plan for submitting or synchronizing a stacked PR chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchStackPlan {
    pub base_branch: String,
    pub tip_branch: String,
    pub remote: String,
    pub entries: Vec<StackBranchEntry>,
    pub push_plan: Vec<ForceLeasePushStep>,
    pub markdown_table: String,
}

/// Computes the ordered branch stack from `base_branch` to `tip_branch` in a real Git repository.
///
/// Every local branch whose tip commit lies on the first-parent ancestry path between
/// `base_branch` (exclusive) and `tip_branch` (inclusive) is ordered from closest-to-base
/// up to `tip_branch`, with each entry's `parent_branch` chained to the previous branch.
pub fn compute_branch_stack(
    repo_path: &str,
    base_branch: &str,
    tip_branch: &str,
    remote: &str,
) -> Result<BranchStackPlan, CommandError> {
    let repo = validate_repo(repo_path)?;
    validate_ref_name(base_branch)?;
    validate_ref_name(tip_branch)?;
    validate_ref_name(remote)?;

    let base_oid = git_text(&repo, &["rev-parse", "--verify", base_branch])?
        .trim()
        .to_string();
    let tip_oid = git_text(&repo, &["rev-parse", "--verify", tip_branch])?
        .trim()
        .to_string();

    if base_oid == tip_oid {
        return Ok(BranchStackPlan {
            base_branch: base_branch.to_string(),
            tip_branch: tip_branch.to_string(),
            remote: remote.to_string(),
            entries: Vec::new(),
            push_plan: Vec::new(),
            markdown_table: render_stack_markdown_table(&[], None),
        });
    }

    // Commits from base (exclusive) to tip (inclusive), oldest -> newest.
    let range = format!("{base_oid}..{tip_oid}");
    let rev_list = git_text(&repo, &["rev-list", "--reverse", "--first-parent", &range])?;
    let ordered_commits: Vec<String> = rev_list
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
        .collect();

    if ordered_commits.is_empty() {
        return Err(CommandError::from(format!(
            "Branch '{tip_branch}' is not ahead of '{base_branch}'"
        )));
    }

    let commit_index: HashMap<&str, usize> = ordered_commits
        .iter()
        .enumerate()
        .map(|(idx, oid)| (oid.as_str(), idx))
        .collect();

    // Inspect all local branches and remote tracking refs.
    let local_refs = git_text(
        &repo,
        &[
            "for-each-ref",
            "--format=%(refname:short)\t%(objectname)\t%(contents:subject)",
            "refs/heads/",
        ],
    )?;

    let mut candidates: Vec<(usize, String, String, String)> = Vec::new();
    let mut seen_branches: HashSet<String> = HashSet::new();
    for line in local_refs.lines() {
        let mut parts = line.splitn(3, '\t');
        let Some(name) = parts.next() else {
            continue;
        };
        let Some(oid) = parts.next() else {
            continue;
        };
        let subject = parts.next().unwrap_or("").trim().to_string();
        if name == base_branch {
            continue;
        }
        if let Some(&pos) = commit_index.get(oid) {
            if seen_branches.insert(name.to_string()) {
                candidates.push((pos, name.to_string(), oid.to_string(), subject));
            }
        }
    }

    // Sort strictly by position along base..tip, with tip_branch last among ties.
    candidates.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| (a.1 == tip_branch).cmp(&(b.1 == tip_branch)))
            .then_with(|| a.1.cmp(&b.1))
    });

    // Build chained entries from base -> tip.
    let mut entries = Vec::with_capacity(candidates.len());
    let mut prev_branch = base_branch.to_string();
    let mut prev_pos: Option<usize> = None;

    for (pos, branch, oid, subject) in candidates {
        let commits_ahead = match prev_pos {
            None => pos + 1,
            Some(p) => pos.saturating_sub(p),
        };
        entries.push(StackBranchEntry {
            branch: branch.clone(),
            parent_branch: prev_branch,
            tip_oid: oid,
            commits_ahead,
            pr_number: None,
            pr_url: None,
            pr_state: StackPrState::NotCreated,
            title: subject,
        });
        prev_branch = branch;
        prev_pos = Some(pos);
    }

    let remote_oids = collect_remote_oids(&repo, remote);
    let push_plan = build_force_with_lease_push_plan(remote, &entries, &remote_oids)?;
    let markdown_table = render_stack_markdown_table(&entries, Some(tip_branch));

    Ok(BranchStackPlan {
        base_branch: base_branch.to_string(),
        tip_branch: tip_branch.to_string(),
        remote: remote.to_string(),
        entries,
        push_plan,
        markdown_table,
    })
}

/// Collects remote tracking branch OIDs (`branch -> sha`) for `remote`.
pub fn collect_remote_oids(repo: &std::path::Path, remote: &str) -> HashMap<String, String> {
    let remote_prefix = format!("refs/remotes/{remote}/");
    let remote_refs = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname:short)\t%(objectname)",
            &remote_prefix,
        ],
    )
    .unwrap_or_default();
    let mut remote_oids = HashMap::new();
    let strip_prefix = format!("{remote}/");
    for line in remote_refs.lines() {
        let mut parts = line.splitn(2, '\t');
        if let (Some(short), Some(oid)) = (parts.next(), parts.next()) {
            if let Some(branch) = short.strip_prefix(&strip_prefix) {
                remote_oids.insert(branch.to_string(), oid.trim().to_string());
            }
        }
    }
    remote_oids
}

/// Orders arbitrary stack branch entries into base -> tip topological order and chains `parent_branch`.
pub fn chain_stack_bases(base_branch: &str, entries: &mut [StackBranchEntry]) {
    let mut current_base = base_branch.to_string();
    for entry in entries.iter_mut() {
        entry.parent_branch = current_base.clone();
        current_base = entry.branch.clone();
    }
}

/// Generates a deterministic, navigable Markdown stack table delimited by `<!-- waylode:stack -->`.
pub fn render_stack_markdown_table(
    entries: &[StackBranchEntry],
    current_branch: Option<&str>,
) -> String {
    let mut out = String::new();
    out.push_str(STACK_MARKER_START);
    out.push('\n');
    if entries.is_empty() {
        out.push_str("_Empty stack_\n");
        out.push_str(STACK_MARKER_END);
        return out;
    }

    let total = entries.len();
    out.push_str("### Stacked Pull Requests\n\n");
    out.push_str("| # | Branch | Base | PR | Status |\n");
    out.push_str("| --- | --- | --- | --- | --- |\n");

    for (idx, entry) in entries.iter().enumerate() {
        let is_current = current_branch.is_some_and(|cur| cur == entry.branch);
        let marker = if is_current { "→ " } else { "" };
        let pr_cell = match (&entry.pr_number, &entry.pr_url) {
            (Some(num), Some(url)) if !url.is_empty() => format!("[#{num}]({url})"),
            (Some(num), _) => format!("#{num}"),
            _ => "—".to_string(),
        };
        let branch_cell = if is_current {
            format!("{marker}**`{}`**", sanitize_md_cell(&entry.branch))
        } else {
            format!("`{}`", sanitize_md_cell(&entry.branch))
        };
        out.push_str(&format!(
            "| {}/{} | {} | `{}` | {} | {} |\n",
            idx + 1,
            total,
            branch_cell,
            sanitize_md_cell(&entry.parent_branch),
            pr_cell,
            entry.pr_state.badge()
        ));
    }

    out.push_str(STACK_MARKER_END);
    out
}

/// Idempotently inserts or replaces the `<!-- waylode:stack -->` table inside a PR description body.
pub fn upsert_stack_table_in_body(existing_body: &str, rendered_table: &str) -> String {
    if let Some(start_idx) = existing_body.find(STACK_MARKER_START) {
        if let Some(rel_end) = existing_body[start_idx..].find(STACK_MARKER_END) {
            let end_idx = start_idx + rel_end + STACK_MARKER_END.len();
            let mut updated = String::with_capacity(existing_body.len() + rendered_table.len());
            updated.push_str(&existing_body[..start_idx]);
            updated.push_str(rendered_table);
            updated.push_str(&existing_body[end_idx..]);
            return updated;
        }
    }
    let trimmed = existing_body.trim_end();
    if trimmed.is_empty() {
        rendered_table.to_string()
    } else {
        format!("{trimmed}\n\n{rendered_table}\n")
    }
}

/// Builds a safe `--force-with-lease` push plan for every branch in the stack.
///
/// Never emits bare `--force` or `-f`. When the remote tracking OID is known, pins the
/// lease explicitly as `--force-with-lease=refs/heads/<branch>:<expected_oid>`.
pub fn build_force_with_lease_push_plan(
    remote: &str,
    entries: &[StackBranchEntry],
    remote_oids: &HashMap<String, String>,
) -> Result<Vec<ForceLeasePushStep>, CommandError> {
    validate_ref_name(remote)?;
    let mut plan = Vec::with_capacity(entries.len());

    for entry in entries {
        validate_ref_name(&entry.branch)?;
        let expected_remote_oid = remote_oids.get(&entry.branch).cloned();
        let lease_flag = if let Some(ref oid) = expected_remote_oid {
            validate_oid(oid)?;
            format!("--force-with-lease=refs/heads/{}:{oid}", entry.branch)
        } else {
            // New remote branch: assert remote ref does not exist yet (`:<empty>`).
            format!("--force-with-lease=refs/heads/{}:", entry.branch)
        };
        let git_args = vec![
            "push".to_string(),
            lease_flag,
            "--set-upstream".to_string(),
            remote.to_string(),
            format!("refs/heads/{0}:refs/heads/{0}", entry.branch),
        ];
        plan.push(ForceLeasePushStep {
            remote: remote.to_string(),
            branch: entry.branch.clone(),
            expected_remote_oid,
            git_args,
        });
    }
    Ok(plan)
}

/// Computes automatic PR `base_ref` retarget actions when `merged_branch` merges into its parent.
///
/// Any non-merged child entry whose `parent_branch == merged_branch` is retargeted to
/// `merged_branch`'s own `parent_branch` (falling back to `stack_root_base`).
pub fn plan_retarget_on_parent_merge(
    entries: &[StackBranchEntry],
    merged_branch: &str,
    stack_root_base: &str,
) -> Vec<StackRetargetAction> {
    let new_base = entries
        .iter()
        .find(|e| e.branch == merged_branch)
        .map(|e| e.parent_branch.as_str())
        .unwrap_or(stack_root_base);

    let mut actions = Vec::new();
    for entry in entries {
        if entry.branch == merged_branch {
            continue;
        }
        if matches!(entry.pr_state, StackPrState::Merged | StackPrState::Closed) {
            continue;
        }
        if entry.parent_branch == merged_branch {
            actions.push(StackRetargetAction {
                pr_number: entry.pr_number,
                branch: entry.branch.clone(),
                old_base: entry.parent_branch.clone(),
                new_base: new_base.to_string(),
                reason: format!("Parent branch '{merged_branch}' merged into '{new_base}'"),
            });
        }
    }
    actions
}

/// Builds a complete stack recovery plan (local restack steps, pinned `--force-with-lease`
/// push steps, and `PrAction::EditBase` retarget actions) from persisted SQLite stack links
/// and cached PR states.
///
/// Unlike tip-anchored git ancestry discovery, this survives upstream squash merges where
/// the parent branch's commit OID changed or the parent branch was deleted after merging.
pub fn plan_drifted_stack_recovery(
    repo_path: &str,
    remote: &str,
    stack_root_base: &str,
    merged_parent_branch: &str,
    persisted_links: &[PersistedStackLink],
    cached_prs: &[InboxPullRequest],
    remote_oids: &HashMap<String, String>,
) -> Result<StackRecoveryPlan, CommandError> {
    validate_ref_name(remote)?;
    validate_ref_name(stack_root_base)?;
    validate_ref_name(merged_parent_branch)?;

    let pr_by_head: HashMap<&str, &InboxPullRequest> = cached_prs
        .iter()
        .map(|pr| (pr.head_ref.as_str(), pr))
        .collect();
    let link_by_branch: HashMap<&str, &PersistedStackLink> = persisted_links
        .iter()
        .map(|l| (l.branch.as_str(), l))
        .collect();

    // Resolve the parent's own base branch (falling back to stack_root_base).
    let target_base = link_by_branch
        .get(merged_parent_branch)
        .map(|l| l.parent_branch.as_str())
        .or_else(|| {
            pr_by_head
                .get(merged_parent_branch)
                .map(|pr| pr.base_ref.as_str())
        })
        .unwrap_or(stack_root_base);

    let merged_parent_pr = pr_by_head
        .get(merged_parent_branch)
        .map(|pr| pr.number)
        .or_else(|| {
            link_by_branch
                .get(merged_parent_branch)
                .and_then(|l| l.pr_number)
        });

    // Build parent -> children adjacency from persisted links and open PR base_ref edges.
    let mut children_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut all_edges: HashMap<String, (String, Option<String>)> = HashMap::new();
    for link in persisted_links {
        all_edges.insert(
            link.branch.clone(),
            (link.parent_branch.clone(), link.base_oid.clone()),
        );
    }
    for pr in cached_prs {
        if pr.state.eq_ignore_ascii_case("OPEN") && !all_edges.contains_key(&pr.head_ref) {
            all_edges.insert(pr.head_ref.clone(), (pr.base_ref.clone(), None));
        }
    }
    for (branch, (parent, _)) in &all_edges {
        children_map
            .entry(parent.clone())
            .or_default()
            .push(branch.clone());
    }
    for list in children_map.values_mut() {
        list.sort();
    }

    // BFS from merged_parent_branch to collect all live descendant branches in topological order.
    let mut ordered_entries: Vec<StackBranchEntry> = Vec::new();
    let mut restack_steps: Vec<StackRestackStep> = Vec::new();
    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(merged_parent_branch.to_string());

    // Include the merged parent entry itself so `plan_retarget_on_parent_merge` can read its base.
    ordered_entries.push(StackBranchEntry {
        branch: merged_parent_branch.to_string(),
        parent_branch: target_base.to_string(),
        tip_oid: pr_by_head
            .get(merged_parent_branch)
            .map(|pr| pr.head_oid.clone())
            .unwrap_or_default(),
        commits_ahead: 0,
        pr_number: merged_parent_pr,
        pr_url: pr_by_head
            .get(merged_parent_branch)
            .map(|pr| pr.url.clone()),
        pr_state: StackPrState::Merged,
        title: pr_by_head
            .get(merged_parent_branch)
            .map(|pr| pr.title.clone())
            .unwrap_or_else(|| merged_parent_branch.to_string()),
    });

    let mut queue: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    queue.push_back(merged_parent_branch.to_string());

    while let Some(parent) = queue.pop_front() {
        let Some(children) = children_map.get(&parent) else {
            continue;
        };
        for child in children {
            if !visited.insert(child.clone()) {
                continue;
            }
            let pr = pr_by_head.get(child.as_str()).copied();
            let pr_state = pr
                .map(|p| StackPrState::from_pr(&p.state, p.is_draft))
                .unwrap_or(StackPrState::Open);
            if matches!(pr_state, StackPrState::Merged | StackPrState::Closed) {
                continue;
            }
            let fork_point = all_edges
                .get(child)
                .and_then(|(_, base_oid)| base_oid.clone());
            let onto = if parent == merged_parent_branch {
                target_base.to_string()
            } else {
                parent.clone()
            };
            restack_steps.push(StackRestackStep {
                branch: child.clone(),
                onto,
                fork_point,
            });
            ordered_entries.push(StackBranchEntry {
                branch: child.clone(),
                parent_branch: parent.clone(),
                tip_oid: pr.map(|p| p.head_oid.clone()).unwrap_or_default(),
                commits_ahead: 1,
                pr_number: pr
                    .map(|p| p.number)
                    .or_else(|| link_by_branch.get(child.as_str()).and_then(|l| l.pr_number)),
                pr_url: pr.map(|p| p.url.clone()),
                pr_state,
                title: pr.map(|p| p.title.clone()).unwrap_or_else(|| child.clone()),
            });
            queue.push_back(child.clone());
        }
    }

    let retarget_actions =
        plan_retarget_on_parent_merge(&ordered_entries, merged_parent_branch, stack_root_base);
    let push_entries: Vec<StackBranchEntry> = ordered_entries
        .iter()
        .filter(|e| e.branch != merged_parent_branch)
        .cloned()
        .collect();
    let push_plan = build_force_with_lease_push_plan(remote, &push_entries, remote_oids)?;

    Ok(StackRecoveryPlan {
        repo_path: repo_path.to_string(),
        remote: remote.to_string(),
        root_base: target_base.to_string(),
        merged_parent_branch: merged_parent_branch.to_string(),
        merged_parent_pr,
        restack_steps,
        push_plan,
        retarget_actions,
    })
}

fn sanitize_md_cell(text: &str) -> String {
    text.replace('|', "\\|").replace(['\r', '\n'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::path::Path;
    use std::process::Command;

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        crate::test_support::pin_git(&mut cmd);
        let out = cmd
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "GitPulse Test")
            .env("GIT_AUTHOR_EMAIL", "gitpulse@example.test")
            .env("GIT_COMMITTER_NAME", "GitPulse Test")
            .env("GIT_COMMITTER_EMAIL", "gitpulse@example.test")
            .output_locked()
            .expect("git command should execute");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn computes_ordered_stack_from_real_repo_and_builds_safe_push_plan() {
        let dir = tempfile::tempdir().expect("temp repo");
        let path = dir.path();
        run_git(path, &["init", "-b", "main"]);
        crate::test_support::trust_repo(path);

        std::fs::write(path.join("a.txt"), "base\n").unwrap();
        run_git(path, &["add", "a.txt"]);
        run_git(path, &["commit", "-m", "chore: root"]);

        run_git(path, &["checkout", "-b", "stack/1-schema"]);
        std::fs::write(path.join("a.txt"), "step1\n").unwrap();
        run_git(path, &["add", "a.txt"]);
        run_git(path, &["commit", "-m", "feat: add schema"]);

        run_git(path, &["checkout", "-b", "stack/2-api"]);
        std::fs::write(path.join("a.txt"), "step2\n").unwrap();
        run_git(path, &["add", "a.txt"]);
        run_git(path, &["commit", "-m", "feat: add api"]);

        run_git(path, &["checkout", "-b", "stack/3-ui"]);
        std::fs::write(path.join("a.txt"), "step3\n").unwrap();
        run_git(path, &["add", "a.txt"]);
        run_git(path, &["commit", "-m", "feat: add ui"]);

        let plan =
            compute_branch_stack(path.to_str().unwrap(), "main", "stack/3-ui", "origin").unwrap();
        let names: Vec<&str> = plan.entries.iter().map(|e| e.branch.as_str()).collect();
        let parents: Vec<&str> = plan
            .entries
            .iter()
            .map(|e| e.parent_branch.as_str())
            .collect();
        assert_eq!(names, vec!["stack/1-schema", "stack/2-api", "stack/3-ui"]);
        assert_eq!(parents, vec!["main", "stack/1-schema", "stack/2-api"]);
        assert_eq!(plan.push_plan.len(), 3);
        for step in &plan.push_plan {
            assert!(step
                .git_args
                .iter()
                .any(|a| a.starts_with("--force-with-lease=")));
            assert!(!step.git_args.iter().any(|a| a == "--force" || a == "-f"));
        }
        assert!(plan.markdown_table.contains(STACK_MARKER_START));
        assert!(plan.markdown_table.contains(STACK_MARKER_END));
        assert!(plan.markdown_table.contains("1/3"));
        assert!(plan.markdown_table.contains("3/3"));
    }

    #[test]
    fn upserts_markdown_table_idempotently_and_retargets_on_parent_merge() {
        let entries = vec![
            StackBranchEntry {
                branch: "feat/part-1".to_string(),
                parent_branch: "main".to_string(),
                tip_oid: "1111111111111111111111111111111111111111".to_string(),
                commits_ahead: 1,
                pr_number: Some(101),
                pr_url: Some("https://github.com/acme/app/pull/101".to_string()),
                pr_state: StackPrState::Merged,
                title: "Part 1".to_string(),
            },
            StackBranchEntry {
                branch: "feat/part-2".to_string(),
                parent_branch: "feat/part-1".to_string(),
                tip_oid: "2222222222222222222222222222222222222222".to_string(),
                commits_ahead: 2,
                pr_number: Some(102),
                pr_url: Some("https://github.com/acme/app/pull/102".to_string()),
                pr_state: StackPrState::Open,
                title: "Part 2".to_string(),
            },
        ];

        let table1 = render_stack_markdown_table(&entries, Some("feat/part-2"));
        let body = upsert_stack_table_in_body("Summary of changes", &table1);
        let body2 = upsert_stack_table_in_body(&body, &table1);
        assert_eq!(body, body2);
        assert_eq!(body2.matches(STACK_MARKER_START).count(), 1);

        let retargets = plan_retarget_on_parent_merge(&entries, "feat/part-1", "main");
        assert_eq!(retargets.len(), 1);
        assert_eq!(retargets[0].pr_number, Some(102));
        assert_eq!(retargets[0].old_base, "feat/part-1");
        assert_eq!(retargets[0].new_base, "main");
    }

    #[test]
    fn drifted_stack_recovery_survives_upstream_squash_merge() {
        let parent_old_oid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
        let child_remote_oid = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string();
        let grandchild_remote_oid = "cccccccccccccccccccccccccccccccccccccccc".to_string();

        let links = vec![
            PersistedStackLink {
                repo_path: "/tmp/waylode-core".into(),
                branch: "feat/auth-core".into(),
                parent_branch: "main".into(),
                base_oid: Some("0000000000000000000000000000000000000001".into()),
                pr_number: Some(412),
                updated_at_ms: 1_700_000_000_000,
            },
            PersistedStackLink {
                repo_path: "/tmp/waylode-core".into(),
                branch: "feat/auth-refresh".into(),
                parent_branch: "feat/auth-core".into(),
                base_oid: Some(parent_old_oid.clone()),
                pr_number: Some(413),
                updated_at_ms: 1_700_000_000_000,
            },
            PersistedStackLink {
                repo_path: "/tmp/waylode-core".into(),
                branch: "feat/auth-webhook".into(),
                parent_branch: "feat/auth-refresh".into(),
                base_oid: Some(child_remote_oid.clone()),
                pr_number: Some(414),
                updated_at_ms: 1_700_000_000_000,
            },
        ];

        let prs = vec![
            InboxPullRequest {
                repo_path: "/tmp/waylode-core".into(),
                repo_slug: "org/waylode-core".into(),
                number: 412,
                title: "feat(auth): core token store".into(),
                state: "MERGED".into(),
                author: "elena".into(),
                requested_reviewers: vec![],
                assignees: vec![],
                mentions_me: false,
                base_ref: "main".into(),
                head_ref: "feat/auth-core".into(),
                head_oid: parent_old_oid,
                url: "https://github.com/org/waylode-core/pull/412".into(),
                is_draft: false,
                review_decision: "APPROVED".into(),
                ci_status: "success".into(),
                additions: 120,
                deletions: 10,
                changed_files: 4,
                created_at: "2026-12-14T10:00:00Z".into(),
                updated_at: "2026-12-15T10:00:00Z".into(),
                synced_at_ms: 1_700_000_000_000,
            },
            InboxPullRequest {
                repo_path: "/tmp/waylode-core".into(),
                repo_slug: "org/waylode-core".into(),
                number: 413,
                title: "feat(auth): background refresh token scheduler".into(),
                state: "OPEN".into(),
                author: "elena".into(),
                requested_reviewers: vec!["me".into()],
                assignees: vec![],
                mentions_me: false,
                base_ref: "feat/auth-core".into(),
                head_ref: "feat/auth-refresh".into(),
                head_oid: child_remote_oid.clone(),
                url: "https://github.com/org/waylode-core/pull/413".into(),
                is_draft: false,
                review_decision: "REVIEW_REQUIRED".into(),
                ci_status: "success".into(),
                additions: 142,
                deletions: 28,
                changed_files: 6,
                created_at: "2026-12-14T11:00:00Z".into(),
                updated_at: "2026-12-15T11:00:00Z".into(),
                synced_at_ms: 1_700_000_000_000,
            },
            InboxPullRequest {
                repo_path: "/tmp/waylode-core".into(),
                repo_slug: "org/waylode-core".into(),
                number: 414,
                title: "feat(auth): session revocation webhook".into(),
                state: "OPEN".into(),
                author: "elena".into(),
                requested_reviewers: vec!["me".into()],
                assignees: vec![],
                mentions_me: false,
                base_ref: "feat/auth-refresh".into(),
                head_ref: "feat/auth-webhook".into(),
                head_oid: grandchild_remote_oid.clone(),
                url: "https://github.com/org/waylode-core/pull/414".into(),
                is_draft: false,
                review_decision: "REVIEW_REQUIRED".into(),
                ci_status: "success".into(),
                additions: 64,
                deletions: 12,
                changed_files: 3,
                created_at: "2026-12-14T12:00:00Z".into(),
                updated_at: "2026-12-15T12:00:00Z".into(),
                synced_at_ms: 1_700_000_000_000,
            },
        ];

        let mut remote_oids = HashMap::new();
        remote_oids.insert("feat/auth-refresh".into(), child_remote_oid.clone());
        remote_oids.insert("feat/auth-webhook".into(), grandchild_remote_oid.clone());

        let recovery = plan_drifted_stack_recovery(
            "/tmp/waylode-core",
            "origin",
            "main",
            "feat/auth-core",
            &links,
            &prs,
            &remote_oids,
        )
        .expect("recovery plan should build");

        assert_eq!(recovery.merged_parent_pr, Some(412));
        assert_eq!(recovery.root_base, "main");
        assert_eq!(recovery.restack_steps.len(), 2);
        assert_eq!(recovery.restack_steps[0].branch, "feat/auth-refresh");
        assert_eq!(recovery.restack_steps[0].onto, "main");
        assert_eq!(recovery.restack_steps[1].branch, "feat/auth-webhook");
        assert_eq!(recovery.restack_steps[1].onto, "feat/auth-refresh");

        assert_eq!(recovery.retarget_actions.len(), 1);
        assert_eq!(recovery.retarget_actions[0].pr_number, Some(413));
        assert_eq!(recovery.retarget_actions[0].old_base, "feat/auth-core");
        assert_eq!(recovery.retarget_actions[0].new_base, "main");

        assert_eq!(recovery.push_plan.len(), 2);
        assert!(recovery.push_plan[0].git_args.contains(&format!(
            "--force-with-lease=refs/heads/feat/auth-refresh:{child_remote_oid}"
        )));
        assert!(recovery.push_plan[1].git_args.contains(&format!(
            "--force-with-lease=refs/heads/feat/auth-webhook:{grandchild_remote_oid}"
        )));
    }
}
