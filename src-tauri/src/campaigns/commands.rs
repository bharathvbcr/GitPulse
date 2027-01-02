// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! IPC command adapters for Campaign DAGs and Replay Bundles.
//!
//! Declared `#[allow(dead_code)] pub async fn cmd_*` matching the Wave-3 IPC
//! contract (`#138`) so the frontend and Wave-3 integrator wire them 1:1.

use super::dag::{
    list_supervisor_records, load_supervisor, save_supervisor, CampaignDag, CampaignDagSupervisor,
    CampaignNode, NodeRole, NodeStatus,
};
use super::replay_bundle::{
    export_replay_bundle, PolicyVerdictEntry, ReplayBundleRequest, ToolTraceEntry,
};
use super::runner::check_launcher;
#[cfg(feature = "gui")]
use super::runner::shared_campaign_runner;
#[cfg(feature = "gui")]
use crate::commands::off_thread;
use crate::engine::git_cli::{git_text, validate_repo};
use crate::ipc_error::CommandError;
#[cfg(feature = "gui")]
use crate::ipc_error::IpcError;
use crate::ledger::ids;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Input node spec accepted by `cmd_campaign_create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CampaignNodeSpec {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub launcher: String,
    /// `"author"` or `"verifier"`.
    pub role: String,
}

/// Wire view of a single Campaign DAG node returned to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CampaignNodeView {
    pub id: String,
    pub title: String,
    pub task_id: Option<String>,
    pub depends_on: Vec<String>,
    pub launcher: String,
    pub role: String,
    pub status: String,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
}

/// Wire view of a Campaign DAG returned to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CampaignDagView {
    pub id: String,
    pub repo_path: String,
    pub title: String,
    pub status: String,
    pub max_parallel: usize,
    pub created_at: String,
    pub nodes: Vec<CampaignNodeView>,
    /// The only branch the campaign can land on; none if no branch was
    /// checked out when it was created.
    #[serde(default)]
    pub target_branch: Option<String>,
    /// What landed, what has not and what is kept, in words for the person.
    #[serde(default)]
    pub notes: Vec<String>,
}

/// Wire payload returned by `cmd_campaign_export_replay`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayBundleExport {
    pub bundle_id: String,
    pub campaign_id: String,
    pub node_id: String,
    pub base_sha: String,
    pub redacted_secrets_count: usize,
    pub bundle_json: String,
}

fn parse_role(raw: &str) -> Result<NodeRole, CommandError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "author" => Ok(NodeRole::Author),
        "verifier" => Ok(NodeRole::Verifier),
        other => Err(CommandError::plain(format!(
            "invalid campaign node role {other:?}: expected \"author\" or \"verifier\""
        ))),
    }
}

fn role_label(role: NodeRole) -> &'static str {
    match role {
        NodeRole::Author => "author",
        NodeRole::Verifier => "verifier",
    }
}

fn status_label(status: NodeStatus) -> &'static str {
    match status {
        NodeStatus::Pending => "pending",
        NodeStatus::Running => "running",
        NodeStatus::Passed => "passed",
        NodeStatus::Failed => "failed",
        NodeStatus::Blocked => "blocked",
        NodeStatus::Cancelled => "cancelled",
    }
}

/// `live` says whether this process is running or landing the campaign.
fn aggregate_campaign_status(sup: &CampaignDagSupervisor, live: bool) -> &'static str {
    let any = |status: NodeStatus| sup.dag.nodes.iter().any(|n| n.status == status);
    if sup.landed {
        "landed"
    } else if any(NodeStatus::Failed) {
        "failed"
    } else if any(NodeStatus::Cancelled) {
        "cancelled"
    } else if sup.run.imported {
        "imported"
    } else if !sup.dag.nodes.is_empty()
        && sup.dag.nodes.iter().all(|n| n.status == NodeStatus::Passed)
    {
        "verified"
    } else if sup.run.awaiting_commit.is_some() && !live {
        "waiting"
    } else if sup.run.started_at_ms.is_some() || any(NodeStatus::Running) {
        if live {
            "running"
        } else {
            "interrupted"
        }
    } else {
        "pending"
    }
}

const INTERRUPTED: &str = "Waylode quit or stopped while this agent was running.";

/// What a person needs to know about a started campaign that is not running.
fn statement(sup: &CampaignDagSupervisor, status: &str) -> Vec<String> {
    if sup.run.imported {
        return imported_statement(sup, status);
    }
    if let (Some(commit), Some(target)) = (&sup.run.landed_commit, &sup.run.landed_into) {
        let mut notes = vec![format!(
            "Landed commit {} into {target}.",
            commit.get(..12).unwrap_or(commit)
        )];
        notes.extend(sup.run.notes.iter().cloned());
        return notes;
    }
    if sup.run.started_at_ms.is_none() {
        return Vec::new();
    }
    if status == "running" {
        return sup.run.notes.clone();
    }
    let mut notes = vec!["Nothing has landed.".to_string()];
    if status == "verified" {
        let short = |oid: &str| oid.get(..12).unwrap_or(oid).to_string();
        let ends = sup.dag.terminal_verifiers();
        let commits: Vec<&String> = ends
            .iter()
            .filter_map(|n| sup.run.commits.get(&n.id))
            .collect();
        let base = short(&sup.dag.base_oid);
        match (commits.as_slice(), &sup.run.target_branch) {
            ([commit], Some(target)) => {
                let commit = short(commit);
                notes.push(format!(
                    "Land fast-forwards {target} from {base} to the verified commit {commit}. The repository's checks run the changed code on this computer."
                ));
                notes.push(format!(
                    "To read the change first: git diff {base} {commit}"
                ));
            }
            ([_, _, ..], Some(target)) => {
                let each: Vec<String> = commits.iter().map(|c| short(c)).collect();
                notes.push(format!(
                    "Land merges the {} verified commits {} into one and fast-forwards {target} from {base} to it: all of them land or none does. Each verifier read its own branch, not the merge. The repository's checks run the merged code on this computer.",
                    each.len(),
                    each.join(", ")
                ));
                match &sup.run.joined_commit {
                    Some(joined) => notes.push(format!(
                        "To read the change first: git diff {base} {}",
                        short(joined)
                    )),
                    None => notes.extend(
                        each.iter()
                            .map(|c| format!("To read a branch first: git diff {base} {c}")),
                    ),
                }
            }
            _ => {}
        }
    }
    for node in &sup.dag.nodes {
        let Some(branch) = &node.branch else {
            continue;
        };
        let name = if node.title.is_empty() {
            &node.id
        } else {
            &node.title
        };
        match node.worktree_path.as_deref() {
            Some(path) if Path::new(path).is_dir() => notes.push(format!(
                "Kept from \"{name}\": branch {branch}, worktree {path}."
            )),
            _ => notes.push(format!("Kept from \"{name}\": branch {branch}.")),
        }
    }
    notes.extend(sup.run.notes.iter().cloned());
    if status == "waiting" {
        notes.push(added_since_the_step(sup));
    }
    if status != "verified" && status != "waiting" {
        notes.push(
            "A started campaign does not run again. To try again, create a new one.".to_string(),
        );
    }
    notes
}

/// [`statement`] for a campaign that only an earlier version recorded. What it
/// says is the record's word, and no Git command runs on it.
fn imported_statement(sup: &CampaignDagSupervisor, status: &str) -> Vec<String> {
    let mut notes = vec![
        "An earlier version of Waylode recorded this campaign inside the repository, where an agent could have changed the record. Waylode shows what it says and does not start or land it."
            .to_string(),
    ];
    for node in &sup.dag.nodes {
        if let Some(branch) = &node.branch {
            notes.push(format!("Recorded for step '{}': branch {branch}.", node.id));
        }
    }
    if status == "imported" {
        notes.push(
            "To run it, create a new campaign. To keep work it left, read the branch and merge it yourself. Cancel marks this one as over, so that its worktrees can be moved; the old record stays where it is."
                .to_string(),
        );
    }
    notes
}

/// The commits Continue would take from the waiting step, which the agent may
/// have made itself: the person sees them before confirming.
fn added_since_the_step(sup: &CampaignDagSupervisor) -> String {
    const UNREADABLE: &str = "The commits added since the step couldn't be listed.";
    let Some(index) = sup
        .run
        .awaiting_commit
        .as_ref()
        .and_then(|id| sup.dag.nodes.iter().position(|n| n.id == *id))
    else {
        return UNREADABLE.to_string();
    };
    let node = &sup.dag.nodes[index];
    let input = if let Some(merged) = sup.run.merged_inputs.get(&node.id) {
        Some(merged)
    } else if node.depends_on.is_empty() {
        Some(&sup.dag.base_oid)
    } else if node.depends_on.len() == 1 {
        sup.run.commits.get(&node.depends_on[0])
    } else {
        None
    };
    let (Some(input), Some(lane)) = (input, &sup.dag.nodes[index].worktree_path) else {
        return UNREADABLE.to_string();
    };
    let range = format!("{input}..HEAD");
    match crate::engine::git_cli::git_text(
        Path::new(lane),
        &["log", "--max-count=20", "--format=%h %an: %s", &range],
    ) {
        Ok(log) if log.trim().is_empty() => {
            "No commit has been added since the step yet. After you commit, press Refresh."
                .to_string()
        }
        Ok(log) => format!(
            "Continue takes these commits, added since the step: {}. If you committed since, press Refresh.",
            log.lines().collect::<Vec<_>>().join("; ")
        ),
        Err(_) => UNREADABLE.to_string(),
    }
}

pub fn to_dag_view(sup: &CampaignDagSupervisor, live: bool) -> CampaignDagView {
    let status = aggregate_campaign_status(sup, live);
    let nodes = sup
        .dag
        .nodes
        .iter()
        .map(|n| {
            let waiting = !live && sup.run.awaiting_commit.as_deref() == Some(n.id.as_str());
            let cut_off = n.status == NodeStatus::Running && !live && !waiting;
            CampaignNodeView {
                id: n.id.clone(),
                title: if n.title.is_empty() {
                    n.id.clone()
                } else {
                    n.title.clone()
                },
                task_id: if n.task_id.is_empty() || n.task_id == n.id {
                    None
                } else {
                    Some(n.task_id.clone())
                },
                depends_on: n.depends_on.clone(),
                launcher: n.launcher.clone(),
                role: role_label(n.role).to_string(),
                status: if waiting && n.status == NodeStatus::Running {
                    "waiting"
                } else if cut_off {
                    status_label(NodeStatus::Failed)
                } else {
                    status_label(n.status)
                }
                .to_string(),
                error: if cut_off {
                    Some(INTERRUPTED.to_string())
                } else {
                    n.error.clone()
                },
                branch: n.branch.clone(),
                worktree_path: n.worktree_path.clone(),
            }
        })
        .collect();
    CampaignDagView {
        id: sup.dag.id.clone(),
        repo_path: sup.dag.repo_path.clone(),
        title: if sup.dag.title.is_empty() {
            sup.dag.id.clone()
        } else {
            sup.dag.title.clone()
        },
        status: status.to_string(),
        max_parallel: sup.dag.max_concurrency,
        created_at: ids::iso8601_utc(sup.dag.created_at_ms),
        nodes,
        target_branch: sup.run.target_branch.clone(),
        notes: statement(sup, status),
    }
}

/// [`to_dag_view`] as the app's own runner sees the campaign.
#[cfg(feature = "gui")]
pub(crate) fn current_view(sup: &CampaignDagSupervisor) -> CampaignDagView {
    let live = shared_campaign_runner().is_live(&sup.dag.repo_path, &sup.dag.id);
    to_dag_view(sup, live)
}

fn slug_campaign_id(title: &str, ms: u64) -> String {
    let mut slug: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while slug.contains("--") {
        slug = slug.replace("--", "-");
    }
    let trimmed = slug.trim_matches('-');
    let prefix = if trimmed.is_empty() {
        "campaign"
    } else {
        &trimmed[..trimmed.len().min(32)]
    };
    format!("{prefix}-{ms}")
}

/// Validates, initializes, and persists a new Campaign DAG for `repo_path`.
/// Shared by the desktop app, `waylode daemon`, CLI, and MCP draft creation.
pub fn create_campaign(
    repo_path: &str,
    title: String,
    max_parallel: usize,
    nodes: Vec<CampaignNodeSpec>,
) -> Result<CampaignDagSupervisor, CommandError> {
    let repo = validate_repo(repo_path)?;
    let base_oid = git_text(&repo, &["rev-parse", "HEAD"])?.trim().to_string();
    let ms = ids::now_millis();
    let id = slug_campaign_id(&title, ms);
    let mut dag_nodes = Vec::with_capacity(nodes.len());
    for spec in nodes {
        let role = parse_role(&spec.role)?;
        check_launcher(&spec.launcher)?;
        let task_id = spec
            .task_id
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| spec.id.clone());
        dag_nodes.push(CampaignNode {
            id: spec.id,
            title: spec.title,
            task_id,
            depends_on: spec.depends_on,
            launcher: spec.launcher,
            role,
            status: NodeStatus::Pending,
            proposal_id: None,
            lease_scopes: Vec::new(),
            error: None,
            started_at_ms: None,
            finished_at_ms: None,
            branch: None,
            worktree_path: None,
        });
    }
    let dag = CampaignDag {
        id,
        title,
        repo_path: repo.to_string_lossy().into_owned(),
        base_oid,
        max_concurrency: max_parallel,
        nodes: dag_nodes,
        created_at_ms: ms,
        updated_at_ms: ms,
    };
    dag.check_runnable().map_err(CommandError::plain)?;
    let mut sup =
        CampaignDagSupervisor::new(dag).map_err(|e| CommandError::plain(e.to_string()))?;
    sup.run.target_branch = git_text(&repo, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    crate::engine::research_runtime::on_campaign_supervisor_tick(&mut sup, ms);
    save_supervisor(&sup).map_err(|e| CommandError::plain(e.to_string()))?;
    Ok(sup)
}

/// Lists persisted Campaign DAGs for `repo_path`.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_campaign_list(
    app: tauri::AppHandle,
    repo_path: String,
) -> Result<Vec<CampaignDagView>, IpcError> {
    shared_campaign_runner().ensure_tauri_emitter(&app);
    off_thread(move || {
        let mut sups =
            list_supervisor_records(&repo_path).map_err(|e| CommandError::plain(e.to_string()))?;
        let now_ms = ids::now_millis();
        for sup in sups.iter_mut().filter(|sup| !sup.run.imported) {
            crate::engine::research_runtime::on_campaign_supervisor_tick(sup, now_ms);
        }
        Ok(sups.iter().map(current_view).collect())
    })
    .await
}

/// Validates, initializes, and persists a new Campaign DAG on the Task Board.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_campaign_create(
    app: tauri::AppHandle,
    repo_path: String,
    title: String,
    max_parallel: usize,
    nodes: Vec<CampaignNodeSpec>,
) -> Result<CampaignDagView, IpcError> {
    shared_campaign_runner().ensure_tauri_emitter(&app);
    off_thread(move || {
        let sup = create_campaign(&repo_path, title, max_parallel, nodes)?;
        Ok(current_view(&sup))
    })
    .await
}

/// Cancels a running/pending campaign node (or all active/pending nodes when
/// `node_id` is omitted), terminating live agent handles, releasing write
/// leases, blocking transitive dependents, and emitting `campaign-updated`.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_campaign_cancel(
    app: tauri::AppHandle,
    repo_path: String,
    campaign_id: String,
    node_id: Option<String>,
) -> Result<CampaignDagView, IpcError> {
    shared_campaign_runner().ensure_tauri_emitter(&app);
    off_thread(move || {
        let sup = shared_campaign_runner().cancel_node(
            &repo_path,
            &campaign_id,
            node_id.as_deref(),
            None,
        )?;
        Ok(current_view(&sup))
    })
    .await
}

/// Exports a deterministic, `dc_redact`-scrubbed Replay Bundle for `node_id`,
/// diffing the selected node's isolated worktree or branch against `base_oid`
/// rather than the main repository checkout.
pub fn export_campaign_replay_bundle_for_node(
    repo_path: &str,
    campaign_id: &str,
    node_id: &str,
) -> Result<ReplayBundleExport, CommandError> {
    let repo = validate_repo(repo_path)?;
    let sup = load_supervisor(repo_path, campaign_id)
        .map_err(|e| CommandError::plain(e.to_string()))?
        .ok_or_else(|| CommandError::plain(format!("campaign not found: {campaign_id}")))?;
    let node = sup
        .dag
        .nodes
        .iter()
        .find(|n| n.id == node_id)
        .ok_or_else(|| CommandError::plain(format!("campaign node not found: {node_id}")))?;

    // Git runs in no folder that only an imported record names.
    let lane = node
        .worktree_path
        .as_deref()
        .map(Path::new)
        .filter(|lane| !sup.run.imported && lane.is_dir());
    let diff_patch = if let Some(lane) = lane {
        git_text(lane, &["diff", &sup.dag.base_oid]).unwrap_or_default()
    } else if let Some(branch) = node.branch.as_deref() {
        let range = format!("{}..refs/heads/{branch}", sup.dag.base_oid);
        git_text(&repo, &["diff", &range]).unwrap_or_default()
    } else {
        String::new()
    };

    let policy_verdicts = vec![PolicyVerdictEntry {
        gate: "adversarial_verifier".to_string(),
        status: status_label(node.status).to_string(),
        reason: node
            .error
            .clone()
            .unwrap_or_else(|| "no recorded error".to_string()),
    }];
    let tool_trace: Vec<ToolTraceEntry> = sup
        .controller
        .bulletin()
        .entries()
        .iter()
        .filter(|e| e.author_lane == node.id || e.author_lane == sup.integrator_lane)
        .map(|e| ToolTraceEntry {
            seq: e.seq,
            tool: format!("campaign.{}", e.kind),
            args_summary: e.body.clone(),
            outcome: if e.kind == "node_failed" {
                "failed".to_string()
            } else {
                "ok".to_string()
            },
            latency_ms: 0,
        })
        .collect();

    let bundle = export_replay_bundle(ReplayBundleRequest {
        campaign_id: sup.dag.id.clone(),
        node_id: node.id.clone(),
        task_id: node.task_id.clone(),
        prompt_spec: if node.title.is_empty() {
            node.task_id.clone()
        } else {
            node.title.clone()
        },
        base_commit_sha: sup.dag.base_oid.clone(),
        diff_patch,
        verification_stdout: String::new(),
        verification_stderr: node.error.clone().unwrap_or_default(),
        policy_verdicts,
        tool_trace,
        created_at_utc: ids::iso8601_utc(sup.dag.updated_at_ms),
    });
    let bundle_json = serde_json::to_string_pretty(&bundle)
        .map_err(|e| CommandError::plain(format!("serialize replay bundle: {e}")))?;

    Ok(ReplayBundleExport {
        bundle_id: bundle.deterministic_digest,
        campaign_id: bundle.campaign_id,
        node_id: bundle.node_id,
        base_sha: bundle.base_commit_sha,
        redacted_secrets_count: bundle.redaction_hits,
        bundle_json,
    })
}

/// Exports a deterministic, `dc_redact`-scrubbed Replay Bundle for a campaign node.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_campaign_export_replay(
    repo_path: String,
    campaign_id: String,
    node_id: String,
) -> Result<ReplayBundleExport, IpcError> {
    off_thread(move || export_campaign_replay_bundle_for_node(&repo_path, &campaign_id, &node_id))
        .await
}
