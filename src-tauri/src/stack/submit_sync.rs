//! Unified Rust stack submit and post-merge sync orchestration engine.
//!
//! Shared by desktop Tauri IPC commands (`commands::forge`) and MCP tools
//! (`waylode_stack_submit`, `waylode_stack_sync`) so UI and agents produce
//! identical plans, policy verdicts, force-with-lease pushes, two-pass stack
//! navigation table backfills, and post-merge retarget/restack actions across
//! GitHub, GitLab, and Bitbucket.

use crate::engine::git_cli::{git_text, validate_repo};
use crate::engine::git_writer::{repo_mutation_lock, SecretPolicy};
use crate::engine::{BranchInfo, GitReader, GitWriter};
use crate::github::forge::{
    bitbucket::BitbucketProvider, discover_forge_remote, gitlab::GitLabProvider, CreatePrParams,
    ForgeKind, ForgeProvider, ForgePullRequest, ForgeRepoRef, GitHubForgeProvider, UpdatePrParams,
};
use crate::github::{pr_action_argv, run_pr_action, GitHubRepoRef, PrAction};
use crate::ipc_error::{CommandError, IpcErrorKind};
use crate::stack::{StackTreeEngine, StackedBranchNode};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

/// Opening marker for the Waylode stack navigation table inside a PR body.
pub const STACK_NAV_START: &str = "<!-- waylode:stack-nav:start -->";
/// Closing marker for the Waylode stack navigation table inside a PR body.
pub const STACK_NAV_END: &str = "<!-- waylode:stack-nav:end -->";

/// Action needed for a branch's pull request during stack submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StackPrSyncAction {
    Create,
    UpdateBase,
    InSync,
}

/// Compact pull-request reference used in stack submit/sync plans and results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackPrRef {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub head_ref: String,
    pub base_ref: String,
    pub url: String,
    pub is_draft: bool,
}

impl From<&ForgePullRequest> for StackPrRef {
    fn from(pr: &ForgePullRequest) -> Self {
        Self {
            number: pr.number,
            title: pr.title.clone(),
            state: pr.state.clone(),
            head_ref: pr.head_ref.clone(),
            base_ref: pr.base_ref.clone(),
            url: pr.url.clone(),
            is_draft: pr.is_draft,
        }
    }
}

/// Planned push and PR action for one branch in a stack submission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackSubmitPlanItem {
    pub branch: String,
    pub base_branch: String,
    pub depth: usize,
    pub commit_count_ahead: usize,
    pub existing_pr: Option<StackPrRef>,
    pub action: StackPrSyncAction,
    pub needs_push: bool,
    /// True when the local branch diverged from its upstream (`behind_count > 0`)
    /// and must be pushed with `--force-with-lease --force-if-includes`.
    pub force_push: bool,
    pub suggested_title: String,
}

/// Deterministic plan produced by [`plan_stack_submit`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackSubmitPlan {
    pub root_branch: String,
    pub forge_kind: Option<ForgeKind>,
    pub items: Vec<StackSubmitPlanItem>,
    pub warnings: Vec<String>,
}

/// Options controlling stack submission execution.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackSubmitOptions {
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default = "default_true")]
    pub push_before_create: bool,
    #[serde(default)]
    pub titles: HashMap<String, String>,
    /// Explicit human override after a secret-scan refusal. MCP always forces `false`.
    #[serde(default)]
    pub allow_secrets: bool,
}

fn default_true() -> bool {
    true
}

/// One completed step recorded in a submit or sync receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackCompletedStep {
    pub kind: String,
    pub branch: String,
    pub detail: String,
}

/// Streaming progress event emitted during stack submit or sync execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackStepProgress {
    pub phase: String,
    pub branch: Option<String>,
    pub message: String,
    pub completed: usize,
    pub total: usize,
}

/// Structured execution receipt (including partial-completion state) for stack submit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackSubmitResult {
    pub ok: bool,
    pub root_branch: String,
    pub pushed_count: usize,
    pub created_count: usize,
    pub retargeted_count: usize,
    pub backfilled_count: usize,
    pub completed_steps: Vec<StackCompletedStep>,
    pub pr_links: HashMap<String, StackPrRef>,
    pub failed_branch: Option<String>,
    pub error: Option<String>,
    pub secret_scan_blocked: bool,
}

/// Planned base-branch retarget when a parent PR has merged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackRetargetStep {
    pub branch: String,
    pub pr_number: Option<u64>,
    pub old_base: String,
    pub new_base: String,
    pub reason: String,
}

/// Planned local restack step for a descendant branch after a parent merge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackRestackStep {
    pub branch: String,
    pub onto: String,
}

/// Planned safe force-with-lease push step during post-merge sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackPushStep {
    pub branch: String,
    pub force_push: bool,
}

/// Deterministic post-merge synchronization plan produced by [`plan_stack_sync`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackSyncPlan {
    pub root_branch: String,
    pub forge_kind: Option<ForgeKind>,
    pub merged_branches: Vec<String>,
    pub retargets: Vec<StackRetargetStep>,
    pub restacks: Vec<StackRestackStep>,
    pub pushes: Vec<StackPushStep>,
    pub table_refreshes: Vec<StackPrRef>,
    pub warnings: Vec<String>,
}

/// Options controlling post-merge stack synchronization.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackSyncOptions {
    #[serde(default)]
    pub branch: Option<String>,
    /// Explicit human override after a secret-scan refusal. MCP always forces `false`.
    #[serde(default)]
    pub allow_secrets: bool,
}

/// Structured execution receipt (including partial-completion state) for post-merge sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackSyncResult {
    pub ok: bool,
    pub root_branch: String,
    pub merged_branches: Vec<String>,
    pub retargeted_count: usize,
    pub restacked_count: usize,
    pub pushed_count: usize,
    pub backfilled_count: usize,
    pub completed_steps: Vec<StackCompletedStep>,
    pub failed_branch: Option<String>,
    pub error: Option<String>,
    pub secret_scan_blocked: bool,
}

/// Command gate callback matching `harness::guard_command` / `commands::policy::guard`.
pub type GateFn<'a> = &'a dyn Fn(&str, &[&str]) -> Result<(), CommandError>;

/// Forge client abstraction used by the stack engine (injectable for tests).
pub trait StackForgeClient {
    fn kind(&self) -> ForgeKind;
    fn list_open_prs(&self) -> Result<Vec<ForgePullRequest>, CommandError>;
    fn list_merged_prs(&self) -> Result<Vec<ForgePullRequest>, CommandError>;
    fn create_pr(
        &self,
        params: &CreatePrParams,
        gate: GateFn<'_>,
    ) -> Result<ForgePullRequest, CommandError>;
    fn update_pr(
        &self,
        pr_number: u64,
        params: &UpdatePrParams,
        gate: GateFn<'_>,
    ) -> Result<ForgePullRequest, CommandError>;
    fn get_pr_body(&self, pr_number: u64) -> Result<String, CommandError>;
}

/// Production [`StackForgeClient`] backed by GitHub (`gh` CLI), GitLab, or Bitbucket.
pub struct LiveForgeClient {
    repo_path: String,
    remote: ForgeRepoRef,
}

impl LiveForgeClient {
    pub fn discover(repo_path: &str) -> Result<Option<Self>, CommandError> {
        let Some(remote) = discover_forge_remote(repo_path)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            repo_path: repo_path.to_string(),
            remote,
        }))
    }

    fn gh_ref(&self) -> GitHubRepoRef {
        GitHubRepoRef {
            host: self.remote.host.clone(),
            owner: self.remote.owner.clone(),
            name: self.remote.name.clone(),
        }
    }

    fn provider(&self) -> Box<dyn ForgeProvider> {
        match self.remote.kind {
            ForgeKind::GitHub => Box::new(GitHubForgeProvider::new(self.repo_path.clone())),
            ForgeKind::GitLab => Box::new(GitLabProvider::new()),
            ForgeKind::Bitbucket => Box::new(BitbucketProvider::new()),
        }
    }
}

impl StackForgeClient for LiveForgeClient {
    fn kind(&self) -> ForgeKind {
        self.remote.kind
    }

    fn list_open_prs(&self) -> Result<Vec<ForgePullRequest>, CommandError> {
        self.provider().list_pull_requests(&self.remote)
    }

    fn list_merged_prs(&self) -> Result<Vec<ForgePullRequest>, CommandError> {
        self.provider().list_merged_pull_requests(&self.remote)
    }

    fn create_pr(
        &self,
        params: &CreatePrParams,
        gate: GateFn<'_>,
    ) -> Result<ForgePullRequest, CommandError> {
        match self.remote.kind {
            ForgeKind::GitHub => {
                let gh_remote = self.gh_ref();
                let action = PrAction::Create {
                    title: params.title.clone(),
                    body: params.body.clone(),
                    base: params.base.clone(),
                    draft: params.draft,
                };
                let argv = pr_action_argv(&gh_remote, &action, Some(&params.head))?;
                let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                gate(&self.repo_path, &refs)?;
                let stdout = run_pr_action(&self.repo_path, &argv)?;
                if let Some((number, url)) = GitHubForgeProvider::parse_pr_number_from_url(&stdout)
                {
                    return Ok(ForgePullRequest {
                        number,
                        title: params.title.clone(),
                        state: "OPEN".to_string(),
                        head_ref: params.head.clone(),
                        base_ref: params.base.clone(),
                        url,
                        is_draft: params.draft,
                        ci_status: String::new(),
                        created_at: String::new(),
                        updated_at: String::new(),
                        author: String::new(),
                    });
                }
                let open = self.list_open_prs()?;
                open.into_iter()
                    .find(|pr| pr.head_ref == params.head)
                    .ok_or_else(|| {
                        CommandError::from(format!(
                            "Created pull request for '{}' but could not resolve its PR number",
                            params.head
                        ))
                    })
            }
            ForgeKind::GitLab | ForgeKind::Bitbucket => {
                let kind_label = match self.remote.kind {
                    ForgeKind::GitLab => "gitlab",
                    ForgeKind::Bitbucket => "bitbucket",
                    ForgeKind::GitHub => unreachable!(),
                };
                let slug = self.remote.slug();
                let argv = [
                    "forge",
                    kind_label,
                    "pr-create",
                    slug.as_str(),
                    params.head.as_str(),
                    params.base.as_str(),
                ];
                gate(&self.repo_path, &argv)?;
                self.provider().create_pull_request(&self.remote, params)
            }
        }
    }

    fn update_pr(
        &self,
        pr_number: u64,
        params: &UpdatePrParams,
        gate: GateFn<'_>,
    ) -> Result<ForgePullRequest, CommandError> {
        match self.remote.kind {
            ForgeKind::GitHub => {
                let gh_remote = self.gh_ref();
                let action = PrAction::Edit {
                    number: pr_number,
                    base: params.base.clone(),
                    body: params.body.clone(),
                    title: params.title.clone(),
                };
                let argv = pr_action_argv(&gh_remote, &action, None)?;
                let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                gate(&self.repo_path, &refs)?;
                let _ = run_pr_action(&self.repo_path, &argv)?;
                Ok(ForgePullRequest {
                    number: pr_number,
                    title: params.title.clone().unwrap_or_default(),
                    state: "OPEN".to_string(),
                    head_ref: String::new(),
                    base_ref: params.base.clone().unwrap_or_default(),
                    url: format!("{}/pull/{pr_number}", self.remote.html_url()),
                    is_draft: false,
                    ci_status: String::new(),
                    created_at: String::new(),
                    updated_at: String::new(),
                    author: String::new(),
                })
            }
            ForgeKind::GitLab | ForgeKind::Bitbucket => {
                let kind_label = match self.remote.kind {
                    ForgeKind::GitLab => "gitlab",
                    ForgeKind::Bitbucket => "bitbucket",
                    ForgeKind::GitHub => unreachable!(),
                };
                let slug = self.remote.slug();
                let pr_num_str = pr_number.to_string();
                let argv = [
                    "forge",
                    kind_label,
                    "pr-edit",
                    slug.as_str(),
                    pr_num_str.as_str(),
                ];
                gate(&self.repo_path, &argv)?;
                self.provider()
                    .update_pull_request(&self.remote, pr_number, params)
            }
        }
    }

    fn get_pr_body(&self, pr_number: u64) -> Result<String, CommandError> {
        self.provider()
            .get_pull_request_body(&self.remote, pr_number)
    }
}

/// Humanizes a branch name into a default pull request title (e.g. `feat/oauth-login` -> `Oauth login`).
pub fn humanize_branch_title(branch: &str) -> String {
    let leaf = branch.rsplit('/').next().unwrap_or(branch);
    let spaced = leaf
        .split(['-', '_'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => branch.to_string(),
    }
}

/// Renders the Markdown stack navigation table wrapped in Waylode's marker protocol.
pub fn build_stack_navigation_table(
    root_branch: &str,
    items: &[StackSubmitPlanItem],
    current_branch: &str,
    pr_links_by_branch: &HashMap<String, StackPrRef>,
) -> String {
    let mut lines = vec![
        STACK_NAV_START.to_string(),
        format!("**Stack** (base: `{root_branch}`):"),
        String::new(),
        "| # | Branch | Base | PR |".to_string(),
        "| --- | --- | --- | --- |".to_string(),
    ];
    for item in items {
        let marker = if item.branch == current_branch {
            "**→** "
        } else {
            ""
        };
        let linked = pr_links_by_branch
            .get(&item.branch)
            .or(item.existing_pr.as_ref());
        let pr_cell = match linked {
            Some(pr) if pr.number > 0 => {
                if !pr.url.is_empty() {
                    format!("[#{}]({})", pr.number, pr.url)
                } else {
                    format!("#{}", pr.number)
                }
            }
            _ if item.branch == current_branch => "_this PR_".to_string(),
            _ => "_pending_".to_string(),
        };
        lines.push(format!(
            "| {} | {}`{}` | `{}` | {} |",
            item.depth, marker, item.branch, item.base_branch, pr_cell
        ));
    }
    lines.push(STACK_NAV_END.to_string());
    lines.join("\n")
}

/// Idempotently inserts or replaces the `waylode:stack-nav` block inside a PR body,
/// preserving all user-authored text before and after the marker block.
pub fn upsert_stack_navigation_body(existing_body: &str, nav_block: &str) -> String {
    let trimmed = existing_body.trim();
    if let Some(start_idx) = trimmed.find(STACK_NAV_START) {
        if let Some(rel_end) = trimmed[start_idx..].find(STACK_NAV_END) {
            let end_idx = start_idx + rel_end + STACK_NAV_END.len();
            let before = trimmed[..start_idx].trim_end();
            let after = trimmed[end_idx..].trim_start();
            let mut parts = Vec::with_capacity(3);
            if !before.is_empty() {
                parts.push(before);
            }
            parts.push(nav_block);
            if !after.is_empty() {
                parts.push(after);
            }
            return parts.join("\n\n");
        }
    }
    if trimmed.is_empty() {
        nav_block.to_string()
    } else {
        format!("{trimmed}\n\n{nav_block}")
    }
}

/// Loads local branches, default branch, and `StackTreeEngine` hierarchy for a repository.
fn load_local_stack_state(
    repo_path: &str,
) -> Result<(Vec<BranchInfo>, String, Vec<StackedBranchNode>), CommandError> {
    let repo = validate_repo(repo_path)?;
    let branches = GitReader::list_branches(repo_path)?;
    let locals: Vec<BranchInfo> = branches.into_iter().filter(|b| !b.is_remote).collect();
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

    let mut persisted_meta = crate::engine::git_reader::config_snapshot(&repo)
        .map(|cfg| crate::stack::parse_stack_metadata_from_config(&cfg))
        .unwrap_or_default();
    if let Ok(json_meta) = GitWriter::read_stack_metadata(&repo) {
        persisted_meta.extend(json_meta);
    }

    let nodes = StackTreeEngine::build_stack_hierarchy_with_metadata(
        &branch_tips,
        &commit_parents,
        &default_branch,
        &persisted_meta,
    );

    Ok((locals, default_branch, nodes))
}

/// Computes a deterministic ordered branch chain (`root <- b1 <- b2 <- ...`)
/// from stack nodes.
fn ordered_stack_nodes<'a>(
    nodes: &'a [StackedBranchNode],
    default_branch: &str,
    target_branch: Option<&str>,
) -> Vec<&'a StackedBranchNode> {
    let by_name: HashMap<&str, &StackedBranchNode> =
        nodes.iter().map(|n| (n.branch_name.as_str(), n)).collect();

    if let Some(target) = target_branch.map(str::trim).filter(|s| !s.is_empty()) {
        if by_name.contains_key(target) {
            let mut chain = Vec::new();
            let mut seen = HashSet::new();
            let mut cur = by_name.get(target).copied();
            while let Some(node) = cur {
                if !seen.insert(node.branch_name.as_str()) {
                    break;
                }
                if node.parent_branch_name.is_some() || node.branch_name != default_branch {
                    chain.push(node);
                }
                cur = node
                    .parent_branch_name
                    .as_deref()
                    .and_then(|p| by_name.get(p).copied());
            }
            chain.reverse();
            // Also include any descendants of `target` in topological BFS order so
            // syncing or submitting a parent includes its children.
            let mut visited: HashSet<&str> = chain.iter().map(|n| n.branch_name.as_str()).collect();
            let mut queue: VecDeque<&StackedBranchNode> = VecDeque::new();
            if let Some(t_node) = by_name.get(target).copied() {
                for child_name in &t_node.child_branch_names {
                    if let Some(child) = by_name.get(child_name.as_str()).copied() {
                        if visited.insert(child.branch_name.as_str()) {
                            queue.push_back(child);
                        }
                    }
                }
            }
            while let Some(node) = queue.pop_front() {
                chain.push(node);
                for child_name in &node.child_branch_names {
                    if let Some(child) = by_name.get(child_name.as_str()).copied() {
                        if visited.insert(child.branch_name.as_str()) {
                            queue.push_back(child);
                        }
                    }
                }
            }
            return chain;
        }
    }

    // Topological BFS from roots so parents always precede children.
    let mut ordered = Vec::new();
    let mut visited = HashSet::new();
    let mut queue: VecDeque<&StackedBranchNode> = nodes
        .iter()
        .filter(|n| {
            n.parent_branch_name
                .as_deref()
                .is_none_or(|p| !by_name.contains_key(p))
        })
        .collect();

    while let Some(node) = queue.pop_front() {
        if !visited.insert(node.branch_name.as_str()) {
            continue;
        }
        if node.parent_branch_name.is_some() || node.branch_name != default_branch {
            ordered.push(node);
        }
        for child_name in &node.child_branch_names {
            if let Some(child) = by_name.get(child_name.as_str()).copied() {
                if !visited.contains(child.branch_name.as_str()) {
                    queue.push_back(child);
                }
            }
        }
    }
    ordered
}

/// Pure deterministic planner for stack submission from pre-loaded state.
pub fn plan_stack_submit_from_state(
    nodes: &[StackedBranchNode],
    default_branch: &str,
    branches: &[BranchInfo],
    open_prs: &[ForgePullRequest],
    target_branch: Option<&str>,
    forge_kind: Option<ForgeKind>,
    warnings: Vec<String>,
) -> StackSubmitPlan {
    let ordered = ordered_stack_nodes(nodes, default_branch, target_branch);
    let branch_by_name: HashMap<&str, &BranchInfo> =
        branches.iter().map(|b| (b.name.as_str(), b)).collect();
    let pr_by_head: HashMap<&str, &ForgePullRequest> = open_prs
        .iter()
        .filter(|pr| pr.state.eq_ignore_ascii_case("OPEN"))
        .map(|pr| (pr.head_ref.as_str(), pr))
        .collect();

    let root_branch = ordered
        .first()
        .and_then(|n| n.parent_branch_name.clone())
        .unwrap_or_else(|| {
            if default_branch.is_empty() {
                "main".to_string()
            } else {
                default_branch.to_string()
            }
        });

    let items = ordered
        .into_iter()
        .enumerate()
        .map(|(idx, node)| {
            let base_branch = node
                .parent_branch_name
                .clone()
                .unwrap_or_else(|| root_branch.clone());
            let existing_pr = pr_by_head
                .get(node.branch_name.as_str())
                .copied()
                .map(StackPrRef::from);
            let info = branch_by_name.get(node.branch_name.as_str()).copied();
            let force_push = info.is_some_and(|b| b.behind_count > 0);
            let needs_push = info.is_none_or(|b| {
                b.upstream.is_none() || b.is_gone || b.ahead_count > 0 || b.behind_count > 0
            });
            let action = match &existing_pr {
                None => StackPrSyncAction::Create,
                Some(pr) if pr.base_ref != base_branch => StackPrSyncAction::UpdateBase,
                Some(_) => StackPrSyncAction::InSync,
            };
            let suggested_title = existing_pr
                .as_ref()
                .map(|pr| pr.title.clone())
                .unwrap_or_else(|| humanize_branch_title(&node.branch_name));
            StackSubmitPlanItem {
                branch: node.branch_name.clone(),
                base_branch,
                depth: idx + 1,
                commit_count_ahead: node.commit_count_ahead_of_parent,
                existing_pr,
                action,
                needs_push,
                force_push,
                suggested_title,
            }
        })
        .collect();

    StackSubmitPlan {
        root_branch,
        forge_kind,
        items,
        warnings,
    }
}

/// Pure deterministic planner for post-merge stack synchronization.
///
/// Modeled on `plan_retarget_on_parent_merge`: detects merged parent PRs in the
/// stack, retargets each live child PR to the nearest unmerged ancestor (or the
/// default branch), schedules local restacks in topological order, plans safe
/// `--force-with-lease --force-if-includes` pushes, and refreshes stack tables.
#[allow(clippy::too_many_arguments)]
pub fn plan_stack_sync_from_state(
    nodes: &[StackedBranchNode],
    default_branch: &str,
    branches: &[BranchInfo],
    open_prs: &[ForgePullRequest],
    merged_prs: &[ForgePullRequest],
    target_branch: Option<&str>,
    forge_kind: Option<ForgeKind>,
    warnings: Vec<String>,
) -> StackSyncPlan {
    let ordered = ordered_stack_nodes(nodes, default_branch, target_branch);
    let branch_by_name: HashMap<&str, &BranchInfo> =
        branches.iter().map(|b| (b.name.as_str(), b)).collect();
    let open_by_head: HashMap<&str, &ForgePullRequest> = open_prs
        .iter()
        .filter(|pr| pr.state.eq_ignore_ascii_case("OPEN"))
        .map(|pr| (pr.head_ref.as_str(), pr))
        .collect();
    let merged_heads: HashSet<&str> = merged_prs
        .iter()
        .filter(|pr| pr.state.eq_ignore_ascii_case("MERGED"))
        .map(|pr| pr.head_ref.as_str())
        .collect();

    let parent_of: HashMap<&str, &str> = nodes
        .iter()
        .filter_map(|n| {
            n.parent_branch_name
                .as_deref()
                .map(|p| (n.branch_name.as_str(), p))
        })
        .collect();

    let root_branch = ordered
        .first()
        .and_then(|n| n.parent_branch_name.clone())
        .unwrap_or_else(|| {
            if default_branch.is_empty() {
                "main".to_string()
            } else {
                default_branch.to_string()
            }
        });

    let merged_branches: Vec<String> = ordered
        .iter()
        .filter(|n| merged_heads.contains(n.branch_name.as_str()))
        .map(|n| n.branch_name.clone())
        .collect();

    let mut retargets = Vec::new();
    let mut restacks = Vec::new();
    let mut restacked_set: HashSet<String> = HashSet::new();
    let mut new_parent_by_branch: HashMap<String, String> = HashMap::new();

    for node in &ordered {
        if merged_heads.contains(node.branch_name.as_str()) {
            continue;
        }
        let Some(orig_parent) = node.parent_branch_name.as_deref() else {
            continue;
        };

        if merged_heads.contains(orig_parent) {
            // Walk up merged ancestors to find the nearest live grandparent or root_branch.
            let mut candidate = orig_parent;
            let mut guard_seen = HashSet::new();
            while merged_heads.contains(candidate) && guard_seen.insert(candidate) {
                candidate = parent_of.get(candidate).copied().unwrap_or(default_branch);
            }
            let new_base = candidate.to_string();
            let pr_number = open_by_head
                .get(node.branch_name.as_str())
                .map(|p| p.number);
            retargets.push(StackRetargetStep {
                branch: node.branch_name.clone(),
                pr_number,
                old_base: orig_parent.to_string(),
                new_base: new_base.clone(),
                reason: format!("Parent branch '{orig_parent}' merged into '{new_base}'"),
            });
            new_parent_by_branch.insert(node.branch_name.clone(), new_base.clone());
            restacks.push(StackRestackStep {
                branch: node.branch_name.clone(),
                onto: new_base,
            });
            restacked_set.insert(node.branch_name.clone());
        } else if restacked_set.contains(orig_parent) {
            // Descendant of a restacked branch must also be restacked onto its updated parent.
            restacks.push(StackRestackStep {
                branch: node.branch_name.clone(),
                onto: orig_parent.to_string(),
            });
            restacked_set.insert(node.branch_name.clone());
        } else if let Some(open_pr) = open_by_head.get(node.branch_name.as_str()) {
            // Even without a merged parent, catch base drift on open PRs.
            if open_pr.base_ref != orig_parent {
                retargets.push(StackRetargetStep {
                    branch: node.branch_name.clone(),
                    pr_number: Some(open_pr.number),
                    old_base: open_pr.base_ref.clone(),
                    new_base: orig_parent.to_string(),
                    reason: format!(
                        "PR #{} base '{}' differs from stack parent '{}'",
                        open_pr.number, open_pr.base_ref, orig_parent
                    ),
                });
            }
        }
    }

    let mut pushes = Vec::new();
    for node in &ordered {
        if merged_heads.contains(node.branch_name.as_str()) {
            continue;
        }
        let info = branch_by_name.get(node.branch_name.as_str()).copied();
        let was_restacked = restacked_set.contains(&node.branch_name);
        let diverged = info.is_some_and(|b| b.behind_count > 0);
        let needs_push = was_restacked
            || info.is_none_or(|b| {
                b.upstream.is_none() || b.is_gone || b.ahead_count > 0 || b.behind_count > 0
            });
        if needs_push {
            pushes.push(StackPushStep {
                branch: node.branch_name.clone(),
                force_push: was_restacked || diverged,
            });
        }
    }

    let table_refreshes: Vec<StackPrRef> = ordered
        .iter()
        .filter(|n| !merged_heads.contains(n.branch_name.as_str()))
        .filter_map(|n| open_by_head.get(n.branch_name.as_str()).copied())
        .map(|pr| {
            let mut r = StackPrRef::from(pr);
            if let Some(updated_base) = new_parent_by_branch.get(&r.head_ref) {
                r.base_ref = updated_base.clone();
            }
            r
        })
        .collect();

    StackSyncPlan {
        root_branch,
        forge_kind,
        merged_branches,
        retargets,
        restacks,
        pushes,
        table_refreshes,
        warnings,
    }
}

/// Computes a stack submit plan for a live repository.
pub fn plan_stack_submit(
    repo_path: &str,
    branch: Option<&str>,
) -> Result<StackSubmitPlan, CommandError> {
    let (locals, default_branch, nodes) = load_local_stack_state(repo_path)?;
    let mut warnings = Vec::new();
    let (forge_kind, open_prs) = match LiveForgeClient::discover(repo_path)? {
        Some(client) => {
            let kind = client.kind();
            match client.list_open_prs() {
                Ok(prs) => (Some(kind), prs),
                Err(err) => {
                    warnings.push(format!(
                        "Could not fetch open {} PRs: {}",
                        kind.label(),
                        err.into_message()
                    ));
                    (Some(kind), Vec::new())
                }
            }
        }
        None => {
            warnings.push("No GitHub, GitLab, or Bitbucket remote configured.".to_string());
            (None, Vec::new())
        }
    };
    Ok(plan_stack_submit_from_state(
        &nodes,
        &default_branch,
        &locals,
        &open_prs,
        branch,
        forge_kind,
        warnings,
    ))
}

/// Computes a post-merge stack sync plan for a live repository.
pub fn plan_stack_sync(
    repo_path: &str,
    branch: Option<&str>,
) -> Result<StackSyncPlan, CommandError> {
    let (locals, default_branch, nodes) = load_local_stack_state(repo_path)?;
    let mut warnings = Vec::new();
    let (forge_kind, open_prs, merged_prs) = match LiveForgeClient::discover(repo_path)? {
        Some(client) => {
            let kind = client.kind();
            let open = match client.list_open_prs() {
                Ok(prs) => prs,
                Err(err) => {
                    warnings.push(format!(
                        "Could not fetch open {} PRs: {}",
                        kind.label(),
                        err.into_message()
                    ));
                    Vec::new()
                }
            };
            let merged = match client.list_merged_prs() {
                Ok(prs) => prs,
                Err(err) => {
                    warnings.push(format!(
                        "Could not fetch merged {} PRs: {}",
                        kind.label(),
                        err.into_message()
                    ));
                    Vec::new()
                }
            };
            (Some(kind), open, merged)
        }
        None => {
            warnings.push("No GitHub, GitLab, or Bitbucket remote configured.".to_string());
            (None, Vec::new(), Vec::new())
        }
    };
    Ok(plan_stack_sync_from_state(
        &nodes,
        &default_branch,
        &locals,
        &open_prs,
        &merged_prs,
        branch,
        forge_kind,
        warnings,
    ))
}

/// Executes a planned git push through `GitWriter::plan_push`, `gate`, and
/// `GitWriter::push_planned_with_policy`.
fn execute_guarded_push(
    repo_path: &str,
    branch: &str,
    force: bool,
    secrets: SecretPolicy,
    gate: GateFn<'_>,
) -> Result<String, CommandError> {
    let args = GitWriter::plan_push(repo_path, None, Some(branch), force)?;
    let mut full_argv: Vec<&str> = Vec::with_capacity(args.len() + 1);
    full_argv.push("git");
    for arg in &args {
        full_argv.push(arg.as_str());
    }
    gate(repo_path, &full_argv)?;
    GitWriter::push_planned_with_policy(repo_path, &args, secrets)
}

/// Executes stack submission using a provided [`StackForgeClient`] (used by both
/// production callers and unit tests).
pub fn execute_stack_submit_with_forge(
    repo_path: &str,
    options: &StackSubmitOptions,
    forge: &dyn StackForgeClient,
    gate: GateFn<'_>,
    mut on_progress: impl FnMut(StackStepProgress),
) -> Result<StackSubmitResult, CommandError> {
    let (locals, default_branch, nodes) = load_local_stack_state(repo_path)?;
    let open_prs = forge.list_open_prs()?;
    let plan = plan_stack_submit_from_state(
        &nodes,
        &default_branch,
        &locals,
        &open_prs,
        options.branch.as_deref(),
        Some(forge.kind()),
        Vec::new(),
    );

    let secret_policy = if options.allow_secrets {
        SecretPolicy::HumanOverride
    } else {
        SecretPolicy::Enforce
    };

    let mut pr_links: HashMap<String, StackPrRef> = HashMap::new();
    for item in &plan.items {
        if let Some(ref pr) = item.existing_pr {
            pr_links.insert(item.branch.clone(), pr.clone());
        }
    }

    let pass1_ops: usize = plan
        .items
        .iter()
        .map(|item| {
            let p = usize::from(options.push_before_create && item.needs_push);
            let a = usize::from(matches!(
                item.action,
                StackPrSyncAction::Create | StackPrSyncAction::UpdateBase
            ));
            p + a
        })
        .sum();
    let total_steps = pass1_ops + plan.items.len();
    let mut completed_count = 0usize;
    let mut completed_steps: Vec<StackCompletedStep> = Vec::new();
    let mut pushed_count = 0usize;
    let mut created_count = 0usize;
    let mut retargeted_count = 0usize;
    let mut backfilled_count = 0usize;

    // Pass 1: Push branches, create missing PRs, and retarget mismatched bases.
    for item in &plan.items {
        if options.push_before_create && item.needs_push {
            let mode = if item.force_push {
                "force-with-lease"
            } else {
                "push"
            };
            on_progress(StackStepProgress {
                phase: "push".to_string(),
                branch: Some(item.branch.clone()),
                message: format!("Pushing {} ({mode})…", item.branch),
                completed: completed_count,
                total: total_steps,
            });
            if let Err(err) = execute_guarded_push(
                repo_path,
                &item.branch,
                item.force_push,
                secret_policy,
                gate,
            ) {
                let secret_scan_blocked = err.kind() == IpcErrorKind::SecretScanBlocked;
                return Ok(StackSubmitResult {
                    ok: false,
                    root_branch: plan.root_branch,
                    pushed_count,
                    created_count,
                    retargeted_count,
                    backfilled_count,
                    completed_steps,
                    pr_links,
                    failed_branch: Some(item.branch.clone()),
                    error: Some(err.into_message()),
                    secret_scan_blocked,
                });
            }
            pushed_count += 1;
            completed_count += 1;
            completed_steps.push(StackCompletedStep {
                kind: "push".to_string(),
                branch: item.branch.clone(),
                detail: if item.force_push {
                    "pushed with --force-with-lease --force-if-includes".to_string()
                } else {
                    "pushed".to_string()
                },
            });
        }

        match item.action {
            StackPrSyncAction::Create => {
                on_progress(StackStepProgress {
                    phase: "create_pr".to_string(),
                    branch: Some(item.branch.clone()),
                    message: format!("Creating PR for {} → {}…", item.branch, item.base_branch),
                    completed: completed_count,
                    total: total_steps,
                });
                let title = options
                    .titles
                    .get(&item.branch)
                    .map(|t| t.trim())
                    .filter(|t| !t.is_empty())
                    .unwrap_or(&item.suggested_title)
                    .to_string();
                let nav_table = build_stack_navigation_table(
                    &plan.root_branch,
                    &plan.items,
                    &item.branch,
                    &pr_links,
                );
                let params = CreatePrParams {
                    head: item.branch.clone(),
                    base: item.base_branch.clone(),
                    title,
                    body: upsert_stack_navigation_body("", &nav_table),
                    draft: options.draft,
                };
                match forge.create_pr(&params, gate) {
                    Ok(created) => {
                        let pr_ref = StackPrRef::from(&created);
                        let detail =
                            format!("created PR #{} -> {}", pr_ref.number, item.base_branch);
                        pr_links.insert(item.branch.clone(), pr_ref);
                        created_count += 1;
                        completed_count += 1;
                        completed_steps.push(StackCompletedStep {
                            kind: "create_pr".to_string(),
                            branch: item.branch.clone(),
                            detail,
                        });
                    }
                    Err(err) => {
                        return Ok(StackSubmitResult {
                            ok: false,
                            root_branch: plan.root_branch,
                            pushed_count,
                            created_count,
                            retargeted_count,
                            backfilled_count,
                            completed_steps,
                            pr_links,
                            failed_branch: Some(item.branch.clone()),
                            error: Some(err.into_message()),
                            secret_scan_blocked: false,
                        });
                    }
                }
            }
            StackPrSyncAction::UpdateBase => {
                if let Some(ref existing) = item.existing_pr {
                    on_progress(StackStepProgress {
                        phase: "retarget_pr".to_string(),
                        branch: Some(item.branch.clone()),
                        message: format!(
                            "Retargeting PR #{} ({} → {})…",
                            existing.number, existing.base_ref, item.base_branch
                        ),
                        completed: completed_count,
                        total: total_steps,
                    });
                    let params = UpdatePrParams {
                        base: Some(item.base_branch.clone()),
                        title: None,
                        body: None,
                    };
                    match forge.update_pr(existing.number, &params, gate) {
                        Ok(_) => {
                            let mut updated_ref = existing.clone();
                            updated_ref.base_ref = item.base_branch.clone();
                            pr_links.insert(item.branch.clone(), updated_ref);
                            retargeted_count += 1;
                            completed_count += 1;
                            completed_steps.push(StackCompletedStep {
                                kind: "retarget_pr".to_string(),
                                branch: item.branch.clone(),
                                detail: format!(
                                    "retargeted PR #{} to {}",
                                    existing.number, item.base_branch
                                ),
                            });
                        }
                        Err(err) => {
                            return Ok(StackSubmitResult {
                                ok: false,
                                root_branch: plan.root_branch,
                                pushed_count,
                                created_count,
                                retargeted_count,
                                backfilled_count,
                                completed_steps,
                                pr_links,
                                failed_branch: Some(item.branch.clone()),
                                error: Some(err.into_message()),
                                secret_scan_blocked: false,
                            });
                        }
                    }
                }
            }
            StackPrSyncAction::InSync => {}
        }
    }

    // Pass 2: Backfill every PR body with the complete stack navigation table (zero `_pending_` cells).
    for item in &plan.items {
        let Some(pr_ref) = pr_links.get(&item.branch) else {
            continue;
        };
        on_progress(StackStepProgress {
            phase: "backfill_table".to_string(),
            branch: Some(item.branch.clone()),
            message: format!("Updating stack table in PR #{}…", pr_ref.number),
            completed: completed_count,
            total: total_steps,
        });
        let existing_body = match forge.get_pr_body(pr_ref.number) {
            Ok(body) => body,
            Err(err) => {
                return Ok(StackSubmitResult {
                    ok: false,
                    root_branch: plan.root_branch,
                    pushed_count,
                    created_count,
                    retargeted_count,
                    backfilled_count,
                    completed_steps,
                    pr_links,
                    failed_branch: Some(item.branch.clone()),
                    error: Some(err.into_message()),
                    secret_scan_blocked: false,
                });
            }
        };
        let nav_table =
            build_stack_navigation_table(&plan.root_branch, &plan.items, &item.branch, &pr_links);
        let next_body = upsert_stack_navigation_body(&existing_body, &nav_table);
        if next_body.trim() != existing_body.trim() {
            let params = UpdatePrParams {
                base: None,
                title: None,
                body: Some(next_body),
            };
            if let Err(err) = forge.update_pr(pr_ref.number, &params, gate) {
                return Ok(StackSubmitResult {
                    ok: false,
                    root_branch: plan.root_branch,
                    pushed_count,
                    created_count,
                    retargeted_count,
                    backfilled_count,
                    completed_steps,
                    pr_links,
                    failed_branch: Some(item.branch.clone()),
                    error: Some(err.into_message()),
                    secret_scan_blocked: false,
                });
            }
            backfilled_count += 1;
            completed_steps.push(StackCompletedStep {
                kind: "backfill_table".to_string(),
                branch: item.branch.clone(),
                detail: format!("updated stack table in PR #{}", pr_ref.number),
            });
        }
        completed_count += 1;
    }

    Ok(StackSubmitResult {
        ok: true,
        root_branch: plan.root_branch,
        pushed_count,
        created_count,
        retargeted_count,
        backfilled_count,
        completed_steps,
        pr_links,
        failed_branch: None,
        error: None,
        secret_scan_blocked: false,
    })
}

/// Executes stack submission against the repository's configured forge.
pub fn execute_stack_submit(
    repo_path: &str,
    options: &StackSubmitOptions,
    gate: GateFn<'_>,
    on_progress: impl FnMut(StackStepProgress),
) -> Result<StackSubmitResult, CommandError> {
    let client = LiveForgeClient::discover(repo_path)?
        .ok_or_else(|| CommandError::from("No GitHub, GitLab, or Bitbucket remote configured"))?;
    execute_stack_submit_with_forge(repo_path, options, &client, gate, on_progress)
}

/// Executes post-merge stack synchronization using a provided [`StackForgeClient`]
/// (used by both production callers and unit tests).
pub fn execute_stack_sync_with_forge(
    repo_path: &str,
    options: &StackSyncOptions,
    forge: &dyn StackForgeClient,
    gate: GateFn<'_>,
    mut on_progress: impl FnMut(StackStepProgress),
) -> Result<StackSyncResult, CommandError> {
    let repo = validate_repo(repo_path)?;
    let (locals, default_branch, nodes) = load_local_stack_state(repo_path)?;
    let open_prs = forge.list_open_prs()?;
    let merged_prs = forge.list_merged_prs()?;
    let plan = plan_stack_sync_from_state(
        &nodes,
        &default_branch,
        &locals,
        &open_prs,
        &merged_prs,
        options.branch.as_deref(),
        Some(forge.kind()),
        Vec::new(),
    );

    let secret_policy = if options.allow_secrets {
        SecretPolicy::HumanOverride
    } else {
        SecretPolicy::Enforce
    };

    let total_steps =
        plan.retargets.len() + plan.restacks.len() + plan.pushes.len() + plan.table_refreshes.len();
    let mut completed_count = 0usize;
    let mut completed_steps: Vec<StackCompletedStep> = Vec::new();
    let mut retargeted_count = 0usize;
    let mut restacked_count = 0usize;
    let mut pushed_count = 0usize;
    let mut backfilled_count = 0usize;

    // Step 1: Retarget child PRs on the forge and update persisted parent metadata.
    for step in &plan.retargets {
        on_progress(StackStepProgress {
            phase: "retarget_pr".to_string(),
            branch: Some(step.branch.clone()),
            message: format!(
                "Retargeting {} ({} → {})…",
                step.branch, step.old_base, step.new_base
            ),
            completed: completed_count,
            total: total_steps,
        });
        if let Some(pr_number) = step.pr_number {
            let params = UpdatePrParams {
                base: Some(step.new_base.clone()),
                title: None,
                body: None,
            };
            if let Err(err) = forge.update_pr(pr_number, &params, gate) {
                return Ok(StackSyncResult {
                    ok: false,
                    root_branch: plan.root_branch,
                    merged_branches: plan.merged_branches,
                    retargeted_count,
                    restacked_count,
                    pushed_count,
                    backfilled_count,
                    completed_steps,
                    failed_branch: Some(step.branch.clone()),
                    error: Some(err.into_message()),
                    secret_scan_blocked: false,
                });
            }
            retargeted_count += 1;
            completed_steps.push(StackCompletedStep {
                kind: "retarget_pr".to_string(),
                branch: step.branch.clone(),
                detail: format!("retargeted PR #{pr_number} to {}", step.new_base),
            });
        }

        // Update persisted parent metadata under repo_mutation_lock.
        let lock = repo_mutation_lock(&repo);
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let new_base_oid = git_text(&repo, &["rev-parse", "--verify", &step.new_base])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Err(err) = GitWriter::set_stack_parent(
            &repo,
            &step.branch,
            &step.new_base,
            new_base_oid.as_deref(),
        ) {
            return Ok(StackSyncResult {
                ok: false,
                root_branch: plan.root_branch,
                merged_branches: plan.merged_branches,
                retargeted_count,
                restacked_count,
                pushed_count,
                backfilled_count,
                completed_steps,
                failed_branch: Some(step.branch.clone()),
                error: Some(err.into_message()),
                secret_scan_blocked: false,
            });
        }
        completed_steps.push(StackCompletedStep {
            kind: "set_parent".to_string(),
            branch: step.branch.clone(),
            detail: format!("updated stack parent to {}", step.new_base),
        });
        completed_count += 1;
    }

    // Step 2: Restack descendants under repo_mutation_lock in topological order.
    for step in &plan.restacks {
        on_progress(StackStepProgress {
            phase: "restack".to_string(),
            branch: Some(step.branch.clone()),
            message: format!("Restacking {} onto {}…", step.branch, step.onto),
            completed: completed_count,
            total: total_steps,
        });
        let lock = repo_mutation_lock(&repo);
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let upstream = match GitWriter::prepare_restack(&repo, &step.branch, &step.onto, None) {
            Ok(u) => u,
            Err(err) => {
                return Ok(StackSyncResult {
                    ok: false,
                    root_branch: plan.root_branch,
                    merged_branches: plan.merged_branches,
                    retargeted_count,
                    restacked_count,
                    pushed_count,
                    backfilled_count,
                    completed_steps,
                    failed_branch: Some(step.branch.clone()),
                    error: Some(err.into_message()),
                    secret_scan_blocked: false,
                });
            }
        };
        let planned = [
            "git",
            "rebase",
            "--onto",
            step.onto.as_str(),
            upstream.as_str(),
            step.branch.as_str(),
        ];
        if let Err(err) = gate(repo_path, &planned) {
            return Ok(StackSyncResult {
                ok: false,
                root_branch: plan.root_branch,
                merged_branches: plan.merged_branches,
                retargeted_count,
                restacked_count,
                pushed_count,
                backfilled_count,
                completed_steps,
                failed_branch: Some(step.branch.clone()),
                error: Some(err.into_message()),
                secret_scan_blocked: false,
            });
        }
        if let Err(err) = GitWriter::execute_restack(&repo, &step.branch, &step.onto, &upstream) {
            return Ok(StackSyncResult {
                ok: false,
                root_branch: plan.root_branch,
                merged_branches: plan.merged_branches,
                retargeted_count,
                restacked_count,
                pushed_count,
                backfilled_count,
                completed_steps,
                failed_branch: Some(step.branch.clone()),
                error: Some(err.into_message()),
                secret_scan_blocked: false,
            });
        }
        restacked_count += 1;
        completed_count += 1;
        completed_steps.push(StackCompletedStep {
            kind: "restack".to_string(),
            branch: step.branch.clone(),
            detail: format!("restacked onto {}", step.onto),
        });
    }

    // Step 3: Push updated branches with `--force-with-lease --force-if-includes`.
    for step in &plan.pushes {
        on_progress(StackStepProgress {
            phase: "push".to_string(),
            branch: Some(step.branch.clone()),
            message: format!(
                "Pushing {} ({})…",
                step.branch,
                if step.force_push {
                    "force-with-lease"
                } else {
                    "push"
                }
            ),
            completed: completed_count,
            total: total_steps,
        });
        if let Err(err) = execute_guarded_push(
            repo_path,
            &step.branch,
            step.force_push,
            secret_policy,
            gate,
        ) {
            let secret_scan_blocked = err.kind() == IpcErrorKind::SecretScanBlocked;
            return Ok(StackSyncResult {
                ok: false,
                root_branch: plan.root_branch,
                merged_branches: plan.merged_branches,
                retargeted_count,
                restacked_count,
                pushed_count,
                backfilled_count,
                completed_steps,
                failed_branch: Some(step.branch.clone()),
                error: Some(err.into_message()),
                secret_scan_blocked,
            });
        }
        pushed_count += 1;
        completed_count += 1;
        completed_steps.push(StackCompletedStep {
            kind: "push".to_string(),
            branch: step.branch.clone(),
            detail: if step.force_push {
                "pushed with --force-with-lease --force-if-includes".to_string()
            } else {
                "pushed".to_string()
            },
        });
    }

    // Step 4: Refresh stack navigation tables across all remaining open PRs.
    if !plan.table_refreshes.is_empty() {
        let mut pr_links: HashMap<String, StackPrRef> = HashMap::new();
        let table_items: Vec<StackSubmitPlanItem> = plan
            .table_refreshes
            .iter()
            .enumerate()
            .map(|(idx, pr)| {
                pr_links.insert(pr.head_ref.clone(), pr.clone());
                StackSubmitPlanItem {
                    branch: pr.head_ref.clone(),
                    base_branch: pr.base_ref.clone(),
                    depth: idx + 1,
                    commit_count_ahead: 0,
                    existing_pr: Some(pr.clone()),
                    action: StackPrSyncAction::InSync,
                    needs_push: false,
                    force_push: false,
                    suggested_title: pr.title.clone(),
                }
            })
            .collect();

        for pr in &plan.table_refreshes {
            on_progress(StackStepProgress {
                phase: "backfill_table".to_string(),
                branch: Some(pr.head_ref.clone()),
                message: format!("Refreshing stack table in PR #{}…", pr.number),
                completed: completed_count,
                total: total_steps,
            });
            let existing_body = match forge.get_pr_body(pr.number) {
                Ok(body) => body,
                Err(err) => {
                    return Ok(StackSyncResult {
                        ok: false,
                        root_branch: plan.root_branch,
                        merged_branches: plan.merged_branches,
                        retargeted_count,
                        restacked_count,
                        pushed_count,
                        backfilled_count,
                        completed_steps,
                        failed_branch: Some(pr.head_ref.clone()),
                        error: Some(err.into_message()),
                        secret_scan_blocked: false,
                    });
                }
            };
            let nav_table = build_stack_navigation_table(
                &plan.root_branch,
                &table_items,
                &pr.head_ref,
                &pr_links,
            );
            let next_body = upsert_stack_navigation_body(&existing_body, &nav_table);
            if next_body.trim() != existing_body.trim() {
                let params = UpdatePrParams {
                    base: None,
                    title: None,
                    body: Some(next_body),
                };
                if let Err(err) = forge.update_pr(pr.number, &params, gate) {
                    return Ok(StackSyncResult {
                        ok: false,
                        root_branch: plan.root_branch,
                        merged_branches: plan.merged_branches,
                        retargeted_count,
                        restacked_count,
                        pushed_count,
                        backfilled_count,
                        completed_steps,
                        failed_branch: Some(pr.head_ref.clone()),
                        error: Some(err.into_message()),
                        secret_scan_blocked: false,
                    });
                }
                backfilled_count += 1;
                completed_steps.push(StackCompletedStep {
                    kind: "backfill_table".to_string(),
                    branch: pr.head_ref.clone(),
                    detail: format!("refreshed stack table in PR #{}", pr.number),
                });
            }
            completed_count += 1;
        }
    }

    Ok(StackSyncResult {
        ok: true,
        root_branch: plan.root_branch,
        merged_branches: plan.merged_branches,
        retargeted_count,
        restacked_count,
        pushed_count,
        backfilled_count,
        completed_steps,
        failed_branch: None,
        error: None,
        secret_scan_blocked: false,
    })
}

/// Executes post-merge stack synchronization against the repository's configured forge.
pub fn execute_stack_sync(
    repo_path: &str,
    options: &StackSyncOptions,
    gate: GateFn<'_>,
    on_progress: impl FnMut(StackStepProgress),
) -> Result<StackSyncResult, CommandError> {
    let client = LiveForgeClient::discover(repo_path)?
        .ok_or_else(|| CommandError::from("No GitHub, GitLab, or Bitbucket remote configured"))?;
    execute_stack_sync_with_forge(repo_path, options, &client, gate, on_progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::process::Command;
    use std::sync::Mutex;

    struct MockForge {
        open_prs: Mutex<Vec<ForgePullRequest>>,
        merged_prs: Mutex<Vec<ForgePullRequest>>,
        bodies: Mutex<HashMap<u64, String>>,
        next_number: Mutex<u64>,
        fail_on_update_pr: Option<u64>,
    }

    impl MockForge {
        fn new(
            open_prs: Vec<ForgePullRequest>,
            merged_prs: Vec<ForgePullRequest>,
            bodies: HashMap<u64, String>,
        ) -> Self {
            let max_num = open_prs
                .iter()
                .chain(merged_prs.iter())
                .map(|p| p.number)
                .max()
                .unwrap_or(0);
            Self {
                open_prs: Mutex::new(open_prs),
                merged_prs: Mutex::new(merged_prs),
                bodies: Mutex::new(bodies),
                next_number: Mutex::new(max_num + 1),
                fail_on_update_pr: None,
            }
        }
    }

    impl StackForgeClient for MockForge {
        fn kind(&self) -> ForgeKind {
            ForgeKind::GitHub
        }

        fn list_open_prs(&self) -> Result<Vec<ForgePullRequest>, CommandError> {
            Ok(self.open_prs.lock().unwrap().clone())
        }

        fn list_merged_prs(&self) -> Result<Vec<ForgePullRequest>, CommandError> {
            Ok(self.merged_prs.lock().unwrap().clone())
        }

        fn create_pr(
            &self,
            params: &CreatePrParams,
            _gate: GateFn<'_>,
        ) -> Result<ForgePullRequest, CommandError> {
            let mut next = self.next_number.lock().unwrap();
            let number = *next;
            *next += 1;
            let pr = ForgePullRequest {
                number,
                title: params.title.clone(),
                state: "OPEN".to_string(),
                head_ref: params.head.clone(),
                base_ref: params.base.clone(),
                url: format!("https://github.com/acme/repo/pull/{number}"),
                is_draft: params.draft,
                ci_status: String::new(),
                created_at: String::new(),
                updated_at: String::new(),
                author: "tester".to_string(),
            };
            self.open_prs.lock().unwrap().push(pr.clone());
            self.bodies
                .lock()
                .unwrap()
                .insert(number, params.body.clone());
            Ok(pr)
        }

        fn update_pr(
            &self,
            pr_number: u64,
            params: &UpdatePrParams,
            _gate: GateFn<'_>,
        ) -> Result<ForgePullRequest, CommandError> {
            if self.fail_on_update_pr == Some(pr_number) {
                return Err(CommandError::from(format!(
                    "Simulated update failure on PR #{pr_number}"
                )));
            }
            if let Some(ref body) = params.body {
                self.bodies.lock().unwrap().insert(pr_number, body.clone());
            }
            let mut open = self.open_prs.lock().unwrap();
            let pr = open
                .iter_mut()
                .find(|p| p.number == pr_number)
                .ok_or_else(|| CommandError::from(format!("PR #{pr_number} not found")))?;
            if let Some(ref base) = params.base {
                pr.base_ref = base.clone();
            }
            if let Some(ref title) = params.title {
                pr.title = title.clone();
            }
            Ok(pr.clone())
        }

        fn get_pr_body(&self, pr_number: u64) -> Result<String, CommandError> {
            Ok(self
                .bodies
                .lock()
                .unwrap()
                .get(&pr_number)
                .cloned()
                .unwrap_or_default())
        }
    }

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        crate::test_support::pin_git(&mut cmd);
        let out = cmd
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Waylode Dev")
            .env("GIT_AUTHOR_EMAIL", "dev@waylode.local")
            .env("GIT_COMMITTER_NAME", "Waylode Dev")
            .env("GIT_COMMITTER_EMAIL", "dev@waylode.local")
            .output_locked()
            .expect("git command should run");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn setup_stacked_repo() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let root = tempfile::tempdir().expect("tempdir");
        let bare = root.path().join("origin.git");
        let work = root.path().join("work");
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        run_git(&bare, &["init", "--bare", "-b", "main"]);
        run_git(&work, &["init", "-b", "main"]);
        crate::test_support::trust_repo(&work);
        run_git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
        std::fs::write(work.join("base.txt"), "root\n").unwrap();
        run_git(&work, &["add", "base.txt"]);
        run_git(&work, &["commit", "-m", "initial"]);
        run_git(&work, &["push", "-u", "origin", "main"]);

        // Branch 1: feat/a on main
        run_git(&work, &["checkout", "-b", "feat/a"]);
        std::fs::write(work.join("a.txt"), "a1\n").unwrap();
        run_git(&work, &["add", "a.txt"]);
        run_git(&work, &["commit", "-m", "feat a"]);
        run_git(&work, &["push", "-u", "origin", "feat/a"]);

        // Branch 2: feat/b on feat/a
        run_git(&work, &["checkout", "-b", "feat/b"]);
        std::fs::write(work.join("b.txt"), "b1\n").unwrap();
        run_git(&work, &["add", "b.txt"]);
        run_git(&work, &["commit", "-m", "feat b"]);
        run_git(&work, &["push", "-u", "origin", "feat/b"]);

        // Branch 3: feat/c on feat/b (not yet pushed)
        run_git(&work, &["checkout", "-b", "feat/c"]);
        std::fs::write(work.join("c.txt"), "c1\n").unwrap();
        run_git(&work, &["add", "c.txt"]);
        run_git(&work, &["commit", "-m", "feat c"]);

        // Persist stack metadata
        let main_oid = run_git(&work, &["rev-parse", "main"]);
        let a_oid = run_git(&work, &["rev-parse", "feat/a"]);
        let b_oid = run_git(&work, &["rev-parse", "feat/b"]);
        GitWriter::set_stack_parent(&work, "feat/a", "main", Some(&main_oid)).unwrap();
        GitWriter::set_stack_parent(&work, "feat/b", "feat/a", Some(&a_oid)).unwrap();
        GitWriter::set_stack_parent(&work, "feat/c", "feat/b", Some(&b_oid)).unwrap();

        (root, bare, work)
    }

    #[test]
    fn upsert_stack_navigation_body_preserves_user_text_outside_markers() {
        let existing = format!(
            "User intro paragraph.\n\n{STACK_NAV_START}\nold table\n{STACK_NAV_END}\n\nUser footer notes."
        );
        let next_table = format!("{STACK_NAV_START}\nnew table\n{STACK_NAV_END}");
        let updated = upsert_stack_navigation_body(&existing, &next_table);
        assert!(updated.contains("User intro paragraph."));
        assert!(updated.contains("new table"));
        assert!(updated.contains("User footer notes."));
        assert!(!updated.contains("old table"));
    }

    #[test]
    fn submit_3_branch_restacked_stack_force_with_lease_retargets_and_backfills_zero_pending() {
        let (_root, _bare, work) = setup_stacked_repo();
        // Amend feat/a so it diverges from origin/feat/a (behind_count > 0 -> force-with-lease).
        run_git(&work, &["checkout", "feat/a"]);
        std::fs::write(work.join("a.txt"), "a1-amended\n").unwrap();
        run_git(&work, &["add", "a.txt"]);
        run_git(&work, &["commit", "--amend", "-m", "feat a amended"]);
        // Rebase feat/b onto amended feat/a so it also diverges.
        run_git(&work, &["checkout", "feat/b"]);
        run_git(&work, &["rebase", "feat/a"]);
        run_git(&work, &["checkout", "feat/c"]);
        run_git(&work, &["rebase", "feat/b"]);

        // Existing PR #10 for feat/b has drifted base ("main" instead of "feat/a") and user body text.
        let existing_b = ForgePullRequest {
            number: 10,
            title: "Feat b".to_string(),
            state: "OPEN".to_string(),
            head_ref: "feat/b".to_string(),
            base_ref: "main".to_string(),
            url: "https://github.com/acme/repo/pull/10".to_string(),
            is_draft: false,
            ci_status: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
            author: "tester".to_string(),
        };
        let mut bodies = HashMap::new();
        bodies.insert(10, "Keep this author summary!".to_string());
        let forge = MockForge::new(vec![existing_b], vec![], bodies);

        let judged: Mutex<Vec<Vec<String>>> = Mutex::new(Vec::new());
        let gate = |_repo: &str, argv: &[&str]| -> Result<(), CommandError> {
            judged
                .lock()
                .unwrap()
                .push(argv.iter().map(|s| s.to_string()).collect());
            Ok(())
        };

        let opts = StackSubmitOptions {
            branch: None,
            draft: false,
            push_before_create: true,
            titles: HashMap::new(),
            allow_secrets: false,
        };
        let result =
            execute_stack_submit_with_forge(work.to_str().unwrap(), &opts, &forge, &gate, |_| {})
                .expect("submit should succeed");

        assert!(result.ok, "expected ok, got error: {:?}", result.error);
        assert_eq!(result.pushed_count, 3);
        assert_eq!(result.created_count, 2); // feat/a and feat/c
        assert_eq!(result.retargeted_count, 1); // feat/b retargeted main -> feat/a
        assert_eq!(result.pr_links.len(), 3);

        // Verify diverged pushes used `--force-with-lease` + `--force-if-includes` and never bare `--force`.
        let cmds = judged.lock().unwrap();
        let push_cmds: Vec<&Vec<String>> = cmds
            .iter()
            .filter(|c| {
                c.first().map(String::as_str) == Some("git")
                    && c.get(1).map(String::as_str) == Some("push")
            })
            .collect();
        assert_eq!(push_cmds.len(), 3);
        for cmd in &push_cmds {
            assert!(!cmd.iter().any(|a| a == "--force" || a == "-f"));
        }
        assert!(push_cmds[0].iter().any(|a| a == "--force-with-lease"));
        assert!(push_cmds[0].iter().any(|a| a == "--force-if-includes"));

        // Verify PR #10 was retargeted to feat/a and preserved user summary.
        let open_after = forge.open_prs.lock().unwrap();
        let pr_b = open_after.iter().find(|p| p.number == 10).unwrap();
        assert_eq!(pr_b.base_ref, "feat/a");

        // Verify Pass 2 backfill left ZERO `_pending_` cells in ANY PR body.
        let bodies_after = forge.bodies.lock().unwrap();
        assert_eq!(bodies_after.len(), 3);
        for (num, body) in bodies_after.iter() {
            assert!(
                !body.contains("_pending_"),
                "PR #{num} still has _pending_: {body}"
            );
            assert!(body.contains(STACK_NAV_START));
            assert!(body.contains(STACK_NAV_END));
        }
        assert!(bodies_after
            .get(&10)
            .unwrap()
            .contains("Keep this author summary!"));
    }

    #[test]
    fn sync_after_bottom_pr_merge_retargets_updates_metadata_restacks_pushes_and_refreshes() {
        let (_root, _bare, work) = setup_stacked_repo();
        // Push feat/c as well so all 3 branches exist on origin.
        run_git(&work, &["checkout", "feat/c"]);
        run_git(&work, &["push", "-u", "origin", "feat/c"]);

        // Simulate feat/a merging into main on remote & local main advancing.
        run_git(&work, &["checkout", "main"]);
        run_git(&work, &["merge", "--ff-only", "feat/a"]);
        // Add one more commit on main so restacking feat/b & feat/c actually replays commits.
        std::fs::write(work.join("main-extra.txt"), "extra\n").unwrap();
        run_git(&work, &["add", "main-extra.txt"]);
        run_git(&work, &["commit", "-m", "post-merge main commit"]);
        run_git(&work, &["push", "origin", "main"]);

        let merged_a = ForgePullRequest {
            number: 1,
            title: "Feat a".to_string(),
            state: "MERGED".to_string(),
            head_ref: "feat/a".to_string(),
            base_ref: "main".to_string(),
            url: "https://github.com/acme/repo/pull/1".to_string(),
            is_draft: false,
            ci_status: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
            author: "tester".to_string(),
        };
        let open_b = ForgePullRequest {
            number: 2,
            title: "Feat b".to_string(),
            state: "OPEN".to_string(),
            head_ref: "feat/b".to_string(),
            base_ref: "feat/a".to_string(),
            url: "https://github.com/acme/repo/pull/2".to_string(),
            is_draft: false,
            ci_status: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
            author: "tester".to_string(),
        };
        let open_c = ForgePullRequest {
            number: 3,
            title: "Feat c".to_string(),
            state: "OPEN".to_string(),
            head_ref: "feat/c".to_string(),
            base_ref: "feat/b".to_string(),
            url: "https://github.com/acme/repo/pull/3".to_string(),
            is_draft: false,
            ci_status: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
            author: "tester".to_string(),
        };
        let forge = MockForge::new(vec![open_b, open_c], vec![merged_a], HashMap::new());
        let gate = |_repo: &str, _argv: &[&str]| -> Result<(), CommandError> { Ok(()) };

        let result = execute_stack_sync_with_forge(
            work.to_str().unwrap(),
            &StackSyncOptions::default(),
            &forge,
            &gate,
            |_| {},
        )
        .expect("sync should succeed");

        assert!(result.ok, "expected ok, got error: {:?}", result.error);
        assert_eq!(result.merged_branches, vec!["feat/a".to_string()]);
        assert_eq!(result.retargeted_count, 1);
        assert_eq!(result.restacked_count, 2); // feat/b and feat/c
        assert_eq!(result.pushed_count, 2);
        assert_eq!(result.backfilled_count, 2);

        // Verify PR #2 base is now main.
        let open_after = forge.open_prs.lock().unwrap();
        assert_eq!(
            open_after.iter().find(|p| p.number == 2).unwrap().base_ref,
            "main"
        );

        // Verify stacks.json parent metadata updated feat/b -> main.
        let meta = GitWriter::read_stack_metadata(&work).unwrap();
        assert_eq!(meta.get("feat/b").unwrap().parent_branch, "main");

        // Verify both PR tables updated with zero `_pending_` cells.
        let bodies_after = forge.bodies.lock().unwrap();
        for num in [2u64, 3u64] {
            let body = bodies_after.get(&num).unwrap();
            assert!(!body.contains("_pending_"));
            assert!(body.contains("[#2]"));
            assert!(body.contains("[#3]"));
        }
    }

    #[test]
    fn mid_run_failure_halts_dependent_steps_and_returns_partial_completion_report() {
        let (_root, _bare, work) = setup_stacked_repo();
        let existing_b = ForgePullRequest {
            number: 10,
            title: "Feat b".to_string(),
            state: "OPEN".to_string(),
            head_ref: "feat/b".to_string(),
            base_ref: "main".to_string(),
            url: "https://github.com/acme/repo/pull/10".to_string(),
            is_draft: false,
            ci_status: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
            author: "tester".to_string(),
        };
        let mut forge = MockForge::new(vec![existing_b], vec![], HashMap::new());
        forge.fail_on_update_pr = Some(10);
        let gate = |_repo: &str, _argv: &[&str]| -> Result<(), CommandError> { Ok(()) };

        let result = execute_stack_submit_with_forge(
            work.to_str().unwrap(),
            &StackSubmitOptions {
                branch: None,
                draft: false,
                push_before_create: true,
                titles: HashMap::new(),
                allow_secrets: false,
            },
            &forge,
            &gate,
            |_| {},
        )
        .expect("should return partial completion report");

        assert!(!result.ok);
        assert_eq!(result.failed_branch.as_deref(), Some("feat/b"));
        assert!(result.error.as_deref().unwrap_or("").contains("PR #10"));
        // feat/a was created before feat/b failed, and feat/c was NOT created after the failure.
        assert_eq!(result.created_count, 1);
        assert!(!result.completed_steps.is_empty());
        assert!(!result.pr_links.contains_key("feat/c"));
    }
}
