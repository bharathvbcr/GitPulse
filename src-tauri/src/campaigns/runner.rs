// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! In-process Campaign DAG runner mirroring [`crate::engine::best_of_n::BestOfNCoordinator`].
//!
//! Drives [`CampaignDagSupervisor`] through its real lifecycle:
//! - explicit per-campaign launch consent (`CampaignConsent`) before spawning
//!   preapproved agent sessions,
//! - isolated Git worktree and `campaign/<dag_id>/<node_id>` branch provisioning
//!   under `<git-common-dir>/gitpulse/campaigns/<dag_id>/worktrees/<node_id>`,
//! - scheduling through `CampaignDagSupervisor::ready_nodes` and `start_node`
//!   so Studies 008 (`research-watchdog`) and 010 (`research-task-routing`)
//!   hooks execute when enabled,
//! - pluggable node launcher with completion callbacks, wall-clock timeouts,
//!   live `campaign-updated` event emission, and downstream dispatch up to
//!   `max_concurrency`, and
//! - verified campaign landing through `global_land_queue().submit_static`
//!   recording real Git commit OIDs in `CampaignController` and retiring
//!   temporary node worktrees and branches.

use super::commands::{to_dag_view, CampaignDagView};
use super::dag::{load_supervisor, save_supervisor, CampaignDagSupervisor, NodeRole, NodeStatus};
use crate::engine::campaign_formal::{LeaseMode, LeaseScope};
use crate::engine::git_cli::{git_captured, git_text, resolve_git_common_dir, validate_repo};
use crate::engine::git_writer::{
    record_commit_session_note, validate_ref_name, CommitSessionContext, GitWriter,
};
use crate::engine::land_queue::{global_land_queue, harness_policy_gate, LandError, LandRequest};
use crate::engine::worktree::{
    add_worktree_extended, remove_worktree, remove_worktree_argv, user_changed_paths,
};
use crate::harness::GateArgv;
use crate::ipc_error::CommandError;
use crate::ledger::ids;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;

/// Tauri event name emitted whenever persisted Campaign DAG state changes.
pub const CAMPAIGN_UPDATED_EVENT: &str = "campaign-updated";
/// Default wall-clock timeout per campaign node run (15 minutes).
pub const DEFAULT_NODE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Maximum uncommitted files auto-snapshotted on campaign land before failing closed.
const MAX_AUTO_SNAPSHOT_FILES: usize = 500;

/// Payload emitted on [`CAMPAIGN_UPDATED_EVENT`] whenever persisted campaign
/// state transitions so the frontend updates live without polling.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CampaignUpdatedEvent {
    pub repo_path: String,
    pub campaign: CampaignDagView,
}

/// Callback invoked whenever persisted campaign state transitions.
pub type CampaignUpdateEmitter = Arc<dyn Fn(CampaignUpdatedEvent) + Send + Sync>;

/// The user's explicit consent to start one Campaign DAG.
///
/// Every node agent in a campaign runs in Mavi's `"preapproved"` mode, so a
/// campaign may start only after the person acknowledges that for this
/// campaign. One consent starts one campaign: it is neither `Clone` nor
/// `Copy`, and runner start entry points take it by value.
#[derive(Debug)]
pub struct CampaignConsent {
    _private: (),
}

impl CampaignConsent {
    /// Accepts only an explicit `Some(true)` acknowledgement; missing or `false`
    /// is refused before any worktree is provisioned or any node is launched.
    pub fn from_acknowledgement(acknowledged: Option<bool>) -> Result<Self, CommandError> {
        if acknowledged == Some(true) {
            Ok(Self { _private: () })
        } else {
            Err(CommandError::plain(
                "A Campaign DAG runs node agents in preapproved mode; confirm launch consent explicitly to start it.",
            ))
        }
    }
}

/// Per-node proof, derived from a [`CampaignConsent`], that its campaign was
/// consented to. Only this module can mint one.
#[derive(Debug, Clone)]
pub struct CampaignNodeConsent(());

/// Request handed to a [`CampaignNodeLauncher`] to run one node inside its
/// isolated Git worktree.
#[derive(Debug, Clone)]
pub struct CampaignNodeLaunchRequest {
    pub campaign_id: String,
    pub node_id: String,
    pub task_id: String,
    pub title: String,
    pub role: NodeRole,
    pub repo_path: String,
    pub worktree_path: String,
    pub branch: String,
    pub launcher: String,
    /// Proof that the campaign this node belongs to was consented to.
    pub consent: CampaignNodeConsent,
}

/// Outcome reported when a launched campaign node finishes execution.
#[derive(Debug, Clone)]
pub struct CampaignNodeRunOutcome {
    pub passed: bool,
    pub error: Option<String>,
}

/// Called once with a launched node's outcome when its agent finishes.
pub type OnCampaignNodeComplete = Box<dyn FnOnce(CampaignNodeRunOutcome) + Send + 'static>;

/// Handle to a live campaign node agent session so cancellation or timeout can
/// terminate it cleanly.
pub struct ActiveCampaignNodeHandle {
    pub session_id: Option<String>,
    stop: Option<Box<dyn FnOnce() + Send>>,
    cancel_watchdog: Option<mpsc::Sender<()>>,
}

impl ActiveCampaignNodeHandle {
    pub fn new(session_id: Option<String>, stop: impl FnOnce() + Send + 'static) -> Self {
        Self {
            session_id,
            stop: Some(Box::new(stop)),
            cancel_watchdog: None,
        }
    }

    fn attach_watchdog_cancel(&mut self, cancel_tx: mpsc::Sender<()>) {
        self.cancel_watchdog = Some(cancel_tx);
    }

    pub fn terminate(mut self) {
        if let Some(cancel) = self.cancel_watchdog.take() {
            let _ = cancel.send(());
        }
        if let Some(stop) = self.stop.take() {
            stop();
        }
    }
}

impl Drop for ActiveCampaignNodeHandle {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel_watchdog.take() {
            let _ = cancel.send(());
        }
    }
}

/// Abstraction over Waylode's agent launcher path so production GUI builds
/// spawn real Mavi sessions while tests inject deterministic local stub launchers.
pub trait CampaignNodeLauncher: Send + Sync {
    fn launch(
        &self,
        req: CampaignNodeLaunchRequest,
        on_complete: OnCampaignNodeComplete,
    ) -> Result<ActiveCampaignNodeHandle, CommandError>;
}

/// How a campaign's nodes are launched, paired with the explicit consent that
/// authorizes preapproved execution.
pub struct CampaignLaunch {
    pub launcher: Arc<dyn CampaignNodeLauncher>,
    pub consent: CampaignConsent,
}

#[derive(Clone)]
enum RunnerRef {
    Arc(Arc<CampaignRunner>),
    Static(&'static CampaignRunner),
}

impl RunnerRef {
    fn as_ref(&self) -> &CampaignRunner {
        match self {
            Self::Arc(arc) => arc.as_ref(),
            Self::Static(runner) => runner,
        }
    }
}

struct ActiveCampaignLaunchState {
    launcher: Arc<dyn CampaignNodeLauncher>,
    consent: CampaignNodeConsent,
    worktree_parent_dir: Option<PathBuf>,
}

/// Coordinates in-process Campaign DAG execution over isolated worktrees and
/// [`crate::engine::land_queue::global_land_queue`].
pub struct CampaignRunner {
    supervisors: Mutex<BTreeMap<String, CampaignDagSupervisor>>,
    active_sessions: Mutex<BTreeMap<(String, String), ActiveCampaignNodeHandle>>,
    active_launches: Mutex<BTreeMap<String, ActiveCampaignLaunchState>>,
    on_campaign_updated: Mutex<Option<CampaignUpdateEmitter>>,
    node_timeout_ms: AtomicU64,
}

impl Default for CampaignRunner {
    fn default() -> Self {
        Self {
            supervisors: Mutex::new(BTreeMap::new()),
            active_sessions: Mutex::new(BTreeMap::new()),
            active_launches: Mutex::new(BTreeMap::new()),
            on_campaign_updated: Mutex::new(None),
            node_timeout_ms: AtomicU64::new(DEFAULT_NODE_TIMEOUT.as_millis() as u64),
        }
    }
}

impl CampaignRunner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures the per-node wall-clock timeout enforced on launched nodes.
    pub fn with_node_timeout(self, timeout: Duration) -> Self {
        self.set_node_timeout(timeout);
        self
    }

    /// Updates the per-node wall-clock timeout enforced on newly launched nodes.
    pub fn set_node_timeout(&self, timeout: Duration) {
        self.node_timeout_ms
            .store(timeout.as_millis() as u64, Ordering::Relaxed);
    }

    /// Returns the configured per-node wall-clock timeout.
    pub fn node_timeout(&self) -> Duration {
        Duration::from_millis(self.node_timeout_ms.load(Ordering::Relaxed))
    }

    /// Creates a runner with an injected campaign-update emitter (used by tests).
    pub fn with_update_emitter(emitter: CampaignUpdateEmitter) -> Self {
        let runner = Self::new();
        runner.set_update_emitter(emitter);
        runner
    }

    /// Installs or replaces the callback invoked after persisted campaign transitions.
    pub fn set_update_emitter(&self, emitter: CampaignUpdateEmitter) {
        *self
            .on_campaign_updated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(emitter);
    }

    /// Wires a Tauri [`tauri::AppHandle`] emitter into the runner once so
    /// asynchronous completion callbacks push [`CAMPAIGN_UPDATED_EVENT`] to the UI.
    #[cfg(feature = "gui")]
    pub fn ensure_tauri_emitter(&self, app: &tauri::AppHandle) {
        use tauri::Emitter;
        let mut guard = self
            .on_campaign_updated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_none() {
            let app_handle = app.clone();
            *guard = Some(Arc::new(move |event: CampaignUpdatedEvent| {
                let _ = app_handle.emit(CAMPAIGN_UPDATED_EVENT, &event);
            }));
        }
    }

    fn emit_campaign_updated(&self, sup: &CampaignDagSupervisor) {
        let emitter = self
            .on_campaign_updated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(emit) = emitter {
            emit(CampaignUpdatedEvent {
                repo_path: sup.dag.repo_path.clone(),
                campaign: to_dag_view(sup),
            });
        }
    }

    /// Starts (or resumes) a persisted Campaign DAG, provisioning isolated
    /// worktrees for ready nodes and dispatching them via `launch.launcher`.
    pub fn start_campaign(
        self: &Arc<Self>,
        repo_path: &str,
        campaign_id: &str,
        worktree_parent_dir: Option<&Path>,
        launch: CampaignLaunch,
    ) -> Result<CampaignDagSupervisor, CommandError> {
        start_campaign_inner(
            RunnerRef::Arc(Arc::clone(self)),
            repo_path,
            campaign_id,
            worktree_parent_dir,
            launch,
        )
    }

    /// `'static` companion to [`Self::start_campaign`] for the process-wide
    /// shared runner used by Tauri IPC commands.
    pub fn start_campaign_static(
        &'static self,
        repo_path: &str,
        campaign_id: &str,
        worktree_parent_dir: Option<&Path>,
        launch: CampaignLaunch,
    ) -> Result<CampaignDagSupervisor, CommandError> {
        start_campaign_inner(
            RunnerRef::Static(self),
            repo_path,
            campaign_id,
            worktree_parent_dir,
            launch,
        )
    }

    /// Cancels a single `node_id` (or all active/pending nodes when `node_id` is
    /// `None`), terminating live agent handles, releasing write leases, blocking
    /// transitive dependents, persisting supervisor JSON, and emitting
    /// `campaign-updated`.
    pub fn cancel_node(
        &self,
        repo_path: &str,
        campaign_id: &str,
        node_id: Option<&str>,
        reason: Option<String>,
    ) -> Result<CampaignDagSupervisor, CommandError> {
        let repo = validate_repo(repo_path)?;
        crate::repository_trust::require(&repo)?;
        let repo_canon = repo.to_string_lossy().into_owned();
        let sup = self.load_or_get_supervisor(&repo_canon, campaign_id)?;
        let target_ids: Vec<String> = match node_id {
            Some(id) => vec![id.to_string()],
            None => sup
                .dag
                .nodes
                .iter()
                .filter(|n| matches!(n.status, NodeStatus::Running | NodeStatus::Pending))
                .map(|n| n.id.clone())
                .collect(),
        };

        // Terminate active handles before mutating state.
        for id in &target_ids {
            if let Some(handle) = self
                .active_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&(campaign_id.to_string(), id.clone()))
            {
                handle.terminate();
            }
        }

        let now_ms = ids::now_millis();
        let updated = {
            let mut guard = self
                .supervisors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let stored = guard.entry(campaign_id.to_string()).or_insert(sup);
            for id in &target_ids {
                let status = stored
                    .dag
                    .nodes
                    .iter()
                    .find(|n| n.id == *id)
                    .map(|n| n.status);
                if matches!(status, Some(NodeStatus::Running | NodeStatus::Pending)) {
                    stored
                        .cancel_node(id, reason.clone(), now_ms)
                        .map_err(|e| CommandError::plain(e.to_string()))?;
                } else if node_id.is_some() {
                    // Explicit single-node cancel on an invalid state surfaces the error.
                    stored
                        .cancel_node(id, reason.clone(), now_ms)
                        .map_err(|e| CommandError::plain(e.to_string()))?;
                }
            }
            if stored.dag.running_count() == 0 && stored.ready_nodes().is_empty() {
                self.active_launches
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(campaign_id);
            }
            stored.clone()
        };

        save_supervisor(&updated).map_err(|e| CommandError::plain(e.to_string()))?;
        self.emit_campaign_updated(&updated);
        Ok(updated)
    }

    /// Lands a verified campaign onto `target_branch` (or the repository's
    /// current branch when `None`) through `global_land_queue().submit_static`,
    /// records the real landed commit OIDs in `CampaignController`, and retires
    /// all temporary node worktrees and branches.
    pub fn land_campaign(
        &self,
        repo_path: &str,
        campaign_id: &str,
        target_branch: Option<&str>,
    ) -> Result<CampaignDagSupervisor, CommandError> {
        let repo = validate_repo(repo_path)?;
        crate::repository_trust::require(&repo)?;
        let repo_canon = repo.to_string_lossy().into_owned();
        let mut sup = self.load_or_get_supervisor(&repo_canon, campaign_id)?;

        sup.dag
            .check_adversarial_verifier_gate()
            .map_err(|e| CommandError::plain(e.to_string()))?;

        if sup.landed {
            return Err(CommandError::plain(format!(
                "Campaign '{campaign_id}' has already been landed."
            )));
        }

        let target = match target_branch.map(str::trim).filter(|s| !s.is_empty()) {
            Some(b) => b.to_string(),
            None => git_text(&repo, &["symbolic-ref", "--short", "HEAD"])
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "main".to_string()),
        };

        let topo_order = sup
            .dag
            .validate()
            .map_err(|e| CommandError::plain(e.to_string()))?;

        let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(&repo, argv);
        let mut landed_any_commit = false;

        for node_id in &topo_order {
            let Some(node_snapshot) = sup.dag.nodes.iter().find(|n| n.id == *node_id).cloned()
            else {
                continue;
            };
            if node_snapshot.role != NodeRole::Author {
                continue;
            }
            let Some(branch) = node_snapshot.branch.clone() else {
                continue;
            };
            let session = CommitSessionContext {
                session_id: format!("campaign:{}:{}", sup.dag.id, node_snapshot.id),
                actor_kind: if node_snapshot.launcher.trim().is_empty() {
                    "agent".to_string()
                } else {
                    node_snapshot.launcher.trim().to_string()
                },
                transcript_path: None,
                summary: Some(format!(
                    "Campaign {} node {} ({}) from {}",
                    sup.dag.id, node_snapshot.id, node_snapshot.launcher, branch
                )),
            };

            if let Some(wt_path) = node_snapshot.worktree_path.as_deref() {
                if Path::new(wt_path).is_dir() {
                    snapshot_dirty_node_worktree(
                        &node_snapshot.id,
                        wt_path,
                        &branch,
                        &session,
                        &mut gate,
                    )?;
                }
            }

            let branch_ref = format!("refs/heads/{branch}^{{commit}}");
            let Ok(source_oid) = git_text(&repo, &["rev-parse", "--verify", &branch_ref])
                .map(|s| s.trim().to_string())
            else {
                continue;
            };

            let commits_ahead = git_text(
                &repo,
                &[
                    "rev-list",
                    "--count",
                    &format!("refs/heads/{target}..refs/heads/{branch}"),
                ],
            )
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(0);

            if commits_ahead == 0 {
                continue;
            }

            // Ensure a formal proposal exists on CampaignController for this author node.
            let proposal_id = match node_snapshot.proposal_id {
                Some(pid) => Some(pid),
                None => {
                    let changed = collect_branch_changed_files(&repo, &target, &branch);
                    if !changed.is_empty() {
                        if node_snapshot.lease_scopes.is_empty() {
                            acquire_file_leases_for_node(&mut sup, &node_snapshot.id, &changed)?;
                        }
                        let parent = sup.controller.target_oid().to_string();
                        let refs: Vec<&str> = changed.iter().map(String::as_str).collect();
                        let pid = sup
                            .controller
                            .stage_proposal(&node_snapshot.id, &parent, &refs)
                            .map_err(|e| CommandError::plain(format!("{e:?}")))?;
                        if let Some(n) = sup.dag.nodes.iter_mut().find(|n| n.id == node_snapshot.id)
                        {
                            n.proposal_id = Some(pid);
                        }
                        Some(pid)
                    } else {
                        None
                    }
                }
            };

            let mut req = LandRequest::new(&repo, &branch, &target, &source_oid);
            req.verify_in_scratch = true;
            req.session = Some(session.clone());

            let landed = global_land_queue()
                .submit_static(req)
                .map_err(|err| map_land_error_to_command_error(&node_snapshot.id, err))?;

            if let Some(reverted_by) = landed.reverted_by.as_deref() {
                return Err(CommandError::plain(format!(
                    "Cannot land campaign node '{}': branch '{}' was previously landed and reverted by {reverted_by}.",
                    node_snapshot.id, branch
                )));
            }

            let _ = record_commit_session_note(&repo, &landed.landed_oid, Some(&session));

            if let Some(pid) = proposal_id {
                sup.land_campaign_step(pid, &landed.landed_oid)
                    .map_err(|e| CommandError::plain(e.to_string()))?;
            }
            landed_any_commit = true;
        }

        if !landed_any_commit {
            return Err(CommandError::plain(format!(
                "Cannot land campaign '{campaign_id}': no author node has commits ahead of '{target}'."
            )));
        }

        let now_ms = ids::now_millis();
        sup.mark_landed(now_ms)
            .map_err(|e| CommandError::plain(e.to_string()))?;

        // Terminate any lingering handles and retire all temporary node worktrees and branches.
        self.terminate_campaign_sessions(campaign_id);
        for node in &sup.dag.nodes {
            retire_node_lane(
                &repo_canon,
                node.worktree_path.as_deref(),
                node.branch.as_deref(),
                &mut gate,
            );
        }
        if let Ok(common) = resolve_git_common_dir(&repo) {
            let wt_dir = common
                .join("gitpulse")
                .join("campaigns")
                .join(&sup.dag.id)
                .join("worktrees");
            let _ = std::fs::remove_dir(&wt_dir);
            let camp_dir = common.join("gitpulse").join("campaigns").join(&sup.dag.id);
            let _ = std::fs::remove_dir(&camp_dir);
        }

        save_supervisor(&sup).map_err(|e| CommandError::plain(e.to_string()))?;
        self.supervisors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(campaign_id.to_string(), sup.clone());
        self.active_launches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(campaign_id);
        self.emit_campaign_updated(&sup);
        Ok(sup)
    }

    fn load_or_get_supervisor(
        &self,
        repo_canon: &str,
        campaign_id: &str,
    ) -> Result<CampaignDagSupervisor, CommandError> {
        if let Some(cached) = self
            .supervisors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(campaign_id)
            .cloned()
        {
            if Path::new(&cached.dag.repo_path) == Path::new(repo_canon) {
                return Ok(cached);
            }
        }
        let loaded = load_supervisor(repo_canon, campaign_id)
            .map_err(|e| CommandError::plain(e.to_string()))?
            .ok_or_else(|| CommandError::plain(format!("campaign not found: {campaign_id}")))?;
        self.supervisors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(campaign_id.to_string(), loaded.clone());
        Ok(loaded)
    }

    fn clear_active_session(&self, campaign_id: &str, node_id: &str) {
        self.active_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&(campaign_id.to_string(), node_id.to_string()));
    }

    fn terminate_campaign_sessions(&self, campaign_id: &str) {
        let handles: Vec<ActiveCampaignNodeHandle> = {
            let mut guard = self
                .active_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let keys: Vec<(String, String)> = guard
                .keys()
                .filter(|(c, _)| c == campaign_id)
                .cloned()
                .collect();
            keys.into_iter().filter_map(|k| guard.remove(&k)).collect()
        };
        for handle in handles {
            handle.terminate();
        }
    }
}

fn start_campaign_inner(
    runner: RunnerRef,
    repo_path: &str,
    campaign_id: &str,
    worktree_parent_dir: Option<&Path>,
    launch: CampaignLaunch,
) -> Result<CampaignDagSupervisor, CommandError> {
    // Explicit consent is spent here; every node receives derived proof.
    let CampaignLaunch {
        launcher,
        consent: CampaignConsent { _private: () },
    } = launch;
    let node_consent = CampaignNodeConsent(());

    let repo = validate_repo(repo_path)?;
    crate::repository_trust::require(&repo)?;
    let repo_canon = repo.to_string_lossy().into_owned();

    let sup = runner
        .as_ref()
        .load_or_get_supervisor(&repo_canon, campaign_id)?;
    if sup.landed {
        return Err(CommandError::plain(format!(
            "Campaign '{campaign_id}' is already landed."
        )));
    }

    runner
        .as_ref()
        .active_launches
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            campaign_id.to_string(),
            ActiveCampaignLaunchState {
                launcher,
                consent: node_consent,
                worktree_parent_dir: worktree_parent_dir.map(Path::to_path_buf),
            },
        );

    dispatch_ready_nodes(&runner, &repo_canon, campaign_id)?;
    runner
        .as_ref()
        .load_or_get_supervisor(&repo_canon, campaign_id)
}

fn dispatch_ready_nodes(
    runner: &RunnerRef,
    repo_canon: &str,
    campaign_id: &str,
) -> Result<(), CommandError> {
    let (launcher, node_consent, worktree_parent_dir) = {
        let guard = runner
            .as_ref()
            .active_launches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(state) = guard.get(campaign_id) else {
            return Ok(());
        };
        (
            Arc::clone(&state.launcher),
            state.consent.clone(),
            state.worktree_parent_dir.clone(),
        )
    };

    let ready_ids: Vec<String> = {
        let guard = runner
            .as_ref()
            .supervisors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sup) = guard.get(campaign_id) else {
            return Ok(());
        };
        sup.ready_nodes()
    };

    if ready_ids.is_empty() {
        let is_idle = {
            let guard = runner
                .as_ref()
                .supervisors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .get(campaign_id)
                .map(|s| s.dag.running_count() == 0)
                .unwrap_or(true)
        };
        if is_idle {
            runner
                .as_ref()
                .active_launches
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(campaign_id);
        }
        return Ok(());
    }

    let repo = Path::new(repo_canon);
    let wt_root = match worktree_parent_dir {
        Some(dir) => dir,
        None => {
            let common = resolve_git_common_dir(repo)?;
            common
                .join("gitpulse")
                .join("campaigns")
                .join(campaign_id)
                .join("worktrees")
        }
    };
    std::fs::create_dir_all(&wt_root).map_err(|e| {
        CommandError::plain(format!(
            "Failed to create campaign worktree directory {}: {e}",
            wt_root.display()
        ))
    })?;

    let timeout = runner.as_ref().node_timeout();

    for node_id in ready_ids {
        // Compute branch name and base start point without holding lock across git spawns.
        let (start_point, task_id, title, role, node_launcher, base_oid) = {
            let guard = runner
                .as_ref()
                .supervisors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sup) = guard.get(campaign_id) else {
                break;
            };
            let Some(node) = sup.dag.nodes.iter().find(|n| n.id == node_id) else {
                continue;
            };
            if node.status != NodeStatus::Pending {
                continue;
            }
            let start_ref = resolve_node_start_point(repo, sup, node);
            (
                start_ref,
                node.task_id.clone(),
                node.title.clone(),
                node.role,
                node.launcher.clone(),
                sup.dag.base_oid.clone(),
            )
        };

        let branch = format!("campaign/{campaign_id}/{node_id}");
        validate_ref_name(&branch)?;
        let wt_path = wt_root.join(&node_id);
        let wt_str = wt_path.to_string_lossy().into_owned();

        let created = add_worktree_extended(
            repo_canon,
            &wt_str,
            Some(&branch),
            Some(&start_point),
            false,
            false,
            false,
        )?;

        let now_ms = ids::now_millis();
        let sup_snapshot = {
            let mut guard = runner
                .as_ref()
                .supervisors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sup) = guard.get_mut(campaign_id) else {
                break;
            };
            if let Some(node_mut) = sup.dag.nodes.iter_mut().find(|n| n.id == node_id) {
                node_mut.branch = Some(branch.clone());
                node_mut.worktree_path = Some(created.path.clone());
            }
            match sup.start_node(&node_id, now_ms) {
                Ok(_) => sup.clone(),
                Err(err) => {
                    // Roll back the provisioned worktree if start_node failed (e.g., lease conflict).
                    if let Some(node_mut) = sup.dag.nodes.iter_mut().find(|n| n.id == node_id) {
                        node_mut.branch = None;
                        node_mut.worktree_path = None;
                    }
                    drop(guard);
                    let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(repo, argv);
                    retire_node_lane(repo_canon, Some(&created.path), Some(&branch), &mut gate);
                    return Err(CommandError::plain(err.to_string()));
                }
            }
        };

        save_supervisor(&sup_snapshot).map_err(|e| CommandError::plain(e.to_string()))?;
        runner.as_ref().emit_campaign_updated(&sup_snapshot);

        let req = CampaignNodeLaunchRequest {
            campaign_id: campaign_id.to_string(),
            node_id: node_id.clone(),
            task_id,
            title,
            role,
            repo_path: repo_canon.to_string(),
            worktree_path: created.path.clone(),
            branch: branch.clone(),
            launcher: node_launcher,
            consent: node_consent.clone(),
        };

        let completed = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = mpsc::channel::<()>();

        let cb_runner = runner.clone();
        let cb_repo = repo_canon.to_string();
        let cb_campaign_id = campaign_id.to_string();
        let cb_node_id = node_id.clone();
        let cb_base_oid = base_oid.clone();
        let cb_completed = Arc::clone(&completed);
        let cb_done_tx = done_tx.clone();
        let on_complete: OnCampaignNodeComplete = Box::new(move |outcome| {
            if cb_completed.swap(true, Ordering::AcqRel) {
                return;
            }
            let _ = cb_done_tx.send(());
            complete_node_run(
                &cb_runner,
                &cb_repo,
                &cb_campaign_id,
                &cb_node_id,
                &cb_base_oid,
                outcome,
            );
        });

        match launcher.launch(req, on_complete) {
            Ok(mut handle) => {
                if !timeout.is_zero() && !completed.load(Ordering::Acquire) {
                    handle.attach_watchdog_cancel(done_tx);
                    let wd_runner = runner.clone();
                    let wd_repo = repo_canon.to_string();
                    let wd_campaign_id = campaign_id.to_string();
                    let wd_node_id = node_id.clone();
                    let wd_base_oid = base_oid.clone();
                    let wd_completed = Arc::clone(&completed);
                    let _ = crate::supervisor::spawn_one_of_many(
                        format!("campaign-node-timeout-{node_id}"),
                        "campaign-node-timeout",
                        move || {
                            if matches!(
                                done_rx.recv_timeout(timeout),
                                Err(mpsc::RecvTimeoutError::Timeout)
                            ) {
                                if wd_completed.swap(true, Ordering::AcqRel) {
                                    return;
                                }
                                let active = wd_runner
                                    .as_ref()
                                    .active_sessions
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .remove(&(wd_campaign_id.clone(), wd_node_id.clone()));
                                if let Some(h) = active {
                                    h.terminate();
                                }
                                complete_node_run(
                                    &wd_runner,
                                    &wd_repo,
                                    &wd_campaign_id,
                                    &wd_node_id,
                                    &wd_base_oid,
                                    CampaignNodeRunOutcome {
                                        passed: false,
                                        error: Some(format!(
                                            "Campaign node '{}' timed out after {}ms and was terminated.",
                                            wd_node_id,
                                            timeout.as_millis()
                                        )),
                                    },
                                );
                            }
                        },
                    );
                }
                if !completed.load(Ordering::Acquire) {
                    runner
                        .as_ref()
                        .active_sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert((campaign_id.to_string(), node_id.clone()), handle);
                }
            }
            Err(err) => {
                let _ = done_tx.send(());
                if !completed.swap(true, Ordering::AcqRel) {
                    complete_node_run(
                        runner,
                        repo_canon,
                        campaign_id,
                        &node_id,
                        &base_oid,
                        CampaignNodeRunOutcome {
                            passed: false,
                            error: Some(err.into_message()),
                        },
                    );
                }
            }
        }
    }

    Ok(())
}

fn complete_node_run(
    runner: &RunnerRef,
    repo_canon: &str,
    campaign_id: &str,
    node_id: &str,
    base_oid: &str,
    outcome: CampaignNodeRunOutcome,
) {
    runner.as_ref().clear_active_session(campaign_id, node_id);

    let node_meta = {
        let guard = runner
            .as_ref()
            .supervisors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(campaign_id).and_then(|sup| {
            sup.dag.nodes.iter().find(|n| n.id == node_id).map(|n| {
                (
                    n.status,
                    n.role,
                    n.worktree_path.clone(),
                    n.lease_scopes.clone(),
                )
            })
        })
    };

    let Some((status, role, wt_path, lease_scopes)) = node_meta else {
        return;
    };
    if status != NodeStatus::Running {
        return;
    }

    let changed_files = if outcome.passed && role == NodeRole::Author {
        wt_path
            .as_deref()
            .map(|p| collect_worktree_changed_files(Path::new(p), base_oid))
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let now_ms = ids::now_millis();
    let updated = {
        let mut guard = runner
            .as_ref()
            .supervisors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sup) = guard.get_mut(campaign_id) else {
            return;
        };
        if outcome.passed && role == NodeRole::Author && !changed_files.is_empty() {
            if lease_scopes.is_empty() {
                if let Err(err) = acquire_file_leases_for_node(sup, node_id, &changed_files) {
                    let _ =
                        sup.complete_node(node_id, false, None, Some(err.into_message()), now_ms);
                    sup.clone()
                } else {
                    let refs: Vec<&str> = changed_files.iter().map(String::as_str).collect();
                    let _ = sup.complete_node(node_id, true, Some(&refs), None, now_ms);
                    sup.clone()
                }
            } else {
                let refs: Vec<&str> = changed_files.iter().map(String::as_str).collect();
                if let Err(err) = sup.complete_node(node_id, true, Some(&refs), None, now_ms) {
                    let _ = sup.complete_node(node_id, false, None, Some(err.to_string()), now_ms);
                }
                sup.clone()
            }
        } else {
            let _ = sup.complete_node(node_id, outcome.passed, None, outcome.error, now_ms);
            sup.clone()
        }
    };

    let _ = save_supervisor(&updated);
    runner.as_ref().emit_campaign_updated(&updated);

    // Dispatch any newly ready downstream nodes up to `max_concurrency`.
    let _ = dispatch_ready_nodes(runner, repo_canon, campaign_id);
}

fn resolve_node_start_point(
    repo: &Path,
    sup: &CampaignDagSupervisor,
    node: &super::dag::CampaignNode,
) -> String {
    if node.depends_on.len() == 1 {
        if let Some(dep) = sup.dag.nodes.iter().find(|n| n.id == node.depends_on[0]) {
            if let Some(dep_branch) = dep.branch.as_deref() {
                let ref_spec = format!("refs/heads/{dep_branch}^{{commit}}");
                if let Ok(oid) = git_text(repo, &["rev-parse", "--verify", &ref_spec]) {
                    let trimmed = oid.trim();
                    if !trimmed.is_empty() {
                        return trimmed.to_string();
                    }
                }
            }
        }
    }
    sup.dag.base_oid.clone()
}

fn acquire_file_leases_for_node(
    sup: &mut CampaignDagSupervisor,
    node_id: &str,
    files: &[String],
) -> Result<(), CommandError> {
    let mut scopes = Vec::with_capacity(files.len());
    for f in files {
        let scope = LeaseScope::file(f).map_err(|e| CommandError::plain(format!("{e:?}")))?;
        scopes.push(scope);
    }
    if scopes.is_empty() {
        return Ok(());
    }
    sup.controller
        .acquire_leases(node_id, LeaseMode::Write, scopes)
        .map_err(|e| CommandError::plain(format!("{e:?}")))
}

fn is_gitpulse_metadata_path(rel_path: &str) -> bool {
    let normalized = rel_path.trim_matches('/');
    normalized == ".gitpulse" || normalized.starts_with(".gitpulse/")
}

fn collect_worktree_changed_files(worktree_path: &Path, base_oid: &str) -> Vec<String> {
    let mut files = BTreeSet::new();
    let range = format!("{base_oid}..HEAD");
    if let Ok(out) = git_captured(worktree_path, &["diff", "--name-only", &range]) {
        if out.success {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let trimmed = line.trim();
                if !trimmed.is_empty() && !is_gitpulse_metadata_path(trimmed) {
                    files.insert(trimmed.to_string());
                }
            }
        }
    }
    if let Ok((dirty, _)) = user_changed_paths(&worktree_path.to_string_lossy()) {
        for path in dirty {
            if !is_gitpulse_metadata_path(&path) {
                files.insert(path);
            }
        }
    }
    files.into_iter().collect()
}

fn collect_branch_changed_files(repo: &Path, target: &str, branch: &str) -> Vec<String> {
    let mut files = BTreeSet::new();
    let range = format!("refs/heads/{target}..refs/heads/{branch}");
    if let Ok(out) = git_captured(repo, &["diff", "--name-only", &range]) {
        if out.success {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let trimmed = line.trim();
                if !trimmed.is_empty() && !is_gitpulse_metadata_path(trimmed) {
                    files.insert(trimmed.to_string());
                }
            }
        }
    }
    files.into_iter().collect()
}

fn snapshot_dirty_node_worktree(
    node_id: &str,
    worktree_path: &str,
    branch: &str,
    session: &CommitSessionContext,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<bool, CommandError> {
    let (dirty_paths, truncated) = user_changed_paths(worktree_path)?;
    if truncated {
        return Err(CommandError::plain(format!(
            "Cannot auto-snapshot campaign node '{node_id}': worktree status exceeded scan cap."
        )));
    }
    let snapshot_paths: Vec<String> = dirty_paths
        .into_iter()
        .filter(|path| !is_gitpulse_metadata_path(path))
        .collect();
    if snapshot_paths.is_empty() {
        return Ok(false);
    }
    if snapshot_paths.len() > MAX_AUTO_SNAPSHOT_FILES {
        return Err(CommandError::plain(format!(
            "Cannot auto-snapshot campaign node '{node_id}': {} uncommitted files exceeds limit of {MAX_AUTO_SNAPSHOT_FILES}.",
            snapshot_paths.len()
        )));
    }

    let mut add_argv: Vec<&str> = Vec::with_capacity(2 + snapshot_paths.len());
    add_argv.push("add");
    add_argv.push("--");
    for path in &snapshot_paths {
        add_argv.push(path.as_str());
    }
    gate(&GateArgv::plain_args(&add_argv))?;

    let snapshot_message = format!("Campaign snapshot for {node_id} ({branch})");
    let mut commit_argv: Vec<&str> = Vec::with_capacity(5 + snapshot_paths.len());
    commit_argv.push("commit");
    commit_argv.push("--only");
    commit_argv.push("-m");
    commit_argv.push(&snapshot_message);
    commit_argv.push("--");
    for path in &snapshot_paths {
        commit_argv.push(path.as_str());
    }
    gate(&GateArgv::plain_args(&commit_argv))?;

    GitWriter::commit_files_with_session(
        worktree_path,
        &snapshot_message,
        &snapshot_paths,
        Some(session),
    )?;
    Ok(true)
}

fn retire_node_lane(
    repo_path: &str,
    worktree_path: Option<&str>,
    branch: Option<&str>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) {
    if let Some(wt) = worktree_path {
        if Path::new(wt).exists() {
            let remove_argv = remove_worktree_argv(wt, true);
            if gate(&remove_argv.args()).is_ok() {
                let _ = remove_worktree(repo_path, wt, true);
            }
        }
    }
    if let Some(br) = branch {
        if let Ok(del_argv) = GitWriter::delete_branch_argv(br, true) {
            let del_refs: Vec<&str> = del_argv.iter().map(String::as_str).collect();
            if gate(&GateArgv::plain_line(&del_refs)).is_ok() {
                let _ = GitWriter::delete_branch(repo_path, br, true);
            }
        }
    }
}

fn map_land_error_to_command_error(node_id: &str, err: LandError) -> CommandError {
    match err {
        LandError::Conflict {
            message,
            paths,
            total,
        } => {
            let preview = if paths.is_empty() {
                String::new()
            } else {
                format!(" (conflicting files: {} of {total})", paths.join(", "))
            };
            CommandError::plain(format!(
                "Cannot land campaign node '{node_id}': merge conflict in LandQueue — {message}{preview}"
            ))
        }
        other => CommandError::plain(format!(
            "Failed to land campaign node '{node_id}' through LandQueue: {other}"
        )),
    }
}

/// Process-wide shared [`CampaignRunner`] used by Tauri IPC commands.
pub fn shared_campaign_runner() -> &'static CampaignRunner {
    static RUNNER: OnceLock<CampaignRunner> = OnceLock::new();
    RUNNER.get_or_init(CampaignRunner::new)
}

/// Structured Mavi-backed [`CampaignNodeLauncher`] for production GUI runs.
#[cfg(feature = "gui")]
pub struct MaviCampaignLauncher {
    app: Option<tauri::AppHandle>,
    mavi: crate::mavi::MaviState,
}

#[cfg(feature = "gui")]
impl MaviCampaignLauncher {
    pub fn new(app: tauri::AppHandle, mavi: crate::mavi::MaviState) -> Self {
        Self {
            app: Some(app),
            mavi,
        }
    }

    pub fn resolve_backend(launcher: &str) -> Result<crate::mavi::MaviBackend, CommandError> {
        let normalized = launcher.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "claude" => Ok(crate::mavi::MaviBackend::Claude),
            "codex" => Ok(crate::mavi::MaviBackend::Codex),
            other => Err(CommandError::plain(format!(
                "Launcher '{other}' is not supported by Mavi structured campaign execution (supported launchers: claude, codex)."
            ))),
        }
    }
}

#[cfg(feature = "gui")]
impl CampaignNodeLauncher for MaviCampaignLauncher {
    fn launch(
        &self,
        req: CampaignNodeLaunchRequest,
        on_complete: OnCampaignNodeComplete,
    ) -> Result<ActiveCampaignNodeHandle, CommandError> {
        let backend = Self::resolve_backend(&req.launcher)?;
        if self.mavi.available_slots() == 0 {
            return Err(CommandError::plain(format!(
                "Mavi live session limit ({}) reached; wait for an active session to finish before launching more campaign nodes.",
                crate::mavi::MAX_LIVE
            )));
        }

        let on_complete_slot = Arc::new(Mutex::new(Some(on_complete)));
        let app_for_emit = self.app.clone();
        let mavi_for_stop = self.mavi.clone();

        let emit: crate::mavi::session::Emit = Arc::new(move |name, payload| {
            if let Some(app) = &app_for_emit {
                use tauri::Emitter;
                let _ = app.emit(name, payload.clone());
            }
            if name != crate::mavi::session::STATUS_EVENT {
                return;
            }
            let phase = payload.get("phase").and_then(serde_json::Value::as_str);
            let turns = payload
                .get("turns")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let turn_done = phase == Some("idle") && turns >= 1;
            let ended = phase == Some("ended");
            if !turn_done && !ended {
                return;
            }
            let cb = on_complete_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(complete) = cb {
                let last_turn = payload.get("last_turn").and_then(serde_json::Value::as_str);
                let exit_ok = payload
                    .get("exit_ok")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let exit_reason = payload
                    .get("exit")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                let error = if turn_done {
                    match last_turn {
                        Some("ok") => None,
                        Some("interrupted") => {
                            Some("Campaign node Mavi turn was interrupted.".to_string())
                        }
                        _ => Some("Campaign node Mavi turn failed.".to_string()),
                    }
                } else if turns >= 1 && last_turn == Some("ok") && exit_ok {
                    None
                } else {
                    Some(exit_reason.map(str::to_owned).unwrap_or_else(|| {
                        "Campaign node Mavi session ended unexpectedly.".to_string()
                    }))
                };

                complete(CampaignNodeRunOutcome {
                    passed: error.is_none(),
                    error,
                });

                if turn_done {
                    if let Some(session_id) = payload.get("id").and_then(serde_json::Value::as_str)
                    {
                        mavi_for_stop.stop_session(session_id);
                    }
                }
            }
        });

        let start_req = crate::mavi::StartRequest::for_campaign(
            req.worktree_path.clone(),
            backend,
            None,
            &req.consent,
        );
        let summary = self.mavi.start_with_options(start_req, emit, None, None)?;
        let session_id = summary.id;
        let prompt = format!(
            "Campaign '{}' node '{}' (role: {:?}): {}",
            req.campaign_id, req.node_id, req.role, req.title
        );
        if let Err(err) = self.mavi.send_prompt(&session_id, &prompt) {
            self.mavi.stop_session(&session_id);
            return Err(err);
        }

        let mavi_for_handle = self.mavi.clone();
        let stop_id = session_id.clone();
        Ok(ActiveCampaignNodeHandle::new(Some(session_id), move || {
            mavi_for_handle.stop_session(&stop_id);
        }))
    }
}
