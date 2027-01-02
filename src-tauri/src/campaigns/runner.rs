// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Runs a campaign a person started: a chain of steps, one agent at a time,
//! each in its own worktree, ending in a verifier whose pass verdict names the
//! commit that may land.
//!
//! The states of a step and who moves it:
//!
//! - `pending -> running`: this runner, after a person started the campaign.
//! - `pending -> blocked`: this runner, when an earlier step failed or was
//!   cancelled.
//! - `pending -> cancelled` and `running -> cancelled`: a person, who cancels
//!   every unfinished step at once.
//! - `running -> passed`: this runner only. An author: its turn ended well, its
//!   agent is gone, and everything it did is in a new commit on its branch. A
//!   verifier: its turn ended well, its agent is gone, its worktree is as it
//!   was given, and its reply ends with `VERDICT: PASS <that commit>`.
//! - `running -> failed`: this runner, for everything else.
//!
//! A campaign that only an earlier version recorded, in the repository, is shown
//! and never started or landed. A person who cancels one whose steps all passed
//! ends it by its last step.
//!
//! Nothing else leaves `passed`, `failed`, `blocked` or `cancelled`, and a started
//! campaign is never run again. A person lands a campaign whose steps all
//! passed; the branch it was created on then fast-forwards from its base to
//! the verified commit or nothing happens. A step still `running` in a campaign this process does not drive
//! is shown as interrupted.

#![cfg_attr(not(any(feature = "gui", test)), allow(dead_code))]

use super::commands::{to_dag_view, CampaignDagView};
use super::dag::{load_supervisor, save_supervisor, CampaignDagSupervisor, NodeRole, NodeStatus};
use super::evidence::{
    step_draft, AgentTrace, FailureStage, NodeEvidence, StepFailure, MAX_REPLY_BYTES,
};
use crate::ci_local::redefined_checks;
use crate::delegation::bounded;
use crate::engine::best_of_n::commit_lane_leftovers;
use crate::engine::git_cli::{git_captured, git_text, validate_repo};
use crate::engine::git_writer::{
    is_full_oid, record_commit_session_note, validate_ref_name, CommitSessionContext,
};
use crate::engine::land_queue::{global_land_queue, harness_policy_gate, LandRequest};
use crate::engine::lane_hooks::{
    edit_refusal, hook_files_changed, program_refusal, unattended_hooks,
};
use crate::engine::retired_lane::{retire_lane, LaneToSave};
use crate::engine::worktree::{
    add_worktree_argv, add_worktree_extended, user_changed_paths_before_removal,
};
use crate::harness::{GateArgv, HostRoute};
use crate::ipc_error::CommandError;
use crate::ledger::ids;
use crate::ledger::redact::full_text;
use crate::trace::digest::TraceKey;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Tauri event name emitted whenever persisted Campaign DAG state changes.
pub const CAMPAIGN_UPDATED_EVENT: &str = "campaign-updated";
/// How long one step's agent may run. There is no retry.
pub const DEFAULT_NODE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// How long a landed campaign waits for programs still in its worktrees.
const CLEANUP_WAIT: Duration = Duration::from_secs(10);
/// How often a running step looks for a cancel.
const CANCEL_POLL: Duration = Duration::from_millis(100);

/// Payload emitted on [`CAMPAIGN_UPDATED_EVENT`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CampaignUpdatedEvent {
    pub repo_path: String,
    pub campaign: CampaignDagView,
}

/// Callback invoked whenever persisted campaign state transitions.
pub type CampaignUpdateEmitter = Arc<dyn Fn(CampaignUpdatedEvent) + Send + Sync>;

/// A person's consent to start one campaign. Every step's agent works without
/// asking before each step. One consent starts one campaign: it is neither
/// `Clone` nor `Copy`, and starting takes it by value.
#[derive(Debug)]
pub struct CampaignConsent {
    _private: (),
}

impl CampaignConsent {
    /// Accepts only an explicit `Some(true)`.
    pub fn from_acknowledgement(acknowledged: Option<bool>) -> Result<Self, CommandError> {
        if acknowledged == Some(true) {
            Ok(Self { _private: () })
        } else {
            Err(CommandError::plain(
                "A campaign's agents work without asking before each step; confirm that for this campaign to start it.",
            ))
        }
    }
}

/// Per-step proof that its campaign was consented to. Only this module mints one.
#[derive(Debug, Clone)]
pub struct CampaignNodeConsent(());

/// One step as the person saw it when they consented.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgreedNode {
    pub id: String,
    pub title: String,
    pub launcher: String,
    pub role: String,
}

/// The campaign as the person saw it when they consented.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgreedCampaign {
    pub title: String,
    /// The branch the person was told it can land on.
    pub target_branch: Option<String>,
    pub nodes: Vec<AgreedNode>,
}

impl AgreedCampaign {
    pub fn of(view: &CampaignDagView) -> Self {
        Self {
            title: view.title.clone(),
            target_branch: view.target_branch.clone(),
            nodes: view
                .nodes
                .iter()
                .map(|n| AgreedNode {
                    id: n.id.clone(),
                    title: n.title.clone(),
                    launcher: n.launcher.clone(),
                    role: n.role.clone(),
                })
                .collect(),
        }
    }
}

/// What one step's agent is started with.
#[derive(Debug, Clone)]
pub struct CampaignNodeLaunchRequest {
    pub campaign_id: String,
    pub node_id: String,
    pub role: NodeRole,
    pub worktree_path: String,
    pub branch: String,
    pub launcher: String,
    pub prompt: String,
    pub consent: CampaignNodeConsent,
}

/// What became of one step's agent.
#[derive(Debug, Clone)]
pub struct CampaignAgentRun {
    /// The agent's final reply, or why there is none.
    pub reply: Result<String, StepFailure>,
    /// Why the agent, or something it started, may still be at work.
    pub still_running: Option<String>,
    /// What was seen of it, whether or not it finished.
    pub trace: AgentTrace,
}

/// Runs one agent turn. Tests inject their own.
pub trait CampaignNodeLauncher: Send + Sync {
    /// Returns once the turn has ended, `limit` has passed or `cancel` is set,
    /// and the agent has been stopped.
    fn run(
        &self,
        req: CampaignNodeLaunchRequest,
        limit: Duration,
        cancel: &AtomicBool,
    ) -> CampaignAgentRun;
}

/// What a start needs: how agents run, the person's consent, and who asked.
pub(crate) struct CampaignLaunch {
    pub launcher: Arc<dyn CampaignNodeLauncher>,
    pub consent: CampaignConsent,
    pub route: HostRoute,
}

/// The agent programs a step may name.
pub fn check_launcher(launcher: &str) -> Result<(), CommandError> {
    match launcher {
        "claude" | "codex" => Ok(()),
        other => Err(CommandError::plain(format!(
            "Campaign steps run with claude or codex, not '{other}'."
        ))),
    }
}

/// The final reply in an agent's output lines. Subagents' lines do not count.
#[derive(Debug, Default)]
pub struct ReplyCollector {
    last: String,
}

impl ReplyCollector {
    pub fn feed(&mut self, line: &str) {
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            self.read(&value);
        }
    }

    /// [`Self::feed`] for a line that is parsed already.
    pub(super) fn read(&mut self, value: &Value) {
        if value
            .get("parent_tool_use_id")
            .is_some_and(|p| !p.is_null())
        {
            return;
        }
        let text = match value.get("type").and_then(Value::as_str) {
            Some("assistant") => value
                .pointer("/message/content")
                .and_then(Value::as_array)
                .map(|blocks| {
                    blocks
                        .iter()
                        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                        .filter_map(|b| b.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default(),
            Some("result") => value
                .get("result")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            _ => return,
        };
        if !text.trim().is_empty() {
            self.last = text;
        }
    }

    pub fn reply(&self) -> String {
        self.last.clone()
    }
}

/// What a session status says about the turn: nothing yet, ended well, or not.
pub fn turn_end(status: &Value) -> Option<Result<(), String>> {
    let phase = status.get("phase").and_then(Value::as_str);
    let turns = status.get("turns").and_then(Value::as_u64).unwrap_or(0);
    let last_turn = status.get("last_turn").and_then(Value::as_str);
    let exit_ok = status.get("exit_ok").and_then(Value::as_bool) == Some(true);
    let ok = turns >= 1 && last_turn == Some("ok");
    match phase {
        Some("idle") if turns >= 1 => Some(if ok {
            Ok(())
        } else {
            Err("the agent's turn failed or was interrupted".to_string())
        }),
        Some("ended") => Some(if ok && exit_ok {
            Ok(())
        } else {
            let why = status.get("exit").and_then(Value::as_str).unwrap_or("");
            Err(format!("the agent ended before finishing its turn {why}")
                .trim_end()
                .to_string())
        }),
        _ => None,
    }
}

/// Waits for a turn's outcome, up to `limit`, giving up when `cancel` is set.
pub fn wait_for_turn(
    turn: &mpsc::Receiver<Result<String, String>>,
    limit: Duration,
    cancel: &AtomicBool,
) -> Result<String, StepFailure> {
    let began = Instant::now();
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(FailureStage::Cancelled.because("cancelled"));
        }
        let left = limit.saturating_sub(began.elapsed());
        if left.is_zero() {
            return Err(FailureStage::Timeout.because(format!(
                "ran past the time limit of {} seconds and was stopped",
                limit.as_secs()
            )));
        }
        match turn.recv_timeout(left.min(CANCEL_POLL)) {
            Ok(outcome) => return outcome.map_err(|why| FailureStage::Turn.because(why)),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(FailureStage::Turn.because("the agent ended without saying how"));
            }
        }
    }
}

/// Passes only a reply whose one `VERDICT:` line is its last line and is
/// `VERDICT: PASS <commit>`.
pub fn check_verdict(reply: &str, commit: &str) -> Result<(), StepFailure> {
    let lines: Vec<&str> = reply
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let verdicts = lines.iter().filter(|l| l.starts_with("VERDICT:")).count();
    match lines.last() {
        Some(last) if verdicts == 1 && *last == format!("VERDICT: PASS {commit}") => Ok(()),
        Some(last) if verdicts == 1 && *last == format!("VERDICT: FAIL {commit}") => {
            Err(FailureStage::VerdictFail.because(format!(
                "Not verified: the verifier rejected commit {commit}."
            )))
        }
        _ => Err(FailureStage::VerdictUnreadable.because(format!(
            "Not verified: the verifier's reply does not end with one readable verdict about commit {commit}."
        ))),
    }
}

/// The campaigns this process is driving or landing, and the runner's settings.
pub struct CampaignRunner {
    live: Mutex<BTreeMap<(String, String), Arc<AtomicBool>>>,
    /// Held over every read-change-write of a campaign's file.
    store: Mutex<()>,
    on_campaign_updated: Mutex<Option<CampaignUpdateEmitter>>,
    node_timeout_ms: AtomicU64,
    closing: AtomicBool,
}

impl Default for CampaignRunner {
    fn default() -> Self {
        Self {
            live: Mutex::new(BTreeMap::new()),
            store: Mutex::new(()),
            on_campaign_updated: Mutex::new(None),
            node_timeout_ms: AtomicU64::new(DEFAULT_NODE_TIMEOUT.as_millis() as u64),
            closing: AtomicBool::new(false),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One campaign claimed by one start, landing or driver. Released on drop.
struct Claim {
    runner: Arc<CampaignRunner>,
    key: (String, String),
    cancel: Arc<AtomicBool>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        lock(&self.runner.live).remove(&self.key);
    }
}

/// A repository a person approved, and its canonical spelling.
fn open(repo_path: &str) -> Result<(PathBuf, String), CommandError> {
    let repo = validate_repo(repo_path)?;
    crate::repository_trust::require(&repo)?;
    let canon = repo.to_string_lossy().into_owned();
    Ok((repo, canon))
}

/// Why nothing is done on what an imported campaign's record says.
fn not_on_an_imported_record(done: &str) -> CommandError {
    CommandError::plain(format!(
        "Nothing was {done}. An earlier version of Waylode recorded this campaign inside the repository, where an agent could have changed the record. Create a new campaign, or read the branches it left and merge what you want yourself."
    ))
}

fn short(oid: &str) -> &str {
    oid.get(..12).unwrap_or(oid)
}

fn oid_of(dir: &Path, name: &str) -> Result<String, String> {
    git_text(dir, &["rev-parse", "--verify", name])
        .map(|s| s.trim().to_string())
        .map_err(CommandError::into_message)
}

fn current_branch(dir: &Path) -> Option<String> {
    git_text(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Passes only a lane that is on `branch`, at `commit` when one is given, with
/// nothing uncommitted. `Ok` carries the commit it is at.
fn settled_lane(lane: &str, branch: &str, commit: Option<&str>) -> Result<String, String> {
    let dir = Path::new(lane);
    if current_branch(dir).as_deref() != Some(branch) {
        return Err(format!("its worktree is no longer on {branch}"));
    }
    let head = oid_of(dir, "HEAD^{commit}")?;
    if commit.is_some_and(|commit| commit != head) {
        return Err(format!(
            "its worktree is at {}, not at the commit that was checked",
            short(&head)
        ));
    }
    let (changed, truncated) =
        user_changed_paths_before_removal(lane).map_err(CommandError::into_message)?;
    if truncated || !changed.is_empty() {
        let named: Vec<&str> = changed.iter().take(5).map(String::as_str).collect();
        return Err(format!(
            "its worktree has uncommitted changes: {}",
            named.join(", ")
        ));
    }
    Ok(head)
}

fn follows_input(root: &Path, input: &str, head: &str) -> Result<(), String> {
    let follows = git_captured(root, &["merge-base", "--is-ancestor", input, head])
        .map_err(CommandError::into_message)?
        .success;
    if !follows {
        return Err(format!(
            "Its branch no longer contains {}, the commit it started from.",
            short(input)
        ));
    }
    Ok(())
}

/// The commit a person made of the waiting step's work.
fn committed_by_person(
    root: &Path,
    sup: &CampaignDagSupervisor,
    index: usize,
) -> Result<String, String> {
    let node = &sup.dag.nodes[index];
    let (Some(branch), Some(lane)) = (&node.branch, &node.worktree_path) else {
        return Err("The waiting step has no worktree.".to_string());
    };
    let input = input_of(sup, index).ok_or("The step before it left no commit.")?;
    let head = settled_lane(lane, branch, None)
        .map_err(|why| format!("Not yet: {why}. Commit them in {lane} first."))?;
    if head == input {
        return Err(format!("Not yet: nothing has been committed in {lane}."));
    }
    follows_input(root, input, &head)?;
    Ok(head)
}

/// The commit the step at `index` starts from. None while the step before it has
/// not passed.
pub(super) fn input_of(sup: &CampaignDagSupervisor, index: usize) -> Option<&str> {
    match index.checked_sub(1) {
        None => Some(sup.dag.base_oid.as_str()),
        Some(before) => sup
            .run
            .commits
            .get(&sup.dag.nodes.get(before)?.id)
            .map(String::as_str),
    }
}

/// The step's task, with what the runner needs of its agent.
pub(super) fn prompt_for(sup: &CampaignDagSupervisor, index: usize, input: &str) -> String {
    let node = &sup.dag.nodes[index];
    let campaign = &sup.dag.title;
    let task = if node.title.is_empty() {
        &node.task_id
    } else {
        &node.title
    };
    match node.role {
        NodeRole::Author => format!(
            "You are step {} of {} in the campaign \"{campaign}\", in this Git worktree.\n\n\
             Your task: {task}\n\n\
             Change the files here as needed. Waylode commits what you leave uncommitted when you \
             finish. Do not switch branches, merge or push.",
            index + 1,
            sup.dag.nodes.len(),
        ),
        NodeRole::Verifier => {
            let base = &sup.dag.base_oid;
            format!(
                "You are checking the campaign \"{campaign}\". Your task: {task}\n\n\
                 This worktree is at commit {input}. Review every change from {base} to {input} \
                 (git diff {base} {input}). Do not change, commit or check out anything here.\n\n\
                 End your reply with exactly one line, and nothing after it:\n\
                 VERDICT: PASS {input}\n\
                 if the change may land as it is, or\n\
                 VERDICT: FAIL {input}\n\
                 otherwise."
            )
        }
    }
}

impl CampaignRunner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a runner with an injected campaign-update emitter.
    pub fn with_update_emitter(emitter: CampaignUpdateEmitter) -> Self {
        let runner = Self::new();
        *lock(&runner.on_campaign_updated) = Some(emitter);
        runner
    }

    /// Updates the time limit of steps started from now on.
    pub fn set_node_timeout(&self, timeout: Duration) {
        self.node_timeout_ms
            .store(timeout.as_millis() as u64, Ordering::Relaxed);
    }

    fn node_timeout(&self) -> Duration {
        Duration::from_millis(self.node_timeout_ms.load(Ordering::Relaxed))
    }

    /// Wires the app's event emitter in, once.
    #[cfg(feature = "gui")]
    pub fn ensure_tauri_emitter(&self, app: &tauri::AppHandle) {
        use tauri::Emitter;
        let mut guard = lock(&self.on_campaign_updated);
        if guard.is_none() {
            let app_handle = app.clone();
            *guard = Some(Arc::new(move |event: CampaignUpdatedEvent| {
                let _ = app_handle.emit(CAMPAIGN_UPDATED_EVENT, &event);
            }));
        }
    }

    /// Whether this process is running or landing the campaign now.
    pub fn is_live(&self, repo_path: &str, campaign_id: &str) -> bool {
        lock(&self.live).contains_key(&(repo_path.to_string(), campaign_id.to_string()))
    }

    /// For the app's exit: starts no further step and tells running ones to stop.
    pub fn shut_down(&self) {
        self.closing.store(true, Ordering::Release);
        for cancel in lock(&self.live).values() {
            cancel.store(true, Ordering::Release);
        }
    }

    fn claim(self: &Arc<Self>, repo: &str, campaign_id: &str) -> Result<Claim, CommandError> {
        let key = (repo.to_string(), campaign_id.to_string());
        let cancel = Arc::new(AtomicBool::new(false));
        let mut live = lock(&self.live);
        if live.contains_key(&key) {
            return Err(CommandError::plain(format!(
                "Campaign '{campaign_id}' is already running or landing."
            )));
        }
        live.insert(key.clone(), Arc::clone(&cancel));
        Ok(Claim {
            runner: Arc::clone(self),
            key,
            cancel,
        })
    }

    fn load(&self, repo: &str, campaign_id: &str) -> Result<CampaignDagSupervisor, CommandError> {
        let sup = load_supervisor(repo, campaign_id)
            .map_err(|e| CommandError::plain(e.to_string()))?
            .ok_or_else(|| CommandError::plain(format!("campaign not found: {campaign_id}")))?;
        if Path::new(&sup.dag.repo_path) != Path::new(repo) {
            return Err(CommandError::plain(format!(
                "Campaign '{campaign_id}' belongs to the checkout at {}.",
                sup.dag.repo_path
            )));
        }
        Ok(sup)
    }

    fn update<T>(
        &self,
        repo: &str,
        campaign_id: &str,
        change: impl FnOnce(&mut CampaignDagSupervisor) -> Result<T, CommandError>,
    ) -> Result<(CampaignDagSupervisor, T), CommandError> {
        let (sup, out) = {
            let _store = lock(&self.store);
            let mut sup = self.load(repo, campaign_id)?;
            let out = change(&mut sup)?;
            save_supervisor(&sup).map_err(|e| CommandError::plain(e.to_string()))?;
            (sup, out)
        };
        self.emit(&sup);
        Ok((sup, out))
    }

    /// Keeps what is known of a step, whatever its state became meanwhile. A
    /// record that cannot take it keeps less: a step never fails for its evidence.
    fn keep_evidence(&self, repo: &str, campaign_id: &str, node_id: &str, seen: &NodeEvidence) {
        let keep = |seen: NodeEvidence| {
            self.update(repo, campaign_id, |sup| {
                // A cancel may have come first.
                let cancelled = sup
                    .dag
                    .nodes
                    .iter()
                    .any(|n| n.id == node_id && n.status == NodeStatus::Cancelled);
                let kept = sup.evidence_mut(node_id);
                *kept = seen;
                kept.failure_stage = cancelled.then_some(FailureStage::Cancelled);
                Ok(())
            })
            .map_err(CommandError::into_message)
        };
        let Err(why) = keep(seen.clone()) else {
            return;
        };
        log::warn!(target: "campaigns", "the evidence of step {node_id} of {campaign_id} is not kept whole: {why}");
        if let Err(why) = keep(seen.without_texts(&why)) {
            log::warn!(target: "campaigns", "the evidence of step {node_id} of {campaign_id} is not kept: {why}");
        }
    }

    fn emit(&self, sup: &CampaignDagSupervisor) {
        let emitter = lock(&self.on_campaign_updated).clone();
        if let Some(emit) = emitter {
            let live = self.is_live(&sup.dag.repo_path, &sup.dag.id);
            emit(CampaignUpdatedEvent {
                repo_path: sup.dag.repo_path.clone(),
                campaign: to_dag_view(sup, live),
            });
        }
    }

    /// Starts a campaign that has never been started, if it is still what the
    /// person saw. Its steps run on a thread of their own.
    pub(crate) fn start_campaign(
        self: &Arc<Self>,
        repo_path: &str,
        campaign_id: &str,
        agreed: &AgreedCampaign,
        launch: CampaignLaunch,
    ) -> Result<CampaignDagSupervisor, CommandError> {
        // The consent is spent here; every step carries proof of it.
        let CampaignLaunch {
            launcher,
            consent: CampaignConsent { _private: () },
            route,
        } = launch;
        let consent = CampaignNodeConsent(());
        let (root, repo) = open(repo_path)?;
        if let Some(why) = program_refusal(&root) {
            return Err(CommandError::plain(format!(
                "Nothing was started. {why}. A race or a campaign cannot run agents in this repository."
            )));
        }
        let claim = self.claim(&repo, campaign_id)?;
        let (sup, ()) = self.update(&repo, campaign_id, |sup| {
            if sup.run.imported {
                return Err(not_on_an_imported_record("started"));
            }
            // A campaign waiting for the person's commit goes on where it was.
            let waiting = sup.run.awaiting_commit.clone();
            let resumes = waiting.as_ref().is_some_and(|id| {
                sup.dag.nodes.iter().all(|n| match n.status {
                    NodeStatus::Passed | NodeStatus::Pending => true,
                    NodeStatus::Running => n.id == *id,
                    _ => false,
                })
            });
            let fresh = sup.run.started_at_ms.is_none()
                && sup.dag.nodes.iter().all(|n| n.status == NodeStatus::Pending);
            if sup.landed || !(fresh || resumes) {
                return Err(CommandError::plain(format!(
                    "Campaign '{campaign_id}' was already started or cancelled. It does not run again; create a new one."
                )));
            }
            sup.dag.check_runnable().map_err(CommandError::plain)?;
            for node in &sup.dag.nodes {
                check_launcher(&node.launcher)?;
            }
            if AgreedCampaign::of(&to_dag_view(sup, false)) != *agreed {
                return Err(CommandError::plain(
                    "The campaign changed after you read it. Refresh, read it again and start it.",
                ));
            }
            let Some(target) = sup.run.target_branch.as_deref() else {
                return Err(CommandError::plain(
                    "Nothing was started. No branch was checked out when this campaign was created, so it has nowhere to land. Check out a branch and create a new one.",
                ));
            };
            let tip = oid_of(&root, &format!("refs/heads/{target}^{{commit}}"))
                .map_err(CommandError::plain)?;
            if tip != sup.dag.base_oid {
                return Err(CommandError::plain(format!(
                    "Nothing was started. {target} is at {}, no longer at {}, where this campaign was created. Create a new campaign.",
                    short(&tip),
                    short(&sup.dag.base_oid)
                )));
            }
            if let Some(id) = &waiting {
                let index = sup.dag.nodes.iter().position(|n| n.id == *id);
                let index = index.ok_or_else(|| CommandError::plain("That step is gone."))?;
                committed_by_person(&root, sup, index).map_err(CommandError::plain)?;
            }
            sup.run.started_at_ms.get_or_insert_with(ids::now_millis);
            sup.run.notes.clear();
            Ok(())
        })?;

        let runner = Arc::clone(self);
        let id = campaign_id.to_string();
        crate::supervisor::spawn_one_of_many(
            format!("campaign-{campaign_id}"),
            "campaign-runner",
            move || {
                runner.drive(&claim, &repo, &id, launcher.as_ref(), &consent, route);
                drop(claim);
                if let Ok(sup) = runner.load(&repo, &id) {
                    runner.emit(&sup);
                }
            },
        )
        .map_err(|e| CommandError::plain(format!("The campaign couldn't be started: {e}")))?;
        Ok(sup)
    }

    /// Runs the steps in order until one does not pass.
    fn drive(
        &self,
        claim: &Claim,
        repo: &str,
        campaign_id: &str,
        launcher: &dyn CampaignNodeLauncher,
        consent: &CampaignNodeConsent,
        route: HostRoute,
    ) {
        let Ok(sup) = self.load(repo, campaign_id) else {
            return;
        };
        for (index, node) in sup.dag.nodes.iter().enumerate() {
            if claim.cancel.load(Ordering::Acquire) || self.closing.load(Ordering::Acquire) {
                return;
            }
            let node_id = node.id.as_str();
            let Ok(now) = self.load(repo, campaign_id) else {
                return;
            };
            if now.dag.nodes[index].status == NodeStatus::Passed {
                continue;
            }
            let outcome = if now.run.awaiting_commit.as_deref() == Some(node_id) {
                committed_by_person(Path::new(repo), &now, index)
                    .map(Some)
                    .map_err(|why| FailureStage::Commit.because(why))
            } else {
                let started = self.update(repo, campaign_id, |sup| {
                    // Asked for the research hooks that watch scheduling.
                    let _ = sup.ready_nodes();
                    sup.start_node(node_id, ids::now_millis())
                        .map(|_| ())
                        .map_err(|e| CommandError::plain(e.to_string()))
                });
                if started.is_err() {
                    return;
                }
                self.run_node(claim, repo, campaign_id, index, launcher, consent, route)
            };
            let passed = self.update(repo, campaign_id, |sup| {
                // A cancel that came meanwhile stands.
                let running = sup
                    .dag
                    .nodes
                    .iter()
                    .any(|n| n.id == node_id && n.status == NodeStatus::Running);
                if !running {
                    return Ok(false);
                }
                let (passed, why) = match outcome {
                    Ok(Some(commit)) => {
                        sup.run.commits.insert(node_id.to_string(), commit);
                        (true, None)
                    }
                    Ok(None) => {
                        sup.run.awaiting_commit = Some(node_id.to_string());
                        let lane = sup.dag.nodes[index]
                            .worktree_path
                            .clone()
                            .unwrap_or_default();
                        sup.run.notes.push(format!(
                            "Waiting for you: this repository runs its own Git hooks ({}). Look at the changes in {lane}, commit them yourself there, then press Continue.",
                            unattended_hooks(Path::new(&lane)).join(", ")
                        ));
                        return Ok(false);
                    }
                    Err(StepFailure { stage, message }) => {
                        sup.evidence_mut(node_id).failure_stage = Some(stage);
                        (false, Some(message))
                    }
                };
                sup.run.awaiting_commit = None;
                sup.complete_node(node_id, passed, None, why, ids::now_millis())
                    .map_err(|e| CommandError::plain(e.to_string()))?;
                Ok(passed)
            });
            if let Ok((sup, _)) = &passed {
                // One that waits for the person's commit is not over; cancelled
                // while it waited, whoever cancelled it has said so.
                if sup.dag.nodes[index].status != NodeStatus::Running
                    && sup.run.awaiting_commit.as_deref() != Some(node_id)
                {
                    record_step(sup, index);
                }
            }
            match passed {
                Ok((sup, true)) => {
                    if index + 1 == sup.dag.nodes.len() {
                        self.name_what_landing_touches(repo, &sup);
                    }
                }
                Ok((_, false)) => return,
                Err(why) => {
                    let why = why.into_message();
                    log::warn!(target: "campaigns", "campaign {campaign_id} stopped at {node_id}: {why}");
                    return;
                }
            }
        }
    }

    /// Says before Land what the verified change does to the checks and hooks.
    fn name_what_landing_touches(&self, repo: &str, sup: &CampaignDagSupervisor) {
        let root = Path::new(repo);
        let Some(commit) = sup
            .dag
            .nodes
            .last()
            .and_then(|n| sup.run.commits.get(&n.id))
        else {
            return;
        };
        let base = &sup.dag.base_oid;
        let mut notes = Vec::new();
        match redefined_checks(root, base, Some(commit)) {
            Ok(files) if files.is_empty() => {}
            Ok(files) => notes.push(format!(
                "Land will refuse: this campaign changes what the check before landing runs ({}).",
                files.join(", ")
            )),
            Err(why) => notes.push(format!("The changed checks couldn't be listed: {why}.")),
        }
        let changed = if is_full_oid(base) && is_full_oid(commit) {
            git_text(
                root,
                &["diff", "--no-renames", "--name-only", "-z", base, commit],
            )
        } else {
            Err(CommandError::plain(
                "the recorded commits are not full commit ids",
            ))
        };
        match changed {
            Ok(changed) => {
                let changed: Vec<String> = changed
                    .split('\0')
                    .filter(|p| !p.is_empty())
                    .map(str::to_string)
                    .collect();
                let run_by_hooks = hook_files_changed(root, &changed);
                if !run_by_hooks.is_empty() {
                    notes.push(format!(
                        "Your Git hooks run or read files this campaign changes: {}. Read them before you press Land.",
                        run_by_hooks.join(", ")
                    ));
                }
            }
            Err(why) => notes.push(format!(
                "The changed files couldn't be listed: {}.",
                why.into_message()
            )),
        }
        if notes.is_empty() {
            return;
        }
        if let Err(why) = self.update(repo, &sup.dag.id, |sup| {
            sup.run.notes.extend(notes);
            Ok(())
        }) {
            log::warn!(target: "campaigns", "{}", why.into_message());
        }
    }

    /// Runs one step. `Ok` carries the commit it passed at, or nothing when its
    /// work waits for the person's commit.
    #[allow(clippy::too_many_arguments)]
    fn run_node(
        &self,
        claim: &Claim,
        repo: &str,
        campaign_id: &str,
        index: usize,
        launcher: &dyn CampaignNodeLauncher,
        consent: &CampaignNodeConsent,
        route: HostRoute,
    ) -> Result<Option<String>, StepFailure> {
        let unmade = |e: CommandError| FailureStage::Worktree.because(e.into_message());
        let sup = self.load(repo, campaign_id).map_err(unmade)?;
        let node = sup.dag.nodes[index].clone();
        let input = input_of(&sup, index)
            .ok_or_else(|| FailureStage::Worktree.because("the step before it left no commit"))?
            .to_string();
        let root = Path::new(repo);
        let branch = format!("campaign/{campaign_id}/{}", node.id);
        validate_ref_name(&branch).map_err(unmade)?;
        let parent = root.join(".gitpulse").join("campaigns").join(campaign_id);
        std::fs::create_dir_all(&parent).map_err(|e| {
            FailureStage::Worktree.because(format!("its worktree folder couldn't be made: {e}"))
        })?;
        let path = parent.join(&node.id).to_string_lossy().into_owned();
        let add = add_worktree_argv(&path, Some(&branch), Some(&input), false);
        harness_policy_gate(route, root, &add.args()).map_err(unmade)?;
        let lane =
            add_worktree_extended(repo, &path, Some(&branch), Some(&input), false, false, None)
                .map_err(unmade)?
                .path;
        // On disk before the agent starts, so that it can be found whatever happens.
        self.update(repo, campaign_id, |sup| {
            let node = &mut sup.dag.nodes[index];
            node.branch = Some(branch.clone());
            node.worktree_path = Some(lane.clone());
            Ok(())
        })
        .map_err(unmade)?;
        if node.role == NodeRole::Author && node.launcher == "claude" {
            if let Some(why) = edit_refusal(Path::new(&lane)) {
                let note = format!(
                    "Step '{}': Claude Code was not given permission to edit without asking, because {why}.",
                    node.id
                );
                self.update(repo, campaign_id, |sup| {
                    sup.run.notes.push(note);
                    Ok(())
                })
                .map_err(unmade)?;
            }
        }
        if claim.cancel.load(Ordering::Acquire) {
            return Err(FailureStage::Cancelled.because("cancelled"));
        }
        if let Some(why) = program_refusal(Path::new(&lane)) {
            return Err(
                FailureStage::ProgramRefusal.because(format!("No agent was started: {why}."))
            );
        }

        let prompt = prompt_for(&sup, index, &input);
        let key = TraceKey::load_or_create(root)
            .inspect_err(|why| log::warn!(target: "campaigns", "no digest key: {why}"))
            .ok();
        // On disk before the agent starts as well, for a run that is cut off.
        let mut evidence =
            NodeEvidence::before_launch(key.as_ref(), Path::new(&lane), &prompt, &input);
        self.keep_evidence(repo, campaign_id, &node.id, &evidence);
        let run = launcher.run(
            CampaignNodeLaunchRequest {
                campaign_id: campaign_id.to_string(),
                node_id: node.id.clone(),
                role: node.role,
                worktree_path: lane.clone(),
                branch: branch.clone(),
                launcher: node.launcher.clone(),
                prompt,
                consent: consent.clone(),
            },
            self.node_timeout(),
            &claim.cancel,
        );
        evidence.add_run(key.as_ref(), &run);
        self.keep_evidence(repo, campaign_id, &node.id, &evidence);
        if let Some(why) = run.still_running {
            return Err(FailureStage::StillRunning.because(format!(
                "Its agent may still be running, so nothing of it was taken: {why}"
            )));
        }
        if self.closing.load(Ordering::Acquire) {
            return Err(
                FailureStage::Interrupted.because("Waylode quit while this agent was running.")
            );
        }
        let reply = run.reply?;
        // Refused by the repository's hooks or settings; see lane_hooks.
        if let Some(why) = program_refusal(Path::new(&lane)) {
            return Err(FailureStage::ProgramRefusal.because(format!(
                "Nothing of this step was taken, and nothing was read from its worktree: {why}."
            )));
        }

        match node.role {
            NodeRole::Verifier => {
                settled_lane(&lane, &branch, Some(&input)).map_err(|why| {
                    FailureStage::SettledLane.because(format!("Not verified: {why}."))
                })?;
                check_verdict(&reply, &input)?;
                Ok(Some(input))
            }
            NodeRole::Author => {
                if current_branch(Path::new(&lane)).as_deref() != Some(branch.as_str()) {
                    return Err(FailureStage::SettledLane
                        .because(format!("Its worktree is no longer on {branch}.")));
                }
                // With such hooks or settings the person commits; see lane_hooks.
                if !unattended_hooks(Path::new(&lane)).is_empty()
                    && (oid_of(Path::new(&lane), "HEAD^{commit}")
                        .map_err(|why| FailureStage::SettledLane.because(why))?
                        != input
                        || settled_lane(&lane, &branch, None).is_err())
                {
                    return Ok(None);
                }
                let session = session_for(campaign_id, &node.id, &node.launcher, &branch);
                let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(route, root, argv);
                commit_lane_leftovers(
                    &lane,
                    &format!("Step '{}' couldn't be committed", node.id),
                    &format!("Campaign {campaign_id}: {}", node.id),
                    &session,
                    &mut gate,
                )
                .map_err(|e| FailureStage::Commit.because(e.into_message()))?;
                let head = settled_lane(&lane, &branch, None).map_err(|why| {
                    FailureStage::SettledLane.because(format!("After committing its work, {why}."))
                })?;
                if head == input {
                    return Err(FailureStage::NoChange.because("The agent made no change."));
                }
                follows_input(root, &input, &head)
                    .map_err(|why| FailureStage::SettledLane.because(why))?;
                Ok(Some(head))
            }
        }
    }

    /// Cancels every step that has not finished and stops the running agent.
    /// A campaign is one chain, so cancelling a step cancels what needs it;
    /// `node_id` names the step the person pressed, which must not be finished.
    pub fn cancel_node(
        &self,
        repo_path: &str,
        campaign_id: &str,
        node_id: Option<&str>,
        reason: Option<String>,
    ) -> Result<CampaignDagSupervisor, CommandError> {
        let (_, repo) = open(repo_path)?;
        let open_step =
            |status: NodeStatus| matches!(status, NodeStatus::Running | NodeStatus::Pending);
        // A step that no thread of this process follows any more: nobody else
        // will say that it is over.
        let followed = self.is_live(&repo, campaign_id);
        let (sup, left) = self.update(&repo, campaign_id, |sup| {
            let mut left = Vec::new();
            if sup.landed {
                return Err(CommandError::plain(format!(
                    "Campaign '{campaign_id}' has already landed."
                )));
            }
            if let Some(id) = node_id {
                if !sup
                    .dag
                    .nodes
                    .iter()
                    .any(|n| n.id == id && open_step(n.status))
                {
                    return Err(CommandError::plain(format!(
                        "Step '{id}' is not waiting or running."
                    )));
                }
            }
            // The named step first, so that it reads as cancelled and not as blocked.
            let mut targets: Vec<String> = node_id.iter().map(ToString::to_string).collect();
            targets.extend(sup.dag.nodes.iter().map(|n| n.id.clone()));
            for id in &targets {
                let at = sup.dag.nodes.iter().position(|n| n.id == *id);
                if let Some(at) = at.filter(|at| open_step(sup.dag.nodes[*at].status)) {
                    let waits = sup.run.awaiting_commit.as_ref() == Some(id);
                    if sup.dag.nodes[at].status == NodeStatus::Running
                        && !sup.run.imported
                        && (waits || !followed)
                    {
                        left.push(at);
                    }
                    sup.cancel_node(id, reason.clone(), ids::now_millis())
                        .map_err(|e| CommandError::plain(e.to_string()))?;
                }
            }
            // With every step passed it would wait to be landed, which an imported
            // campaign never is, and hold its worktrees in place for good.
            if sup.run.imported && sup.dag.nodes.iter().all(|n| n.status == NodeStatus::Passed) {
                if let Some(last) = sup.dag.nodes.last_mut() {
                    last.status = NodeStatus::Cancelled;
                    last.error = Some(reason.clone().unwrap_or_else(|| "cancelled".to_string()));
                }
            }
            Ok(left)
        })?;
        if let Some(cancel) = lock(&self.live).get(&(repo, campaign_id.to_string())) {
            cancel.store(true, Ordering::Release);
        }
        for index in left {
            record_step(&sup, index);
        }
        Ok(sup)
    }

    /// Lands a verified campaign on the branch it was created on, by
    /// fast-forwarding it to the commit the verifier passed, after the
    /// repository's CI steps passed on that commit. Then retires the lanes.
    pub(crate) fn land_campaign(
        self: &Arc<Self>,
        repo_path: &str,
        campaign_id: &str,
        route: HostRoute,
    ) -> Result<CampaignDagSupervisor, CommandError> {
        let (root, repo) = open(repo_path)?;
        let claim = self.claim(&repo, campaign_id)?;
        let sup = self.load(&repo, campaign_id)?;
        if sup.run.imported {
            return Err(not_on_an_imported_record("landed"));
        }
        if sup.landed {
            return Err(CommandError::plain(format!(
                "Campaign '{campaign_id}' has already been landed."
            )));
        }
        sup.dag.check_runnable().map_err(CommandError::plain)?;
        sup.dag
            .check_adversarial_verifier_gate()
            .map_err(|e| CommandError::plain(format!("Nothing was landed: {e}")))?;
        // `why` can hold what a check or Git printed.
        let refused =
            |why: String| CommandError::plain(format!("Nothing was landed. {}", full_text(&why)));
        let commit_of = |id: &str| {
            sup.run
                .commits
                .get(id)
                .cloned()
                .ok_or_else(|| refused(format!("Step '{id}' has no recorded commit.")))
        };
        let commit = match sup.dag.nodes.last() {
            Some(last) => commit_of(&last.id)?,
            None => return Err(refused("The campaign has no steps.".to_string())),
        };

        if sup.run.started_at_ms.is_none() {
            return Err(refused(
                "This campaign has no host-recorded start timestamp.".to_string(),
            ));
        }

        // Each lane still holds what was checked, nothing newer, and the
        // host-recorded commit provenance chain from base -> author -> verifier is intact.
        let mut expected_input = sup.dag.base_oid.clone();
        for node in &sup.dag.nodes {
            if node.started_at_ms.is_none() || node.finished_at_ms.is_none() {
                return Err(refused(format!(
                    "Step '{}' is missing host-recorded execution timestamps.",
                    node.id
                )));
            }
            let checked = commit_of(&node.id)?;
            match node.role {
                NodeRole::Author => {
                    if checked == expected_input {
                        return Err(refused(format!(
                            "Author step '{}' recorded no commit beyond {}.",
                            node.id,
                            short(&expected_input)
                        )));
                    }
                    follows_input(&root, &expected_input, &checked).map_err(|why| {
                        refused(format!(
                            "Author step '{}' provenance invalid: {why}",
                            node.id
                        ))
                    })?;
                }
                NodeRole::Verifier => {
                    if checked != expected_input {
                        return Err(refused(format!(
                            "Verifier step '{}' recorded commit {}, which does not match upstream {}.",
                            node.id,
                            short(&checked),
                            short(&expected_input)
                        )));
                    }
                }
            }
            let (Some(branch), Some(lane)) = (&node.branch, &node.worktree_path) else {
                return Err(refused(format!("Step '{}' has no branch.", node.id)));
            };
            let changed = |why: String| {
                refused(format!(
                    "Step '{}' changed after it was checked: {why}. It is kept at {lane}.",
                    node.id
                ))
            };
            let tip = oid_of(&root, &format!("refs/heads/{branch}^{{commit}}")).map_err(changed)?;
            if tip != checked {
                return Err(changed(format!(
                    "{branch} is at {}, not {}",
                    short(&tip),
                    short(&checked)
                )));
            }
            // The branch is at the checked commit, so a lane that somebody removed
            // took nothing with it that could land. Anything in its place is read.
            let removed = std::fs::symlink_metadata(lane)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            if !removed {
                settled_lane(lane, branch, Some(&checked)).map_err(changed)?;
            }
            expected_input = checked;
        }

        let author = sup
            .dag
            .nodes
            .iter()
            .rev()
            .find(|n| n.role == NodeRole::Author)
            .ok_or_else(|| refused("The campaign has no author step.".to_string()))?;
        let branch = author.branch.clone().unwrap_or_default();
        let target =
            sup.run.target_branch.clone().ok_or_else(|| {
                refused("This campaign records no branch to land on.".to_string())
            })?;
        let checked_out = current_branch(&root);
        if checked_out.as_deref() != Some(target.as_str()) {
            return Err(refused(format!(
                "This campaign lands on {target}, and {} is checked out. Check out {target} and press Land again.",
                checked_out.as_deref().unwrap_or("no branch")
            )));
        }
        let base = sup.dag.base_oid.clone();
        let tip = oid_of(&root, &format!("refs/heads/{target}^{{commit}}")).map_err(refused)?;
        if tip != base && tip != commit {
            return Err(refused(format!(
                "{target} has moved on or back: it is at {}, and the verifier read {branch} from {}.",
                short(&tip),
                short(&base)
            )));
        }

        // A target already at the commit was moved by the person: nothing is
        // left to check, only to record.
        let redefined = if tip == commit {
            Vec::new()
        } else {
            redefined_checks(&root, &base, Some(&commit)).map_err(refused)?
        };
        if !redefined.is_empty() {
            return Err(refused(format!(
                "This campaign changes what the check before landing runs: {}. A campaign does not choose its own checks. Read the change with git diff {} {}, and if you want it, merge {branch} yourself.",
                redefined.join(", "),
                short(&base),
                short(&commit)
            )));
        }

        let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(route, &root, argv);
        gate(&GateArgv::plain_args(&["merge", "--no-edit", &branch]))?;
        let session = session_for(campaign_id, &author.id, &author.launcher, &branch);
        let mut request = LandRequest::new(&root, &branch, &target, &commit);
        request.only_from = Some(base);
        request.verify_in_scratch = true;
        request.session = Some(session.clone());
        request.route = route;
        let landed = global_land_queue().submit_static(request).map_err(|e| {
            let why = e.to_string();
            self.keep_land_check(&repo, campaign_id, &why);
            refused(why)
        })?;
        if let Some(by) = landed.reverted_by.as_deref() {
            return Err(refused(format!(
                "The change was landed before and reverted by {by}."
            )));
        }
        if landed.landed_oid != commit {
            // Only an equal change already in the target can name another
            // commit; anything else must not read as "nothing happened".
            if !landed.already_landed {
                return Err(CommandError::plain(format!(
                    "{target} now has {}, which is not the commit that was checked. Look at {target} before doing anything else.",
                    short(&landed.landed_oid)
                )));
            }
            return Err(refused(format!(
                "{target} already has this change as {}, which is not the commit that was checked.",
                short(&landed.landed_oid)
            )));
        }

        // Landed from here on: what follows is reported, never an error that
        // reads as "not landed".
        let mut notes: Vec<String> = landed.scan_note.iter().cloned().collect();
        if let Err(why) = record_commit_session_note(&root, &commit, Some(&session)) {
            notes.push(format!(
                "The session note couldn't be written: {}",
                why.into_message()
            ));
        }
        self.update(&repo, campaign_id, |sup| {
            sup.mark_landed(ids::now_millis())
                .map_err(|e| CommandError::plain(e.to_string()))?;
            sup.run.landed_commit = Some(commit.clone());
            sup.run.landed_into = Some(target.clone());
            sup.run.land_check = None;
            Ok(())
        })
        .map_err(|e| {
            e.wrap(|e| {
                format!("Commit {commit} is in {target}, but that couldn't be recorded: {e}")
            })
        })?;

        let mut wait = CLEANUP_WAIT;
        let lane_group = format!("campaign-{campaign_id}");
        for node in &sup.dag.nodes {
            let (Some(branch), Some(lane), Some(base)) = (
                &node.branch,
                &node.worktree_path,
                sup.run.commits.get(&node.id),
            ) else {
                continue;
            };
            let retired = retire_lane(
                &repo,
                &LaneToSave {
                    race_id: &lane_group,
                    candidate_id: &node.id,
                    branch,
                    worktree_path: lane,
                    base_oid: base,
                    unsaved: &[],
                },
                &mut wait,
                &mut gate,
            );
            if !retired.worktree_removed {
                notes.push(format!(
                    "Step '{}' is kept: branch {branch}, worktree {lane}.",
                    node.id
                ));
            } else if !retired.branch_deleted {
                notes.push(format!("Branch {branch} is kept."));
            }
            notes.extend(retired.errors);
            if !retired.saved.refs.is_empty() {
                notes.push(format!(
                    "Work of step '{}' that did not land is saved under {}.",
                    node.id,
                    retired.saved.refs.join(", ")
                ));
            }
            if let Some(oid) = retired.unsaved {
                notes.push(format!(
                    "Commit {oid} lost its branch and couldn't be saved."
                ));
            }
        }
        let parent = root.join(".gitpulse").join("campaigns").join(campaign_id);
        // Only an empty folder goes.
        let _ = std::fs::remove_dir(parent);
        let (sup, ()) = self.update(&repo, campaign_id, |sup| {
            sup.run.notes = notes;
            Ok(())
        })?;
        drop(claim);
        self.emit(&sup);
        Ok(sup)
    }

    /// Keeps what the check before landing said, which is shown once and then gone.
    fn keep_land_check(&self, repo: &str, campaign_id: &str, why: &str) {
        let text = bounded(&full_text(why), MAX_REPLY_BYTES).0;
        if let Err(e) = self.update(repo, campaign_id, |sup| {
            sup.run.land_check = Some(text);
            Ok(())
        }) {
            log::warn!(target: "campaigns", "why {campaign_id} didn't land is not kept: {}", e.into_message());
        }
    }
}

/// Puts a step that is over in the ledger. Called with no lock held.
fn record_step(sup: &CampaignDagSupervisor, index: usize) {
    if let Some(draft) = step_draft(sup, index) {
        let _ = crate::ledger::record(draft);
    }
}

fn session_for(
    campaign_id: &str,
    node_id: &str,
    launcher: &str,
    branch: &str,
) -> CommitSessionContext {
    CommitSessionContext {
        session_id: format!("campaign:{campaign_id}:{node_id}"),
        actor_kind: launcher.to_string(),
        transcript_path: None,
        summary: Some(format!(
            "Campaign {campaign_id} step {node_id} ({launcher}) from {branch}"
        )),
    }
}

/// The process-wide runner the app's commands use.
pub fn shared_campaign_runner() -> &'static Arc<CampaignRunner> {
    static RUNNER: OnceLock<Arc<CampaignRunner>> = OnceLock::new();
    RUNNER.get_or_init(|| Arc::new(CampaignRunner::new()))
}

/// Runs each step in a Mavi session.
#[cfg(feature = "gui")]
pub struct MaviCampaignLauncher {
    app: Option<tauri::AppHandle>,
    mavi: crate::mavi::MaviState,
    program_override: Option<String>,
    policy_override: Option<crate::isolation::policy::IsolationPolicy>,
}

#[cfg(feature = "gui")]
impl MaviCampaignLauncher {
    pub fn new(app: tauri::AppHandle, mavi: crate::mavi::MaviState) -> Self {
        Self {
            app: Some(app),
            mavi,
            program_override: None,
            policy_override: None,
        }
    }

    #[cfg(all(test, unix))]
    fn with_test_overrides(
        mavi: crate::mavi::MaviState,
        program: String,
        policy: crate::isolation::policy::IsolationPolicy,
    ) -> Self {
        Self {
            app: None,
            mavi,
            program_override: Some(program),
            policy_override: Some(policy),
        }
    }
}

#[cfg(feature = "gui")]
impl CampaignNodeLauncher for MaviCampaignLauncher {
    fn run(
        &self,
        req: CampaignNodeLaunchRequest,
        limit: Duration,
        cancel: &AtomicBool,
    ) -> CampaignAgentRun {
        let never_ran = |why: String| CampaignAgentRun {
            reply: Err(FailureStage::Launch.because(why)),
            still_running: None,
            trace: AgentTrace::default(),
        };
        let backend = match req.launcher.as_str() {
            "claude" => crate::mavi::MaviBackend::Claude,
            "codex" => crate::mavi::MaviBackend::Codex,
            other => return never_ran(format!("'{other}' cannot run campaign steps")),
        };
        let (ended_tx, ended_rx) = mpsc::channel();
        // In memory only: the record is written once, when the agent is gone.
        let collected = Arc::new(Mutex::new(super::evidence::TraceCollector::new(
            backend == crate::mavi::MaviBackend::Claude,
        )));
        let seen = Arc::clone(&collected);
        let app = self.app.clone();
        let emit: crate::mavi::session::Emit = Arc::new(move |name, payload| {
            if let Some(app) = &app {
                use tauri::Emitter;
                let _ = app.emit(name, payload.clone());
            }
            if name == crate::mavi::session::EVENT {
                let entries = payload.get("entries").and_then(Value::as_array);
                let mut seen = lock(&seen);
                for entry in entries.into_iter().flatten() {
                    if let Some(line) = entry.get("line").and_then(Value::as_str) {
                        let at_ms = entry.get("at_ms").and_then(Value::as_u64);
                        seen.feed(line, at_ms.unwrap_or_else(ids::now_millis));
                    }
                }
            } else if name == crate::mavi::session::STATUS_EVENT {
                lock(&seen).status(&payload);
                if let Some(end) = turn_end(&payload) {
                    let reply = lock(&seen).reply();
                    // Only the first end is read; later ones find nobody.
                    let _ = ended_tx.send(end.map(|()| reply));
                }
            }
        });
        let start = crate::mavi::StartRequest::for_campaign(
            req.worktree_path.clone(),
            backend,
            None,
            &req.consent,
            req.role == NodeRole::Author,
        )
        .one_of_run(
            crate::engine::agent_bus::run_siblings::RunSiblings::Campaign(req.campaign_id.clone()),
            &req.node_id,
            &req.prompt,
        );
        let started = self.mavi.start_with_options(
            start,
            emit,
            self.program_override.clone(),
            self.policy_override.as_ref(),
        );
        let session = match started {
            Ok(summary) => summary.id,
            Err(e) => return never_ran(e.into_message()),
        };
        // Before anything can stop it: only then is it known what it started.
        let watch = match self.mavi.end_watch(&session) {
            Ok(watch) => watch,
            Err(e) => {
                self.mavi.stop_session(&session);
                let why = e.into_message();
                return CampaignAgentRun {
                    reply: Err(FailureStage::Launch.because(why.clone())),
                    still_running: Some(why),
                    trace: lock(&collected).trace(),
                };
            }
        };
        let reply = match self.mavi.send_prompt(&session, &req.prompt) {
            Ok(_) => wait_for_turn(&ended_rx, limit, cancel),
            Err(e) => Err(FailureStage::Launch.because(e.into_message())),
        };
        self.mavi.stop_session(&session);
        let still_running = watch.wait(CLEANUP_WAIT).err();
        // After the stop, so that it has what came until then.
        let trace = lock(&collected).trace();
        CampaignAgentRun {
            reply,
            still_running,
            trace,
        }
    }
}

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;
