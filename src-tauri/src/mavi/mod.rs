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
pub(crate) mod cache;
pub mod codex;
pub mod harnesses;
pub mod history;
pub mod session;
pub mod ssh;
pub mod summary;
pub(crate) mod wire;
pub(crate) mod worktree;

pub use harnesses::{HarnessCapabilities, HarnessDescriptor};
pub use wire::{MaviAttachmentInfo, MaviAttachmentInput};

use crate::commands::off_thread;
use crate::ipc_error::{CommandError, IpcError};
use serde::{Deserialize, Serialize};
pub use session::MaviBackend;
use session::{MaviSummary, MaviTarget, Session};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::State;

/// The most threads alive at once.
const MAX_LIVE: usize = 12;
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
            .ok_or_else(|| CommandError::plain("That Mavi thread is not running in this window."))
    }

    fn all(&self) -> Vec<Arc<Session>> {
        self.sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect()
    }

    /// Interrupts the running turn of a Mavi session for verified remote stop routing.
    ///
    /// Returns `Ok(true)` if the interrupt signal was sent, `Ok(false)` if the session
    /// has already exited, or `Err` if the session is unknown or signaling failed.
    pub(crate) fn interrupt_session(&self, id: &str) -> Result<bool, String> {
        let session = self.get(id).map_err(|e| e.message().to_string())?;
        if session.has_exited() {
            return Ok(false);
        }
        session.interrupt()?;
        Ok(true)
    }

    /// Stops a Mavi session's agent process for verified remote stop routing.
    ///
    /// Returns `Ok(true)` if stop was initiated, `Ok(false)` if the session has already
    /// exited, or `Err` if the session is unknown.
    pub(crate) fn stop_session(&self, id: &str) -> Result<bool, String> {
        let session = self.get(id).map_err(|e| e.message().to_string())?;
        if session.has_exited() {
            return Ok(false);
        }
        session.stop();
        Ok(true)
    }
}

/// Stops every agent. Called when the app exits, so no agent outlives it:
/// the grace period is waited here (a detached thread would not outlive the
/// app), then whatever is left is killed.
pub fn stop_all(state: &MaviState) {
    let all = state.all();
    // Flush every thread's redacted replay snapshot before stopping/killing
    // agents so timelines and `mavi_turn_files` survive app exit even if a
    // process requires a forced kill.
    for session in &all {
        session.persist_cache();
    }
    let live: Vec<Arc<Session>> = all.into_iter().filter(|s| !s.has_exited()).collect();
    for session in &live {
        session.stop();
    }
    let deadline = std::time::Instant::now() + session::STOP_GRACE;
    while std::time::Instant::now() < deadline && live.iter().any(|s| !s.has_exited()) {
        std::thread::sleep(Duration::from_millis(50));
    }
    for session in &live {
        session.kill_now();
        session.persist_cache();
    }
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
    mode: String,
    #[serde(default)]
    acknowledged: bool,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    /// A conversation to continue.
    #[serde(default)]
    resume: Option<String>,
    /// The page's thread key (a UUID, stable across resumes). On a local start
    /// it becomes the agent's orchestrate owner key.
    #[serde(default)]
    thread_key: Option<String>,
    /// Registry harness identifier (`claude`, `codex`, `agy`, or `acp:<id>`).
    #[serde(default)]
    harness_id: Option<String>,
    /// Backend runtime (`claude` default, `codex`, or `acp`).
    #[serde(default)]
    backend: MaviBackend,
    /// Custom BYO ACP launcher profile id in `tools.json` when `backend == Acp`.
    #[serde(default)]
    launcher_id: Option<String>,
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

/// Why a local thread without an active command gate refuses unattended modes.
pub(crate) const LOCAL_UNGATED_REFUSAL: &str =
    "Waylode's command gate is not active for this thread, so it runs only as Plan only, Ask first or Edit files.";

/// Refuses every mode but [`SSH_MODES`] for a thread that runs over ssh,
/// whatever the acknowledgement says: consent to bypass on this Mac is not
/// consent to an unwatched agent on another machine.
fn refuse_unattended_remote(mode: &str) -> Result<(), String> {
    if SSH_MODES.contains(&mode.trim()) {
        return Ok(());
    }
    Err(SSH_UNGATED_REFUSAL.into())
}

/// Refuses every mode but [`SSH_MODES`] whenever a thread lacks an active
/// command gate: SSH threads, local Claude threads with
/// `HookInjection::BinaryMissing`, and all local Codex and ACP threads. Under
/// any isolated posture (`Contained` / `Container`) a local thread also
/// refuses `bypass`, gated or not.
fn check_mode_for_posture(
    target: &MaviTarget,
    command_gated: bool,
    mode: &str,
    posture: crate::isolation::policy::IsolationPosture,
) -> Result<(), String> {
    if matches!(target, MaviTarget::Local { .. })
        && posture != crate::isolation::policy::IsolationPosture::Native
        && mode.trim() == "bypass"
    {
        return Err(format!(
            "Bypass mode is prohibited when runtime isolation posture is '{}'. Choose a supervised mode instead.",
            posture.as_str()
        ));
    }
    match target {
        MaviTarget::Ssh { .. } => refuse_unattended_remote(mode),
        MaviTarget::Local { .. } if command_gated => Ok(()),
        MaviTarget::Local { .. } => {
            if SSH_MODES.contains(&mode.trim()) {
                Ok(())
            } else {
                Err(LOCAL_UNGATED_REFUSAL.into())
            }
        }
    }
}

/// The verified enterprise floor's minimum posture when it is stricter than
/// `Native`. Remote SSH Mavi threads cannot enforce any isolated posture on
/// the remote host, so an active non-`Native` floor refuses them outright.
fn active_non_native_floor(
    enforced: &crate::isolation::effective::EnforcedIsolationPolicy,
) -> Option<crate::isolation::policy::IsolationPosture> {
    enforced
        .floor
        .as_ref()
        .map(|floor| floor.min_posture)
        .filter(|posture| *posture != crate::isolation::policy::IsolationPosture::Native)
}

/// Refuses a remote SSH Mavi thread under an active non-`Native` enterprise
/// floor; `action` names the step being refused (start, mode switch, reconnect).
fn refuse_ssh_under_floor(
    enforced: &crate::isolation::effective::EnforcedIsolationPolicy,
    action: &str,
) -> Result<(), String> {
    if let Some(floor_posture) = active_non_native_floor(enforced) {
        return Err(format!(
            "Remote SSH Mavi threads cannot {action} under the active '{}' enterprise isolation floor and require Native posture or a future supervised backend.",
            floor_posture.as_str()
        ));
    }
    Ok(())
}

/// [`check_mode_for_posture`] under `Native` posture (used by existing tests).
#[cfg(test)]
fn check_mode_for(target: &MaviTarget, command_gated: bool, mode: &str) -> Result<(), String> {
    check_mode_for_posture(
        target,
        command_gated,
        mode,
        crate::isolation::policy::IsolationPosture::Native,
    )
}

/// The agent's arguments for re-establishing a dropped ssh thread. The mode is
/// the one the thread is in now, not the one it started in: a live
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
    claude_args(&req, None)
}

fn claude_args(request: &StartRequest, hook: Option<&Path>) -> Result<Vec<String>, String> {
    claude_args_with_policy(
        request,
        hook,
        None,
        &crate::isolation::policy::IsolationPolicy::default(),
    )
}

fn claude_args_with_policy(
    request: &StartRequest,
    hook: Option<&Path>,
    repo_root: Option<&Path>,
    policy: &crate::isolation::policy::IsolationPolicy,
) -> Result<Vec<String>, String> {
    claude_args_with_floor(request, hook, repo_root, policy, None)
}

/// [`claude_args_with_policy`] that also holds an isolated local launch to the
/// enterprise posture floor (`reject_degraded_isolation`), as every other
/// launcher does through `apply_isolation_posture_with_floor`.
fn claude_args_with_floor(
    request: &StartRequest,
    hook: Option<&Path>,
    repo_root: Option<&Path>,
    policy: &crate::isolation::policy::IsolationPolicy,
    floor: Option<&crate::isolation::policy::EnterprisePostureFloor>,
) -> Result<Vec<String>, String> {
    use crate::isolation::policy::IsolationPosture;

    let mode = request.mode.trim();
    if mode.is_empty() {
        return Err("Unsupported provider permission mode.".into());
    }
    let remote = request.host.is_some();
    if !remote && policy.posture != IsolationPosture::Native && mode == "bypass" {
        return Err(format!(
            "Bypass mode is prohibited when runtime isolation posture is '{}'.",
            policy.posture.as_str()
        ));
    }
    // An unanswered question is not consent, and a terminal agent waiting on
    // the person must be named to them: said to the agent up front.
    let mut args: Vec<String> = vec![
        "--append-system-prompt".to_owned(),
        wire::AGENT_GUIDANCE.to_owned(),
    ];
    // Remote launches never inject a local hook binary. Any launch without an
    // active command gate (remote SSH or local Claude without `waylode-hook`),
    // and any isolated local launch, also omits the switch that lets a live
    // control request move it into bypass: the mode refusal is Waylode's, this
    // is the agent's own second wall (spec 004 [T-06]).
    let effective_hook = if remote { None } else { hook };
    let allow_bypass_switch =
        effective_hook.is_some() && policy.posture == IsolationPosture::Native;
    args.extend(
        CLAUDE_STRUCTURED
            .iter()
            .filter(|flag| allow_bypass_switch || **flag != ALLOW_BYPASS_SWITCH)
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
        crate::workbench::terminal_command::validate_effort_level(effort)?;
        args.push("--effort".into());
        args.push(effort.to_owned());
    }
    let with_launch = crate::workbench::terminal_command::with_launch_flags(
        Some("claude"),
        &crate::workbench::terminal_command::LaunchOptions {
            hook: effective_hook,
            ..Default::default()
        },
        Some(args),
    )?;
    let expanded = crate::workbench::terminal_command::apply_permission_mode(
        Some("claude"),
        Some(mode),
        request.acknowledged,
        with_launch,
    )?;
    if !remote && policy.posture != IsolationPosture::Native {
        let root = repo_root.unwrap_or_else(|| Path::new("."));
        let (isolated_args, _) =
            crate::workbench::terminal_command::apply_isolation_posture_with_floor(
                Some("claude"),
                Some(mode),
                root,
                policy,
                floor,
                expanded,
            )?;
        return Ok(isolated_args.unwrap_or_default());
    }
    Ok(expanded.unwrap_or_default())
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
    // A GitPulse started from inside an agent session must not make the
    // child believe it is nested in that session.
    for name in crate::agent_env::CLAUDE_CODE_ENV {
        command.env_remove(name);
    }
    // Nor may a Waylode started from one of its own terminals hand the agent
    // that terminal's id without its token (or the reverse), or an owner key
    // of its own: the agent's identity is the one `start` sets, or none.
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
        command.env_remove(name);
    }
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

/// Injects the minted Mavi session identity and build-lease wrapper overrides
/// onto a local `Command` after [`command_for`] has stripped inherited session
/// credentials.
fn apply_local_command_env(
    command: &mut Command,
    session_id: &str,
    config_dir: Option<&Path>,
    lease_enabled: bool,
) {
    command.env(crate::alerts::bridge::SESSION_ENV, session_id);
    command.env(crate::alerts::bridge::LEGACY_SESSION_ENV, session_id);
    let existing_path = command
        .get_envs()
        .find(|(name, _)| *name == "PATH")
        .and_then(|(_, value)| value.map(std::ffi::OsStr::to_os_string))
        .or_else(|| std::env::var_os("PATH"));
    for (name, value) in
        crate::sysload::lease::launch_env(config_dir, existing_path.as_deref(), lease_enabled)
    {
        match value {
            Some(value) => {
                command.env(name, value);
            }
            None => {
                command.env_remove(name);
            }
        }
    }
}

/// Injects the minted Mavi session identity and build-lease wrapper overrides
/// into a local backend environment map (Codex or ACP).
fn apply_local_map_env(
    env: &mut BTreeMap<String, String>,
    session_id: &str,
    fallback_path: Option<&std::ffi::OsStr>,
    config_dir: Option<&Path>,
    lease_enabled: bool,
) {
    env.insert(
        crate::alerts::bridge::SESSION_ENV.to_owned(),
        session_id.to_owned(),
    );
    env.insert(
        crate::alerts::bridge::LEGACY_SESSION_ENV.to_owned(),
        session_id.to_owned(),
    );
    let existing_path = env
        .get("PATH")
        .map(std::ffi::OsString::from)
        .or_else(|| fallback_path.map(std::ffi::OsStr::to_os_string))
        .or_else(|| std::env::var_os("PATH"));
    for (name, value) in
        crate::sysload::lease::launch_env(config_dir, existing_path.as_deref(), lease_enabled)
    {
        match value {
            Some(value) => {
                env.insert(name.to_owned(), value.to_string_lossy().into_owned());
            }
            None => {
                env.remove(name);
            }
        }
    }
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

/// Validates a permission mode for an ACP backend session.
fn validate_acp_mode(mode: &str, acknowledged: bool) -> Result<(), String> {
    let trimmed = mode.trim();
    if trimmed == "bypass" && !acknowledged {
        return Err("Bypass mode requires explicit acknowledgement.".into());
    }
    if trimmed != "bypass" && acknowledged {
        return Err("Only bypass mode takes an acknowledgement.".into());
    }
    if crate::workbench::terminal_command::PERMISSION_MODES.contains(&trimmed) {
        return Ok(());
    }
    Err(format!("Unsupported permission mode for ACP: {trimmed}"))
}

fn start(
    state: &MaviState,
    request: StartRequest,
    emit: session::Emit,
) -> Result<MaviSummary, CommandError> {
    let enforced = crate::isolation::effective::effective_isolation_policy_with_floor()
        .map_err(CommandError::plain)?;
    start_with_policy(state, request, emit, &enforced)
}

fn start_with_policy(
    state: &MaviState,
    request: StartRequest,
    emit: session::Emit,
    enforced: &crate::isolation::effective::EnforcedIsolationPolicy,
) -> Result<MaviSummary, CommandError> {
    use crate::isolation::policy::IsolationPosture;

    let hook = if request.backend == MaviBackend::Claude && request.host.is_none() {
        crate::workbench::claude_hook::for_launch("claude")
    } else {
        crate::workbench::claude_hook::HookInjection::NotApplicable
    };
    let command_gated = hook.binary().is_some();
    if request.host.is_some() {
        refuse_ssh_under_floor(enforced, "start").map_err(CommandError::plain)?;
        refuse_unattended_remote(&request.mode)?;
    } else {
        if enforced.policy.posture == IsolationPosture::Container {
            return Err(CommandError::plain(
                "Local Mavi threads run in host-native posture and cannot enforce 'container' runtime isolation. Start a containerized terminal lane in the Terminal panel instead, or lower runtime isolation posture if permitted.",
            ));
        }
        if enforced.policy.posture != IsolationPosture::Native && request.mode.trim() == "bypass" {
            return Err(CommandError::plain(format!(
                "Bypass mode is prohibited when runtime isolation posture is '{}'. Choose a supervised mode instead.",
                enforced.policy.posture.as_str()
            )));
        }
        if !command_gated && !SSH_MODES.contains(&request.mode.trim()) {
            return Err(CommandError::plain(LOCAL_UNGATED_REFUSAL));
        }
    }
    let (target, claude_command_args, claude_command) = match (&request.repo_path, &request.host) {
        (Some(repo), None) => {
            let root = worktree_root(repo)?;
            crate::repository_trust::require(&root)?;
            // Trust is judged on the canonical spelling; the agent and its
            // reports use the ordinary one (no `\\?\` prefix on Windows),
            // so that is the root its paths are matched against.
            let root_text = crate::engine::process::plain_path_text(&root.to_string_lossy());
            let args = if request.backend == MaviBackend::Claude {
                Some(claude_args_with_floor(
                    &request,
                    hook.binary(),
                    Some(&root),
                    &enforced.policy,
                    enforced.floor.as_ref(),
                )?)
            } else {
                None
            };
            crate::sysload::admit(crate::sysload::Site::MaviStart, &root_text)
                .map_err(|refused| CommandError::plain(refused.message()))?;
            let cmd = if let Some(args) = &args {
                let (program, path) = resolve("claude")?;
                let mut command = command_for(&program, path);
                command.args(args).current_dir(&root_text);
                if let Some(owner) = owner_key_for(&request) {
                    command.env(crate::terminal::orchestrate::ORCHESTRATE_CALLER_ENV, owner);
                }
                Some(command)
            } else {
                None
            };
            (MaviTarget::Local { root: root_text }, args, cmd)
        }
        (None, Some(host)) => {
            let args = if request.backend == MaviBackend::Claude {
                Some(claude_args(&request, None)?)
            } else {
                None
            };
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
            let cmd = if let Some(args) = &args {
                let (program, path) = resolve("ssh")?;
                let mut command = ssh_command(&program, path);
                command.args(ssh::ssh_args(
                    host,
                    &ssh::remote_command(&dir, "claude", args),
                    false,
                ));
                Some(command)
            } else {
                None
            };
            (
                MaviTarget::Ssh {
                    host: host.clone(),
                    dir,
                },
                args,
                cmd,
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
                    "A Mavi thread is already working in this worktree. Stop it, or start this one in another worktree.",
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
                    "This conversation is already open in another Mavi thread.",
                ));
            }
        }
        if sessions.values().filter(|s| s.is_live()).count() + starting.len() >= MAX_LIVE {
            return Err(CommandError::plain(format!(
                "{MAX_LIVE} Mavi threads are already running. Stop one first."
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
    let id = format!(
        "mavi-{}-{}",
        session::now_ms(),
        state.counter.fetch_add(1, Ordering::Relaxed)
    );
    let mode = request.mode.trim().to_owned();
    let model = request
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned);
    if let Some(m) = model.as_deref() {
        crate::workbench::terminal_command::validate_model_id("model", m)?;
    }
    let effort = request
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(str::to_owned);
    if let Some(e) = effort.as_deref() {
        crate::workbench::terminal_command::validate_effort_level(e)?;
    }

    let lease_config = crate::tool_config::default_config_dir();
    let lease_enabled = crate::sysload::lease::should_inject_for_launch();

    let session = match request.backend {
        MaviBackend::Claude => {
            let args = claude_command_args.expect("claude args built");
            let mut command = claude_command.expect("claude command built");
            if matches!(target, MaviTarget::Local { .. }) {
                apply_local_command_env(&mut command, &id, lease_config.as_deref(), lease_enabled);
            }
            let mut history = earlier_turns(&request, &target)?;
            history.resumed = resume_id;
            let reconnect = match &target {
                MaviTarget::Local { .. } => None,
                MaviTarget::Ssh { host, dir } => {
                    let host = host.clone();
                    let dir = dir.clone();
                    let base_request = request.clone();
                    let _ = args;
                    let factory: session::ReconnectFactory = Arc::new(
                        move |observed_conv_id, current_mode, current_model, current_effort| {
                            // An already-open ssh thread may not reconnect once a
                            // non-Native enterprise floor has become active.
                            let current_enforced =
                                crate::isolation::effective::effective_isolation_policy_with_floor(
                                )?;
                            refuse_ssh_under_floor(&current_enforced, "reconnect")?;
                            let args = reconnect_args(
                                &base_request,
                                observed_conv_id,
                                current_mode,
                                current_model,
                                current_effort,
                            )?;
                            let (program, path) = resolve("ssh")?;
                            let mut command = ssh_command(&program, path);
                            command.args(ssh::ssh_args(
                                &host,
                                &ssh::remote_command(&dir, "claude", &args),
                                false,
                            ));
                            Ok(command)
                        },
                    );
                    Some(session::ReconnectPolicy {
                        delays: ssh::SSH_RECONNECT_DELAYS.to_vec(),
                        stable_after: ssh::SSH_RECONNECT_STABLE_AFTER,
                        factory,
                    })
                }
            };
            Session::spawn_with_gate(
                id.clone(),
                target,
                mode,
                model,
                effort,
                command,
                emit,
                history,
                reconnect,
                command_gated,
            )?
        }
        MaviBackend::Codex => {
            let (approval_policy, sandbox_mode) =
                codex::codex_policy_for_mode(&mode, request.acknowledged, enforced.policy.posture)?;
            let mut history = earlier_turns(&request, &target)?;
            history.resumed = resume_id.clone();
            let archive_key = request
                .thread_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| resume_id.clone());
            let (cfg, transport) = match &target {
                MaviTarget::Local { root } => {
                    let (program, path) = resolve("codex")?;
                    let mut cfg =
                        crate::remote::codex_app_server::CodexLaunchConfig::default_for_repo(root);
                    cfg.program = PathBuf::from(program);
                    cfg.approval_policy = approval_policy;
                    cfg.sandbox_mode = sandbox_mode;
                    apply_local_map_env(
                        &mut cfg.env,
                        &id,
                        path.as_deref(),
                        lease_config.as_deref(),
                        lease_enabled,
                    );
                    (cfg, codex::CodexTransport::Local)
                }
                MaviTarget::Ssh { host, dir } => {
                    let mut cfg =
                        crate::remote::codex_app_server::CodexLaunchConfig::default_for_repo(dir);
                    cfg.approval_policy = approval_policy;
                    cfg.sandbox_mode = sandbox_mode;
                    (
                        cfg,
                        codex::CodexTransport::Ssh {
                            host: host.clone(),
                            dir: dir.clone(),
                            binary: "codex".to_owned(),
                        },
                    )
                }
            };
            Session::spawn_codex(
                id.clone(),
                target,
                mode,
                model,
                cfg,
                transport,
                emit,
                history,
                archive_key,
            )?
        }
        MaviBackend::Acp => {
            // Bypass acknowledgement and the mode itself are validated on the
            // Rust host for every backend.
            validate_acp_mode(&mode, request.acknowledged)?;
            let launcher_id = request
                .launcher_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let harness_id = request
                .harness_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mut history = earlier_turns(&request, &target)?;
            history.resumed = resume_id.clone();
            let archive_key = request
                .thread_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| resume_id.clone());
            let (mut cfg, transport, cwd) = if let Some(launcher_id) = launcher_id {
                let profile =
                    crate::tool_config::custom_launcher(launcher_id).ok_or_else(|| {
                        CommandError::plain(format!("Unknown custom launcher '{launcher_id}'."))
                    })?;
                if profile.mode != crate::tool_config::CustomLauncherMode::Acp {
                    return Err(CommandError::plain(format!(
                        "Custom launcher '{launcher_id}' is configured for Terminal mode, not ACP."
                    )));
                }
                match &target {
                    MaviTarget::Local { root } => {
                        let cwd = root.clone();
                        let mut cfg = crate::acp::AcpLaunchConfig::new(profile.binary, &cwd);
                        cfg.args = profile.args;
                        cfg.env = profile.env;
                        (cfg, codex::AcpTransport::Local, cwd)
                    }
                    MaviTarget::Ssh { host, dir } => {
                        let cwd = dir.clone();
                        let mut cfg =
                            crate::acp::AcpLaunchConfig::new(profile.binary.clone(), &cwd);
                        cfg.args = profile.args.clone();
                        cfg.env = profile.env;
                        (
                            cfg,
                            codex::AcpTransport::Ssh {
                                host: host.clone(),
                                dir: dir.clone(),
                                binary: profile.binary,
                                args: profile.args,
                            },
                            cwd,
                        )
                    }
                }
            } else if harness_id == Some(harnesses::HARNESS_ANTIGRAVITY) {
                // Built-in Antigravity ACP runs on this computer only.
                let MaviTarget::Local { root } = &target else {
                    return Err(CommandError::plain(
                        "Antigravity ACP requires a local worktree.",
                    ));
                };
                let cwd = root.clone();
                let program = harnesses::resolve_antigravity_acp().ok_or_else(|| {
                    CommandError::plain(
                        "Antigravity ACP binary (agy-acp) is not installed on PATH.",
                    )
                })?;
                (
                    crate::acp::AcpLaunchConfig::new(program, &cwd),
                    codex::AcpTransport::Local,
                    cwd,
                )
            } else {
                return Err(CommandError::plain(
                    "Select an ACP harness or custom launcher profile first.",
                ));
            };
            // Under Contained posture a local ACP agent runs inside Waylode's OS
            // sandbox (spec 004); SSH agents run on the remote host.
            if matches!(target, MaviTarget::Local { .. })
                && enforced.policy.posture == IsolationPosture::Contained
            {
                let git_common_dir =
                    crate::isolation::provider_sandbox::detect_git_common_dir_best_effort(
                        Path::new(&cwd),
                    );
                let home_dir = std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(PathBuf::from);
                let strategy = crate::isolation::provider_sandbox::resolve_contained_strategy(
                    Some("acp"),
                    Some(&mode),
                    Path::new(&cwd),
                    git_common_dir.as_deref(),
                    &enforced.policy,
                    home_dir.as_deref(),
                )?;
                cfg.isolation = Some(strategy.spawn_spec);
            }
            // Local ACP agents carry the session id and build-lease env; SSH
            // ones run on the remote host and are not gated here.
            if matches!(target, MaviTarget::Local { .. }) {
                let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
                let fallback_path = crate::engine::process::extended_child_path(
                    std::env::var_os("PATH").as_deref(),
                    home.as_deref(),
                );
                apply_local_map_env(
                    &mut cfg.env,
                    &id,
                    fallback_path.as_deref(),
                    lease_config.as_deref(),
                    lease_enabled,
                );
            }
            Session::spawn_acp(
                id.clone(),
                launcher_id.map(str::to_owned),
                target,
                mode,
                model,
                cfg,
                transport,
                cwd,
                emit,
                history,
                archive_key,
            )?
        }
    };
    session.set_thread_key(request.thread_key.clone());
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

/// A resumed conversation's earlier turns.
///
/// For Claude Code, reads Claude's native JSONL transcript (and refuses a local
/// resume whose transcript belongs to another directory). For Codex and ACP,
/// loads Waylode's backend-neutral local Mavi transcript archive when present.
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
    if request.backend != MaviBackend::Claude {
        let mut keys = Vec::new();
        if let Some(tk) = request
            .thread_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            keys.push(tk);
        }
        keys.push(id);
        return Ok(history::load_archive_any(&keys).unwrap_or_default());
    }
    let id = id.to_ascii_lowercase();
    let cached_history = request
        .thread_key
        .as_deref()
        .map(str::trim)
        .filter(|k| cache::valid_thread_key(k))
        .and_then(|key| cache::load_history(key, Some(&id)));
    match target {
        MaviTarget::Local { root } => {
            let root = Path::new(root);
            let found = history::check(root, &id);
            match found.state {
                history::MaviTranscriptState::Elsewhere => {
                    Err(CommandError::plain(found.reason.unwrap_or_else(|| {
                        "This conversation belongs to another directory.".into()
                    })))
                }
                history::MaviTranscriptState::Found => {
                    if let Some(cached) = cached_history {
                        return Ok(cached);
                    }
                    Ok(history::load(root, &id)
                        .unwrap_or_else(|reason| history::unavailable(&reason)))
                }
                _ => {
                    if let Some(cached) = cached_history {
                        return Ok(cached);
                    }
                    Ok(history::unavailable(
                        found
                            .reason
                            .as_deref()
                            .unwrap_or("The transcript could not be found."),
                    ))
                }
            }
        }
        MaviTarget::Ssh { host, dir } => {
            if let Some(cached) = cached_history {
                return Ok(cached);
            }
            match history::load_remote(host, dir, &id) {
                Ok(history::RemoteLoad::Loaded(history)) => Ok(history),
                Ok(history::RemoteLoad::Elsewhere) => Err(CommandError::plain(
                    "Claude Code saved this conversation for another directory on the host; it can only continue there.",
                )),
                Ok(history::RemoteLoad::Absent) => Ok(history::unavailable(
                    "Claude Code saved no conversation with this id on the host.",
                )),
                Err(reason) => Ok(history::unavailable(&reason)),
            }
        }
    }
}

fn tauri_emit(app: tauri::AppHandle) -> session::Emit {
    use tauri::Emitter;
    Arc::new(move |name, payload| {
        let _ = app.emit(name, payload);
    })
}

/// Starts a Mavi thread's agent.
#[tauri::command(async)]
pub async fn cmd_mavi_start(
    app: tauri::AppHandle,
    state: tauri::State<'_, MaviState>,
    request: StartRequest,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    let emit = tauri_emit(app);
    off_thread(move || start(&state, request, emit)).await
}

/// Lists built-in and configured ACP harnesses with availability and capabilities.
#[tauri::command(async)]
pub async fn cmd_mavi_harnesses() -> Result<Vec<HarnessDescriptor>, IpcError> {
    off_thread(move || Ok(harnesses::list_harnesses())).await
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
    off_thread(move || Ok(state.get(&id)?.send_with_attachments(&text, &attachments)?)).await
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

/// Answers one permission request with `allow` or `deny`.
#[tauri::command(async)]
pub async fn cmd_mavi_answer(
    state: tauri::State<'_, MaviState>,
    id: String,
    request_id: String,
    decision: String,
    message: Option<String>,
) -> Result<(), IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let decision = wire::Decision::parse(&decision)
            .ok_or_else(|| CommandError::plain("Answer allow or deny."))?;
        if message
            .as_ref()
            .is_some_and(|m| m.len() > wire::MAX_TEXT_BYTES)
        {
            return Err(CommandError::plain("The note is too long."));
        }
        Ok(state
            .get(&id)?
            .answer(&request_id, decision, message.as_deref())?)
    })
    .await
}

/// Interrupts the running turn.
#[tauri::command(async)]
pub async fn cmd_mavi_interrupt(
    state: tauri::State<'_, MaviState>,
    id: String,
) -> Result<(), IpcError> {
    let state = state.inner().clone();
    off_thread(move || Ok(state.get(&id)?.interrupt()?)).await
}

/// Atomically interrupts an active turn (if one is running), waits for the
/// session to transition out of `working`/`approval` within a bounded timeout,
/// and dispatches a priority prompt with optional attachments.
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
        Ok(state
            .get(&id)?
            .steer_with_attachments(&text, &attachments)?)
    })
    .await
}

fn set_mode_with_policy(
    state: &MaviState,
    id: &str,
    mode: &str,
    acknowledged: bool,
    enforced: &crate::isolation::effective::EnforcedIsolationPolicy,
) -> Result<MaviSummary, CommandError> {
    let trimmed = mode.trim().to_owned();
    let session = state.get(id)?;
    if matches!(session.target, MaviTarget::Ssh { .. }) {
        refuse_ssh_under_floor(enforced, "switch modes").map_err(CommandError::plain)?;
    }
    check_mode_for_posture(
        &session.target,
        session.command_gated,
        &trimmed,
        enforced.policy.posture,
    )?;
    match session.backend {
        MaviBackend::Claude => {
            let wire_mode = crate::workbench::terminal_command::claude_control_permission_mode(
                &trimmed,
                acknowledged,
            )?;
            if enforced.policy.posture != crate::isolation::policy::IsolationPosture::Native
                && wire_mode == "bypassPermissions"
            {
                return Err(CommandError::plain(format!(
                    "Bypass mode is prohibited when runtime isolation posture is '{}'.",
                    enforced.policy.posture.as_str()
                )));
            }
            Ok(session.set_mode(trimmed, wire_mode)?)
        }
        MaviBackend::Codex => {
            codex::codex_policy_for_mode(&trimmed, acknowledged, enforced.policy.posture)?;
            Ok(session.set_backend_mode(trimmed, acknowledged)?)
        }
        MaviBackend::Acp => {
            validate_acp_mode(&trimmed, acknowledged)?;
            Ok(session.set_backend_mode(trimmed, acknowledged)?)
        }
    }
}

/// Changes a running thread's permission mode live (over the control stream
/// for Claude, or via controlled restart-and-resume for Codex and ACP).
#[tauri::command(async)]
pub async fn cmd_mavi_set_mode(
    state: tauri::State<'_, MaviState>,
    id: String,
    mode: String,
    acknowledged: Option<bool>,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let enforced = crate::isolation::effective::effective_isolation_policy_with_floor()
            .map_err(CommandError::plain)?;
        set_mode_with_policy(&state, &id, &mode, acknowledged.unwrap_or(false), &enforced)
    })
    .await
}

/// Changes a running Claude thread's model live over the control stream.
#[tauri::command(async)]
pub async fn cmd_mavi_set_model(
    state: tauri::State<'_, MaviState>,
    id: String,
    model: Option<String>,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let normalized = model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_owned);
        if let Some(m) = normalized.as_deref() {
            crate::workbench::terminal_command::validate_model_id("model", m)?;
        }
        let session = state.get(&id)?;
        Ok(session.set_model(normalized)?)
    })
    .await
}

/// Changes a running Claude thread's reasoning effort live over the control stream.
#[tauri::command(async)]
pub async fn cmd_mavi_set_effort(
    state: tauri::State<'_, MaviState>,
    id: String,
    effort: String,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let trimmed = effort.trim().to_owned();
        crate::workbench::terminal_command::validate_effort_level(&trimmed)?;
        let session = state.get(&id)?;
        Ok(session.set_effort(trimmed)?)
    })
    .await
}

/// Ends a thread's agent.
#[tauri::command(async)]
pub async fn cmd_mavi_stop(state: tauri::State<'_, MaviState>, id: String) -> Result<(), IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        state.get(&id)?.stop();
        Ok(())
    })
    .await
}

/// Resumes a rate-limited Mavi thread immediately and clears its cooldown timer.
#[tauri::command(async)]
pub async fn cmd_mavi_rate_limit_resume(
    state: tauri::State<'_, MaviState>,
    id: String,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    off_thread(move || Ok(state.get(&id)?.resume_rate_limit()?)).await
}

/// Cancels a pending auto-resume timer and leaves the thread idle.
#[tauri::command(async)]
pub async fn cmd_mavi_rate_limit_cancel(
    state: tauri::State<'_, MaviState>,
    id: String,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    off_thread(move || Ok(state.get(&id)?.cancel_rate_limit()?)).await
}

/// Enables or disables automatic resumption on usage limits for a Mavi thread.
#[tauri::command(async)]
pub async fn cmd_mavi_rate_limit_set_auto_resume(
    state: tauri::State<'_, MaviState>,
    id: String,
    enabled: bool,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    off_thread(move || Ok(state.get(&id)?.set_auto_resume(enabled)?)).await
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

/// Maximum file size read for turn-scoped context expansion (2 MiB).
const MAX_TURN_FILE_CONTENT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Serialize)]
pub struct MaviFileDiff {
    patch: String,
    truncated: bool,
    /// `"turn_tree"`, `"live_tree"`, `"head"`, or `"remote_head"`.
    source: &'static str,
}

/// One file's patch in a thread's worktree, local or remote.
///
/// For local sessions with recorded Git ODB turn trees, completed turns diff
/// `<start_tree_oid>..<end_tree_oid>` and live turns diff `<start_tree_oid>`
/// against the worktree. Falls back to `HEAD` when no turn tree is recorded,
/// and keeps SSH remote threads on the read-only `HEAD` diff fallback.
#[tauri::command(async)]
pub async fn cmd_mavi_file_diff(
    state: tauri::State<'_, MaviState>,
    id: String,
    path: String,
    turn: Option<u32>,
) -> Result<MaviFileDiff, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let session = state.get(&id)?;
        match &session.target {
            MaviTarget::Local { root } => {
                let root = PathBuf::from(root);
                let path = relative_to(&root, &path);
                if let Some(trees) = turn.and_then(|t| session.turn_trees(t)) {
                    if let Some(end_oid) = trees.end_tree_oid.as_deref() {
                        let (patch, truncated) = crate::engine::turn_checkpoint::diff_tree_to_tree(
                            &root,
                            &trees.start_tree_oid,
                            end_oid,
                            &path,
                            worktree::MAX_DIFF_BYTES,
                        )?;
                        return Ok(MaviFileDiff {
                            patch,
                            truncated,
                            source: "turn_tree",
                        });
                    }
                    let (patch, truncated) = crate::engine::turn_checkpoint::diff_tree_to_worktree(
                        &root,
                        &trees.start_tree_oid,
                        &path,
                        worktree::MAX_DIFF_BYTES,
                    )?;
                    return Ok(MaviFileDiff {
                        patch,
                        truncated,
                        source: "live_tree",
                    });
                }
                let (patch, truncated) = worktree::file_diff(&root, &path)?;
                Ok(MaviFileDiff {
                    patch,
                    truncated,
                    source: "head",
                })
            }
            MaviTarget::Ssh { host, dir } => {
                // Inside the thread's repository only: relative to its top
                // level, or absolute and checked on the host to lie inside it,
                // so a diff request cannot read another file there.
                let (patch, truncated) =
                    ssh::remote_file_diff(host, dir, &path).map_err(CommandError::plain)?;
                Ok(MaviFileDiff {
                    patch,
                    truncated,
                    source: "remote_head",
                })
            }
        }
    })
    .await
}

/// Reads a file's text content as it stood at the end of `turn` (`<end_tree_oid>:<path>`
/// from the local Git ODB) for exact historical context expansion in MaviChanges.
/// Falls back to reading the current worktree file for live turns or turns without
/// an end tree; returns `None` for SSH remote sessions.
#[tauri::command(async)]
pub async fn cmd_mavi_turn_file_content(
    state: tauri::State<'_, MaviState>,
    id: String,
    path: String,
    turn: Option<u32>,
) -> Result<Option<String>, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let session = state.get(&id)?;
        match &session.target {
            MaviTarget::Local { root } => {
                let root = PathBuf::from(root);
                let path = relative_to(&root, &path);
                if let Some(end_oid) = turn
                    .and_then(|t| session.turn_trees(t))
                    .and_then(|trees| trees.end_tree_oid)
                {
                    let content = crate::engine::turn_checkpoint::read_tree_file(
                        &root,
                        &end_oid,
                        &path,
                        MAX_TURN_FILE_CONTENT_BYTES,
                    )?;
                    return Ok(content);
                }
                let content = crate::engine::turn_checkpoint::read_worktree_file(
                    &root,
                    &path,
                    MAX_TURN_FILE_CONTENT_BYTES,
                )?;
                Ok(content)
            }
            MaviTarget::Ssh { .. } => Ok(None),
        }
    })
    .await
}

/// Validates and reverse-applies one selective hunk patch against a local
/// worktree, enforcing [`PatchBuilder::validate_file_patch`], header/line-type
/// agreement, `guard_file` with the effective file operation, `guard_command`
/// for `git apply`, and [`crate::engine::git_writer::GitWriter::apply_patch_to_worktree`].
///
/// Remote (`MaviTarget::Ssh`) sessions are explicitly refused so local
/// worktree revert controls cannot target remote checkouts.
fn revert_hunk_for_target(
    target: &MaviTarget,
    file_patch: &crate::diff::patch_builder::FilePatch,
) -> Result<crate::commands::Guarded<()>, CommandError> {
    use crate::diff::patch_builder::{DiffLineType, PatchBuilder};
    use crate::engine::git_writer::GitWriter;

    let root = match target {
        MaviTarget::Local { root } => root.as_str(),
        MaviTarget::Ssh { .. } => {
            return Err(CommandError::plain(
                "Reverting hunks is only supported for local worktree threads.",
            ));
        }
    };

    PatchBuilder::validate_file_patch(file_patch)?;

    // Determine the effective file operation for the reverse patch and verify
    // that path headers agree with the selected hunk line types so a crafted
    // patch cannot delete or create a file under a weaker "modify" verdict.
    let (primary_path, file_op) = match (file_patch.old_path.as_str(), file_patch.new_path.as_str())
    {
        ("/dev/null", "/dev/null") => {
            return Err(CommandError::plain(
                "Patch must reference a concrete repository file.",
            ));
        }
        (old, "/dev/null") => {
            let only_additions = file_patch.hunks.iter().all(|h| {
                h.lines
                    .iter()
                    .all(|l| !l.is_selected || l.line_type == DiffLineType::Addition)
            });
            if !only_additions {
                return Err(CommandError::plain(
                    "Deletion revert patch may only select added lines.",
                ));
            }
            (old, "delete")
        }
        ("/dev/null", new) => {
            let only_deletions = file_patch.hunks.iter().all(|h| {
                h.lines
                    .iter()
                    .all(|l| !l.is_selected || l.line_type == DiffLineType::Deletion)
            });
            if !only_deletions {
                return Err(CommandError::plain(
                    "Creation revert patch may only select deleted lines.",
                ));
            }
            (new, "create")
        }
        (old, new) if old == new => (new, "modify"),
        _ => {
            return Err(CommandError::plain(
                "Hunk revert patch must target a single file path.",
            ));
        }
    };

    // Enforce both the file write gate (with the exact operation) and the
    // command gate for `git apply` before mutating the worktree.
    crate::engine::process::mark_user_action(root);
    let file_policy = crate::harness::guard_file(root, primary_path, file_op)?;
    let cmd_policy =
        crate::harness::guard_command(root, &GitWriter::apply_patch_to_worktree_argv())?;
    let policy = crate::commands::strictest_verdict(file_policy, cmd_policy);

    let reverse_patch = PatchBuilder::build_selective_patch(file_patch, false);
    GitWriter::apply_patch_to_worktree(root, &reverse_patch)?;
    Ok(crate::commands::Guarded { policy, output: () })
}

/// Reverts a single validated hunk in a local Mavi thread's worktree.
#[tauri::command(async)]
pub async fn cmd_mavi_revert_hunk(
    state: tauri::State<'_, MaviState>,
    id: String,
    file_patch: crate::diff::patch_builder::FilePatch,
) -> Result<crate::commands::Guarded<()>, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let session = state.get(&id)?;
        revert_hunk_for_target(&session.target, &file_patch)
    })
    .await
}

/// A path the page holds (absolute, from a tool call, or relative, from the
/// turn's fingerprint) as a path relative to the worktree root.
fn relative_to(root: &Path, path: &str) -> String {
    worktree::relative_text(&root.to_string_lossy(), path).unwrap_or_else(|| path.to_owned())
}

/// Request to read a saved Claude Code transcript without starting an agent.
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
}

/// Availability of a thread's saved transcript for read-only viewing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MaviHistoryStatus {
    Found,
    Elsewhere,
    Absent,
    Unavailable,
}

/// Prepared timeline lines and metadata returned by [`cmd_mavi_history`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviHistory {
    pub status: MaviHistoryStatus,
    pub lines: Vec<String>,
    pub turns: u32,
    pub truncated: bool,
    pub reason: Option<String>,
}

fn history_lines_readonly(mut lines: Vec<String>) -> Vec<String> {
    // `history::convert` closes with a `mavi_history_end` marker ("Continues in
    // Mavi from here.") meant for live resumes; read-only viewing drops it.
    if lines
        .last()
        .is_some_and(|l| l.contains("\"type\":\"mavi_history_end\""))
    {
        lines.pop();
    }
    lines
}

fn load_history(request: HistoryRequest) -> Result<MaviHistory, CommandError> {
    let raw_id = request.conversation_id.trim();
    if !ssh::is_uuid(raw_id) {
        return Err(CommandError::plain("A conversation id is a UUID."));
    }
    let id = raw_id.to_ascii_lowercase();
    match (&request.repo_path, &request.host) {
        (Some(repo_path), None) => {
            let root = worktree_root(repo_path)?;
            let found = history::check(&root, &id);
            match found.state {
                history::MaviTranscriptState::Found => match history::load(&root, &id) {
                    Ok(hist) => Ok(MaviHistory {
                        status: MaviHistoryStatus::Found,
                        lines: history_lines_readonly(hist.lines),
                        turns: hist.turns,
                        truncated: hist.truncated,
                        reason: None,
                    }),
                    Err(reason) => Ok(MaviHistory {
                        status: MaviHistoryStatus::Unavailable,
                        lines: Vec::new(),
                        turns: 0,
                        truncated: false,
                        reason: Some(reason),
                    }),
                },
                history::MaviTranscriptState::Elsewhere => Ok(MaviHistory {
                    status: MaviHistoryStatus::Elsewhere,
                    lines: Vec::new(),
                    turns: 0,
                    truncated: false,
                    reason: found.reason,
                }),
                history::MaviTranscriptState::Absent => Ok(MaviHistory {
                    status: MaviHistoryStatus::Absent,
                    lines: Vec::new(),
                    turns: 0,
                    truncated: false,
                    reason: found.reason,
                }),
                history::MaviTranscriptState::Unknown => Ok(MaviHistory {
                    status: MaviHistoryStatus::Unavailable,
                    lines: Vec::new(),
                    turns: 0,
                    truncated: false,
                    reason: found.reason,
                }),
            }
        }
        (None, Some(host)) => {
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
            match history::load_remote(host, &dir, &id) {
                Ok(history::RemoteLoad::Loaded(hist)) => Ok(MaviHistory {
                    status: MaviHistoryStatus::Found,
                    lines: history_lines_readonly(hist.lines),
                    turns: hist.turns,
                    truncated: hist.truncated,
                    reason: None,
                }),
                Ok(history::RemoteLoad::Elsewhere) => Ok(MaviHistory {
                    status: MaviHistoryStatus::Elsewhere,
                    lines: Vec::new(),
                    turns: 0,
                    truncated: false,
                    reason: Some(
                        "Claude Code saved this conversation for another directory on the host; it can only continue there."
                            .into(),
                    ),
                }),
                Ok(history::RemoteLoad::Absent) => Ok(MaviHistory {
                    status: MaviHistoryStatus::Absent,
                    lines: Vec::new(),
                    turns: 0,
                    truncated: false,
                    reason: Some(
                        "Claude Code saved no conversation with this id on the host.".into(),
                    ),
                }),
                Err(reason) => Ok(MaviHistory {
                    status: MaviHistoryStatus::Unavailable,
                    lines: Vec::new(),
                    turns: 0,
                    truncated: false,
                    reason: Some(reason),
                }),
            }
        }
        _ => Err(CommandError::plain(
            "Give a local repository path or an SSH host.",
        )),
    }
}

/// Reads a stopped thread's saved Claude Code transcript without starting an agent.
#[tauri::command(async)]
pub async fn cmd_mavi_history(request: HistoryRequest) -> Result<MaviHistory, IpcError> {
    off_thread(move || load_history(request)).await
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

/// The concrete hosts in `~/.ssh/config` (following OpenSSH `Include` directives).
#[tauri::command(async)]
pub async fn cmd_mavi_ssh_hosts() -> Result<Vec<String>, IpcError> {
    off_thread(move || Ok(ssh::list_hosts())).await
}

/// Host-owned capability summary for a structured Mavi backend.
#[derive(Debug, Clone, Serialize)]
pub struct MaviBackendCapabilities {
    pub backend: MaviBackend,
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launcher_id: Option<String>,
    pub installed: bool,
    pub binary: String,
    pub supports_local: bool,
    pub supports_ssh: bool,
    pub supports_resume: bool,
    pub supports_live_mode_switch: bool,
    pub supports_attachments: bool,
    pub local_modes: Vec<String>,
    pub ssh_modes: Vec<String>,
}

/// Discovers structured Mavi backends (Claude Code, Codex, and configured ACP
/// custom launchers) along with their local availability and supported features.
pub fn list_backends() -> Vec<MaviBackendCapabilities> {
    let local_modes: Vec<String> = crate::workbench::terminal_command::PERMISSION_MODES
        .iter()
        .map(|m| (*m).to_owned())
        .collect();
    let ssh_modes: Vec<String> = SSH_MODES.iter().map(|m| (*m).to_owned()).collect();

    let mut out = vec![
        MaviBackendCapabilities {
            backend: MaviBackend::Claude,
            id: "claude".to_owned(),
            label: "Claude Code".to_owned(),
            launcher_id: None,
            installed: resolve("claude").is_ok(),
            binary: "claude".to_owned(),
            supports_local: true,
            supports_ssh: true,
            supports_resume: true,
            supports_live_mode_switch: true,
            supports_attachments: true,
            local_modes: local_modes.clone(),
            ssh_modes: ssh_modes.clone(),
        },
        MaviBackendCapabilities {
            backend: MaviBackend::Codex,
            id: "codex".to_owned(),
            label: "Codex".to_owned(),
            launcher_id: None,
            installed: resolve("codex").is_ok(),
            binary: "codex".to_owned(),
            supports_local: true,
            supports_ssh: true,
            supports_resume: true,
            supports_live_mode_switch: true,
            supports_attachments: false,
            local_modes: local_modes.clone(),
            ssh_modes: ssh_modes.clone(),
        },
    ];

    for profile in crate::tool_config::custom_launchers() {
        if profile.mode != crate::tool_config::CustomLauncherMode::Acp {
            continue;
        }
        out.push(MaviBackendCapabilities {
            backend: MaviBackend::Acp,
            id: format!("acp:{}", profile.id),
            label: profile.label,
            launcher_id: Some(profile.id),
            installed: resolve(&profile.binary).is_ok(),
            binary: profile.binary,
            supports_local: true,
            supports_ssh: true,
            supports_resume: true,
            supports_live_mode_switch: true,
            supports_attachments: false,
            local_modes: local_modes.clone(),
            ssh_modes: ssh_modes.clone(),
        });
    }

    out
}

/// Lists all structured Mavi backends and their host-owned capabilities.
#[tauri::command(async)]
pub async fn cmd_mavi_backends() -> Result<Vec<MaviBackendCapabilities>, IpcError> {
    off_thread(move || Ok(list_backends())).await
}

/// Whether Mavi can run in `dir` on `host` for the selected backend, as a typed answer.
#[tauri::command(async)]
pub async fn cmd_mavi_ssh_probe(
    host: String,
    dir: String,
    backend: Option<MaviBackend>,
    launcher_id: Option<String>,
) -> Result<ssh::MaviProbe, IpcError> {
    off_thread(move || {
        let (binary, label) = match backend.unwrap_or(MaviBackend::Claude) {
            MaviBackend::Claude => ("claude".to_owned(), "Claude Code".to_owned()),
            MaviBackend::Codex => ("codex".to_owned(), "Codex".to_owned()),
            MaviBackend::Acp => {
                let lid = launcher_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CommandError::plain("Select an ACP custom launcher profile first.")
                    })?;
                let profile = crate::tool_config::custom_launcher(lid).ok_or_else(|| {
                    CommandError::plain(format!("Unknown custom launcher '{lid}'."))
                })?;
                if profile.mode != crate::tool_config::CustomLauncherMode::Acp {
                    return Err(CommandError::plain(format!(
                        "Custom launcher '{lid}' is configured for Terminal mode, not ACP."
                    )));
                }
                (profile.binary, profile.label)
            }
        };
        Ok(ssh::probe_for(&host, &dir, &binary, &label))
    })
    .await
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

/// Returns cached redacted timeline entries persisted for `thread_key`, so a
/// reopened thread renders its timeline and `mavi_turn_files` diffs immediately
/// on relaunch before an agent is resumed.
#[tauri::command(async)]
pub async fn cmd_mavi_cached_events(
    thread_key: String,
) -> Result<Vec<session::MaviEntry>, IpcError> {
    off_thread(move || {
        let key = thread_key.trim();
        if !cache::valid_thread_key(key) {
            return Ok(Vec::new());
        }
        Ok(cache::load_entries(key)?)
    })
    .await
}

/// Deletes the persisted disk replay cache file for `thread_key` when a user
/// forgets a thread or moves it to a terminal tab.
#[tauri::command(async)]
pub async fn cmd_mavi_forget_cache(thread_key: String) -> Result<(), IpcError> {
    off_thread(move || {
        let key = thread_key.trim();
        if !cache::valid_thread_key(key) {
            return Ok(());
        }
        Ok(cache::delete(key)?)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    fn request(mode: &str, acknowledged: bool) -> StartRequest {
        StartRequest {
            repo_path: None,
            host: None,
            dir: None,
            mode: mode.into(),
            acknowledged,
            model: None,
            effort: None,
            resume: None,
            thread_key: None,
            harness_id: None,
            backend: MaviBackend::Claude,
            launcher_id: None,
        }
    }

    #[test]
    fn start_request_accepts_harness_id_backend_and_launcher_id() {
        let parsed: StartRequest = serde_json::from_value(serde_json::json!({
            "repoPath": "/r",
            "mode": "ask",
            "harnessId": "acp:cursor",
            "backend": "acp",
            "launcherId": "cursor"
        }))
        .expect("harness fields parse");
        assert_eq!(parsed.harness_id.as_deref(), Some("acp:cursor"));
        assert_eq!(parsed.backend, MaviBackend::Acp);
        assert_eq!(parsed.launcher_id.as_deref(), Some("cursor"));

        let legacy: StartRequest = serde_json::from_value(serde_json::json!({
            "repoPath": "/r",
            "mode": "ask"
        }))
        .expect("legacy StartRequest defaults to claude");
        assert_eq!(legacy.harness_id, None);
        assert_eq!(legacy.backend, MaviBackend::Claude);
        assert_eq!(legacy.launcher_id, None);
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

    fn fake_hook() -> &'static Path {
        Path::new("/usr/local/bin/waylode-hook")
    }

    #[test]
    fn the_agent_is_told_an_unanswered_question_is_not_consent() {
        let args = claude_args(&request("ask", false), Some(fake_hook())).unwrap();
        let at = args
            .iter()
            .position(|a| a == "--append-system-prompt")
            .expect("the agent guidance is appended to the system prompt");
        assert_eq!(args[at + 1], wire::AGENT_GUIDANCE);
    }

    #[test]
    fn the_mode_comes_from_the_shared_policy_table() {
        let args = claude_args(&request("ask", false), Some(fake_hook())).unwrap();
        assert_eq!(&args[..2], ["--permission-mode", "manual"]);
        assert!(args
            .iter()
            .any(|a| a == "--allow-dangerously-skip-permissions"));
        assert!(args.ends_with(&["--permission-prompt-tool".to_string(), "stdio".to_string()]));
        assert!(
            claude_args(&request("bypass", false), Some(fake_hook())).is_err(),
            "bypass needs acknowledgement"
        );
        assert!(
            claude_args(&request("ask", true), Some(fake_hook())).is_err(),
            "only bypass takes one"
        );
        assert!(claude_args(&request("yolo", false), Some(fake_hook())).is_err());
        assert!(claude_args(&request("", false), Some(fake_hook())).is_err());
        assert!(claude_args(&request("   ", false), Some(fake_hook())).is_err());
        let trimmed = claude_args(&request(" ask ", false), Some(fake_hook())).unwrap();
        assert_eq!(&trimmed[..2], ["--permission-mode", "manual"]);
    }

    #[test]
    fn local_claude_with_hook_injects_pre_tool_use_settings_and_without_hook_strips_bypass_switch()
    {
        let with_hook = claude_args(&request("ask", false), Some(fake_hook())).unwrap();
        let settings_at = with_hook
            .iter()
            .position(|a| a == "--settings")
            .expect("local Claude with hook injects --settings");
        let parsed: serde_json::Value =
            serde_json::from_str(&with_hook[settings_at + 1]).expect("--settings is valid JSON");
        assert!(
            parsed
                .pointer("/hooks/PreToolUse")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|arr| !arr.is_empty()),
            "injected --settings carries PreToolUse hooks: {parsed}"
        );
        assert!(with_hook.iter().any(|a| a == ALLOW_BYPASS_SWITCH));

        let without_hook = claude_args(&request("ask", false), None).unwrap();
        assert!(
            !without_hook.iter().any(|a| a == "--settings"),
            "missing hook injects no --settings"
        );
        assert!(
            !without_hook.iter().any(|a| a == ALLOW_BYPASS_SWITCH),
            "missing hook strips --allow-dangerously-skip-permissions"
        );
        assert!(without_hook.iter().any(|a| a == "--permission-prompt-tool"));
    }

    #[test]
    fn a_reconnect_runs_in_the_threads_current_mode_not_its_start_mode() {
        let mut start = request("edit", false);
        start.host = Some("devbox".into());
        start.dir = Some("/srv/app".into());
        let start_args = claude_args(&start, None).unwrap();
        let mut tightened = start.clone();
        tightened.mode = "inspect".into();
        let inspect_args = claude_args(&tightened, None).unwrap();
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
        // The observed conversation is resumed in the current mode, model, and effort.
        let conv = "0d235a3d-03cf-44a9-ad04-effb59321456";
        let resumed =
            reconnect_args(&start, Some(conv), "inspect", Some("opus"), Some("high")).unwrap();
        assert!(resumed.iter().any(|a| a == conv), "{resumed:?}");
        let flag = |args: &[String]| {
            let at = args.iter().position(|a| a == "--permission-mode").unwrap();
            args[at + 1].clone()
        };
        assert_eq!(flag(&resumed), flag(&inspect_args));
        let model_at = resumed.iter().position(|a| a == "--model").unwrap();
        assert_eq!(resumed[model_at + 1], "opus");
        let effort_at = resumed.iter().position(|a| a == "--effort").unwrap();
        assert_eq!(resumed[effort_at + 1], "high");
        // A mode an ssh thread may not use is refused on reconnect too.
        for mode in ["bypass", "auto_review", "preapproved"] {
            assert_eq!(
                reconnect_args(&start, None, mode, None, None).unwrap_err(),
                SSH_UNGATED_REFUSAL,
                "{mode}"
            );
        }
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
                let err = start(&state, req, emit.clone()).expect_err(mode);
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
        // A running remote thread or ungated local thread cannot switch into an
        // unattended mode; a command-gated local thread can.
        let ssh = MaviTarget::Ssh {
            host: "devbox".into(),
            dir: "~/repo".into(),
        };
        let local = MaviTarget::Local { root: "/r".into() };
        for mode in ["auto_review", "preapproved", "bypass"] {
            assert_eq!(
                check_mode_for(&ssh, false, mode),
                Err(SSH_UNGATED_REFUSAL.to_owned())
            );
            assert_eq!(
                check_mode_for(&local, false, mode),
                Err(LOCAL_UNGATED_REFUSAL.to_owned())
            );
            assert_eq!(check_mode_for(&local, true, mode), Ok(()));
        }
        // Every mode the shared policy table knows is either one of the three
        // interactive modes or refused when ungated: a new mode is refused until listed.
        for mode in crate::workbench::terminal_command::PERMISSION_MODES {
            let remote = check_mode_for(&ssh, false, mode).is_ok();
            let ungated_local = check_mode_for(&local, false, mode).is_ok();
            assert_eq!(remote, ["inspect", "ask", "edit"].contains(&mode), "{mode}");
            assert_eq!(
                ungated_local,
                ["inspect", "ask", "edit"].contains(&mode),
                "{mode}"
            );
        }
        // This Mac keeps every mode when gated, bypass still behind its acknowledgement.
        assert!(claude_args(&request("bypass", true), Some(fake_hook())).is_ok());
        assert!(claude_args(&request("preapproved", false), Some(fake_hook())).is_ok());
        // A remote agent is not given the switch into bypass; a gated local one is.
        let mut remote = request("ask", false);
        remote.host = Some("devbox".into());
        let remote_args = claude_args(&remote, Some(fake_hook())).unwrap();
        assert!(!remote_args.iter().any(|a| a == ALLOW_BYPASS_SWITCH));
        assert!(!remote_args.iter().any(|a| a == "--settings"));
        assert!(remote_args.iter().any(|a| a == "--permission-prompt-tool"));
        assert!(claude_args(&request("ask", false), Some(fake_hook()))
            .unwrap()
            .iter()
            .any(|a| a == ALLOW_BYPASS_SWITCH));
    }

    #[test]
    fn ungated_codex_and_acp_refuse_unattended_modes_at_start() {
        let emit: session::Emit = Arc::new(|_, _| {});
        let state = MaviState::default();
        for backend in [MaviBackend::Codex, MaviBackend::Acp] {
            for mode in ["auto_review", "preapproved", "bypass", " bypass "] {
                for acknowledged in [false, true] {
                    let mut req = request(mode, acknowledged);
                    req.backend = backend;
                    req.repo_path = Some("/tmp/nonexistent-repo".into());
                    let err = start(&state, req, emit.clone()).expect_err(mode);
                    assert_eq!(
                        err.message(),
                        LOCAL_UNGATED_REFUSAL,
                        "{backend:?} {mode:?} ack={acknowledged}"
                    );
                }
            }
        }
        assert!(state.sessions.lock().unwrap().is_empty());
        assert!(state.starting.lock().unwrap().is_empty());
    }

    #[test]
    fn resume_ids_and_models_are_validated() {
        let mut r = request("edit", false);
        r.resume = Some("0D235A3D-03CF-44A9-AD04-EFFB59321456".into());
        let args = claude_args(&r, Some(fake_hook())).unwrap();
        let at = args.iter().position(|a| a == "--resume").unwrap();
        assert_eq!(args[at + 1], "0d235a3d-03cf-44a9-ad04-effb59321456");
        r.resume = Some("--dangerously-skip-permissions".into());
        assert!(claude_args(&r, Some(fake_hook())).is_err());
        let mut m = request("edit", false);
        m.model = Some("--settings".into());
        assert!(claude_args(&m, Some(fake_hook())).is_err());
    }

    #[test]
    fn effort_is_validated_appended_and_preserved_across_reconnects() {
        for level in crate::workbench::terminal_command::EFFORT_LEVELS {
            let mut r = request("ask", false);
            r.effort = Some(level.into());
            let args = claude_args(&r, None).expect("valid effort level");
            let at = args
                .iter()
                .position(|a| a == "--effort")
                .expect("--effort flag present");
            assert_eq!(args[at + 1], level);
        }
        let mut trimmed = request("ask", false);
        trimmed.effort = Some("  high  ".into());
        let args = claude_args(&trimmed, None).expect("trimmed effort accepted");
        let at = args.iter().position(|a| a == "--effort").unwrap();
        assert_eq!(args[at + 1], "high");

        let mut empty = request("ask", false);
        empty.effort = Some("   ".into());
        assert!(!claude_args(&empty, None)
            .unwrap()
            .iter()
            .any(|a| a == "--effort"));

        for bad in ["turbo", "HIGH", "--model", "extreme", "minimal"] {
            let mut r = request("ask", false);
            r.effort = Some(bad.into());
            assert!(claude_args(&r, None).is_err(), "expected error for {bad:?}");
        }

        // StartRequest JSON accepts camelCase effort.
        let parsed: StartRequest = serde_json::from_value(serde_json::json!({
            "repoPath": "/r",
            "mode": "ask",
            "model": "opus",
            "effort": "xhigh"
        }))
        .expect("effort deserializes on StartRequest");
        assert_eq!(parsed.effort.as_deref(), Some("xhigh"));
        assert!(
            serde_json::from_value::<StartRequest>(serde_json::json!({
                "repoPath": "/r",
                "mode": "ask",
                "unknownField": 1
            }))
            .is_err(),
            "deny_unknown_fields stays intact"
        );

        // SSH reconnect preserves effort alongside --resume and current mode.
        let mut ssh_start = request("edit", false);
        ssh_start.host = Some("devbox".into());
        ssh_start.dir = Some("/srv/app".into());
        ssh_start.model = Some("opus".into());
        ssh_start.effort = Some("max".into());
        let conv = "0d235a3d-03cf-44a9-ad04-effb59321456";
        let reconnected =
            reconnect_args(&ssh_start, Some(conv), "inspect", Some("opus"), Some("max")).unwrap();
        let effort_at = reconnected
            .iter()
            .position(|a| a == "--effort")
            .expect("reconnect preserves --effort");
        assert_eq!(reconnected[effort_at + 1], "max");
        let model_at = reconnected
            .iter()
            .position(|a| a == "--model")
            .expect("reconnect preserves --model");
        assert_eq!(reconnected[model_at + 1], "opus");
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
            element_context: None,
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

    #[test]
    fn list_backends_exposes_claude_and_codex_capabilities() {
        let backends = list_backends();
        let claude = backends
            .iter()
            .find(|b| b.backend == MaviBackend::Claude)
            .expect("claude backend present");
        assert!(claude.supports_ssh);
        assert!(claude.supports_resume);
        assert!(claude.supports_attachments);
        assert!(claude.supports_live_mode_switch);
        assert_eq!(
            claude.ssh_modes,
            SSH_MODES
                .iter()
                .map(|m| (*m).to_owned())
                .collect::<Vec<_>>()
        );

        let codex = backends
            .iter()
            .find(|b| b.backend == MaviBackend::Codex)
            .expect("codex backend present");
        assert!(codex.supports_ssh);
        assert!(codex.supports_resume);
        assert!(!codex.supports_attachments);
        assert!(codex.supports_live_mode_switch);
        assert_eq!(
            codex.ssh_modes,
            SSH_MODES
                .iter()
                .map(|m| (*m).to_owned())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn ssh_refuses_unattended_modes_consistently() {
        for mode in ["inspect", "ask", "edit"] {
            assert!(
                refuse_unattended_remote(mode).is_ok(),
                "{mode} should be allowed on SSH"
            );
        }
        for mode in ["auto_review", "preapproved", "bypass"] {
            assert!(
                refuse_unattended_remote(mode).is_err(),
                "{mode} must be refused on SSH"
            );
        }
    }

    #[test]
    fn local_mavi_start_is_refused_under_critical_host_pressure() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init"]);
        let repo_str = repo.to_string_lossy().into_owned();
        let preview = crate::repository_trust::inspect(&repo_str).unwrap();
        crate::repository_trust::grant(&repo_str, &preview.identity, false).unwrap();

        let _pressed = crate::sysload::inject_governor(
            crate::sysload::GovernorInput::test_pressure(crate::sysload::Level::Critical),
        );
        let emit: session::Emit = Arc::new(|_, _| {});
        let state = MaviState::default();

        for backend in [MaviBackend::Claude, MaviBackend::Codex, MaviBackend::Acp] {
            let mut req = request("ask", false);
            req.repo_path = Some(repo_str.clone());
            req.backend = backend;
            let err = start(&state, req, emit.clone()).expect_err("must refuse under pressure");
            assert!(
                err.message().contains("mavi_start"),
                "refusal should name Site::MaviStart for {backend:?}: {}",
                err.message()
            );
            assert!(
                err.message().contains("Agent launch refused"),
                "refusal should reuse governor message for {backend:?}: {}",
                err.message()
            );
        }
        assert!(state.sessions.lock().unwrap().is_empty());
        assert!(state.starting.lock().unwrap().is_empty());
    }

    #[test]
    fn local_launch_env_injects_session_ids_that_procscan_attributes() {
        let session_id = "mavi-1700000000000-7";

        // Local Claude Command after command_for strips inherited session vars.
        let mut cmd = command_for("claude", Some("/usr/bin:/bin".into()));
        apply_local_command_env(&mut cmd, session_id, None, false);
        let env_pairs: Vec<String> = cmd
            .get_envs()
            .filter_map(|(k, v)| {
                v.map(|val| format!("{}={}", k.to_string_lossy(), val.to_string_lossy()))
            })
            .collect();
        assert!(env_pairs
            .iter()
            .any(|e| e == &format!("{}={session_id}", crate::alerts::bridge::SESSION_ENV)));
        assert!(env_pairs
            .iter()
            .any(|e| e == &format!("{}={session_id}", crate::alerts::bridge::LEGACY_SESSION_ENV)));
        let key =
            crate::sysload::procscan::LaunchKey::from_env(env_pairs.iter().map(String::as_str))
                .expect("procscan must attribute local Claude Mavi launch");
        assert_eq!(key.session_id.as_deref(), Some(session_id));

        // Local Codex / ACP map env.
        let mut map = BTreeMap::new();
        map.insert(
            crate::alerts::bridge::SESSION_ENV.to_owned(),
            "stale-id".to_owned(),
        );
        apply_local_map_env(
            &mut map,
            session_id,
            Some(std::ffi::OsStr::new("/usr/bin")),
            None,
            false,
        );
        assert_eq!(
            map.get(crate::alerts::bridge::SESSION_ENV)
                .map(String::as_str),
            Some(session_id)
        );
        assert_eq!(
            map.get(crate::alerts::bridge::LEGACY_SESSION_ENV)
                .map(String::as_str),
            Some(session_id)
        );
        let map_pairs: Vec<String> = map.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let map_key =
            crate::sysload::procscan::LaunchKey::from_env(map_pairs.iter().map(String::as_str))
                .expect("procscan must attribute local Codex/ACP Mavi launch");
        assert_eq!(map_key.session_id.as_deref(), Some(session_id));
    }

    #[cfg(unix)]
    #[test]
    fn local_launch_env_prepends_lease_bin_on_unix_when_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let hook = dir.path().join("waylode-hook");
        crate::test_support::fake_lease_hook(&hook);
        crate::sysload::lease::ensure_links(&config, &hook).unwrap();
        let expected_bin = crate::sysload::lease::bin_dir(&config);

        // Local Claude Command.
        let mut cmd = command_for("claude", Some("/usr/bin:/bin".into()));
        apply_local_command_env(&mut cmd, "mavi-1-0", Some(&config), true);
        let cmd_path = cmd
            .get_envs()
            .find(|(k, _)| *k == "PATH")
            .and_then(|(_, v)| v.map(std::ffi::OsStr::to_os_string))
            .expect("PATH set");
        let first = std::env::split_paths(&cmd_path).next().unwrap();
        assert_eq!(first, expected_bin);
        let lease_bin = cmd
            .get_envs()
            .find(|(k, _)| *k == crate::hooks::lease_env::BIN_ENV)
            .and_then(|(_, v)| v.map(std::ffi::OsStr::to_os_string))
            .expect("WAYLODE_LEASE_BIN set");
        assert_eq!(PathBuf::from(lease_bin), expected_bin);

        // Local Codex / ACP map env.
        let mut map = BTreeMap::new();
        apply_local_map_env(
            &mut map,
            "mavi-1-1",
            Some(std::ffi::OsStr::new("/usr/bin:/bin")),
            Some(&config),
            true,
        );
        let map_path = std::ffi::OsString::from(map.get("PATH").expect("PATH set"));
        assert_eq!(
            std::env::split_paths(&map_path).next().unwrap(),
            expected_bin
        );
        assert_eq!(
            map.get(crate::hooks::lease_env::BIN_ENV).map(PathBuf::from),
            Some(expected_bin.clone())
        );

        // When disabled, stale lease bin entries are stripped.
        apply_local_map_env(
            &mut map,
            "mavi-1-2",
            Some(std::ffi::OsStr::new("/usr/bin:/bin")),
            Some(&config),
            false,
        );
        assert!(!map.contains_key(crate::hooks::lease_env::BIN_ENV));
        assert!(!map.contains_key(crate::hooks::lease_env::LEGACY_BIN_ENV));
    }

    #[test]
    fn history_request_validates_uuid_and_target() {
        let parsed: HistoryRequest = serde_json::from_value(serde_json::json!({
            "conversationId": "0d235a3d-03cf-44a9-ad04-effb59321456",
            "repoPath": "/repo"
        }))
        .expect("camelCase HistoryRequest parses");
        assert_eq!(parsed.repo_path.as_deref(), Some("/repo"));

        // Rejects non-UUID conversation ids before touching disk or SSH.
        let bad_id = load_history(HistoryRequest {
            conversation_id: "../etc/passwd".into(),
            repo_path: Some("/repo".into()),
            host: None,
            dir: None,
        });
        assert!(bad_id.is_err());

        // Rejects missing or ambiguous targets.
        let no_target = load_history(HistoryRequest {
            conversation_id: "0d235a3d-03cf-44a9-ad04-effb59321456".into(),
            repo_path: None,
            host: None,
            dir: None,
        });
        assert!(no_target.is_err());

        let both_targets = load_history(HistoryRequest {
            conversation_id: "0d235a3d-03cf-44a9-ad04-effb59321456".into(),
            repo_path: Some("/repo".into()),
            host: Some("devbox".into()),
            dir: Some("~/repo".into()),
        });
        assert!(both_targets.is_err());

        // Rejects invalid SSH host or dir.
        let bad_host = load_history(HistoryRequest {
            conversation_id: "0d235a3d-03cf-44a9-ad04-effb59321456".into(),
            repo_path: None,
            host: Some("-oProxyCommand=evil".into()),
            dir: Some("~/repo".into()),
        });
        assert!(bad_host.is_err());
    }

    #[test]
    fn load_history_reports_absent_for_missing_local_transcript_and_drops_resume_end_marker() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let res = load_history(HistoryRequest {
            conversation_id: "0d235a3d-03cf-44a9-ad04-effb59321456".into(),
            repo_path: Some(dir.path().to_string_lossy().into_owned()),
            host: None,
            dir: None,
        })
        .expect("valid git repo returns typed absent status");
        assert_eq!(res.status, MaviHistoryStatus::Absent);
        assert!(res.lines.is_empty());
        assert_eq!(res.turns, 0);
        assert!(!res.truncated);

        // `history_lines_readonly` drops the trailing `mavi_history_end` marker.
        let hist = history::convert(
            &serde_json::json!({"type":"user","message":{"role":"user","content":"hi"}})
                .to_string(),
            false,
        );
        let readonly = history_lines_readonly(hist.lines);
        assert!(!readonly
            .iter()
            .any(|l| l.contains("\"type\":\"mavi_history_end\"")));
        assert!(readonly
            .iter()
            .any(|l| l.contains("\"type\":\"mavi_user\"")));
    }

    #[test]
    fn revert_hunk_rejects_ssh_targets_and_invalid_patches() {
        use crate::diff::patch_builder::{
            DiffLineType, FilePatch, UnifiedDiffHunk, UnifiedDiffLine,
        };

        let valid_patch = FilePatch {
            old_path: "src/app.ts".into(),
            new_path: "src/app.ts".into(),
            hunks: vec![UnifiedDiffHunk {
                old_start: 1,
                old_lines: 1,
                new_start: 1,
                new_lines: 2,
                header: "@@ -1,1 +1,2 @@".into(),
                lines: vec![
                    UnifiedDiffLine {
                        line_type: DiffLineType::Context,
                        old_line_no: Some(1),
                        new_line_no: Some(1),
                        content: "line1".into(),
                        is_selected: false,
                        no_newline: false,
                    },
                    UnifiedDiffLine {
                        line_type: DiffLineType::Addition,
                        old_line_no: None,
                        new_line_no: Some(2),
                        content: "added".into(),
                        is_selected: true,
                        no_newline: false,
                    },
                ],
            }],
        };

        let ssh_target = MaviTarget::Ssh {
            host: "gpu".into(),
            dir: "/repo".into(),
        };
        let err = revert_hunk_for_target(&ssh_target, &valid_patch).unwrap_err();
        assert!(err.message().contains("local worktree"));

        let dir = tempfile::tempdir().unwrap();
        let local_target = MaviTarget::Local {
            root: dir.path().to_string_lossy().into_owned(),
        };
        let traversal = FilePatch {
            old_path: "../escape.txt".into(),
            new_path: "../escape.txt".into(),
            ..valid_patch.clone()
        };
        let err = revert_hunk_for_target(&local_target, &traversal).unwrap_err();
        assert!(err.message().contains(".."));

        let mismatched_delete = FilePatch {
            old_path: "src/app.ts".into(),
            new_path: "/dev/null".into(),
            hunks: vec![UnifiedDiffHunk {
                old_start: 1,
                old_lines: 1,
                new_start: 0,
                new_lines: 0,
                header: "@@ -1,1 +0,0 @@".into(),
                lines: vec![UnifiedDiffLine {
                    line_type: DiffLineType::Deletion,
                    old_line_no: Some(1),
                    new_line_no: None,
                    content: "line1".into(),
                    is_selected: true,
                    no_newline: false,
                }],
            }],
        };
        let err = revert_hunk_for_target(&local_target, &mismatched_delete).unwrap_err();
        assert!(err.message().contains("only select added lines"));
    }

    #[test]
    fn revert_hunk_reverts_only_selected_hunk_in_local_worktree() {
        use crate::diff::patch_builder::{
            DiffLineType, FilePatch, UnifiedDiffHunk, UnifiedDiffLine,
        };

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let run_git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(root)
                .output_locked()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.email", "test@example.com"]);
        run_git(&["config", "user.name", "Test User"]);
        // Reverting a hunk is a guarded write, so the worktree must be trusted.
        crate::test_support::trust_repo(root);

        let file = root.join("sample.txt");
        let original = (1..=12).map(|n| format!("line {n}\n")).collect::<String>();
        std::fs::write(&file, &original).unwrap();
        run_git(&["add", "sample.txt"]);
        run_git(&["commit", "-m", "initial"]);

        // Modify two separate regions of the file so we can revert only the second hunk.
        let modified = "line 1\nfirst edit\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\nline 9\nline 10\nsecond edit\nline 11\nline 12\n";
        std::fs::write(&file, modified).unwrap();

        let second_hunk_patch = FilePatch {
            old_path: "sample.txt".into(),
            new_path: "sample.txt".into(),
            hunks: vec![UnifiedDiffHunk {
                old_start: 11,
                old_lines: 4,
                new_start: 10,
                new_lines: 3,
                header: "@@ -11,4 +10,3 @@".into(),
                lines: vec![
                    UnifiedDiffLine {
                        line_type: DiffLineType::Context,
                        old_line_no: Some(10),
                        new_line_no: Some(11),
                        content: "line 10".into(),
                        is_selected: false,
                        no_newline: false,
                    },
                    UnifiedDiffLine {
                        line_type: DiffLineType::Addition,
                        old_line_no: None,
                        new_line_no: Some(12),
                        content: "second edit".into(),
                        is_selected: true,
                        no_newline: false,
                    },
                    UnifiedDiffLine {
                        line_type: DiffLineType::Context,
                        old_line_no: Some(11),
                        new_line_no: Some(13),
                        content: "line 11".into(),
                        is_selected: false,
                        no_newline: false,
                    },
                    UnifiedDiffLine {
                        line_type: DiffLineType::Context,
                        old_line_no: Some(12),
                        new_line_no: Some(14),
                        content: "line 12".into(),
                        is_selected: false,
                        no_newline: false,
                    },
                ],
            }],
        };

        let target = MaviTarget::Local {
            root: root.to_string_lossy().into_owned(),
        };
        revert_hunk_for_target(&target, &second_hunk_patch).expect("second hunk reverts cleanly");

        let after = std::fs::read_to_string(&file).unwrap();
        assert!(after.contains("first edit\n"), "first hunk must remain");
        assert!(
            !after.contains("second edit\n"),
            "second hunk must be reverted"
        );
    }

    #[test]
    fn remote_diff_redacts_multiline_pem_private_key_blocks() {
        for (label, line1, line2) in [
            ("RSA", "rsa_ssh_diff_body_1", "rsa_ssh_diff_body_2"),
            ("EC", "ec_ssh_diff_body_1", "ec_ssh_diff_body_2"),
            (
                "OPENSSH",
                "openssh_ssh_diff_body_1",
                "openssh_ssh_diff_body_2",
            ),
        ] {
            let raw = format!(
                "@@ -0,0 +1,4 @@\n+-----BEGIN {label} PRIVATE KEY-----\n+{line1}\n+{line2}\n+-----END {label} PRIVATE KEY-----\n+after = true\n"
            );
            let patch = super::ssh::redact_remote_diff(raw.as_bytes());
            assert!(
                !patch.contains(line1) && !patch.contains(line2),
                "{label} PEM body leaked in SSH diff: {patch}"
            );
            assert!(
                patch.contains("<private key redacted>"),
                "expected placeholder in SSH diff for {label} PEM: {patch}"
            );
            assert!(patch.contains("+after = true"));
        }
    }

    fn enforced_with_posture(
        posture: crate::isolation::policy::IsolationPosture,
    ) -> crate::isolation::effective::EnforcedIsolationPolicy {
        let policy = crate::isolation::policy::IsolationPolicy {
            posture,
            ..Default::default()
        };
        crate::isolation::effective::EnforcedIsolationPolicy {
            saved_policy: policy.clone(),
            policy,
            violations: Vec::new(),
            floor: None,
            trust_level: crate::isolation::effective::FloorTrustLevel::EnterpriseEnforced,
            org_id: Some("acme".into()),
        }
    }

    #[test]
    fn contained_posture_rejects_bypass_omits_allow_bypass_switch_and_injects_claude_settings() {
        use crate::isolation::policy::IsolationPosture;

        let tmp = tempfile::tempdir().unwrap();
        let enforced = enforced_with_posture(IsolationPosture::Contained);

        // Bypass at start is rejected even when acknowledged.
        for ack in [false, true] {
            let mut req = request("bypass", ack);
            req.repo_path = Some(tmp.path().to_string_lossy().into_owned());
            let err = start_with_policy(&MaviState::default(), req, Arc::new(|_, _| {}), &enforced)
                .expect_err("bypass must be rejected under Contained posture");
            assert!(
                err.message().contains("Bypass mode is prohibited"),
                "ack={ack}: {}",
                err.message()
            );
        }

        // Supervised mode under Contained omits `--allow-dangerously-skip-permissions`
        // and injects `--settings` with sandbox + permissions.disableBypassPermissionsMode.
        let args = claude_args_with_policy(
            &request("ask", false),
            None,
            Some(tmp.path()),
            &enforced.policy,
        )
        .expect("ask mode under Contained should build args");
        assert!(
            !args.iter().any(|a| a == ALLOW_BYPASS_SWITCH),
            "Contained Claude args must omit {ALLOW_BYPASS_SWITCH}: {args:?}"
        );
        let settings_pos = args
            .iter()
            .position(|a| a == "--settings")
            .expect("Contained Claude args must include --settings");
        let settings: serde_json::Value =
            serde_json::from_str(&args[settings_pos + 1]).expect("--settings is JSON");
        assert_eq!(settings["sandbox"]["enabled"], true);
        assert_eq!(
            settings["permissions"]["disableBypassPermissionsMode"],
            "disable"
        );
        assert!(
            settings["permissions"]["deny"]
                .as_array()
                .is_some_and(|arr| !arr.is_empty()),
            "expected non-empty deny rules in --settings"
        );
    }

    #[test]
    fn live_set_mode_rejects_bypass_under_non_native_posture() {
        use crate::isolation::policy::IsolationPosture;

        let local = MaviTarget::Local { root: "/r".into() };
        for posture in [IsolationPosture::Contained, IsolationPosture::Container] {
            let err = check_mode_for_posture(&local, true, "bypass", posture)
                .expect_err("live bypass must be rejected under isolated posture");
            assert!(
                err.contains("Bypass mode is prohibited"),
                "{posture:?}: {err}"
            );
            assert!(check_mode_for_posture(&local, true, "ask", posture).is_ok());
            assert!(check_mode_for_posture(&local, true, "edit", posture).is_ok());
        }
        assert!(check_mode_for_posture(&local, true, "bypass", IsolationPosture::Native).is_ok());
    }

    #[test]
    fn container_posture_refuses_local_mavi_start_fail_closed() {
        use crate::isolation::policy::IsolationPosture;

        let tmp = tempfile::tempdir().unwrap();
        let enforced = enforced_with_posture(IsolationPosture::Container);
        let state = MaviState::default();
        for backend in [MaviBackend::Claude, MaviBackend::Codex, MaviBackend::Acp] {
            let mut req = request("ask", false);
            req.repo_path = Some(tmp.path().to_string_lossy().into_owned());
            req.backend = backend;
            let err = start_with_policy(&state, req, Arc::new(|_, _| {}), &enforced)
                .expect_err("local Mavi start must fail closed under Container posture");
            assert!(
                err.message().contains("container") && err.message().contains("terminal lane"),
                "{backend:?}: {}",
                err.message()
            );
        }
        assert!(state.sessions.lock().unwrap().is_empty());
        assert!(state.starting.lock().unwrap().is_empty());
    }

    fn enforced_with_floor(
        posture: crate::isolation::policy::IsolationPosture,
        floor_min_posture: Option<crate::isolation::policy::IsolationPosture>,
    ) -> crate::isolation::effective::EnforcedIsolationPolicy {
        let mut enforced = enforced_with_posture(posture);
        enforced.floor =
            floor_min_posture.map(
                |min_posture| crate::isolation::policy::EnterprisePostureFloor {
                    min_posture,
                    mandatory_deny_read: Vec::new(),
                    allowed_domains_cap: Vec::new(),
                    allow_break_glass_devcontainer: false,
                    ..Default::default()
                },
            );
        enforced
    }

    #[test]
    fn start_refuses_ssh_under_verified_non_native_enterprise_floor() {
        use crate::isolation::policy::IsolationPosture;

        let state = MaviState::default();
        for floor_posture in [IsolationPosture::Contained, IsolationPosture::Container] {
            let enforced = enforced_with_floor(floor_posture, Some(floor_posture));
            let mut req = request("ask", false);
            req.host = Some("devbox".into());
            req.dir = Some("~/repo".into());
            let err = start_with_policy(&state, req, Arc::new(|_, _| {}), &enforced)
                .expect_err("SSH must be refused under a non-Native enterprise floor");
            assert!(
                err.message().contains("SSH") && err.message().contains(floor_posture.as_str()),
                "unexpected error for {floor_posture:?}: {}",
                err.message()
            );
        }
        assert!(state.sessions.lock().unwrap().is_empty());
        assert!(state.starting.lock().unwrap().is_empty());
    }

    #[test]
    fn ssh_floor_gate_refuses_only_under_a_non_native_floor() {
        use crate::isolation::policy::IsolationPosture;

        // No floor, or a Native floor: SSH threads may start, switch and reconnect.
        assert!(refuse_ssh_under_floor(
            &enforced_with_floor(IsolationPosture::Native, None),
            "start"
        )
        .is_ok());
        assert!(refuse_ssh_under_floor(
            &enforced_with_floor(IsolationPosture::Contained, None),
            "switch modes"
        )
        .is_ok());
        assert!(refuse_ssh_under_floor(
            &enforced_with_floor(IsolationPosture::Native, Some(IsolationPosture::Native)),
            "reconnect"
        )
        .is_ok());
        // A verified non-Native floor refuses every step.
        for floor_posture in [IsolationPosture::Contained, IsolationPosture::Container] {
            let enforced = enforced_with_floor(floor_posture, Some(floor_posture));
            for action in ["start", "switch modes", "reconnect"] {
                let err = refuse_ssh_under_floor(&enforced, action).unwrap_err();
                assert!(
                    err.contains(action) && err.contains(floor_posture.as_str()),
                    "{floor_posture:?}/{action}: {err}"
                );
            }
        }
    }
}
