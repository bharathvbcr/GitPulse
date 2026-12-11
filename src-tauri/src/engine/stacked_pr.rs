//! Stacked PR computation, deterministic Markdown stack tables, safe `--force-with-lease`
//! push plans, base-ref chaining, and automatic child PR retargeting when a parent merges.

use crate::engine::git_cli::{git_text, validate_repo};
use crate::engine::git_writer::{validate_oid, validate_ref_name};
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

    // Collect remote tracking OIDs for safe `--force-with-lease=<branch>:<expected_oid>`.
    let remote_prefix = format!("refs/remotes/{remote}/");
    let remote_refs = git_text(
        &repo,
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
/// lease explicitly as `--force-with-lease=<branch>:<expected_oid>`.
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
}
