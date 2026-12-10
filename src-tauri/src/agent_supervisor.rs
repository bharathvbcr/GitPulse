//! Shared governed supervisor for local coding-agent launches.
//!
//! Every local agent surface (Terminal, Workbench, Mavi Claude, Mavi Codex,
//! Mavi ACP, direct `CodexAppServerClient`, and direct `AcpClient`) routes its
//! admission, identity tagging, build-lease environment, and active-session
//! registration through this module so no surface can drift from host-load
//! governance.
//!
//! # Responsibilities
//! - **Single admission gateway (`admit_launch`)**: the sole production caller
//!   of [`crate::sysload::admit`], pinned by `tests/governor_sites.rs`. Refusals
//!   carry typed [`IpcErrorKind::HostPressure`] errors.
//! - **Unified launch preparation (`prepare_local_launch`)**: enforces
//!   repository trust (`repository_trust::require`), calls `admit_launch`,
//!   mints or validates `WAYLODE_SESSION_ID` / `GITPULSE_SESSION_ID`, tags
//!   `WAYLODE_AGENT_KIND` / `GITPULSE_AGENT_KIND`, and prepares
//!   `sysload::lease::launch_env` PATH wrapping.
//! - **Active local session registry**: tracks live local agent PIDs (including
//!   custom BYO ACP binaries whose executable names are unknown to `procscan`)
//!   so `sysload::procscan` and `sysload::relief` unconditionally attribute them
//!   as Waylode-launched.
//! - **Cooperative pressure relief (`run_cooperative_relief`)**: invoked by
//!   `sysload::relief` before escalating to OS-level `SIGSTOP` (Rung B) or
//!   `SIGTERM` (Rung C), trimming Mavi replay rings and sending protocol-level
//!   turn interrupts (`control_request/interrupt`, `turn/interrupt`, ACP cancel).

use crate::ipc_error::{CommandError, IpcErrorKind};
use crate::sysload::{self, AgentKind, Refused, Site};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Default target replay-ring byte cap used during cooperative pressure relief
/// (1 MiB per session — keeps recent timeline context while shedding bulk).
pub const COOPERATIVE_RELIEF_RING_BYTES: usize = 1024 * 1024;

static SESSION_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Which local agent backend is being launched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentBackendKind {
    Claude,
    Codex,
    Acp,
    Terminal,
}

impl AgentBackendKind {
    /// Wire value for `WAYLODE_AGENT_KIND` / `GITPULSE_AGENT_KIND`.
    pub const fn env_value(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Acp => "acp",
            Self::Terminal => "terminal",
        }
    }

    /// Corresponding [`AgentKind`] used by `sysload::procscan` when the
    /// executable name is not one of the built-in CLI binaries (e.g. BYO ACP).
    pub const fn procscan_kind(self) -> AgentKind {
        match self {
            Self::Claude => AgentKind::Claude,
            Self::Codex => AgentKind::Codex,
            Self::Acp | Self::Terminal => AgentKind::DevCouncil,
        }
    }
}

/// Converts a load-governor [`Refused`] verdict into a typed [`CommandError`]
/// with [`IpcErrorKind::HostPressure`].
pub fn host_pressure_error(refused: &Refused) -> CommandError {
    CommandError::typed_with_detail(
        IpcErrorKind::HostPressure,
        refused.message(),
        serde_json::json!({
            "code": sysload::REFUSAL_CODE,
            "site": refused.site.name(),
            "reason": refused.verdict.reason,
            "binding": refused.verdict.binding,
        }),
    )
}

/// The single production admission gateway for local agent launches.
///
/// Pinned by `src-tauri/tests/governor_sites.rs`: stop, kill, cancel, save,
/// commit, release, reconcile, and interactive user shells must never call this.
pub fn admit_launch(site: Site, repo_path: &str) -> Result<sysload::Admitted, CommandError> {
    sysload::admit(site, repo_path).map_err(|refused| host_pressure_error(&refused))
}

/// Mints a process-unique session identifier with the given `prefix`.
pub fn mint_session_id(prefix: &str) -> String {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    format!(
        "{prefix}-{now_ms}-{}",
        SESSION_COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// Returns the `sysload::lease::launch_env` entries for a local agent launch,
/// using the same lease + Manvi steward settings across Terminal, Mavi, Codex,
/// and ACP.
pub fn lease_launch_env(existing_path: Option<&OsStr>) -> Vec<(&'static str, Option<OsString>)> {
    #[cfg(unix)]
    let enabled = {
        let steward_settings = crate::tool_config::manvi_steward_settings();
        let (steward_forced, _) = crate::harness::steward::env_override_of(
            std::env::var(crate::harness::steward::STEWARD_ENV)
                .ok()
                .as_deref(),
        );
        crate::hooks::lease_wrapper::should_inject_lease_bin(
            crate::tool_config::host_load_leases().mode,
            crate::harness::steward::any_slow_policy_enabled(&steward_settings, steward_forced)
                && crate::harness::steward::manvi_ready_cached(),
        )
    };
    #[cfg(not(unix))]
    let enabled = false;
    let config = crate::tool_config::default_config_dir();
    sysload::lease::launch_env(config.as_deref(), existing_path, enabled)
}

/// Request to prepare a governed local agent launch.
#[derive(Debug, Clone)]
pub struct LocalLaunchRequest {
    pub site: Site,
    pub repo_root: PathBuf,
    pub backend: AgentBackendKind,
    /// Optional caller-supplied session ID (e.g. Mavi's `mavi-...` id).
    /// When `None`, [`mint_session_id`] mints one automatically.
    pub session_id: Option<String>,
    /// Optional explicit agent kind tag (`WAYLODE_AGENT_KIND`). Defaults to
    /// `Some(backend.env_value())`.
    pub agent_kind: Option<String>,
    /// Optional workbench run ID (`WAYLODE_RUN_ID`).
    pub run_id: Option<String>,
    /// Whether to enforce `repository_trust::require` during preparation.
    /// Set to `true` for all standard `Command` spawns; Terminal PTY spawns
    /// hold `require_unsubstitutable_dir` across `spawn_command` directly.
    pub check_trust: bool,
}

impl LocalLaunchRequest {
    pub fn new(site: Site, repo_root: impl Into<PathBuf>, backend: AgentBackendKind) -> Self {
        Self {
            site,
            repo_root: repo_root.into(),
            backend,
            session_id: None,
            agent_kind: Some(backend.env_value().to_owned()),
            run_id: None,
            check_trust: true,
        }
    }

    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    pub fn with_agent_kind(mut self, agent_kind: Option<String>) -> Self {
        self.agent_kind = agent_kind;
        self
    }
}

/// An admitted, trust-checked local agent launch ready to apply to a command.
#[derive(Debug, Clone)]
pub struct PreparedLaunch {
    pub session_id: String,
    pub backend: AgentBackendKind,
    pub repo_root: PathBuf,
    pub agent_kind: Option<String>,
    pub run_id: Option<String>,
}

impl PreparedLaunch {
    /// Applies session attribution (`WAYLODE_SESSION_ID`, `GITPULSE_SESSION_ID`),
    /// agent kind tagging (`WAYLODE_AGENT_KIND`, `GITPULSE_AGENT_KIND`), and
    /// `sysload::lease::launch_env` PATH wrapping to `command`.
    pub fn apply_to_command(&self, command: &mut Command) {
        command.env(crate::alerts::bridge::SESSION_ENV, &self.session_id);
        command.env(crate::alerts::bridge::LEGACY_SESSION_ENV, &self.session_id);

        match self.agent_kind.as_deref() {
            Some(kind) if !kind.is_empty() => {
                command.env(crate::hooks::AGENT_KIND_ENV, kind);
                command.env(crate::hooks::LEGACY_AGENT_KIND_ENV, kind);
            }
            _ => {
                command.env_remove(crate::hooks::AGENT_KIND_ENV);
                command.env_remove(crate::hooks::LEGACY_AGENT_KIND_ENV);
            }
        }

        if let Some(run_id) = self.run_id.as_deref() {
            command.env(sysload::RUN_ID_ENV, run_id);
            command.env(sysload::LEGACY_RUN_ID_ENV, run_id);
        }

        // Preserve any PATH already configured on `command`, falling back to
        // the current process PATH so `lease::launch_env` prepends `lease-bin`.
        let existing_path = command
            .get_envs()
            .find_map(|(k, v)| (k == OsStr::new("PATH")).then(|| v.map(OsStr::to_os_string)))
            .flatten()
            .or_else(|| std::env::var_os("PATH"));
        for (name, value) in lease_launch_env(existing_path.as_deref()) {
            match value {
                Some(v) => {
                    command.env(name, v);
                }
                None => {
                    command.env_remove(name);
                }
            }
        }
    }
}

/// Enforces repository trust (when enabled), asks the load governor via
/// [`admit_launch`], and mints session attribution metadata for a local agent.
pub fn prepare_local_launch(req: LocalLaunchRequest) -> Result<PreparedLaunch, CommandError> {
    if req.check_trust {
        crate::repository_trust::require(&req.repo_root)?;
    }
    let repo_text = req.repo_root.to_string_lossy();
    admit_launch(req.site, &repo_text)?;
    let session_id = req
        .session_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| mint_session_id(req.backend.env_value()));
    Ok(PreparedLaunch {
        session_id,
        backend: req.backend,
        repo_root: req.repo_root,
        agent_kind: req.agent_kind,
        run_id: req.run_id,
    })
}

/// Applies `prepared` environment variables to `command` and spawns it through
/// `crate::procguard::spawn` with [`crate::procguard::Ownership::Owned`].
pub fn spawn_command(
    command: &mut Command,
    prepared: &PreparedLaunch,
    label: &str,
) -> Result<(Child, crate::procguard::Registration), CommandError> {
    prepared.apply_to_command(command);
    crate::procguard::spawn(command, label, crate::procguard::Ownership::Owned)
        .map_err(|e| CommandError::plain(format!("Could not start {label}: {e}")))
}

// ---------------------------------------------------------------------------
// Active local session registry (read by sysload::procscan & sysload::relief)
// ---------------------------------------------------------------------------

/// Metadata exposed to `sysload::procscan` for an active Waylode-launched
/// local agent process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredSessionInfo {
    pub session_id: String,
    pub pid: i32,
    pub backend: AgentBackendKind,
    pub kind: AgentKind,
    pub repo_root: String,
    pub run_id: Option<String>,
}

/// Cooperative pressure-relief callbacks attached to a registered session.
///
/// Implementations must be non-blocking, memory-only (never touch Git state or
/// user files), and safe to call from the `sysload::relief` sampler thread.
pub trait CooperativeHooks: Send + Sync {
    /// Trims the session's in-memory replay ring to at most `target_max_bytes`
    /// and returns the number of bytes reclaimed.
    fn trim_ring(&self, target_max_bytes: usize) -> usize;
    /// Sends a protocol-level turn interrupt if a turn is currently active.
    /// Returns `true` if an interrupt was dispatched.
    fn interrupt_active_turn(&self) -> bool;
}

/// Summary of what one cooperative pressure-relief pass accomplished.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CooperativeReliefOutcome {
    pub trimmed_sessions: usize,
    pub reclaimed_bytes: usize,
    pub interrupted_sessions: usize,
}

impl CooperativeReliefOutcome {
    pub fn took_action(&self) -> bool {
        self.reclaimed_bytes > 0 || self.interrupted_sessions > 0
    }
}

struct RegistryEntry {
    info: RegisteredSessionInfo,
    hooks: Option<Arc<dyn CooperativeHooks>>,
}

#[derive(Default)]
struct SessionRegistry {
    by_session: HashMap<String, RegistryEntry>,
    by_pid: HashMap<i32, String>,
    /// Extra weak/retained trim-only hooks (e.g. ended Mavi sessions still kept
    /// in memory) keyed by session_id.
    retained_hooks: HashMap<String, Arc<dyn CooperativeHooks>>,
}

static REGISTRY: OnceLock<Mutex<SessionRegistry>> = OnceLock::new();

fn registry() -> &'static Mutex<SessionRegistry> {
    REGISTRY.get_or_init(|| Mutex::new(SessionRegistry::default()))
}

/// Registers an active local agent session and its child PID in the in-memory
/// registry so `sysload::procscan` and `sysload::relief` attribute it as
/// Waylode-launched regardless of binary name.
pub fn register_active_session(
    session_id: impl Into<String>,
    pid: i32,
    backend: AgentBackendKind,
    repo_root: impl Into<String>,
    run_id: Option<String>,
    hooks: Option<Arc<dyn CooperativeHooks>>,
) {
    let session_id = session_id.into();
    let info = RegisteredSessionInfo {
        session_id: session_id.clone(),
        pid,
        backend,
        kind: backend.procscan_kind(),
        repo_root: repo_root.into(),
        run_id,
    };
    let mut reg = registry().lock().unwrap_or_else(|p| p.into_inner());
    if let Some(prev) = reg.by_session.insert(
        session_id.clone(),
        RegistryEntry {
            info,
            hooks: hooks.clone(),
        },
    ) {
        if prev.info.pid != pid {
            reg.by_pid.remove(&prev.info.pid);
        }
    }
    if pid > 0 {
        reg.by_pid.insert(pid, session_id.clone());
    }
    if let Some(h) = hooks {
        reg.retained_hooks.insert(session_id, h);
    }
}

/// Updates the active child PID for an already-registered session (e.g. after
/// an async driver spawns its subprocess).
pub fn update_active_session_pid(session_id: &str, pid: i32) {
    let mut reg = registry().lock().unwrap_or_else(|p| p.into_inner());
    let old_pid = reg.by_session.get_mut(session_id).map(|entry| {
        let old = entry.info.pid;
        entry.info.pid = pid;
        old
    });
    if let Some(old) = old_pid {
        if old > 0 && old != pid {
            reg.by_pid.remove(&old);
        }
        if pid > 0 {
            reg.by_pid.insert(pid, session_id.to_owned());
        }
    }
}

/// Unregisters a session's active PID when its child process exits.
///
/// If `keep_trim_hook` is `true`, the cooperative ring-trimming hook remains
/// registered until [`forget_session_hooks`] is called (when the ended session
/// is evicted from `MaviState`).
pub fn unregister_active_session(session_id: &str, keep_trim_hook: bool) {
    let mut reg = registry().lock().unwrap_or_else(|p| p.into_inner());
    if let Some(entry) = reg.by_session.remove(session_id) {
        if reg
            .by_pid
            .get(&entry.info.pid)
            .is_some_and(|s| s == session_id)
        {
            reg.by_pid.remove(&entry.info.pid);
        }
    }
    if !keep_trim_hook {
        reg.retained_hooks.remove(session_id);
    }
}

/// Removes any retained cooperative hooks for an evicted session.
pub fn forget_session_hooks(session_id: &str) {
    let mut reg = registry().lock().unwrap_or_else(|p| p.into_inner());
    reg.retained_hooks.remove(session_id);
}

/// Looks up an active Waylode-launched session by OS PID.
///
/// Read by `sysload::procscan` so custom ACP binaries and all Mavi backends are
/// unconditionally attributed as Waylode-launched.
pub fn registered_session_for_pid(pid: i32) -> Option<RegisteredSessionInfo> {
    let reg = registry().lock().unwrap_or_else(|p| p.into_inner());
    let sid = reg.by_pid.get(&pid)?;
    reg.by_session.get(sid).map(|e| e.info.clone())
}

/// Runs cooperative pressure relief across all registered Mavi sessions:
/// 1. Trims in-memory replay rings to `target_ring_bytes` (live and kept ended).
/// 2. Sends protocol-level turn interrupts to active live sessions.
///
/// Never blocks on I/O, never modifies Git state or user files.
pub fn run_cooperative_relief(target_ring_bytes: usize) -> CooperativeReliefOutcome {
    let (active_hooks, all_trim_hooks) = {
        let reg = registry().lock().unwrap_or_else(|p| p.into_inner());
        let active: Vec<Arc<dyn CooperativeHooks>> = reg
            .by_session
            .values()
            .filter_map(|e| e.hooks.clone())
            .collect();
        let all_trim: Vec<Arc<dyn CooperativeHooks>> =
            reg.retained_hooks.values().cloned().collect();
        (active, all_trim)
    };

    let mut outcome = CooperativeReliefOutcome::default();
    for hook in &all_trim_hooks {
        let reclaimed = hook.trim_ring(target_ring_bytes);
        if reclaimed > 0 {
            outcome.trimmed_sessions += 1;
            outcome.reclaimed_bytes = outcome.reclaimed_bytes.saturating_add(reclaimed);
        }
    }
    for hook in &active_hooks {
        if hook.interrupt_active_turn() {
            outcome.interrupted_sessions += 1;
        }
    }
    outcome
}

/// Returns the current Mavi capacity budgets from the active `ResourceProfile`.
pub fn mavi_budgets() -> sysload::ResourceBudgets {
    sysload::profile().budgets
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct FakeHooks {
        ring_bytes: AtomicUsize,
        active_turn: std::sync::atomic::AtomicBool,
        interrupted: AtomicUsize,
    }

    impl CooperativeHooks for FakeHooks {
        fn trim_ring(&self, target_max_bytes: usize) -> usize {
            let current = self.ring_bytes.load(Ordering::Relaxed);
            if current > target_max_bytes {
                self.ring_bytes.store(target_max_bytes, Ordering::Relaxed);
                current - target_max_bytes
            } else {
                0
            }
        }

        fn interrupt_active_turn(&self) -> bool {
            if self.active_turn.swap(false, Ordering::AcqRel) {
                self.interrupted.fetch_add(1, Ordering::Relaxed);
                true
            } else {
                false
            }
        }
    }

    #[test]
    fn host_pressure_error_carries_typed_kind_and_detail() {
        let report = sysload::GovernorReport {
            verdict: sysload::GovernorVerdict {
                admit: false,
                reason: sysload::Reason::Pressure,
                binding: Some(sysload::Binding::MemoryPressure),
                tier: sysload::Tier::Severe,
                sensor: sysload::SensorState::Fresh,
                age_ms: Some(0),
                shed: sysload::Shed {
                    background: true,
                    reactive: true,
                    cause: Some(sysload::Binding::MemoryPressure),
                },
                message: "memory pressure critical".into(),
                warnings: Vec::new(),
            },
            exec_latency: None,
            disk_fill: None,
            refusing_for_s: None,
            notice: false,
            largest_foreign: None,
            override_remaining_s: None,
            advisory: None,
        };
        let refused = sysload::admit_on(Site::AgentSpawn, &report).unwrap_err();
        let err = host_pressure_error(&refused);
        assert_eq!(err.kind(), IpcErrorKind::HostPressure);
        let ipc = crate::ipc_error::run_command(|| Err::<(), _>(err)).unwrap_err();
        assert_eq!(ipc.kind, IpcErrorKind::HostPressure);
        assert_eq!(
            ipc.detail
                .as_ref()
                .and_then(|d| d.get("code"))
                .and_then(|v| v.as_str()),
            Some(sysload::REFUSAL_CODE)
        );
        assert_eq!(
            ipc.detail
                .as_ref()
                .and_then(|d| d.get("site"))
                .and_then(|v| v.as_str()),
            Some("agent_spawn")
        );
    }

    #[test]
    fn prepared_launch_applies_session_id_and_agent_kind_env() {
        let prepared = PreparedLaunch {
            session_id: "mavi-test-123".into(),
            backend: AgentBackendKind::Acp,
            repo_root: PathBuf::from("/tmp/repo"),
            agent_kind: Some("acp".into()),
            run_id: None,
        };
        let mut cmd = Command::new("true");
        prepared.apply_to_command(&mut cmd);
        let envs: HashMap<String, Option<String>> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|val| val.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(
            envs.get(crate::alerts::bridge::SESSION_ENV)
                .and_then(|v| v.as_deref()),
            Some("mavi-test-123")
        );
        assert_eq!(
            envs.get(crate::alerts::bridge::LEGACY_SESSION_ENV)
                .and_then(|v| v.as_deref()),
            Some("mavi-test-123")
        );
        assert_eq!(
            envs.get(crate::hooks::AGENT_KIND_ENV)
                .and_then(|v| v.as_deref()),
            Some("acp")
        );
        assert_eq!(
            envs.get(crate::hooks::LEGACY_AGENT_KIND_ENV)
                .and_then(|v| v.as_deref()),
            Some("acp")
        );
    }

    #[test]
    fn registry_attributes_custom_acp_pid_and_runs_cooperative_relief() {
        let sid = mint_session_id("test-acp");
        let fake_pid = 999_421;
        let hooks = Arc::new(FakeHooks {
            ring_bytes: AtomicUsize::new(8 * 1024 * 1024),
            active_turn: std::sync::atomic::AtomicBool::new(true),
            interrupted: AtomicUsize::new(0),
        });
        register_active_session(
            sid.clone(),
            fake_pid,
            AgentBackendKind::Acp,
            "/tmp/acp-repo",
            None,
            Some(hooks.clone()),
        );

        let info = registered_session_for_pid(fake_pid).expect("registered");
        assert_eq!(info.session_id, sid);
        assert_eq!(info.backend, AgentBackendKind::Acp);

        let outcome = run_cooperative_relief(1024 * 1024);
        assert!(outcome.reclaimed_bytes >= 7 * 1024 * 1024);
        assert!(outcome.interrupted_sessions >= 1);
        assert_eq!(hooks.interrupted.load(Ordering::Relaxed), 1);

        unregister_active_session(&sid, false);
        assert!(registered_session_for_pid(fake_pid).is_none());
    }
}
