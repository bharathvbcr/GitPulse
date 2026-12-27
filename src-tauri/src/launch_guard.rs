// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared local agent launch guard pipeline and opaque [`LaunchPermit`] token.
//!
//! Every local agent launch in Waylode — Mavi chat threads, Campaigns,
//! Best-of-N races, workbench terminal launches, and orchestrated child
//! terminals — passes through [`AgentLaunchGuard::admit`] so all surfaces
//! enforce the same three ordered stages:
//!
//! 1. **Host-load admission** (`sysload::admit`), returning a typed
//!    `host_pressure` refusal under critical memory pressure without touching
//!    already-running sessions.
//! 2. **Trust & fail-closed preflight** (`TrustedRepoRoot::require` +
//!    `LaunchCoordinator::enforce_launch_gate`), with optional race-scoped
//!    exclusion so Best-of-N sibling lanes do not block one another while
//!    external claims and worktrees still block.
//! 3. **Provider collision-guard preparation** (`claude_hook`,
//!    `terminal_command::launch_collision_plan`,
//!    `terminal_command::apply_provider_collision_gate`, and session-scoped
//!    `GIT_CONFIG_*` `core.hooksPath` entries).
//!
//! Because [`LaunchPermit`] has a private constructor, low-level local spawn
//! helpers that require `&LaunchPermit` cannot bypass the guard pipeline at
//! compile time.

use crate::engine::agent_bus::{self, LaunchPreflightRequest};
use crate::hooks::COLLISION_GUARD_UNATTENDED_ENV;
use crate::ipc_error::{CommandError, IpcErrorKind};
use crate::preflight_policy::{
    LaunchCoordinator, LaunchGateOutcome, LaunchGateRefusal, LaunchGateRequest,
    PreflightScopeSource,
};
use crate::remote::codex_app_server::CodexLaunchConfig;
use crate::repository_trust::TrustedRepoRoot;
use crate::sysload::{self, Refused as PressureRefused, Site};
use crate::workbench::claude_hook::{self, CollisionGuardTransport, HookInjection};
use crate::workbench::terminal_command::{
    apply_provider_collision_gate, launch_collision_plan, merge_claude_settings,
    merge_env_overrides, LaunchOptions, COLLISION_HOOKS_PATH_ENV,
};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;

/// Typed refusal code emitted when a launch is blocked by collision preflight.
pub const COLLISION_BLOCKED_CODE: &str = "collision_blocked";

/// Typed refusal code emitted when host memory pressure sheds a launch.
pub const HOST_PRESSURE_CODE: &str = sysload::REFUSAL_CODE;

/// How the collision guard behaves when an edit collides with another active
/// agent or worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CollisionPolicy {
    /// Interactive session (chat thread or terminal): `"ask"` prompts the user.
    #[default]
    Interactive,
    /// Unattended runner (Campaigns, Best-of-N): `"ask"` decisions are turned
    /// into fail-closed `"deny"` outcomes so the agent never hangs waiting on a
    /// human.
    UnattendedFailClosed,
    /// Explicitly disabled (e.g. non-agent plain shell).
    Disabled,
}

/// Preflight configuration for a local agent launch evaluated by
/// [`AgentLaunchGuard`].
#[derive(Debug, Clone, Default)]
pub struct LaunchPreflightSpec {
    /// Target checkout path (defaults to `repo_root` when omitted).
    pub checkout_path: Option<PathBuf>,
    /// Optional target branch name.
    pub target_branch: Option<String>,
    /// Explicit candidate files, if known.
    pub candidate_files: Vec<String>,
    /// Explicit candidate symbols, if known.
    pub candidate_symbols: Vec<String>,
    /// Optional per-file symbol map.
    pub candidate_file_symbols: BTreeMap<String, Vec<String>>,
    /// Scope provenance.
    pub scope_source: PreflightScopeSource,
    /// Optional task identity and metadata for deterministic scope inference.
    pub task_id: Option<String>,
    pub task_title: Option<String>,
    pub task_description: Option<String>,
    /// Additional prompt/step text used for deterministic scope inference.
    pub extra_text: Vec<String>,
    /// Exclude claims belonging to this agent id.
    pub exclude_agent_id: Option<String>,
    /// Exclude claims belonging to this session id.
    pub exclude_session_id: Option<String>,
    /// Exclude claims belonging to this run id.
    pub exclude_run_id: Option<String>,
    /// Exclude sibling lanes belonging to this Best-of-N race id while still
    /// refusing external claims and worktrees.
    pub exclude_race_id: Option<String>,
    /// Whether this launch uses an isolated worktree.
    pub isolate_worktree: bool,
    /// Whether the caller explicitly requested an audited conflict override.
    pub override_conflicts: bool,
    /// Optional justification recorded when `override_conflicts` is true.
    pub override_reason: Option<String>,
    /// Caller surface label for audit logs (e.g. `"mavi.start"`, `"campaign.step"`).
    pub caller: String,
    /// Target label for audit logs.
    pub target_label: String,
}

/// Request submitted to [`AgentLaunchGuard::admit`] for any local agent launch.
#[derive(Debug, Clone)]
pub struct LaunchGuardRequest {
    /// Canonical repository or worktree root.
    pub repo_root: PathBuf,
    /// Provider identifier (`"claude"`, `"codex"`, `"acp"`, `"cursor"`, etc.).
    pub provider: String,
    /// Host-load governor admission site.
    pub site: Site,
    /// Optional preflight specification. When `Some`, Stage 2 runs
    /// `LaunchCoordinator::enforce_launch_gate`.
    pub preflight: Option<LaunchPreflightSpec>,
    /// Interactive vs unattended fail-closed collision policy.
    pub collision_policy: CollisionPolicy,
    /// Whether Claude Code `--settings` should use `chat_thread_hooks`
    /// (`collision-guard chat-thread`) instead of terminal `settings_hooks`.
    pub chat_thread: bool,
    /// Optional pre-resolved hook binary (useful when the caller already ran
    /// `claude_hook::for_launch` or in unit tests).
    pub(crate) hook_override: Option<HookInjection>,
}

/// Typed refusal returned when any stage of [`AgentLaunchGuard`] blocks a launch.
#[derive(Debug, Clone)]
pub enum LaunchGuardError {
    /// Stage 1: host memory/load pressure refused the launch (`"host_pressure"`).
    HostPressure(PressureRefused),
    /// Stage 2: repository is not trusted (`"repository_trust_required"`).
    RepositoryTrustRequired(CommandError),
    /// Stage 2: fail-closed preflight coordinator blocked the launch.
    PreflightBlocked(Box<LaunchGateRefusal>),
    /// Stage 3: provider collision-guard setup failed.
    HookSetupFailed(String),
}

impl LaunchGuardError {
    /// Stable machine-readable refusal code for unattended runners and callers.
    pub fn code(&self) -> &str {
        match self {
            Self::HostPressure(_) => HOST_PRESSURE_CODE,
            Self::RepositoryTrustRequired(_) => "repository_trust_required",
            Self::PreflightBlocked(refusal) => {
                if refusal.code == "preflight_conflict"
                    || refusal.verdict.as_ref().is_some_and(|v| v.blocked)
                {
                    COLLISION_BLOCKED_CODE
                } else {
                    refusal.code.as_str()
                }
            }
            Self::HookSetupFailed(_) => "hook_setup_failed",
        }
    }

    /// Raw preflight refusal code (`preflight_conflict`, `preflight_degraded`,
    /// `preflight_error`, `branch_held`, etc.), preserving workbench/IPC codes.
    pub fn raw_code(&self) -> &str {
        match self {
            Self::HostPressure(_) => HOST_PRESSURE_CODE,
            Self::RepositoryTrustRequired(_) => "repository_trust_required",
            Self::PreflightBlocked(refusal) => refusal.code.as_str(),
            Self::HookSetupFailed(_) => "hook_setup_failed",
        }
    }

    /// Human-readable refusal reason.
    pub fn message(&self) -> String {
        match self {
            Self::HostPressure(refused) => refused.message(),
            Self::RepositoryTrustRequired(err) => err.message().to_owned(),
            Self::PreflightBlocked(refusal) => refusal.reason.clone(),
            Self::HookSetupFailed(msg) => msg.clone(),
        }
    }

    /// Converts this refusal into a typed [`CommandError`] carrying structured
    /// detail (`{"code": ...}`) without losing `RepositoryTrustRequired` or
    /// `PreflightBlocked` IPC kinds.
    pub fn into_command_error(self) -> CommandError {
        match self {
            Self::HostPressure(refused) => CommandError::typed_with_detail(
                IpcErrorKind::Unclassified,
                refused.message(),
                json!({
                    "code": HOST_PRESSURE_CODE,
                    "site": refused.site.name(),
                    "deferrable": true,
                }),
            ),
            Self::RepositoryTrustRequired(err) => err,
            Self::PreflightBlocked(refusal) => {
                if let Some(err) = refusal.error {
                    if err.origin() == Some(IpcErrorKind::RepositoryTrustRequired)
                        || err.kind() == IpcErrorKind::RepositoryTrustRequired
                    {
                        return err;
                    }
                }
                let code = if refusal.code == "preflight_conflict"
                    || refusal.verdict.as_ref().is_some_and(|v| v.blocked)
                {
                    COLLISION_BLOCKED_CODE
                } else {
                    refusal.code.as_str()
                };
                CommandError::typed_with_detail(
                    IpcErrorKind::PreflightBlocked,
                    refusal.reason,
                    json!({
                        "code": code,
                        "raw_code": refusal.code,
                        "override_hint": refusal.policy.override_hint,
                    }),
                )
            }
            Self::HookSetupFailed(msg) => CommandError::plain(msg),
        }
    }
}

/// Extracts a typed launch refusal code (`"host_pressure"`,
/// `"collision_blocked"`, etc.) from a [`CommandError`] if present.
pub fn refusal_code_from_command_error(err: &CommandError) -> Option<String> {
    if let Some(code) = err
        .detail()
        .and_then(|d| d.get("code"))
        .and_then(serde_json::Value::as_str)
    {
        return Some(code.to_owned());
    }
    if err.kind() == IpcErrorKind::PreflightBlocked {
        return Some(COLLISION_BLOCKED_CODE.to_owned());
    }
    None
}

/// Opaque capability token minted exclusively by [`AgentLaunchGuard`].
///
/// Low-level local agent spawn helpers require `&LaunchPermit` so no local
/// launch path can bypass host-load admission, preflight, or collision-guard
/// preparation.
#[derive(Debug, Clone)]
pub struct LaunchPermit {
    /// Private unit field prevents struct literal construction outside this module.
    _sealed: (),
    trusted_repo: TrustedRepoRoot,
    provider: String,
    collision_policy: CollisionPolicy,
    hook_injection: HookInjection,
    claude_cli_flags: Vec<String>,
    env_overrides: Vec<(String, String)>,
    git_config_entries: Vec<(String, String)>,
    notices: Vec<String>,
    preflight_outcome: Option<LaunchGateOutcome>,
}

impl LaunchPermit {
    /// The verified repository trust token from Stage 2.
    pub fn trusted_repo(&self) -> &TrustedRepoRoot {
        &self.trusted_repo
    }

    /// Provider identifier this permit was minted for.
    pub fn provider(&self) -> &str {
        &self.provider
    }

    /// Collision policy enforced for this launch.
    pub fn collision_policy(&self) -> CollisionPolicy {
        self.collision_policy
    }

    /// Resolved `waylode-hook` injection decision from Stage 3.
    pub(crate) fn hook_injection(&self) -> &HookInjection {
        &self.hook_injection
    }

    /// Provider CLI flags (e.g., `--settings '{"hooks":...}'` for Claude).
    pub fn claude_cli_flags(&self) -> &[String] {
        &self.claude_cli_flags
    }

    /// Process environment overrides (`WAYLODE_HOOK_PATH`,
    /// `WAYLODE_COLLISION_GUARD_MODE`, `WAYLODE_COLLISION_HOOKS_PATH`, and
    /// `WAYLODE_COLLISION_GUARD_UNATTENDED=1` when unattended).
    pub fn env_overrides(&self) -> &[(String, String)] {
        &self.env_overrides
    }

    /// Session-scoped `GIT_CONFIG_*` entries (e.g., `("core.hooksPath", shim_dir)`).
    pub fn git_config_entries(&self) -> &[(String, String)] {
        &self.git_config_entries
    }

    /// Non-fatal operator notices produced during Stage 3 (e.g. missing hook binary).
    pub fn notices(&self) -> &[String] {
        &self.notices
    }

    /// Preflight outcome when Stage 2 ran `LaunchCoordinator`.
    pub fn preflight_outcome(&self) -> Option<&LaunchGateOutcome> {
        self.preflight_outcome.as_ref()
    }

    /// Applies `env_overrides` and merges `git_config_entries` into a
    /// `std::process::Command` without clobbering existing `GIT_CONFIG_*` entries.
    pub fn apply_to_std_command(&self, cmd: &mut Command) {
        for (key, value) in &self.env_overrides {
            cmd.env(key, value);
        }
        if self.git_config_entries.is_empty() {
            return;
        }
        let mut count: usize = cmd
            .get_envs()
            .filter_map(|(k, v)| (k == "GIT_CONFIG_COUNT").then_some(v).flatten())
            .filter_map(|v| v.to_str())
            .filter_map(|s| s.parse::<usize>().ok())
            .last()
            .unwrap_or(0);
        for (key, value) in &self.git_config_entries {
            cmd.env(format!("GIT_CONFIG_KEY_{count}"), key);
            cmd.env(format!("GIT_CONFIG_VALUE_{count}"), value);
            count += 1;
        }
        cmd.env("GIT_CONFIG_COUNT", count.to_string());
    }

    /// Applies `env_overrides` and session-scoped `GIT_CONFIG_*` entries
    /// (`core.hooksPath` for `LocalPrePushGate`) onto a [`CodexLaunchConfig`].
    pub fn apply_to_codex_config(&self, cfg: &mut CodexLaunchConfig) {
        cfg.apply_env_and_git_config(&self.env_overrides, &self.git_config_entries);
    }

    /// Applies `env_overrides` and session-scoped `GIT_CONFIG_*` entries onto a
    /// `BTreeMap<String, String>` environment map (such as ACP `AcpLaunchConfig::env`).
    pub fn apply_to_env_btreemap(&self, env: &mut BTreeMap<String, String>) {
        for (key, value) in &self.env_overrides {
            env.insert(key.clone(), value.clone());
        }
        if self.git_config_entries.is_empty() {
            return;
        }
        let mut count: usize = env
            .get("GIT_CONFIG_COUNT")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        for (key, value) in &self.git_config_entries {
            env.insert(format!("GIT_CONFIG_KEY_{count}"), key.clone());
            env.insert(format!("GIT_CONFIG_VALUE_{count}"), value.clone());
            count += 1;
        }
        env.insert("GIT_CONFIG_COUNT".to_owned(), count.to_string());
    }

    /// Merges `env_overrides` into an optional `HashMap<String, String>` for
    /// terminal PTY spawns (where `terminal::spawn_at_with_isolation` turns
    /// `WAYLODE_COLLISION_HOOKS_PATH` into `GIT_CONFIG_*`).
    pub fn apply_to_optional_env_map(
        &self,
        env: Option<HashMap<String, String>>,
    ) -> Option<HashMap<String, String>> {
        merge_env_overrides(env, self.env_overrides.clone())
    }

    /// Merges this permit's Claude `--settings` collision-guard hooks into
    /// `args` alongside any existing `--settings` (such as command-gate hooks).
    pub fn merge_claude_collision_hooks(&self, args: &mut Vec<String>) -> Result<(), String> {
        let Some(at) = self.claude_cli_flags.iter().position(|a| a == "--settings") else {
            return Ok(());
        };
        let Some(raw) = self.claude_cli_flags.get(at + 1) else {
            return Ok(());
        };
        let parsed: serde_json::Value = serde_json::from_str(raw)
            .map_err(|e| format!("invalid collision-guard settings JSON: {e}"))?;
        let Some(hooks) = parsed.get("hooks").cloned() else {
            return Ok(());
        };
        let carried = args
            .iter()
            .position(|arg| arg == "--settings")
            .and_then(|idx| args.get(idx + 1))
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
        let merged = claude_hook::merge_hooks(carried.as_ref().and_then(|s| s.get("hooks")), hooks);
        merge_claude_settings(args, vec![("hooks", merged)])
    }

    /// Converts `(String, String)` env overrides to `(OsString, OsString)`.
    pub fn env_overrides_os(&self) -> Vec<(OsString, OsString)> {
        self.env_overrides
            .iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect()
    }
}

/// Shared launch guard pipeline executing host-load admission, preflight, and
/// provider collision-guard preparation in a single ordered sequence.
pub struct AgentLaunchGuard;

impl AgentLaunchGuard {
    /// Executes the three ordered launch safety stages and mints an opaque
    /// [`LaunchPermit`] on success:
    ///
    /// 1. `sysload::admit(req.site, repo_root)`
    /// 2. `TrustedRepoRoot::require` + optional `LaunchCoordinator::enforce_launch_gate`
    /// 3. Provider collision-guard preparation (`claude_hook`,
    ///    `terminal_command::launch_collision_plan`,
    ///    `terminal_command::apply_provider_collision_gate`, and `core.hooksPath`)
    pub fn admit(req: LaunchGuardRequest) -> Result<LaunchPermit, LaunchGuardError> {
        let repo_str = req.repo_root.to_string_lossy().into_owned();

        // Stage 1: Host-load admission.
        sysload::admit(req.site, &repo_str).map_err(LaunchGuardError::HostPressure)?;

        // Stage 2: Repository trust + fail-closed launch preflight gate.
        let trusted_repo = TrustedRepoRoot::require(&req.repo_root)
            .map_err(LaunchGuardError::RepositoryTrustRequired)?;

        let preflight_outcome = if let Some(spec) = req.preflight {
            let exclude_run_id = match (spec.exclude_race_id.as_deref(), spec.exclude_run_id) {
                (Some(race_id), _) if !race_id.trim().is_empty() => {
                    Some(agent_bus::race_exclusion_run_id(race_id))
                }
                (_, explicit) => explicit,
            };
            let checkout_path = spec
                .checkout_path
                .map(|p| p.to_string_lossy().into_owned())
                .or_else(|| Some(repo_str.clone()));
            let coordinator = LaunchCoordinator::for_repo(&repo_str);
            let gate_req = LaunchGateRequest {
                preflight: LaunchPreflightRequest {
                    repo_path: repo_str.clone(),
                    checkout_path,
                    target_branch: spec.target_branch,
                    candidate_files: spec.candidate_files,
                    candidate_symbols: spec.candidate_symbols,
                    candidate_file_symbols: spec.candidate_file_symbols,
                    scope_source: spec.scope_source,
                    exclude_agent_id: spec.exclude_agent_id,
                    exclude_session_id: spec.exclude_session_id,
                    exclude_run_id,
                    isolate_worktree: spec.isolate_worktree,
                },
                task_id: spec.task_id,
                task_title: spec.task_title,
                task_description: spec.task_description,
                extra_text: spec.extra_text,
                override_conflicts: spec.override_conflicts,
                override_reason: spec.override_reason,
                caller: spec.caller,
                target_label: spec.target_label,
            };
            Some(
                coordinator
                    .enforce_launch_gate(&trusted_repo, gate_req)
                    .map_err(LaunchGuardError::PreflightBlocked)?,
            )
        } else {
            None
        };

        // Stage 3: Provider collision-guard preparation.
        Self::prepare_collision_permit(
            trusted_repo,
            req.provider,
            req.collision_policy,
            req.chat_thread,
            req.hook_override,
            preflight_outcome,
        )
    }

    /// Prepares Stage 3 collision-guard artifacts for a launch whose Stage 1
    /// host-load admission happens at the PTY spawn site (`terminal::spawn_at_with_isolation`)
    /// and whose repository trust has already been verified.
    pub(crate) fn prepare_with_trusted_repo(
        trusted_repo: TrustedRepoRoot,
        provider: String,
        collision_policy: CollisionPolicy,
        chat_thread: bool,
        hook_override: Option<HookInjection>,
        preflight_outcome: Option<LaunchGateOutcome>,
    ) -> Result<LaunchPermit, LaunchGuardError> {
        Self::prepare_collision_permit(
            trusted_repo,
            provider,
            collision_policy,
            chat_thread,
            hook_override,
            preflight_outcome,
        )
    }

    fn prepare_collision_permit(
        trusted_repo: TrustedRepoRoot,
        provider: String,
        collision_policy: CollisionPolicy,
        chat_thread: bool,
        hook_override: Option<HookInjection>,
        preflight_outcome: Option<LaunchGateOutcome>,
    ) -> Result<LaunchPermit, LaunchGuardError> {
        if collision_policy == CollisionPolicy::Disabled {
            return Ok(LaunchPermit {
                _sealed: (),
                trusted_repo,
                provider,
                collision_policy,
                hook_injection: HookInjection::NotApplicable,
                claude_cli_flags: Vec::new(),
                env_overrides: Vec::new(),
                git_config_entries: Vec::new(),
                notices: Vec::new(),
                preflight_outcome,
            });
        }

        let hook_injection = match hook_override {
            Some(found) => found,
            None => claude_hook::for_collision_guard(&provider),
        };

        let mut claude_cli_flags = Vec::new();
        let mut env_overrides = Vec::new();
        let mut git_config_entries = Vec::new();
        let mut notices = Vec::new();

        match &hook_injection {
            HookInjection::Inject(binary) => {
                let transport = claude_hook::collision_guard_transport(&provider);
                if transport == Some(CollisionGuardTransport::ClaudeSettings) {
                    if chat_thread {
                        let hooks = claude_hook::chat_thread_hooks(binary, cfg!(windows))
                            .map_err(LaunchGuardError::HookSetupFailed)?;
                        merge_claude_settings(&mut claude_cli_flags, vec![("hooks", hooks)])
                            .map_err(LaunchGuardError::HookSetupFailed)?;
                        env_overrides.push((
                            "WAYLODE_HOOK_PATH".to_owned(),
                            binary.to_string_lossy().into_owned(),
                        ));
                        env_overrides.push((
                            "WAYLODE_COLLISION_GUARD_MODE".to_owned(),
                            "pre-tool-use".to_owned(),
                        ));
                    } else {
                        let opts = LaunchOptions {
                            hook: Some(binary.as_path()),
                            ..LaunchOptions::default()
                        };
                        if let Some(plan) = launch_collision_plan(&provider, &opts)
                            .map_err(LaunchGuardError::HookSetupFailed)?
                        {
                            claude_cli_flags = plan.cli_flags;
                            env_overrides = plan.env_overrides;
                        }
                    }
                } else {
                    env_overrides = apply_provider_collision_gate(
                        &provider,
                        &trusted_repo,
                        Some(binary.as_path()),
                    );
                }
            }
            HookInjection::NotApplicable => {}
            HookInjection::BinaryMissing(reason) => {
                if chat_thread && provider.eq_ignore_ascii_case("claude") {
                    notices.push(format!(
                        "Edits in this chat are not checked against other agents' work: {reason}."
                    ));
                }
            }
        }

        if collision_policy == CollisionPolicy::UnattendedFailClosed {
            env_overrides.push((COLLISION_GUARD_UNATTENDED_ENV.to_owned(), "1".to_owned()));
        }

        if let Some((_, hooks_path)) = env_overrides
            .iter()
            .find(|(k, _)| k == COLLISION_HOOKS_PATH_ENV)
        {
            let trimmed = hooks_path.trim();
            if !trimmed.is_empty() {
                git_config_entries.push(("core.hooksPath".to_owned(), trimmed.to_owned()));
            }
        }

        Ok(LaunchPermit {
            _sealed: (),
            trusted_repo,
            provider,
            collision_policy,
            hook_injection,
            claude_cli_flags,
            env_overrides,
            git_config_entries,
            notices,
            preflight_outcome,
        })
    }
}

/// Checks if a given `provider` uses `LocalPrePushGate` or `CursorPluginAndPrePush`
/// (providers that receive `core.hooksPath` shims via `LaunchPermit`).
pub fn uses_local_pre_push_gate(provider: &str) -> bool {
    matches!(
        claude_hook::collision_guard_transport(provider),
        Some(CollisionGuardTransport::LocalPrePushGate)
            | Some(CollisionGuardTransport::CursorPluginAndPrePush)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::agent_bus::register_or_update_lane;
    use crate::sysload::{inject_governor, GovernorInput, Level};
    use crate::test_support::{env as test_env, git_in, trust_repo, write_hook_stand_in};
    use std::path::Path;

    fn init_repo_with_commit(dir: &Path) {
        git_in(dir, &["init", "-q"]);
        git_in(dir, &["config", "user.name", "Test"]);
        git_in(dir, &["config", "user.email", "test@example.com"]);
        std::fs::write(dir.join("src.rs"), "pub fn main() {}\n").unwrap();
        git_in(dir, &["add", "."]);
        git_in(dir, &["commit", "-q", "-m", "init"]);
    }

    #[test]
    fn host_pressure_refuses_launch_with_typed_host_pressure_code() {
        let serial = test_env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().canonicalize().unwrap();
        let _env = test_env::bind_env(&serial).set("WAYLODE_CONFIG_DIR", repo.join("cfg"));
        init_repo_with_commit(&repo);
        trust_repo(&repo);

        let _guard = inject_governor(GovernorInput::test_pressure(Level::Critical));

        let err = AgentLaunchGuard::admit(LaunchGuardRequest {
            repo_root: repo,
            provider: "claude".into(),
            site: Site::AgentSpawn,
            preflight: None,
            collision_policy: CollisionPolicy::UnattendedFailClosed,
            chat_thread: true,
            hook_override: Some(HookInjection::NotApplicable),
        })
        .expect_err("critical host pressure must refuse launch");

        assert_eq!(err.code(), "host_pressure");
        let cmd_err = err.into_command_error();
        assert_eq!(
            refusal_code_from_command_error(&cmd_err).as_deref(),
            Some("host_pressure")
        );
    }

    #[test]
    fn claude_unattended_permit_carries_settings_hook_and_unattended_env() {
        let serial = test_env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let hook = root.join("waylode-hook");
        write_hook_stand_in(&hook);
        let _env = test_env::bind_env(&serial)
            .set("WAYLODE_CONFIG_DIR", root.join("cfg"))
            .set("WAYLODE_HOOK_PATH", &hook);
        init_repo_with_commit(&repo);
        trust_repo(&repo);
        let _calm = inject_governor(GovernorInput::test_pressure(Level::Normal));

        let permit = AgentLaunchGuard::admit(LaunchGuardRequest {
            repo_root: repo,
            provider: "claude".into(),
            site: Site::AgentSpawn,
            preflight: None,
            collision_policy: CollisionPolicy::UnattendedFailClosed,
            chat_thread: true,
            hook_override: Some(HookInjection::Inject(hook.clone())),
        })
        .expect("permit should be minted");

        assert_eq!(
            permit.collision_policy(),
            CollisionPolicy::UnattendedFailClosed
        );
        let settings_idx = permit
            .claude_cli_flags()
            .iter()
            .position(|a| a == "--settings")
            .expect("claude permit must carry --settings");
        let settings_json = &permit.claude_cli_flags()[settings_idx + 1];
        assert!(settings_json.contains("collision-guard"), "{settings_json}");
        assert!(
            permit
                .env_overrides()
                .iter()
                .any(|(k, v)| k == COLLISION_GUARD_UNATTENDED_ENV && v == "1"),
            "unattended permit must set {COLLISION_GUARD_UNATTENDED_ENV}=1"
        );
    }

    #[test]
    fn codex_permit_carries_pre_push_shim_git_config_for_codex_launch_config() {
        let serial = test_env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let hook = root.join("waylode-hook");
        write_hook_stand_in(&hook);
        let _env = test_env::bind_env(&serial)
            .set("WAYLODE_CONFIG_DIR", root.join("cfg"))
            .set("WAYLODE_STATE_DIR", root.join("state"))
            .set("WAYLODE_HOOK_PATH", &hook);
        init_repo_with_commit(&repo);
        trust_repo(&repo);
        let _calm = inject_governor(GovernorInput::test_pressure(Level::Normal));

        let permit = AgentLaunchGuard::admit(LaunchGuardRequest {
            repo_root: repo.clone(),
            provider: "codex".into(),
            site: Site::AgentSpawn,
            preflight: None,
            collision_policy: CollisionPolicy::UnattendedFailClosed,
            chat_thread: false,
            hook_override: Some(HookInjection::Inject(hook.clone())),
        })
        .expect("codex permit should be minted");

        assert!(
            permit
                .git_config_entries()
                .iter()
                .any(|(k, v)| k == "core.hooksPath" && !v.is_empty()),
            "codex permit must carry core.hooksPath: {:?}",
            permit.git_config_entries()
        );

        let mut cfg = CodexLaunchConfig::default_for_repo(&repo);
        permit.apply_to_codex_config(&mut cfg);
        assert!(cfg.env.iter().any(|(k, _)| k == "WAYLODE_HOOK_PATH"));
        assert!(cfg
            .env
            .iter()
            .any(|(k, v)| k == "WAYLODE_COLLISION_GUARD_MODE" && v == "pre-push"));
        assert!(cfg
            .env
            .iter()
            .any(|(k, v)| k == "GIT_CONFIG_KEY_0" && v == "core.hooksPath"));
        assert!(cfg
            .env
            .iter()
            .any(|(k, v)| k == "GIT_CONFIG_COUNT" && v == "1"));
    }

    #[test]
    fn preflight_blocks_external_conflict_but_allows_sibling_best_of_n_race_lanes() {
        let serial = test_env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let _env = test_env::bind_env(&serial)
            .set("WAYLODE_CONFIG_DIR", root.join("cfg"))
            .set("WAYLODE_STATE_DIR", root.join("state"));
        init_repo_with_commit(&repo);
        trust_repo(&repo);
        let _calm = inject_governor(GovernorInput::test_pressure(Level::Normal));

        let repo_str = repo.to_string_lossy().into_owned();
        let sibling_wt = root
            .join("races/race-100/cand-1")
            .to_string_lossy()
            .into_owned();

        // Register a sibling lane claim belonging to race-100.
        register_or_update_lane(
            &repo_str,
            "race:race-100:cand-1",
            "race/race-100/cand-1-claude",
            Some(&sibling_wt),
            &[],
            &["src.rs".into()],
            &[],
        )
        .unwrap();

        // Sibling lane in race-100 is ALLOWED despite overlapping src.rs claim.
        let sibling_permit = AgentLaunchGuard::admit(LaunchGuardRequest {
            repo_root: repo.clone(),
            provider: "claude".into(),
            site: Site::AgentSpawn,
            preflight: Some(LaunchPreflightSpec {
                candidate_files: vec!["src.rs".into()],
                scope_source: PreflightScopeSource::Explicit,
                exclude_race_id: Some("race-100".into()),
                isolate_worktree: true,
                caller: "best_of_n.launch".into(),
                target_label: "race-100/cand-2".into(),
                ..LaunchPreflightSpec::default()
            }),
            collision_policy: CollisionPolicy::UnattendedFailClosed,
            chat_thread: true,
            hook_override: Some(HookInjection::NotApplicable),
        });
        assert!(
            sibling_permit.is_ok(),
            "sibling race lane should be allowed: {sibling_permit:?}"
        );

        // Now register an EXTERNAL claim on src.rs outside race-100.
        let external_wt = root.join("other-wt").to_string_lossy().into_owned();
        register_or_update_lane(
            &repo_str,
            "external-agent-1",
            "feature/other",
            Some(&external_wt),
            &[],
            &["src.rs".into()],
            &[],
        )
        .unwrap();

        // Best-of-N lane in race-100 is BLOCKED by the external claim.
        let blocked = AgentLaunchGuard::admit(LaunchGuardRequest {
            repo_root: repo,
            provider: "claude".into(),
            site: Site::AgentSpawn,
            preflight: Some(LaunchPreflightSpec {
                candidate_files: vec!["src.rs".into()],
                scope_source: PreflightScopeSource::Explicit,
                exclude_race_id: Some("race-100".into()),
                isolate_worktree: true,
                caller: "best_of_n.launch".into(),
                target_label: "race-100/cand-2".into(),
                ..LaunchPreflightSpec::default()
            }),
            collision_policy: CollisionPolicy::UnattendedFailClosed,
            chat_thread: true,
            hook_override: Some(HookInjection::NotApplicable),
        })
        .expect_err("external claim must block race launch");

        assert_eq!(blocked.code(), COLLISION_BLOCKED_CODE);
    }
}
