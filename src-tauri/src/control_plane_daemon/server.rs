//! Local control-plane daemon server hosted by `wayloded`.
//!
//! Acquires `control-plane.lock`, hosts [`InProcessControlPlane`] and
//! [`ApprovalBrokerServer`] (`approval-broker.sock`), and listens on
//! `control-plane.sock` (Unix domain socket on macOS/Linux; Named Pipe with
//! current-user DACL on Windows) for A2A delivery, terminal orchestration,
//! session metadata binding, hook helpers, and attached Desktop UI clients.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::agent_mailbox::HumanIssuanceLedger;
use crate::alerts::approval_broker::{
    ApprovalBroker, ApprovalBrokerServer, DefaultPresenceProvider, PresenceProvider,
    TrustedApprovalKeyStore, SOCKET_NAME as BROKER_SOCKET_NAME,
};
use crate::alerts::control_plane::{
    ControlPlaneLock, ControlPlaneOwnerMode, ControlPlaneService, InProcessControlPlane,
};
use crate::local_ipc::{self, LocalListener, LocalStream, WakeHandle};
use crate::terminal::orchestrate::{
    HeadlessSessionEvents, OrchestrateUiSink, TerminalChildClosedPayload,
    TerminalChildSpawnedPayload, TerminalOpenFileRequestPayload,
};
use crate::terminal::{SessionEvents, TerminalSessions};
use crate::workbench::WorkbenchState;

use super::protocol::{
    ControlPlaneRequest, ControlPlaneResponse, UiEvent, CONTROL_PLANE_SOCKET_NAME, MAX_FRAME_BYTES,
    OP_RECORD_DEADLINE, PROTOCOL_VERSION,
};

/// Default idle timeout before an unattached `wayloded --control-plane` retires
/// cleanly so orphan daemons do not accumulate across upgrades.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(5 * 60);

/// Configuration for [`ControlPlaneDaemon`].
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub config_dir: PathBuf,
    /// If `Some(d)`, the daemon exits cleanly once `d` has elapsed with no
    /// attached UI client, no active RPC handlers, and no pending approval
    /// tickets. `None` disables idle retirement.
    pub idle_exit: Option<Duration>,
    /// Whether to connect `TerminalSessions` to `waylode-ptyd` on startup.
    pub connect_ptyd: bool,
}

impl DaemonConfig {
    pub fn new(config_dir: PathBuf) -> Self {
        Self {
            config_dir,
            idle_exit: Some(DEFAULT_IDLE_EXIT),
            connect_ptyd: true,
        }
    }
}

/// Manages the currently attached Desktop GUI UI client stream (if any) and
/// pushes UI-specific [`UiEvent`]s to it.
pub(crate) struct UiHub {
    client: Mutex<Option<LocalStream>>,
}

impl UiHub {
    pub(crate) fn new() -> Self {
        Self {
            client: Mutex::new(None),
        }
    }

    pub(crate) fn set_client(&self, stream: LocalStream) {
        let mut guard = self.client.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = Some(stream);
    }

    pub(crate) fn is_attached(&self) -> bool {
        let mut guard = self.client.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(ref stream) = *guard {
            if stream.peer_hung_up_silently() {
                *guard = None;
                return false;
            }
            return true;
        }
        false
    }

    /// Sends `event` to the attached Desktop UI client. Returns `true` if a
    /// live UI client accepted the frame, `false` if no UI client is attached
    /// or the write failed (dropping the dead stream).
    pub(crate) fn send(&self, event: &UiEvent) -> bool {
        let encoded = match serde_json::to_value(event) {
            Ok(v) => v,
            Err(_) => return false,
        };
        let mut guard = self.client.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(ref mut stream) = *guard else {
            return false;
        };
        if local_ipc::write_json_line(stream, &encoded).is_ok() {
            true
        } else {
            *guard = None;
            false
        }
    }
}

/// [`OrchestrateUiSink`] used inside `wayloded`: forwards UI-specific events
/// (`child_spawned`, `child_closed`, `open_file_requested`) to an attached
/// Desktop client via [`UiHub`] while keeping `OrchestrationRegistry` and
/// `SessionLedger` updated even when headless.
struct DaemonOrchestrateUiSink {
    ui_hub: Arc<UiHub>,
}

impl OrchestrateUiSink for DaemonOrchestrateUiSink {
    fn child_spawned(&self, payload: TerminalChildSpawnedPayload) {
        let _ = self.ui_hub.send(&UiEvent::TerminalChildSpawned { payload });
    }

    fn child_closed(&self, payload: TerminalChildClosedPayload) {
        let _ = self.ui_hub.send(&UiEvent::TerminalChildClosed { payload });
    }

    fn open_file_requested(&self, payload: TerminalOpenFileRequestPayload) {
        let _ = self
            .ui_hub
            .send(&UiEvent::TerminalOpenFileRequest { payload });
    }

    fn session_events(&self, state: &TerminalSessions) -> Arc<dyn SessionEvents> {
        Arc::new(HeadlessSessionEvents {
            orchestration: state.orchestration.clone(),
            session_ledger: state.session_ledger.clone(),
        })
    }
}

struct DaemonState {
    control_plane: InProcessControlPlane,
    workbench: WorkbenchState,
    terminals: TerminalSessions,
    ui_hub: Arc<UiHub>,
    stop: Arc<AtomicBool>,
    wake: WakeHandle,
    active_handlers: AtomicUsize,
    last_activity: Mutex<Instant>,
}

impl DaemonState {
    fn touch(&self) {
        let mut guard = self
            .last_activity
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = Instant::now();
    }

    fn idle_elapsed(&self) -> Duration {
        self.last_activity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .elapsed()
    }
}

/// Running local control-plane daemon owning `control-plane.lock`,
/// `approval-broker.sock`, and `control-plane.sock`.
pub struct ControlPlaneDaemon {
    config_dir: PathBuf,
    control_socket: PathBuf,
    broker_socket: PathBuf,
    state: Arc<DaemonState>,
    _broker_server: ApprovalBrokerServer,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// Outcome of attempting to start [`ControlPlaneDaemon`].
#[allow(clippy::large_enum_variant)]
pub enum StartOutcome {
    Started(ControlPlaneDaemon),
    AlreadyOwned,
}

impl ControlPlaneDaemon {
    /// Attempts to acquire `control-plane.lock`, start `ApprovalBrokerServer`,
    /// and bind `control-plane.sock`. Returns [`StartOutcome::AlreadyOwned`] if
    /// another live process already holds `control-plane.lock`.
    pub fn start(config: DaemonConfig) -> Result<StartOutcome, String> {
        let broker_socket = config.config_dir.join(BROKER_SOCKET_NAME);
        let control_socket = config.config_dir.join(CONTROL_PLANE_SOCKET_NAME);

        let Some(lock) = ControlPlaneLock::try_acquire(
            &config.config_dir,
            ControlPlaneOwnerMode::Daemon,
            &broker_socket,
        )?
        else {
            return Ok(StartOutcome::AlreadyOwned);
        };

        let presence: Arc<dyn PresenceProvider> = {
            #[cfg(target_os = "macos")]
            {
                Arc::new(crate::alerts::approval_broker::MacOsPresenceProvider::new(
                    Duration::from_secs(60),
                ))
            }
            #[cfg(not(target_os = "macos"))]
            {
                Arc::new(DefaultPresenceProvider)
            }
        };

        let ledger = Arc::new(HumanIssuanceLedger::new());
        let keys = Arc::new(TrustedApprovalKeyStore::new());
        let host_id = format!("wayloded-{}", std::process::id());
        let broker = Arc::new(
            ApprovalBroker::new(
                host_id,
                config.config_dir.join("agent-mailbox"),
                presence,
                keys,
            )
            .with_human_ledger(ledger),
        );

        let broker_server =
            ApprovalBrokerServer::bind_and_start(broker_socket.clone(), broker.clone())?;
        let control_plane = InProcessControlPlane::new(lock, broker, None);

        let listener = LocalListener::bind(&control_socket, "control-plane socket")?;
        let wake = listener.wake_handle();
        let stop = Arc::new(AtomicBool::new(false));

        let terminals = TerminalSessions::from_settings();
        if config.connect_ptyd {
            if let Err(err) = terminals.connect_host() {
                log::debug!(
                    target: "wayloded",
                    "waylode-ptyd not connected on control-plane startup (will use local/on-demand): {err}"
                );
            }
        }
        let workbench = WorkbenchState::default();
        workbench.attach_terminals(terminals.clone());

        let state = Arc::new(DaemonState {
            control_plane,
            workbench,
            terminals,
            ui_hub: Arc::new(UiHub::new()),
            stop: stop.clone(),
            wake,
            active_handlers: AtomicUsize::new(0),
            last_activity: Mutex::new(Instant::now()),
        });

        let state_bg = state.clone();
        let idle_exit = config.idle_exit;
        let handle = crate::supervisor::spawn_once(
            "wayloded-control-plane",
            "control-plane accept loop",
            move || {
                accept_loop(listener, state_bg, idle_exit);
            },
        )
        .map_err(|e| format!("could not spawn control-plane accept thread: {e}"))?;

        Ok(StartOutcome::Started(Self {
            config_dir: config.config_dir,
            control_socket,
            broker_socket,
            state,
            _broker_server: broker_server,
            handle: Some(handle),
        }))
    }

    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    pub fn control_socket(&self) -> &Path {
        &self.control_socket
    }

    pub fn broker_socket(&self) -> &Path {
        &self.broker_socket
    }

    pub fn control_plane(&self) -> &InProcessControlPlane {
        &self.state.control_plane
    }

    pub fn is_ui_attached(&self) -> bool {
        self.state.ui_hub.is_attached()
    }

    pub fn is_stopped(&self) -> bool {
        self.state.stop.load(Ordering::SeqCst)
    }

    /// Blocks until the accept loop exits (on `Shutdown`, idle retirement, or
    /// external `shutdown()`).
    pub fn wait(mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }

    /// Signals a clean shutdown and joins the accept loop thread.
    pub fn shutdown(&mut self) {
        self.state.stop.store(true, Ordering::SeqCst);
        self.state.wake.notify();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ControlPlaneDaemon {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn accept_loop(listener: LocalListener, state: Arc<DaemonState>, idle_exit: Option<Duration>) {
    let poll_slice = idle_exit
        .map(|d| d.min(Duration::from_secs(1)))
        .unwrap_or(Duration::from_secs(1));
    loop {
        if state.stop.load(Ordering::SeqCst) {
            break;
        }
        if let Some(idle_limit) = idle_exit {
            let active = state.active_handlers.load(Ordering::SeqCst);
            let pending = state
                .control_plane
                .pending_approvals()
                .map_or(0, |v| v.len());
            if active == 0
                && pending == 0
                && !state.ui_hub.is_attached()
                && state.idle_elapsed() >= idle_limit
            {
                log::info!(
                    target: "wayloded",
                    "control-plane daemon idle for {:?}; retiring cleanly",
                    idle_limit
                );
                state.stop.store(true, Ordering::SeqCst);
                break;
            }
        }
        match listener.accept_within(Some(poll_slice)) {
            Ok(Some(stream)) => {
                if state.stop.load(Ordering::SeqCst) {
                    break;
                }
                state.touch();
                let st = state.clone();
                st.active_handlers.fetch_add(1, Ordering::SeqCst);
                if crate::supervisor::spawn_one_of_many(
                    "wayloded-cp-conn",
                    "control-plane connection",
                    move || {
                        handle_connection(stream, &st);
                        st.active_handlers.fetch_sub(1, Ordering::SeqCst);
                        st.touch();
                    },
                )
                .is_err()
                {
                    state.active_handlers.fetch_sub(1, Ordering::SeqCst);
                }
            }
            Ok(None) => {}
            Err(err) => {
                log::warn!(target: "wayloded", "control-plane accept failed: {err}");
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
    listener.cleanup();
}

fn handle_connection(mut stream: LocalStream, state: &DaemonState) {
    let received_at = Instant::now();
    let raw = match local_ipc::read_json_line(&mut stream, MAX_FRAME_BYTES, Duration::from_secs(4))
    {
        Ok(bytes) if !bytes.is_empty() => bytes,
        _ => return,
    };

    // Inspect raw JSON first to reject any forbidden approval-mutating op explicitly.
    let parsed_val: Value = match serde_json::from_slice::<Value>(&raw) {
        Ok(v) if v.is_object() => v,
        _ => {
            let resp = ControlPlaneResponse::err(None, "malformed_json");
            let _ = local_ipc::write_json_line(&mut stream, &json!(resp));
            return;
        }
    };
    let kind = parsed_val
        .get("kind")
        .or_else(|| parsed_val.get("op"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if matches!(
        kind,
        "resolve_approval"
            | "resolve_approval_in_process"
            | "resolve_approval_signed"
            | "record_human_issuance"
            | "approve"
            | "deny"
            | "enroll_key"
    ) {
        let resp = ControlPlaneResponse::err(None, "forbidden_socket_op");
        let _ = local_ipc::write_json_line(&mut stream, &json!(resp));
        return;
    }

    let request: ControlPlaneRequest = match serde_json::from_value(parsed_val) {
        Ok(req) => req,
        Err(_) => {
            let resp = ControlPlaneResponse::err(None, "forbidden_socket_op");
            let _ = local_ipc::write_json_line(&mut stream, &json!(resp));
            return;
        }
    };

    if let Err(err) = request.validate() {
        let resp = ControlPlaneResponse::err(None, err);
        let _ = local_ipc::write_json_line(&mut stream, &json!(resp));
        return;
    }

    if let ControlPlaneRequest::AttachUiClient { pid, version } = request {
        log::info!(
            target: "wayloded",
            "Desktop UI client attached (pid={pid}, version={version})"
        );
        let ack = ControlPlaneResponse::ok(
            None,
            json!({
                "attached": true,
                "daemon_pid": std::process::id(),
                "protocol": PROTOCOL_VERSION,
                "version": env!("CARGO_PKG_VERSION"),
            }),
        );
        if local_ipc::write_json_line(&mut stream, &json!(ack)).is_ok() {
            state.ui_hub.set_client(stream);
        }
        return;
    }

    let resp = dispatch_request(state, request, received_at);
    let _ = local_ipc::write_json_line(&mut stream, &json!(resp));
}

fn dispatch_request(
    state: &DaemonState,
    request: ControlPlaneRequest,
    received_at: Instant,
) -> ControlPlaneResponse {
    match request {
        ControlPlaneRequest::Ping => ControlPlaneResponse::ok(
            None,
            json!({
                "pid": std::process::id(),
                "protocol": PROTOCOL_VERSION,
                "version": env!("CARGO_PKG_VERSION"),
                "ui_attached": state.ui_hub.is_attached(),
            }),
        ),
        ControlPlaneRequest::Shutdown => {
            state.stop.store(true, Ordering::SeqCst);
            state.wake.notify();
            ControlPlaneResponse::ok(None, json!({ "shutting_down": true }))
        }
        ControlPlaneRequest::AttachUiClient { .. } => {
            ControlPlaneResponse::err(None, "unexpected attach_ui_client")
        }
        ControlPlaneRequest::AgentDeliver {
            id,
            repo,
            peer_id,
            msg_id,
            spawn,
            provider,
            branch,
            prompt,
            task_id,
        } => match handle_agent_deliver(
            state,
            &repo,
            &peer_id,
            &msg_id,
            spawn.as_deref(),
            provider.as_deref(),
            branch.as_deref(),
            prompt.as_deref(),
            task_id.as_deref(),
        ) {
            Ok(val) => ControlPlaneResponse::ok(Some(id), val),
            Err(err) => ControlPlaneResponse::err(Some(id), err),
        },
        ControlPlaneRequest::TerminalOrchestrate { id, call } => {
            if matches!(
                call,
                crate::terminal::orchestrate::OrchestrateCall::OpenFile { .. }
            ) && !state.ui_hub.is_attached()
            {
                return ControlPlaneResponse::err(
                    Some(id),
                    "Waylode desktop window is not attached, so the split-pane file viewer cannot open",
                );
            }
            let ui = DaemonOrchestrateUiSink {
                ui_hub: state.ui_hub.clone(),
            };
            let allow_shell_reads = crate::tool_config::agent_defaults().allows_agent_shell_reads();
            match crate::terminal::orchestrate::execute_with_shell_reads(
                &state.terminals,
                &ui,
                call,
                allow_shell_reads,
            ) {
                Ok(val) => ControlPlaneResponse::ok(Some(id), val),
                Err(err) => ControlPlaneResponse::err(Some(id), err),
            }
        }
        ControlPlaneRequest::AgentSessionMeta {
            terminal_id,
            agent,
            conversation_id,
            artifact_dir,
        } => {
            handle_agent_session_meta(state, terminal_id, agent, conversation_id, artifact_dir);
            ControlPlaneResponse::ok(None, json!({ "ok": true }))
        }
        ControlPlaneRequest::AgentTouchedFile {
            terminal_id,
            repo,
            path,
            artifact,
        } => {
            let payload = crate::terminal::TerminalAgentTouchedFilePayload {
                id: terminal_id,
                repo_path: repo,
                path,
                artifact,
            };
            let delivered = state.ui_hub.send(&UiEvent::AgentTouchedFile { payload });
            ControlPlaneResponse::ok(None, json!({ "ok": true, "ui_delivered": delivered }))
        }
        ControlPlaneRequest::GateCommand { id, cwd, command } => {
            match crate::hooks::serve_gate(&cwd, &command) {
                Ok(val) => ControlPlaneResponse::ok(Some(id), val),
                Err(err) => ControlPlaneResponse::err(Some(id), err),
            }
        }
        ControlPlaneRequest::CollisionScan { id, repo, path } => {
            match crate::hooks::serve_collision(&repo, &path) {
                Ok(val) => ControlPlaneResponse::ok(Some(id), val),
                Err(err) => ControlPlaneResponse::err(Some(id), err),
            }
        }
        ControlPlaneRequest::InsightsRead { id, repo } => {
            match crate::hooks::serve_insights(&repo) {
                Ok(val) => ControlPlaneResponse::ok(Some(id), val),
                Err(err) => ControlPlaneResponse::err(Some(id), err),
            }
        }
        ControlPlaneRequest::RecordGitOp {
            id,
            cwd,
            command,
            session_id,
            task_id,
        } => match crate::engine::GitWriter::serve_op_record_fields(
            &id,
            &cwd,
            &command,
            session_id.as_deref(),
            task_id.as_deref(),
            received_at,
            OP_RECORD_DEADLINE,
        ) {
            Ok(val) => ControlPlaneResponse::ok(Some(id), val),
            Err(err) => ControlPlaneResponse::err(Some(id), err),
        },
        ControlPlaneRequest::RecordTurnCheckpoint {
            id,
            cwd,
            session_id,
            event,
            label,
        } => match crate::engine::turn_checkpoint::serve_turn_checkpoint_fields(
            &cwd,
            session_id.as_deref(),
            &event,
            label.as_deref(),
        ) {
            Ok(val) => ControlPlaneResponse::ok(Some(id), val),
            Err(err) => ControlPlaneResponse::err(Some(id), err),
        },
        ControlPlaneRequest::Browse { repo, url } => {
            if let Err(err) = crate::browser::policy::check_loopback(&url) {
                return ControlPlaneResponse::err(None, err);
            }
            if state.ui_hub.send(&UiEvent::Browse { repo, url }) {
                ControlPlaneResponse::ok(None, json!({ "ok": true }))
            } else {
                ControlPlaneResponse::err(
                    None,
                    "Waylode desktop window is not attached, so there is no window to open a browser session in",
                )
            }
        }
        ControlPlaneRequest::AwakeStatus { id } => {
            match crate::desktop::awake::mailbox_status_json() {
                Ok(val) => ControlPlaneResponse::ok(Some(id), val),
                Err(err) => ControlPlaneResponse::err(Some(id), err),
            }
        }
        ControlPlaneRequest::AwakeSession {
            id,
            action,
            duration_secs,
            auto_agents,
            screen_awake,
        } => match crate::desktop::awake::mailbox_session_action(
            &action,
            duration_secs,
            auto_agents,
            screen_awake,
        ) {
            Ok(val) => ControlPlaneResponse::ok(Some(id), val),
            Err(err) => ControlPlaneResponse::err(Some(id), err),
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_agent_deliver(
    state: &DaemonState,
    repo: &str,
    peer_id: &str,
    msg_id: &str,
    spawn: Option<&str>,
    provider: Option<&str>,
    branch: Option<&str>,
    prompt: Option<&str>,
    task_id: Option<&str>,
) -> Result<Value, String> {
    crate::repository_trust::require(Path::new(repo)).map_err(|e| e.message().to_string())?;

    if let Some(mode) = spawn {
        let permission_mode = peer_id.strip_prefix("kickoff:").filter(|m| {
            matches!(
                *m,
                "edit" | "auto_review" | "preapproved" | "ask" | "inspect"
            )
        });
        return handle_kickoff_spawn(
            state,
            repo,
            msg_id,
            mode,
            provider,
            branch,
            prompt,
            task_id,
            permission_mode,
        );
    }

    if peer_id == "teardown:managed" {
        let run_id = task_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("managed teardown requires run_id")?;
        state
            .workbench
            .request("runs.stop_managed", &json!({ "id": run_id }).to_string())
            .map_err(|e| format!("{}: {}", e.code, e.message))?;
        return Ok(json!({
            "ok": true,
            "run_id": run_id,
            "stopped": true,
        }));
    }

    if matches!(peer_id, "teardown:terminal" | "teardown:terminal:force") {
        let target_sid = task_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("terminal teardown requires terminal_session_id")?;
        let force_busy = peer_id.ends_with(":force");
        let ui = DaemonOrchestrateUiSink {
            ui_hub: state.ui_hub.clone(),
        };
        return crate::terminal::orchestrate::close_repo_session(
            &state.terminals,
            &ui,
            repo,
            target_sid,
            branch,
            force_busy,
        );
    }

    if peer_id.starts_with("teardown:idle") {
        let force_busy = peer_id.contains(":force");
        let dry_run = peer_id.contains(":dry");
        let ui = DaemonOrchestrateUiSink {
            ui_hub: state.ui_hub.clone(),
        };
        return crate::terminal::orchestrate::teardown_idle_repo_sessions(
            &state.terminals,
            &ui,
            repo,
            branch,
            force_busy,
            dry_run,
        );
    }

    let peers = crate::engine::agent_bus::list_reconciled_peers(repo)
        .map_err(|e| e.message().to_string())?;
    let Some(peer) = peers.into_iter().find(|p| p.record.peer_id == peer_id) else {
        return Ok(json!({
            "ok": true,
            "delivery_outcome": "queued_for_hook_boundary",
            "channel": "mailbox",
        }));
    };

    let msg = crate::engine::agent_bus::get_message_by_id(repo, msg_id)
        .ok()
        .flatten();
    if msg
        .as_ref()
        .is_some_and(|m| m.hop.unwrap_or(0) >= m.max_hops.unwrap_or(6))
    {
        return Ok(json!({
            "ok": true,
            "delivery_outcome": "paused_hop_limit",
            "channel": "mailbox",
        }));
    }

    if peer.liveness != "live" {
        let outcome = crate::mcp::a2a::deposit_outcome_for_liveness(&peer.liveness);
        return Ok(json!({
            "ok": true,
            "delivery_outcome": outcome,
            "channel": "mailbox",
        }));
    }

    if peer.record.surface == "managed" {
        if let (Some(run_id), Some(m)) = (peer.record.run_id.clone(), msg.as_ref()) {
            let formatted = managed_peer_xml(msg_id, m, &peer.record.peer_id);
            let req_id: String = msg_id
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .take(64)
                .collect();
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let wb = state.workbench.clone();
            let run_id_clone = run_id.clone();
            let _ = crate::supervisor::spawn_one_of_many(
                "agent-deliver-managed",
                "agent-deliver",
                move || {
                    let res = crate::workbench::managed_run::deliver_peer_follow_up(
                        &wb,
                        &run_id_clone,
                        &req_id,
                        &formatted,
                    );
                    let _ = tx.send(res);
                },
            );
            if let Ok(Ok(ans)) = rx.recv_timeout(Duration::from_millis(2800)) {
                let st = ans["state"].as_str().unwrap_or_default();
                if matches!(st, "delivered" | "queued") {
                    let _ = crate::engine::agent_bus::ack_messages(
                        repo,
                        &peer.record.peer_id,
                        &[msg_id.to_string()],
                    );
                    if let (Some(sid), Ok(mb)) = (
                        peer.record.provider_session_id.as_deref(),
                        crate::agent_mailbox::Mailbox::at_default(),
                    ) {
                        let _ = mb.mark_claimed_by_id(sid, msg_id, std::time::SystemTime::now());
                    }
                    let outcome = if st == "queued" {
                        "queued_for_next_turn"
                    } else {
                        "woken_immediately"
                    };
                    return Ok(json!({
                        "ok": true,
                        "delivery_outcome": outcome,
                        "channel": "managed",
                    }));
                }
            }
            return Ok(json!({
                "ok": true,
                "delivery_outcome": "queued_for_hook_boundary",
                "channel": "mailbox",
            }));
        }
    }

    if peer.record.provider == "agy" && peer.record.turn_state != "working" {
        if let Some(tid) = peer.record.terminal_session_id.as_deref() {
            let agy_foreground = crate::terminal::session_context(&state.terminals, tid)
                .ok()
                .is_some_and(|ctx| {
                    crate::terminal::is_agy_foreground_process(ctx.process.as_deref())
                });
            if agy_foreground {
                let payload = json!({
                    "session_id": peer.record.terminal_session_id,
                    "provider_session_id": peer.record.provider_session_id,
                    "peer_id": peer.record.peer_id,
                    "from_peer": msg.as_ref().map(|m| m.from_agent.as_str()),
                    "msg_id": msg_id,
                    "repo": repo,
                });
                let delivered = state.ui_hub.send(&UiEvent::PeerInbox { payload });
                let outcome = if delivered {
                    if peer.record.auto_wake && peer.record.turn_state != "working" {
                        "woken_immediately"
                    } else {
                        "awaiting_banner_confirm"
                    }
                } else {
                    "queued_for_main_wake"
                };
                return Ok(json!({
                    "ok": true,
                    "delivery_outcome": outcome,
                    "channel": "banner",
                }));
            }
        }
    }

    if peer.record.provider == "claude" {
        if let Some(sid) = peer.record.provider_session_id.as_deref() {
            let listening = crate::agent_mailbox::Mailbox::at_default()
                .ok()
                .is_some_and(|mb| mb.listening(sid, std::time::SystemTime::now()));
            if listening {
                return Ok(json!({
                    "ok": true,
                    "delivery_outcome": "woken_immediately",
                    "channel": "mailbox",
                }));
            }
            if peer.record.turn_state != "working" {
                if let Some(tid) = peer.record.terminal_session_id.as_deref() {
                    let claude_live = state.ui_hub.is_attached()
                        && crate::terminal::session_context(&state.terminals, tid)
                            .ok()
                            .is_some_and(|ctx| {
                                !matches!(
                                    ctx.process.as_deref(),
                                    None | Some(
                                        "zsh"
                                            | "bash"
                                            | "sh"
                                            | "fish"
                                            | "dash"
                                            | "csh"
                                            | "tcsh"
                                            | "ksh"
                                    )
                                )
                            });
                    if claude_live {
                        let payload = json!({
                            "session_id": peer.record.terminal_session_id,
                            "provider_session_id": peer.record.provider_session_id,
                            "peer_id": peer.record.peer_id,
                            "from_peer": msg.as_ref().map(|m| m.from_agent.as_str()),
                            "msg_id": msg_id,
                            "repo": repo,
                            "waiter_expired": true,
                        });
                        if state.ui_hub.send(&UiEvent::PeerInbox { payload }) {
                            return Ok(json!({
                                "ok": true,
                                "delivery_outcome": "awaiting_banner_confirm",
                                "channel": "banner",
                            }));
                        }
                    }
                }
            }
        }
    }

    Ok(json!({
        "ok": true,
        "delivery_outcome": "queued_for_hook_boundary",
        "channel": "mailbox",
    }))
}

#[allow(clippy::too_many_arguments)]
fn handle_kickoff_spawn(
    state: &DaemonState,
    repo: &str,
    request_id: &str,
    mode: &str,
    provider: Option<&str>,
    branch: Option<&str>,
    prompt: Option<&str>,
    task_id: Option<&str>,
    permission_mode: Option<&str>,
) -> Result<Value, String> {
    let chosen_provider = provider.unwrap_or("claude");
    if !matches!(chosen_provider, "claude" | "agy" | "codex") {
        return Err(format!("unsupported kickoff provider '{chosen_provider}'"));
    }
    match mode {
        "terminal" => {
            let prompt_text = prompt
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .ok_or("terminal kickoff spawn requires a non-empty prompt")?;
            let payload = json!({
                "repo": repo,
                "worktree_path": repo,
                "provider": chosen_provider,
                "branch": branch,
                "prompt": prompt_text,
                "permission_mode": permission_mode,
                "auto_wake": true,
            });
            let delivered = state.ui_hub.send(&UiEvent::AgentKickoff { payload });
            let outcome = if delivered {
                "spawn_requested"
            } else {
                "queued_for_main_wake"
            };
            Ok(json!({
                "ok": true,
                "spawn": "terminal",
                "provider": chosen_provider,
                "worktree_path": repo,
                "branch": branch,
                "permission_mode": permission_mode,
                "auto_wake": true,
                "delivery_outcome": outcome,
            }))
        }
        "managed" => {
            let tid = task_id
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .ok_or("managed kickoff spawn requires task_id")?;
            let wb = state.workbench.clone();
            let (resolved_task_id, source_revision, repo_id, repo_revision) = wb
                .resolve_task_for_kickoff(repo, tid)
                .map_err(|e| format!("{}: {}", e.code, e.message))?;
            let chosen_permission = permission_mode.unwrap_or("edit");
            let repo_path_ref = Path::new(repo);
            let already_linked_wt = match (
                crate::engine::git_cli::resolve_git_dir(repo_path_ref),
                crate::engine::git_cli::resolve_git_common_dir(repo_path_ref),
            ) {
                (Ok(gd), Ok(cd)) => gd != cd,
                _ => false,
            };
            let clean_req: String = request_id
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .take(48)
                .collect();
            let run_id = format!("run_{clean_req}");
            let prepare_body = json!({
                "id": run_id,
                "request_id": format!("prep_{clean_req}"),
                "task_id": resolved_task_id,
                "source_revision": source_revision,
                "repository_id": repo_id,
                "repository_revision": repo_revision,
                "provider": chosen_provider,
                "permission_mode": chosen_permission,
                "repo_path": repo,
                "worktree": !already_linked_wt,
            });
            let prepared = wb
                .request("runs.prepare_managed", &prepare_body.to_string())
                .map_err(|e| format!("{}: {}", e.code, e.message))?;
            let effective_cwd = prepared["item"]["cwd"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(repo)
                .to_string();
            let launch_id = run_id.clone();
            let kickoff_prompt = prompt
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            crate::supervisor::spawn_one_of_many(
                "agent-kickoff-managed",
                "agent-kickoff",
                move || {
                    let launch_body = json!({
                        "id": launch_id,
                        "max_continuations": 4,
                    });
                    if let Err(err) = wb.request("runs.launch_managed", &launch_body.to_string()) {
                        log::warn!(
                            target: "workbench",
                            "managed kickoff launch {} failed: {}: {}",
                            launch_id,
                            err.code,
                            err.message
                        );
                        return;
                    }
                    if let Some(note) = kickoff_prompt {
                        let req_id = format!("kickoff_ctx_{launch_id}");
                        let _ = crate::workbench::managed_run::deliver_peer_follow_up(
                            &wb, &launch_id, &req_id, &note,
                        );
                    }
                },
            )
            .map_err(|e| format!("could not launch managed kickoff worker: {e}"))?;
            Ok(json!({
                "ok": true,
                "spawn": "managed",
                "provider": chosen_provider,
                "permission_mode": chosen_permission,
                "branch": branch,
                "worktree_path": effective_cwd,
                "run_id": run_id,
                "delivery_outcome": "launch_scheduled",
            }))
        }
        other => Err(format!("unsupported spawn surface '{other}'")),
    }
}

fn handle_agent_session_meta(
    state: &DaemonState,
    terminal_id: String,
    agent: String,
    conversation_id: String,
    artifact_dir: Option<String>,
) {
    state.terminals.record_agent_meta(
        &terminal_id,
        crate::terminal::AgentSessionMeta {
            agent: agent.clone(),
            conversation_id: conversation_id.clone(),
            artifact_dir: artifact_dir.clone(),
        },
    );
    let repo_path = state
        .terminals
        .session_ledger()
        .brief(&terminal_id)
        .map(|b| b.repo_path)
        .or_else(|| {
            crate::terminal::list_sessions(&state.terminals)
                .ok()
                .and_then(|list| {
                    list.into_iter()
                        .find(|s| s.id == terminal_id)
                        .map(|s| s.repo)
                })
        });
    if let Some(repo) = repo_path
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty() && crate::repository_trust::require(Path::new(r)).is_ok())
    {
        let provider_sid = crate::workbench::terminal_command::is_canonical_uuid(&conversation_id)
            .then(|| conversation_id.to_ascii_lowercase());
        let _ = crate::engine::agent_bus::upsert_peer_with_meta(
            repo,
            crate::engine::agent_bus::PeerRichUpsert {
                base: crate::engine::agent_bus::PeerUpsert {
                    peer_id: None,
                    provider: agent.clone(),
                    surface: "terminal".to_string(),
                    provider_session_id: provider_sid,
                    terminal_session_id: Some(terminal_id.clone()),
                    run_id: None,
                    worktree_path: String::new(),
                    branch: None,
                    role: None,
                    turn_state: None,
                    auto_wake: None,
                    pid: None,
                    proc_identity: None,
                    proc_start_ns: None,
                    transcript_path: None,
                },
                artifact_dir: artifact_dir.clone(),
                ..Default::default()
            },
        );
    }
    let payload = crate::terminal::TerminalAgentMetaPayload {
        id: terminal_id,
        agent,
        conversation_id,
        artifact_dir,
    };
    let _ = state.ui_hub.send(&UiEvent::AgentSessionMeta { payload });
}

fn managed_peer_xml(
    msg_id: &str,
    m: &crate::engine::agent_bus::AgentBusMessage,
    to_peer: &str,
) -> String {
    crate::hooks::deliver::format_peer_xml_to(
        msg_id,
        &m.from_agent,
        "peer",
        m.branch.as_deref().unwrap_or(""),
        m.thread_key.as_deref().unwrap_or(""),
        m.hop.unwrap_or(1),
        m.max_hops.unwrap_or(6),
        Some(to_peer),
        &m.body,
    )
}
