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
use super::evidence::{FailureStage, NodeEvidence};
use super::replay_bundle::{
    export_replay_bundle, BundleFailure, CampaignEventEntry, PolicyVerdictEntry,
    ReplayBundleRequest, ToolTraceEntry, MAX_BUNDLE_FIELD_BYTES,
};
#[cfg(feature = "gui")]
use super::runner::{check_launcher, shared_campaign_runner};
use super::runner::{input_of, prompt_for};
#[cfg(feature = "gui")]
use crate::commands::off_thread;
use crate::engine::git_cli::{git_text, git_text_capped, validate_repo};
use crate::engine::git_writer::is_full_oid;
use crate::engine::lane_hooks::program_refusal;
use crate::engine::worktree::is_runtime_state_artifact_path;
use crate::ipc_error::CommandError;
#[cfg(feature = "gui")]
use crate::ipc_error::IpcError;
use crate::ledger::ids;
use crate::trace::inputs::{InputKind, InputSet};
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
        let verified = sup
            .dag
            .nodes
            .last()
            .and_then(|n| sup.run.commits.get(&n.id));
        if let (Some(commit), Some(target)) = (verified, &sup.run.target_branch) {
            let (base, commit) = (short(&sup.dag.base_oid), short(commit));
            notes.push(format!(
                "Land fast-forwards {target} from {base} to the verified commit {commit}. The repository's checks run the changed code on this computer."
            ));
            notes.push(format!(
                "To read the change first: git diff {base} {commit}"
            ));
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
    let input = match index.checked_sub(1) {
        None => Some(&sup.dag.base_oid),
        Some(before) => sup.run.commits.get(&sup.dag.nodes[before].id),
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
        let repo = validate_repo(&repo_path)?;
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

/// Most untracked files a bundle names.
const MAX_UNTRACKED_NAMED: usize = 20;

/// What `node` changed since the campaign's base, and what that leaves out.
fn step_diff(
    repo: &Path,
    sup: &CampaignDagSupervisor,
    node: &CampaignNode,
    gaps: &mut Vec<String>,
) -> String {
    let base = &sup.dag.base_oid;
    let read = |dir: &Path, args: &[&str], gaps: &mut Vec<String>| match git_text_capped(
        dir,
        args,
        2 * MAX_BUNDLE_FIELD_BYTES,
    ) {
        Ok((text, cut)) => {
            if cut.is_some() {
                gaps.push(
                    "diff_patch is only the beginning of the change: Git's output was cut off."
                        .to_string(),
                );
            }
            text
        }
        Err(e) => {
            gaps.push(format!(
                "diff_patch is missing, not empty: Git couldn't read the change ({}).",
                e.into_message()
            ));
            String::new()
        }
    };
    // Git runs in no folder that only an imported record names, nor in one where
    // it would run a program that the step's agent could have changed.
    let lane = node
        .worktree_path
        .as_deref()
        .map(Path::new)
        .filter(|lane| !sup.run.imported && lane.is_dir());
    let lane = lane.filter(|lane| {
        let refused = program_refusal(lane);
        if let Some(why) = &refused {
            gaps.push(format!(
                "Nothing was read from the step's worktree, so what it left uncommitted is missing: {why}."
            ));
        }
        refused.is_none()
    });
    if let Some(lane) = lane {
        name_untracked(lane, gaps);
        return read(lane, &["diff", base], gaps);
    }
    let commit = sup
        .run
        .commits
        .get(&node.id)
        .filter(|commit| !sup.run.imported && is_full_oid(commit));
    let change = match (commit, &node.branch) {
        (Some(commit), _) => format!("{base}..{commit}"),
        (None, Some(branch)) => format!("{base}..refs/heads/{branch}"),
        (None, None) => {
            gaps.push(
                "There is no diff_patch: the step never had a branch or a worktree.".to_string(),
            );
            return String::new();
        }
    };
    read(repo, &["diff", &change], gaps)
}

/// Files that Git does not track are in no diff. Only their names are told.
fn name_untracked(lane: &Path, gaps: &mut Vec<String>) {
    let listed = git_text(lane, &["ls-files", "--others", "--exclude-standard", "-z"]);
    let listed = match listed {
        Ok(listed) => listed,
        Err(e) => {
            gaps.push(format!(
                "Whether diff_patch leaves out untracked files couldn't be determined ({}).",
                e.into_message()
            ));
            return;
        }
    };
    let names: Vec<&str> = listed
        .split('\0')
        .filter(|name| !name.is_empty() && !is_runtime_state_artifact_path(name))
        .collect();
    if names.is_empty() {
        return;
    }
    let shown = names[..names.len().min(MAX_UNTRACKED_NAMED)].join(", ");
    let more = names.len().saturating_sub(MAX_UNTRACKED_NAMED);
    gaps.push(format!(
        "diff_patch leaves out {} untracked file(s), whose content is not in this bundle: {shown}{}",
        names.len(),
        if more > 0 {
            format!(" and {more} more.")
        } else {
            ".".to_string()
        }
    ));
}

/// The prompt, and whether it was built again from the record.
fn step_prompt(
    sup: &CampaignDagSupervisor,
    index: usize,
    evidence: Option<&NodeEvidence>,
    gaps: &mut Vec<String>,
) -> (String, bool) {
    let node = &sup.dag.nodes[index];
    if sup.run.imported {
        gaps.push("The prompt is unknown: an earlier version of Waylode recorded this campaign inside the repository, where an agent could have changed the record.".to_string());
        return (String::new(), false);
    }
    if let Some(prompt) = evidence.and_then(|e| e.prompt.clone()) {
        if evidence.is_some_and(|e| e.prompt_truncated) {
            gaps.push(
                "prompt_spec is cut in the middle. Its digest in inputs is of the whole prompt."
                    .to_string(),
            );
        }
        return (prompt, false);
    }
    let started = node.started_at_ms.is_some();
    match input_of(sup, index).filter(|_| started) {
        Some(input) => {
            gaps.push(if evidence.is_some() {
                "prompt_spec is built again from the campaign's record (reconstructed): no prompt was kept, or the step failed before its agent was sent one.".to_string()
            } else {
                "prompt_spec is built again from the campaign's record (reconstructed): the version of Waylode that ran this step did not keep the prompt.".to_string()
            });
            (prompt_for(sup, index, input), true)
        }
        None => {
            gaps.push("There is no prompt: the step has not run.".to_string());
            (String::new(), false)
        }
    }
}

/// Why the step did not pass, or has not.
fn step_failure(
    sup: &CampaignDagSupervisor,
    node: &CampaignNode,
    evidence: Option<&NodeEvidence>,
    gaps: &mut Vec<String>,
) -> Option<BundleFailure> {
    if node.status == NodeStatus::Running {
        gaps.push(if sup.run.awaiting_commit.as_ref() == Some(&node.id) {
            "The step is not over: it waits for a person's commit.".to_string()
        } else {
            "The step is recorded as running: it still is, or Waylode quit or stopped during it."
                .to_string()
        });
    }
    if matches!(
        node.status,
        NodeStatus::Pending | NodeStatus::Running | NodeStatus::Passed
    ) {
        return None;
    }
    let stage = match evidence.and_then(|e| e.failure_stage) {
        Some(stage) => Some(stage.as_str()),
        None if node.status == NodeStatus::Cancelled => Some(FailureStage::Cancelled.as_str()),
        None if node.status == NodeStatus::Blocked => Some("blocked"),
        None => {
            gaps.push("At which stage the step failed was not recorded.".to_string());
            None
        }
    };
    Some(BundleFailure {
        stage: stage.map(str::to_string),
        message: node
            .error
            .clone()
            .unwrap_or_else(|| "no recorded error".to_string()),
    })
}

/// Names what was not seen of the step's agent.
fn name_unseen(node: &CampaignNode, evidence: Option<&NodeEvidence>, gaps: &mut Vec<String>) {
    let Some(evidence) = evidence else {
        if node.started_at_ms.is_some() {
            gaps.push("The reply, the tool calls and the inputs are unknown: the version of Waylode that ran this step did not keep them.".to_string());
        }
        return;
    };
    gaps.extend(evidence.gaps.iter().cloned());
    if evidence.prompt.is_some() && !evidence.trace_recorded {
        gaps.push("The reply and the tool calls are unknown: the step was cut off before they were recorded, or is still running.".to_string());
    }
    if evidence.reply_partial {
        gaps.push(
            "The agent did not finish its turn: reply is the last thing it said.".to_string(),
        );
    }
    if evidence.reply_truncated {
        gaps.push("reply is cut in the middle.".to_string());
    }
    if evidence.tools_dropped > 0 {
        gaps.push(format!(
            "{} tool call(s) are not in tool_trace: only the first and the last ones are kept.",
            evidence.tools_dropped
        ));
    }
    let missing: Vec<&str> = InputSet::from_json(&evidence.inputs)
        .missing()
        .into_iter()
        .map(InputKind::as_str)
        .collect();
    if !missing.is_empty() {
        gaps.push(format!(
            "Inputs that were not observed: {}.",
            missing.join(", ")
        ));
    }
}

/// Exports a deterministic, `dc_redact`-scrubbed Replay Bundle for `node_id`:
/// the prompt, reply and tool calls recorded when it ran, its change against the
/// campaign's base, and a list of what is not known.
pub fn export_campaign_replay_bundle_for_node(
    repo_path: &str,
    campaign_id: &str,
    node_id: &str,
) -> Result<ReplayBundleExport, CommandError> {
    let repo = validate_repo(repo_path)?;
    let sup = load_supervisor(repo_path, campaign_id)
        .map_err(|e| CommandError::plain(e.to_string()))?
        .ok_or_else(|| CommandError::plain(format!("campaign not found: {campaign_id}")))?;
    let (index, node) = sup
        .dag
        .nodes
        .iter()
        .enumerate()
        .find(|(_, n)| n.id == node_id)
        .ok_or_else(|| CommandError::plain(format!("campaign node not found: {node_id}")))?;
    // What an imported record says an agent did is the record's word.
    let evidence_of = |id: &str| sup.node_evidence(id).filter(|_| !sup.run.imported);
    let evidence = evidence_of(node_id);

    let mut gaps = Vec::new();
    let (prompt_spec, prompt_reconstructed) = step_prompt(&sup, index, evidence, &mut gaps);
    name_unseen(node, evidence, &mut gaps);
    let failure = step_failure(&sup, node, evidence, &mut gaps);
    let input = evidence
        .and_then(|e| e.input_commit.as_deref())
        .or_else(|| input_of(&sup, index).filter(|_| !sup.run.imported));
    let diff_patch = step_diff(&repo, &sup, node, &mut gaps);
    if !diff_patch.is_empty() && input.is_some_and(|input| input != sup.dag.base_oid) {
        gaps.push(
            "diff_patch is everything since base_commit_sha, with the steps before this one; this one started from input_commit_sha."
                .to_string(),
        );
    }
    let land_check = sup.run.land_check.clone().filter(|_| !sup.run.imported);
    if land_check.is_none() {
        gaps.push(
            "There is no check output: a campaign's steps run no checks. They run when it lands, and only a failure is kept."
                .to_string(),
        );
    }

    let verifiers = || {
        sup.dag
            .nodes
            .iter()
            .filter(|n| n.role == NodeRole::Verifier)
    };
    let policy_verdicts: Vec<PolicyVerdictEntry> = verifiers()
        .filter(|n| matches!(n.status, NodeStatus::Passed | NodeStatus::Failed))
        .map(|n| PolicyVerdictEntry {
            gate: "adversarial_verifier".to_string(),
            status: status_label(n.status).to_string(),
            reason: n
                .error
                .clone()
                .unwrap_or_else(|| "no recorded error".to_string()),
        })
        .collect();
    let tool_trace: Vec<ToolTraceEntry> = evidence
        .into_iter()
        .flat_map(|e| &e.tools)
        .map(|call| ToolTraceEntry {
            seq: call.seq,
            tool: call.tool.clone(),
            args_summary: call.args.clone(),
            outcome: call.outcome.as_str().to_string(),
            latency_ms: call.latency_ms,
            error: call.error.clone(),
            subagent: call.subagent,
        })
        .collect();
    let campaign_events: Vec<CampaignEventEntry> = sup
        .controller
        .bulletin()
        .entries()
        .iter()
        .filter(|e| e.author_lane == node.id || e.author_lane == sup.integrator_lane)
        .map(|e| CampaignEventEntry {
            seq: e.seq,
            kind: e.kind.clone(),
            body: e.body.clone(),
        })
        .collect();

    let bundle = export_replay_bundle(ReplayBundleRequest {
        campaign_id: sup.dag.id.clone(),
        node_id: node.id.clone(),
        task_id: node.task_id.clone(),
        prompt_spec,
        prompt_reconstructed,
        base_commit_sha: sup.dag.base_oid.clone(),
        input_commit_sha: input.map(str::to_string),
        diff_patch,
        verification_stdout: String::new(),
        verification_stderr: land_check.unwrap_or_default(),
        policy_verdicts,
        tool_trace,
        tool_trace_dropped: evidence.map_or(0, |e| e.tools_dropped),
        campaign_events,
        reply: evidence.and_then(|e| e.reply.clone()),
        verifier_reply: verifiers()
            .filter_map(|n| evidence_of(&n.id)?.reply.clone())
            .next_back(),
        inputs: evidence.map_or(serde_json::Value::Null, |e| e.inputs.clone()),
        failure,
        gaps,
        redacted_before: evidence
            .map_or(0, |e| usize::try_from(e.redactions).unwrap_or(usize::MAX)),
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
