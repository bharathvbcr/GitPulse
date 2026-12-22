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
#[cfg(feature = "gui")]
use super::runner::{
    shared_campaign_runner, CampaignConsent, CampaignLaunch, MaviCampaignLauncher,
};
#[cfg(feature = "gui")]
use crate::commands::off_thread;
use crate::engine::git_cli::{git_text, validate_repo};
use crate::ipc_error::CommandError;
#[cfg(feature = "gui")]
use crate::ipc_error::IpcError;
use crate::ledger::ids;
use serde::{Deserialize, Serialize};
use std::path::Path;
#[cfg(feature = "gui")]
use std::sync::Arc;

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

#[cfg(feature = "gui")]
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

fn aggregate_campaign_status(sup: &CampaignDagSupervisor) -> &'static str {
    if sup.landed {
        return "landed";
    }
    if sup.dag.nodes.iter().any(|n| n.status == NodeStatus::Failed) {
        return "failed";
    }
    if sup
        .dag
        .nodes
        .iter()
        .any(|n| n.status == NodeStatus::Running)
    {
        return "running";
    }
    if !sup.dag.nodes.is_empty() && sup.dag.nodes.iter().all(|n| n.status == NodeStatus::Passed) {
        return "verified";
    }
    "pending"
}

pub fn to_dag_view(sup: &CampaignDagSupervisor) -> CampaignDagView {
    let nodes = sup
        .dag
        .nodes
        .iter()
        .map(|n| CampaignNodeView {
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
            status: status_label(n.status).to_string(),
            error: n.error.clone(),
            branch: n.branch.clone(),
            worktree_path: n.worktree_path.clone(),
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
        status: aggregate_campaign_status(sup).to_string(),
        max_parallel: sup.dag.max_concurrency,
        created_at: ids::iso8601_utc(sup.dag.created_at_ms),
        nodes,
    }
}

#[cfg(feature = "gui")]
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
        for sup in &mut sups {
            crate::engine::research_runtime::on_campaign_supervisor_tick(sup, now_ms);
        }
        Ok(sups.iter().map(to_dag_view).collect())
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
        let repo = validate_repo(&repo_path)?;
        let base_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "0000000000000000000000000000000000000000".to_string());
        let ms = ids::now_millis();
        let id = slug_campaign_id(&title, ms);
        let mut dag_nodes = Vec::with_capacity(nodes.len());
        for spec in nodes {
            let role = parse_role(&spec.role)?;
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
        let mut sup =
            CampaignDagSupervisor::new(dag).map_err(|e| CommandError::plain(e.to_string()))?;
        crate::engine::research_runtime::on_campaign_supervisor_tick(&mut sup, ms);
        save_supervisor(&sup).map_err(|e| CommandError::plain(e.to_string()))?;
        Ok(to_dag_view(&sup))
    })
    .await
}

/// Starts a persisted Campaign DAG in-process after verifying explicit launch
/// consent, provisioning isolated worktrees for ready nodes and spawning Mavi
/// sessions.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_campaign_start(
    app: tauri::AppHandle,
    mavi: tauri::State<'_, crate::mavi::MaviState>,
    repo_path: String,
    campaign_id: String,
    acknowledged: Option<bool>,
) -> Result<CampaignDagView, IpcError> {
    shared_campaign_runner().ensure_tauri_emitter(&app);
    let mavi = mavi.inner().clone();
    off_thread(move || {
        let consent = CampaignConsent::from_acknowledgement(acknowledged)?;
        let launcher = Arc::new(MaviCampaignLauncher::new(app, mavi));
        let sup = shared_campaign_runner().start_campaign_static(
            &repo_path,
            &campaign_id,
            None,
            CampaignLaunch { launcher, consent },
        )?;
        Ok(to_dag_view(&sup))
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
        Ok(to_dag_view(&sup))
    })
    .await
}

/// Lands a verified Campaign DAG onto `target_branch` (or the repository's
/// current branch) via `global_land_queue().submit_static`, recording real
/// commit OIDs and retiring temporary node worktrees and branches.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_campaign_land(
    app: tauri::AppHandle,
    repo_path: String,
    campaign_id: String,
    target_branch: Option<String>,
) -> Result<CampaignDagView, IpcError> {
    shared_campaign_runner().ensure_tauri_emitter(&app);
    off_thread(move || {
        let sup = shared_campaign_runner().land_campaign(
            &repo_path,
            &campaign_id,
            target_branch.as_deref(),
        )?;
        Ok(to_dag_view(&sup))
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

    let diff_patch = if let Some(wt_path) = node.worktree_path.as_deref() {
        if Path::new(wt_path).is_dir() {
            git_text(Path::new(wt_path), &["diff", &sup.dag.base_oid]).unwrap_or_default()
        } else if let Some(branch) = node.branch.as_deref() {
            let range = format!("{}..refs/heads/{branch}", sup.dag.base_oid);
            git_text(&repo, &["diff", &range]).unwrap_or_default()
        } else {
            String::new()
        }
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
