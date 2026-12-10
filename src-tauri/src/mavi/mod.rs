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
pub mod codex;
pub mod history;
pub mod session;
pub mod ssh;
pub mod summary;
pub(crate) mod wire;
pub(crate) mod worktree;

pub use wire::{MaviAttachmentInfo, MaviAttachmentInput};

use crate::commands::off_thread;
use crate::ipc_error::{CommandError, IpcError};
use serde::{Deserialize, Serialize};
pub use session::MaviBackend;
use session::{MaviSummary, MaviTarget, Session};
use std::collections::HashMap;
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
}

/// Stops every agent. Called when the app exits, so no agent outlives it:
/// the grace period is waited here (a detached thread would not outlive the
/// app), then whatever is left is killed.
pub fn stop_all(state: &MaviState) {
    let live: Vec<Arc<Session>> = state
        .all()
        .into_iter()
        .filter(|s| !s.has_exited())
        .collect();
    for session in &live {
        session.stop();
    }
    let deadline = std::time::Instant::now() + session::STOP_GRACE;
    while std::time::Instant::now() < deadline && live.iter().any(|s| !s.has_exited()) {
        std::thread::sleep(Duration::from_millis(50));
    }
    for session in &live {
        session.kill_now();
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
    /// A conversation to continue.
    #[serde(default)]
    resume: Option<String>,
    /// The page's thread key (a UUID, stable across resumes). On a local start
    /// it becomes the agent's orchestrate owner key.
    #[serde(default)]
    thread_key: Option<String>,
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
) -> Result<Vec<String>, String> {
    let mut req = base.clone();
    if let Some(id) = observed_conv_id {
        req.resume = Some(id.to_owned());
    }
    req.mode = current_mode.to_owned();
    refuse_unattended_remote(&req.mode)?;
    claude_args(&req)
}

fn claude_args(request: &StartRequest) -> Result<Vec<String>, String> {
    let mode = request.mode.trim();
    if mode.is_empty() {
        return Err("Unsupported provider permission mode.".into());
    }
    // An unanswered question is not consent, and a terminal agent waiting on
    // the person must be named to them: said to the agent up front.
    let mut args: Vec<String> = vec![
        "--append-system-prompt".to_owned(),
        wire::AGENT_GUIDANCE.to_owned(),
    ];
    // A remote agent never gets the switch that lets a live control request
    // move it into bypass: the mode refusal is Waylode's, this is the agent's
    // own second wall (spec 004 [T-06]).
    let remote = request.host.is_some();
    args.extend(
        CLAUDE_STRUCTURED
            .iter()
            .filter(|flag| !(remote && **flag == ALLOW_BYPASS_SWITCH))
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
    let expanded = crate::workbench::terminal_command::apply_permission_mode(
        Some("claude"),
        Some(mode),
        request.acknowledged,
        Some(args),
    )?;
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

/// Merges a key/value entry into a `--settings <json>` argument in `args`,
/// creating `--settings` if absent. Mirrors `terminal_command::merge_settings_value_into_args`.
fn merge_mavi_claude_settings(
    args: &mut Vec<String>,
    key: &str,
    value: serde_json::Value,
) -> Result<(), String> {
    if let Some(pos) = args.iter().position(|a| a == "--settings") {
        let existing_raw = args
            .get(pos + 1)
            .ok_or_else(|| "malformed --settings argument".to_owned())?;
        let mut obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(existing_raw)
                .map_err(|e| format!("failed to parse existing --settings JSON: {e}"))?;
        obj.insert(key.to_owned(), value);
        args[pos + 1] = serde_json::Value::Object(obj).to_string();
    } else {
        let mut obj = serde_json::Map::new();
        obj.insert(key.to_owned(), value);
        args.push("--settings".to_owned());
        args.push(serde_json::Value::Object(obj).to_string());
    }
    Ok(())
}

/// Prepared Mavi isolation outcome for a local session.
pub(crate) struct PreparedMaviIsolation {
    pub effective: crate::isolation::policy::EffectiveIsolation,
    pub cleanup: Option<Box<dyn FnOnce() + Send>>,
    /// When `Some`, replaces the host command with an isolated wrapper command
    /// (OS sandbox or container `exec -i`).
    pub wrapped_command: Option<Command>,
}

/// Resolves and applies Waylode's runtime isolation (`Contained` or `Container`)
/// for a local Mavi Claude stream-json session.
///
/// - `Native`: leaves `args` unchanged.
/// - `Contained`: uses `resolve_contained_strategy` (`ProviderClaude`) to inject
///   `sandbox` and `permissions` into `--settings` JSON and strips
///   `--allow-dangerously-skip-permissions`. Never double-wraps in Seatbelt/bwrap.
/// - `Container`: audits `.devcontainer/devcontainer.json`, starts an ephemeral
///   container lane on an Option A shallow clone via `select_container_backend`,
///   and returns a `<runtime> exec -i <container> claude ...` command with a
///   teardown guard.
pub(crate) fn apply_mavi_claude_isolation<F>(
    args: &mut Vec<String>,
    repo_root: &Path,
    mode: &str,
    lane_id: &str,
    policy: &crate::isolation::policy::IsolationPolicy,
    select_container_backend: F,
) -> Result<PreparedMaviIsolation, String>
where
    F: FnOnce(
        crate::isolation::policy::ContainerRuntimeKind,
    ) -> Result<Box<dyn crate::isolation::backend::ContainerBackend>, String>,
{
    use crate::isolation::policy::{
        EffectiveIsolation, IsolationPosture, IsolationSpawnSpec, SandboxOwner,
    };
    use crate::isolation::provider_sandbox::{
        detect_git_common_dir_best_effort, reject_bypass_args, resolve_contained_strategy,
    };

    let git_common_dir = detect_git_common_dir_best_effort(repo_root);
    let home_dir = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);

    match policy.posture {
        IsolationPosture::Native => Ok(PreparedMaviIsolation {
            effective: EffectiveIsolation {
                owner: SandboxOwner::None,
                posture: IsolationPosture::Native,
                runtime: policy.runtime,
                egress_mode: policy.egress.mode,
                limits: policy.limits.sanitized(),
                degraded_reason: None,
            },
            cleanup: None,
            wrapped_command: None,
        }),
        IsolationPosture::Contained => {
            args.retain(|flag| flag != ALLOW_BYPASS_SWITCH);
            reject_bypass_args(args)?;
            let strategy = resolve_contained_strategy(
                Some("claude"),
                Some(mode),
                repo_root,
                git_common_dir.as_deref(),
                policy,
                home_dir.as_deref(),
            )?;
            for (key, value) in strategy.claude_settings_entries() {
                merge_mavi_claude_settings(args, key, value)?;
            }
            let effective = strategy.spawn_spec.effective();
            Ok(PreparedMaviIsolation {
                effective,
                cleanup: None,
                wrapped_command: None,
            })
        }
        IsolationPosture::Container => {
            args.retain(|flag| flag != ALLOW_BYPASS_SWITCH);
            reject_bypass_args(args)?;
            let strict = !policy.break_glass_devcontainer;
            let audit =
                crate::isolation::devcontainer::audit_devcontainer_in_repo(repo_root, strict)?;
            if audit.found && !audit.admitted {
                return Err(
                    "Repository devcontainer configuration was rejected by hardened isolation policy."
                        .into(),
                );
            }
            let image = audit
                .safe_image
                .clone()
                .ok_or_else(|| {
                    "Container posture for Mavi requires an admitted .devcontainer/devcontainer.json image with the agent CLI installed."
                        .to_owned()
                })?;
            let backend = select_container_backend(policy.runtime)?;
            let runtime_kind = backend.kind();
            let cli_binary = runtime_kind.cli_binary().unwrap_or("docker").to_owned();

            let lane_branch = format!("waylode-lane/{lane_id}");
            if !crate::isolation::git_boundary::is_safe_lane_branch(&lane_branch) {
                return Err(format!(
                    "refusing unsafe container lane branch '{lane_branch}'"
                ));
            }
            let lane_root = crate::isolation::git_boundary::default_container_lane_root(lane_id);
            let clone_dir = lane_root.join("workspace");
            std::fs::create_dir_all(&lane_root)
                .map_err(|e| format!("failed to create container lane dir: {e}"))?;
            let isolated_git = match crate::isolation::git_boundary::prepare_isolated_shallow_clone(
                repo_root,
                &clone_dir,
                &lane_branch,
            ) {
                Ok(lane) => lane,
                Err(err) => {
                    let _ = std::fs::remove_dir_all(&lane_root);
                    return Err(err);
                }
            };

            let repo_hash =
                crate::isolation::backend::short_repo_hash(&repo_root.to_string_lossy());
            let launch_cfg = crate::isolation::backend::ContainerLaunchConfig {
                lane_id: lane_id.to_owned(),
                boot_id: crate::isolation::reconcile::current_boot_id().to_owned(),
                repo_hash,
                image,
                workspace_host_path: isolated_git.clone_dir,
                git_common_dir: git_common_dir.clone(),
                limits: policy.limits.sanitized(),
                egress: policy.egress.clone(),
                egress_proxy_addr: None,
                env: HashMap::new(),
                command: vec!["sleep".to_owned(), "infinity".to_owned()],
                extra_ro_mounts: Vec::new(),
                use_linux_named_caches: true,
            };
            if let Err(err) = backend.start_lane(&launch_cfg) {
                let _ = std::fs::remove_dir_all(&lane_root);
                return Err(err);
            }

            let container_name = crate::isolation::backend::container_name_for_lane(lane_id);
            let mut exec_cmd = Command::new(&cli_binary);
            exec_cmd
                .arg("exec")
                .arg("-i")
                .arg("-w")
                .arg("/workspace")
                .arg(&container_name)
                .arg("claude")
                .args(args.iter());

            let owner = match runtime_kind {
                crate::isolation::policy::ContainerRuntimeKind::AppleContainer => {
                    SandboxOwner::AppleMicrovm
                }
                crate::isolation::policy::ContainerRuntimeKind::RemoteSsh => {
                    SandboxOwner::RemoteContainer
                }
                _ => SandboxOwner::OciContainer,
            };
            let spec = IsolationSpawnSpec {
                posture: IsolationPosture::Container,
                owner,
                runtime: runtime_kind,
                egress: policy.egress.clone(),
                limits: policy.limits.sanitized(),
                repo_root: Some(repo_root.to_string_lossy().into_owned()),
                git_common_dir: git_common_dir.map(|p| p.to_string_lossy().into_owned()),
                deny_read: policy.deny_read.clone(),
                deny_write: policy.deny_write.clone(),
                allow_write: policy.writable_roots.clone(),
                claude_settings_json: None,
                devcontainer_path: audit.path,
                lane_id: Some(lane_id.to_owned()),
                provider: Some("claude".to_owned()),
                egress_proxy_addr: None,
                degraded_reason: None,
            };
            let cleanup_lane = lane_id.to_owned();
            let cleanup_root = lane_root;
            let cleanup: Box<dyn FnOnce() + Send> = Box::new(move || {
                if let Ok(b) = crate::isolation::backend::select_backend(runtime_kind) {
                    let _ = b.stop_lane(&cleanup_lane);
                }
                let _ = std::fs::remove_dir_all(&cleanup_root);
            });

            Ok(PreparedMaviIsolation {
                effective: spec.effective(),
                cleanup: Some(cleanup),
                wrapped_command: Some(exec_cmd),
            })
        }
    }
}

/// Applies Waylode's runtime isolation policy to a local Mavi ACP launcher config.
///
/// Sandbox-less custom ACP binaries are wrapped via `os_sandbox::wrap_command`
/// under `Contained` posture (never double-wrapping provider-owned sandboxes).
pub(crate) fn apply_mavi_acp_isolation(
    cfg: &mut crate::acp::AcpLaunchConfig,
    repo_root: &Path,
    mode: &str,
    policy: &crate::isolation::policy::IsolationPolicy,
) -> Result<crate::isolation::policy::EffectiveIsolation, String> {
    use crate::isolation::policy::{EffectiveIsolation, IsolationPosture, SandboxOwner};
    use crate::isolation::provider_sandbox::{
        detect_git_common_dir_best_effort, reject_bypass_args, resolve_contained_strategy,
    };

    match policy.posture {
        IsolationPosture::Native => Ok(EffectiveIsolation {
            owner: SandboxOwner::None,
            posture: IsolationPosture::Native,
            runtime: policy.runtime,
            egress_mode: policy.egress.mode,
            limits: policy.limits.sanitized(),
            degraded_reason: None,
        }),
        IsolationPosture::Contained => {
            reject_bypass_args(&cfg.args)?;
            let git_common_dir = detect_git_common_dir_best_effort(repo_root);
            let home_dir = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from);
            let strategy = resolve_contained_strategy(
                Some(&cfg.program),
                Some(mode),
                repo_root,
                git_common_dir.as_deref(),
                policy,
                home_dir.as_deref(),
            )?;
            if strategy.needs_os_sandbox {
                let wrapped = crate::isolation::os_sandbox::wrap_command(
                    &cfg.program,
                    &cfg.args,
                    &strategy.spawn_spec,
                )?;
                cfg.program = wrapped.program;
                cfg.args = wrapped.args;
                for (k, v) in wrapped.env {
                    cfg.env.insert(k, v);
                }
                for stripped in crate::isolation::os_sandbox::SANDBOX_STRIPPED_ENV_VARS
                    .iter()
                    .chain(wrapped.env_remove.iter())
                {
                    cfg.env.remove(*stripped);
                }
            }
            Ok(strategy.spawn_spec.effective())
        }
        IsolationPosture::Container => {
            reject_bypass_args(&cfg.args)?;
            let strict = !policy.break_glass_devcontainer;
            let audit =
                crate::isolation::devcontainer::audit_devcontainer_in_repo(repo_root, strict)?;
            if audit.found && !audit.admitted {
                return Err(
                    "Repository devcontainer configuration was rejected by hardened isolation policy."
                        .into(),
                );
            }
            let backend = crate::isolation::backend::select_backend(policy.runtime)?;
            let owner = match backend.kind() {
                crate::isolation::policy::ContainerRuntimeKind::AppleContainer => {
                    SandboxOwner::AppleMicrovm
                }
                crate::isolation::policy::ContainerRuntimeKind::RemoteSsh => {
                    SandboxOwner::RemoteContainer
                }
                _ => SandboxOwner::OciContainer,
            };
            Ok(EffectiveIsolation {
                owner,
                posture: IsolationPosture::Container,
                runtime: backend.kind(),
                egress_mode: policy.egress.mode,
                limits: policy.limits.sanitized(),
                degraded_reason: None,
            })
        }
    }
}

fn start(
    state: &MaviState,
    request: StartRequest,
    emit: session::Emit,
) -> Result<MaviSummary, CommandError> {
    if request.backend != MaviBackend::Claude && request.host.is_some() {
        return Err(CommandError::plain(
            "Codex and ACP Mavi threads currently run only in a local worktree.",
        ));
    }
    if request.host.is_some() {
        refuse_unattended_remote(&request.mode)?;
    }
    let isolation_policy = if request.host.is_none() {
        crate::isolation::effective::effective_isolation_policy().map_err(CommandError::plain)?
    } else {
        crate::isolation::policy::IsolationPolicy {
            posture: crate::isolation::policy::IsolationPosture::Native,
            ..crate::isolation::policy::IsolationPolicy::default()
        }
    };
    let mut claude_command_args = if request.backend == MaviBackend::Claude {
        Some(claude_args(&request)?)
    } else {
        None
    };
    let id = format!(
        "mavi-{}-{}",
        session::now_ms(),
        state.counter.fetch_add(1, Ordering::Relaxed)
    );
    let mut claude_isolation: Option<PreparedMaviIsolation> = None;
    let (target, claude_command) = match (&request.repo_path, &request.host) {
        (Some(repo), None) => {
            let root = worktree_root(repo)?;
            crate::repository_trust::require(&root)?;
            // Trust is judged on the canonical spelling; the agent and its
            // reports use the ordinary one (no `\\?\` prefix on Windows),
            // so that is the root its paths are matched against.
            let root_text = crate::engine::process::plain_path_text(&root.to_string_lossy());
            let cmd = if let Some(args) = claude_command_args.as_mut() {
                let prepared = apply_mavi_claude_isolation(
                    args,
                    Path::new(&root_text),
                    &request.mode,
                    &id,
                    &isolation_policy,
                    crate::isolation::backend::select_backend,
                )
                .map_err(CommandError::plain)?;
                let mut command = if let Some(wrapped) = prepared.wrapped_command {
                    wrapped
                } else {
                    let (program, path) = resolve("claude")?;
                    let mut c = command_for(&program, path);
                    c.args(args.iter()).current_dir(&root_text);
                    c
                };
                if let Some(owner) = owner_key_for(&request) {
                    command.env(crate::terminal::orchestrate::ORCHESTRATE_CALLER_ENV, owner);
                }
                claude_isolation = Some(PreparedMaviIsolation {
                    effective: prepared.effective,
                    cleanup: prepared.cleanup,
                    wrapped_command: None,
                });
                Some(command)
            } else {
                None
            };
            (MaviTarget::Local { root: root_text }, cmd)
        }
        (None, Some(host)) => {
            let args = claude_command_args.as_ref().ok_or_else(|| {
                CommandError::plain("SSH is supported only for Claude Mavi threads.")
            })?;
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
            let (program, path) = resolve("ssh")?;
            let mut command = ssh_command(&program, path);
            command.args(ssh::ssh_args(
                host,
                &ssh::remote_command(&dir, "claude", args),
            ));
            (
                MaviTarget::Ssh {
                    host: host.clone(),
                    dir,
                },
                Some(command),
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
    let mode = request.mode.trim().to_owned();
    let model = request.model.clone().filter(|m| !m.trim().is_empty());
    if let Some(m) = model.as_deref() {
        crate::workbench::terminal_command::validate_model_id("model", m)?;
    }

    let session = match request.backend {
        MaviBackend::Claude => {
            let args = claude_command_args.expect("claude args built");
            let command = claude_command.expect("claude command built");
            let mut history = earlier_turns(&request, &target)?;
            history.resumed = resume_id;
            let reconnect = match &target {
                MaviTarget::Local { .. } => None,
                MaviTarget::Ssh { host, dir } => {
                    let host = host.clone();
                    let dir = dir.clone();
                    let base_request = request.clone();
                    let _ = args;
                    let factory: session::ReconnectFactory =
                        Arc::new(move |observed_conv_id, current_mode| {
                            let args =
                                reconnect_args(&base_request, observed_conv_id, current_mode)?;
                            let (program, path) = resolve("ssh")?;
                            let mut command = ssh_command(&program, path);
                            command.args(ssh::ssh_args(
                                &host,
                                &ssh::remote_command(&dir, "claude", &args),
                            ));
                            Ok(command)
                        });
                    Some(session::ReconnectPolicy {
                        delays: ssh::SSH_RECONNECT_DELAYS.to_vec(),
                        factory,
                    })
                }
            };
            let s = Session::spawn_with_reconnect(
                id.clone(),
                target,
                mode,
                model,
                command,
                emit,
                history,
                reconnect,
            )?;
            if let Some(iso) = claude_isolation {
                s.set_isolation(iso.effective, iso.cleanup);
            }
            s
        }
        MaviBackend::Codex => {
            let (approval_policy, sandbox_mode) =
                codex::codex_policy_for_mode(&mode, request.acknowledged)?;
            if isolation_policy.posture != crate::isolation::policy::IsolationPosture::Native
                && sandbox_mode
                    == crate::remote::codex_app_server::CodexSandboxMode::DangerFullAccess
            {
                return Err(CommandError::plain(
                    "Refusing bypass/danger-full-access Codex mode under isolated posture.",
                ));
            }
            let (program, _) = resolve("codex")?;
            let MaviTarget::Local { root } = &target else {
                return Err(CommandError::plain("Codex requires a local worktree."));
            };
            let effective_iso = match isolation_policy.posture {
                crate::isolation::policy::IsolationPosture::Native => {
                    crate::isolation::policy::EffectiveIsolation {
                        owner: crate::isolation::policy::SandboxOwner::None,
                        posture: crate::isolation::policy::IsolationPosture::Native,
                        runtime: isolation_policy.runtime,
                        egress_mode: isolation_policy.egress.mode,
                        limits: isolation_policy.limits.sanitized(),
                        degraded_reason: None,
                    }
                }
                crate::isolation::policy::IsolationPosture::Contained => {
                    let git_common_dir =
                        crate::isolation::provider_sandbox::detect_git_common_dir_best_effort(
                            Path::new(root),
                        );
                    let home_dir = std::env::var_os("HOME")
                        .or_else(|| std::env::var_os("USERPROFILE"))
                        .map(PathBuf::from);
                    let strategy = crate::isolation::provider_sandbox::resolve_contained_strategy(
                        Some("codex"),
                        Some(&mode),
                        Path::new(root),
                        git_common_dir.as_deref(),
                        &isolation_policy,
                        home_dir.as_deref(),
                    )
                    .map_err(CommandError::plain)?;
                    strategy.spawn_spec.effective()
                }
                crate::isolation::policy::IsolationPosture::Container => {
                    let strict = !isolation_policy.break_glass_devcontainer;
                    let audit = crate::isolation::devcontainer::audit_devcontainer_in_repo(
                        Path::new(root),
                        strict,
                    )
                    .map_err(CommandError::plain)?;
                    if audit.found && !audit.admitted {
                        return Err(CommandError::plain(
                            "Repository devcontainer configuration was rejected by hardened isolation policy.",
                        ));
                    }
                    let backend =
                        crate::isolation::backend::select_backend(isolation_policy.runtime)
                            .map_err(CommandError::plain)?;
                    let owner = match backend.kind() {
                        crate::isolation::policy::ContainerRuntimeKind::AppleContainer => {
                            crate::isolation::policy::SandboxOwner::AppleMicrovm
                        }
                        crate::isolation::policy::ContainerRuntimeKind::RemoteSsh => {
                            crate::isolation::policy::SandboxOwner::RemoteContainer
                        }
                        _ => crate::isolation::policy::SandboxOwner::OciContainer,
                    };
                    crate::isolation::policy::EffectiveIsolation {
                        owner,
                        posture: crate::isolation::policy::IsolationPosture::Container,
                        runtime: backend.kind(),
                        egress_mode: isolation_policy.egress.mode,
                        limits: isolation_policy.limits.sanitized(),
                        degraded_reason: None,
                    }
                }
            };
            let mut cfg =
                crate::remote::codex_app_server::CodexLaunchConfig::default_for_repo(root);
            cfg.program = PathBuf::from(program);
            cfg.approval_policy = approval_policy;
            cfg.sandbox_mode = sandbox_mode;
            let s = Session::spawn_codex(id.clone(), target, mode, model, cfg, emit, resume_id)?;
            s.set_isolation(effective_iso, None);
            s
        }
        MaviBackend::Acp => {
            let launcher_id = request
                .launcher_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CommandError::plain("Select an ACP custom launcher profile first.")
                })?;
            let profile = crate::tool_config::custom_launcher(launcher_id).ok_or_else(|| {
                CommandError::plain(format!("Unknown custom launcher '{launcher_id}'."))
            })?;
            if profile.mode != crate::tool_config::CustomLauncherMode::Acp {
                return Err(CommandError::plain(format!(
                    "Custom launcher '{launcher_id}' is configured for Terminal mode, not ACP."
                )));
            }
            let MaviTarget::Local { root } = &target else {
                return Err(CommandError::plain("ACP requires a local worktree."));
            };
            let cwd = root.clone();
            let mut cfg = crate::acp::AcpLaunchConfig::new(profile.binary, &cwd);
            cfg.args = profile.args;
            cfg.env = profile.env;
            let effective_iso =
                apply_mavi_acp_isolation(&mut cfg, Path::new(&cwd), &mode, &isolation_policy)
                    .map_err(CommandError::plain)?;
            let s = Session::spawn_acp(id.clone(), target, mode, model, cfg, cwd, emit)?;
            s.set_isolation(effective_iso, None);
            s
        }
    };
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
                history::MaviTranscriptState::Found => Ok(history::load(root, &id)
                    .unwrap_or_else(|reason| history::unavailable(&reason))),
                history::MaviTranscriptState::Elsewhere => Err(CommandError::plain(
                    found.reason.unwrap_or_else(|| "This conversation belongs to another directory.".into()),
                )),
                _ => Ok(history::unavailable(
                    found.reason.as_deref().unwrap_or("The transcript could not be found."),
                )),
            }
        }
        MaviTarget::Ssh { host, dir } => match history::load_remote(host, dir, &id) {
            Ok(history::RemoteLoad::Loaded(history)) => Ok(history),
            Ok(history::RemoteLoad::Elsewhere) => Err(CommandError::plain(
                "Claude Code saved this conversation for another directory on the host; it can only continue there.",
            )),
            Err(reason) => Ok(history::unavailable(&reason)),
        },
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

/// Changes a running thread's permission mode live over the control stream.
#[tauri::command(async)]
pub async fn cmd_mavi_set_mode(
    state: tauri::State<'_, MaviState>,
    id: String,
    mode: String,
    acknowledged: Option<bool>,
) -> Result<MaviSummary, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let trimmed = mode.trim().to_owned();
        let session = state.get(&id)?;
        check_mode_for(&session.target, &trimmed)?;
        let wire_mode = crate::workbench::terminal_command::claude_control_permission_mode(
            &trimmed,
            acknowledged.unwrap_or(false),
        )?;
        Ok(session.set_mode(trimmed, wire_mode)?)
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
            MaviTarget::Ssh { host, dir } => {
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
                    &ssh::remote_diff_command(dir, &path),
                    Duration::from_secs(30),
                    worktree::MAX_DIFF_BYTES,
                )?;
                if !ok && bytes.is_empty() {
                    return Err(CommandError::plain(
                        "Couldn't read that file's diff from the host.",
                    ));
                }
                let patch = dc_redact::redact_secrets(&String::from_utf8_lossy(&bytes));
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

/// The concrete hosts in `~/.ssh/config`.
#[tauri::command(async)]
pub async fn cmd_mavi_ssh_hosts() -> Result<Vec<String>, IpcError> {
    off_thread(move || Ok(ssh::list_hosts())).await
}

/// Whether Mavi can run in `dir` on `host`, as a typed answer.
#[tauri::command(async)]
pub async fn cmd_mavi_ssh_probe(host: String, dir: String) -> Result<ssh::MaviProbe, IpcError> {
    off_thread(move || Ok(ssh::probe(&host, &dir))).await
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

#[cfg(test)]
mod tests {
    use super::*;

    fn request(mode: &str, acknowledged: bool) -> StartRequest {
        StartRequest {
            repo_path: None,
            host: None,
            dir: None,
            mode: mode.into(),
            acknowledged,
            model: None,
            resume: None,
            thread_key: None,
            backend: MaviBackend::Claude,
            launcher_id: None,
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

    #[test]
    fn the_mode_comes_from_the_shared_policy_table() {
        let args = claude_args(&request("ask", false)).unwrap();
        assert_eq!(&args[..2], ["--permission-mode", "manual"]);
        assert!(args
            .iter()
            .any(|a| a == "--allow-dangerously-skip-permissions"));
        assert!(args.ends_with(&["--permission-prompt-tool".to_string(), "stdio".to_string()]));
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
            reconnect_args(&start, None, "inspect").unwrap(),
            inspect_args
        );
        // The observed conversation is resumed in the current mode.
        let conv = "0d235a3d-03cf-44a9-ad04-effb59321456";
        let resumed = reconnect_args(&start, Some(conv), "inspect").unwrap();
        assert!(resumed.iter().any(|a| a == conv), "{resumed:?}");
        let flag = |args: &[String]| {
            let at = args.iter().position(|a| a == "--permission-mode").unwrap();
            args[at + 1].clone()
        };
        assert_eq!(flag(&resumed), flag(&inspect_args));
        // A mode an ssh thread may not use is refused on reconnect too.
        for mode in ["bypass", "auto_review", "preapproved"] {
            assert_eq!(
                reconnect_args(&start, None, mode).unwrap_err(),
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
        // A running remote thread cannot switch into one either; a local one can.
        let ssh = MaviTarget::Ssh {
            host: "devbox".into(),
            dir: "~/repo".into(),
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

    #[test]
    fn mavi_claude_contained_posture_injects_provider_sandbox_without_double_wrapping() {
        let dir = tempfile::tempdir().unwrap();
        let policy = crate::isolation::policy::IsolationPolicy::default();
        assert_eq!(
            policy.posture,
            crate::isolation::policy::IsolationPosture::Contained
        );
        let mut args = vec![
            "-p".to_owned(),
            "--input-format".to_owned(),
            "stream-json".to_owned(),
            ALLOW_BYPASS_SWITCH.to_owned(),
        ];
        let prepared = apply_mavi_claude_isolation(
            &mut args,
            dir.path(),
            "ask",
            "mavi-test-1",
            &policy,
            |_| unreachable!("Contained posture must not select a container backend"),
        )
        .unwrap();
        assert_eq!(
            prepared.effective.owner,
            crate::isolation::policy::SandboxOwner::ProviderClaude
        );
        assert_eq!(
            prepared.effective.posture,
            crate::isolation::policy::IsolationPosture::Contained
        );
        // ProviderClaude must never be wrapped in an outer Seatbelt/bwrap command.
        assert!(prepared.wrapped_command.is_none());
        // Bypass switch must be stripped under Contained posture.
        assert!(!args.iter().any(|a| a == ALLOW_BYPASS_SWITCH));
        let settings_idx = args
            .iter()
            .position(|a| a == "--settings")
            .expect("Claude --settings injected");
        let parsed: serde_json::Value = serde_json::from_str(&args[settings_idx + 1]).unwrap();
        assert_eq!(parsed["sandbox"]["enabled"], true);
        assert_eq!(
            parsed["permissions"]["disableBypassPermissionsMode"],
            "disable"
        );
    }
}
