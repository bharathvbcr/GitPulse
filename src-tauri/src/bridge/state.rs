//! Daemon-owned state for the local `wayloded` control-plane bridge.
//!
//! Owns:
//! - [`MachineSupervisorRegistry`] (per-machine reconnect state & heartbeat watchdog)
//! - Pooled [`RemoteWorkspaceClient`] tunnels (with `SshTunnelTransport` stderr
//!   classification wired into [`MachineSupervisor`])
//! - Per-machine opt-in [`AuthSockBroker`] instances (default OFF, zero key storage)
//! - Parallel runner liveness cache refreshed without blocking desktop IPC
//! - 30-second [`RunnerService::tick_once`] kill-switch loop
//! - Shared [`PtydHandoffCoordinator`] for deterministic desktop/relay handoff

use super::protocol::{
    BridgeMaviProbe, BridgeMaviProbeKind, BridgeRequest, BridgeResponse, RunnerStatusWire,
};
use super::BRIDGE_PROTOCOL_VERSION;
use crate::engine::process::{self, Incomplete};
use crate::remote::ptyd_handoff::PtydHandoffCoordinator;
use crate::runner::service::{RunnerService, TickReport, TICK_INTERVAL};
use crate::runner::transport::auth_sock::{
    AuthSockBroker, AuthSockCandidate, AuthSockOutcome, AuthSockPolicy,
};
use crate::runner::transport::supervisor::{
    DisconnectCause, MachineStatusSnapshot, MachineSupervisorRegistry,
};
use crate::runner::transport::{
    apply_no_window, valid_remote_dir, valid_ssh_destination, RemotePosture, HARD_SSH_OPTIONS,
    KEEPALIVE_SSH_OPTIONS,
};
use crate::runner::tunnel::{
    DisconnectObserver, RemoteTunnelConfig, RemoteWorkspaceClient, TunnelError,
};
use base64::Engine as _;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Maximum concurrent SSH liveness probes during a parallel refresh pass.
const PARALLEL_LIVENESS_CONCURRENCY: usize = 6;

/// Maximum cap for Mavi remote probe output (matches `mavi::ssh::MAX_PROBE_OUTPUT`).
const MAVI_MAX_PROBE_OUTPUT: usize = 64 * 1024;

/// Maximum cap for Mavi remote command output (matches `mavi::worktree`).
const MAVI_MAX_RUN_REMOTE_BYTES: usize = 2 * 1024 * 1024;

/// Mavi probe deadline (matches `mavi::ssh::PROBE_DEADLINE`).
const MAVI_PROBE_DEADLINE: Duration = Duration::from_secs(20);

const PROBE_SCRIPT_MARK_DIR: &str = "MAVI_NO_DIR";
const PROBE_SCRIPT_MARK_AGENT: &str = "MAVI_AGENT_OK";
const PROBE_SCRIPT_MARK_REPO: &str = "MAVI_NOT_REPO";

const REMOTE_PATH_PREFIX: &str = r#"mavi_cwd=$(pwd) || exit 97; [ -r "$HOME/.profile" ] && . "$HOME/.profile" >/dev/null 2>&1; cd "$mavi_cwd" || exit 97; trap - EXIT; PATH="$HOME/.local/bin:$HOME/.claude/local:$HOME/.npm-global/bin:$HOME/.bun/bin:/usr/local/bin:/opt/homebrew/bin:$PATH"; export PATH"#;

/// Environment variables preserved when spawning confined SSH children inside `wayloded`.
const SSH_ENV_KEEP: [&str; 10] = [
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "SSH_AUTH_SOCK",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
];

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Long-lived control-plane state owned by `wayloded`.
pub struct BridgeState {
    runner_service: RunnerService,
    supervisors: Arc<Mutex<MachineSupervisorRegistry>>,
    tunnels: Mutex<HashMap<String, Arc<RemoteWorkspaceClient>>>,
    auth_sock_brokers: Mutex<HashMap<String, AuthSockBroker>>,
    cached_liveness: Mutex<HashMap<String, Option<BTreeSet<String>>>>,
    ptyd_handoff: Arc<PtydHandoffCoordinator>,
    relay_active: AtomicBool,
    started_at: Instant,
}

impl BridgeState {
    /// Creates state for local-only `wayloded --bridge` mode (strictly offline for relay).
    pub fn new_local() -> Self {
        Self::with_service(
            RunnerService::global().clone(),
            Arc::new(PtydHandoffCoordinator::new()),
            false,
        )
    }

    /// Creates state for `wayloded --relay` mode sharing a [`PtydHandoffCoordinator`].
    pub fn new_relay(ptyd_handoff: Arc<PtydHandoffCoordinator>) -> Self {
        Self::with_service(RunnerService::global().clone(), ptyd_handoff, true)
    }

    /// Injectable constructor for deterministic tests.
    pub fn with_service(
        runner_service: RunnerService,
        ptyd_handoff: Arc<PtydHandoffCoordinator>,
        relay_active: bool,
    ) -> Self {
        Self {
            runner_service,
            supervisors: Arc::new(Mutex::new(MachineSupervisorRegistry::new())),
            tunnels: Mutex::new(HashMap::new()),
            auth_sock_brokers: Mutex::new(HashMap::new()),
            cached_liveness: Mutex::new(HashMap::new()),
            ptyd_handoff,
            relay_active: AtomicBool::new(relay_active),
            started_at: Instant::now(),
        }
    }

    pub fn is_relay_active(&self) -> bool {
        self.relay_active.load(Ordering::Acquire)
    }

    pub fn ptyd_handoff(&self) -> &Arc<PtydHandoffCoordinator> {
        &self.ptyd_handoff
    }

    pub fn supervisors(&self) -> &Arc<Mutex<MachineSupervisorRegistry>> {
        &self.supervisors
    }

    /// Returns a [`DisconnectObserver`] bound to `machine_id` so any
    /// `SshTunnelTransport` disconnect inside the pool feeds `MachineSupervisor`.
    pub fn disconnect_observer_for(&self, machine_id: &str) -> DisconnectObserver {
        let supervisors = Arc::clone(&self.supervisors);
        let id = machine_id.to_string();
        Arc::new(move |cause: DisconnectCause, _stderr: &str| {
            let mut reg = lock(&supervisors);
            let sup = reg.ensure_machine(&id, RemotePosture::Ungated, now_unix_ms());
            let _ = sup.on_disconnect(cause, now_unix_ms());
        })
    }

    /// Ensures a pooled [`RemoteWorkspaceClient`] exists for `machine_id`,
    /// wiring its `SshTunnelTransport` disconnect observer into `MachineSupervisorRegistry`.
    pub fn connect_or_get_tunnel(
        &self,
        machine_id: &str,
        config: RemoteTunnelConfig,
        posture: RemotePosture,
    ) -> Result<Arc<RemoteWorkspaceClient>, TunnelError> {
        if let Some(existing) = lock(&self.tunnels).get(machine_id).cloned() {
            if existing.stats().connected {
                return Ok(existing);
            }
        }
        let now = now_unix_ms();
        {
            let mut reg = lock(&self.supervisors);
            reg.ensure_machine(machine_id, posture, now)
                .begin_connect(now);
        }
        let observer = self.disconnect_observer_for(machine_id);
        match RemoteWorkspaceClient::connect_ssh_with_observer(config, Some(observer)) {
            Ok(client) => {
                let client = Arc::new(client);
                lock(&self.tunnels).insert(machine_id.to_string(), Arc::clone(&client));
                let mut reg = lock(&self.supervisors);
                reg.ensure_machine(machine_id, posture, now_unix_ms())
                    .on_connected(now_unix_ms());
                Ok(client)
            }
            Err(err) => {
                let cause = tunnel_error_to_disconnect_cause(&err);
                let mut reg = lock(&self.supervisors);
                let _ = reg
                    .ensure_machine(machine_id, posture, now_unix_ms())
                    .on_disconnect(cause, now_unix_ms());
                Err(err)
            }
        }
    }

    /// Evaluates opt-in `SSH_AUTH_SOCK` indirection for `machine_id` via its
    /// daemon-owned [`AuthSockBroker`]. Never stores or proxies SSH keys.
    pub fn select_auth_sock(
        &self,
        machine_id: &str,
        policy: AuthSockPolicy,
        candidates: &[AuthSockCandidate],
        inherited_sock: Option<&Path>,
        link_dir: &Path,
    ) -> Result<AuthSockOutcome, crate::runner::error::RunnerRefusal> {
        let mut brokers = lock(&self.auth_sock_brokers);
        let broker = brokers.entry(machine_id.to_string()).or_default();
        broker.select_and_swap(policy, candidates, inherited_sock, link_dir)
    }

    /// Returns current [`MachineStatusSnapshot`] entries for all supervised machines.
    pub fn machine_snapshots(&self) -> Vec<MachineStatusSnapshot> {
        lock(&self.supervisors).all_snapshots(now_unix_ms())
    }

    /// Refreshes liveness for all configured runners in parallel (bounded concurrency),
    /// updating both `cached_liveness` and `MachineSupervisorRegistry`.
    pub fn refresh_all_liveness_parallel(&self) -> usize {
        let descriptors = match self.runner_service.runner_descriptors() {
            Ok(list) => list,
            Err(_) => return 0,
        };
        if descriptors.is_empty() {
            return 0;
        }

        let now = now_unix_ms();
        {
            let mut reg = lock(&self.supervisors);
            for (id, _alias, _provisioned) in &descriptors {
                reg.ensure_machine(id, RemotePosture::Ungated, now);
            }
        }

        let mut results: Vec<(String, Option<BTreeSet<String>>)> =
            Vec::with_capacity(descriptors.len());
        for chunk in descriptors.chunks(PARALLEL_LIVENESS_CONCURRENCY) {
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(chunk.len());
                for (id, _alias, _provisioned) in chunk {
                    let svc = self.runner_service.clone();
                    let runner_id = id.clone();
                    handles.push(scope.spawn(move || {
                        let listed = svc.refresh_liveness_for_runner(&runner_id).unwrap_or(None);
                        (runner_id, listed)
                    }));
                }
                for handle in handles {
                    if let Ok(pair) = handle.join() {
                        results.push(pair);
                    }
                }
            });
        }

        let refreshed = results.len();
        let finished_ms = now_unix_ms();
        let mut cache = lock(&self.cached_liveness);
        let mut reg = lock(&self.supervisors);
        for (id, listed) in results {
            let sup = reg.ensure_machine(&id, RemotePosture::Ungated, finished_ms);
            match &listed {
                Some(_) => sup.on_connected(finished_ms),
                None => {
                    let _ = sup.on_disconnect(DisconnectCause::NetworkDrop, finished_ms);
                }
            }
            cache.insert(id, listed);
        }
        refreshed
    }

    /// Executes one full daemon tick: kill-switch enforcement (`tick_once`),
    /// parallel liveness refresh, and heartbeat watchdog polling.
    pub fn run_tick_cycle(&self) -> TickReport {
        let report = self.runner_service.tick_once();
        let _ = self.refresh_all_liveness_parallel();
        let now = now_unix_ms();
        let mut reg = lock(&self.supervisors);
        let ids: Vec<String> = reg
            .all_snapshots(now)
            .into_iter()
            .map(|s| s.machine_id)
            .collect();
        for id in ids {
            if let Some(sup) = reg.get_mut(&id) {
                let _ = sup.poll_heartbeat(now);
            }
        }
        report
    }

    /// Dispatches one bridge IPC request from the desktop app.
    ///
    /// Returns `(response, should_shutdown)`.
    pub fn handle_request(&self, req: BridgeRequest) -> (BridgeResponse, bool) {
        match req {
            BridgeRequest::Handshake {
                client_version,
                client_pid: _,
            } => {
                let daemon_version = env!("CARGO_PKG_VERSION").to_string();
                let version_match = client_version == daemon_version;
                (
                    BridgeResponse::Handshake {
                        protocol: BRIDGE_PROTOCOL_VERSION,
                        daemon_version,
                        daemon_pid: std::process::id(),
                        relay_active: self.is_relay_active(),
                        version_match,
                    },
                    false,
                )
            }
            BridgeRequest::Ping => (
                BridgeResponse::Pong {
                    uptime_ms: u64::try_from(self.started_at.elapsed().as_millis())
                        .unwrap_or(u64::MAX),
                    relay_active: self.is_relay_active(),
                },
                false,
            ),
            BridgeRequest::RunnerStatus => {
                let status = RunnerStatusWire::from(self.runner_service.status());
                let machines = self.machine_snapshots();
                (BridgeResponse::RunnerStatus { status, machines }, false)
            }
            BridgeRequest::RunnerSessions { repo_path } => {
                let cache_snapshot = lock(&self.cached_liveness).clone();
                match self
                    .runner_service
                    .sessions_from_cached_liveness(repo_path.as_deref(), &cache_snapshot)
                {
                    Ok(sessions) => {
                        let machines = self.machine_snapshots();
                        (BridgeResponse::RunnerSessions { sessions, machines }, false)
                    }
                    Err(err) => (
                        BridgeResponse::Error {
                            code: "runner_sessions_failed".into(),
                            message: err.message().to_string(),
                        },
                        false,
                    ),
                }
            }
            BridgeRequest::MachineSnapshots => (
                BridgeResponse::MachineSnapshots {
                    machines: self.machine_snapshots(),
                },
                false,
            ),
            BridgeRequest::RefreshLiveness => {
                let refreshed = self.refresh_all_liveness_parallel();
                let machines = self.machine_snapshots();
                (
                    BridgeResponse::RefreshLiveness {
                        refreshed,
                        machines,
                    },
                    false,
                )
            }
            BridgeRequest::TriggerTick => {
                let report = self.run_tick_cycle();
                (
                    BridgeResponse::TickReport {
                        stopped: report.stopped,
                        pending: report.pending,
                        unusable: report.unusable,
                    },
                    false,
                )
            }
            BridgeRequest::MaviSshProbe { host, dir } => {
                let probe = run_mavi_ssh_probe(&host, &dir);
                (BridgeResponse::MaviSshProbe { probe }, false)
            }
            BridgeRequest::MaviSshRunRemote {
                host,
                remote_script,
                deadline_ms,
                max_bytes,
            } => {
                let deadline = Duration::from_millis(deadline_ms.clamp(100, 60_000));
                let cap = max_bytes.min(MAVI_MAX_RUN_REMOTE_BYTES);
                match run_mavi_ssh_remote(&host, &remote_script, deadline, cap) {
                    Ok((ok, bytes, truncated)) => (
                        BridgeResponse::MaviSshRunRemote {
                            ok,
                            stdout_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
                            truncated,
                        },
                        false,
                    ),
                    Err(message) => (
                        BridgeResponse::Error {
                            code: "mavi_ssh_failed".into(),
                            message,
                        },
                        false,
                    ),
                }
            }
            BridgeRequest::TakeoverPtyd(req) => {
                #[cfg(unix)]
                {
                    let ack = self.ptyd_handoff.handle_takeover(req);
                    (BridgeResponse::TakeoverPtyd(ack), false)
                }
                #[cfg(not(unix))]
                {
                    let _ = req;
                    (
                        BridgeResponse::Error {
                            code: "unsupported".into(),
                            message: "ptyd handoff requires Unix".into(),
                        },
                        false,
                    )
                }
            }
            BridgeRequest::DesktopDisconnected => {
                self.ptyd_handoff.on_desktop_disconnected();
                (BridgeResponse::Ack, false)
            }
            BridgeRequest::Shutdown => (BridgeResponse::Ack, true),
        }
    }
}

/// Maps a [`TunnelError`] to its corresponding [`DisconnectCause`] for `MachineSupervisor`.
pub(crate) fn tunnel_error_to_disconnect_cause(err: &TunnelError) -> DisconnectCause {
    match err {
        TunnelError::Refused { code, message } => {
            use crate::runner::error::Code;
            match code {
                Code::SshAuthFailed => {
                    if message
                        .to_ascii_lowercase()
                        .contains("too many authentication failures")
                    {
                        DisconnectCause::TooManyAuthFailures
                    } else {
                        DisconnectCause::AuthDenied
                    }
                }
                Code::HostKeyUnknown | Code::HostKeyChanged => DisconnectCause::HostKeyRejected,
                _ => DisconnectCause::NetworkDrop,
            }
        }
        TunnelError::Protocol(_) => DisconnectCause::ProtocolMismatch,
        TunnelError::Timeout { .. } => DisconnectCause::SilentLineTimeout,
        TunnelError::Transport { .. } | TunnelError::Rpc(_) | TunnelError::Closed => {
            DisconnectCause::NetworkDrop
        }
    }
}

/// Runs the periodic 30-second kill-switch and parallel liveness tick loop on Tokio.
pub async fn run_background_tick_loop(
    state: Arc<BridgeState>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    let mut interval = tokio::time::interval(TICK_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = interval.tick() => {
                let st = Arc::clone(&state);
                let _ = tokio::task::spawn_blocking(move || {
                    st.run_tick_cycle();
                }).await;
            }
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Headless-safe strict OpenSSH helpers for Mavi control calls
// ---------------------------------------------------------------------------

fn strict_mavi_ssh_args(host: &str, remote: &str) -> Vec<String> {
    let mut args = vec![
        "-T".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
    ];
    for opt in HARD_SSH_OPTIONS.iter().chain(KEEPALIVE_SSH_OPTIONS.iter()) {
        args.push("-o".to_string());
        args.push((*opt).to_string());
    }
    args.push("--".to_string());
    args.push(host.to_string());
    args.push(remote.to_string());
    args
}

fn confine_ssh_env(command: &mut std::process::Command) {
    let explicit: HashMap<std::ffi::OsString, std::ffi::OsString> = command
        .get_envs()
        .filter_map(|(name, value)| value.map(|v| (name.to_os_string(), v.to_os_string())))
        .collect();
    command.env_clear();
    for name in SSH_ENV_KEEP {
        let value = explicit
            .get(std::ffi::OsStr::new(name))
            .cloned()
            .or_else(|| std::env::var_os(name));
        if let Some(v) = value {
            command.env(name, v);
        }
    }
}

fn sh_quote_posix(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', r"'\''"))
}

fn quoted_dir(dir: &str) -> String {
    if dir == "~" {
        "~".to_owned()
    } else if let Some(rest) = dir.strip_prefix("~/") {
        format!("~/{}", sh_quote_posix(rest))
    } else {
        sh_quote_posix(dir)
    }
}

fn probe_script(dir: &str) -> String {
    format!(
        "exec sh -c {}",
        sh_quote_posix(&format!(
            "cd {} 2>/dev/null || {{ echo {PROBE_SCRIPT_MARK_DIR}; exit 0; }}; {REMOTE_PATH_PREFIX}; \
             command -v claude >/dev/null 2>&1 && echo {PROBE_SCRIPT_MARK_AGENT}; \
             git rev-parse --show-toplevel 2>/dev/null || echo {PROBE_SCRIPT_MARK_REPO}",
            quoted_dir(dir)
        ))
    )
}

fn classify_mavi_probe(
    exit: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> (BridgeMaviProbeKind, String, Option<String>) {
    let err = stderr.to_ascii_lowercase();
    if exit == Some(255) || (exit.is_none() && !err.is_empty()) {
        if err.contains("host key verification failed")
            || err.contains("remote host identification has changed")
        {
            return (
                BridgeMaviProbeKind::HostKey,
                "The host key is unknown or has changed. Connect once from a terminal to confirm it.".into(),
                None,
            );
        }
        if err.contains("permission denied") || err.contains("too many authentication failures") {
            return (
                BridgeMaviProbeKind::AuthFailed,
                "ssh could not sign in without a prompt. Add your key to ssh-agent or ~/.ssh/config.".into(),
                None,
            );
        }
        if [
            "could not resolve",
            "connection refused",
            "timed out",
            "no route to host",
            "network is unreachable",
            "connection closed",
        ]
        .iter()
        .any(|needle| err.contains(needle))
        {
            return (
                BridgeMaviProbeKind::Unreachable,
                "The host did not answer. Check the name and your network.".into(),
                None,
            );
        }
        let first = stderr
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("ssh failed.");
        return (
            BridgeMaviProbeKind::Failed,
            first.chars().take(300).collect(),
            None,
        );
    }
    if stdout.contains(PROBE_SCRIPT_MARK_DIR) {
        return (
            BridgeMaviProbeKind::NoSuchDir,
            "That directory does not exist on the host.".into(),
            None,
        );
    }
    if !stdout.contains(PROBE_SCRIPT_MARK_AGENT) {
        return (
            BridgeMaviProbeKind::AgentMissing,
            "Claude Code is not installed on the host, or not on its PATH.".into(),
            None,
        );
    }
    if stdout.contains(PROBE_SCRIPT_MARK_REPO) {
        return (
            BridgeMaviProbeKind::NotARepo,
            "The directory is not in a Git repository. Mavi can still run there, without change tracking.".into(),
            None,
        );
    }
    let root = stdout
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with('/'))
        .map(str::to_owned);
    (BridgeMaviProbeKind::Ok, "Ready.".into(), root)
}

pub(crate) fn run_mavi_ssh_probe(host: &str, dir: &str) -> BridgeMaviProbe {
    let started = Instant::now();
    let done = |kind, message: String, root| BridgeMaviProbe {
        kind,
        message,
        root,
        millis: started.elapsed().as_millis() as u64,
    };
    if !valid_ssh_destination(host) {
        return done(
            BridgeMaviProbeKind::Failed,
            "That is not a host name ssh accepts here.".into(),
            None,
        );
    }
    if !valid_remote_dir(dir) {
        return done(
            BridgeMaviProbeKind::Failed,
            "Give the directory as an absolute or ~/ path.".into(),
            None,
        );
    }
    let Some(program) = process::find_external_tool("ssh") else {
        return done(
            BridgeMaviProbeKind::SshMissing,
            "ssh is not installed on this computer.".into(),
            None,
        );
    };
    let args = strict_mavi_ssh_args(host, &probe_script(dir));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let mut cmd = process::build_capture_command(
        &program,
        &refs,
        None,
        &[],
        path_var.as_deref(),
        home.as_deref(),
    );
    apply_no_window(&mut cmd);
    confine_ssh_env(&mut cmd);
    let run = match process::run_bounded_capped(
        cmd,
        "ssh",
        MAVI_PROBE_DEADLINE,
        None,
        MAVI_MAX_PROBE_OUTPUT,
    ) {
        Ok(run) => run,
        Err(e) => {
            return done(
                BridgeMaviProbeKind::Failed,
                format!("Could not start ssh: {}", e.message()),
                None,
            )
        }
    };
    if matches!(run.incomplete, Some(Incomplete::Deadline { .. })) {
        return done(
            BridgeMaviProbeKind::Timeout,
            "The host took too long to answer.".into(),
            None,
        );
    }
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
    let code = (run.signal.is_none() && run.status_code >= 0).then_some(run.status_code);
    let (kind, message, root) = classify_mavi_probe(code, &stdout, &stderr);
    done(kind, message, root)
}

pub(crate) fn run_mavi_ssh_remote(
    host: &str,
    remote: &str,
    deadline: Duration,
    max: usize,
) -> Result<(bool, Vec<u8>, bool), String> {
    if !valid_ssh_destination(host) {
        return Err("That is not a host name ssh accepts here.".into());
    }
    let program = process::find_external_tool("ssh")
        .ok_or_else(|| "ssh is not installed on this computer.".to_string())?;
    let args = strict_mavi_ssh_args(host, remote);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let mut cmd = process::build_capture_command(
        &program,
        &refs,
        None,
        &[],
        path_var.as_deref(),
        home.as_deref(),
    );
    apply_no_window(&mut cmd);
    confine_ssh_env(&mut cmd);
    let run = process::run_bounded_capped(cmd, "ssh", deadline, None, max)
        .map_err(|e| e.message().to_string())?;
    let truncated = matches!(run.incomplete, Some(Incomplete::OverCap(_)));
    let ok = run.incomplete.is_none() && run.signal.is_none() && run.status_code == 0;
    Ok((ok, run.stdout, truncated))
}
