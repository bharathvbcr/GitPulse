//! Crash-resilient, journaled stacked PR/MR sync engine across GitHub, GitLab, and Bitbucket.
//!
//! Plans deterministic multi-phase sync operations (preflight fetch, post-merge restack,
//! safe `--force-with-lease --force-if-includes` pushes, PR/MR creation & base retargeting,
//! Pass 2 navigation table updates, and optional confirmed cleanup of merged local branches),
//! persisting every step receipt to `<git_dir>/waylode/stack-sync-journal.json`.
//!
//! Locking discipline: `repo_mutation_lock` is acquired strictly per Git mutation step and
//! released before every remote forge HTTP/CLI call so repository reads never stall.
//! Security discipline: every Git and forge command passes through `guard`; secret-scan
//! refusals pause the journal cleanly; journal files never store tokens or credentials.

use crate::engine::git_cli::{git_text, resolve_git_dir, validate_repo};
use crate::engine::git_reader::{BranchInfo, GitReader};
use crate::engine::git_writer::{repo_mutation_lock, validate_ref_name, GitWriter, SecretPolicy};
use crate::github::forge::{
    configured_self_hosted_gitlab_hosts, pick_forge_remote, stack_adapter_for,
    ForgeCreatePrRequest, ForgeKind, ForgePrRef, ForgeRepoRef, ForgeStackAdapter, NamedForgeRemote,
};
use crate::ipc_error::{CommandError, IpcErrorKind};
use crate::stack::{parse_stack_metadata_from_config, StackTreeEngine, StackedBranchNode};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const STACK_NAV_START: &str = "<!-- waylode:stack-nav:start -->";
pub const STACK_NAV_END: &str = "<!-- waylode:stack-nav:end -->";
const JOURNAL_VERSION: u32 = 1;
const JOURNAL_SUBDIR: &str = "waylode";
const JOURNAL_FILENAME: &str = "stack-sync-journal.json";
const STACK_HISTORY_WINDOW: usize = 500;

/// Sync workflow mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StackSyncMode {
    /// Push branches, open/retarget PRs or MRs, and refresh navigation tables.
    #[default]
    Submit,
    /// Fetch default branch, detect merged branches, restack surviving children,
    /// push, retarget PRs/MRs, refresh nav tables, and optionally delete merged locals.
    PostMerge,
}

/// Ordered execution phases displayed in the Stack Sync Inspector timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StackSyncPhase {
    Preflight,
    Restack,
    Push,
    PullRequests,
    NavTables,
    Cleanup,
}

/// Concrete step payload inside a [`StackSyncPlan`] and [`StackSyncJournal`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StackSyncStepKind {
    FetchDefault {
        remote: String,
        default_branch: String,
    },
    RestackBranch {
        branch: String,
        onto: String,
        #[serde(default)]
        fork_point: Option<String>,
    },
    PushBranch {
        #[serde(default)]
        remote: Option<String>,
        branch: String,
        force_with_lease: bool,
    },
    CreatePr {
        branch: String,
        base_branch: String,
        title: String,
        draft: bool,
    },
    RetargetPr {
        branch: String,
        pr_number: u64,
        old_base: String,
        new_base: String,
    },
    UpdateNavTable {
        branch: String,
        #[serde(default)]
        pr_number: Option<u64>,
    },
    DeleteMergedBranch {
        branch: String,
        force: bool,
    },
}

/// Lifecycle state of an individual sync step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StackSyncStepStatus {
    Pending,
    Running,
    Completed,
    Failed,
    PausedSecretScan,
    Skipped,
}

/// One deterministic step in a stack sync plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackSyncStep {
    pub id: String,
    pub phase: StackSyncPhase,
    pub title: String,
    #[serde(default)]
    pub branch: Option<String>,
    pub kind: StackSyncStepKind,
    pub status: StackSyncStepStatus,
    #[serde(default)]
    pub error: Option<String>,
}

/// Per-branch metadata captured during planning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackSyncBranchItem {
    pub branch: String,
    pub base_branch: String,
    pub depth: usize,
    pub tip_oid: String,
    pub needs_push: bool,
    pub force_with_lease: bool,
    #[serde(default)]
    pub existing_pr_number: Option<u64>,
    #[serde(default)]
    pub existing_pr_url: Option<String>,
    #[serde(default)]
    pub existing_pr_base: Option<String>,
    #[serde(default)]
    pub existing_pr_title: Option<String>,
    pub suggested_title: String,
    pub merged: bool,
}

/// Persisted receipt written to the journal after each completed step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackSyncReceipt {
    pub step_id: String,
    pub completed_at: String,
    #[serde(default)]
    pub push_lease_oid: Option<String>,
    #[serde(default)]
    pub pr_number: Option<u64>,
    #[serde(default)]
    pub pr_url: Option<String>,
    #[serde(default)]
    pub retarget_base: Option<String>,
    #[serde(default)]
    pub nav_table_updated: bool,
    #[serde(default)]
    pub deleted_branch: Option<String>,
    #[serde(default)]
    pub output: String,
}

/// Summary of an unfinished journal found on disk, surfaced in [`StackSyncPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackSyncJournalSummary {
    pub plan_id: String,
    pub mode: StackSyncMode,
    pub forge_kind: ForgeKind,
    pub updated_at: String,
    pub completed_steps: usize,
    pub total_steps: usize,
    pub paused_for_secret_scan: bool,
    #[serde(default)]
    pub paused_step_id: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
}

/// Persistent sync journal stored at `<git_dir>/waylode/stack-sync-journal.json`.
///
/// Never stores forge API tokens, auth headers, or raw credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackSyncJournal {
    pub version: u32,
    pub plan_id: String,
    pub created_at: String,
    pub updated_at: String,
    pub mode: StackSyncMode,
    pub forge_kind: ForgeKind,
    pub forge_repo: ForgeRepoRef,
    pub remote_name: String,
    pub root_branch: String,
    pub branches: Vec<StackSyncBranchItem>,
    pub steps: Vec<StackSyncStep>,
    pub receipts: Vec<StackSyncReceipt>,
    pub paused_for_secret_scan: bool,
    #[serde(default)]
    pub paused_step_id: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    pub completed: bool,
}

impl StackSyncJournal {
    pub fn summary(&self) -> StackSyncJournalSummary {
        let completed_steps = self
            .steps
            .iter()
            .filter(|s| {
                matches!(
                    s.status,
                    StackSyncStepStatus::Completed | StackSyncStepStatus::Skipped
                )
            })
            .count();
        StackSyncJournalSummary {
            plan_id: self.plan_id.clone(),
            mode: self.mode,
            forge_kind: self.forge_kind,
            updated_at: self.updated_at.clone(),
            completed_steps,
            total_steps: self.steps.len(),
            paused_for_secret_scan: self.paused_for_secret_scan,
            paused_step_id: self.paused_step_id.clone(),
            last_error: self.last_error.clone(),
        }
    }
}

/// Options accepted by `cmd_stack_plan_sync`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StackSyncPlanOptions {
    #[serde(default)]
    pub mode: Option<StackSyncMode>,
    #[serde(default)]
    pub target_branch: Option<String>,
    #[serde(default)]
    pub draft: Option<bool>,
    #[serde(default)]
    pub push_branches: Option<bool>,
    #[serde(default)]
    pub delete_merged_branches: Option<bool>,
    #[serde(default)]
    pub titles: Option<HashMap<String, String>>,
}

/// Full deterministic plan returned by `cmd_stack_plan_sync`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackSyncPlan {
    pub plan_id: String,
    pub mode: StackSyncMode,
    pub forge_kind: ForgeKind,
    pub forge_repo: ForgeRepoRef,
    pub remote_name: String,
    pub root_branch: String,
    pub branches: Vec<StackSyncBranchItem>,
    pub merged_branches: Vec<String>,
    pub steps: Vec<StackSyncStep>,
    pub has_existing_journal: bool,
    #[serde(default)]
    pub existing_journal: Option<StackSyncJournalSummary>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Result returned by `cmd_stack_execute_sync` and `cmd_stack_resume_sync`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackSyncExecutionResult {
    pub plan_id: String,
    pub mode: StackSyncMode,
    pub forge_kind: ForgeKind,
    pub completed: bool,
    pub paused_for_secret_scan: bool,
    #[serde(default)]
    pub paused_step_id: Option<String>,
    #[serde(default)]
    pub failed_step_id: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    pub steps: Vec<StackSyncStep>,
    pub receipts: Vec<StackSyncReceipt>,
}

/// Live streaming progress event emitted on `stack-sync-progress`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackSyncProgressEvent {
    pub repo_path: String,
    pub plan_id: String,
    pub step_id: String,
    pub phase: StackSyncPhase,
    pub status: StackSyncStepStatus,
    pub message: String,
    #[serde(default)]
    pub receipt: Option<StackSyncReceipt>,
}

/// Returns the journal path `<git_dir>/waylode/stack-sync-journal.json`.
pub fn journal_path_for(repo_canon: &Path) -> Result<PathBuf, CommandError> {
    let git_dir = resolve_git_dir(repo_canon)?;
    Ok(git_dir.join(JOURNAL_SUBDIR).join(JOURNAL_FILENAME))
}

/// Loads an existing incomplete journal from disk if present.
pub fn load_journal(repo_canon: &Path) -> Result<Option<StackSyncJournal>, CommandError> {
    let path = journal_path_for(repo_canon)?;
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path)
        .map_err(|e| CommandError::from(format!("Failed reading stack sync journal: {e}")))?;
    let journal: StackSyncJournal = serde_json::from_str(&raw)
        .map_err(|e| CommandError::from(format!("Corrupt stack sync journal: {e}")))?;
    if journal.completed {
        return Ok(None);
    }
    Ok(Some(journal))
}

/// Atomically writes the sync journal to `<git_dir>/waylode/stack-sync-journal.json`.
pub fn save_journal(repo_canon: &Path, journal: &StackSyncJournal) -> Result<(), CommandError> {
    let path = journal_path_for(repo_canon)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| CommandError::from(format!("Failed creating journal directory: {e}")))?;
    }
    let json = serde_json::to_string_pretty(journal)
        .map_err(|e| CommandError::from(format!("Failed serializing stack sync journal: {e}")))?;
    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, json.as_bytes())
        .map_err(|e| CommandError::from(format!("Failed writing stack sync journal: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp_path, &path)
        .map_err(|e| CommandError::from(format!("Failed committing stack sync journal: {e}")))?;
    Ok(())
}

/// Removes the journal file once a sync finishes cleanly or is aborted.
pub fn clear_journal(repo_canon: &Path) -> Result<(), CommandError> {
    let path = journal_path_for(repo_canon)?;
    if path.exists() {
        fs::remove_file(&path)
            .map_err(|e| CommandError::from(format!("Failed removing stack sync journal: {e}")))?;
    }
    Ok(())
}

fn now_timestamp_string() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

fn make_plan_id(root_branch: &str, mode: StackSyncMode) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tag = match mode {
        StackSyncMode::Submit => "submit",
        StackSyncMode::PostMerge => "postmerge",
    };
    format!("stack-{tag}-{root_branch}-{nanos}")
}

fn humanize_branch_title(branch: &str) -> String {
    let leaf = branch.rsplit('/').next().unwrap_or(branch);
    let spaced = leaf.replace(['-', '_'], " ");
    let trimmed = spaced.trim();
    if trimmed.is_empty() {
        return branch.to_string();
    }
    let mut chars = trimmed.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => branch.to_string(),
    }
}

/// Builds the Markdown stack navigation table for `current_branch`.
///
/// When `pr_links` is populated from Pass 1 receipts + existing PRs, every row
/// renders a complete `[#N](url)` link with zero `_pending_` placeholders.
pub fn build_stack_nav_table(
    root_branch: &str,
    branches: &[StackSyncBranchItem],
    current_branch: &str,
    pr_links: &HashMap<String, (u64, String)>,
    pr_noun_short: &str,
) -> String {
    let mut lines = vec![
        STACK_NAV_START.to_string(),
        format!("**Stack** (base: `{root_branch}`):"),
        String::new(),
        format!("| # | Branch | Base | {pr_noun_short} |"),
        "| --- | --- | --- | --- |".to_string(),
    ];
    let mut depth = 0usize;
    for item in branches.iter().filter(|b| !b.merged) {
        depth += 1;
        let marker = if item.branch == current_branch {
            "**→** "
        } else {
            ""
        };
        let pr_cell = if let Some((num, url)) = pr_links.get(&item.branch) {
            if !url.is_empty() {
                format!("[#{num}]({url})")
            } else {
                format!("#{num}")
            }
        } else if let Some(num) = item.existing_pr_number {
            if let Some(ref url) = item.existing_pr_url {
                if !url.is_empty() {
                    format!("[#{num}]({url})")
                } else {
                    format!("#{num}")
                }
            } else {
                format!("#{num}")
            }
        } else if item.branch == current_branch {
            "_this PR_".to_string()
        } else {
            "_pending_".to_string()
        };
        lines.push(format!(
            "| {depth} | {marker}`{}` | `{}` | {pr_cell} |",
            item.branch, item.base_branch
        ));
    }
    lines.push(STACK_NAV_END.to_string());
    lines.join("\n")
}

/// Inserts or replaces the stack navigation block inside an existing PR/MR body
/// while preserving all user-authored text before and after the markers.
pub fn upsert_stack_nav_body(existing_body: &str, nav_block: &str) -> String {
    let trimmed = existing_body.trim();
    if let Some(start_idx) = trimmed.find(STACK_NAV_START) {
        if let Some(rel_end) = trimmed[start_idx..].find(STACK_NAV_END) {
            let end_idx = start_idx + rel_end + STACK_NAV_END.len();
            let before = trimmed[..start_idx].trim_end();
            let after = trimmed[end_idx..].trim_start();
            let mut parts = Vec::new();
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

fn discover_named_forge_remote(repo_canon: &Path) -> Result<NamedForgeRemote, CommandError> {
    let stdout = git_text(repo_canon, &["remote", "-v"])?;
    let extra_hosts = configured_self_hosted_gitlab_hosts();
    pick_forge_remote(&stdout, &extra_hosts).ok_or_else(|| {
        CommandError::from(
            "No supported GitHub, GitLab, or Bitbucket remote configured for stack sync",
        )
    })
}

fn load_stack_nodes(
    repo_path: &str,
    repo_canon: &Path,
) -> Result<(Vec<StackedBranchNode>, String, Vec<BranchInfo>), CommandError> {
    let branches = GitReader::list_branches(repo_path)?;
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

    let raw_commits = GitReader::read_commit_history(repo_path, STACK_HISTORY_WINDOW, None)?;
    let mut commit_parents = HashMap::new();
    for c in raw_commits {
        commit_parents.insert(c.id, c.parent_ids);
    }

    let mut persisted_meta = crate::engine::git_reader::config_snapshot(repo_canon)
        .map(|cfg| parse_stack_metadata_from_config(&cfg))
        .unwrap_or_default();
    if let Ok(json_meta) = GitWriter::read_stack_metadata(repo_canon) {
        persisted_meta.extend(json_meta);
    }

    let nodes = StackTreeEngine::build_stack_hierarchy_with_metadata(
        &branch_tips,
        &commit_parents,
        &default_branch,
        &persisted_meta,
    );
    Ok((nodes, default_branch, branches))
}

fn order_stack_nodes(
    nodes: &[StackedBranchNode],
    default_branch: &str,
    target_branch: Option<&str>,
) -> Vec<StackedBranchNode> {
    let by_name: HashMap<&str, &StackedBranchNode> =
        nodes.iter().map(|n| (n.branch_name.as_str(), n)).collect();
    let mut ordered = Vec::new();

    if let Some(target) = target_branch.filter(|t| by_name.contains_key(*t)) {
        let mut chain = Vec::new();
        let mut seen = HashSet::new();
        let mut cur = by_name.get(target).copied();
        while let Some(node) = cur {
            if !seen.insert(node.branch_name.as_str()) {
                break;
            }
            if node.parent_branch_name.is_some() || node.branch_name != default_branch {
                chain.push(node.clone());
            }
            cur = node
                .parent_branch_name
                .as_deref()
                .and_then(|p| by_name.get(p).copied());
        }
        chain.reverse();
        ordered.extend(chain);
    } else {
        let roots: Vec<&StackedBranchNode> = nodes
            .iter()
            .filter(|n| {
                n.parent_branch_name
                    .as_deref()
                    .is_none_or(|p| !by_name.contains_key(p))
            })
            .collect();
        let mut visited = HashSet::new();
        let mut queue: VecDeque<&StackedBranchNode> = roots.into_iter().collect();
        while let Some(node) = queue.pop_front() {
            if !visited.insert(node.branch_name.as_str()) {
                continue;
            }
            if node.parent_branch_name.is_some() || node.branch_name != default_branch {
                ordered.push(node.clone());
            }
            for child_name in &node.child_branch_names {
                if let Some(child) = by_name.get(child_name.as_str()) {
                    if !visited.contains(child.branch_name.as_str()) {
                        queue.push_back(child);
                    }
                }
            }
        }
    }
    ordered
}

fn is_branch_merged_into(repo_canon: &Path, branch: &str, base_ref: &str) -> bool {
    git_text(
        repo_canon,
        &["merge-base", "--is-ancestor", branch, base_ref],
    )
    .is_ok()
}

/// Plans a deterministic multi-phase stack sync using the repository's configured forge.
pub fn plan_stack_sync(
    repo_path: &str,
    options: &StackSyncPlanOptions,
) -> Result<StackSyncPlan, CommandError> {
    let repo_canon = validate_repo(repo_path)?;
    let named_remote = discover_named_forge_remote(&repo_canon)?;
    let adapter = stack_adapter_for(repo_path, &named_remote.repo);
    plan_stack_sync_with_adapter(
        repo_path,
        &repo_canon,
        &named_remote,
        adapter.as_ref(),
        options,
    )
}

/// Testable entry point accepting an injected [`ForgeStackAdapter`].
pub fn plan_stack_sync_with_adapter(
    repo_path: &str,
    repo_canon: &Path,
    named_remote: &NamedForgeRemote,
    adapter: &dyn ForgeStackAdapter,
    options: &StackSyncPlanOptions,
) -> Result<StackSyncPlan, CommandError> {
    let mode = options.mode.unwrap_or_default();
    let draft = options.draft.unwrap_or(false);
    let push_branches = options.push_branches.unwrap_or(true);
    let delete_merged_branches = options.delete_merged_branches.unwrap_or(false);

    let existing_journal = load_journal(repo_canon)?.map(|j| j.summary());
    let (nodes, default_branch, all_branches) = load_stack_nodes(repo_path, repo_canon)?;
    let ordered = order_stack_nodes(&nodes, &default_branch, options.target_branch.as_deref());

    let branch_info_map: HashMap<&str, &BranchInfo> = all_branches
        .iter()
        .filter(|b| !b.is_remote)
        .map(|b| (b.name.as_str(), b))
        .collect();

    let mut warnings = Vec::new();
    let list_state = match mode {
        StackSyncMode::Submit => "open",
        StackSyncMode::PostMerge => "all",
    };
    let forge_prs = match adapter.list_pull_requests(&named_remote.repo, list_state) {
        Ok(prs) => prs,
        Err(err) => {
            warnings.push(format!(
                "{} PR/MR lookup degraded: {}",
                named_remote.repo.kind.label(),
                err.into_message()
            ));
            Vec::new()
        }
    };

    let open_pr_by_head: HashMap<&str, &ForgePrRef> = forge_prs
        .iter()
        .filter(|pr| pr.state.eq_ignore_ascii_case("OPEN"))
        .map(|pr| (pr.head_ref.as_str(), pr))
        .collect();
    let merged_pr_heads: HashSet<&str> = forge_prs
        .iter()
        .filter(|pr| pr.state.eq_ignore_ascii_case("MERGED"))
        .map(|pr| pr.head_ref.as_str())
        .collect();

    let root_branch = ordered
        .first()
        .and_then(|n| n.parent_branch_name.clone())
        .unwrap_or_else(|| default_branch.clone());

    let remote_default_ref = format!("{}/{default_branch}", named_remote.remote_name);
    let compare_ref =
        if git_text(repo_canon, &["rev-parse", "--verify", &remote_default_ref]).is_ok() {
            remote_default_ref
        } else {
            default_branch.clone()
        };

    // Identify merged branches in PostMerge mode.
    let mut merged_set: HashSet<String> = HashSet::new();
    if mode == StackSyncMode::PostMerge {
        for node in &ordered {
            if merged_pr_heads.contains(node.branch_name.as_str())
                || is_branch_merged_into(repo_canon, &node.branch_name, &compare_ref)
            {
                merged_set.insert(node.branch_name.clone());
            }
        }
    }

    // Build ordered branch items, reparenting surviving children past merged parents.
    let node_parent: HashMap<&str, Option<&str>> = ordered
        .iter()
        .map(|n| (n.branch_name.as_str(), n.parent_branch_name.as_deref()))
        .collect();

    let mut branch_items = Vec::with_capacity(ordered.len());
    let mut restacked_branches: HashSet<String> = HashSet::new();

    for (idx, node) in ordered.iter().enumerate() {
        let is_merged = merged_set.contains(&node.branch_name);
        let original_parent = node
            .parent_branch_name
            .as_deref()
            .unwrap_or(root_branch.as_str());

        // Walk up past any merged ancestors to find the surviving base branch.
        let mut effective_base = original_parent;
        let mut visited_anc = HashSet::new();
        while merged_set.contains(effective_base) && visited_anc.insert(effective_base) {
            effective_base = node_parent
                .get(effective_base)
                .and_then(|p| *p)
                .unwrap_or(default_branch.as_str());
        }

        let needs_restack = mode == StackSyncMode::PostMerge
            && !is_merged
            && (effective_base != original_parent || restacked_branches.contains(effective_base));
        if needs_restack {
            restacked_branches.insert(node.branch_name.clone());
        }

        let info = branch_info_map.get(node.branch_name.as_str()).copied();
        let has_upstream = info.is_some_and(|i| i.upstream.is_some() && !i.is_gone);
        let diverged = info.is_some_and(|i| i.behind_count > 0 && i.ahead_count > 0);
        let force_with_lease = has_upstream && (diverged || needs_restack);
        let needs_push = !is_merged
            && (needs_restack
                || !has_upstream
                || info.is_some_and(|i| i.ahead_count > 0 || i.behind_count > 0));

        let existing_pr = open_pr_by_head.get(node.branch_name.as_str()).copied();
        let custom_title = options
            .titles
            .as_ref()
            .and_then(|m| m.get(&node.branch_name))
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let suggested_title = custom_title
            .or_else(|| existing_pr.map(|p| p.title.clone()))
            .unwrap_or_else(|| humanize_branch_title(&node.branch_name));

        branch_items.push(StackSyncBranchItem {
            branch: node.branch_name.clone(),
            base_branch: effective_base.to_string(),
            depth: idx + 1,
            tip_oid: node.tip_commit_id.clone(),
            needs_push,
            force_with_lease,
            existing_pr_number: existing_pr.map(|p| p.number),
            existing_pr_url: existing_pr.map(|p| p.url.clone()),
            existing_pr_base: existing_pr.map(|p| p.base_ref.clone()),
            existing_pr_title: existing_pr.map(|p| p.title.clone()),
            suggested_title,
            merged: is_merged,
        });
    }

    let mut steps = Vec::new();
    let pr_noun = named_remote.repo.kind.pr_noun();

    // Phase 1 (PostMerge only): Preflight fetch default branch.
    if mode == StackSyncMode::PostMerge {
        steps.push(StackSyncStep {
            id: format!("fetch:{}:{}", named_remote.remote_name, default_branch),
            phase: StackSyncPhase::Preflight,
            title: format!(
                "Fetch {} and update `{}`",
                named_remote.remote_name, default_branch
            ),
            branch: Some(default_branch.clone()),
            kind: StackSyncStepKind::FetchDefault {
                remote: named_remote.remote_name.clone(),
                default_branch: default_branch.clone(),
            },
            status: StackSyncStepStatus::Pending,
            error: None,
        });
    }

    // Phase 2 (PostMerge only): Restack surviving children onto updated bases.
    if mode == StackSyncMode::PostMerge {
        let tip_by_branch: HashMap<&str, &str> = ordered
            .iter()
            .map(|n| (n.branch_name.as_str(), n.tip_commit_id.as_str()))
            .collect();
        for (item, node) in branch_items.iter().zip(ordered.iter()) {
            if restacked_branches.contains(&item.branch) {
                let fork_point = node
                    .parent_branch_name
                    .as_deref()
                    .and_then(|p| tip_by_branch.get(p).copied())
                    .map(String::from);
                steps.push(StackSyncStep {
                    id: format!("restack:{}", item.branch),
                    phase: StackSyncPhase::Restack,
                    title: format!("Restack `{}` onto `{}`", item.branch, item.base_branch),
                    branch: Some(item.branch.clone()),
                    kind: StackSyncStepKind::RestackBranch {
                        branch: item.branch.clone(),
                        onto: item.base_branch.clone(),
                        fork_point,
                    },
                    status: StackSyncStepStatus::Pending,
                    error: None,
                });
            }
        }
    }

    // Phase 3: Push branches (with --force-with-lease --force-if-includes when diverged/restacked).
    if push_branches {
        for item in branch_items.iter().filter(|b| !b.merged && b.needs_push) {
            let label = if item.force_with_lease {
                format!("Push `{}` (--force-with-lease)", item.branch)
            } else {
                format!("Push `{}`", item.branch)
            };
            steps.push(StackSyncStep {
                id: format!("push:{}", item.branch),
                phase: StackSyncPhase::Push,
                title: label,
                branch: Some(item.branch.clone()),
                kind: StackSyncStepKind::PushBranch {
                    remote: Some(named_remote.remote_name.clone()),
                    branch: item.branch.clone(),
                    force_with_lease: item.force_with_lease,
                },
                status: StackSyncStepStatus::Pending,
                error: None,
            });
        }
    }

    // Phase 4 (Pass 1): Create missing PRs/MRs and retarget drifted bases.
    for item in branch_items.iter().filter(|b| !b.merged) {
        if let Some(pr_num) = item.existing_pr_number {
            let current_base = item.existing_pr_base.as_deref().unwrap_or("");
            if current_base != item.base_branch {
                steps.push(StackSyncStep {
                    id: format!("pr-retarget:{}", item.branch),
                    phase: StackSyncPhase::PullRequests,
                    title: format!(
                        "Retarget {pr_noun} #{pr_num} (`{current_base}` → `{}`)",
                        item.base_branch
                    ),
                    branch: Some(item.branch.clone()),
                    kind: StackSyncStepKind::RetargetPr {
                        branch: item.branch.clone(),
                        pr_number: pr_num,
                        old_base: current_base.to_string(),
                        new_base: item.base_branch.clone(),
                    },
                    status: StackSyncStepStatus::Pending,
                    error: None,
                });
            }
        } else {
            steps.push(StackSyncStep {
                id: format!("pr-create:{}", item.branch),
                phase: StackSyncPhase::PullRequests,
                title: format!(
                    "Create {pr_noun} for `{}` → `{}`",
                    item.branch, item.base_branch
                ),
                branch: Some(item.branch.clone()),
                kind: StackSyncStepKind::CreatePr {
                    branch: item.branch.clone(),
                    base_branch: item.base_branch.clone(),
                    title: item.suggested_title.clone(),
                    draft,
                },
                status: StackSyncStepStatus::Pending,
                error: None,
            });
        }
    }

    // Phase 5 (Pass 2): Refresh stack navigation tables across all surviving PRs/MRs.
    let surviving_count = branch_items.iter().filter(|b| !b.merged).count();
    if surviving_count > 0 {
        for item in branch_items.iter().filter(|b| !b.merged) {
            steps.push(StackSyncStep {
                id: format!("nav-table:{}", item.branch),
                phase: StackSyncPhase::NavTables,
                title: format!("Update stack nav table on `{}`", item.branch),
                branch: Some(item.branch.clone()),
                kind: StackSyncStepKind::UpdateNavTable {
                    branch: item.branch.clone(),
                    pr_number: item.existing_pr_number,
                },
                status: StackSyncStepStatus::Pending,
                error: None,
            });
        }
    }

    // Phase 6 (PostMerge Cleanup): Delete merged local branches when confirmed.
    let merged_branches: Vec<String> = branch_items
        .iter()
        .filter(|b| b.merged)
        .map(|b| b.branch.clone())
        .collect();
    if mode == StackSyncMode::PostMerge && delete_merged_branches {
        for branch in &merged_branches {
            steps.push(StackSyncStep {
                id: format!("delete:{branch}"),
                phase: StackSyncPhase::Cleanup,
                title: format!("Delete merged local branch `{branch}`"),
                branch: Some(branch.clone()),
                kind: StackSyncStepKind::DeleteMergedBranch {
                    branch: branch.clone(),
                    force: false,
                },
                status: StackSyncStepStatus::Pending,
                error: None,
            });
        }
    }

    Ok(StackSyncPlan {
        plan_id: make_plan_id(&root_branch, mode),
        mode,
        forge_kind: named_remote.repo.kind,
        forge_repo: named_remote.repo.clone(),
        remote_name: named_remote.remote_name.clone(),
        root_branch,
        branches: branch_items,
        merged_branches,
        steps,
        has_existing_journal: existing_journal.is_some(),
        existing_journal,
        warnings,
    })
}

/// Executes a fresh [`StackSyncPlan`], creating and updating the persistent journal.
pub fn execute_stack_sync(
    repo_path: &str,
    plan: StackSyncPlan,
    secret_policy: SecretPolicy,
    gate: &dyn Fn(&[&str]) -> Result<(), CommandError>,
    progress: &dyn Fn(StackSyncProgressEvent),
) -> Result<StackSyncExecutionResult, CommandError> {
    let repo_canon = validate_repo(repo_path)?;
    let adapter = stack_adapter_for(repo_path, &plan.forge_repo);
    execute_stack_sync_with_adapter(
        repo_path,
        &repo_canon,
        plan,
        adapter.as_ref(),
        secret_policy,
        gate,
        progress,
    )
}

/// Testable execution entry point accepting an injected [`ForgeStackAdapter`].
pub fn execute_stack_sync_with_adapter(
    repo_path: &str,
    repo_canon: &Path,
    plan: StackSyncPlan,
    adapter: &dyn ForgeStackAdapter,
    secret_policy: SecretPolicy,
    gate: &dyn Fn(&[&str]) -> Result<(), CommandError>,
    progress: &dyn Fn(StackSyncProgressEvent),
) -> Result<StackSyncExecutionResult, CommandError> {
    let now = now_timestamp_string();
    let journal = StackSyncJournal {
        version: JOURNAL_VERSION,
        plan_id: plan.plan_id,
        created_at: now.clone(),
        updated_at: now,
        mode: plan.mode,
        forge_kind: plan.forge_kind,
        forge_repo: plan.forge_repo,
        remote_name: plan.remote_name,
        root_branch: plan.root_branch,
        branches: plan.branches,
        steps: plan.steps,
        receipts: Vec::new(),
        paused_for_secret_scan: false,
        paused_step_id: None,
        last_error: None,
        completed: false,
    };
    save_journal(repo_canon, &journal)?;
    run_journal(
        repo_path,
        repo_canon,
        journal,
        adapter,
        secret_policy,
        gate,
        progress,
    )
}

/// Resumes an interrupted or secret-scan-paused stack sync from `<git_dir>/waylode/stack-sync-journal.json`.
pub fn resume_stack_sync(
    repo_path: &str,
    secret_policy: SecretPolicy,
    abort: bool,
    gate: &dyn Fn(&[&str]) -> Result<(), CommandError>,
    progress: &dyn Fn(StackSyncProgressEvent),
) -> Result<StackSyncExecutionResult, CommandError> {
    let repo_canon = validate_repo(repo_path)?;
    let journal = load_journal(&repo_canon)?
        .ok_or_else(|| CommandError::from("No interrupted stack sync journal found to resume"))?;
    if abort {
        clear_journal(&repo_canon)?;
        return Ok(StackSyncExecutionResult {
            plan_id: journal.plan_id,
            mode: journal.mode,
            forge_kind: journal.forge_kind,
            completed: false,
            paused_for_secret_scan: false,
            paused_step_id: None,
            failed_step_id: None,
            error: Some("Interrupted stack sync journal discarded.".to_string()),
            steps: journal.steps,
            receipts: journal.receipts,
        });
    }
    let adapter = stack_adapter_for(repo_path, &journal.forge_repo);
    run_journal(
        repo_path,
        &repo_canon,
        journal,
        adapter.as_ref(),
        secret_policy,
        gate,
        progress,
    )
}

/// Testable resume entry point accepting an injected [`ForgeStackAdapter`].
pub fn resume_stack_sync_with_adapter(
    repo_path: &str,
    repo_canon: &Path,
    adapter: &dyn ForgeStackAdapter,
    secret_policy: SecretPolicy,
    abort: bool,
    gate: &dyn Fn(&[&str]) -> Result<(), CommandError>,
    progress: &dyn Fn(StackSyncProgressEvent),
) -> Result<StackSyncExecutionResult, CommandError> {
    let journal = load_journal(repo_canon)?
        .ok_or_else(|| CommandError::from("No interrupted stack sync journal found to resume"))?;
    if abort {
        clear_journal(repo_canon)?;
        return Ok(StackSyncExecutionResult {
            plan_id: journal.plan_id,
            mode: journal.mode,
            forge_kind: journal.forge_kind,
            completed: false,
            paused_for_secret_scan: false,
            paused_step_id: None,
            failed_step_id: None,
            error: Some("Interrupted stack sync journal discarded.".to_string()),
            steps: journal.steps,
            receipts: journal.receipts,
        });
    }
    run_journal(
        repo_path,
        repo_canon,
        journal,
        adapter,
        secret_policy,
        gate,
        progress,
    )
}

fn collect_pr_links(journal: &StackSyncJournal) -> HashMap<String, (u64, String)> {
    let mut map = HashMap::new();
    for b in &journal.branches {
        if let Some(num) = b.existing_pr_number {
            map.insert(
                b.branch.clone(),
                (num, b.existing_pr_url.clone().unwrap_or_default()),
            );
        }
    }
    // Map step_id -> branch for lookup of receipts created during Pass 1.
    let step_branch: HashMap<&str, &str> = journal
        .steps
        .iter()
        .filter_map(|s| s.branch.as_deref().map(|b| (s.id.as_str(), b)))
        .collect();
    for receipt in &journal.receipts {
        if let Some(num) = receipt.pr_number {
            if let Some(branch) = step_branch.get(receipt.step_id.as_str()) {
                let url = receipt.pr_url.clone().unwrap_or_default();
                map.insert((*branch).to_string(), (num, url));
            }
        }
    }
    map
}

fn run_journal(
    repo_path: &str,
    repo_canon: &Path,
    mut journal: StackSyncJournal,
    adapter: &dyn ForgeStackAdapter,
    secret_policy: SecretPolicy,
    gate: &dyn Fn(&[&str]) -> Result<(), CommandError>,
    progress: &dyn Fn(StackSyncProgressEvent),
) -> Result<StackSyncExecutionResult, CommandError> {
    journal.paused_for_secret_scan = false;
    journal.paused_step_id = None;
    journal.last_error = None;

    let pr_noun_short = match journal.forge_kind {
        ForgeKind::GitLab => "MR",
        ForgeKind::GitHub | ForgeKind::Bitbucket => "PR",
    };

    for idx in 0..journal.steps.len() {
        if matches!(
            journal.steps[idx].status,
            StackSyncStepStatus::Completed | StackSyncStepStatus::Skipped
        ) {
            continue;
        }

        journal.steps[idx].status = StackSyncStepStatus::Running;
        journal.steps[idx].error = None;
        let step_snapshot = journal.steps[idx].clone();

        progress(StackSyncProgressEvent {
            repo_path: repo_path.to_string(),
            plan_id: journal.plan_id.clone(),
            step_id: step_snapshot.id.clone(),
            phase: step_snapshot.phase,
            status: StackSyncStepStatus::Running,
            message: step_snapshot.title.clone(),
            receipt: None,
        });

        let step_result = execute_one_step(
            repo_path,
            repo_canon,
            &journal,
            &step_snapshot,
            adapter,
            secret_policy,
            pr_noun_short,
            gate,
        );

        match step_result {
            Ok(receipt) => {
                journal.steps[idx].status = StackSyncStepStatus::Completed;
                journal.steps[idx].error = None;
                journal.receipts.push(receipt.clone());
                journal.updated_at = now_timestamp_string();
                save_journal(repo_canon, &journal)?;

                progress(StackSyncProgressEvent {
                    repo_path: repo_path.to_string(),
                    plan_id: journal.plan_id.clone(),
                    step_id: step_snapshot.id.clone(),
                    phase: step_snapshot.phase,
                    status: StackSyncStepStatus::Completed,
                    message: format!("Completed: {}", step_snapshot.title),
                    receipt: Some(receipt),
                });
            }
            Err(err) if err.kind() == IpcErrorKind::SecretScanBlocked => {
                let msg = err.into_message();
                journal.steps[idx].status = StackSyncStepStatus::PausedSecretScan;
                journal.steps[idx].error = Some(msg.clone());
                journal.paused_for_secret_scan = true;
                journal.paused_step_id = Some(step_snapshot.id.clone());
                journal.last_error = Some(msg.clone());
                journal.updated_at = now_timestamp_string();
                save_journal(repo_canon, &journal)?;

                progress(StackSyncProgressEvent {
                    repo_path: repo_path.to_string(),
                    plan_id: journal.plan_id.clone(),
                    step_id: step_snapshot.id.clone(),
                    phase: step_snapshot.phase,
                    status: StackSyncStepStatus::PausedSecretScan,
                    message: format!("Paused (secret scan): {msg}"),
                    receipt: None,
                });

                return Ok(StackSyncExecutionResult {
                    plan_id: journal.plan_id,
                    mode: journal.mode,
                    forge_kind: journal.forge_kind,
                    completed: false,
                    paused_for_secret_scan: true,
                    paused_step_id: journal.paused_step_id,
                    failed_step_id: None,
                    error: Some(msg),
                    steps: journal.steps,
                    receipts: journal.receipts,
                });
            }
            Err(err) => {
                let msg = err.into_message();
                journal.steps[idx].status = StackSyncStepStatus::Failed;
                journal.steps[idx].error = Some(msg.clone());
                journal.last_error = Some(msg.clone());
                journal.updated_at = now_timestamp_string();
                save_journal(repo_canon, &journal)?;

                progress(StackSyncProgressEvent {
                    repo_path: repo_path.to_string(),
                    plan_id: journal.plan_id.clone(),
                    step_id: step_snapshot.id.clone(),
                    phase: step_snapshot.phase,
                    status: StackSyncStepStatus::Failed,
                    message: format!("Failed: {msg}"),
                    receipt: None,
                });

                return Ok(StackSyncExecutionResult {
                    plan_id: journal.plan_id,
                    mode: journal.mode,
                    forge_kind: journal.forge_kind,
                    completed: false,
                    paused_for_secret_scan: false,
                    paused_step_id: None,
                    failed_step_id: Some(step_snapshot.id),
                    error: Some(msg),
                    steps: journal.steps,
                    receipts: journal.receipts,
                });
            }
        }
    }

    journal.completed = true;
    journal.updated_at = now_timestamp_string();
    clear_journal(repo_canon)?;

    Ok(StackSyncExecutionResult {
        plan_id: journal.plan_id,
        mode: journal.mode,
        forge_kind: journal.forge_kind,
        completed: true,
        paused_for_secret_scan: false,
        paused_step_id: None,
        failed_step_id: None,
        error: None,
        steps: journal.steps,
        receipts: journal.receipts,
    })
}

#[allow(clippy::too_many_arguments)]
fn execute_one_step(
    repo_path: &str,
    repo_canon: &Path,
    journal: &StackSyncJournal,
    step: &StackSyncStep,
    adapter: &dyn ForgeStackAdapter,
    secret_policy: SecretPolicy,
    pr_noun_short: &str,
    gate: &dyn Fn(&[&str]) -> Result<(), CommandError>,
) -> Result<StackSyncReceipt, CommandError> {
    let completed_at = now_timestamp_string();
    match &step.kind {
        StackSyncStepKind::FetchDefault {
            remote,
            default_branch,
        } => {
            validate_ref_name(remote)?;
            validate_ref_name(default_branch)?;
            gate(&["git", "fetch", remote.as_str()])?;
            // GitWriter::fetch acquires and releases repo_mutation_lock internally.
            let mut output = GitWriter::fetch(repo_path, Some(remote))?;

            // Fast-forward local default branch if checked out or via update-ref when not checked out.
            let remote_ref = format!("{remote}/{default_branch}");
            if git_text(repo_canon, &["rev-parse", "--verify", &remote_ref]).is_ok() {
                let repo_lock = repo_mutation_lock(repo_canon);
                let _guard = repo_lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let current = crate::engine::git_reader::head_branch(repo_canon)?;
                if current.as_deref() == Some(default_branch.as_str()) {
                    gate(&["git", "merge", "--ff-only", remote_ref.as_str()])?;
                    if let Ok(ff_out) = git_text(repo_canon, &["merge", "--ff-only", &remote_ref]) {
                        if !ff_out.trim().is_empty() {
                            output = format!("{output}\n{}", ff_out.trim());
                        }
                    }
                } else {
                    let refspec = format!("{default_branch}:{default_branch}");
                    gate(&["git", "fetch", remote.as_str(), refspec.as_str()])?;
                    let _ = git_text(repo_canon, &["fetch", remote, &refspec]);
                }
            }

            Ok(StackSyncReceipt {
                step_id: step.id.clone(),
                completed_at,
                push_lease_oid: None,
                pr_number: None,
                pr_url: None,
                retarget_base: None,
                nav_table_updated: false,
                deleted_branch: None,
                output: output.trim().to_string(),
            })
        }

        StackSyncStepKind::RestackBranch {
            branch,
            onto,
            fork_point,
        } => {
            // Acquire repo_mutation_lock strictly for this single Git restack step.
            let repo_lock = repo_mutation_lock(repo_canon);
            let _guard = repo_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            validate_ref_name(branch)?;
            validate_ref_name(onto)?;
            let upstream =
                GitWriter::prepare_restack(repo_canon, branch, onto, fork_point.as_deref())?;
            let planned = [
                "git",
                "rebase",
                "--onto",
                onto.as_str(),
                upstream.as_str(),
                branch.as_str(),
            ];
            gate(&planned)?;
            let output = GitWriter::execute_restack(repo_canon, branch, onto, &upstream)?;
            Ok(StackSyncReceipt {
                step_id: step.id.clone(),
                completed_at,
                push_lease_oid: None,
                pr_number: None,
                pr_url: None,
                retarget_base: None,
                nav_table_updated: false,
                deleted_branch: None,
                output: output.trim().to_string(),
            })
        }

        StackSyncStepKind::PushBranch {
            remote,
            branch,
            force_with_lease,
        } => {
            crate::engine::process::mark_user_action(repo_path);
            let args = GitWriter::plan_push(
                repo_path,
                remote.as_deref(),
                Some(branch),
                *force_with_lease,
            )?;
            let argv: Vec<&str> = std::iter::once("git")
                .chain(args.iter().map(String::as_str))
                .collect();
            gate(&argv)?;
            let tip_oid = git_text(repo_canon, &["rev-parse", branch])
                .map(|s| s.trim().to_string())
                .ok();
            // GitWriter::push_planned_with_policy acquires and releases repo_mutation_lock internally.
            let output = GitWriter::push_planned_with_policy(repo_path, &args, secret_policy)?;
            Ok(StackSyncReceipt {
                step_id: step.id.clone(),
                completed_at,
                push_lease_oid: tip_oid,
                pr_number: None,
                pr_url: None,
                retarget_base: None,
                nav_table_updated: false,
                deleted_branch: None,
                output: output.trim().to_string(),
            })
        }

        StackSyncStepKind::CreatePr {
            branch,
            base_branch,
            title,
            draft,
        } => {
            // Remote forge call — repo_mutation_lock is NOT held.
            let pr_links = collect_pr_links(journal);
            let nav = build_stack_nav_table(
                &journal.root_branch,
                &journal.branches,
                branch,
                &pr_links,
                pr_noun_short,
            );
            let req = ForgeCreatePrRequest {
                title: title.clone(),
                body: upsert_stack_nav_body("", &nav),
                head_branch: branch.clone(),
                base_branch: base_branch.clone(),
                draft: *draft,
            };
            let created = adapter.create_pull_request(&journal.forge_repo, &req, gate)?;
            Ok(StackSyncReceipt {
                step_id: step.id.clone(),
                completed_at,
                push_lease_oid: None,
                pr_number: Some(created.number),
                pr_url: Some(created.url.clone()),
                retarget_base: None,
                nav_table_updated: false,
                deleted_branch: None,
                output: format!("Created #{} ({})", created.number, created.url),
            })
        }

        StackSyncStepKind::RetargetPr {
            branch: _,
            pr_number,
            old_base: _,
            new_base,
        } => {
            // Remote forge call — repo_mutation_lock is NOT held.
            let updated =
                adapter.retarget_pull_request(&journal.forge_repo, *pr_number, new_base, gate)?;
            Ok(StackSyncReceipt {
                step_id: step.id.clone(),
                completed_at,
                push_lease_oid: None,
                pr_number: Some(updated.number),
                pr_url: if updated.url.is_empty() {
                    None
                } else {
                    Some(updated.url)
                },
                retarget_base: Some(new_base.clone()),
                nav_table_updated: false,
                deleted_branch: None,
                output: format!("Retargeted #{pr_number} -> {new_base}"),
            })
        }

        StackSyncStepKind::UpdateNavTable { branch, pr_number } => {
            // Remote forge call — repo_mutation_lock is NOT held.
            let pr_links = collect_pr_links(journal);
            let resolved_number = pr_number
                .or_else(|| pr_links.get(branch).map(|(num, _)| *num))
                .ok_or_else(|| {
                    CommandError::from(format!(
                        "Cannot update navigation table for '{branch}': no PR/MR number recorded"
                    ))
                })?;

            // Fetch existing PR body so user-authored description text is preserved.
            let existing = adapter.get_pull_request(&journal.forge_repo, resolved_number)?;
            let nav = build_stack_nav_table(
                &journal.root_branch,
                &journal.branches,
                branch,
                &pr_links,
                pr_noun_short,
            );
            let updated_body = upsert_stack_nav_body(&existing.body, &nav);
            let edited = adapter.edit_pull_request_body(
                &journal.forge_repo,
                resolved_number,
                &updated_body,
                gate,
            )?;

            Ok(StackSyncReceipt {
                step_id: step.id.clone(),
                completed_at,
                push_lease_oid: None,
                pr_number: Some(resolved_number),
                pr_url: if edited.url.is_empty() {
                    (!existing.url.is_empty()).then_some(existing.url)
                } else {
                    Some(edited.url)
                },
                retarget_base: None,
                nav_table_updated: true,
                deleted_branch: None,
                output: format!("Updated stack nav table on #{resolved_number}"),
            })
        }

        StackSyncStepKind::DeleteMergedBranch { branch, force } => {
            validate_ref_name(branch)?;
            // If the merged branch is currently checked out, switch to root_branch first.
            let current = crate::engine::git_reader::head_branch(repo_canon)?;
            if current.as_deref() == Some(branch.as_str()) {
                let repo_lock = repo_mutation_lock(repo_canon);
                let _guard = repo_lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                gate(&["git", "checkout", journal.root_branch.as_str()])?;
                let _ = git_text(repo_canon, &["checkout", &journal.root_branch])?;
            }
            let argv_owned = GitWriter::delete_branch_argv(branch, *force)?;
            let argv: Vec<&str> = std::iter::once("git")
                .chain(argv_owned.iter().map(String::as_str))
                .collect();
            gate(&argv)?;
            // GitWriter::delete_branch acquires and releases repo_mutation_lock internally.
            let output = GitWriter::delete_branch(repo_path, branch, *force)?;
            Ok(StackSyncReceipt {
                step_id: step.id.clone(),
                completed_at,
                push_lease_oid: None,
                pr_number: None,
                pr_url: None,
                retarget_base: None,
                nav_table_updated: false,
                deleted_branch: Some(branch.clone()),
                output: output.trim().to_string(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct MockForgeAdapter {
        kind: ForgeKind,
        prs: Mutex<Vec<ForgePrRef>>,
        next_number: Mutex<u64>,
        fail_on_nav_table: Mutex<bool>,
        created_count: Mutex<usize>,
    }

    impl MockForgeAdapter {
        fn new(kind: ForgeKind, initial: Vec<ForgePrRef>) -> Self {
            let max_num = initial.iter().map(|p| p.number).max().unwrap_or(100);
            Self {
                kind,
                prs: Mutex::new(initial),
                next_number: Mutex::new(max_num + 1),
                fail_on_nav_table: Mutex::new(false),
                created_count: Mutex::new(0),
            }
        }
    }

    impl ForgeStackAdapter for MockForgeAdapter {
        fn kind(&self) -> ForgeKind {
            self.kind
        }

        fn list_pull_requests(
            &self,
            _repo: &ForgeRepoRef,
            state: &str,
        ) -> Result<Vec<ForgePrRef>, CommandError> {
            let prs = self.prs.lock().unwrap();
            if state == "all" {
                Ok(prs.clone())
            } else {
                Ok(prs
                    .iter()
                    .filter(|p| p.state.eq_ignore_ascii_case(state))
                    .cloned()
                    .collect())
            }
        }

        fn get_pull_request(
            &self,
            _repo: &ForgeRepoRef,
            number: u64,
        ) -> Result<ForgePrRef, CommandError> {
            self.prs
                .lock()
                .unwrap()
                .iter()
                .find(|p| p.number == number)
                .cloned()
                .ok_or_else(|| CommandError::from(format!("PR #{number} not found")))
        }

        fn create_pull_request(
            &self,
            repo: &ForgeRepoRef,
            req: &ForgeCreatePrRequest,
            gate: &dyn Fn(&[&str]) -> Result<(), CommandError>,
        ) -> Result<ForgePrRef, CommandError> {
            gate(&[
                "mock-forge",
                "pr",
                "create",
                &req.head_branch,
                &req.base_branch,
            ])?;
            let mut next = self.next_number.lock().unwrap();
            let number = *next;
            *next += 1;
            *self.created_count.lock().unwrap() += 1;
            let pr = ForgePrRef {
                number,
                url: format!("{}/pull/{number}", repo.html_url()),
                title: req.title.clone(),
                head_ref: req.head_branch.clone(),
                base_ref: req.base_branch.clone(),
                body: req.body.clone(),
                state: "OPEN".to_string(),
            };
            self.prs.lock().unwrap().push(pr.clone());
            Ok(pr)
        }

        fn retarget_pull_request(
            &self,
            _repo: &ForgeRepoRef,
            number: u64,
            new_base: &str,
            gate: &dyn Fn(&[&str]) -> Result<(), CommandError>,
        ) -> Result<ForgePrRef, CommandError> {
            let num_s = number.to_string();
            gate(&["mock-forge", "pr", "retarget", &num_s, new_base])?;
            let mut prs = self.prs.lock().unwrap();
            let pr = prs
                .iter_mut()
                .find(|p| p.number == number)
                .ok_or_else(|| CommandError::from("PR not found"))?;
            pr.base_ref = new_base.to_string();
            Ok(pr.clone())
        }

        fn edit_pull_request_body(
            &self,
            _repo: &ForgeRepoRef,
            number: u64,
            new_body: &str,
            gate: &dyn Fn(&[&str]) -> Result<(), CommandError>,
        ) -> Result<ForgePrRef, CommandError> {
            if *self.fail_on_nav_table.lock().unwrap() {
                return Err(CommandError::from("simulated network timeout in Pass 2"));
            }
            let num_s = number.to_string();
            gate(&["mock-forge", "pr", "edit-body", &num_s])?;
            let mut prs = self.prs.lock().unwrap();
            let pr = prs
                .iter_mut()
                .find(|p| p.number == number)
                .ok_or_else(|| CommandError::from("PR not found"))?;
            pr.body = new_body.to_string();
            Ok(pr.clone())
        }
    }

    fn run_git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git invocation");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_stacked_repo(remote_url: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let bare = tmp.path().join("remote.git");
        let work = tmp.path().join("repo");
        fs::create_dir_all(&bare).unwrap();
        fs::create_dir_all(&work).unwrap();

        run_git(&bare, &["init", "--bare", "-b", "main"]);
        run_git(&work, &["init", "-b", "main"]);
        run_git(&work, &["config", "user.name", "Stack Engineer"]);
        run_git(&work, &["config", "user.email", "stack@acme.org"]);
        run_git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
        // Also configure push/fetch URL or keep bare as origin; we pass NamedForgeRemote explicitly in tests.
        let _ = remote_url;

        fs::write(work.join("base.txt"), "v1\n").unwrap();
        run_git(&work, &["add", "base.txt"]);
        run_git(&work, &["commit", "-m", "init"]);
        run_git(&work, &["push", "-u", "origin", "main"]);

        // Branch 1 on main
        run_git(&work, &["checkout", "-b", "feat/b1"]);
        fs::write(work.join("b1.txt"), "b1\n").unwrap();
        run_git(&work, &["add", "b1.txt"]);
        run_git(&work, &["commit", "-m", "feat: b1"]);
        run_git(&work, &["push", "-u", "origin", "feat/b1"]);

        // Branch 2 on feat/b1
        run_git(&work, &["checkout", "-b", "feat/b2"]);
        fs::write(work.join("b2.txt"), "b2\n").unwrap();
        run_git(&work, &["add", "b2.txt"]);
        run_git(&work, &["commit", "-m", "feat: b2"]);

        let work_canon = work.canonicalize().unwrap();
        (tmp, bare, work_canon)
    }

    fn sample_forge_remote(kind: ForgeKind) -> NamedForgeRemote {
        let host = match kind {
            ForgeKind::GitHub => "github.com",
            ForgeKind::GitLab => "gitlab.com",
            ForgeKind::Bitbucket => "bitbucket.org",
        };
        NamedForgeRemote {
            remote_name: "origin".to_string(),
            repo: ForgeRepoRef {
                kind,
                host: host.to_string(),
                owner: "acme".to_string(),
                name: "waylode".to_string(),
                full_path: "acme/waylode".to_string(),
            },
        }
    }

    #[test]
    fn nav_table_upsert_preserves_user_text_and_eliminates_pending() {
        let branches = vec![
            StackSyncBranchItem {
                branch: "feat/b1".into(),
                base_branch: "main".into(),
                depth: 1,
                tip_oid: "111".into(),
                needs_push: false,
                force_with_lease: false,
                existing_pr_number: Some(10),
                existing_pr_url: Some("https://github.com/acme/waylode/pull/10".into()),
                existing_pr_base: Some("main".into()),
                existing_pr_title: Some("B1".into()),
                suggested_title: "B1".into(),
                merged: false,
            },
            StackSyncBranchItem {
                branch: "feat/b2".into(),
                base_branch: "feat/b1".into(),
                depth: 2,
                tip_oid: "222".into(),
                needs_push: false,
                force_with_lease: false,
                existing_pr_number: None,
                existing_pr_url: None,
                existing_pr_base: None,
                existing_pr_title: None,
                suggested_title: "B2".into(),
                merged: false,
            },
        ];

        let mut links = HashMap::new();
        links.insert(
            "feat/b1".to_string(),
            (10, "https://github.com/acme/waylode/pull/10".to_string()),
        );
        links.insert(
            "feat/b2".to_string(),
            (11, "https://github.com/acme/waylode/pull/11".to_string()),
        );

        let nav = build_stack_nav_table("main", &branches, "feat/b1", &links, "PR");
        assert!(!nav.contains("_pending_"));
        assert!(nav.contains("[#10](https://github.com/acme/waylode/pull/10)"));
        assert!(nav.contains("[#11](https://github.com/acme/waylode/pull/11)"));

        let user_body = "My custom explanation.\n\nTesting notes.";
        let merged = upsert_stack_nav_body(user_body, &nav);
        assert!(merged.contains("My custom explanation."));
        assert!(merged.contains("Testing notes."));
        assert_eq!(upsert_stack_nav_body(&merged, &nav), merged);
    }

    #[test]
    fn interrupt_after_pass1_and_resume_completes_pass2_without_duplicate_prs() {
        let (_tmp, _bare, work) = init_stacked_repo("https://github.com/acme/waylode.git");
        let work_str = work.to_str().unwrap();
        let remote = sample_forge_remote(ForgeKind::GitHub);

        // Existing PR #101 for feat/b1 with user-authored description.
        let adapter = MockForgeAdapter::new(
            ForgeKind::GitHub,
            vec![ForgePrRef {
                number: 101,
                url: "https://github.com/acme/waylode/pull/101".into(),
                title: "B1".into(),
                head_ref: "feat/b1".into(),
                base_ref: "main".into(),
                body: "Hand-written PR description for B1.".into(),
                state: "OPEN".into(),
            }],
        );
        // Simulate failure during Pass 2 nav-table update.
        *adapter.fail_on_nav_table.lock().unwrap() = true;

        let plan = plan_stack_sync_with_adapter(
            work_str,
            &work,
            &remote,
            &adapter,
            &StackSyncPlanOptions::default(),
        )
        .unwrap();
        assert!(!plan.has_existing_journal);
        assert!(plan.steps.iter().any(|s| matches!(
            &s.kind,
            StackSyncStepKind::CreatePr { branch, .. } if branch == "feat/b2"
        )));

        let gate = |_argv: &[&str]| Ok(());
        let events = Mutex::new(Vec::new());
        let first_run = execute_stack_sync_with_adapter(
            work_str,
            &work,
            plan,
            &adapter,
            SecretPolicy::Enforce,
            &gate,
            &|ev| events.lock().unwrap().push(ev),
        )
        .unwrap();

        // Pass 1 succeeded (PR #102 created), Pass 2 failed and left a valid journal.
        assert!(!first_run.completed);
        assert!(first_run
            .failed_step_id
            .as_deref()
            .unwrap()
            .starts_with("nav-table:"));
        assert_eq!(*adapter.created_count.lock().unwrap(), 1);

        let journal_file = journal_path_for(&work).unwrap();
        assert!(journal_file.exists());
        let journal_json = fs::read_to_string(&journal_file).unwrap();
        assert!(!journal_json.contains("PRIVATE-TOKEN"));
        assert!(!journal_json.contains("Authorization"));

        // Clear the simulated network failure and resume.
        *adapter.fail_on_nav_table.lock().unwrap() = false;
        let resumed = resume_stack_sync_with_adapter(
            work_str,
            &work,
            &adapter,
            SecretPolicy::Enforce,
            false,
            &gate,
            &|ev| events.lock().unwrap().push(ev),
        )
        .unwrap();

        assert!(resumed.completed);
        // Zero duplicate PRs created on resume!
        assert_eq!(*adapter.created_count.lock().unwrap(), 1);
        // Journal cleaned up after completion.
        assert!(!journal_file.exists());

        // Verify both PRs have complete nav tables with zero _pending_ and preserved user text.
        let pr101 = adapter.get_pull_request(&remote.repo, 101).unwrap();
        let pr102 = adapter.get_pull_request(&remote.repo, 102).unwrap();
        assert!(pr101.body.contains("Hand-written PR description for B1."));
        assert!(pr101
            .body
            .contains("[#101](https://github.com/acme/waylode/pull/101)"));
        assert!(pr101
            .body
            .contains("[#102](https://github.com/acme/waylode/pull/102)"));
        assert!(!pr101.body.contains("_pending_"));
        assert!(pr102
            .body
            .contains("[#101](https://github.com/acme/waylode/pull/101)"));
        assert!(pr102
            .body
            .contains("[#102](https://github.com/acme/waylode/pull/102)"));
        assert!(!pr102.body.contains("_pending_"));
    }

    #[test]
    fn post_merge_sync_restacks_retargets_and_deletes_merged_branch_on_gitlab() {
        let (_tmp, _bare, work) = init_stacked_repo("https://gitlab.com/acme/waylode.git");
        let work_str = work.to_str().unwrap();
        let remote = sample_forge_remote(ForgeKind::GitLab);

        // Push feat/b2 so it has an upstream and will need force-with-lease after restack.
        run_git(&work, &["push", "-u", "origin", "feat/b2"]);

        // Simulate feat/b1 being merged into main on remote (squash/ff merge + new commit on main).
        run_git(&work, &["checkout", "main"]);
        run_git(&work, &["merge", "--ff-only", "feat/b1"]);
        fs::write(work.join("main-extra.txt"), "extra\n").unwrap();
        run_git(&work, &["add", "main-extra.txt"]);
        run_git(&work, &["commit", "-m", "chore: extra commit on main"]);
        run_git(&work, &["push", "origin", "main"]);
        run_git(&work, &["checkout", "feat/b2"]);

        let adapter = MockForgeAdapter::new(
            ForgeKind::GitLab,
            vec![
                ForgePrRef {
                    number: 10,
                    url: "https://gitlab.com/acme/waylode/-/merge_requests/10".into(),
                    title: "B1".into(),
                    head_ref: "feat/b1".into(),
                    base_ref: "main".into(),
                    body: "MR 10".into(),
                    state: "MERGED".into(),
                },
                ForgePrRef {
                    number: 11,
                    url: "https://gitlab.com/acme/waylode/-/merge_requests/11".into(),
                    title: "B2".into(),
                    head_ref: "feat/b2".into(),
                    base_ref: "feat/b1".into(),
                    body: "Custom GitLab MR 11 notes.".into(),
                    state: "OPEN".into(),
                },
            ],
        );

        let options = StackSyncPlanOptions {
            mode: Some(StackSyncMode::PostMerge),
            delete_merged_branches: Some(true),
            ..Default::default()
        };
        let plan =
            plan_stack_sync_with_adapter(work_str, &work, &remote, &adapter, &options).unwrap();

        assert_eq!(plan.merged_branches, vec!["feat/b1"]);
        assert!(plan.steps.iter().any(|s| matches!(
            &s.kind,
            StackSyncStepKind::RestackBranch { branch, onto, .. }
            if branch == "feat/b2" && onto == "main"
        )));
        assert!(plan.steps.iter().any(|s| matches!(
            &s.kind,
            StackSyncStepKind::PushBranch { branch, force_with_lease: true, .. }
            if branch == "feat/b2"
        )));
        assert!(plan.steps.iter().any(|s| matches!(
            &s.kind,
            StackSyncStepKind::RetargetPr { pr_number: 11, new_base, .. }
            if new_base == "main"
        )));
        assert!(plan.steps.iter().any(|s| matches!(
            &s.kind,
            StackSyncStepKind::DeleteMergedBranch { branch, .. }
            if branch == "feat/b1"
        )));

        let gated_cmds = Mutex::new(Vec::<Vec<String>>::new());
        let gate = |argv: &[&str]| {
            gated_cmds
                .lock()
                .unwrap()
                .push(argv.iter().map(|s| (*s).to_string()).collect());
            Ok(())
        };

        let result = execute_stack_sync_with_adapter(
            work_str,
            &work,
            plan,
            &adapter,
            SecretPolicy::Enforce,
            &gate,
            &|_| {},
        )
        .unwrap();

        assert!(
            result.completed,
            "post-merge sync failed: {:?}",
            result.error
        );
        let mr11 = adapter.get_pull_request(&remote.repo, 11).unwrap();
        assert_eq!(mr11.base_ref, "main");
        assert!(mr11.body.contains("Custom GitLab MR 11 notes."));
        assert!(mr11
            .body
            .contains("[#11](https://gitlab.com/acme/waylode/-/merge_requests/11)"));
        assert!(!mr11.body.contains("_pending_"));

        // Verify merged local branch feat/b1 was deleted.
        let branches_out = git_text(&work, &["branch", "--list", "feat/b1"]).unwrap();
        assert!(branches_out.trim().is_empty());

        // Verify every push used --force-with-lease and --force-if-includes through the gate.
        let cmds = gated_cmds.lock().unwrap();
        assert!(cmds.iter().any(|c| {
            c.first().map(String::as_str) == Some("git")
                && c.get(1).map(String::as_str) == Some("push")
                && c.iter().any(|a| a == "--force-with-lease")
                && c.iter().any(|a| a == "--force-if-includes")
        }));
    }
}
