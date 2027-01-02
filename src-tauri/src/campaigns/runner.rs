// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Runs a campaign a person started: an acyclic graph of steps, in waves of at
//! most `max_concurrency` agents, each in its own worktree. Parallel branches
//! converge on one verifier or each end in their own; the pass verdicts name the
//! commits that may land, and one commit lands or none does.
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
//! Nothing else leaves `passed`, `failed`, `blocked` or `cancelled`, with one
//! exception: a person may resume a campaign that was cut off or failed. Steps
//! that passed keep their commits and do not run again. An author that had
//! already committed its work when the run was cut off is taken at that commit;
//! every other unfinished step starts over in a new worktree, and what its old
//! one held is saved first. A plain start never does this. A person lands a
//! campaign whose steps all passed; the branch it was created on then
//! fast-forwards from its base to the verified commit or nothing happens. A step
//! still `running` in a campaign this process does not drive is shown as
//! interrupted.

#![cfg_attr(not(any(feature = "gui", test)), allow(dead_code))]

use super::commands::{to_dag_view, CampaignDagView};
use super::dag::{load_supervisor, save_supervisor, CampaignDagSupervisor, NodeRole, NodeStatus};
use super::lock::CampaignFileLock;
use crate::ci_local::redefined_checks;
use crate::engine::best_of_n::commit_lane_leftovers;
use crate::engine::git_cli::{git_captured, git_text, validate_repo};
use crate::engine::git_writer::{
    is_full_oid, record_commit_session_note, validate_ref_name, CommitSessionContext,
};
use crate::engine::land_queue::{global_land_queue, harness_policy_gate, LandRequest};
use crate::engine::lane_hooks::{
    edit_refusal, hook_files_changed, program_refusal, unattended_hooks, WORKTREE_EDIT_ARGS,
};
use crate::engine::object_quarantine::{parse_merge_tree_output, MergeOutcome, ObjectQuarantine};
use crate::engine::retired_lane::{retire_lane, LaneToSave};
use crate::engine::worktree::{
    add_worktree_argv, add_worktree_extended, user_changed_paths_before_removal,
};
use crate::harness::{GateArgv, HostRoute};
use crate::ipc_error::CommandError;
use crate::ledger::ids;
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
/// Why a step failed that an app or daemon exit cut off. Read back on resume.
const QUIT_WHILE_RUNNING: &str = "Waylode quit while this agent was running.";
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

    /// How many concurrent agent slots are currently available to this launcher.
    /// Defaults to unbounded so mock launchers defer solely to `max_concurrency`.
    fn available_slots(&self) -> usize {
        usize::MAX
    }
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
            // `codex exec --json`.
            Some("item.completed")
                if value.pointer("/item/type").and_then(Value::as_str) == Some("agent_message") =>
            {
                value
                    .pointer("/item/text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            }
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
    _file_lock: CampaignFileLock,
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

/// Resolves the single input commit OID that `index` started from (for waiting
/// steps or provenance checks). Multi-parent nodes use the host-recorded
/// `merged_inputs` entry.
fn recorded_node_input(sup: &CampaignDagSupervisor, index: usize) -> Result<String, String> {
    let node = &sup.dag.nodes[index];
    if let Some(merged) = sup.run.merged_inputs.get(&node.id) {
        return Ok(merged.clone());
    }
    if node.depends_on.is_empty() {
        return Ok(sup.dag.base_oid.clone());
    }
    if node.depends_on.len() == 1 {
        return sup
            .run
            .commits
            .get(&node.depends_on[0])
            .cloned()
            .ok_or_else(|| format!("Parent step '{}' left no commit.", node.depends_on[0]));
    }
    Err(format!(
        "Multi-parent step '{}' has no recorded merged input commit.",
        node.id
    ))
}

/// Every step that waits for a person's commit. A wave is recorded as a whole,
/// so while one step waits, whatever is still `Running` waits as well.
fn waiting_steps(sup: &CampaignDagSupervisor) -> Vec<usize> {
    if sup.run.awaiting_commit.is_none() {
        return Vec::new();
    }
    let running = |n: &super::dag::CampaignNode| n.status == NodeStatus::Running;
    (0..sup.dag.nodes.len())
        .filter(|i| running(&sup.dag.nodes[*i]))
        .collect()
}

/// The commit of an author step that was cut off after its work was committed:
/// its worktree is on its branch, clean, and ahead of what the step started
/// from. `None` means that the step has to run again. A step that failed for a
/// reason of its own was not cut off.
fn settled_before_the_cut(
    root: &Path,
    sup: &CampaignDagSupervisor,
    index: usize,
) -> Option<String> {
    let node = &sup.dag.nodes[index];
    let cut_off = match node.status {
        NodeStatus::Running => true,
        NodeStatus::Failed => node.error.as_deref() == Some(QUIT_WHILE_RUNNING),
        _ => false,
    };
    if node.role != NodeRole::Author || !cut_off {
        return None;
    }
    let (branch, lane) = (node.branch.as_deref()?, node.worktree_path.as_deref()?);
    // Before anything is read from it; see lane_hooks.
    if !Path::new(lane).is_dir() || program_refusal(Path::new(lane)).is_some() {
        return None;
    }
    // Where such hooks run, a person commits or reads what the agent committed.
    if sup.run.awaiting_commit.is_none() && !unattended_hooks(Path::new(lane)).is_empty() {
        return None;
    }
    let input = recorded_node_input(sup, index).ok()?;
    let head = settled_lane(lane, branch, None).ok()?;
    (head != input && follows_input(root, &input, &head).is_ok()).then_some(head)
}

/// The one commit that lands: what the only terminal verifier passed, or a merge
/// of what each of them passed, made once. A conflict between independent
/// branches is an error here, before anything has moved.
fn commit_to_land(root: &Path, sup: &CampaignDagSupervisor) -> Result<String, String> {
    let mut passed = Vec::new();
    for verifier in sup.dag.terminal_verifiers() {
        let commit = sup
            .run
            .commits
            .get(&verifier.id)
            .ok_or_else(|| format!("Step '{}' has no recorded commit.", verifier.id))?;
        passed.push((verifier.id.clone(), commit.clone()));
    }
    match passed.as_slice() {
        [] => Err("The campaign has no terminal verifier step.".to_string()),
        [(_, only)] => Ok(only.clone()),
        _ => match &sup.run.joined_commit {
            Some(joined) => {
                for (_, commit) in &passed {
                    follows_input(root, commit, joined)?;
                }
                Ok(joined.clone())
            }
            None => merge_parent_commits_quarantined(root, &sup.dag.id, "landing", &passed),
        },
    }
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
    let input = recorded_node_input(sup, index)?;
    let head = settled_lane(lane, branch, None)
        .map_err(|why| format!("Not yet: {why}. Commit them in {lane} first."))?;
    if head == input {
        return Err(format!("Not yet: nothing has been committed in {lane}."));
    }
    follows_input(root, &input, &head)?;
    Ok(head)
}

/// Builds a clean fan-in merge commit from 2+ parent commits:
/// 1. Validates and folds all parent commits inside an [`ObjectQuarantine`] via
///    `git merge-tree --write-tree` (zero main-ODB writes on conflict).
/// 2. Materializes the verified clean tree and a single multi-parent commit into
///    the repository ODB so the downstream worktree can check it out and
///    `LandQueue` can fast-forward to it.
fn merge_parent_commits_quarantined(
    root: &Path,
    campaign_id: &str,
    node_id: &str,
    parents: &[(String, String)],
) -> Result<String, String> {
    if parents.len() < 2 {
        return Err("fan-in merge requires at least two parent commits".to_string());
    }
    for (dep_id, oid) in parents {
        if !is_full_oid(oid) {
            return Err(format!(
                "parent step '{dep_id}' recorded invalid commit id {oid:?}"
            ));
        }
    }

    let deadline = Instant::now() + Duration::from_secs(60);
    let quarantine = ObjectQuarantine::new(root)
        .map_err(|e| format!("fan-in object quarantine setup failed: {e}"))?;

    // Phase 1: prove every pairwise fold is conflict-free inside ObjectQuarantine.
    let mut acc = parents[0].1.clone();
    for (i, (dep_id, next_oid)) in parents.iter().enumerate().skip(1) {
        match quarantine.merge_tree(root, &acc, next_oid, deadline) {
            Ok(MergeOutcome::Clean { tree }) => {
                if i + 1 < parents.len() {
                    let msg = format!("Campaign {campaign_id}: quarantine fold for {node_id}");
                    let commit_run = quarantine
                        .run(
                            root,
                            &["commit-tree", &tree, "-p", &acc, "-p", next_oid, "-m", &msg],
                            deadline,
                        )
                        .map_err(|e| format!("quarantined intermediate commit failed: {e}"))?;
                    if !commit_run.success {
                        return Err(format!(
                            "quarantined intermediate commit failed: {}",
                            String::from_utf8_lossy(&commit_run.stderr).trim()
                        ));
                    }
                    let next_acc = String::from_utf8_lossy(&commit_run.stdout)
                        .trim()
                        .to_string();
                    if !is_full_oid(&next_acc) {
                        return Err(format!(
                            "quarantined commit-tree returned invalid oid {next_acc:?}"
                        ));
                    }
                    acc = next_acc;
                }
            }
            Ok(MergeOutcome::Conflicted {
                paths, paths_total, ..
            }) => {
                let sample: Vec<&str> = paths.iter().take(5).map(String::as_str).collect();
                return Err(format!(
                    "Fan-in merge conflict for step '{node_id}' while merging parent '{dep_id}' ({paths_total} conflicted path(s): {}).",
                    sample.join(", ")
                ));
            }
            Err(e) => {
                return Err(format!(
                    "Fan-in merge failed in ObjectQuarantine for step '{node_id}' with parent '{dep_id}': {e}"
                ));
            }
        }
    }
    drop(quarantine);

    // Phase 2: materialize the clean merged tree and single multi-parent merge commit in the repo ODB.
    let mut main_acc = parents[0].1.clone();
    let mut final_tree = String::new();
    for (i, (dep_id, next_oid)) in parents.iter().enumerate().skip(1) {
        let run = git_captured(
            root,
            &[
                "merge-tree",
                "--write-tree",
                "--name-only",
                "--no-messages",
                "-z",
                &main_acc,
                next_oid,
            ],
        )
        .map_err(CommandError::into_message)?;
        let stderr_text = String::from_utf8_lossy(&run.stderr);
        let outcome = parse_merge_tree_output(&run.stdout, run.status_code, &stderr_text)
            .map_err(|e| format!("merge-tree materialization failed for '{dep_id}': {e}"))?;
        let tree = match outcome {
            MergeOutcome::Clean { tree } => tree,
            MergeOutcome::Conflicted { paths, .. } => {
                return Err(format!(
                    "Fan-in merge conflict during materialization for '{node_id}': {}",
                    paths.join(", ")
                ));
            }
        };
        if i + 1 < parents.len() {
            let msg = format!("Campaign {campaign_id}: intermediate merge for {node_id}");
            let commit = git_text(
                root,
                &[
                    "commit-tree",
                    &tree,
                    "-p",
                    &main_acc,
                    "-p",
                    next_oid,
                    "-m",
                    &msg,
                ],
            )
            .map_err(CommandError::into_message)?;
            main_acc = commit.trim().to_string();
        } else {
            final_tree = tree;
        }
    }

    let parent_names: Vec<&str> = parents.iter().map(|(id, _)| id.as_str()).collect();
    let merge_msg = format!(
        "Campaign {campaign_id}: merge {} for {node_id}",
        parent_names.join(", ")
    );
    let mut args: Vec<&str> = Vec::with_capacity(4 + parents.len() * 2);
    args.push("commit-tree");
    args.push(&final_tree);
    for (_, oid) in parents {
        args.push("-p");
        args.push(oid.as_str());
    }
    args.push("-m");
    args.push(&merge_msg);

    let merged_oid = git_text(root, &args)
        .map_err(CommandError::into_message)?
        .trim()
        .to_string();
    if !is_full_oid(&merged_oid) {
        return Err(format!(
            "commit-tree produced invalid merge commit id {merged_oid:?}"
        ));
    }
    Ok(merged_oid)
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

    /// How many campaigns this process is running or landing now.
    pub fn live_count(&self) -> usize {
        lock(&self.live).len()
    }

    /// [`Self::shut_down`], then waits up to `limit` for every campaign to have
    /// stopped its agents and saved where it was.
    pub fn shut_down_and_wait(&self, limit: Duration) {
        self.shut_down();
        let deadline = Instant::now() + limit;
        while self.live_count() > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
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
        let file_lock = CampaignFileLock::run(Path::new(repo), campaign_id)?;
        live.insert(key.clone(), Arc::clone(&cancel));
        Ok(Claim {
            runner: Arc::clone(self),
            key,
            cancel,
            _file_lock: file_lock,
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
            let _file_lock = CampaignFileLock::state(Path::new(repo))?;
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

    /// Starts a campaign that has never been started, if it is still what the
    /// person saw. Its steps run on a thread of their own.
    pub(crate) fn start_campaign(
        self: &Arc<Self>,
        repo_path: &str,
        campaign_id: &str,
        agreed: &AgreedCampaign,
        launch: CampaignLaunch,
    ) -> Result<CampaignDagSupervisor, CommandError> {
        self.start_or_resume_campaign(repo_path, campaign_id, agreed, launch, false)
    }

    /// Resumes an interrupted or failed campaign from its last passed checkpoint:
    /// verifies passed commits, releases stale leases, cleans up interrupted
    /// lanes, resets interrupted/failed/blocked nodes to `Pending`, and resumes
    /// wave scheduling without rerunning `Passed` nodes.
    pub(crate) fn resume_campaign(
        self: &Arc<Self>,
        repo_path: &str,
        campaign_id: &str,
        agreed: &AgreedCampaign,
        launch: CampaignLaunch,
    ) -> Result<CampaignDagSupervisor, CommandError> {
        self.start_or_resume_campaign(repo_path, campaign_id, agreed, launch, true)
    }

    fn start_or_resume_campaign(
        self: &Arc<Self>,
        repo_path: &str,
        campaign_id: &str,
        agreed: &AgreedCampaign,
        launch: CampaignLaunch,
        allow_checkpoint_resume: bool,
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
        let (sup, stale_lanes) = self.update(&repo, campaign_id, |sup| {
            if sup.run.imported {
                return Err(not_on_an_imported_record("started"));
            }
            // A campaign waiting for the person's commit goes on where it was.
            let waiting = sup.run.awaiting_commit.clone();
            let resumes_waiting = waiting.as_ref().is_some_and(|id| {
                sup.dag.nodes.iter().all(|n| match n.status {
                    NodeStatus::Passed | NodeStatus::Pending => true,
                    NodeStatus::Running => n.role == NodeRole::Author,
                    _ => false,
                }) && sup
                    .dag
                    .nodes
                    .iter()
                    .any(|n| n.id == *id && n.status == NodeStatus::Running)
            });
            let fresh = sup.run.started_at_ms.is_none()
                && sup.dag.nodes.iter().all(|n| n.status == NodeStatus::Pending);
            let resumable_checkpoint = allow_checkpoint_resume
                && !sup.landed
                && sup.run.started_at_ms.is_some()
                && !sup
                    .dag
                    .nodes
                    .iter()
                    .any(|n| n.status == NodeStatus::Cancelled)
                && !sup.dag.nodes.iter().all(|n| n.status == NodeStatus::Passed);

            if sup.landed || !(fresh || resumes_waiting || resumable_checkpoint) {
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
            if resumes_waiting {
                for index in waiting_steps(sup) {
                    committed_by_person(&root, sup, index).map_err(CommandError::plain)?;
                }
            }
            let mut stale_lanes = Vec::new();
            let mut recovered = Vec::new();
            if resumable_checkpoint && !resumes_waiting {
                // Verify every previously passed step's commit still exists in Git.
                for node in sup
                    .dag
                    .nodes
                    .iter()
                    .filter(|n| n.status == NodeStatus::Passed)
                {
                    let Some(oid) = sup.run.commits.get(&node.id) else {
                        return Err(CommandError::plain(format!(
                            "Cannot resume campaign '{campaign_id}': passed step '{}' has no recorded commit.",
                            node.id
                        )));
                    };
                    if !is_full_oid(oid) {
                        return Err(CommandError::plain(format!(
                            "Cannot resume campaign '{campaign_id}': passed step '{}' has invalid commit {oid:?}.",
                            node.id
                        )));
                    }
                    oid_of(&root, &format!("{oid}^{{commit}}")).map_err(|why| {
                        CommandError::plain(format!(
                            "Cannot resume campaign '{campaign_id}': passed step '{}' commit {} is missing: {why}",
                            node.id,
                            short(oid)
                        ))
                    })?;
                }
                for index in 0..sup.dag.nodes.len() {
                    let Some(head) = settled_before_the_cut(&root, sup, index) else {
                        continue;
                    };
                    let id = sup.dag.nodes[index].id.clone();
                    sup.adopt_recovered_author(&id, &head, ids::now_millis())
                        .map_err(|e| CommandError::plain(e.to_string()))?;
                    recovered.push(format!(
                        "Step '{id}' had committed its work when it was cut off. It was not run again: {} goes on to the verifier.",
                        short(&head)
                    ));
                }
                let (_reset_ids, lanes) = sup
                    .prepare_resume(ids::now_millis())
                    .map_err(|e| CommandError::plain(e.to_string()))?;
                stale_lanes = lanes;
            }
            sup.run.started_at_ms.get_or_insert_with(ids::now_millis);
            sup.run.notes = recovered;
            Ok(stale_lanes)
        })?;

        if !stale_lanes.is_empty() {
            let mut wait = CLEANUP_WAIT;
            let lane_group = format!("campaign-{campaign_id}");
            let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(route, &root, argv);
            let mut notes = Vec::new();
            for (node_id, branch, worktree_path) in stale_lanes {
                let (Some(branch), Some(lane)) = (branch, worktree_path) else {
                    continue;
                };
                let retired = retire_lane(
                    &repo,
                    &LaneToSave {
                        race_id: &lane_group,
                        candidate_id: &node_id,
                        branch: &branch,
                        worktree_path: &lane,
                        base_oid: &sup.dag.base_oid,
                        unsaved: &[],
                    },
                    &mut wait,
                    &mut gate,
                );
                if !retired.saved.refs.is_empty() {
                    notes.push(format!(
                        "What step '{node_id}' had left before it ran again is saved under {}.",
                        retired.saved.refs.join(", ")
                    ));
                }
                if let Some(oid) = retired.unsaved {
                    notes.push(format!(
                        "Commit {oid} lost its branch and couldn't be saved."
                    ));
                }
                notes.extend(retired.errors);
            }
            if !notes.is_empty() {
                self.update(&repo, campaign_id, |sup| {
                    sup.run.notes.extend(notes);
                    Ok(())
                })?;
            }
        }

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

    /// Runs ready DAG waves concurrently up to `max_concurrency` and available
    /// launcher slots until all nodes pass, a step pauses for a person's commit,
    /// or no more ready nodes can run.
    fn drive(
        &self,
        claim: &Claim,
        repo: &str,
        campaign_id: &str,
        launcher: &dyn CampaignNodeLauncher,
        consent: &CampaignNodeConsent,
        route: HostRoute,
    ) {
        loop {
            if claim.cancel.load(Ordering::Acquire) || self.closing.load(Ordering::Acquire) {
                return;
            }
            let Ok(now) = self.load(repo, campaign_id) else {
                return;
            };

            // 1. If a step was waiting for the person's commit, settle it first.
            if let Some(waiting_id) = now.run.awaiting_commit.clone() {
                let Some(index) = now.dag.nodes.iter().position(|n| n.id == waiting_id) else {
                    return;
                };
                let outcome = committed_by_person(Path::new(repo), &now, index).map(Some);
                let completed = self.update(repo, campaign_id, |sup| {
                    let running = sup
                        .dag
                        .nodes
                        .iter()
                        .any(|n| n.id == waiting_id && n.status == NodeStatus::Running);
                    if !running {
                        return Ok(false);
                    }
                    let (passed, why) = match outcome {
                        Ok(Some(commit)) => {
                            sup.run.commits.insert(waiting_id.clone(), commit);
                            (true, None)
                        }
                        Ok(None) => return Ok(false),
                        Err(why) => (false, Some(why)),
                    };
                    sup.complete_node(&waiting_id, passed, None, why, ids::now_millis())
                        .map_err(|e| CommandError::plain(e.to_string()))?;
                    // Another step of the same wave may wait too: it is next.
                    sup.run.awaiting_commit = waiting_steps(sup)
                        .first()
                        .map(|i| sup.dag.nodes[*i].id.clone());
                    Ok(passed)
                });
                match completed {
                    Ok((sup, true)) => {
                        if sup.dag.nodes.iter().all(|n| n.status == NodeStatus::Passed) {
                            self.name_what_landing_touches(repo, &sup);
                            return;
                        }
                        continue;
                    }
                    Ok((_, false)) => return,
                    Err(why) => {
                        let why = why.into_message();
                        log::warn!(target: "campaigns", "campaign {campaign_id} stopped at {waiting_id}: {why}");
                        return;
                    }
                }
            }

            // 2. Poll ready_nodes() (which invokes Study 010 select_campaign_ready_nodes)
            //    and start a wave bounded by max_concurrency and available launcher slots.
            let slot_cap = launcher.available_slots();
            if slot_cap == 0 {
                log::warn!(target: "campaigns", "campaign {campaign_id} stopped: no available agent slots");
                return;
            }
            let wave_result = self.update(repo, campaign_id, |sup| {
                let ready = sup.ready_nodes();
                let mut wave: Vec<(String, usize)> = Vec::new();
                for node_id in ready.into_iter().take(slot_cap) {
                    let Some(idx) = sup.dag.nodes.iter().position(|n| n.id == node_id) else {
                        continue;
                    };
                    match sup.start_node(&node_id, ids::now_millis()) {
                        Ok(_) => wave.push((node_id, idx)),
                        Err(_) if !wave.is_empty() => {
                            // Formal lease conflict or concurrency cap hit after starting
                            // at least one node: defer remaining nodes to the next wave.
                            break;
                        }
                        Err(e) => return Err(CommandError::plain(e.to_string())),
                    }
                }
                Ok(wave)
            });

            let (sup_after_start, wave) = match wave_result {
                Ok(v) => v,
                Err(why) => {
                    log::warn!(target: "campaigns", "campaign {campaign_id} failed to schedule wave: {}", why.into_message());
                    return;
                }
            };

            if wave.is_empty() {
                if sup_after_start
                    .dag
                    .nodes
                    .iter()
                    .all(|n| n.status == NodeStatus::Passed)
                {
                    self.name_what_landing_touches(repo, &sup_after_start);
                }
                return;
            }

            // 3. Execute all nodes in this wave concurrently.
            let outcomes: Vec<(String, usize, Result<Option<String>, String>)> = if wave.len() == 1
            {
                let (node_id, index) = &wave[0];
                let res = self.run_node(claim, repo, campaign_id, *index, launcher, consent, route);
                vec![(node_id.clone(), *index, res)]
            } else {
                std::thread::scope(|scope| {
                    let handles: Vec<_> = wave
                        .iter()
                        .map(|(node_id, index)| {
                            let node_id = node_id.clone();
                            let index = *index;
                            scope.spawn(move || {
                                let res = self.run_node(
                                    claim,
                                    repo,
                                    campaign_id,
                                    index,
                                    launcher,
                                    consent,
                                    route,
                                );
                                (node_id, index, res)
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .zip(&wave)
                        .map(|(handle, (node_id, index))| {
                            handle.join().unwrap_or_else(|_| {
                                (
                                    node_id.clone(),
                                    *index,
                                    Err("campaign worker thread panicked".to_string()),
                                )
                            })
                        })
                        .collect()
                })
            };

            // 4. Persist all wave outcomes atomically.
            let applied = self.update(repo, campaign_id, |sup| {
                let mut paused_for_commit = false;
                for (node_id, index, outcome) in outcomes {
                    let running = sup
                        .dag
                        .nodes
                        .iter()
                        .any(|n| n.id == node_id && n.status == NodeStatus::Running);
                    if !running {
                        continue;
                    }
                    let (passed, why) = match outcome {
                        Ok(Some(commit)) => {
                            sup.run.commits.insert(node_id.clone(), commit);
                            (true, None)
                        }
                        Ok(None) => {
                            // The first one is named; the others wait with it.
                            sup.run.awaiting_commit.get_or_insert(node_id.clone());
                            let lane = sup.dag.nodes[index]
                                .worktree_path
                                .clone()
                                .unwrap_or_default();
                            sup.run.notes.push(format!(
                                "Waiting for you: this repository runs its own Git hooks ({}). Look at the changes in {lane}, commit them yourself there, then press Continue.",
                                unattended_hooks(Path::new(&lane)).join(", ")
                            ));
                            paused_for_commit = true;
                            continue;
                        }
                        Err(why) => (false, Some(why)),
                    };
                    let now_ms = ids::now_millis();
                    crate::engine::research_runtime::on_campaign_node_outcome(
                        sup, &node_id, passed, now_ms,
                    );
                    sup.complete_node(&node_id, passed, None, why, now_ms)
                        .map_err(|e| CommandError::plain(e.to_string()))?;
                }
                Ok(paused_for_commit)
            });

            match applied {
                Ok((sup, paused_for_commit)) => {
                    if paused_for_commit {
                        return;
                    }
                    if sup.dag.nodes.iter().all(|n| n.status == NodeStatus::Passed) {
                        self.name_what_landing_touches(repo, &sup);
                        return;
                    }
                }
                Err(why) => {
                    let why = why.into_message();
                    log::warn!(target: "campaigns", "campaign {campaign_id} wave update failed: {why}");
                    return;
                }
            }
        }
    }

    /// Says before Land what the verified change does to the checks and hooks.
    fn name_what_landing_touches(&self, repo: &str, sup: &CampaignDagSupervisor) {
        let root = Path::new(repo);
        let commit = match commit_to_land(root, sup) {
            Ok(commit) => commit,
            Err(why) => {
                let note = format!("Land will refuse: {why}");
                if let Err(why) = self.update(repo, &sup.dag.id, |sup| {
                    sup.run.notes.push(note);
                    Ok(())
                }) {
                    log::warn!(target: "campaigns", "{}", why.into_message());
                }
                return;
            }
        };
        let commit = commit.as_str();
        let joined = (sup.dag.terminal_verifiers().len() > 1).then(|| commit.to_string());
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
        if notes.is_empty() && joined.is_none() {
            return;
        }
        if let Err(why) = self.update(repo, &sup.dag.id, |sup| {
            sup.run.joined_commit = joined;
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
        let root = Path::new(repo);
        let (input, merged_input) = if node.depends_on.is_empty() {
            (sup.dag.base_oid.clone(), None)
        } else if node.depends_on.len() == 1 {
            let dep_id = &node.depends_on[0];
            let commit = sup
                .run
                .commits
                .get(dep_id)
                .cloned()
                .ok_or_else(|| format!("parent step '{dep_id}' left no commit"))?;
            (commit, None)
        } else {
            let mut parents = Vec::with_capacity(node.depends_on.len());
            for dep_id in &node.depends_on {
                let commit = sup
                    .run
                    .commits
                    .get(dep_id)
                    .cloned()
                    .ok_or_else(|| format!("parent step '{dep_id}' left no commit"))?;
                parents.push((dep_id.clone(), commit));
            }
            let merged = merge_parent_commits_quarantined(root, campaign_id, &node.id, &parents)?;
            (merged.clone(), Some(merged))
        };
        let branch = format!("campaign/{campaign_id}/{}", node.id);
        validate_ref_name(&branch).map_err(plain)?;
        let parent = root.join(".gitpulse").join("campaigns").join(campaign_id);
        std::fs::create_dir_all(&parent)
            .map_err(|e| format!("its worktree folder couldn't be made: {e}"))?;
        let path = parent.join(&node.id).to_string_lossy().into_owned();
        let add = add_worktree_argv(&path, Some(&branch), Some(&input), false);
        harness_policy_gate(route, root, &add.args()).map_err(plain)?;
        let lane =
            add_worktree_extended(repo, &path, Some(&branch), Some(&input), false, false, None)
                .map_err(plain)?
                .path;
        // On disk before the agent starts, so that it can be found whatever happens.
        self.update(repo, campaign_id, |sup| {
            let node_mut = &mut sup.dag.nodes[index];
            node_mut.branch = Some(branch.clone());
            node_mut.worktree_path = Some(lane.clone());
            if let Some(merged) = &merged_input {
                sup.run
                    .merged_inputs
                    .insert(node.id.clone(), merged.clone());
            }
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
            return Err(QUIT_WHILE_RUNNING.to_string());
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
    /// What lands needs every step, so cancelling one cancels the campaign;
    /// `node_id` names the step the person pressed, which must not be finished.
    /// Refused while another process runs or lands the campaign: its agents
    /// could not be stopped from here.
    pub fn cancel_node(
        &self,
        repo_path: &str,
        campaign_id: &str,
        node_id: Option<&str>,
        reason: Option<String>,
    ) -> Result<CampaignDagSupervisor, CommandError> {
        let (_, repo) = open(repo_path)?;
        let _held = if self.is_live(&repo, campaign_id) {
            None
        } else {
            Some(CampaignFileLock::run(Path::new(&repo), campaign_id)?)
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

    /// Lands a verified campaign on the branch it was created on, by
    /// fast-forwarding it to one commit, after the repository's CI steps passed
    /// on that commit: the one the verifier passed, or a merge of what each
    /// independent branch's verifier passed. Every branch lands or none does.
    /// Then retires the lanes.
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
        // In the order of the campaign; `check_runnable` has seen at least one.
        let verified: Vec<String> = sup
            .dag
            .terminal_verifiers()
            .iter()
            .map(|n| n.branch.clone().unwrap_or_default())
            .collect();

        if sup.run.started_at_ms.is_none() {
            return Err(refused(
                "This campaign has no host-recorded start timestamp.".to_string(),
            ));
        }

        // Each lane still holds what was checked, nothing newer, and the
        // host-recorded commit provenance DAG from base -> authors -> verifiers is intact.
        let topo = sup
            .dag
            .validate()
            .map_err(|e| refused(format!("Invalid campaign DAG: {e}")))?;
        for node_id in &topo {
            let node = sup
                .dag
                .nodes
                .iter()
                .find(|n| n.id == *node_id)
                .ok_or_else(|| refused(format!("Step '{node_id}' is missing from DAG.")))?;
            if node.started_at_ms.is_none() || node.finished_at_ms.is_none() {
                return Err(refused(format!(
                    "Step '{}' is missing host-recorded execution timestamps.",
                    node.id
                )));
            }
            let checked = commit_of(&node.id)?;
            let parent_commits: Vec<String> = if node.depends_on.is_empty() {
                vec![sup.dag.base_oid.clone()]
            } else {
                let mut ps = Vec::with_capacity(node.depends_on.len());
                for dep in &node.depends_on {
                    ps.push(commit_of(dep)?);
                }
                ps
            };
            match node.role {
                NodeRole::Author => {
                    let expected_input = if parent_commits.len() == 1 {
                        parent_commits[0].clone()
                    } else {
                        sup.run
                            .merged_inputs
                            .get(&node.id)
                            .cloned()
                            .ok_or_else(|| {
                                refused(format!(
                                    "Multi-parent author step '{}' is missing its merged input record.",
                                    node.id
                                ))
                            })?
                    };
                    if checked == expected_input {
                        return Err(refused(format!(
                            "Author step '{}' recorded no commit beyond {}.",
                            node.id,
                            short(&expected_input)
                        )));
                    }
                    for parent_oid in &parent_commits {
                        follows_input(&root, parent_oid, &checked).map_err(|why| {
                            refused(format!(
                                "Author step '{}' provenance invalid: {why}",
                                node.id
                            ))
                        })?;
                    }
                }
                NodeRole::Verifier => {
                    if parent_commits.len() == 1 {
                        if checked != parent_commits[0] {
                            return Err(refused(format!(
                                "Verifier step '{}' recorded commit {}, which does not match upstream {}.",
                                node.id,
                                short(&checked),
                                short(&parent_commits[0])
                            )));
                        }
                    } else {
                        let expected_merged = sup
                            .run
                            .merged_inputs
                            .get(&node.id)
                            .ok_or_else(|| {
                                refused(format!(
                                    "Multi-parent verifier step '{}' is missing its merged input record.",
                                    node.id
                                ))
                            })?;
                        if checked != *expected_merged {
                            return Err(refused(format!(
                                "Verifier step '{}' recorded commit {}, which does not match merged upstream {}.",
                                node.id,
                                short(&checked),
                                short(expected_merged)
                            )));
                        }
                        for parent_oid in &parent_commits {
                            follows_input(&root, parent_oid, &checked).map_err(|why| {
                                refused(format!(
                                    "Verifier step '{}' provenance invalid: {why}",
                                    node.id
                                ))
                            })?;
                        }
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

        let author = sup
            .dag
            .nodes
            .iter()
            .rev()
            .find(|n| n.role == NodeRole::Author)
            .ok_or_else(|| refused("The campaign has no author step.".to_string()))?;
        let Some(first) = verified.first() else {
            return Err(refused(
                "The campaign has no terminal verifier step.".to_string(),
            ));
        };
        // With several, a label: no branch of that name can exist beside
        // `campaign/<id>/<step>`.
        let branch = if verified.len() == 1 {
            first.clone()
        } else {
            format!("campaign/{campaign_id}")
        };
        let commit = commit_to_land(&root, &sup).map_err(refused)?;
        if verified.len() > 1 && sup.run.joined_commit.is_none() {
            // Kept, so that a second try lands the same commit.
            self.update(&repo, campaign_id, |sup| {
                sup.run.joined_commit = Some(commit.clone());
                Ok(())
            })?;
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
                "This campaign changes what the check before landing runs: {}. A campaign does not choose its own checks. Read the change with git diff {} {}, and if you want it, merge {} yourself.",
                redefined.join(", "),
                short(&base),
                short(&commit),
                verified.join(", ")
            )));
        }

        let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(route, &root, argv);
        let mut merge = vec!["merge", "--no-edit"];
        merge.extend(verified.iter().map(String::as_str));
        gate(&GateArgv::plain_args(&merge))?;
        let session = session_for(campaign_id, &author.id, &author.launcher, &branch);
        let mut request = LandRequest::new(&root, &branch, &target, &commit);
        request.only_from = Some(base);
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

/// Most of an agent's error output that a failed step's reason quotes.
const AGENT_STDERR_BYTES: u64 = 4 * 1024;
/// How long output is read for once the agent and its children are gone.
const LAST_OUTPUT_WAIT: Duration = Duration::from_secs(2);

/// What a headless agent is started with. The prompt comes before the lists of
/// tools, which take every argument after them.
fn headless_args(
    launcher: &str,
    role: NodeRole,
    may_edit: bool,
    prompt: &str,
) -> Result<Vec<String>, String> {
    let mut args: Vec<&str> = Vec::new();
    match launcher {
        "claude" => {
            args.extend(["-p", prompt, "--output-format", "stream-json", "--verbose"]);
            args.extend(["--permission-mode", "dontAsk"]);
            if role == NodeRole::Author && may_edit {
                args.extend(WORKTREE_EDIT_ARGS);
            }
        }
        "codex" => {
            let sandbox = match role {
                NodeRole::Author => "workspace-write",
                NodeRole::Verifier => "read-only",
            };
            args.extend(["exec", "--json", "-s", sandbox, "--", prompt]);
        }
        other => return Err(format!("'{other}' cannot run campaign steps")),
    }
    Ok(args.into_iter().map(str::to_string).collect())
}

/// The command that runs a headless agent in `lane`. An agent gets nothing of
/// this process's credential broker access.
fn agent_command(launcher: &str, args: &[String], lane: &Path) -> std::process::Command {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let path = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let mut cmd = crate::engine::process::build_capture_command(
        launcher,
        &args,
        Some(lane),
        &[],
        path.as_deref(),
        home.as_deref(),
    );
    crate::cred_broker::strip_broker_env(&mut cmd);
    cmd
}

/// Headless [`CampaignNodeLauncher`] adapter used by `waylode daemon` and the
/// direct CLI to run campaign steps via local `claude` or `codex` CLIs without
/// the desktop GUI.
#[derive(Debug, Default)]
pub struct HeadlessCampaignLauncher;

impl HeadlessCampaignLauncher {
    pub fn new() -> Self {
        Self
    }
}

impl CampaignNodeLauncher for HeadlessCampaignLauncher {
    fn run(
        &self,
        req: CampaignNodeLaunchRequest,
        limit: Duration,
        cancel: &AtomicBool,
    ) -> CampaignAgentRun {
        use std::io::{BufRead, BufReader, Read};

        let never_ran = |why: String| CampaignAgentRun {
            reply: Err(why),
            still_running: None,
        };
        let lane = Path::new(&req.worktree_path);
        let may_edit = req.role == NodeRole::Author && edit_refusal(lane).is_none();
        let args = match headless_args(&req.launcher, req.role, may_edit, &req.prompt) {
            Ok(args) => args,
            Err(why) => return never_ran(why),
        };
        let mut cmd = agent_command(&req.launcher, &args, lane);
        // In a process group of its own, so that what it starts ends with it.
        let (mut child, group) = match crate::procguard::spawn(
            &mut cmd,
            "campaign agent",
            crate::procguard::Ownership::Owned,
        ) {
            Ok(started) => started,
            Err(e) => return never_ran(format!("failed to spawn {}: {e}", req.launcher)),
        };

        // Both pipes are read to their end: an agent blocked on a full one
        // would sit there until the time limit. Nobody joins the readers, which
        // a process that left the group with a pipe open could hold up.
        let (said, reply_text) = mpsc::channel();
        if let Some(out) = child.stdout.take() {
            std::thread::spawn(move || {
                let mut collector = ReplyCollector::default();
                for line in BufReader::new(out).split(b'\n').map_while(Result::ok) {
                    collector.feed(&String::from_utf8_lossy(&line));
                }
                let _ = said.send(collector.reply());
            });
        }
        let (complained, complaint) = mpsc::channel();
        if let Some(mut err) = child.stderr.take() {
            std::thread::spawn(move || {
                let mut head = Vec::new();
                let _ = err.by_ref().take(AGENT_STDERR_BYTES).read_to_end(&mut head);
                let _ = complained.send(String::from_utf8_lossy(&head).trim().to_string());
                let _ = std::io::copy(&mut err, &mut std::io::sink());
            });
        }

        let began = Instant::now();
        let stopped = loop {
            if group.exited(&mut child) {
                break None;
            }
            if cancel.load(Ordering::Acquire) {
                break Some("cancelled".to_string());
            }
            if began.elapsed() >= limit {
                break Some(format!(
                    "ran past the time limit of {} seconds and was stopped",
                    limit.as_secs()
                ));
            }
            std::thread::sleep(CANCEL_POLL);
        };
        // Also after a turn that ended by itself: what it left running in the
        // background would go on changing the worktree.
        let status = match group.stop_and_reap(&mut child, Duration::ZERO) {
            Ok(status) => status,
            Err(e) => {
                let why = format!("{} could not be stopped: {e}", req.launcher);
                return CampaignAgentRun {
                    reply: Err(stopped.unwrap_or_else(|| why.clone())),
                    still_running: Some(why),
                };
            }
        };
        let reply = match stopped {
            Some(why) => Err(why),
            None if status.success() => Ok(reply_text
                .recv_timeout(LAST_OUTPUT_WAIT)
                .unwrap_or_default()),
            None => {
                let why = complaint.recv_timeout(LAST_OUTPUT_WAIT).unwrap_or_default();
                Err(format!("{} exited with {status}. {why}", req.launcher)
                    .trim_end()
                    .to_string())
            }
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

    fn available_slots(&self) -> usize {
        self.mavi.available_slots()
    }
}

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;
