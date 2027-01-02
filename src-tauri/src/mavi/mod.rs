// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Mavi: a chat-first surface for coding agents.
//!
//! Every other agent Waylode hosts is a terminal. Mavi runs Claude Code in
//! its structured mode (`--input-format stream-json --output-format
//! stream-json --permission-prompt-tool stdio`) and hands the page typed
//! lines, so the page can render a timeline, inline permission requests and
//! the files each turn changed, instead of a screen of text.
//!
//! The agent runs on this computer, in a repository Waylode trusts, or on
//! another machine through the system `ssh` ([`ssh`]). The process lives in
//! this app: quitting Waylode ends it, and reopening a thread resumes the
//! conversation by its id (`--resume`), which the agent keeps in its own
//! transcript.
//!
//! **Authority.** The permission mode is expanded only by the shared policy
//! table (`workbench::terminal_command::apply_permission_mode`), so `bypass`
//! needs the same acknowledgement as anywhere else and the default is `ask`.
//! A permission answer carries only a request id and allow or deny; the input
//! the agent proposed is echoed back by this host from the request it
//! received ([`wire::Pending`]). There is no "allow for the session": the
//! suggestion Claude Code sends with a request can raise the whole session's
//! mode, and that choice belongs to the thread's mode, made in the open.
//!
//! **One live local thread per worktree.** Two agents in one checkout would
//! make every "what this turn changed" answer a mix of both. A second thread
//! for the same worktree is refused until the first ends; use a worktree.

pub(crate) mod alerts;
pub(crate) mod allowlist;
mod approval_gate;
// Fake agents are shell scripts, so unix only.
#[cfg(all(test, unix))]
mod backend_tests;
pub mod codex;
pub mod commands;
pub(crate) mod delegate;
pub mod history;
pub mod manvi;
pub mod mcp;
pub mod message_search;
pub mod session;
mod spend_gate;
pub mod ssh;
pub mod ssh_launch;
#[cfg(all(test, unix))]
mod ssh_launch_tests;
#[cfg(all(test, unix))]
mod ssh_unify_tests;
pub mod summary;
pub mod transcript_index;
mod usage_limit;
pub(crate) mod wire;
pub(crate) mod worktree;

pub use wire::{MaviAttachmentInfo, MaviAttachmentInput};

use crate::commands::off_thread;
use crate::engine::agent_bus::run_siblings::RunSiblings;
use crate::engine::lane_hooks::{edit_refusal, WORKTREE_EDIT_ARGS};
use crate::ipc_error::{CommandError, IpcError};
use crate::launch_guard::{self, CollisionPolicy, LaunchGuardRequest};
use crate::workbench::claude_hook::{self, HookInjection};
use crate::workbench::terminal_command::merge_claude_settings;
use serde::{Deserialize, Serialize};
pub use session::MaviBackend;
use session::{MaviSummary, MaviTarget, Session, ThreadTies};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::State;

/// The most threads alive at once.
pub(crate) const MAX_LIVE: usize = 12;
/// The most sessions (live or ended) the host remembers.
const MAX_KEPT: usize = 48;

/// The arguments that put Claude Code in Mavi's structured mode.
///
/// `--allow-dangerously-skip-permissions` only enables switching into
/// `bypassPermissions` at runtime via `control_request` `set_permission_mode`;
/// the session still starts in whatever `--permission-mode` `apply_permission_mode`
/// prepends (default `manual`), and Mavi never forwards `updatedPermissions`.
/// The flag that lets a running Claude Code be switched into bypass.
const ALLOW_BYPASS_SWITCH: &str = "--allow-dangerously-skip-permissions";

const CLAUDE_STRUCTURED: [&str; 10] = [
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--include-partial-messages",
    "--allow-dangerously-skip-permissions",
    "--permission-prompt-tool",
    "stdio",
];

#[derive(Default, Clone)]
pub struct MaviState {
    sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
    counter: Arc<AtomicU64>,
    /// Worktrees and conversations a start in progress has claimed, so two
    /// quick starts (a double click) cannot both pass the checks.
    starting: Arc<Mutex<std::collections::HashSet<String>>>,
    /// The app is closing: no start gets past its claim. Set and read under
    /// `starting`.
    closing: Arc<AtomicBool>,
    /// The threads these threads handed work to.
    delegates: Arc<delegate::Registry>,
    /// Counts the message searches: a newer one ends the one before it.
    searches: Arc<AtomicU64>,
}

impl crate::workbench::ci_watch::MaviThreads for MaviState {
    fn branches(&self) -> Vec<crate::workbench::ci_watch::MaviBranch> {
        let mut threads: Vec<_> = self
            .all()
            .into_iter()
            .filter_map(|session| {
                let MaviTarget::Local { root } = &session.target else {
                    return None;
                };
                let worktree = Path::new(root);
                let branch = crate::engine::worktree::head_branch_from_metadata(worktree)?;
                let (_, common) = crate::repository_trust::git_directories(worktree).ok()?;
                let checkout = common
                    .file_name()
                    .is_some_and(|name| name == ".git")
                    .then(|| common.parent()?.to_str().map(str::to_owned))
                    .flatten()
                    .unwrap_or_else(|| root.clone());
                let summary = session.summary();
                Some(crate::workbench::ci_watch::MaviBranch {
                    live: summary.phase != session::MaviPhase::Ended,
                    last_activity_secs: i64::try_from(summary.last_activity_ms / 1000)
                        .unwrap_or(i64::MAX),
                    session_id: summary.id,
                    checkout,
                    worktree: root.clone(),
                    branch,
                })
            })
            .collect();
        // A thread continued by another shares its branch: the newest is told.
        threads.sort_by_key(|t| std::cmp::Reverse((t.live, t.last_activity_secs)));
        threads
    }

    fn tell(
        &self,
        session_id: &str,
        worktree: &str,
        branch: &str,
        run: &crate::github::WorkflowRunInfo,
    ) {
        alerts::offer_ci(session_id, worktree, branch, run);
    }
}

/// Releases a start's claims however the start ends.
struct Claim {
    set: Arc<Mutex<std::collections::HashSet<String>>>,
    keys: Vec<String>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut set = self.set.lock().unwrap_or_else(|p| p.into_inner());
        for key in &self.keys {
            set.remove(key);
        }
    }
}

impl MaviState {
    fn get(&self, id: &str) -> Result<Arc<Session>, CommandError> {
        self.sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .cloned()
            .ok_or_else(|| CommandError::plain("That Manvi thread is not running in this window."))
    }

    fn all(&self) -> Vec<Arc<Session>> {
        self.sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect()
    }

    /// The folder of each live thread on this computer.
    pub(crate) fn live_local_roots(&self) -> Vec<String> {
        self.all()
            .into_iter()
            .filter(|session| session.is_live())
            .filter_map(|session| match &session.target {
                MaviTarget::Local { root } => Some(root.clone()),
                MaviTarget::Ssh { .. } => None,
            })
            .collect()
    }

    /// Number of remaining live Mavi session slots under [`MAX_LIVE`].
    pub(crate) fn available_slots(&self) -> usize {
        let sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
        let starting = self.starting.lock().unwrap_or_else(|p| p.into_inner());
        let used = sessions.values().filter(|s| s.is_live()).count() + starting.len();
        MAX_LIVE.saturating_sub(used)
    }

    /// Sends one prompt turn to a running Mavi session.
    pub(crate) fn send_prompt(&self, id: &str, text: &str) -> Result<u64, CommandError> {
        self.get(id)?
            .send_with_attachments(text, &[])
            .map_err(CommandError::plain)
    }

    /// [`send_prompt`](Self::send_prompt), refused while the agent is in a turn
    /// of its own.
    pub(crate) fn send_between_turns(&self, id: &str, text: &str) -> Result<u64, CommandError> {
        self.get(id)?
            .send_between_turns(text)
            .map_err(CommandError::plain)
    }

    /// Politely stops a running Mavi session if present.
    pub(crate) fn stop_session(&self, id: &str) {
        if let Ok(session) = self.get(id) {
            session.stop();
        }
    }

    pub(crate) fn summary(&self, id: &str) -> Result<MaviSummary, CommandError> {
        Ok(self.get(id)?.summary())
    }

    /// The session of the thread the page knows as `thread_key`: the live one,
    /// or else the one that started last.
    pub(crate) fn summary_for_thread(&self, thread_key: &str) -> Option<MaviSummary> {
        Some(self.session_for_thread(thread_key)?.0)
    }

    /// [`summary_for_thread`](Self::summary_for_thread), with its session.
    fn session_for_thread(&self, thread_key: &str) -> Option<(MaviSummary, Arc<Session>)> {
        let wanted = canonical_thread_key(thread_key);
        self.all()
            .into_iter()
            .filter(|s| s.ties.thread_key.as_deref() == Some(wanted.as_str()))
            .map(|s| (s.summary(), s))
            .max_by_key(|(s, _)| (s.phase != session::MaviPhase::Ended, s.started_at_ms))
    }

    /// Asks the agent to end its running turn.
    pub(crate) fn interrupt(&self, id: &str) -> Result<(), CommandError> {
        self.get(id)?.interrupt().map_err(CommandError::plain)
    }

    /// See [`Session::last_reply`].
    pub(crate) fn last_reply(&self, id: &str) -> Result<Option<session::LastReply>, CommandError> {
        Ok(self.get(id)?.last_reply())
    }

    /// Sends a thread what its delegated threads returned, as a new turn marked
    /// as not the person's. Refused while a turn runs, like any other, and when
    /// `proceed` says no (see [`Session::send_delegation_results`]).
    pub(crate) fn send_delegation_results(
        &self,
        id: &str,
        text: &str,
        proceed: &dyn Fn() -> bool,
    ) -> Result<u64, CommandError> {
        self.get(id)?
            .send_delegation_results(text, proceed)
            .map_err(CommandError::plain)
    }

    /// Whether the agent of session `id` is in a turn of its own, which its
    /// phase does not show.
    pub(crate) fn in_own_turn(&self, id: &str) -> bool {
        self.get(id).is_ok_and(|session| session.in_own_turn())
    }

    /// The process the agent of session `id` runs as.
    pub(crate) fn process_id(&self, id: &str) -> Option<u32> {
        self.get(id).ok()?.process_id()
    }

    /// What tells when everything session `id` started has ended.
    pub(crate) fn end_watch(&self, id: &str) -> Result<session::EndWatch, CommandError> {
        Ok(self.get(id)?.end_watch())
    }

    /// Starts a Mavi session programmatically (used by Best-of-N candidate
    /// execution and tests) with optional binary and isolation policy overrides.
    pub(crate) fn start_with_options(
        &self,
        request: StartRequest,
        emit: session::Emit,
        program_override: Option<String>,
        policy_override: Option<&crate::isolation::policy::IsolationPolicy>,
    ) -> Result<MaviSummary, CommandError> {
        start_inner(self, request, emit, program_override, policy_override)
    }
}

/// How long the exit waits for what delegated threads held to be let go of.
const RELEASE_WAIT: Duration = Duration::from_secs(2);

/// Stops every agent. Called when the app exits, so no agent outlives it:
/// the grace period is waited here (a detached thread would not outlive the
/// app), then whatever is left is killed.
pub fn stop_all(state: &MaviState) {
    // First, so no delegated thread starts behind this.
    let held = state.delegates.close();
    // Nor any other. A start that holds its claim by now is waited for below.
    {
        let _claims = state.starting.lock().unwrap_or_else(|p| p.into_inner());
        state.closing.store(true, Ordering::Release);
    }
    let deadline = std::time::Instant::now() + session::STOP_GRACE;
    let mut live: Vec<Arc<Session>> = Vec::new();
    loop {
        // Looked at again each time: a start under way when this began adds its
        // agent only when it is done. The starts first: one that ends between
        // the two looks has added its agent by then.
        let starting = !state
            .starting
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty();
        for session in state.all() {
            if !session.has_exited() && !live.iter().any(|known| known.id == session.id) {
                session.stop();
                live.push(session);
            }
        }
        live.retain(|session| !session.has_exited());
        if (live.is_empty() && !starting) || std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    for session in &live {
        session.kill_now();
    }
    // Last: it waits for files other processes may hold, and until the agents
    // are gone they still work on what is claimed.
    state.delegates.let_go(held, RELEASE_WAIT);
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct StartRequest {
    /// Local: the repository or worktree to run in.
    #[serde(default)]
    repo_path: Option<String>,
    /// Remote: an ssh destination and a directory on it.
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    dir: Option<String>,
    /// Optional RunnerService runner id linked to this SSH target.
    #[serde(default)]
    runner_id: Option<String>,
    /// Optional Mac sign-in account label for `runner/mac_signin.rs` token delivery.
    #[serde(default)]
    signin_account: Option<String>,
    mode: String,
    #[serde(default)]
    acknowledged: bool,
    #[serde(default)]
    model: Option<String>,
    /// How hard the agent thinks (`--effort`); its own default when absent.
    #[serde(default)]
    effort: Option<String>,
    /// A conversation to continue.
    #[serde(default)]
    resume: Option<String>,
    /// The page's thread key (a UUID, stable across resumes). On a local start
    /// it becomes the agent's orchestrate owner key.
    #[serde(default)]
    thread_key: Option<String>,
    /// Backend runtime (`claude` default, `codex`, `acp` or `manvi`).
    #[serde(default)]
    backend: MaviBackend,
    /// Custom BYO ACP launcher profile id in `tools.json` when `backend == Acp`.
    #[serde(default)]
    launcher_id: Option<String>,
    /// The model a Manvi thread runs on, as the person was shown it.
    #[serde(default)]
    manvi_target: Option<crate::github::manvi_review::ManviReviewTarget>,
    /// Manvi, for the one start that may use it: the person's own.
    #[serde(skip)]
    manvi: Option<manvi::ManviHost>,
    /// Adds [`WORKTREE_EDIT_ARGS`]. Set only by the constructors that take
    /// proof of a person's consent; the page cannot send it.
    #[serde(skip)]
    worktree_edits: bool,
    /// One of several agents Waylode started side by side (a race's candidate,
    /// a campaign's step). Set only by those constructors.
    #[serde(skip)]
    one_of_many: bool,
    /// The thread that delegated this one. Set only by [`Self::for_delegate`];
    /// the page cannot send it.
    #[serde(skip)]
    parent_key: Option<String>,
    /// Which race or campaign the agent is one of, and what it is to do. Set only
    /// by [`Self::one_of_run`].
    #[serde(skip)]
    run: Option<RunMember>,
}

/// What the launch preflight is asked about one agent of a race or campaign.
#[derive(Clone)]
struct RunMember {
    siblings: RunSiblings,
    /// The candidate's or the step's id.
    member: String,
    /// Its prompt, which says what files it will work on.
    prompt: String,
}

/// What a delegated thread starts with. Its mode has already been judged
/// against its parent's (`delegation::child_mode`).
pub(crate) struct DelegateStart {
    /// The child's own worktree.
    pub path: String,
    pub backend: MaviBackend,
    pub launcher_id: Option<String>,
    pub model: Option<String>,
    pub mode: String,
    pub child_key: String,
    pub parent_key: String,
    /// A conversation of this child's to continue.
    pub resume: Option<String>,
}

impl StartRequest {
    /// Builds a local `"preapproved"` Mavi start request for a Best-of-N candidate worktree.
    ///
    /// `_consent` is the proof, minted only by `best_of_n` from a race the
    /// person explicitly consented to, that this preapproved start belongs to
    /// such a race. It is not the bypass-mode `acknowledged` flag, which stays
    /// `false`.
    pub(crate) fn for_best_of_n(
        worktree_path: String,
        backend: MaviBackend,
        model: Option<String>,
        _consent: &crate::engine::best_of_n::CandidateConsent,
    ) -> Self {
        let worktree_edits = edit_refusal(Path::new(&worktree_path)).is_none();
        Self {
            repo_path: Some(worktree_path),
            host: None,
            dir: None,
            runner_id: None,
            signin_account: None,
            mode: "preapproved".to_owned(),
            acknowledged: false,
            model,
            effort: None,
            resume: None,
            thread_key: None,
            backend,
            launcher_id: None,
            worktree_edits,
            one_of_many: true,
            parent_key: None,
            manvi_target: None,
            manvi: None,
            run: None,
        }
    }

    /// Builds a local `"preapproved"` Mavi start request for a Campaign DAG node worktree.
    ///
    /// `_consent` is the proof, minted only by `campaigns::runner` from a campaign
    /// the person explicitly consented to, that this preapproved start belongs to
    /// such a campaign. The bypass-mode `acknowledged` flag stays `false`.
    /// `edits_worktree` is for a step that is to change files; a verifier is not.
    pub(crate) fn for_campaign(
        worktree_path: String,
        backend: MaviBackend,
        model: Option<String>,
        _consent: &crate::campaigns::runner::CampaignNodeConsent,
        edits_worktree: bool,
    ) -> Self {
        let worktree_edits = edits_worktree && edit_refusal(Path::new(&worktree_path)).is_none();
        Self {
            repo_path: Some(worktree_path),
            host: None,
            dir: None,
            runner_id: None,
            signin_account: None,
            mode: "preapproved".to_owned(),
            acknowledged: false,
            model,
            effort: None,
            resume: None,
            thread_key: None,
            backend,
            launcher_id: None,
            worktree_edits,
            one_of_many: true,
            parent_key: None,
            manvi_target: None,
            manvi: None,
            run: None,
        }
    }

    /// Says which race or campaign this agent is one of. Waylode checks it
    /// against other agents' work only when the person asked for that
    /// ([`crate::tool_config::launch_guard`]), and never against its own run's.
    pub(crate) fn one_of_run(mut self, siblings: RunSiblings, member: &str, prompt: &str) -> Self {
        self.run = Some(RunMember {
            siblings,
            member: member.to_owned(),
            prompt: prompt.to_owned(),
        });
        self
    }
}

impl StartRequest {
    /// Not over ssh, where Waylode's hook does not exist. Not for one of many,
    /// unless the person asked for it ([`Self::collision_policy`]): a race's
    /// candidates all change the same files on purpose.
    pub(crate) fn takes_collision_guard(&self) -> bool {
        self.host.is_none() && !self.one_of_many
    }

    /// How this agent is checked against other agents' work. `every_agent` is
    /// the person's setting (on by default). Without it only a local Claude
    /// chat thread is checked.
    fn collision_policy(&self, every_agent: bool) -> CollisionPolicy {
        match self.backend {
            MaviBackend::Claude if self.takes_collision_guard() => CollisionPolicy::Interactive,
            MaviBackend::Claude | MaviBackend::Codex | MaviBackend::Acp
                if every_agent && self.host.is_none() =>
            {
                if self.one_of_many {
                    CollisionPolicy::UnattendedFailClosed
                } else {
                    CollisionPolicy::Interactive
                }
            }
            _ => CollisionPolicy::Disabled,
        }
    }

    /// The launch preflight one of a race or campaign has to pass before it starts
    /// in `root`, when the person asked for it.
    fn launch_gate(
        &self,
        root: &Path,
        every_agent: bool,
    ) -> Option<crate::preflight_policy::LaunchGateRequest> {
        let run = self.run.as_ref().filter(|_| every_agent)?;
        let root = root.to_string_lossy().into_owned();
        Some(crate::preflight_policy::LaunchGateRequest {
            preflight: crate::engine::agent_bus::LaunchPreflightRequest {
                repo_path: root.clone(),
                checkout_path: Some(root),
                ..Default::default()
            },
            extra_text: vec![run.prompt.clone()],
            caller: match run.siblings {
                RunSiblings::Race(_) => "mavi.race",
                RunSiblings::Campaign(_) => "mavi.campaign",
            }
            .to_owned(),
            target_label: format!("{}/{}", run.siblings.to_env(), run.member),
            ..Default::default()
        })
    }
}

impl StartRequest {
    /// Builds the local start of a delegated thread, in the mode the delegation
    /// was given.
    ///
    /// `_consent` is the proof, minted only by `mavi::delegate`, that the host
    /// accepted the delegation. It covers no more than the mode says: bypass is
    /// refused, since `acknowledged` stays `false`, the agent is not given the
    /// switch into it, and no edit is allowed ahead of being asked.
    pub(crate) fn for_delegate(start: DelegateStart, _consent: &delegate::DelegateConsent) -> Self {
        Self {
            repo_path: Some(start.path),
            host: None,
            dir: None,
            runner_id: None,
            signin_account: None,
            mode: start.mode,
            acknowledged: false,
            model: start.model,
            effort: None,
            resume: start.resume,
            thread_key: Some(start.child_key),
            backend: start.backend,
            launcher_id: start.launcher_id,
            worktree_edits: false,
            one_of_many: false,
            parent_key: Some(start.parent_key),
            manvi_target: None,
            manvi: None,
            run: None,
        }
    }

    fn ties(&self) -> ThreadTies {
        ThreadTies {
            thread_key: self.thread_key.as_deref().map(canonical_thread_key),
            parent_key: self.parent_key.as_deref().map(canonical_thread_key),
            launcher_id: match self.backend {
                MaviBackend::Acp => self.launcher_id.as_deref().map(|s| s.trim().to_owned()),
                _ => None,
            },
        }
    }

    /// What this thread's agent is told up front. Only a local thread with an
    /// identity can delegate, and a delegated one cannot; none is told unless
    /// the person switched delegation by agents on.
    fn guidance(&self) -> String {
        wire::guidance(
            self.host.is_none()
                && self.parent_key.is_none()
                && owner_key_for(self).is_some()
                && crate::tool_config::agents_may_delegate(),
        )
    }
}

/// A thread key in one spelling: a UUID as its owner key has it, and any other
/// key (an older page's) as it is.
fn canonical_thread_key(key: &str) -> String {
    let owner = crate::terminal::orchestrate::mavi_owner_key(key);
    owner
        .as_deref()
        .and_then(crate::terminal::orchestrate::mavi_thread_of_owner)
        .unwrap_or_else(|| key.trim())
        .to_owned()
}

/// Said when bypass is asked for in a delegated thread.
const DELEGATE_BYPASS_REFUSAL: &str = "A delegated thread never runs in bypass.";

/// Refuses bypass in a delegated thread, whoever asks: the parent's reach over
/// it would go past what the person let the parent do.
fn refuse_delegate_bypass(parent_key: Option<&str>, mode: &str) -> Result<(), String> {
    if parent_key.is_some() && mode.trim() == "bypass" {
        return Err(DELEGATE_BYPASS_REFUSAL.into());
    }
    Ok(())
}

/// The owner key a local agent orchestrates as, from the page's thread key:
/// `None` for a missing or non-UUID key, so only a stable thread identity is
/// ever handed to the agent's `gitpulse-mcp`.
fn owner_key_for(request: &StartRequest) -> Option<String> {
    request
        .thread_key
        .as_deref()
        .and_then(crate::terminal::orchestrate::mavi_owner_key)
}

/// Said of a Codex or custom agent thread on an ssh host while the person has
/// not turned those on (`mavi_remote_agents`).
pub(crate) const REMOTE_AGENTS_OFF: &str =
    "Codex and custom agents on ssh hosts are off. Turn them on in Settings, or pick a folder on this computer.";

/// Said of a remote file list or preview while the person has not turned those
/// on (`mavi_remote_files`).
const REMOTE_FILES_OFF: &str = "Reading files from ssh hosts is off. Turn it on in Settings.";

fn require_remote_files() -> Result<(), String> {
    if crate::tool_config::mavi_remote_files() {
        Ok(())
    } else {
        Err(REMOTE_FILES_OFF.into())
    }
}

/// The only permission modes a thread running over ssh may use. Waylode's
/// command gate does not run on an ssh host, so the modes that let the agent
/// act without a person approving each step (`auto_review`, `preapproved`,
/// `bypass`) are refused there (spec 004 D5, [T-06]). An allow list, so a mode
/// added to the policy table later is refused remotely until it is listed
/// here. The page offers the same list (`MAVI_SSH_MODES` in
/// `src/lib/mavi/client.ts`).
pub(crate) const SSH_MODES: [&str; 3] = ["inspect", "ask", "edit"];

/// Why a remote thread refuses a mode, in the words the spec names.
pub(crate) const SSH_UNGATED_REFUSAL: &str =
    "Waylode's command gate does not run on this host, so a remote thread runs only as Plan only, Ask first or Edit files.";

/// Refuses every mode but [`SSH_MODES`] for a thread that runs over ssh,
/// whatever the acknowledgement says: consent to bypass on this Mac is not
/// consent to an unwatched agent on another machine.
fn refuse_unattended_remote(mode: &str) -> Result<(), String> {
    if SSH_MODES.contains(&mode.trim()) {
        return Ok(());
    }
    Err(SSH_UNGATED_REFUSAL.into())
}

/// [`refuse_unattended_remote`] for a running thread: a local thread may use
/// any mode the policy table accepts, a remote one only [`SSH_MODES`].
fn check_mode_for(target: &MaviTarget, mode: &str) -> Result<(), String> {
    match target {
        MaviTarget::Local { .. } => Ok(()),
        MaviTarget::Ssh { .. } => refuse_unattended_remote(mode),
    }
}

/// Refuses a live switch into bypass while the posture is Contained or
/// Container. A start in bypass is already refused there
/// ([`session::apply_local_isolation`]); without this a thread started in
/// another mode could be moved into it afterwards.
fn refuse_live_bypass(
    mode: &str,
    posture: crate::isolation::policy::IsolationPosture,
) -> Result<(), String> {
    if mode.trim() == "bypass" && posture != crate::isolation::policy::IsolationPosture::Native {
        return Err(format!(
            "Permission mode 'bypass' cannot be combined with '{}' runtime isolation posture.",
            posture.as_str()
        ));
    }
    Ok(())
}

/// A local agent's arguments without the switch that lets a live control
/// request move it into bypass, when `isolated` (or its commands go unchecked): the refusal in
/// [`refuse_live_bypass`] is Waylode's, this is the agent's own second wall,
/// as for a remote agent.
fn without_bypass_switch(mut args: Vec<String>, isolated: bool) -> Vec<String> {
    if isolated {
        let end = args
            .iter()
            .position(|arg| arg == "--")
            .unwrap_or(args.len());
        let mut at = 0;
        args.retain(|arg| {
            at += 1;
            at > end || arg != ALLOW_BYPASS_SWITCH
        });
    }
    args
}

/// The agent's arguments for re-establishing a dropped ssh thread. The mode,
/// model and effort are the ones the thread is in now, not the ones it started in: a live
/// `set_mode` may have tightened it (edit to inspect, say), and a transport
/// drop is not the person choosing the looser start mode again. The remote
/// refusal runs again here, so a reconnect can never carry a mode an ssh
/// thread may not use.
fn reconnect_args(
    base: &StartRequest,
    observed_conv_id: Option<&str>,
    current_mode: &str,
    current_model: Option<&str>,
    current_effort: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut req = base.clone();
    if let Some(id) = observed_conv_id {
        req.resume = Some(id.to_owned());
    }
    req.mode = current_mode.to_owned();
    req.model = current_model.map(str::to_owned);
    req.effort = current_effort.map(str::to_owned);
    refuse_unattended_remote(&req.mode)?;
    claude_args(&req)
}

/// `args` for an agent on a host, with the id of the conversation it will
/// hold: the resumed one, or a new one Waylode names, since the agent tells
/// its own only after the first message. The agent's record on the host is
/// filed under it (`ssh::RemoteAgent`), where a later resume looks.
fn with_conversation(
    mut args: Vec<String>,
    resume: Option<&str>,
) -> Result<(Vec<String>, String), String> {
    if let Some(id) = resume.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok((args, id.to_ascii_lowercase()));
    }
    let id = ssh::new_uuid()?;
    args.extend(crate::workbench::terminal_command::session_id_args(
        "claude", &id,
    )?);
    Ok((args, id))
}

pub(crate) fn claude_args(request: &StartRequest) -> Result<Vec<String>, String> {
    let mode = request.mode.trim();
    if mode.is_empty() {
        return Err("Unsupported provider permission mode.".into());
    }
    // An unanswered question is not consent, and a terminal agent waiting on
    // the person must be named to them: said to the agent up front.
    let mut args: Vec<String> = vec!["--append-system-prompt".to_owned(), request.guidance()];
    // A remote agent never gets the switch that lets a live control request
    // move it into bypass: the mode refusal is Waylode's, this is the agent's
    // own second wall (spec 004 [T-06]).
    // Nor does a delegated one, which never runs in bypass.
    let remote = request.host.is_some();
    let no_bypass = remote || request.parent_key.is_some();
    args.extend(
        CLAUDE_STRUCTURED
            .iter()
            .filter(|flag| !(no_bypass && **flag == ALLOW_BYPASS_SWITCH))
            .map(|s| (*s).to_owned()),
    );
    if let Some(id) = request
        .resume
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // The resume flags have one owner; Mavi asks it rather than spelling them.
        args.extend(crate::workbench::terminal_command::resume(
            "claude",
            id,
            Path::new(""),
        )?);
    }
    if let Some(model) = request
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        crate::workbench::terminal_command::validate_model_id("model", model)?;
        args.push("--model".into());
        args.push(model.to_owned());
    }
    if let Some(effort) = request
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let levels = crate::workbench::terminal_command::EFFORT_LEVELS;
        if !levels.contains(&effort) {
            return Err(format!(
                "{effort:?} is not an effort level ({}).",
                levels.join(", ")
            ));
        }
        args.push("--effort".into());
        args.push(effort.to_owned());
    }
    // Whatever it starts in: a running thread can be switched into Plan only,
    // and nothing can add the setting then.
    merge_claude_settings(
        &mut args,
        vec![(
            crate::workbench::terminal_command::PLAN_CLASSIFIER_SETTING,
            serde_json::Value::Bool(false),
        )],
    )?;
    let expanded = crate::workbench::terminal_command::apply_permission_mode(
        Some("claude"),
        Some(mode),
        request.acknowledged,
        Some(args),
    )?;
    let mut args = expanded.unwrap_or_default();
    // Only while the session is as it was consented to: here, and preapproved.
    if request.worktree_edits && mode == "preapproved" && !remote {
        args.extend(WORKTREE_EDIT_ARGS.map(str::to_owned));
    }
    // Pass opted-in imported MCP servers only for local sessions when the
    // person has turned on MCP actions in Settings → Agents.
    if !remote && crate::tool_config::mavi_mcp_actions() {
        if let Some(mcp_json) = mcp::active_imported_mcp_config_json() {
            args.push("--mcp-config".into());
            args.push(mcp_json);
        }
    }
    Ok(args)
}

/// What helps when the hook program is not there.
const HOOK_REPAIR: &str = "Reinstall Waylode, or set WAYLODE_HOOK_PATH to the waylode-hook program";

/// Why a thread whose commands are not checked refuses a live switch to a mode
/// outside [`SSH_MODES`].
const UNCHECKED_SWITCH_REFUSAL: &str = "Commands in this thread are not checked by Waylode's command gate, so it runs only as Plan only, Ask first or Edit files. Start a new thread once the gate can run.";

/// What a local Claude thread does when the command gate cannot run: it starts
/// only in a mode where a person approves the agent's steps ([`SSH_MODES`], the
/// rule for an ssh host), and says so. `Ok` is what to say in the thread, `Err`
/// why it does not start.
fn without_command_gate(mode: &str, reason: &str) -> Result<String, String> {
    if SSH_MODES.contains(&mode) {
        return Ok(format!(
            "Commands in this chat are not checked by Waylode's command gate: {reason}. {HOOK_REPAIR}, then start a new thread."
        ));
    }
    Err(format!(
        "This thread did not start: its mode relies on Waylode's command gate, which cannot run: {reason}. {HOOK_REPAIR}, or start the thread as Plan only, Ask first or Edit files."
    ))
}

/// A local agent's arguments with Waylode's command gate, run from `hook`, as
/// a terminal's agent gets it. Unchanged without one, which
/// [`without_command_gate`] has judged by then. Applied before the isolation's settings, which are merged into this
/// `--settings`: Claude Code reads only one.
fn with_command_gate(args: Vec<String>, hook: Option<&Path>) -> Result<Vec<String>, String> {
    let Some(hook) = hook else {
        return Ok(args);
    };
    let mut out = args;
    merge_claude_settings(
        &mut out,
        vec![("hooks", claude_hook::command_gate_hooks(hook)?)],
    )?;
    Ok(out)
}

/// Adds the collision guard to a Claude thread's arguments, unless `policy` is
/// that it is not checked. Also returns what to say in the thread when it should
/// have one and runs without.
fn with_collision_guard(
    policy: CollisionPolicy,
    mut args: Vec<String>,
    hook: &HookInjection,
) -> Result<(Vec<String>, Option<String>), String> {
    if policy == CollisionPolicy::Disabled {
        return Ok((args, None));
    }
    match hook {
        HookInjection::Inject(binary) => {
            let hooks = claude_hook::chat_thread_hooks(binary, cfg!(windows))?;
            // Laid over the command gate's hooks, which `--settings` may already
            // carry: replacing the key would drop them.
            let carried = args
                .iter()
                .position(|arg| arg == "--settings")
                .and_then(|at| args.get(at + 1))
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
            let hooks = claude_hook::merge_hooks(
                carried.as_ref().and_then(|settings| settings.get("hooks")),
                hooks,
            );
            merge_claude_settings(&mut args, vec![("hooks", hooks)])?;
            Ok((args, None))
        }
        HookInjection::NotApplicable => Ok((args, None)),
        HookInjection::BinaryMissing(reason) => Ok((
            args,
            Some(format!(
                "Edits in this chat are not checked against other agents' work: {reason}."
            )),
        )),
    }
}

/// `program` resolved on the PATH a GUI launch can see, as an absolute path.
fn resolve(program: &str) -> Result<(String, Option<std::ffi::OsString>), String> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let path = crate::engine::process::extended_child_path(
        std::env::var_os("PATH").as_deref(),
        home.as_deref(),
    );
    let resolved = crate::engine::process::resolve_spawn_program_with(
        program,
        path.as_deref().or(std::env::var_os("PATH").as_deref()),
        home.as_deref(),
    );
    if !Path::new(&resolved).is_absolute() || !Path::new(&resolved).is_file() {
        return Err(match program {
            "claude" => "Claude Code is not installed, or not on the PATH Waylode sees.".into(),
            other => format!("{other} is not installed."),
        });
    }
    Ok((resolved, path))
}

fn command_for(program: &str, path: Option<std::ffi::OsString>) -> Command {
    let mut command = Command::new(program);
    if let Some(path) = path {
        command.env("PATH", path);
    }
    crate::engine::process::look_on_path_alone(&mut command);
    for name in inherited_identity() {
        command.env_remove(name);
    }
    command
}

/// The variables that say who a process is, which no agent of any backend
/// inherits.
fn inherited_identity() -> impl Iterator<Item = &'static str> {
    // A GitPulse started from inside an agent session must not make the
    // child believe it is nested in that session.
    crate::agent_env::CLAUDE_CODE_ENV.into_iter().chain([
        // Nor may a Waylode started from one of its own terminals hand the agent
        // that terminal's id without its token (or the reverse), or an owner key
        // of its own: the agent's identity is the one `start` sets, or none.
        crate::terminal::TERMINAL_SESSION_ENV,
        crate::terminal::LEGACY_TERMINAL_SESSION_ENV,
        crate::terminal::orchestrate::SESSION_TOKEN_ENV,
        crate::terminal::orchestrate::LEGACY_SESSION_TOKEN_ENV,
        crate::alerts::bridge::SESSION_ENV,
        crate::alerts::bridge::LEGACY_SESSION_ENV,
        crate::terminal::orchestrate::ORCHESTRATE_CALLER_ENV,
        crate::terminal::orchestrate::LEGACY_ORCHESTRATE_CALLER_ENV,
        // Nor is it one of the race or campaign whose agent started this Waylode.
        crate::hooks::COLLISION_GUARD_UNATTENDED_ENV,
        crate::engine::agent_bus::run_siblings::RUN_SIBLINGS_ENV,
    ])
}

/// The command that runs a local agent: [`command_for`], with its builds taking
/// the build leases a terminal agent's take.
fn local_command(program: &str, path: Option<std::ffi::OsString>) -> Command {
    let mut command = command_for(program, path);
    crate::sysload::lease::apply_agent_launch_env(&mut command);
    command
}

/// The command that runs a remote agent: [`command_for`], then the
/// environment cleared to what ssh needs ([`ssh::confine_env`]), last, so no
/// variable set or kept before it reaches the host through `SendEnv`.
fn ssh_command(program: &str, path: Option<std::ffi::OsString>) -> Command {
    let mut command = command_for(program, path);
    ssh::confine_env(&mut command);
    command
}

/// The saved launcher a custom agent's thread runs.
fn acp_profile(
    launcher_id: Option<&str>,
) -> Result<crate::tool_config::CustomLauncherProfile, String> {
    let id = launcher_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or("Select an ACP custom launcher profile first.")?;
    crate::tool_config::custom_launcher_for(id, crate::tool_config::CustomLauncherMode::Acp)
}

/// What a Codex or custom agent is filed under on its host: its thread. The next
/// start of the thread then finds an agent that a lost connection left there; the
/// conversation would not do, since the first start knows none and a custom agent
/// has a new one every time. Without a UUID for a thread key (an older page's),
/// the conversation it continues, or a name of Waylode's own.
fn remote_conversation(thread_key: Option<&str>, resumed: Option<&str>) -> Result<String, String> {
    if resumed.is_some_and(|id| !ssh::is_uuid(id)) {
        return Err("That is not a conversation id.".into());
    }
    thread_key
        .map(canonical_thread_key)
        .filter(|key| ssh::is_uuid(key))
        .or_else(|| resumed.map(str::to_owned))
        .map_or_else(ssh::new_uuid, Ok)
}

fn worktree_root(repo_path: &str) -> Result<PathBuf, String> {
    let dir =
        std::fs::canonicalize(repo_path).map_err(|_| "That folder does not exist.".to_string())?;
    // The nearest ancestor holding `.git` (a directory, or a linked worktree's
    // `.git` file) is what `git rev-parse --show-toplevel` answers. Found
    // without running git, because nothing runs in a repository before its
    // trust is checked, and that check needs the root this finds.
    let root = dir
        .ancestors()
        .find(|candidate| candidate.join(".git").exists())
        .ok_or_else(|| "That folder is not in a Git repository.".to_string())?;
    Ok(root.to_path_buf())
}

/// The person starts a thread, or resumes one: threads it delegated before and
/// that still run are then held to the mode it has now.
fn person_starts(
    state: &MaviState,
    request: StartRequest,
    emit: session::Emit,
    program_override: Option<String>,
    policy_override: Option<&crate::isolation::policy::IsolationPolicy>,
) -> Result<MaviSummary, CommandError> {
    let request = state.delegates.reopened(request);
    // Read first: afterwards the new session is the one that is found. One that
    // is no longer remembered may have allowed anything.
    let widest = request.thread_key.as_deref().map(|key| {
        state
            .session_for_thread(key)
            .map_or_else(|| "bypass".to_owned(), |(_, last)| last.widest_mode())
    });
    let started = start_inner(state, request, emit, program_override, policy_override)?;
    if let (Some(widest), Ok(session)) = (widest, state.get(&started.id)) {
        session.continues(&widest);
        state.delegates.poke();
    }
    Ok(started)
}

fn start_inner(
    state: &MaviState,
    request: StartRequest,
    emit: session::Emit,
    program_override: Option<String>,
    policy_override: Option<&crate::isolation::policy::IsolationPolicy>,
) -> Result<MaviSummary, CommandError> {
    if request.backend == MaviBackend::Manvi {
        manvi::check(&request)?;
    }
    if request.backend != MaviBackend::Claude
        && request.host.is_some()
        && !crate::tool_config::mavi_remote_agents()
    {
        return Err(CommandError::plain(REMOTE_AGENTS_OFF));
    }
    // Refused rather than dropped: the thread would run at another effort than
    // the one asked for.
    if request.backend != MaviBackend::Claude
        && request
            .effort
            .as_deref()
            .is_some_and(|e| !e.trim().is_empty())
    {
        return Err(CommandError::plain(
            "Only Claude Code threads take a reasoning effort.",
        ));
    }
    if request.host.is_some() {
        refuse_unattended_remote(&request.mode)?;
    }
    refuse_delegate_bypass(request.parent_key.as_deref(), &request.mode)?;
    if request.backend == MaviBackend::Acp {
        // No provider's flags carry the mode to an ACP agent, but it is still
        // the shared table that says which modes there are and that bypass
        // needs its acknowledgement.
        crate::workbench::terminal_command::claude_control_permission_mode(
            &request.mode,
            request.acknowledged,
        )?;
    }
    let mut notices: Vec<String> = Vec::new();
    let mut unchecked_commands = false;
    let claude_command_args = if request.backend == MaviBackend::Claude {
        Some(claude_args(&request)?)
    } else {
        None
    };
    // Read once, so that what is applied to this thread is what is recorded:
    // what it delegates to may not be isolated less. Unreadable, the step that
    // applies it says why, and nothing is recorded.
    let policy = match policy_override {
        Some(policy) => Some(policy.clone()),
        None => crate::isolation::effective::effective_isolation_policy().ok(),
    };
    let posture = policy.as_ref().map(|policy| policy.posture);
    if request.backend == MaviBackend::Manvi {
        manvi::require_native(posture)?;
    }
    // What a local agent has passed of `launch_guard` so far.
    let mut prepared = None;
    let mut local_hook = HookInjection::NotApplicable;
    let (target, claude_local_command, remote) = match (&request.repo_path, &request.host) {
        (Some(repo), None) => {
            let root = worktree_root(repo)?;
            let trusted_repo = crate::repository_trust::TrustedRepoRoot::require(&root)?;
            // Trust is judged on the canonical spelling; the agent and its
            // reports use the ordinary one (no `\\?\` prefix on Windows),
            // so that is the root its paths are matched against.
            let root_text = crate::engine::process::plain_path_text(&root.to_string_lossy());
            let guard_setting = crate::tool_config::launch_guard_with_notice();
            if let Some(problem) = guard_setting.problem {
                notices.push(problem);
            }
            let every_agent = guard_setting.enabled;
            let collision_policy = request.collision_policy(every_agent);
            let hook = match request.backend {
                MaviBackend::Claude => claude_hook::for_launch("claude"),
                MaviBackend::Codex => claude_hook::for_launch("codex"),
                MaviBackend::Acp => claude_hook::for_launch("acp"),
                MaviBackend::Manvi => HookInjection::NotApplicable,
            };
            if let HookInjection::BinaryMissing(reason) = &hook {
                if request.backend == MaviBackend::Claude {
                    notices.push(
                        without_command_gate(request.mode.trim(), reason)
                            .map_err(CommandError::plain)?,
                    );
                    unchecked_commands = true;
                } else {
                    notices.push(format!(
                        "Commands in this chat are not checked by Waylode's shell gate: {reason}."
                    ));
                    unchecked_commands = true;
                }
            }
            local_hook = hook.clone();
            let launch = launch_guard::prepare(LaunchGuardRequest {
                trusted_repo,
                provider: match request.backend {
                    MaviBackend::Claude => "claude",
                    MaviBackend::Codex => "codex",
                    MaviBackend::Acp => "acp",
                    MaviBackend::Manvi => "manvi",
                },
                preflight: request.launch_gate(&root, every_agent),
                collision_policy,
                run: request.run.as_ref().map(|run| run.siblings.clone()),
                hook: hook.binary(),
            })?;
            let cmd = if let Some(args) = claude_command_args.clone() {
                let args = with_command_gate(args, hook.binary())?;
                let (args, unguarded) = with_collision_guard(collision_policy, args, &hook)
                    .map_err(CommandError::plain)?;
                notices.extend(unguarded);
                let (isolated_args, isolation_spec) = session::apply_local_isolation(
                    "claude",
                    request.mode.trim(),
                    Path::new(&root_text),
                    args,
                    policy.as_ref(),
                )
                .map_err(CommandError::plain)?;
                // Said only when something the person turned on is not whole.
                notices.extend(
                    isolation_spec
                        .as_ref()
                        .and_then(|spec| spec.degraded_reason.clone()),
                );
                let isolated_args = without_bypass_switch(
                    isolated_args,
                    isolation_spec.is_some() || unchecked_commands,
                );
                let (program, path) = match program_override.as_deref() {
                    Some(custom) => (custom.to_owned(), std::env::var_os("PATH")),
                    None => resolve("claude")?,
                };
                let mut command = local_command(&program, path);
                launch.apply_to_command(&mut command);
                if let Some(owner) = owner_key_for(&request) {
                    command.env(crate::terminal::orchestrate::ORCHESTRATE_CALLER_ENV, owner);
                }
                let command = session::apply_command_isolation(
                    &program,
                    &isolated_args,
                    Path::new(&root_text),
                    isolation_spec.as_ref(),
                    command,
                )
                .map_err(CommandError::plain)?;
                Some(command)
            } else {
                None
            };
            prepared = Some(launch);
            (MaviTarget::Local { root: root_text }, cmd, None)
        }
        (None, Some(host)) => {
            // Remote SSH sessions do not upload a hook binary; mark them
            // unchecked so the UI displays a truthful `No gate` badge.
            unchecked_commands = true;
            let dir = request.dir.as_deref().unwrap_or("~").trim().to_owned();
            if !ssh::valid_host(host) {
                return Err(CommandError::plain(
                    "That is not a host name ssh accepts here.",
                ));
            }
            if !ssh::valid_remote_dir(&dir) {
                return Err(CommandError::plain(
                    "Give the remote directory as an absolute or ~/ path.",
                ));
            }
            let (mut ssh_env, resolved_runner_id) =
                ssh::resolve_ssh_env(request.runner_id.as_deref(), host)
                    .map_err(CommandError::plain)?;
            if let Some(custom) = program_override.as_deref() {
                ssh_env.ssh = PathBuf::from(custom);
            }
            // The runner this thread started with was removed. The thread goes on as
            // one on a host that is not saved, and such a host never gets the
            // Mac's sign-in, so the account picked for the runner goes too.
            let runner_gone = resolved_runner_id.is_none()
                && request
                    .runner_id
                    .as_deref()
                    .is_some_and(|id| !id.trim().is_empty());
            if runner_gone {
                notices.push(RUNNER_GONE.into());
            }
            let sign_in: ssh_launch::SignIn = {
                let (runner_id, host) = (resolved_runner_id.clone(), host.clone());
                let account = request.signin_account.clone().filter(|_| !runner_gone);
                Box::new(move || {
                    crate::runner::service::RunnerService::global()
                        .mavi_mac_signin_token(runner_id.as_deref(), &host, account.as_deref())
                        .map_err(|reason| reason.message().to_owned())
                })
            };
            let guard_setting = crate::tool_config::launch_guard_with_notice();
            if let Some(problem) = guard_setting.problem {
                notices.push(problem);
            }
            let every_agent = guard_setting.enabled;
            let mut remote_hook: Option<String> = None;
            if every_agent {
                let probe = ssh::probe_remote_collision_in_env(&ssh_env, host, &dir).ok();
                let outcome = ssh_prelaunch_collision_check(
                    host,
                    &dir,
                    probe.as_ref(),
                    request.one_of_many,
                    request.run.as_ref(),
                );
                if let Some(reason) = outcome.refusal {
                    return Err(CommandError::typed(
                        crate::ipc_error::IpcErrorKind::PreflightBlocked,
                        reason,
                    ));
                }
                notices.extend(outcome.notices);
                remote_hook = outcome.remote_hook;
            }
            let launch = ssh_launch::SshLaunch::new_with_hook(ssh_env, host, sign_in, remote_hook)?;
            (
                MaviTarget::Ssh {
                    host: host.clone(),
                    dir,
                    runner_id: resolved_runner_id,
                },
                None,
                Some(launch),
            )
        }
        _ => {
            return Err(CommandError::plain(
                "Choose this computer or an ssh host, not both.",
            ))
        }
    };
    let resume_id = request
        .resume
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let mut keys = Vec::new();
    if let MaviTarget::Local { root } = &target {
        keys.push(format!("root:{root}"));
    }
    if let Some(id) = &resume_id {
        keys.push(format!("conv:{id}"));
    }
    // The checks and the claim happen under one lock, and the claim is held
    // until the session is registered, so two quick starts cannot both pass.
    let _claim = {
        let sessions = state.sessions.lock().unwrap_or_else(|p| p.into_inner());
        let mut starting = state.starting.lock().unwrap_or_else(|p| p.into_inner());
        if state.closing.load(Ordering::Acquire) {
            return Err(CommandError::plain("Waylode is closing."));
        }
        if keys.iter().any(|key| starting.contains(key)) {
            return Err(CommandError::plain(
                "A thread is already starting for this worktree or conversation.",
            ));
        }
        if let MaviTarget::Local { root } = &target {
            let busy = sessions.values().any(|s| {
                s.is_live()
                    && matches!(&s.target, MaviTarget::Local { root: other } if other == root)
            });
            if busy {
                return Err(CommandError::plain(
                    "A Manvi thread is already working in this worktree. Stop it, or start this one in another worktree.",
                ));
            }
        }
        // One process per conversation: two would append to one transcript.
        // A session that has not printed its `init` yet is matched by the id
        // it was started to resume.
        if let Some(resume) = &resume_id {
            let open_here = sessions.values().any(|s| {
                let summary = s.summary();
                summary.phase != session::MaviPhase::Ended
                    && (summary
                        .conversation_id
                        .as_deref()
                        .is_some_and(|id| id.eq_ignore_ascii_case(resume))
                        || s.resumed.as_deref() == Some(resume.as_str()))
            });
            if open_here {
                return Err(CommandError::plain(
                    "This conversation is already open in another Manvi thread.",
                ));
            }
        }
        if sessions.values().filter(|s| s.is_live()).count() + starting.len() >= MAX_LIVE {
            return Err(CommandError::plain(format!(
                "{MAX_LIVE} Manvi threads are already running. Stop one first."
            )));
        }
        for key in &keys {
            starting.insert(key.clone());
        }
        Claim {
            set: Arc::clone(&state.starting),
            keys,
        }
    };
    let mode = request.mode.trim().to_owned();
    let ties = request.ties();
    let model = request.model.clone().filter(|m| !m.trim().is_empty());
    if let Some(m) = model.as_deref() {
        crate::workbench::terminal_command::validate_model_id("model", m)?;
    }
    let effort = request
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(str::to_owned);
    // The same gate a terminal agent's PTY waits at, once the start is known to
    // be allowed otherwise. An agent on an ssh host does not load this machine.
    let permit = match (&target, prepared) {
        (MaviTarget::Local { root }, Some(launch)) => Some(
            launch
                .admit(crate::sysload::Site::AgentSpawn, root)
                .map_err(|refused| {
                    CommandError::typed(
                        crate::ipc_error::IpcErrorKind::HostPressure,
                        refused.message(),
                    )
                })?,
        ),
        _ => None,
    };
    let id = format!(
        "mavi-{}-{}",
        session::now_ms(),
        state.counter.fetch_add(1, Ordering::Relaxed)
    );

    let session = match request.backend {
        MaviBackend::Claude => {
            let args = claude_command_args.expect("claude args built");
            let mut history = earlier_turns(&request, &target)?;
            history.resumed = resume_id;
            let mut handover = None;
            let mut relay_backed = false;
            let command = match (&target, claude_local_command, &remote) {
                (MaviTarget::Local { .. }, Some(command), _) => command,
                (MaviTarget::Ssh { dir, .. }, None, Some(remote)) => {
                    relay_backed = remote.probe_and_enable_relay();
                    let (args, conversation) = with_conversation(args, request.resume.as_deref())?;
                    let (command, pending) = remote
                        .start_claude(dir, &args, &conversation)
                        .map_err(CommandError::plain)?;
                    handover = pending;
                    command
                }
                _ => unreachable!("claude command built for target"),
            };
            let wake_reconnect = remote.is_some();
            let last_relay_seq = remote.as_ref().map(|r| r.last_relay_seq());
            let reconnect = match (&target, &remote) {
                (MaviTarget::Ssh { dir, .. }, Some(remote)) => {
                    let dir = dir.clone();
                    let base_request = request.clone();
                    let remote = Arc::clone(remote);
                    let factory: session::ReconnectFactory = Arc::new(
                        move |observed_conv_id, current_mode, current_model, current_effort| {
                            let args = reconnect_args(
                                &base_request,
                                observed_conv_id,
                                current_mode,
                                current_model,
                                current_effort,
                            )?;
                            let (args, conversation) = with_conversation(
                                args,
                                observed_conv_id.or(base_request.resume.as_deref()),
                            )?;
                            remote.restart_claude(&dir, &args, &conversation)
                        },
                    );
                    Some(session::ReconnectPolicy {
                        delays: ssh::SSH_RECONNECT_DELAYS.to_vec(),
                        stable_after: ssh::SSH_RECONNECT_STABLE_AFTER,
                        factory,
                    })
                }
                _ => None,
            };
            let session = Session::spawn_with_reconnect_options(
                id.clone(),
                target,
                mode,
                model,
                effort,
                command,
                emit,
                history,
                reconnect,
                ties,
                relay_backed,
                wake_reconnect,
                last_relay_seq,
            )?;
            if let Some(remote) = &remote {
                remote.attach(&session);
                if let Some(handover) = handover {
                    remote.hand_over(handover);
                }
            }
            session
        }
        MaviBackend::Codex if remote.is_some() => {
            let (MaviTarget::Ssh { dir, .. }, Some(remote)) = (&target, &remote) else {
                return Err(CommandError::plain("Codex requires a host."));
            };
            let (approval_policy, sandbox_mode) =
                codex::codex_policy_over_ssh(&mode, request.acknowledged)?;
            let conversation =
                remote_conversation(request.thread_key.as_deref(), resume_id.as_deref())?;
            let agent = ssh::AgentProgram::of(MaviBackend::Codex, None)?;
            let cwd = remote.resolve_dir(dir, &agent)?;
            let args = ["app-server".to_owned()];
            let mut cfg =
                crate::remote::codex_app_server::CodexLaunchConfig::default_for_repo(&cwd);
            cfg.program = remote.program().to_path_buf();
            cfg.args = remote.args(
                &cwd,
                &agent.program,
                &args,
                &conversation,
                resume_id.as_deref(),
            )?;
            cfg.confine_ssh_env = true;
            cfg.approval_policy = approval_policy;
            cfg.sandbox_mode = sandbox_mode;
            cfg.developer_instructions = Some(request.guidance());
            Session::spawn_codex(
                id.clone(),
                target,
                mode,
                model,
                cfg,
                None,
                emit,
                resume_id,
                ties,
            )?
        }
        MaviBackend::Codex => {
            let (approval_policy, sandbox_mode) =
                codex::codex_policy_for_mode(&mode, request.acknowledged)?;
            let (program, path) = match program_override {
                Some(custom) => (custom, None),
                None => resolve("codex")?,
            };
            let (MaviTarget::Local { root }, Some(permit)) = (&target, &permit) else {
                return Err(CommandError::plain("Codex requires a local worktree."));
            };
            let mut cfg =
                crate::remote::codex_app_server::CodexLaunchConfig::default_for_repo(root);
            let (isolated_args, isolation_spec) = session::apply_local_isolation(
                "codex",
                &mode,
                Path::new(root),
                cfg.args,
                policy.as_ref(),
            )
            .map_err(CommandError::plain)?;
            session::require_provider_sandbox(isolation_spec.as_ref())
                .map_err(CommandError::plain)?;
            cfg.program = PathBuf::from(program);
            cfg.args = isolated_args;
            cfg.approval_policy = approval_policy;
            // In `auto_review` the person chose the agent's own classifier; every
            // other mode that asks, asks a person.
            cfg.person_reviews = mode != "auto_review";
            cfg.sandbox_mode = sandbox_mode;
            cfg.developer_instructions = Some(request.guidance());
            cfg.env_remove = inherited_identity().map(str::to_owned).collect();
            // Removed before `cfg.env` is set, so what the launch sets stays.
            cfg.env_remove
                .extend(session::withheld_env(isolation_spec.as_ref()));
            if let Some(path) = path {
                cfg.env.push(("PATH".into(), path));
            }
            if let Some(owner) = owner_key_for(&request) {
                cfg.env.push((
                    crate::terminal::orchestrate::ORCHESTRATE_CALLER_ENV.into(),
                    owner.into(),
                ));
            }
            let on_host = isolation_spec.as_ref().is_none_or(|spec| {
                spec.effective().posture != crate::isolation::policy::IsolationPosture::Container
            });
            if on_host {
                match claude_hook::shell_gate_env("codex", &local_hook) {
                    Ok(shell_env) => {
                        for (k, v) in shell_env {
                            cfg.env.push((k.into(), v.into()));
                        }
                    }
                    Err(reason) => {
                        if !unchecked_commands {
                            notices.push(format!(
                                "Commands in this chat are not checked by Waylode's shell gate: {reason}."
                            ));
                        }
                        unchecked_commands = true;
                    }
                }
            } else {
                unchecked_commands = true;
            }
            permit.apply_to_codex_config(&mut cfg);
            let session = Session::spawn_codex(
                id.clone(),
                target,
                mode,
                model,
                cfg,
                Some(permit),
                emit,
                resume_id,
                ties,
            )?;
            if let Some(reason) = isolation_spec.and_then(|spec| spec.effective().degraded_reason) {
                session.notice(&reason);
            }
            session
        }
        MaviBackend::Acp if remote.is_some() => {
            let (MaviTarget::Ssh { dir, .. }, Some(remote)) = (&target, &remote) else {
                return Err(CommandError::plain("A custom agent requires a host."));
            };
            let profile = acp_profile(request.launcher_id.as_deref())?;
            let agent = ssh::AgentProgram {
                program: profile.binary,
                label: profile.label,
            };
            let cwd = remote.resolve_dir(dir, &agent)?;
            let resume_id = request
                .resume
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            let mut cfg =
                crate::acp::AcpLaunchConfig::new(remote.program().to_string_lossy(), &cwd);
            cfg.args = remote.args(
                &cwd,
                &agent.program,
                &profile.args,
                &remote_conversation(request.thread_key.as_deref(), None)?,
                None,
            )?;
            cfg.confine_ssh_env = true;
            if !profile.env.is_empty() {
                notices.push(
                    "The variables saved with this agent stay on this computer: set them on the host if it needs them there."
                        .into(),
                );
            }
            Session::spawn_acp(
                id.clone(),
                target,
                mode,
                model,
                cfg,
                None,
                cwd,
                resume_id,
                Some(request.guidance()),
                emit,
                ties,
            )?
        }
        MaviBackend::Acp => {
            let profile = acp_profile(request.launcher_id.as_deref())?;
            let (MaviTarget::Local { root }, Some(permit)) = (&target, &permit) else {
                return Err(CommandError::plain("ACP requires a local worktree."));
            };
            let cwd = root.clone();
            let resume_id = request
                .resume
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            let mut cfg = crate::acp::AcpLaunchConfig::new(profile.binary, &cwd);
            cfg.args = profile.args;
            cfg.env = profile.env;
            // The profile names a program and its settings, not who it acts as.
            for name in inherited_identity() {
                cfg.env.remove(name);
            }
            if let Some(owner) = owner_key_for(&request) {
                cfg.env.insert(
                    crate::terminal::orchestrate::ORCHESTRATE_CALLER_ENV.to_owned(),
                    owner,
                );
            }
            match claude_hook::shell_gate_env("acp", &local_hook) {
                Ok(shell_env) => {
                    for (k, v) in shell_env {
                        cfg.env.insert(k, v);
                    }
                }
                Err(reason) => {
                    if !unchecked_commands {
                        notices.push(format!(
                            "Commands in this chat are not checked by Waylode's shell gate: {reason}."
                        ));
                    }
                    unchecked_commands = true;
                }
            }
            notices.extend(
                session::apply_acp_isolation(&mut cfg, &mode, policy.as_ref())
                    .map_err(CommandError::plain)?,
            );
            // After isolation, which sets the list. A name set above stays.
            cfg.env_remove
                .extend(inherited_identity().map(str::to_owned));
            Session::spawn_acp(
                id.clone(),
                target,
                mode,
                model,
                cfg,
                Some(permit),
                cwd,
                resume_id,
                Some(request.guidance()),
                emit,
                ties,
            )?
        }
        MaviBackend::Manvi => {
            let MaviTarget::Local { root } = target else {
                return Err(CommandError::plain("Manvi requires a local worktree."));
            };
            let (Some(host), Some(confirmed)) = (request.manvi, request.manvi_target) else {
                return Err(CommandError::plain("The model was not confirmed."));
            };
            let rpc = host.open(&confirmed)?;
            manvi::spawn(id.clone(), root, mode, confirmed, rpc, emit, ties)?
        }
    };
    if let Some(remote) = &remote {
        session.set_remote_end(remote.end());
    }
    session.set_posture(posture);
    if unchecked_commands {
        session.set_commands_unchecked();
    }
    for text in &notices {
        session.notice(text);
    }
    let summary = session.summary();
    let mut sessions = state.sessions.lock().unwrap_or_else(|p| p.into_inner());
    sessions.insert(id, session);
    // Forget the oldest ended threads past the bound.
    if sessions.len() > MAX_KEPT {
        let mut ended: Vec<(u64, String)> = sessions
            .values()
            .filter(|s| !s.is_live())
            .map(|s| (s.started_at_ms, s.id.clone()))
            .collect();
        ended.sort();
        for (_, old) in ended.into_iter().take(sessions.len() - MAX_KEPT) {
            sessions.remove(&old);
        }
    }
    Ok(summary)
}

const RUNNER_GONE: &str = "This host is no longer a saved runner. The chat goes on over your own ssh settings, with the sign-in the host has.";
const REMOTE_ELSEWHERE: &str = "Claude Code saved this conversation for another directory on the host; it can only continue there.";
const REMOTE_ABSENT: &str = "Claude Code saved no conversation with this id on the host.";

/// Result of a host-side, local-first SSH pre-launch collision check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshPrelaunchOutcome {
    /// Notices to attach to the session timeline (collision warnings and/or
    /// degraded remote-hook coverage notices).
    pub notices: Vec<String>,
    /// Present when an unattended remote start must be refused fail-closed.
    pub refusal: Option<String>,
    /// Remote `waylode-hook` path confirmed by the probe, used to attach
    /// per-process remote `pre-push` gating without mutating `.git/config`.
    pub remote_hook: Option<String>,
}

/// Normalizes a Git remote URL for local-vs-remote repository matching.
fn normalize_git_remote_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/').trim_end_matches(".git");
    if let Some(rest) = trimmed.strip_prefix("git@") {
        if let Some((host, path)) = rest.split_once(':') {
            return format!(
                "{}/{}",
                host.to_ascii_lowercase(),
                path.trim_start_matches('/')
            );
        }
    }
    for prefix in ["https://", "http://", "ssh://"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let rest = rest.split_once('@').map_or(rest, |(_, after)| after);
            if let Some((host, path)) = rest.split_once('/') {
                return format!(
                    "{}/{}",
                    host.to_ascii_lowercase(),
                    path.trim_start_matches('/')
                );
            }
        }
    }
    trimmed.to_ascii_lowercase()
}

/// Resolves the `.git` directory for a worktree or repository root purely via
/// filesystem reads (no `git` subprocess spawns).
fn resolve_git_dir_fs(worktree: &Path) -> Option<PathBuf> {
    let dot_git = worktree.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let target = text.trim().strip_prefix("gitdir:")?.trim();
    let path = PathBuf::from(target);
    if path.is_absolute() {
        Some(path)
    } else {
        Some(worktree.join(path))
    }
}

/// Reads the checked-out branch name from `.git/HEAD` without spawning `git`.
fn read_local_branch_fs(worktree: &Path) -> Option<String> {
    let git_dir = resolve_git_dir_fs(worktree)?;
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let trimmed = head.trim();
    trimmed
        .strip_prefix("ref: refs/heads/")
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_owned)
}

/// Reads `remote.origin.url` from the repository's common `.git/config`
/// without spawning `git`.
fn read_local_origin_url_fs(worktree: &Path) -> Option<String> {
    let git_dir = resolve_git_dir_fs(worktree)?;
    let config_path = if let Ok(commondir) = std::fs::read_to_string(git_dir.join("commondir")) {
        let rel = commondir.trim();
        let common = if Path::new(rel).is_absolute() {
            PathBuf::from(rel)
        } else {
            git_dir.join(rel)
        };
        common.join("config")
    } else {
        git_dir.join("config")
    };
    let text = std::fs::read_to_string(config_path).ok()?;
    let mut in_origin = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_origin = trimmed.eq_ignore_ascii_case(r#"[remote "origin"]"#);
            continue;
        }
        if in_origin {
            if let Some((key, val)) = trimmed.split_once('=') {
                if key.trim().eq_ignore_ascii_case("url") {
                    let url = val.trim();
                    if !url.is_empty() {
                        return Some(url.to_owned());
                    }
                }
            }
        }
    }
    None
}

/// Local-first host-side pre-launch collision check for an SSH agent start.
///
/// Inspects local trusted repositories, their Git refs, and active claim
/// records first (without requiring a remote build farm or mutating any
/// `.git/config`), attaches remote push-time gating when `probe.hook_binary`
/// is present, and emits a visible notice whenever remote hooks are absent.
fn ssh_prelaunch_collision_check(
    host: &str,
    dir: &str,
    probe: Option<&ssh::RemoteCollisionProbe>,
    unattended: bool,
    run: Option<&RunMember>,
) -> SshPrelaunchOutcome {
    let local_repos: Vec<PathBuf> = crate::repository_trust::list_trusted_repositories()
        .unwrap_or_default()
        .into_iter()
        .map(|entry| PathBuf::from(entry.path))
        .filter(|path| path.is_dir())
        .collect();
    ssh_prelaunch_check_against_repos(
        host,
        dir,
        probe,
        &local_repos,
        unattended,
        run.map(|r| &r.siblings),
        run.map(|r| r.prompt.as_str()),
    )
}

/// Pure local-first SSH pre-launch collision check against an explicit list of
/// local repository roots. Exposed for offline tests and benchmarks.
pub fn ssh_prelaunch_check_against_repos(
    host: &str,
    dir: &str,
    probe: Option<&ssh::RemoteCollisionProbe>,
    local_repos: &[PathBuf],
    unattended: bool,
    run_siblings: Option<&RunSiblings>,
    prompt: Option<&str>,
) -> SshPrelaunchOutcome {
    use crate::insights::claims;

    let mut outcome = SshPrelaunchOutcome::default();
    let remote_hook = probe.and_then(|p| p.hook_binary.clone());
    if remote_hook.is_none() {
        outcome.notices.push(format!(
            "Remote host '{host}' does not have waylode-hook installed; remote pre-edit and pre-push collision hooks are unavailable (local-first pre-launch check ran)."
        ));
    }
    outcome.remote_hook = remote_hook;

    let remote_origin_norm = probe
        .and_then(|p| p.origin_url.as_deref())
        .map(normalize_git_remote_url);
    let remote_branch = probe.and_then(|p| p.branch.as_deref());
    let remote_dir_name = Path::new(dir.trim_end_matches('/'))
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_ascii_lowercase);

    let now = claims::now_ms();
    let mut collisions: Vec<String> = Vec::new();
    let mut seen_repos: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();

    for repo in local_repos {
        if !repo.is_dir() {
            continue;
        }
        let canon = repo.canonicalize().unwrap_or_else(|_| repo.clone());
        if !seen_repos.insert(canon.clone()) {
            continue;
        }
        let local_origin_norm =
            read_local_origin_url_fs(&canon).map(|u| normalize_git_remote_url(&u));
        let local_dir_name = canon
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_ascii_lowercase);

        let repo_matches = match (&remote_origin_norm, &local_origin_norm) {
            (Some(r), Some(l)) => r == l,
            _ => remote_dir_name
                .as_deref()
                .zip(local_dir_name.as_deref())
                .is_some_and(|(r, l)| r == l),
        };
        if !repo_matches {
            continue;
        }

        let Ok(read) = claims::read_unified(&canon, now) else {
            continue;
        };
        if read.untrusted || read.rows.is_empty() {
            continue;
        }

        for claim in &read.rows {
            if run_siblings.is_some_and(|siblings| siblings.holds(&claim.worktree, None)) {
                continue;
            }
            let claim_branch = read_local_branch_fs(Path::new(&claim.worktree));
            let branch_matches = remote_branch
                .zip(claim_branch.as_deref())
                .is_some_and(|(rb, lb)| rb == lb);
            let dirty_matches = probe.is_some_and(|p| {
                p.dirty_files
                    .iter()
                    .any(|f| claims::normalize_rel(f).unwrap_or_else(|_| f.clone()) == claim.path)
            });
            let prompt_matches = prompt.is_some_and(|text| text.contains(&claim.path));

            let holder = match (&claim.run_id, &claim.session_id) {
                (Some(run), _) => format!("run {run}"),
                (None, Some(session)) => format!("session {session}"),
                (None, None) => claim.worktree.clone(),
            };
            let detail = if branch_matches {
                format!(
                    "{} (branch '{}', held by {holder})",
                    claim.path,
                    remote_branch.unwrap_or_default()
                )
            } else if dirty_matches || prompt_matches {
                format!("{} (held by {holder})", claim.path)
            } else {
                format!("{} (active local claim by {holder})", claim.path)
            };
            if !collisions.contains(&detail) {
                collisions.push(detail);
            }
        }
    }

    if !collisions.is_empty() {
        let summary = format!(
            "Pre-launch collision warning for ssh '{host}:{dir}': active local claims overlap {}",
            collisions.join(", ")
        );
        if unattended {
            outcome.refusal = Some(summary);
        } else {
            outcome.notices.push(summary);
        }
    }

    outcome
}

/// A resumed conversation's earlier turns, from Claude Code's transcript.
///
/// Refuses a local resume whose transcript was saved for another directory:
/// Claude Code resumes a conversation only from where it was saved, so the
/// agent would start without it and the thread would quietly be a new one.
fn earlier_turns(
    request: &StartRequest,
    target: &MaviTarget,
) -> Result<history::History, CommandError> {
    let Some(id) = request
        .resume
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(history::History::default());
    };
    let id = id.to_ascii_lowercase();
    match target {
        MaviTarget::Local { root } => {
            let root = Path::new(root);
            let found = history::check(root, &id);
            match found.state {
                history::MaviTranscriptState::Found => {
                    Ok(history::load(root, &id)
                        .unwrap_or_else(|reason| history::unavailable(&reason)))
                }
                history::MaviTranscriptState::Elsewhere => {
                    Err(CommandError::plain(found.reason.unwrap_or_else(|| {
                        "This conversation belongs to another directory.".into()
                    })))
                }
                _ => Ok(history::unavailable(
                    found
                        .reason
                        .as_deref()
                        .unwrap_or("The transcript could not be found."),
                )),
            }
        }
        MaviTarget::Ssh {
            host,
            dir,
            runner_id,
        } => match history::load_remote(host, runner_id.as_deref(), dir, &id) {
            Ok(history::RemoteLoad::Loaded(history)) => Ok(history),
            Ok(history::RemoteLoad::Elsewhere) => Err(CommandError::plain(REMOTE_ELSEWHERE)),
            Ok(history::RemoteLoad::Absent) => Ok(history::unavailable(REMOTE_ABSENT)),
            Err(reason) => Ok(history::unavailable(&reason)),
        },
    }
}

/// Delivers a thread's events to the page, and tells the delegations that a
/// thread changed: they follow their threads by it.
fn tauri_emit(app: tauri::AppHandle, state: &MaviState) -> session::Emit {
    use tauri::Emitter;
    let page: session::Emit = Arc::new(move |name, payload| {
        let _ = app.emit(name, payload);
    });
    delegate::watching(state, page)
}

/// Starts a Mavi thread's agent.
#[tauri::command(async)]
pub async fn cmd_mavi_start(
    app: tauri::AppHandle,
    state: tauri::State<'_, MaviState>,
    workbench: tauri::State<'_, crate::workbench::WorkbenchState>,
    request: StartRequest,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    let mut request = request;
    if request.backend == MaviBackend::Manvi {
        request.manvi = Some(manvi::ManviHost::of(workbench.inner().clone()));
    }
    delegate::attach(&app, &state);
    let emit = tauri_emit(app, &state);
    off_thread(move || person_starts(&state, request, emit, None, None)).await
}

/// Whether the new-thread form can offer Manvi, and the model it would run on.
/// With the setting off it looks at nothing and starts nothing.
#[tauri::command(async)]
pub async fn cmd_mavi_manvi_status(
    workbench: tauri::State<'_, crate::workbench::WorkbenchState>,
) -> Result<manvi::MaviManviStatus, IpcError> {
    let workbench = workbench.inner().clone();
    off_thread(move || Ok(manvi::status(&workbench))).await
}

/// Sends one user turn; returns the sequence number of its timeline line.
#[tauri::command(async)]
pub async fn cmd_mavi_send(
    state: tauri::State<'_, MaviState>,
    id: String,
    text: String,
    attachments: Option<Vec<MaviAttachmentInput>>,
) -> Result<u64, IpcError> {
    let state = state.inner().clone();
    let attachments = attachments.unwrap_or_default();
    off_thread(move || person_sends_turn(&state, &id, &text, &attachments)).await
}

/// Steers an in-flight turn on a backend that accepts mid-turn input (Codex).
#[tauri::command(async)]
pub async fn cmd_mavi_steer(
    state: tauri::State<'_, MaviState>,
    id: String,
    text: String,
    attachments: Option<Vec<MaviAttachmentInput>>,
) -> Result<u64, IpcError> {
    let state = state.inner().clone();
    let attachments = attachments.unwrap_or_default();
    off_thread(move || {
        let session = state.get(&id)?;
        Ok(session.steer(&text, &attachments)?)
    })
    .await
}

/// The person sends a turn to session `id`.
fn person_sends_turn(
    state: &MaviState,
    id: &str,
    text: &str,
    attachments: &[MaviAttachmentInput],
) -> Result<u64, CommandError> {
    let session = state.get(id)?;
    let thread = session.ties.thread_key.as_deref();
    // Results of delegated threads wait while the person sends.
    let sending = state.delegates.person_sends(thread);
    // It goes with what the person sends and is never a turn by itself. A slash
    // command takes what follows it as its own.
    let held = state.delegates.held_note(thread).filter(|(note, _)| {
        (!text.trim().is_empty() || !attachments.is_empty())
            && !text.trim_start().starts_with('/')
            && text.len() + note.len() + 2 <= wire::MAX_TEXT_BYTES
    });
    let aside = held.as_ref().map(|(note, _)| note.as_str());
    let sent = session.send_with_aside(text, attachments, aside)?;
    sending.accepted();
    if let Some((_, told)) = held {
        state.delegates.told(&told);
    }
    Ok(sent)
}

/// Opens the native multi-file picker and inspects the selected files/folders.
#[tauri::command(async)]
pub async fn cmd_mavi_pick_files(
    default_dir: Option<String>,
) -> Result<Vec<MaviAttachmentInfo>, IpcError> {
    let mut dialog = rfd::AsyncFileDialog::new().set_title("Attach files");
    if let Some(dir) = default_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !dir.chars().any(char::is_control) {
            let path = Path::new(dir);
            if path.is_dir() {
                dialog = dialog.set_directory(path);
            }
        }
    }
    let Some(handles) = dialog.pick_files().await else {
        return Ok(Vec::new());
    };
    let paths: Vec<String> = handles
        .into_iter()
        .map(|h| h.path().to_string_lossy().into_owned())
        .collect();
    off_thread(move || Ok(wire::inspect_attachment_paths(paths)?)).await
}

/// Inspects local paths and returns attachment metadata (with bounded base64
/// preview data URLs for valid images <= 5 MiB).
#[tauri::command(async)]
pub async fn cmd_mavi_inspect_attachments(
    paths: Vec<String>,
) -> Result<Vec<MaviAttachmentInfo>, IpcError> {
    off_thread(move || Ok(wire::inspect_attachment_paths(paths)?)).await
}

/// Answers one permission request with `allow`, `allow_session`, or `deny`.
#[tauri::command(async)]
pub async fn cmd_mavi_answer(
    state: tauri::State<'_, MaviState>,
    id: String,
    request_id: String,
    ask: Option<u64>,
    decision: String,
    message: Option<String>,
) -> Result<(), IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let decision = session::AnswerDecision::parse(&decision)
            .ok_or_else(|| CommandError::plain("Answer allow, allow_session, or deny."))?;
        if message
            .as_ref()
            .is_some_and(|m| m.len() > wire::MAX_TEXT_BYTES)
        {
            return Err(CommandError::plain("The note is too long."));
        }
        let ask = ask.ok_or_else(|| {
            CommandError::plain(
                "That answer names no particular request, so nothing was answered. Reload the window and answer from the card.",
            )
        })?;
        Ok(state
            .get(&id)?
            .answer_asked(&request_id, ask, decision, message.as_deref())?)
    })
    .await
}

/// Revokes one active session allowlist rule on a live Mavi thread.
#[tauri::command(async)]
pub async fn cmd_mavi_revoke_rule(
    state: tauri::State<'_, MaviState>,
    id: String,
    rule_id: String,
) -> Result<Vec<allowlist::SessionRule>, IpcError> {
    let state = state.inner().clone();
    off_thread(move || Ok(state.get(&id)?.revoke_rule(&rule_id))).await
}

/// Clears all active session allowlist rules on a live Mavi thread.
#[tauri::command(async)]
pub async fn cmd_mavi_clear_rules(
    state: tauri::State<'_, MaviState>,
    id: String,
) -> Result<Vec<allowlist::SessionRule>, IpcError> {
    let state = state.inner().clone();
    off_thread(move || Ok(state.get(&id)?.clear_rules())).await
}

/// Interrupts the running turn.
#[tauri::command(async)]
pub async fn cmd_mavi_interrupt(
    state: tauri::State<'_, MaviState>,
    id: String,
) -> Result<(), IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let session = state.get(&id)?;
        session.interrupt()?;
        // The person stopped this thread: what its delegated threads return
        // does not start it again.
        state
            .delegates
            .person_interrupted(session.ties.thread_key.as_deref());
        Ok(())
    })
    .await
}

/// Has a thread that hit its usage limit continue by itself once the limit has
/// reset. This once: whether every thread does is a setting.
#[tauri::command(async)]
pub async fn cmd_mavi_schedule_resume(
    state: tauri::State<'_, MaviState>,
    id: String,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    off_thread(move || Ok(state.get(&id)?.schedule_resume()?)).await
}

/// Calls off the turn a thread would send itself after its usage limit.
#[tauri::command(async)]
pub async fn cmd_mavi_cancel_resume(
    state: tauri::State<'_, MaviState>,
    id: String,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    off_thread(move || Ok(state.get(&id)?.cancel_resume())).await
}

/// Changes a running thread's permission mode live over the control stream.
#[tauri::command(async)]
pub async fn cmd_mavi_set_mode(
    state: tauri::State<'_, MaviState>,
    id: String,
    mode: String,
    acknowledged: Option<bool>,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    off_thread(move || person_sets_mode(&state, &id, &mode, acknowledged.unwrap_or(false))).await
}

/// The person changes the mode of session `id`. Threads it delegated that would
/// then be allowed more than it is go down with it.
fn person_sets_mode(
    state: &MaviState,
    id: &str,
    mode: &str,
    acknowledged: bool,
) -> Result<MaviSummary, CommandError> {
    let mode = mode.trim().to_owned();
    let session = state.get(id)?;
    check_mode_for(&session.target, &mode)?;
    if session.commands_unchecked() && !SSH_MODES.contains(&mode.as_str()) {
        return Err(CommandError::plain(UNCHECKED_SWITCH_REFUSAL));
    }
    refuse_delegate_bypass(session.ties.parent_key.as_deref(), &mode)?;
    // Read only for bypass, so a policy that cannot be read never stops a
    // thread from being moved to a tighter mode.
    if mode == "bypass" {
        let policy = crate::isolation::effective::effective_isolation_policy()?;
        refuse_live_bypass(&mode, policy.posture)?;
    }
    let wire_mode =
        crate::workbench::terminal_command::claude_control_permission_mode(&mode, acknowledged)?;
    // One the agent confirms after this gave up is seen by the thread that
    // watches the delegations.
    let now = session.set_mode_acknowledged(mode, wire_mode, acknowledged)?;
    delegate::parent_mode_changed(state, id);
    Ok(now)
}

/// Changes a running Claude Code thread's model live over the control stream,
/// from its next request on. No model is the agent's own default.
#[tauri::command(async)]
pub async fn cmd_mavi_set_model(
    state: tauri::State<'_, MaviState>,
    id: String,
    model: Option<String>,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let model = model.map(|m| m.trim().to_owned()).filter(|m| !m.is_empty());
        if let Some(m) = model.as_deref() {
            crate::workbench::terminal_command::validate_model_id("model", m)?;
        }
        Ok(state.get(&id)?.set_model(model)?)
    })
    .await
}

/// Changes a running Claude Code thread's reasoning effort live over the
/// control stream (`apply_flag_settings`), from its next request on. `None`
/// resets to the agent's own default.
#[tauri::command(async)]
pub async fn cmd_mavi_set_effort(
    state: tauri::State<'_, MaviState>,
    id: String,
    effort: Option<String>,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let effort = effort
            .map(|e| e.trim().to_owned())
            .filter(|e| !e.is_empty());
        if let Some(e) = effort.as_deref() {
            let levels = crate::workbench::terminal_command::EFFORT_LEVELS;
            if !levels.contains(&e) {
                return Err(CommandError::plain(format!(
                    "{e:?} is not an effort level ({}).",
                    levels.join(", ")
                )));
            }
        }
        Ok(state.get(&id)?.set_effort(effort)?)
    })
    .await
}

/// Ends a thread's agent.
#[tauri::command(async)]
pub async fn cmd_mavi_stop(state: tauri::State<'_, MaviState>, id: String) -> Result<(), IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let session = state.get(&id)?;
        delegate::person_stops(&state, &id, session.ties.thread_key.as_deref());
        session.stop();
        Ok(())
    })
    .await
}

/// Triggers a fresh reconnect attempt for an SSH thread parked in
/// `MaviPhase::Disconnected` (on OS wake, network return, or manual click).
#[tauri::command(async)]
pub async fn cmd_mavi_reconnect(
    state: tauri::State<'_, MaviState>,
    id: String,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    off_thread(move || Ok(state.get(&id)?.reconnect()?)).await
}

/// Every thread this window's host knows, live or ended.
#[tauri::command(async)]
pub async fn cmd_mavi_list(
    state: tauri::State<'_, MaviState>,
) -> Result<Vec<MaviSummary>, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let mut all: Vec<MaviSummary> = state.all().iter().map(|s| s.summary()).collect();
        all.sort_by_key(|s| std::cmp::Reverse(s.started_at_ms));
        Ok(all)
    })
    .await
}

#[derive(Serialize)]
pub struct MaviReplay {
    entries: Vec<session::MaviEntry>,
    next_seq: u64,
    summary: MaviSummary,
}

/// The kept timeline lines after `after`, for a page that mounts or reloads
/// while a thread runs.
#[tauri::command(async)]
pub async fn cmd_mavi_events(
    state: tauri::State<'_, MaviState>,
    id: String,
    after: u64,
) -> Result<MaviReplay, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let session = state.get(&id)?;
        let (entries, next_seq) = session.replay(after);
        Ok(MaviReplay {
            entries,
            next_seq,
            summary: session.summary(),
        })
    })
    .await
}

#[derive(Serialize)]
pub struct MaviFileDiff {
    patch: String,
    truncated: bool,
}

/// One file's patch against `HEAD` in a thread's worktree, local or remote.
#[tauri::command(async)]
pub async fn cmd_mavi_file_diff(
    state: tauri::State<'_, MaviState>,
    id: String,
    path: String,
) -> Result<MaviFileDiff, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let session = state.get(&id)?;
        match &session.target {
            MaviTarget::Local { root } => {
                let root = PathBuf::from(root);
                let path = relative_to(&root, &path);
                let (patch, truncated) = worktree::file_diff(&root, &path)?;
                Ok(MaviFileDiff { patch, truncated })
            }
            MaviTarget::Ssh {
                host,
                dir,
                runner_id,
            } => {
                // Inside the thread's repository only: relative to its top
                // level, or absolute and checked on the host to lie inside it,
                // so a diff request cannot read another file there.
                if !ssh::valid_remote_path(&path) {
                    return Err(CommandError::plain(
                        "That path is not inside the remote repository.",
                    ));
                }
                let (ok, bytes, truncated) = ssh::run_remote(
                    host,
                    runner_id.as_deref(),
                    &ssh::remote_diff_command(dir, &path),
                    Duration::from_secs(30),
                    worktree::MAX_DIFF_BYTES,
                )?;
                if !ok && bytes.is_empty() {
                    return Err(CommandError::plain(
                        "Couldn't read that file's diff from the host.",
                    ));
                }
                let patch = crate::ledger::redact::vendor_text(&String::from_utf8_lossy(&bytes));
                Ok(MaviFileDiff { patch, truncated })
            }
        }
    })
    .await
}

/// A path the page holds (absolute, from a tool call, or relative, from the
/// turn's fingerprint) as a path relative to the worktree root.
fn relative_to(root: &Path, path: &str) -> String {
    worktree::relative_text(&root.to_string_lossy(), path).unwrap_or_else(|| path.to_owned())
}

/// Which saved transcript to read, and where.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct HistoryRequest {
    pub conversation_id: String,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub dir: Option<String>,
    #[serde(default)]
    pub runner_id: Option<String>,
}

/// Whether a stopped thread's transcript could be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MaviHistoryStatus {
    Found,
    /// Saved for another directory: a resume would refuse it, so viewing does.
    Elsewhere,
    Absent,
    /// It could not be looked for or read; `reason` says why.
    Unavailable,
}

/// A stopped thread's earlier turns, as timeline lines.
#[derive(Debug, Clone, Serialize)]
pub struct MaviHistory {
    pub status: MaviHistoryStatus,
    pub lines: Vec<String>,
    pub turns: u32,
    pub truncated: bool,
    pub reason: Option<String>,
}

impl MaviHistory {
    fn found(history: history::History) -> Self {
        let mut lines = history.lines;
        // The marker says Mavi takes over from here; nothing does while the
        // thread is only being read.
        if lines
            .last()
            .is_some_and(|line| line.contains("\"type\":\"mavi_history_end\""))
        {
            lines.pop();
        }
        Self {
            status: MaviHistoryStatus::Found,
            lines,
            turns: history.turns,
            truncated: history.truncated,
            reason: None,
        }
    }

    fn without_lines(status: MaviHistoryStatus, reason: Option<String>) -> Self {
        Self {
            status,
            lines: Vec::new(),
            turns: 0,
            truncated: false,
            reason,
        }
    }
}

fn load_history(request: HistoryRequest) -> Result<MaviHistory, CommandError> {
    let id = request.conversation_id.trim().to_ascii_lowercase();
    if !ssh::is_uuid(&id) {
        return Err(CommandError::plain("A conversation id is a UUID."));
    }
    match (&request.repo_path, &request.host) {
        (Some(repo_path), None) => {
            let root = worktree_root(repo_path)?;
            // The spelling the agent ran in, which its transcript is filed under.
            let root = crate::engine::process::plain_path_text(&root.to_string_lossy());
            let root = Path::new(&root);
            let found = history::check(root, &id);
            let status = match found.state {
                history::MaviTranscriptState::Found => {
                    return Ok(history::load(root, &id).map_or_else(
                        |reason| {
                            MaviHistory::without_lines(MaviHistoryStatus::Unavailable, Some(reason))
                        },
                        MaviHistory::found,
                    ))
                }
                history::MaviTranscriptState::Elsewhere => MaviHistoryStatus::Elsewhere,
                history::MaviTranscriptState::Absent => MaviHistoryStatus::Absent,
                history::MaviTranscriptState::Unknown => MaviHistoryStatus::Unavailable,
            };
            Ok(MaviHistory::without_lines(status, found.reason))
        }
        (None, Some(host)) => {
            let dir = request.dir.as_deref().unwrap_or("~").trim();
            if !ssh::valid_host(host) {
                return Err(CommandError::plain(
                    "That is not a host name ssh accepts here.",
                ));
            }
            if !ssh::valid_remote_dir(dir) {
                return Err(CommandError::plain(
                    "Give the remote directory as an absolute or ~/ path.",
                ));
            }
            Ok(
                match history::load_remote(host, request.runner_id.as_deref(), dir, &id) {
                    Ok(history::RemoteLoad::Loaded(history)) => MaviHistory::found(history),
                    Ok(history::RemoteLoad::Elsewhere) => MaviHistory::without_lines(
                        MaviHistoryStatus::Elsewhere,
                        Some(REMOTE_ELSEWHERE.into()),
                    ),
                    Ok(history::RemoteLoad::Absent) => MaviHistory::without_lines(
                        MaviHistoryStatus::Absent,
                        Some(REMOTE_ABSENT.into()),
                    ),
                    Err(reason) => {
                        MaviHistory::without_lines(MaviHistoryStatus::Unavailable, Some(reason))
                    }
                },
            )
        }
        _ => Err(CommandError::plain(
            "Choose this computer or an ssh host, not both.",
        )),
    }
}

/// A stopped thread's earlier turns, read from Claude Code's saved transcript
/// without starting an agent.
///
/// Not gated on repository trust, as [`cmd_mavi_conversation_check`] is not:
/// it runs nothing in the repository (no agent, no git) and reads only Claude
/// Code's own files, each line redacted as a live one is.
#[tauri::command(async)]
pub async fn cmd_mavi_history(request: HistoryRequest) -> Result<MaviHistory, IpcError> {
    off_thread(move || load_history(request)).await
}

/// Looks for words in the saved messages of local Claude Code threads. Reads
/// only what [`cmd_mavi_history`] reads, and like it is not gated on repository
/// trust: no agent and no git runs, and nothing is written.
#[tauri::command(async)]
pub async fn cmd_mavi_search_messages(
    state: tauri::State<'_, MaviState>,
    request: message_search::MessageSearchRequest,
) -> Result<message_search::MaviMessageSearch, IpcError> {
    let state = state.inner().clone();
    off_thread(move || message_search::search(request, &state.searches)).await
}

/// Whether a conversation can be resumed in `repo_path`: its transcript is
/// saved for that checkout, for another directory, or not at all. Asked before
/// a terminal tab is ended to move its conversation here.
#[tauri::command(async)]
pub async fn cmd_mavi_conversation_check(
    repo_path: String,
    conversation_id: String,
) -> Result<history::MaviConversationCheck, IpcError> {
    off_thread(move || {
        if !ssh::is_uuid(conversation_id.trim()) {
            return Err(CommandError::plain("A conversation id is a UUID."));
        }
        let root = worktree_root(&repo_path)?;
        Ok(history::check(
            &root,
            &conversation_id.trim().to_ascii_lowercase(),
        ))
    })
    .await
}

/// The Claude Code commands and skills kept in the checkout at `repo_path`,
/// for the composer's `/` menu, and those in the home folder's `.claude` once
/// the person turned that on ([`crate::tool_config::mavi_user_commands`]).
///
/// Not gated on repository trust, as [`cmd_mavi_history`] is not: it runs
/// nothing in the repository and only reads the names and descriptions.
#[tauri::command(async)]
pub async fn cmd_mavi_list_commands(
    repo_path: String,
) -> Result<Vec<commands::MaviProjectCommand>, IpcError> {
    off_thread(move || {
        let root = worktree_root(&repo_path)?;
        let home = if crate::tool_config::mavi_user_commands() {
            commands::home_dir()
        } else {
            None
        };
        Ok(commands::list(&root, home.as_deref()))
    })
    .await
}

/// Reconnects one MCP server of a running Claude Code thread, or reloads its
/// plugins, over its control channel. Both start programs, so this is off
/// until the person turns it on ([`crate::tool_config::mavi_mcp_actions`]).
#[tauri::command(async)]
pub async fn cmd_mavi_mcp_action(
    state: tauri::State<'_, MaviState>,
    id: String,
    action: String,
    server_name: Option<String>,
) -> Result<session::MaviMcpActionResult, IpcError> {
    let state = state.inner().clone();
    off_thread(move || mcp_action(&state, &id, &action, server_name)).await
}

/// Asks the person, in a dialog of the system and not of the page, whether an
/// imported MCP server may run in their agents. It names the whole command.
fn confirm_imported_server(name: &str) -> Result<bool, CommandError> {
    let saved = crate::workspace::importers::saved_mcp_servers().map_err(CommandError::plain)?;
    let server = saved
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| {
            CommandError::plain(format!("No imported MCP server named '{name}' is stored."))
        })?;
    let words: Vec<String> = std::iter::once(&server.command)
        .chain(&server.args)
        .map(|word| crate::tool_config::format_launcher_arg_for_prompt(word))
        .collect();
    Ok(crate::desktop::confirm::native(
        "Enable an imported MCP server?",
        &format!(
            "New local Claude Code threads will run “{}”, imported from {}:\n\n{}\n\nOnly continue if you trust this command.",
            server.name,
            server.source,
            words.join(" ")
        ),
    ))
}

fn mcp_action(
    state: &MaviState,
    id: &str,
    action: &str,
    server_name: Option<String>,
) -> Result<session::MaviMcpActionResult, CommandError> {
    if !crate::tool_config::mavi_mcp_actions() {
        return Err(CommandError::plain(
            "Reconnecting MCP servers and reloading plugins is off. Turn it on in Settings → Agents.",
        ));
    }
    let session = state.get(id)?;
    // A repository can declare servers and plugins of its own, and its trust
    // may have been withdrawn since the thread started.
    if let MaviTarget::Local { root } = session.summary().target {
        crate::repository_trust::require(Path::new(&root))?;
    }
    match action.trim() {
        "enable_imported" | "disable_imported" => {
            let enable = action.trim() == "enable_imported";
            let name = server_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CommandError::plain("An imported MCP server name is required."))?;
            // From here on Claude Code starts the server's command by itself.
            if enable && !confirm_imported_server(name)? {
                return Err(CommandError::plain(format!(
                    "“{name}” was not enabled: the change was not confirmed."
                )));
            }
            crate::workspace::importers::set_saved_mcp_server_enabled(name, enable)
                .map_err(CommandError::plain)?;
            let verb = if enable { "Enabled" } else { "Disabled" };
            return Ok(session::MaviMcpActionResult {
                ok: true,
                requires_restart: true,
                message: format!(
                    "{verb} imported MCP server “{name}”. Restart the agent to apply."
                ),
            });
        }
        _ => {}
    }
    let action = session::McpAction::parse(action).map_err(CommandError::plain)?;
    session
        .mcp_action(action, server_name)
        .map_err(CommandError::plain)
}

/// What the MCP panel shows beside the agent's own report: the servers the
/// checkout at `repo_path` declares (none is started or approved here), and
/// whether the panel's actions are on. An SSH thread has no local checkout.
#[tauri::command(async)]
pub async fn cmd_mavi_mcp_context(
    repo_path: Option<String>,
) -> Result<mcp::MaviMcpContext, IpcError> {
    off_thread(move || {
        let workspace_servers = match repo_path {
            Some(path) => mcp::declared_servers(&worktree_root(&path)?),
            None => Vec::new(),
        };
        Ok(mcp::MaviMcpContext {
            actions_allowed: crate::tool_config::mavi_mcp_actions(),
            workspace_servers,
            imported_servers: mcp::imported_servers_from_config(),
        })
    })
    .await
}

/// The concrete hosts in `~/.ssh/config`.
#[tauri::command(async)]
pub async fn cmd_mavi_ssh_hosts() -> Result<Vec<String>, IpcError> {
    off_thread(move || Ok(ssh::list_hosts())).await
}

/// Whether Mavi can run in `dir` on `host`, as a typed answer.
#[tauri::command(async)]
pub async fn cmd_mavi_ssh_probe(
    host: String,
    dir: String,
    runner_id: Option<String>,
    backend: Option<MaviBackend>,
    launcher_id: Option<String>,
) -> Result<ssh::MaviProbe, IpcError> {
    off_thread(move || {
        let backend = backend.unwrap_or(MaviBackend::Claude);
        // Said here too, before a message is written for a start that is refused.
        let agent = if matches!(backend, MaviBackend::Codex | MaviBackend::Acp)
            && !crate::tool_config::mavi_remote_agents()
        {
            Err(REMOTE_AGENTS_OFF.to_owned())
        } else {
            ssh::AgentProgram::of(backend, launcher_id.as_deref())
        };
        Ok(ssh::probe(&host, &dir, runner_id.as_deref(), agent))
    })
    .await
}

/// Lists the names of the files below a folder of an ssh host, never what is in
/// one: the new-thread form asks before there is a thread.
#[tauri::command(async)]
pub async fn cmd_mavi_list_remote_files(
    host: String,
    dir: String,
    runner_id: Option<String>,
) -> Result<ssh::MaviRemoteFileList, IpcError> {
    off_thread(move || {
        require_remote_files()?;
        Ok(ssh::list_remote_files(&host, runner_id.as_deref(), &dir)?)
    })
    .await
}

/// Reads a bounded preview of one file below the folder of thread `id`. The host
/// and the folder are the thread's own, never the page's.
#[tauri::command(async)]
pub async fn cmd_mavi_read_remote_file(
    state: tauri::State<'_, MaviState>,
    id: String,
    path: String,
) -> Result<ssh::MaviRemoteFilePreview, IpcError> {
    let state = state.inner().clone();
    off_thread(move || read_thread_file(&state, &id, &path)).await
}

fn read_thread_file(
    state: &MaviState,
    id: &str,
    path: &str,
) -> Result<ssh::MaviRemoteFilePreview, CommandError> {
    require_remote_files()?;
    let session = state.get(id)?;
    let MaviTarget::Ssh {
        host,
        dir,
        runner_id,
    } = &session.target
    else {
        return Err(CommandError::plain("That chat is not on an ssh host."));
    };
    Ok(ssh::read_remote_file(
        host,
        runner_id.as_deref(),
        dir,
        path,
    )?)
}

/// Summarizes a Mavi thread's session work with a small model.
#[tauri::command(async)]
pub async fn cmd_mavi_summarize(
    state: State<'_, MaviState>,
    workbench: State<'_, crate::workbench::WorkbenchState>,
    request: summary::SummarizeRequest,
) -> Result<summary::MaviWorkSummary, IpcError> {
    let state = state.inner().clone();
    let workbench = workbench.inner().clone();
    off_thread(move || summary::summarize(&state, &workbench, request)).await
}

/// The conversations Claude Code and Codex saved for a checkout, from the index
/// ([`transcript_index`]), read into it first when `refresh` is set.
///
/// Refused unless the person turned the index on. Not gated on repository
/// trust, as [`cmd_mavi_history`] is not: no agent and no git runs, and the
/// transcripts are only read.
#[tauri::command(async)]
pub async fn cmd_mavi_discover_sessions(
    request: transcript_index::MaviDiscoverSessionsRequest,
) -> Result<transcript_index::MaviDiscoveredSessions, IpcError> {
    off_thread(move || transcript_index::discover_sessions(request).map_err(CommandError::plain))
        .await
}

/// Looks for words in the index of [`cmd_mavi_discover_sessions`]. Reads no
/// transcript, and is refused unless the person turned the index on.
#[tauri::command(async)]
pub async fn cmd_mavi_search_sessions(
    request: transcript_index::MaviSearchSessionsRequest,
) -> Result<Vec<transcript_index::MaviSessionSearchHit>, IpcError> {
    off_thread(move || transcript_index::search_sessions(request).map_err(CommandError::plain))
        .await
}

/// Deletes that index, whether or not it is on. Answers whether there was one.
#[tauri::command(async)]
pub async fn cmd_mavi_delete_session_index() -> Result<bool, IpcError> {
    off_thread(|| transcript_index::delete_index().map_err(CommandError::plain)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(mode: &str, acknowledged: bool) -> StartRequest {
        StartRequest {
            repo_path: None,
            host: None,
            dir: None,
            runner_id: None,
            signin_account: None,
            mode: mode.into(),
            acknowledged,
            model: None,
            effort: None,
            resume: None,
            thread_key: None,
            backend: MaviBackend::Claude,
            launcher_id: None,
            worktree_edits: false,
            one_of_many: false,
            parent_key: None,
            manvi_target: None,
            manvi: None,
            run: None,
        }
    }

    /// Every Claude Code thread can be switched into Plan only while it runs.
    #[test]
    fn every_claude_thread_starts_with_the_plan_classifier_off() {
        let mut remote = request("edit", false);
        remote.host = Some("devbox".into());
        for start in [
            request("inspect", false),
            request("ask", false),
            request("auto_review", false),
            remote,
        ] {
            let args = claude_args(&start).unwrap();
            let at: Vec<usize> = (0..args.len())
                .filter(|&i| args[i] == "--settings")
                .collect();
            assert_eq!(at.len(), 1, "{args:?}");
            let settings: serde_json::Value = serde_json::from_str(&args[at[0] + 1]).unwrap();
            assert_eq!(settings["useAutoModeDuringPlan"], false, "{args:?}");
        }
    }

    #[test]
    fn a_local_chat_gets_the_collision_guard_and_a_remote_one_or_a_race_does_not() {
        let hook = HookInjection::Inject("/opt/Waylode App/waylode-hook".into());
        let guarded = |request: &StartRequest, hook: &HookInjection| {
            let policy = request.collision_policy(false);
            with_collision_guard(policy, claude_args(request).unwrap(), hook).unwrap()
        };
        let settings = |args: &[String]| {
            args.iter()
                .position(|arg| arg == "--settings")
                .map(|at| args[at + 1].clone())
        };
        // Only the Plan only setting, which every local or remote chat carries.
        let unguarded = r#"{"useAutoModeDuringPlan":false}"#;
        let (args, notice) = guarded(&request("edit", false), &hook);
        let passed = settings(&args).expect("a local chat has settings");
        assert!(passed.contains("collision-guard"), "{passed}");
        assert!(passed.contains(crate::hooks::CHAT_THREAD), "{passed}");
        assert_eq!(notice, None);

        // Beside the command gate, not in its place.
        let HookInjection::Inject(binary) = &hook else {
            unreachable!("the hook above is a binary");
        };
        let gated =
            with_command_gate(claude_args(&request("edit", false)).unwrap(), Some(binary)).unwrap();
        let (args, _) = with_collision_guard(CollisionPolicy::Interactive, gated, &hook).unwrap();
        assert_eq!(args.iter().filter(|arg| *arg == "--settings").count(), 1);
        let passed = settings(&args).unwrap();
        assert!(passed.contains("command-gate"), "{passed}");
        assert!(passed.contains("collision-guard"), "{passed}");

        let mut remote = request("edit", false);
        remote.host = Some("devbox".into());
        let mut candidate = request("preapproved", false);
        candidate.one_of_many = true;
        for other in [remote, candidate] {
            let (args, notice) = guarded(&other, &hook);
            assert_eq!(settings(&args).as_deref(), Some(unguarded));
            assert_eq!(notice, None);
        }

        let missing = HookInjection::BinaryMissing("waylode-hook is not at /x".into());
        let (args, notice) = guarded(&request("edit", false), &missing);
        assert_eq!(settings(&args).as_deref(), Some(unguarded));
        assert!(notice.unwrap().contains("waylode-hook is not at /x"));
    }

    /// The start itself, not only the arguments it is built from: what the
    /// agent's process is given, and what the thread says without the hook.
    #[cfg(unix)]
    #[test]
    fn starting_a_chat_hands_the_agent_the_collision_guard_or_says_it_has_none() {
        use crate::isolation::policy::{IsolationPolicy, IsolationPosture};
        use std::os::unix::fs::PermissionsExt as _;
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let executable = |name: &str, body: String| {
            let path = root.join(name);
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let hook = root.join("waylode-hook");
        crate::test_support::write_hook_stand_in(&hook);
        let given = root.join("given");
        let agent = executable(
            "agent",
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{0}.part'\nmv '{0}.part' '{0}'\nsleep 20\n",
                given.display()
            ),
        );
        let native = IsolationPolicy {
            posture: IsolationPosture::Native,
            ..IsolationPolicy::default()
        };
        for (at, hook_path) in [hook, root.join("absent")].into_iter().enumerate() {
            let repo = root.join(format!("repo-{at}"));
            std::fs::create_dir_all(&repo).unwrap();
            let _env = crate::test_support::env::bind_env(&serial)
                .set("WAYLODE_CONFIG_DIR", root.join("config"))
                .set("WAYLODE_HOOK_PATH", &hook_path);
            crate::test_support::git_in(&repo, &["init", "-q"]);
            crate::test_support::trust_repo(&repo);
            let mut start = request("edit", false);
            start.repo_path = Some(repo.to_string_lossy().into_owned());
            let state = MaviState::default();
            let summary = state
                .start_with_options(
                    start,
                    Arc::new(|_, _| {}),
                    Some(agent.to_string_lossy().into_owned()),
                    Some(&native),
                )
                .unwrap();
            let limit = Duration::from_secs(20);
            assert!(crate::test_support::env::wait_until(limit, || given.exists()));
            let args = std::fs::read_to_string(&given).expect("the agent started");
            std::fs::remove_file(&given).unwrap();
            let (entries, _) = state.get(&summary.id).unwrap().replay(0);
            state.stop_session(&summary.id);
            let warned = entries.iter().any(|entry| {
                entry.line.contains("mavi_notice") && entry.line.contains("are not checked")
            });
            let present = at == 0;
            assert_eq!(
                args.contains("collision-guard chat-thread"),
                present,
                "{args}"
            );
            assert_eq!(warned, !present);
        }
    }

    /// Without the hook program nothing checks a command, so only a mode where
    /// a person approves the agent's steps starts, it says so, and it stays in
    /// such a mode.
    #[cfg(unix)]
    #[test]
    fn without_the_hook_program_only_watched_modes_start_and_the_thread_says_so() {
        use crate::isolation::policy::{IsolationPolicy, IsolationPosture};
        use std::os::unix::fs::PermissionsExt as _;
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("WAYLODE_CONFIG_DIR", root.join("config").to_str().unwrap())
            .remove("GITPULSE_HOOK_PATH")
            .set("WAYLODE_HOOK_PATH", root.join("absent"));
        let ran = root.join("ran");
        let agent = root.join("agent");
        std::fs::write(
            &agent,
            format!("#!/bin/sh\ntouch '{}'\nsleep 20\n", ran.display()),
        )
        .unwrap();
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
        let native = IsolationPolicy {
            posture: IsolationPosture::Native,
            ..IsolationPolicy::default()
        };
        let state = MaviState::default();
        let start = |mode: &str| {
            let repo = root.join(format!("repo-{mode}"));
            std::fs::create_dir_all(&repo).unwrap();
            crate::test_support::git_in(&repo, &["init", "-q"]);
            crate::test_support::trust_repo(&repo);
            let mut req = request(mode, mode == "bypass");
            req.repo_path = Some(repo.to_string_lossy().into_owned());
            state.start_with_options(
                req,
                Arc::new(|_, _| {}),
                Some(agent.to_string_lossy().into_owned()),
                Some(&native),
            )
        };

        for mode in ["auto_review", "preapproved", "bypass"] {
            let refusal = start(mode).expect_err(mode);
            let said = refusal.message();
            assert!(said.contains("This thread did not start"), "{mode}: {said}");
            assert!(said.contains("WAYLODE_HOOK_PATH"), "{mode}: {said}");
        }
        assert!(state.sessions.lock().unwrap().is_empty());
        assert!(!ran.exists(), "a refused agent ran");

        for mode in SSH_MODES {
            let summary = start(mode).expect(mode);
            let (entries, _) = state.get(&summary.id).unwrap().replay(0);
            assert!(
                entries
                    .iter()
                    .any(|entry| entry.line.contains("mavi_notice")
                        && entry.line.contains("Commands in this chat are not checked")),
                "{mode}"
            );
            for wider in ["auto_review", "preapproved", "bypass"] {
                let refusal = person_sets_mode(&state, &summary.id, wider, wider == "bypass")
                    .expect_err(wider);
                assert_eq!(refusal.message(), UNCHECKED_SWITCH_REFUSAL, "{wider}");
            }
            state.stop_session(&summary.id);
        }
    }

    /// Both lists say in which modes a person approves the agent's steps. A
    /// mode in one and not the other would ask nobody, or refuse someone who
    /// is there to answer.
    #[test]
    fn a_chat_mode_is_watched_exactly_when_a_remote_thread_may_use_it() {
        for mode in crate::workbench::terminal_command::PERMISSION_MODES {
            let sent = crate::workbench::terminal_command::claude_control_permission_mode(
                mode,
                mode == "bypass",
            )
            .unwrap();
            assert_eq!(
                crate::hooks::WATCHED_MODES.contains(&sent),
                SSH_MODES.contains(&mode),
                "{mode}"
            );
        }
    }

    #[test]
    fn only_a_uuid_thread_key_names_an_owner() {
        let key = "0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b";
        let mut req = request("ask", false);
        assert_eq!(owner_key_for(&req), None);
        req.thread_key = Some("t1795634163229abc".into());
        assert_eq!(owner_key_for(&req), None);
        req.thread_key = Some(key.into());
        assert_eq!(owner_key_for(&req), Some(format!("ext-mavi-{key}")));
        let parsed: StartRequest = serde_json::from_value(
            serde_json::json!({ "repoPath": "/r", "mode": "ask", "threadKey": key }),
        )
        .expect("threadKey is accepted");
        assert_eq!(parsed.thread_key.as_deref(), Some(key));
    }

    #[test]
    fn the_agent_never_inherits_a_terminal_callers_credentials() {
        // A GitPulse started from one of its own terminals carries that
        // terminal's id and token; the Mavi agent must see neither half, nor a
        // stale owner key from the environment GitPulse was started in.
        let command = command_for("claude", None);
        let removed: Vec<_> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        for name in [
            crate::terminal::TERMINAL_SESSION_ENV,
            crate::terminal::LEGACY_TERMINAL_SESSION_ENV,
            crate::terminal::orchestrate::SESSION_TOKEN_ENV,
            crate::terminal::orchestrate::LEGACY_SESSION_TOKEN_ENV,
            crate::alerts::bridge::SESSION_ENV,
            crate::alerts::bridge::LEGACY_SESSION_ENV,
            crate::terminal::orchestrate::ORCHESTRATE_CALLER_ENV,
            crate::terminal::orchestrate::LEGACY_ORCHESTRATE_CALLER_ENV,
        ] {
            assert!(
                removed.iter().any(|r| r == name),
                "{name} is inherited: {removed:?}"
            );
        }
    }

    #[test]
    fn the_agent_is_told_an_unanswered_question_is_not_consent() {
        let args = claude_args(&request("ask", false)).unwrap();
        let at = args
            .iter()
            .position(|a| a == "--append-system-prompt")
            .expect("the agent guidance is appended to the system prompt");
        assert_eq!(args[at + 1], wire::AGENT_GUIDANCE);
    }

    /// Whether the agent sends its permission requests to Waylode.
    fn asks_over_stdio(args: &[String]) -> bool {
        args.windows(2)
            .any(|pair| pair == ["--permission-prompt-tool", "stdio"])
    }

    #[test]
    fn the_mode_comes_from_the_shared_policy_table() {
        let args = claude_args(&request("ask", false)).unwrap();
        assert_eq!(&args[..2], ["--permission-mode", "manual"]);
        assert!(args
            .iter()
            .any(|a| a == "--allow-dangerously-skip-permissions"));
        assert!(asks_over_stdio(&args), "{args:?}");
        assert!(
            claude_args(&request("bypass", false)).is_err(),
            "bypass needs acknowledgement"
        );
        assert!(
            claude_args(&request("ask", true)).is_err(),
            "only bypass takes one"
        );
        assert!(claude_args(&request("yolo", false)).is_err());
        assert!(claude_args(&request("", false)).is_err());
        assert!(claude_args(&request("   ", false)).is_err());
        let trimmed = claude_args(&request(" ask ", false)).unwrap();
        assert_eq!(&trimmed[..2], ["--permission-mode", "manual"]);
    }

    #[test]
    fn a_delegated_claude_thread_has_no_way_into_bypass_and_no_edits_ahead() {
        let start = |mode: &str| {
            StartRequest::for_delegate(
                DelegateStart {
                    path: "/r".into(),
                    backend: MaviBackend::Claude,
                    launcher_id: None,
                    model: None,
                    mode: mode.into(),
                    child_key: "0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b".into(),
                    parent_key: "1f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b".into(),
                    resume: None,
                },
                &delegate::DelegateConsent::for_test(),
            )
        };
        for mode in ["inspect", "ask", "edit", "auto_review", "preapproved"] {
            let args = claude_args(&start(mode)).unwrap();
            assert!(!args.iter().any(|a| a == ALLOW_BYPASS_SWITCH), "{mode}");
            assert!(!args.iter().any(|a| a == "--allowedTools"), "{mode}");
            assert!(args.iter().any(|a| a == "--permission-prompt-tool"));
        }
        assert!(claude_args(&start("bypass")).is_err());
        // Nor by a switch while it runs, whoever makes it.
        assert!(refuse_delegate_bypass(Some("p"), " bypass ").is_err());
        assert!(refuse_delegate_bypass(Some("p"), "preapproved").is_ok());
        assert!(refuse_delegate_bypass(None, "bypass").is_ok());
        // The page cannot name a parent.
        assert!(serde_json::from_value::<StartRequest>(
            serde_json::json!({ "repoPath": "/r", "mode": "ask", "parentKey": "p" })
        )
        .is_err());
        assert!(serde_json::from_value::<StartRequest>(
            serde_json::json!({ "repoPath": "/r", "mode": "ask", "parent_key": "p" })
        )
        .is_err());
    }

    /// The delegation tools are named only to a thread they work for.
    #[test]
    fn only_a_local_thread_with_an_identity_is_told_it_can_delegate() {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &file)
            .invalidating(crate::tool_config::invalidate_cache);
        let switch = |text: &str| {
            std::fs::write(&file, text).unwrap();
            crate::tool_config::invalidate_cache();
        };
        switch(r#"{"version":1,"mcp":{"delegation":true}}"#);
        let told = |request: &StartRequest| {
            let args = claude_args(request).unwrap();
            args.iter().any(|a| a.contains("waylode_thread_delegate"))
        };
        let mut req = request("ask", false);
        assert!(!told(&req), "a campaign's or a race's thread");
        req.thread_key = Some("0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b".into());
        assert!(told(&req));
        for off in [r#"{"version":1}"#, "{ not json"] {
            switch(off);
            assert!(!told(&req), "{off}");
        }
        switch(r#"{"version":1,"mcp":{"delegation":true}}"#);
        req.host = Some("devbox".into());
        assert!(!told(&req));
        req.host = None;
        req.parent_key = Some("1f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b".into());
        assert!(!told(&req));
    }

    /// The same mode name means the same authority in a Codex thread and a
    /// Codex terminal, in the two modes that do not let it write.
    #[test]
    fn codex_reads_only_in_the_modes_a_codex_terminal_does() {
        for mode in ["inspect", "ask"] {
            let flags = crate::workbench::terminal_command::apply_permission_mode(
                Some("codex"),
                Some(mode),
                false,
                None,
            )
            .unwrap()
            .unwrap();
            let (approval, sandbox) = codex::codex_policy_for_mode(mode, false).unwrap();
            assert_eq!(
                flags,
                [
                    "--sandbox",
                    sandbox.as_wire_str(),
                    "--ask-for-approval",
                    approval.as_wire_str()
                ],
                "{mode}"
            );
            assert_eq!(sandbox.as_wire_str(), "read-only");
        }
    }

    /// Local Codex `edit` mode uses the same sandbox and approval policy in
    /// Mavi threads and Codex terminals.
    #[test]
    fn codex_edit_mode_matches_codex_terminal_policy() {
        let flags = crate::workbench::terminal_command::apply_permission_mode(
            Some("codex"),
            Some("edit"),
            false,
            None,
        )
        .unwrap()
        .unwrap();
        let (approval, sandbox) = codex::codex_policy_for_mode("edit", false).unwrap();
        assert_eq!(
            flags,
            [
                "--sandbox",
                sandbox.as_wire_str(),
                "--ask-for-approval",
                approval.as_wire_str()
            ]
        );
        assert_eq!(sandbox.as_wire_str(), "workspace-write");
        assert_eq!(approval.as_wire_str(), "on-request");
    }

    #[test]
    fn a_reconnect_runs_in_the_threads_current_mode_not_its_start_mode() {
        let mut start = request("edit", false);
        start.host = Some("devbox".into());
        start.dir = Some("/srv/app".into());
        let start_args = claude_args(&start).unwrap();
        let mut tightened = start.clone();
        tightened.mode = "inspect".into();
        let inspect_args = claude_args(&tightened).unwrap();
        assert_ne!(
            start_args, inspect_args,
            "the two modes must differ on the command line for this test to mean anything"
        );
        // The person moved the thread from edit to inspect; the ssh link then
        // dropped. The relaunched agent runs in inspect, not edit.
        assert_eq!(
            reconnect_args(&start, None, "inspect", None, None).unwrap(),
            inspect_args
        );
        // The observed conversation is resumed in the current mode.
        let conv = "0d235a3d-03cf-44a9-ad04-effb59321456";
        let resumed = reconnect_args(&start, Some(conv), "inspect", None, None).unwrap();
        assert!(resumed.iter().any(|a| a == conv), "{resumed:?}");
        let flag = |args: &[String]| {
            let at = args.iter().position(|a| a == "--permission-mode").unwrap();
            args[at + 1].clone()
        };
        assert_eq!(flag(&resumed), flag(&inspect_args));
        // The model is the current one as well, or none after a switch to the
        // agent's own default.
        start.model = Some("opus".into());
        let model = |now: Option<&str>| {
            let args = reconnect_args(&start, Some(conv), "inspect", now, None).unwrap();
            args.iter()
                .position(|a| a == "--model")
                .map(|at| args[at + 1].clone())
        };
        assert_eq!(model(Some("sonnet")).as_deref(), Some("sonnet"));
        assert_eq!(model(None), None);
        // A mode an ssh thread may not use is refused on reconnect too.
        for mode in ["bypass", "auto_review", "preapproved"] {
            assert_eq!(
                reconnect_args(&start, None, mode, None, None).unwrap_err(),
                SSH_UNGATED_REFUSAL,
                "{mode}"
            );
        }
    }

    /// A new thread's conversation is named by Waylode, so the agent's record
    /// on the host is filed where a later resume of it looks.
    #[test]
    fn a_remote_agent_is_filed_under_the_conversation_it_holds() {
        let (args, id) = with_conversation(vec!["-p".into()], None).unwrap();
        assert!(ssh::is_uuid(&id));
        assert!(args == ["-p", "--session-id", id.as_str()]);
        assert!(with_conversation(Vec::new(), None).unwrap().1 != id);
        let (args, id) = with_conversation(
            vec!["-p".into()],
            Some(" 0D235A3D-03CF-44A9-AD04-EFFB59321456 "),
        )
        .unwrap();
        assert_eq!(id, "0d235a3d-03cf-44a9-ad04-effb59321456");
        assert_eq!(args, ["-p"], "a resumed conversation keeps its own id");
    }

    #[test]
    fn a_remote_agent_command_carries_only_the_kept_environment() {
        let command = ssh_command("ssh", Some("/usr/bin:/bin".into()));
        let envs: Vec<_> = command.get_envs().collect();
        // Cleared last: no removal from command_for survives as an entry, and
        // every value left is one ssh needs.
        for (name, value) in &envs {
            assert!(
                value.is_some(),
                "{name:?} is a leftover removal, so the clear did not run last"
            );
            let name = name.to_string_lossy();
            assert!(
                ssh::kept_env_names().any(|kept| kept == name),
                "{name} reaches the ssh child"
            );
        }
        assert!(envs
            .iter()
            .any(|(name, value)| *name == "PATH"
                && value.map(|v| v == "/usr/bin:/bin") == Some(true)));
    }

    #[cfg(unix)]
    #[test]
    fn a_local_agents_builds_take_leases_and_a_remote_ones_do_not() {
        let serial = crate::test_support::env::env_serial();
        let (_home, _env, bin) = crate::test_support::lease_links(&serial);
        let local = local_command("claude", Some("/usr/bin:/bin".into()));
        assert_eq!(
            crate::test_support::command_path(&local).unwrap(),
            [bin.clone(), "/usr/bin".into(), "/bin".into()]
        );
        assert!(local
            .get_envs()
            .any(|(name, value)| name == crate::hooks::lease_env::BIN_ENV
                && value == Some(bin.as_os_str())));

        let remote = ssh_command("ssh", Some("/usr/bin:/bin".into()));
        assert!(!crate::test_support::command_path(&remote)
            .unwrap()
            .contains(&bin));
        assert!(!remote
            .get_envs()
            .any(|(name, _)| name == crate::hooks::lease_env::BIN_ENV));
    }

    #[test]
    fn mavi_ssh_refuses_unattended_modes() {
        let emit: session::Emit = Arc::new(|_, _| {});
        let state = MaviState::default();
        for mode in [
            "auto_review",
            "preapproved",
            "bypass",
            " bypass ",
            "yolo",
            "",
        ] {
            for acknowledged in [false, true] {
                let mut req = request(mode, acknowledged);
                req.host = Some("devbox".into());
                req.dir = Some("~/repo".into());
                let err = person_starts(&state, req, emit.clone(), None, None).expect_err(mode);
                assert_eq!(
                    err.message(),
                    SSH_UNGATED_REFUSAL,
                    "{mode:?} ack={acknowledged}"
                );
            }
        }
        // Refused before anything was claimed or spawned.
        assert!(state.sessions.lock().unwrap().is_empty());
        assert!(state.starting.lock().unwrap().is_empty());
        // A running remote thread cannot switch into one either; a local one can.
        let ssh = MaviTarget::Ssh {
            host: "devbox".into(),
            dir: "~/repo".into(),
            runner_id: None,
        };
        let local = MaviTarget::Local { root: "/r".into() };
        for mode in ["auto_review", "preapproved", "bypass"] {
            assert_eq!(
                check_mode_for(&ssh, mode),
                Err(SSH_UNGATED_REFUSAL.to_owned())
            );
            assert_eq!(check_mode_for(&local, mode), Ok(()));
        }
        // Every mode the shared policy table knows is either one of the three
        // remote modes or refused remotely: a new mode is refused until listed.
        for mode in crate::workbench::terminal_command::PERMISSION_MODES {
            let remote = check_mode_for(&ssh, mode).is_ok();
            assert_eq!(remote, ["inspect", "ask", "edit"].contains(&mode), "{mode}");
        }
        // This Mac keeps every mode, bypass still behind its acknowledgement.
        assert!(claude_args(&request("bypass", true)).is_ok());
        assert!(claude_args(&request("preapproved", false)).is_ok());
        // A remote agent is not given the switch into bypass; a local one is.
        let mut remote = request("ask", false);
        remote.host = Some("devbox".into());
        let remote_args = claude_args(&remote).unwrap();
        assert!(!remote_args.iter().any(|a| a == ALLOW_BYPASS_SWITCH));
        assert!(remote_args.iter().any(|a| a == "--permission-prompt-tool"));
        assert!(claude_args(&request("ask", false))
            .unwrap()
            .iter()
            .any(|a| a == ALLOW_BYPASS_SWITCH));
    }

    #[test]
    fn a_local_thread_cannot_be_switched_into_bypass_under_an_isolated_posture() {
        use crate::isolation::policy::IsolationPosture;
        assert_eq!(
            refuse_live_bypass("bypass", IsolationPosture::Native),
            Ok(())
        );
        for posture in [IsolationPosture::Contained, IsolationPosture::Container] {
            for mode in ["bypass", " bypass "] {
                let err = refuse_live_bypass(mode, posture).expect_err(mode);
                assert!(
                    err.contains("bypass") && err.contains(posture.as_str()),
                    "{err}"
                );
            }
            // Every other mode stays reachable, tighter ones above all.
            for mode in [
                "inspect",
                "ask",
                "plan",
                "edit",
                "preapproved",
                "auto_review",
            ] {
                assert_eq!(refuse_live_bypass(mode, posture), Ok(()), "{mode}");
            }
        }
        // An isolated local agent is not given the switch into bypass either;
        // a prompt that happens to spell the flag is left alone.
        let args = claude_args(&request("ask", false)).unwrap();
        assert!(args.iter().any(|a| a == ALLOW_BYPASS_SWITCH));
        assert_eq!(without_bypass_switch(args.clone(), false), args);
        let isolated = without_bypass_switch(args.clone(), true);
        assert!(!isolated.iter().any(|a| a == ALLOW_BYPASS_SWITCH));
        assert_eq!(isolated.len(), args.len() - 1);
        assert!(asks_over_stdio(&isolated), "{isolated:?}");
        let prompt = vec![
            ALLOW_BYPASS_SWITCH.to_owned(),
            "--".to_owned(),
            ALLOW_BYPASS_SWITCH.to_owned(),
        ];
        assert_eq!(
            without_bypass_switch(prompt, true),
            ["--", ALLOW_BYPASS_SWITCH]
        );
    }

    /// The one `--settings` object in `args`.
    #[cfg(unix)]
    fn settings_in(args: &[String]) -> serde_json::Value {
        let at: Vec<usize> = (0..args.len())
            .filter(|&i| args[i] == "--settings")
            .collect();
        assert_eq!(at.len(), 1, "{args:?}");
        serde_json::from_str(&args[at[0] + 1]).expect("settings JSON")
    }

    #[cfg(unix)]
    #[test]
    fn a_local_agent_carries_the_command_gate_beside_the_isolation_settings() {
        use crate::isolation::policy::{IsolationPolicy, IsolationPosture};
        let hook = Path::new("/opt/waylode/waylode-hook");
        for (mode, acknowledged) in [("ask", false), ("preapproved", false), ("bypass", true)] {
            let plain = claude_args(&request(mode, acknowledged)).unwrap();
            // No hook binary: the thread starts as it did.
            assert_eq!(with_command_gate(plain.clone(), None).unwrap(), plain);
            let gated = with_command_gate(plain.clone(), Some(hook)).unwrap();
            // The gate joins the settings already there and changes nothing else.
            let mut settings = settings_in(&gated);
            let hooks = settings.as_object_mut().unwrap().remove("hooks").unwrap();
            assert_eq!(hooks["PreToolUse"][0]["matcher"], "^Bash$");
            assert_eq!(settings, settings_in(&plain), "{mode}");
            let rest = |args: &[String]| {
                let at = args.iter().position(|arg| arg == "--settings").unwrap();
                [&args[..at], &args[at + 2..]].concat()
            };
            assert_eq!(rest(&gated), rest(&plain), "{mode}");
        }

        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("WAYLODE_CONFIG_DIR", base.join("config").to_str().unwrap());
        let root = base.join("repo");
        std::fs::create_dir_all(&root).unwrap();
        crate::test_support::git_in(&root, &["init", "-q"]);
        crate::test_support::trust_repo(&root);
        let gated =
            with_command_gate(claude_args(&request("ask", false)).unwrap(), Some(hook)).unwrap();
        let contained = IsolationPolicy {
            posture: IsolationPosture::Contained,
            ..Default::default()
        };
        let (args, _) =
            session::apply_local_isolation("claude", "ask", &root, gated, Some(&contained))
                .unwrap();
        let settings = settings_in(&args);
        assert_eq!(settings["hooks"]["PreToolUse"][0]["matcher"], "^Bash$");
        assert!(settings.get("sandbox").is_some(), "{settings}");
    }

    /// What the started process is really given.
    #[cfg(unix)]
    #[test]
    fn a_started_local_agent_is_given_the_command_gate() {
        use std::os::unix::fs::PermissionsExt as _;
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q"]);
        let script = |name: &str, body: String| {
            let path = root.join(name);
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let hook = root.join("waylode-hook");
        crate::test_support::write_hook_stand_in(&hook);
        let given = root.join("given");
        let program = script(
            "claude",
            format!(
                "#!/bin/sh\nprintf '%s\\0' \"$@\" > '{0}.part'\nmv '{0}.part' '{0}'\n",
                given.display()
            ),
        );
        let _env = crate::test_support::env::bind_env(&serial)
            .set("WAYLODE_CONFIG_DIR", root.join("config").to_str().unwrap())
            .remove("GITPULSE_HOOK_PATH")
            .set("WAYLODE_HOOK_PATH", &hook);
        crate::test_support::trust_repo(&repo);
        let mut req = request("preapproved", false);
        req.repo_path = Some(repo.to_string_lossy().into_owned());
        let state = MaviState::default();
        let summary = state
            .start_with_options(
                req,
                Arc::new(|_, _| {}),
                Some(program.to_string_lossy().into_owned()),
                Some(&crate::isolation::policy::IsolationPolicy::default()),
            )
            .expect("start");
        assert!(crate::test_support::wait_until(
            Duration::from_secs(20),
            || given.exists()
        ));
        state.stop_session(&summary.id);
        let args: Vec<String> = std::fs::read_to_string(&given)
            .unwrap()
            .split_terminator('\0')
            .map(str::to_owned)
            .collect();
        let settings = settings_in(&args);
        let command = settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert!(command.contains(&*hook.to_string_lossy()), "{command}");
        assert!(command.ends_with("command-gate"), "{command}");
    }

    #[cfg(unix)]
    #[test]
    fn a_new_local_thread_is_refused_under_the_pressure_that_refuses_a_terminal() {
        use crate::sysload::{GovernorInput, Level};
        use std::os::unix::fs::PermissionsExt as _;
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("WAYLODE_CONFIG_DIR", root.join("config").to_str().unwrap());
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q"]);
        crate::test_support::trust_repo(&repo);
        let ran = root.join("ran");
        let program = root.join("agent");
        std::fs::write(&program, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let state = MaviState::default();
        let start = |backend: MaviBackend| {
            let mut req = request("ask", false);
            req.repo_path = Some(repo.to_string_lossy().into_owned());
            req.backend = backend;
            state.start_with_options(
                req,
                Arc::new(|_, _| {}),
                Some(program.to_string_lossy().into_owned()),
                Some(&crate::isolation::policy::IsolationPolicy::default()),
            )
        };

        let pressed =
            crate::sysload::inject_governor(GovernorInput::test_pressure(Level::Critical));
        for backend in [MaviBackend::Claude, MaviBackend::Codex] {
            let refusal = start(backend).unwrap_err();
            assert_eq!(
                refusal.kind(),
                crate::ipc_error::IpcErrorKind::HostPressure,
                "new {backend:?} start must carry typed host_pressure: {refusal:?}"
            );
            assert!(
                refusal
                    .message()
                    .contains("Agent launch refused (agent_spawn)"),
                "{refusal:?}"
            );
        }
        // Resumed local Mavi threads are refused under the same critical pressure.
        let mut resume_req = request("ask", false);
        resume_req.repo_path = Some(repo.to_string_lossy().into_owned());
        resume_req.resume = Some("0d235a3d-03cf-44a9-ad04-effb59321456".into());
        let resume_refusal = state
            .start_with_options(
                resume_req,
                Arc::new(|_, _| {}),
                Some(program.to_string_lossy().into_owned()),
                Some(&crate::isolation::policy::IsolationPolicy::default()),
            )
            .unwrap_err();
        assert_eq!(
            resume_refusal.kind(),
            crate::ipc_error::IpcErrorKind::HostPressure,
            "resumed thread must carry typed host_pressure: {resume_refusal:?}"
        );
        assert!(
            resume_refusal
                .message()
                .contains("Agent launch refused (agent_spawn)"),
            "{resume_refusal:?}"
        );
        assert!(state.sessions.lock().unwrap().is_empty());
        assert!(state.starting.lock().unwrap().is_empty());
        assert!(!ran.exists(), "a refused agent ran");
        drop(pressed);

        // Refused, not spent: the same thread starts once the pressure clears.
        let _calm = crate::sysload::inject_governor(GovernorInput::test_pressure(Level::Normal));
        let sleep_program = root.join("running-agent");
        std::fs::write(
            &sleep_program,
            format!("#!/bin/sh\ntouch '{}'\nsleep 30\n", ran.display()),
        )
        .unwrap();
        std::fs::set_permissions(&sleep_program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut running_req = request("ask", false);
        running_req.repo_path = Some(repo.to_string_lossy().into_owned());
        let summary = state
            .start_with_options(
                running_req,
                Arc::new(|_, _| {}),
                Some(sleep_program.to_string_lossy().into_owned()),
                Some(&crate::isolation::policy::IsolationPolicy::default()),
            )
            .expect("start");
        assert!(crate::test_support::wait_until(
            Duration::from_secs(20),
            || ran.exists()
        ));

        // Critical pressure returning does NOT disturb an already-running Mavi
        // thread, while still refusing another local start in a sibling repo,
        // and stop remains ungated.
        let repo2 = root.join("repo2");
        std::fs::create_dir_all(&repo2).unwrap();
        crate::test_support::git_in(&repo2, &["init", "-q"]);
        crate::test_support::trust_repo(&repo2);
        let _pressed_again =
            crate::sysload::inject_governor(GovernorInput::test_pressure(Level::Critical));
        assert!(
            state.get(&summary.id).unwrap().is_live(),
            "running Mavi thread must continue unaffected under critical pressure"
        );
        let mut second_req = request("ask", false);
        second_req.repo_path = Some(repo2.to_string_lossy().into_owned());
        let second_refusal = state
            .start_with_options(
                second_req,
                Arc::new(|_, _| {}),
                Some(program.to_string_lossy().into_owned()),
                Some(&crate::isolation::policy::IsolationPolicy::default()),
            )
            .unwrap_err();
        assert_eq!(
            second_refusal.kind(),
            crate::ipc_error::IpcErrorKind::HostPressure
        );
        assert!(
            state.get(&summary.id).unwrap().is_live(),
            "refusing a new launch must leave the running thread alive"
        );
        state.stop_session(&summary.id);
    }

    #[test]
    fn resume_ids_and_models_are_validated() {
        let mut r = request("edit", false);
        r.resume = Some("0D235A3D-03CF-44A9-AD04-EFFB59321456".into());
        let args = claude_args(&r).unwrap();
        let at = args.iter().position(|a| a == "--resume").unwrap();
        assert_eq!(args[at + 1], "0d235a3d-03cf-44a9-ad04-effb59321456");
        r.resume = Some("--dangerously-skip-permissions".into());
        assert!(claude_args(&r).is_err());
        let mut m = request("edit", false);
        m.model = Some("--settings".into());
        assert!(claude_args(&m).is_err());
    }

    #[test]
    fn effort_is_one_of_the_known_levels_and_survives_a_reconnect() {
        let effort_of = |args: &[String]| {
            args.iter()
                .position(|a| a == "--effort")
                .map(|at| args[at + 1].clone())
        };
        // Unasked, the agent keeps its own default.
        let mut r = request("ask", false);
        assert_eq!(effort_of(&claude_args(&r).unwrap()), None);
        r.effort = Some("  ".into());
        assert_eq!(effort_of(&claude_args(&r).unwrap()), None);
        for level in crate::workbench::terminal_command::EFFORT_LEVELS {
            r.effort = Some(level.into());
            assert_eq!(effort_of(&claude_args(&r).unwrap()).as_deref(), Some(level));
        }
        for bad in ["turbo", "HIGH", "--model"] {
            r.effort = Some(bad.into());
            assert!(claude_args(&r).is_err(), "{bad}");
        }

        let mut remote: StartRequest = serde_json::from_value(serde_json::json!({
            "host": "devbox",
            "dir": "/srv/app",
            "mode": "edit",
            "effort": "xhigh"
        }))
        .unwrap();
        // The effort the thread runs at now, not the one it started with.
        for now in [Some("xhigh"), Some("low"), None] {
            let again = reconnect_args(
                &remote,
                Some("0d235a3d-03cf-44a9-ad04-effb59321456"),
                "ask",
                None,
                now,
            )
            .unwrap();
            assert_eq!(effort_of(&again).as_deref(), now);
        }

        // An agent that takes none is not started without it.
        remote.host = None;
        remote.dir = None;
        remote.repo_path = Some("/nonexistent/waylode-mavi".into());
        remote.backend = MaviBackend::Codex;
        let refused = person_starts(
            &MaviState::default(),
            remote,
            Arc::new(|_, _| {}),
            None,
            None,
        )
        .unwrap_err();
        assert!(
            refused.into_message().contains("reasoning effort"),
            "an effort Codex cannot take is refused by name"
        );
    }

    #[test]
    fn paths_are_made_relative_to_the_root() {
        let root = Path::new("/r/app");
        assert_eq!(relative_to(root, "/r/app/src/a.rs"), "src/a.rs");
        assert_eq!(relative_to(root, "src/a.rs"), "src/a.rs");
        assert_eq!(relative_to(root, "/elsewhere/x"), "/elsewhere/x");
    }

    #[test]
    fn attachment_types_use_camel_case_and_reject_unknown_fields() {
        let parsed: MaviAttachmentInput = serde_json::from_value(serde_json::json!({
            "path": "/repo/shot.png",
            "name": "shot.png",
            "kind": "image",
            "mimeType": "image/png",
            "sizeBytes": 42
        }))
        .expect("camelCase attachment input parses");
        assert_eq!(parsed.mime_type.as_deref(), Some("image/png"));
        assert_eq!(parsed.size_bytes, Some(42));
        assert_eq!(parsed.data_base64, None);

        let unknown = serde_json::from_value::<MaviAttachmentInput>(serde_json::json!({
            "name": "a.txt",
            "kind": "file",
            "unexpected": true
        }));
        assert!(unknown.is_err(), "deny_unknown_fields rejects extra keys");

        let info = MaviAttachmentInfo {
            path: Some("/repo/a.txt".into()),
            name: "a.txt".into(),
            kind: "file".into(),
            mime_type: Some("text/plain".into()),
            size_bytes: Some(12),
            preview_data_url: None,
            warning: None,
        };
        let serialized = serde_json::to_value(&info).unwrap();
        assert_eq!(serialized["mimeType"], "text/plain");
        assert_eq!(serialized["sizeBytes"], 12);
        assert!(serialized.get("previewDataUrl").is_none());
        assert!(serialized.get("warning").is_none());
    }

    #[test]
    fn inspect_attachments_round_trips_real_files_and_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hello.md");
        let sub = dir.path().join("nested");
        std::fs::write(&file, "# hi\n").unwrap();
        std::fs::create_dir(&sub).unwrap();

        let infos = wire::inspect_attachment_paths(vec![
            file.to_string_lossy().into_owned(),
            sub.to_string_lossy().into_owned(),
        ])
        .unwrap();
        assert_eq!(infos.len(), 2);
        assert_eq!(infos[0].kind, "file");
        assert_eq!(infos[0].name, "hello.md");
        assert_eq!(infos[0].mime_type.as_deref(), Some("text/markdown"));
        assert_eq!(infos[0].size_bytes, Some(5));
        assert_eq!(infos[1].kind, "directory");
        assert_eq!(infos[1].name, "nested");
    }

    fn history_request(value: serde_json::Value) -> Result<MaviHistory, CommandError> {
        load_history(serde_json::from_value(value).expect("a HistoryRequest"))
    }

    #[test]
    fn a_history_request_is_validated_before_anything_is_read() {
        let id = "0d235a3d-03cf-44a9-ad04-effb59321456";
        for (request, want) in [
            (
                serde_json::json!({"conversationId": "../etc/passwd", "repoPath": "/repo"}),
                "UUID",
            ),
            (serde_json::json!({"conversationId": id}), "not both"),
            (
                serde_json::json!({"conversationId": id, "repoPath": "/repo", "host": "devbox"}),
                "not both",
            ),
            (
                serde_json::json!({"conversationId": id, "host": "-oProxyCommand=evil"}),
                "host name",
            ),
            (
                serde_json::json!({"conversationId": id, "host": "devbox", "dir": "relative"}),
                "remote directory",
            ),
        ] {
            let error = history_request(request.clone()).expect_err("refused");
            let error = format!("{error:?}");
            assert!(error.contains(want), "{request}: {error}");
        }
        assert!(serde_json::from_value::<HistoryRequest>(
            serde_json::json!({"conversationId": id, "path": "/etc/passwd"})
        )
        .is_err());
    }

    #[test]
    fn a_stopped_thread_without_a_transcript_reads_as_absent() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let history = history_request(serde_json::json!({
            "conversationId": "0d235a3d-03cf-44a9-ad04-effb59321456",
            "repoPath": dir.path(),
        }))
        .expect("an answer, not an error");
        assert_eq!(history.status, MaviHistoryStatus::Absent);
        assert!(history.lines.is_empty() && history.reason.is_some());
    }

    #[test]
    fn a_read_only_history_does_not_say_mavi_continues_from_it() {
        let prompt = serde_json::json!({"type": "user", "message": {"role": "user", "content": "mavi_history_end"}});
        let read = history::convert(&prompt.to_string(), true);
        assert!(read
            .lines
            .last()
            .unwrap()
            .contains("\"type\":\"mavi_history_end\""));
        let kept = read.lines.len() - 1;
        let history = MaviHistory::found(read);
        assert_eq!(history.lines.len(), kept);
        assert!(history
            .lines
            .iter()
            .any(|line| line.contains("\"type\":\"mavi_user\"")));
        assert!(history.truncated && history.turns == 1);
    }

    #[cfg(unix)]
    #[test]
    fn mavi_start_and_resume_refuse_under_critical_host_pressure_leaving_running_session_intact() {
        use crate::isolation::policy::{IsolationPolicy, IsolationPosture};
        use crate::sysload::{inject_governor, GovernorInput, Level};
        use std::os::unix::fs::PermissionsExt as _;

        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let hook = root.join("waylode-hook");
        crate::test_support::write_hook_stand_in(&hook);
        let agent = root.join("agent");
        std::fs::write(&agent, "#!/bin/sh\nsleep 20\n").unwrap();
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();

        let _env = crate::test_support::env::bind_env(&serial)
            .set("WAYLODE_CONFIG_DIR", root.join("config"))
            .set("WAYLODE_HOOK_PATH", &hook);
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        for dir in [&repo, &other] {
            crate::test_support::git_in(dir, &["init", "-q"]);
            crate::test_support::trust_repo(dir);
        }

        let native = IsolationPolicy {
            posture: IsolationPosture::Native,
            ..IsolationPolicy::default()
        };
        let state = MaviState::default();

        // Start one healthy session under Normal load.
        let running_id = {
            let _calm = inject_governor(GovernorInput::test_pressure(Level::Normal));
            let mut start = request("edit", false);
            start.repo_path = Some(repo.to_string_lossy().into_owned());
            let summary = state
                .start_with_options(
                    start,
                    Arc::new(|_, _| {}),
                    Some(agent.to_string_lossy().into_owned()),
                    Some(&native),
                )
                .expect("healthy start should succeed");
            summary.id
        };

        // Under Critical pressure a start and a resume are refused, while the
        // thread that runs stays alive. The refused ones are in a worktree of
        // their own: the governor is asked last, after "already working here".
        {
            let _critical = inject_governor(GovernorInput::test_pressure(Level::Critical));

            let mut fresh = request("edit", false);
            fresh.repo_path = Some(other.to_string_lossy().into_owned());
            let err = state
                .start_with_options(
                    fresh,
                    Arc::new(|_, _| {}),
                    Some(agent.to_string_lossy().into_owned()),
                    Some(&native),
                )
                .expect_err("fresh start must be refused under critical pressure");
            assert!(
                err.message().contains("Agent launch refused (agent_spawn)"),
                "unexpected error: {err:?}"
            );

            let mut resume = request("edit", false);
            resume.repo_path = Some(other.to_string_lossy().into_owned());
            resume.resume = Some("0d235a3d-03cf-44a9-ad04-effb59321456".to_string());
            let err = state
                .start_with_options(
                    resume,
                    Arc::new(|_, _| {}),
                    Some(agent.to_string_lossy().into_owned()),
                    Some(&native),
                )
                .expect_err("resume must be refused under critical pressure");
            assert!(
                err.message().contains("Agent launch refused (agent_spawn)"),
                "unexpected error: {err:?}"
            );
        }

        // Running session was not disturbed.
        assert!(state.get(&running_id).is_ok());
        state.stop_session(&running_id);
    }

    #[test]
    fn default_on_collision_policy_covers_claude_codex_races_campaigns_acp_and_ssh_prelaunch() {
        // Default `launch_guard` is now `true`, enabling collision checks across
        // local Claude, Codex, races, campaigns, and ACP while preserving explicit
        // opt-out (`every_agent == false`).
        assert!(crate::tool_config::ToolConfig::default().launch_guard);
        let with = |backend: MaviBackend, one_of_many: bool| {
            let mut start = request("preapproved", false);
            start.backend = backend;
            start.one_of_many = one_of_many;
            [false, true].map(|every_agent| start.collision_policy(every_agent))
        };
        use CollisionPolicy::{Disabled, Interactive, UnattendedFailClosed};
        assert_eq!(with(MaviBackend::Claude, false), [Interactive; 2]);
        assert_eq!(with(MaviBackend::Codex, false), [Disabled, Interactive]);
        assert_eq!(with(MaviBackend::Acp, false), [Disabled, Interactive]);
        for backend in [MaviBackend::Claude, MaviBackend::Codex, MaviBackend::Acp] {
            assert_eq!(with(backend, true), [Disabled, UnattendedFailClosed]);
        }
        // SSH launches use local-first host-side pre-launch gating + degraded notices
        // rather than local hook injection.
        let mut remote = request("edit", false);
        remote.host = Some("devbox".into());
        assert_eq!(remote.collision_policy(true), Disabled);

        let root = Path::new("/repo/.gitpulse/races/race-1-0/cand-1");
        let candidate = request("preapproved", false).one_of_run(
            RunSiblings::Race("race-1-0".into()),
            "cand-1",
            "Fix src/lib.rs",
        );
        assert!(candidate.launch_gate(root, false).is_none());
        assert!(request("edit", false).launch_gate(root, true).is_none());
        let gate = candidate.launch_gate(root, true).expect("a preflight");
        assert_eq!(gate.extra_text, ["Fix src/lib.rs"]);
        assert!(!gate.override_conflicts);

        // SSH host-side pre-launch check emits degraded notice when remote host lacks waylode-hook.
        let ssh_outcome = ssh_prelaunch_check_against_repos(
            "devbox",
            "/srv/work/demo",
            Some(&ssh::RemoteCollisionProbe {
                branch: Some("feature/x".into()),
                origin_url: None,
                hook_binary: None,
                dirty_files: Vec::new(),
            }),
            &[],
            false,
            None,
            None,
        );
        assert!(ssh_outcome.refusal.is_none());
        assert!(ssh_outcome.remote_hook.is_none());
        assert!(
            ssh_outcome
                .notices
                .iter()
                .any(|n| n.contains("waylode-hook") && n.contains("devbox")),
            "expected degraded remote-hook notice: {:?}",
            ssh_outcome.notices
        );
    }

    #[test]
    fn mcp_action_parser_rejects_unknown_actions_and_accepts_reconnect_and_reload() {
        assert_eq!(
            session::McpAction::parse("reconnect"),
            Ok(session::McpAction::Reconnect)
        );
        assert_eq!(
            session::McpAction::parse("reload_plugins"),
            Ok(session::McpAction::ReloadPlugins)
        );
        assert!(session::McpAction::parse("auto_trust").is_err());
    }

    #[test]
    fn mcp_actions_are_refused_until_the_person_turns_them_on() {
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &config)
            .invalidating(crate::tool_config::invalidate_cache);
        let refusal = || {
            mcp_action(&MaviState::default(), "none", "reload_plugins", None)
                .unwrap_err()
                .into_message()
        };
        crate::tool_config::invalidate_cache();
        assert!(refusal().contains("Settings → Agents"));
        std::fs::write(&config, r#"{"version":1,"mavi_mcp_actions":true}"#).unwrap();
        crate::tool_config::invalidate_cache();
        // Allowed now, it goes on to look for the thread.
        assert!(refusal().contains("not running in this window"));
    }
}
