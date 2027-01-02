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
use super::dag::{
    load_supervisor, save_supervisor, CampaignDag, CampaignDagSupervisor, CampaignNode, NodeRole,
    NodeStatus,
};
use super::lock::CampaignProcessLock;
use crate::ci_local::redefined_checks;
use crate::engine::best_of_n::commit_lane_leftovers;
use crate::engine::campaign_formal::LeaseMode;
use crate::engine::campaign_formal::LeaseScope;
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
use crate::procguard::LockedSpawn;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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
    pub reply: Result<String, String>,
    /// Why the agent, or something it started, may still be at work.
    pub still_running: Option<String>,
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
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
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
) -> Result<String, String> {
    let began = Instant::now();
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".to_string());
        }
        let left = limit.saturating_sub(began.elapsed());
        if left.is_zero() {
            return Err(format!(
                "ran past the time limit of {} seconds and was stopped",
                limit.as_secs()
            ));
        }
        match turn.recv_timeout(left.min(CANCEL_POLL)) {
            Ok(outcome) => return outcome,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("the agent ended without saying how".to_string());
            }
        }
    }
}

/// Passes only a reply whose one `VERDICT:` line is its last line and is
/// `VERDICT: PASS <commit>`.
pub fn check_verdict(reply: &str, commit: &str) -> Result<(), String> {
    let lines: Vec<&str> = reply
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let verdicts = lines.iter().filter(|l| l.starts_with("VERDICT:")).count();
    match lines.last() {
        Some(last) if verdicts == 1 && *last == format!("VERDICT: PASS {commit}") => Ok(()),
        Some(last) if verdicts == 1 && *last == format!("VERDICT: FAIL {commit}") => {
            Err(format!("Not verified: the verifier rejected commit {commit}."))
        }
        _ => Err(format!(
            "Not verified: the verifier's reply does not end with one readable verdict about commit {commit}."
        )),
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
    _process_lock: CampaignProcessLock,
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

/// Resolves the input commit OID for `node` from its single upstream dependency
/// or `base_oid` when it is a root node.
fn input_oid_for_node(sup: &CampaignDagSupervisor, node: &CampaignNode) -> Result<String, String> {
    match node.depends_on.as_slice() {
        [] => Ok(sup.dag.base_oid.clone()),
        [dep] => sup
            .run
            .commits
            .get(dep)
            .cloned()
            .ok_or_else(|| format!("The upstream step '{dep}' left no commit.")),
        _ => Err(format!(
            "Step '{}' depends on multiple steps; diamond fan-in is not supported.",
            node.id
        )),
    }
}

/// Lists repo-relative files changed between `base` and `head`.
fn changed_files_between(root: &Path, base: &str, head: &str) -> Vec<String> {
    if !is_full_oid(base) || !is_full_oid(head) || base == head {
        return Vec::new();
    }
    let Ok(raw) = git_text(
        root,
        &["diff", "--no-renames", "--name-only", "-z", base, head],
    ) else {
        return Vec::new();
    };
    raw.split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

/// Resets an interrupted worktree back to `input_oid` on `branch` and removes
/// untracked leftovers so the node can be retried cleanly.
fn reset_worktree_to_input(lane: &Path, branch: &str, input_oid: &str) -> Result<(), String> {
    let checkout = git_captured(lane, &["checkout", "-B", branch, input_oid])
        .map_err(CommandError::into_message)?;
    if !checkout.success {
        return Err(format!(
            "failed to reset branch {branch} to {}: {}",
            short(input_oid),
            String::from_utf8_lossy(&checkout.stderr).trim()
        ));
    }
    let reset =
        git_captured(lane, &["reset", "--hard", input_oid]).map_err(CommandError::into_message)?;
    if !reset.success {
        return Err(format!(
            "failed to hard-reset worktree to {}: {}",
            short(input_oid),
            String::from_utf8_lossy(&reset.stderr).trim()
        ));
    }
    let clean = git_captured(lane, &["clean", "-fd"]).map_err(CommandError::into_message)?;
    if !clean.success {
        return Err(format!(
            "failed to clean untracked files in worktree: {}",
            String::from_utf8_lossy(&clean.stderr).trim()
        ));
    }
    Ok(())
}

/// Walks upstream from a terminal `Verifier` node to find the most recent
/// `Author` node on its branch.
fn terminal_author_for<'a>(
    dag: &'a CampaignDag,
    verifier: &'a CampaignNode,
) -> Option<&'a CampaignNode> {
    let by_id: BTreeMap<&str, &CampaignNode> =
        dag.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut cur = verifier;
    let mut seen = BTreeSet::new();
    while seen.insert(cur.id.as_str()) {
        if cur.role == NodeRole::Author {
            return Some(cur);
        }
        let dep = cur.depends_on.first()?;
        cur = by_id.get(dep.as_str()).copied()?;
    }
    None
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
    let input = input_oid_for_node(sup, node)?;
    let head = settled_lane(lane, branch, None)
        .map_err(|why| format!("Not yet: {why}. Commit them in {lane} first."))?;
    if head == input {
        return Err(format!("Not yet: nothing has been committed in {lane}."));
    }
    follows_input(root, &input, &head)?;
    Ok(head)
}

/// The step's task, with what the runner needs of its agent.
fn prompt_for(sup: &CampaignDagSupervisor, index: usize, input: &str) -> String {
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
        let process_lock = CampaignProcessLock::try_acquire(Path::new(repo), campaign_id)?;
        live.insert(key.clone(), Arc::clone(&cancel));
        Ok(Claim {
            runner: Arc::clone(self),
            key,
            cancel,
            _process_lock: process_lock,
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

    /// Starts a fresh campaign or resumes an interrupted / waiting campaign
    /// directly (for headless CLI invocation and integration tests) using
    /// `HostRoute::Unmarked` policy gating.
    pub fn start_campaign_direct(
        self: &Arc<Self>,
        repo_path: &str,
        campaign_id: &str,
        agreed: &AgreedCampaign,
        launcher: Arc<dyn CampaignNodeLauncher>,
        consent: CampaignConsent,
    ) -> Result<CampaignDagSupervisor, CommandError> {
        self.start_campaign(
            repo_path,
            campaign_id,
            agreed,
            CampaignLaunch {
                launcher,
                consent,
                route: HostRoute::Unmarked,
            },
        )
    }

    /// Lands a verified campaign directly (for headless CLI invocation and
    /// integration tests) using `HostRoute::Unmarked` policy gating.
    pub fn land_campaign_direct(
        self: &Arc<Self>,
        repo_path: &str,
        campaign_id: &str,
    ) -> Result<CampaignDagSupervisor, CommandError> {
        self.land_campaign(repo_path, campaign_id, HostRoute::Unmarked)
    }

    /// Starts a campaign that has never been started, or recovers and resumes
    /// an interrupted/waiting campaign, if it is still what the person saw.
    /// Its steps run on a thread of their own.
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
            let has_cancelled = sup
                .dag
                .nodes
                .iter()
                .any(|n| n.status == NodeStatus::Cancelled);
            let all_passed = !sup.dag.nodes.is_empty()
                && sup.dag.nodes.iter().all(|n| n.status == NodeStatus::Passed);
            // A campaign waiting for the person's commit goes on where it was.
            let waiting = sup.run.awaiting_commit.clone();
            let resumes_waiting = waiting.as_ref().is_some_and(|id| {
                sup.dag.nodes.iter().all(|n| match n.status {
                    NodeStatus::Passed | NodeStatus::Pending => true,
                    NodeStatus::Running => n.id == *id,
                    _ => false,
                })
            });
            let fresh = sup.run.started_at_ms.is_none()
                && sup.dag.nodes.iter().all(|n| n.status == NodeStatus::Pending);
            let resumes_interrupted = sup.run.started_at_ms.is_some()
                && !sup.landed
                && !has_cancelled
                && !all_passed
                && waiting.is_none();
            if sup.landed || !(fresh || resumes_waiting || resumes_interrupted) {
                return Err(CommandError::plain(format!(
                    "Campaign '{campaign_id}' was already started, verified, or cancelled. It does not run again; create a new one."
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
            sup.run.notes.clear();
            if resumes_interrupted {
                recover_interrupted_worktrees(&root, sup)?;
            }
            sup.run.started_at_ms.get_or_insert_with(ids::now_millis);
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

    /// Runs DAG steps concurrently up to `max_concurrency` using
    /// `CampaignDagSupervisor::ready_nodes` (preserving Study 010 scheduling).
    fn drive(
        &self,
        claim: &Claim,
        repo: &str,
        campaign_id: &str,
        launcher: &dyn CampaignNodeLauncher,
        consent: &CampaignNodeConsent,
        route: HostRoute,
    ) {
        // Complete any step that was awaiting a human commit first.
        if let Ok(now) = self.load(repo, campaign_id) {
            if let Some(waiting_id) = now.run.awaiting_commit.clone() {
                if let Some(index) = now.dag.nodes.iter().position(|n| n.id == waiting_id) {
                    let outcome = committed_by_person(Path::new(repo), &now, index).map(Some);
                    if self
                        .record_node_outcome(repo, campaign_id, &waiting_id, index, outcome)
                        .is_err()
                    {
                        return;
                    }
                }
            }
        } else {
            return;
        }

        let (tx, rx) = mpsc::channel::<(String, usize, Result<Option<String>, String>)>();
        let mut in_flight = 0usize;

        std::thread::scope(|scope| loop {
            if !claim.cancel.load(Ordering::Acquire) && !self.closing.load(Ordering::Acquire) {
                let scheduled = self.update(repo, campaign_id, |sup| {
                    if sup.run.awaiting_commit.is_some() {
                        return Ok(Vec::new());
                    }
                    let ready = sup.ready_nodes();
                    let mut started = Vec::new();
                    for node_id in ready {
                        let Some(index) = sup.dag.nodes.iter().position(|n| n.id == node_id) else {
                            continue;
                        };
                        sup.start_node(&node_id, ids::now_millis())
                            .map_err(|e| CommandError::plain(e.to_string()))?;
                        started.push((node_id, index));
                    }
                    Ok(started)
                });
                match scheduled {
                    Ok((_, started)) => {
                        for (node_id, index) in started {
                            in_flight += 1;
                            let tx = tx.clone();
                            scope.spawn(move || {
                                let outcome = self.run_node(
                                    claim,
                                    repo,
                                    campaign_id,
                                    index,
                                    launcher,
                                    consent,
                                    route,
                                );
                                let _ = tx.send((node_id, index, outcome));
                            });
                        }
                    }
                    Err(why) => {
                        log::warn!(
                            target: "campaigns",
                            "campaign {campaign_id} scheduling stopped: {}",
                            why.into_message()
                        );
                        break;
                    }
                }
            }

            if in_flight == 0 {
                break;
            }

            let Ok((node_id, index, outcome)) = rx.recv() else {
                break;
            };
            in_flight = in_flight.saturating_sub(1);
            if let Err(why) = self.record_node_outcome(repo, campaign_id, &node_id, index, outcome)
            {
                log::warn!(
                    target: "campaigns",
                    "campaign {campaign_id} failed recording {node_id}: {why}"
                );
            }
        });

        if let Ok(sup) = self.load(repo, campaign_id) {
            if !sup.dag.nodes.is_empty()
                && sup.dag.nodes.iter().all(|n| n.status == NodeStatus::Passed)
            {
                self.name_what_landing_touches(repo, &sup);
            }
        }
    }

    fn record_node_outcome(
        &self,
        repo: &str,
        campaign_id: &str,
        node_id: &str,
        index: usize,
        outcome: Result<Option<String>, String>,
    ) -> Result<bool, String> {
        let root = Path::new(repo);
        let res = self.update(repo, campaign_id, |sup| {
            // A cancel that came meanwhile stands.
            let running = sup
                .dag
                .nodes
                .iter()
                .any(|n| n.id == node_id && n.status == NodeStatus::Running);
            if !running {
                return Ok(false);
            }
            let (passed, staged_files, why) = match outcome {
                Ok(Some(commit)) => {
                    let node = &sup.dag.nodes[index];
                    let staged = if node.role == NodeRole::Author && !node.lease_scopes.is_empty() {
                        let input = input_oid_for_node(sup, node).unwrap_or_else(|_| sup.dag.base_oid.clone());
                        changed_files_between(root, &input, &commit)
                    } else {
                        Vec::new()
                    };
                    sup.run.commits.insert(node_id.to_string(), commit);
                    (true, staged, None)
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
                Err(why) => (false, Vec::new(), Some(why)),
            };
            sup.run.awaiting_commit = None;
            let staged_refs: Vec<&str> = staged_files.iter().map(String::as_str).collect();
            let staged_opt = if passed && !staged_refs.is_empty() {
                Some(staged_refs.as_slice())
            } else {
                None
            };
            sup.complete_node(node_id, passed, staged_opt, why, ids::now_millis())
                .map_err(|e| CommandError::plain(e.to_string()))?;
            Ok(passed)
        });
        match res {
            Ok((_, passed)) => Ok(passed),
            Err(why) => Err(why.into_message()),
        }
    }

    /// Says before Land what the verified change does to the checks and hooks.
    fn name_what_landing_touches(&self, repo: &str, sup: &CampaignDagSupervisor) {
        let root = Path::new(repo);
        let terminals = sup.dag.terminal_verifiers();
        let commits: Vec<String> = if terminals.is_empty() {
            sup.dag
                .nodes
                .last()
                .and_then(|n| sup.run.commits.get(&n.id).cloned())
                .into_iter()
                .collect()
        } else {
            terminals
                .iter()
                .filter_map(|n| sup.run.commits.get(&n.id).cloned())
                .collect()
        };
        if commits.is_empty() {
            return;
        }
        let base = &sup.dag.base_oid;
        let mut notes = Vec::new();
        for commit in &commits {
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
    ) -> Result<Option<String>, String> {
        let plain = CommandError::into_message;
        let sup = self.load(repo, campaign_id).map_err(plain)?;
        let node = sup.dag.nodes[index].clone();
        let input = input_oid_for_node(&sup, &node)?;
        let root = Path::new(repo);
        let branch = node
            .branch
            .clone()
            .unwrap_or_else(|| format!("campaign/{campaign_id}/{}", node.id));
        validate_ref_name(&branch).map_err(plain)?;
        let parent = root.join(".gitpulse").join("campaigns").join(campaign_id);
        std::fs::create_dir_all(&parent)
            .map_err(|e| format!("its worktree folder couldn't be made: {e}"))?;
        let path = parent.join(&node.id).to_string_lossy().into_owned();
        let lane = if let Some(existing) = node
            .worktree_path
            .as_deref()
            .filter(|p| Path::new(p).is_dir() && settled_lane(p, &branch, Some(&input)).is_ok())
        {
            existing.to_string()
        } else if Path::new(&path).is_dir() && settled_lane(&path, &branch, Some(&input)).is_ok() {
            path
        } else {
            let add = add_worktree_argv(&path, Some(&branch), Some(&input), false);
            harness_policy_gate(route, root, &add.args()).map_err(plain)?;
            add_worktree_extended(repo, &path, Some(&branch), Some(&input), false, false, None)
                .map_err(plain)?
                .path
        };
        // On disk before the agent starts, so that it can be found whatever happens.
        self.update(repo, campaign_id, |sup| {
            let node = &mut sup.dag.nodes[index];
            node.branch = Some(branch.clone());
            node.worktree_path = Some(lane.clone());
            Ok(())
        })
        .map_err(plain)?;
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
                .map_err(plain)?;
            }
        }
        if claim.cancel.load(Ordering::Acquire) {
            return Err("cancelled".to_string());
        }
        if let Some(why) = program_refusal(Path::new(&lane)) {
            return Err(format!("No agent was started: {why}."));
        }

        let run = launcher.run(
            CampaignNodeLaunchRequest {
                campaign_id: campaign_id.to_string(),
                node_id: node.id.clone(),
                role: node.role,
                worktree_path: lane.clone(),
                branch: branch.clone(),
                launcher: node.launcher.clone(),
                prompt: prompt_for(&sup, index, &input),
                consent: consent.clone(),
            },
            self.node_timeout(),
            &claim.cancel,
        );
        if let Some(why) = run.still_running {
            return Err(format!(
                "Its agent may still be running, so nothing of it was taken: {why}"
            ));
        }
        if self.closing.load(Ordering::Acquire) {
            return Err("Waylode quit while this agent was running.".to_string());
        }
        let reply = run.reply?;
        // Refused by the repository's hooks or settings; see lane_hooks.
        if let Some(why) = program_refusal(Path::new(&lane)) {
            return Err(format!(
                "Nothing of this step was taken, and nothing was read from its worktree: {why}."
            ));
        }

        match node.role {
            NodeRole::Verifier => {
                settled_lane(&lane, &branch, Some(&input))
                    .map_err(|why| format!("Not verified: {why}."))?;
                check_verdict(&reply, &input)?;
                Ok(Some(input))
            }
            NodeRole::Author => {
                if current_branch(Path::new(&lane)).as_deref() != Some(branch.as_str()) {
                    return Err(format!("Its worktree is no longer on {branch}."));
                }
                // With such hooks or settings the person commits; see lane_hooks.
                if !unattended_hooks(Path::new(&lane)).is_empty()
                    && (oid_of(Path::new(&lane), "HEAD^{commit}")? != input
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
                .map_err(plain)?;
                let head = settled_lane(&lane, &branch, None)
                    .map_err(|why| format!("After committing its work, {why}."))?;
                if head == input {
                    return Err("The agent made no change.".to_string());
                }
                follows_input(root, &input, &head)?;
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
        let (root, repo) = open(repo_path)?;
        // Acquire the cross-process lock if this process does not already hold it via `Claim`.
        let _process_lock = if self.is_live(&repo, campaign_id) {
            None
        } else {
            Some(CampaignProcessLock::try_acquire(&root, campaign_id)?)
        };
        let open_step =
            |status: NodeStatus| matches!(status, NodeStatus::Running | NodeStatus::Pending);
        let (sup, ()) = self.update(&repo, campaign_id, |sup| {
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
                if sup
                    .dag
                    .nodes
                    .iter()
                    .any(|n| n.id == *id && open_step(n.status))
                {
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
            Ok(())
        })?;
        if let Some(cancel) = lock(&self.live).get(&(repo, campaign_id.to_string())) {
            cancel.store(true, Ordering::Release);
        }
        Ok(sup)
    }

    /// Lands a verified campaign on the branch it was created on.
    ///
    /// For a single verified branch, fast-forwards `target_branch` from `base_oid`
    /// to the verified commit. For multi-branch parallel DAGs, submits each
    /// verified terminal branch as an ordered `LandRequest` batch to
    /// `global_land_queue()` with `verify_in_scratch = true` and records each
    /// landed commit via `CampaignDagSupervisor::land_campaign_step`. Then
    /// retires all lanes.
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
        let refused = |why: String| CommandError::plain(format!("Nothing was landed. {why}"));
        let commit_of = |id: &str| {
            sup.run
                .commits
                .get(id)
                .cloned()
                .ok_or_else(|| refused(format!("Step '{id}' has no recorded commit.")))
        };

        if sup.run.started_at_ms.is_none() {
            return Err(refused(
                "This campaign has no host-recorded start timestamp.".to_string(),
            ));
        }

        // Validate every node's provenance in topological order: each lane still
        // holds what was checked, nothing newer, and base -> author -> verifier
        // lineage is intact on every branch.
        let topo = sup.dag.validate().map_err(|e| refused(e.to_string()))?;
        let node_by_id: BTreeMap<&str, &CampaignNode> =
            sup.dag.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        for node_id in &topo {
            let node = node_by_id[node_id.as_str()];
            if node.started_at_ms.is_none() || node.finished_at_ms.is_none() {
                return Err(refused(format!(
                    "Step '{}' is missing host-recorded execution timestamps.",
                    node.id
                )));
            }
            let expected_input = input_oid_for_node(&sup, node).map_err(refused)?;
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
        }

        let terminal_verifiers = sup.dag.terminal_verifiers();
        if terminal_verifiers.is_empty() {
            return Err(refused(
                "The campaign has no terminal verifier step.".to_string(),
            ));
        }

        struct TerminalBranch {
            author_id: String,
            author_launcher: String,
            author_proposal_id: Option<u64>,
            branch: String,
            commit: String,
        }

        let mut branches = Vec::with_capacity(terminal_verifiers.len());
        for verifier in &terminal_verifiers {
            let author = terminal_author_for(&sup.dag, verifier).ok_or_else(|| {
                refused(format!(
                    "Verifier '{}' has no upstream author step.",
                    verifier.id
                ))
            })?;
            let branch = author
                .branch
                .clone()
                .ok_or_else(|| refused(format!("Author step '{}' has no branch.", author.id)))?;
            let commit = commit_of(&verifier.id)?;
            branches.push(TerminalBranch {
                author_id: author.id.clone(),
                author_launcher: author.launcher.clone(),
                author_proposal_id: author.proposal_id,
                branch,
                commit,
            });
        }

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
        if branches.len() == 1 {
            let only_commit = &branches[0].commit;
            let only_branch = &branches[0].branch;
            if tip != base && tip != *only_commit {
                return Err(refused(format!(
                    "{target} has moved on or back: it is at {}, and the verifier read {only_branch} from {}.",
                    short(&tip),
                    short(&base)
                )));
            }
        } else if tip != base {
            return Err(refused(format!(
                "{target} has moved on or back: it is at {}, and the campaign was created from {}.",
                short(&tip),
                short(&base)
            )));
        }

        let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(route, &root, argv);
        for item in &branches {
            let redefined = if branches.len() == 1 && tip == item.commit {
                Vec::new()
            } else {
                redefined_checks(&root, &base, Some(&item.commit)).map_err(refused)?
            };
            if !redefined.is_empty() {
                return Err(refused(format!(
                    "This campaign changes what the check before landing runs: {}. A campaign does not choose its own checks. Read the change with git diff {} {}, and if you want it, merge {} yourself.",
                    redefined.join(", "),
                    short(&base),
                    short(&item.commit),
                    item.branch
                )));
            }
            gate(&GateArgv::plain_args(&["merge", "--no-edit", &item.branch]))?;
        }

        let mut notes: Vec<String> = Vec::new();
        // Pairs of (author_id, author_proposal_id, branch_commit, landed_oid, session).
        let mut landed_steps: Vec<(String, Option<u64>, String, String, CommitSessionContext)> =
            Vec::with_capacity(branches.len());

        if branches.len() == 1 {
            let item = &branches[0];
            let session = session_for(
                campaign_id,
                &item.author_id,
                &item.author_launcher,
                &item.branch,
            );
            let mut request = LandRequest::new(&root, &item.branch, &target, &item.commit);
            request.only_from = Some(base.clone());
            request.verify_in_scratch = true;
            request.session = Some(session.clone());
            request.route = route;
            let landed = global_land_queue()
                .submit_static(request)
                .map_err(|e| refused(e.to_string()))?;
            if let Some(by) = landed.reverted_by.as_deref() {
                return Err(refused(format!(
                    "The change was landed before and reverted by {by}."
                )));
            }
            if landed.landed_oid != item.commit {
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
            notes.extend(landed.scan_note.iter().cloned());
            landed_steps.push((
                item.author_id.clone(),
                item.author_proposal_id,
                item.commit.clone(),
                landed.landed_oid,
                session,
            ));
        } else {
            let mut requests = Vec::with_capacity(branches.len());
            let mut sessions = Vec::with_capacity(branches.len());
            for item in &branches {
                let session = session_for(
                    campaign_id,
                    &item.author_id,
                    &item.author_launcher,
                    &item.branch,
                );
                let mut request = LandRequest::new(&root, &item.branch, &target, &item.commit);
                request.verify_in_scratch = true;
                request.allow_solo_hook_fallback = false;
                request.session = Some(session.clone());
                request.route = route;
                requests.push(request);
                sessions.push(session);
            }
            let outcomes = global_land_queue().submit_batch_static(requests);
            if outcomes.len() != branches.len() {
                return Err(refused(format!(
                    "LandQueue returned {} outcomes for {} branches.",
                    outcomes.len(),
                    branches.len()
                )));
            }
            for ((item, session), outcome_res) in branches
                .iter()
                .zip(sessions.into_iter())
                .zip(outcomes.into_iter())
            {
                let landed = outcome_res.map_err(|e| {
                    refused(format!(
                        "Batch landing failed for branch '{}': {e}",
                        item.branch
                    ))
                })?;
                if let Some(by) = landed.reverted_by.as_deref() {
                    return Err(refused(format!(
                        "Branch '{}' was landed before and reverted by {by}.",
                        item.branch
                    )));
                }
                notes.extend(landed.scan_note.iter().cloned());
                landed_steps.push((
                    item.author_id.clone(),
                    item.author_proposal_id,
                    item.commit.clone(),
                    landed.landed_oid,
                    session,
                ));
            }
        }

        let final_commit = landed_steps
            .last()
            .map(|(_, _, _, oid, _)| oid.clone())
            .ok_or_else(|| refused("No commit was landed.".to_string()))?;

        // Landed from here on: what follows is reported, never an error that
        // reads as "not landed".
        for (_, _, _, landed_oid, session) in &landed_steps {
            if let Err(why) = record_commit_session_note(&root, landed_oid, Some(session)) {
                notes.push(format!(
                    "The session note couldn't be written for {}: {}",
                    short(landed_oid),
                    why.into_message()
                ));
            }
        }
        self.update(&repo, campaign_id, |sup| {
            for (author_id, proposal_id_opt, branch_commit, landed_oid, _) in &landed_steps {
                if sup.controller.target_oid() == landed_oid.as_str() {
                    continue;
                }
                let pid = if let Some(pid) = proposal_id_opt {
                    *pid
                } else {
                    let parent = sup.controller.target_oid().to_string();
                    let changed = changed_files_between(&root, &base, branch_commit);
                    let files_owned = if changed.is_empty() {
                        vec![format!(".campaign-{author_id}")]
                    } else {
                        changed
                    };
                    let mut scopes = Vec::with_capacity(files_owned.len());
                    for path in &files_owned {
                        scopes.push(
                            LeaseScope::file(path)
                                .map_err(|e| CommandError::plain(format!("{e:?}")))?,
                        );
                    }
                    let _ = sup.controller.release_lane_leases(author_id);
                    sup.controller
                        .acquire_leases(author_id, LeaseMode::Write, scopes)
                        .map_err(|e| CommandError::plain(format!("{e:?}")))?;
                    let files_refs: Vec<&str> = files_owned.iter().map(String::as_str).collect();
                    sup.controller
                        .stage_proposal(author_id, &parent, &files_refs)
                        .map_err(|e| CommandError::plain(format!("{e:?}")))?
                };
                sup.land_campaign_step(pid, landed_oid)
                    .map_err(|e| CommandError::plain(e.to_string()))?;
                let _ = sup.controller.release_lane_leases(author_id);
            }
            sup.mark_landed(ids::now_millis())
                .map_err(|e| CommandError::plain(e.to_string()))?;
            sup.run.landed_commit = Some(final_commit.clone());
            sup.run.landed_into = Some(target.clone());
            Ok(())
        })
        .map_err(|e| {
            e.wrap(|e| {
                format!("Commit {final_commit} is in {target}, but that couldn't be recorded: {e}")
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
}

/// Inspects interrupted worktrees during `start_campaign` recovery:
/// - If an interrupted `Author` node has a clean settled commit ahead of its
///   input OID, adopts that commit and transitions the node to `Passed`.
/// - Otherwise resets any dirty/incomplete worktree back to its input OID and
///   transitions the node (and downstream `Blocked` nodes) back to `Pending`.
fn recover_interrupted_worktrees(
    root: &Path,
    sup: &mut CampaignDagSupervisor,
) -> Result<(), CommandError> {
    let topo = sup
        .dag
        .validate()
        .map_err(|e| CommandError::plain(e.to_string()))?;
    let now_ms = ids::now_millis();
    for node_id in topo {
        let Some(idx) = sup.dag.nodes.iter().position(|n| n.id == node_id) else {
            continue;
        };
        let node = sup.dag.nodes[idx].clone();
        match node.status {
            NodeStatus::Running | NodeStatus::Failed => {
                let input = input_oid_for_node(sup, &node).map_err(CommandError::plain)?;
                let has_worktree = node
                    .worktree_path
                    .as_deref()
                    .is_some_and(|p| Path::new(p).is_dir());
                if node.role == NodeRole::Author && has_worktree {
                    let branch = node.branch.as_deref().unwrap_or("");
                    let lane = node.worktree_path.as_deref().unwrap_or("");
                    if let Ok(head) = settled_lane(lane, branch, None) {
                        if head != input
                            && follows_input(root, &input, &head).is_ok()
                            && program_refusal(Path::new(lane)).is_none()
                        {
                            sup.adopt_recovered_author(&node_id, &head, now_ms)
                                .map_err(|e| CommandError::plain(e.to_string()))?;
                            sup.run.notes.push(format!(
                                "Recovered step '{}': adopted clean pre-crash commit {}.",
                                node_id,
                                short(&head)
                            ));
                            continue;
                        }
                    }
                    if !branch.is_empty() && !lane.is_empty() {
                        reset_worktree_to_input(Path::new(lane), branch, &input)
                            .map_err(CommandError::plain)?;
                    }
                    sup.reset_node_for_retry(
                        &node_id,
                        &format!("reset dirty/incomplete worktree to {}", short(&input)),
                        now_ms,
                    )
                    .map_err(|e| CommandError::plain(e.to_string()))?;
                    sup.run.notes.push(format!(
                        "Recovered step '{}': reset worktree to {} for retry.",
                        node_id,
                        short(&input)
                    ));
                } else {
                    if has_worktree {
                        if let (Some(branch), Some(lane)) =
                            (node.branch.as_deref(), node.worktree_path.as_deref())
                        {
                            reset_worktree_to_input(Path::new(lane), branch, &input)
                                .map_err(CommandError::plain)?;
                        }
                    }
                    sup.reset_node_for_retry(&node_id, "reset interrupted step for retry", now_ms)
                        .map_err(|e| CommandError::plain(e.to_string()))?;
                    sup.run
                        .notes
                        .push(format!("Recovered step '{}': reset for retry.", node_id));
                }
            }
            NodeStatus::Blocked => {
                let any_failed_or_cancelled = node.depends_on.iter().any(|dep| {
                    sup.dag.nodes.iter().any(|n| {
                        n.id == *dep
                            && matches!(n.status, NodeStatus::Failed | NodeStatus::Cancelled)
                    })
                });
                if !any_failed_or_cancelled {
                    sup.reset_node_for_retry(&node_id, "upstream recovered", now_ms)
                        .map_err(|e| CommandError::plain(e.to_string()))?;
                }
            }
            NodeStatus::Pending | NodeStatus::Passed | NodeStatus::Cancelled => {}
        }
    }
    Ok(())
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

/// Runs a campaign step directly via the local `claude` or `codex` CLI binary
/// without requiring the desktop app or `wayloded`.
#[derive(Debug, Default, Clone, Copy)]
pub struct HeadlessCliCampaignLauncher;

impl CampaignNodeLauncher for HeadlessCliCampaignLauncher {
    fn run(
        &self,
        req: CampaignNodeLaunchRequest,
        limit: Duration,
        cancel: &AtomicBool,
    ) -> CampaignAgentRun {
        let never_ran = |why: String| CampaignAgentRun {
            reply: Err(why),
            still_running: None,
        };
        let mut cmd = match req.launcher.as_str() {
            "claude" => {
                let mut c = Command::new("claude");
                c.args([
                    "-p",
                    &req.prompt,
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--permission-mode",
                    "dontAsk",
                ]);
                if req.role == NodeRole::Author {
                    c.args([
                        "--allowedTools",
                        "Edit(/**)",
                        "--disallowedTools",
                        "Edit(.git)",
                        "Edit(.devcouncil)",
                        "Edit(/.waylode/hooks.*)",
                        "Edit(/.waylode/capability-grants.json)",
                        "Edit(/.waylode/*-policy.json)",
                        "Edit(/.gitpulse/hooks.*)",
                        "Edit(/.gitpulse/capability-grants.json)",
                        "Edit(/.gitpulse/*-policy.json)",
                    ]);
                }
                c
            }
            "codex" => {
                let mut c = Command::new("codex");
                let sandbox = if req.role == NodeRole::Author {
                    "workspace-write"
                } else {
                    "read-only"
                };
                c.args(["exec", "--json", "-s", sandbox, &req.prompt]);
                c
            }
            other => return never_ran(format!("'{other}' cannot run campaign steps")),
        };
        cmd.current_dir(&req.worktree_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = match cmd.spawn_locked() {
            Ok(child) => child,
            Err(e) => {
                return never_ran(format!(
                    "failed to spawn headless '{}' CLI: {e}",
                    req.launcher
                ))
            }
        };

        let stdout = child.stdout.take();
        let (tx, rx) = mpsc::channel::<String>();
        let reader_handle = stdout.map(|out| {
            std::thread::spawn(move || {
                let mut collector = ReplyCollector::default();
                let mut fallback_lines = Vec::new();
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    collector.feed(&line);
                    if !line.trim().is_empty() {
                        fallback_lines.push(line);
                    }
                }
                let collected = collector.reply();
                let reply = if collected.trim().is_empty() {
                    fallback_lines.join("\n")
                } else {
                    collected
                };
                let _ = tx.send(reply);
            })
        });

        let began = Instant::now();
        let exit_result: Option<Result<std::process::ExitStatus, String>>;
        loop {
            if cancel.load(Ordering::Acquire) {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(h) = reader_handle {
                    let _ = h.join();
                }
                return CampaignAgentRun {
                    reply: Err("cancelled".to_string()),
                    still_running: None,
                };
            }
            if began.elapsed() >= limit {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(h) = reader_handle {
                    let _ = h.join();
                }
                return CampaignAgentRun {
                    reply: Err(format!(
                        "ran past the time limit of {} seconds and was stopped",
                        limit.as_secs()
                    )),
                    still_running: None,
                };
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_result = Some(Ok(status));
                    break;
                }
                Ok(None) => std::thread::sleep(CANCEL_POLL),
                Err(e) => {
                    exit_result = Some(Err(format!("failed waiting for agent: {e}")));
                    break;
                }
            }
        }

        if let Some(h) = reader_handle {
            let _ = h.join();
        }
        let reply_text = rx.try_recv().unwrap_or_default();
        let reply = match exit_result {
            Some(Ok(status)) if status.success() => Ok(reply_text),
            Some(Ok(status)) => Err(format!(
                "the headless '{}' agent exited with status {}",
                req.launcher,
                status
                    .code()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "signal".to_string())
            )),
            Some(Err(why)) => Err(why),
            None => Err("the headless agent ended without status".to_string()),
        };
        CampaignAgentRun {
            reply,
            still_running: None,
        }
    }
}

/// Runs each step in a Mavi session.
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
            reply: Err(why),
            still_running: None,
        };
        let backend = match req.launcher.as_str() {
            "claude" => crate::mavi::MaviBackend::Claude,
            "codex" => crate::mavi::MaviBackend::Codex,
            other => return never_ran(format!("'{other}' cannot run campaign steps")),
        };
        let (ended_tx, ended_rx) = mpsc::channel();
        let collected = Mutex::new(ReplyCollector::default());
        let app = self.app.clone();
        let emit: crate::mavi::session::Emit = Arc::new(move |name, payload| {
            if let Some(app) = &app {
                use tauri::Emitter;
                let _ = app.emit(name, payload.clone());
            }
            if name == crate::mavi::session::EVENT {
                let entries = payload.get("entries").and_then(Value::as_array);
                let mut collected = lock(&collected);
                for line in entries
                    .into_iter()
                    .flatten()
                    .filter_map(|e| e.get("line").and_then(Value::as_str))
                {
                    collected.feed(line);
                }
            } else if name == crate::mavi::session::STATUS_EVENT {
                if let Some(end) = turn_end(&payload) {
                    let reply = lock(&collected).reply();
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
        let session = match self.mavi.start_with_options(start, emit, None, None) {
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
                    reply: Err(why.clone()),
                    still_running: Some(why),
                };
            }
        };
        let reply = match self.mavi.send_prompt(&session, &req.prompt) {
            Ok(_) => wait_for_turn(&ended_rx, limit, cancel),
            Err(e) => Err(e.into_message()),
        };
        self.mavi.stop_session(&session);
        CampaignAgentRun {
            reply,
            still_running: watch.wait(CLEANUP_WAIT).err(),
        }
    }
}

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;
