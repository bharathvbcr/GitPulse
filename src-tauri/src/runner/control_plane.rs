//! Shared remote RPC control plane (`RemoteControlPlane`) unifying runner,
//! Mavi, and workspace queries onto persistent multiplexed
//! [`RemoteWorkspaceClient`] tunnels supervised by [`MachineSupervisorRegistry`]
//! and opt-in [`AuthSockBroker`].
//!
//! # Security & lifecycle invariants
//!
//! - **Canonical machine keys:** connections and supervisors are keyed by
//!   canonical host-key fingerprint (`SHA256:...`) when known, or runner ID /
//!   validated host alias.
//! - **Protocol mismatch fail-closed:** a remote daemon with a mismatched
//!   protocol transitions to [`MachineConnectionState::NeedsUpdate`] and is
//!   never auto-retried.
//! - **Anti-fail2ban auth backoff & host-key refusal:** auth failures follow
//!   the `2m -> 5m -> 10m` ladder; host-key rejections stop retries immediately.
//! - **Unidirectional trust boundary:** every machine enforces
//!   [`UnidirectionalTrustBoundary::enforced`] so remote daemons can never
//!   invoke local Mac RPCs or request unattended modes on ungated hosts.
//! - **Opt-in `SSH_AUTH_SOCK` brokering:** disabled by default and strictly
//!   refused on untrusted repositories via [`AuthSockBroker`].

use crate::runner::error::{Code, RunnerRefusal};
use crate::runner::transport::auth_sock::{
    AuthSockBroker, AuthSockCandidate, AuthSockOutcome, AuthSockPolicy,
};
use crate::runner::transport::supervisor::{
    classify_disconnect, DisconnectCause, HeartbeatVerdict, MachineConnectionState,
    MachineStatusSnapshot, MachineSupervisorRegistry,
};
use crate::runner::transport::{
    MachineIdentityIndex, MachineMergeOutcome, RemotePosture, UnidirectionalTrustBoundary,
};
use crate::runner::tunnel::{
    ReconnectPolicy, RemoteTunnelConfig, RemoteWorkspaceClient, SshTunnelTransport, TunnelError,
    TunnelObservers, TunnelTransport,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static GLOBAL_CONTROL_PLANE: OnceLock<Arc<RemoteControlPlane>> = OnceLock::new();

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Current wall-clock timestamp in milliseconds since Unix epoch.
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Classifies a [`TunnelError`] (and optional raw stderr tail) into a
/// [`DisconnectCause`] for [`MachineSupervisor::on_disconnect`].
pub fn disconnect_cause_from_error(err: &TunnelError, stderr: Option<&str>) -> DisconnectCause {
    if let Some(tail) = stderr.filter(|s| !s.trim().is_empty()) {
        return classify_disconnect(tail, None);
    }
    match err {
        TunnelError::Protocol(_) => DisconnectCause::ProtocolMismatch,
        TunnelError::Rpc(rpc) if rpc.kind == "protocol_mismatch" => {
            DisconnectCause::ProtocolMismatch
        }
        TunnelError::Refused { code, message } => match code {
            Code::HostKeyUnknown | Code::HostKeyChanged => DisconnectCause::HostKeyRejected,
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
            _ => classify_disconnect(message, None),
        },
        TunnelError::Timeout { .. } => DisconnectCause::SilentLineTimeout,
        TunnelError::Transport { message, .. } => classify_disconnect(message, None),
        TunnelError::Rpc(_) | TunnelError::Closed => DisconnectCause::NetworkDrop,
    }
}

/// Summary of one [`RemoteControlPlane::heartbeat_sweep`] pass.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ControlPlaneHeartbeatReport {
    pub checked: usize,
    pub pings_ok: usize,
    pub pings_failed: usize,
    pub silent_timeouts: usize,
    pub reconnects_attempted: usize,
    pub reconnects_succeeded: usize,
    pub needs_update: usize,
}

/// Shared manager owning one [`MachineSupervisorRegistry`], a pool of
/// persistent multiplexed [`RemoteWorkspaceClient`] connections, and per-machine
/// [`AuthSockBroker`] instances keyed by canonical host-key fingerprint or
/// runner ID.
pub struct RemoteControlPlane {
    supervisors: Arc<Mutex<MachineSupervisorRegistry>>,
    clients: Mutex<HashMap<String, Arc<RemoteWorkspaceClient>>>,
    auth_socks: Mutex<HashMap<String, AuthSockBroker>>,
    identities: Mutex<MachineIdentityIndex>,
    daemon_unavailable: Mutex<HashSet<String>>,
}

impl Default for RemoteControlPlane {
    fn default() -> Self {
        Self::new()
    }
}

impl RemoteControlPlane {
    /// Returns the process-wide shared [`RemoteControlPlane`].
    pub fn global() -> &'static Arc<RemoteControlPlane> {
        GLOBAL_CONTROL_PLANE.get_or_init(|| Arc::new(Self::new()))
    }

    /// Creates an isolated control plane instance (primarily for tests).
    pub fn new() -> Self {
        Self {
            supervisors: Arc::new(Mutex::new(MachineSupervisorRegistry::new())),
            clients: Mutex::new(HashMap::new()),
            auth_socks: Mutex::new(HashMap::new()),
            identities: Mutex::new(MachineIdentityIndex::new()),
            daemon_unavailable: Mutex::new(HashSet::new()),
        }
    }

    /// Registers or deduplicates a machine's SSH host-key fingerprint and alias.
    pub fn register_identity(
        &self,
        fingerprint: &str,
        alias: &str,
        endpoint: Option<&str>,
    ) -> Result<MachineMergeOutcome, RunnerRefusal> {
        lock(&self.identities).register_or_merge(fingerprint, alias, endpoint)
    }

    /// Resolves `alias_or_id` to its canonical host-key fingerprint if known,
    /// otherwise returns `alias_or_id` unchanged.
    pub fn canonical_machine_id(&self, alias_or_id: &str) -> String {
        if let Some(identity) = lock(&self.identities).by_alias(alias_or_id) {
            return identity.host_key_fingerprint.clone();
        }
        alias_or_id.to_string()
    }

    /// Returns the enforced unidirectional trust boundary for `machine_id`.
    pub fn trust_boundary(&self, machine_id: &str) -> UnidirectionalTrustBoundary {
        let canonical = self.canonical_machine_id(machine_id);
        let posture = lock(&self.supervisors)
            .get(&canonical)
            .map(|sup| sup.posture())
            .unwrap_or(RemotePosture::Ungated);
        UnidirectionalTrustBoundary::enforced(posture)
    }

    /// Marks `machine_id` as lacking a remote `waylode daemon --serve-stdio`
    /// binary so callers degrade cleanly to strict `runner::ssh` fallback.
    pub fn mark_daemon_unavailable(&self, machine_id: &str) {
        let canonical = self.canonical_machine_id(machine_id);
        lock(&self.daemon_unavailable).insert(canonical);
    }

    /// Clears a cached daemon-unavailable mark (e.g. after re-probing or install).
    pub fn clear_daemon_unavailable(&self, machine_id: &str) {
        let canonical = self.canonical_machine_id(machine_id);
        lock(&self.daemon_unavailable).remove(&canonical);
    }

    /// Whether `machine_id` was previously observed to lack a remote daemon.
    pub fn is_daemon_unavailable(&self, machine_id: &str) -> bool {
        let canonical = self.canonical_machine_id(machine_id);
        lock(&self.daemon_unavailable).contains(&canonical)
    }

    /// Returns an already-connected [`RemoteWorkspaceClient`] for `machine_id`,
    /// if one is live in the pool and not in [`MachineConnectionState::NeedsUpdate`].
    pub fn get_connected_client(&self, machine_id: &str) -> Option<Arc<RemoteWorkspaceClient>> {
        let canonical = self.canonical_machine_id(machine_id);
        if lock(&self.supervisors)
            .get(&canonical)
            .is_some_and(|s| s.state() == MachineConnectionState::NeedsUpdate)
        {
            return None;
        }
        let client = lock(&self.clients).get(&canonical).cloned()?;
        if client.stats().connected {
            Some(client)
        } else {
            None
        }
    }

    /// Returns `true` if `machine_id` has a live client advertising `method` in
    /// its `daemon.handshake` / `daemon.capabilities` method list.
    pub fn client_supporting(
        &self,
        machine_id: &str,
        method: &str,
    ) -> Option<Arc<RemoteWorkspaceClient>> {
        let client = self.get_connected_client(machine_id)?;
        let supported = client
            .cached_capabilities()
            .is_some_and(|caps| caps.methods.iter().any(|m| m == method));
        if supported {
            Some(client)
        } else {
            None
        }
    }

    /// Connects (or reuses a live pooled) [`RemoteWorkspaceClient`] over strict
    /// OpenSSH or any validated [`crate::runner::transport::via::ViaTransport`].
    pub fn connect_or_get(
        &self,
        machine_id: &str,
        config: RemoteTunnelConfig,
        posture: RemotePosture,
    ) -> Result<Arc<RemoteWorkspaceClient>, TunnelError> {
        let timeout = config.request_timeout;
        let policy = config.reconnect_policy.clone();
        let transport = Arc::new(SshTunnelTransport::new(config)?);
        self.connect_or_get_with_transport(machine_id, transport, timeout, policy, posture)
    }

    /// Connects (or reuses a live pooled) [`RemoteWorkspaceClient`] using an
    /// arbitrary [`TunnelTransport`], wired to [`MachineSupervisorRegistry`].
    pub fn connect_or_get_with_transport(
        &self,
        machine_id: &str,
        transport: Arc<dyn TunnelTransport>,
        request_timeout: Duration,
        reconnect_policy: ReconnectPolicy,
        posture: RemotePosture,
    ) -> Result<Arc<RemoteWorkspaceClient>, TunnelError> {
        let canonical = self.canonical_machine_id(machine_id);
        let now = now_unix_ms();

        if let Some(existing) = self.get_connected_client(&canonical) {
            return Ok(existing);
        }

        {
            let mut reg = lock(&self.supervisors);
            let sup = reg.ensure_machine(&canonical, posture, now);
            sup.set_posture(posture);
            if sup.state() == MachineConnectionState::NeedsUpdate {
                return Err(TunnelError::Protocol(format!(
                    "remote machine '{canonical}' requires a daemon update (protocol mismatch)"
                )));
            }
            if matches!(
                sup.state(),
                MachineConnectionState::NeedsLogin | MachineConnectionState::Unreachable
            ) && !sup.retry_due(now)
            {
                return Err(TunnelError::Transport {
                    message: format!("reconnect backoff active for remote machine '{canonical}'"),
                    transient: false,
                });
            }
            sup.begin_connect(now);
        }

        let observers = self.build_observers(&canonical);
        match RemoteWorkspaceClient::connect_with_transport_and_observers(
            transport,
            request_timeout,
            reconnect_policy,
            observers,
        ) {
            Ok(client) => {
                let connected_at = now_unix_ms();
                {
                    let mut reg = lock(&self.supervisors);
                    let sup = reg.ensure_machine(&canonical, posture, connected_at);
                    sup.on_connected(connected_at);
                }
                lock(&self.daemon_unavailable).remove(&canonical);
                let client = Arc::new(client);
                lock(&self.clients).insert(canonical, Arc::clone(&client));
                Ok(client)
            }
            Err(err) => {
                let failed_at = now_unix_ms();
                let cause = disconnect_cause_from_error(&err, None);
                {
                    let mut reg = lock(&self.supervisors);
                    let sup = reg.ensure_machine(&canonical, posture, failed_at);
                    sup.on_disconnect(cause, failed_at);
                }
                Err(err)
            }
        }
    }

    fn build_observers(&self, canonical_id: &str) -> TunnelObservers {
        let supervisors_rx = Arc::clone(&self.supervisors);
        let id_rx = canonical_id.to_string();
        let on_rx_bytes = Arc::new(move |bytes: u64| {
            let now = now_unix_ms();
            if let Some(sup) = lock(&supervisors_rx).get_mut(&id_rx) {
                sup.observe_rx_bytes(bytes, now);
            }
        });

        let supervisors_dc = Arc::clone(&self.supervisors);
        let id_dc = canonical_id.to_string();
        let on_disconnect = Arc::new(move |err: &TunnelError, stderr: Option<&str>| {
            let now = now_unix_ms();
            let cause = disconnect_cause_from_error(err, stderr);
            if let Some(sup) = lock(&supervisors_dc).get_mut(&id_dc) {
                sup.on_disconnect(cause, now);
            }
        });

        TunnelObservers {
            on_rx_bytes: Some(on_rx_bytes),
            on_disconnect: Some(on_disconnect),
        }
    }

    /// Manually records inbound bytes for `machine_id` at `now_ms` (useful for
    /// deterministic supervisor/watchdog tests).
    pub fn observe_rx_bytes(&self, machine_id: &str, bytes: u64, now_ms: u64) {
        let canonical = self.canonical_machine_id(machine_id);
        if let Some(sup) = lock(&self.supervisors).get_mut(&canonical) {
            sup.observe_rx_bytes(bytes, now_ms);
        }
    }

    /// Runs concurrent `daemon.ping` heartbeats, [`MachineSupervisor::poll_heartbeat`]
    /// silent-line checks, and due supervised reconnects across all tracked
    /// machines.
    pub fn heartbeat_sweep(&self, now_ms: u64) -> ControlPlaneHeartbeatReport {
        enum Action {
            Ping(String, Arc<RemoteWorkspaceClient>),
            Reconnect(String, Arc<RemoteWorkspaceClient>),
        }

        let mut report = ControlPlaneHeartbeatReport::default();
        let mut actions = Vec::new();

        let entries: Vec<(String, Arc<RemoteWorkspaceClient>)> = lock(&self.clients)
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect();

        {
            let mut reg = lock(&self.supervisors);
            for (machine_id, client) in &entries {
                report.checked += 1;
                let Some(sup) = reg.get_mut(machine_id) else {
                    continue;
                };
                match sup.state() {
                    MachineConnectionState::NeedsUpdate => {
                        report.needs_update += 1;
                    }
                    MachineConnectionState::Connected => {
                        let (verdict, decision) = sup.poll_heartbeat(now_ms);
                        match verdict {
                            HeartbeatVerdict::SilentLineDead { silent_for_ms } => {
                                report.silent_timeouts += 1;
                                client.drop_active_session(TunnelError::Transport {
                                    message: format!("silent line timeout after {silent_for_ms}ms"),
                                    transient: true,
                                });
                                if decision.is_some_and(|d| d.fast_retry) {
                                    sup.begin_connect(now_ms);
                                    actions.push(Action::Reconnect(
                                        machine_id.clone(),
                                        Arc::clone(client),
                                    ));
                                }
                            }
                            HeartbeatVerdict::SendKeepalive | HeartbeatVerdict::Healthy => {
                                actions.push(Action::Ping(machine_id.clone(), Arc::clone(client)));
                            }
                        }
                    }
                    MachineConnectionState::Unreachable | MachineConnectionState::NeedsLogin => {
                        if sup.retry_due(now_ms) {
                            sup.begin_connect(now_ms);
                            actions.push(Action::Reconnect(machine_id.clone(), Arc::clone(client)));
                        }
                    }
                    MachineConnectionState::Connecting => {}
                }
            }
        }

        if actions.is_empty() {
            return report;
        }

        enum Outcome {
            PingOk(String),
            PingErr(String, TunnelError),
            ReconnectOk(String),
            ReconnectErr(String, TunnelError),
        }

        let outcomes: Vec<Outcome> = std::thread::scope(|scope| {
            let handles: Vec<_> = actions
                .into_iter()
                .map(|action| {
                    scope.spawn(move || match action {
                        Action::Ping(id, client) => match client.ping() {
                            Ok(_) => Outcome::PingOk(id),
                            Err(err) => Outcome::PingErr(id, err),
                        },
                        Action::Reconnect(id, client) => match client.reconnect() {
                            Ok(()) => Outcome::ReconnectOk(id),
                            Err(err) => Outcome::ReconnectErr(id, err),
                        },
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });

        let mut reg = lock(&self.supervisors);
        for outcome in outcomes {
            match outcome {
                Outcome::PingOk(id) => {
                    report.pings_ok += 1;
                    if let Some(sup) = reg.get_mut(&id) {
                        // A successful ping reply proves the stream is alive.
                        sup.observe_rx_bytes(1, now_ms);
                    }
                }
                Outcome::PingErr(id, err) => {
                    report.pings_failed += 1;
                    let cause = disconnect_cause_from_error(&err, None);
                    if let Some(sup) = reg.get_mut(&id) {
                        if sup.state() == MachineConnectionState::Connected {
                            sup.on_disconnect(cause, now_ms);
                        }
                    }
                }
                Outcome::ReconnectOk(id) => {
                    report.reconnects_attempted += 1;
                    report.reconnects_succeeded += 1;
                    if let Some(sup) = reg.get_mut(&id) {
                        sup.on_connected(now_ms);
                    }
                }
                Outcome::ReconnectErr(id, err) => {
                    report.reconnects_attempted += 1;
                    let cause = disconnect_cause_from_error(&err, None);
                    if let Some(sup) = reg.get_mut(&id) {
                        sup.on_disconnect(cause, now_ms);
                    }
                }
            }
        }

        report
    }

    /// Resolves an explicit opt-in `SSH_AUTH_SOCK` lease for `machine_id` on a
    /// trusted repository only (Requirement 8).
    pub fn select_auth_sock(
        &self,
        machine_id: &str,
        policy: AuthSockPolicy,
        candidates: &[AuthSockCandidate],
        inherited_sock: Option<&Path>,
        link_dir: &Path,
    ) -> Result<AuthSockOutcome, RunnerRefusal> {
        let canonical = self.canonical_machine_id(machine_id);
        let mut brokers = lock(&self.auth_socks);
        let broker = brokers.entry(canonical).or_default();
        broker.select_and_swap(policy, candidates, inherited_sock, link_dir)
    }

    /// Marks `failed_lease_id` unhealthy and fails over to the next live
    /// candidate lease (or falls back to the inherited agent).
    pub fn failover_auth_sock(
        &self,
        machine_id: &str,
        failed_lease_id: &str,
        policy: AuthSockPolicy,
        candidates: &[AuthSockCandidate],
        inherited_sock: Option<&Path>,
        link_dir: &Path,
    ) -> Result<AuthSockOutcome, RunnerRefusal> {
        let canonical = self.canonical_machine_id(machine_id);
        let mut brokers = lock(&self.auth_socks);
        let broker = brokers.entry(canonical).or_default();
        broker.failover(
            failed_lease_id,
            policy,
            candidates,
            inherited_sock,
            link_dir,
        )
    }

    /// Clears failed `SSH_AUTH_SOCK` leases for `machine_id`.
    pub fn reset_auth_sock_failures(&self, machine_id: &str) {
        let canonical = self.canonical_machine_id(machine_id);
        if let Some(broker) = lock(&self.auth_socks).get_mut(&canonical) {
            broker.reset_failed_leases();
        }
    }

    /// Returns the current [`MachineStatusSnapshot`] for `machine_id`.
    pub fn supervisor_snapshot(
        &self,
        machine_id: &str,
        now_ms: u64,
    ) -> Option<MachineStatusSnapshot> {
        let canonical = self.canonical_machine_id(machine_id);
        lock(&self.supervisors).snapshot(&canonical, now_ms)
    }

    /// Returns status snapshots for all tracked machines.
    pub fn all_supervisor_snapshots(&self, now_ms: u64) -> Vec<MachineStatusSnapshot> {
        lock(&self.supervisors).all_snapshots(now_ms)
    }

    /// Returns the number of tracked clients currently in the pool.
    pub fn tracked_client_count(&self) -> usize {
        lock(&self.clients).len()
    }

    /// Shuts down and removes a single machine from the pool.
    pub fn remove(&self, machine_id: &str) {
        let canonical = self.canonical_machine_id(machine_id);
        if let Some(client) = lock(&self.clients).remove(&canonical) {
            client.shutdown();
        }
    }

    /// Gracefully shuts down all pooled remote daemon tunnels.
    pub fn shutdown_all(&self) {
        let clients: Vec<_> = lock(&self.clients).drain().collect();
        for (_, client) in clients {
            client.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::protocol::{RpcRequest, RpcResponse, MAX_FRAME_BYTES};
    use crate::daemon::{serve_streams, DaemonConfig};
    use crate::ndjson::read_frame;
    use crate::runner::tunnel::TransportStream;
    use std::collections::VecDeque;
    use std::io::{self, BufReader, BufWriter, Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    struct PipeReader {
        rx: mpsc::Receiver<Vec<u8>>,
        buf: VecDeque<u8>,
    }

    impl Read for PipeReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.buf.is_empty() {
                match self.rx.recv() {
                    Ok(chunk) if !chunk.is_empty() => self.buf.extend(chunk),
                    Ok(_) | Err(_) => return Ok(0),
                }
            }
            let n = out.len().min(self.buf.len());
            for byte in out.iter_mut().take(n) {
                *byte = self.buf.pop_front().unwrap();
            }
            Ok(n)
        }
    }

    struct PipeWriter {
        tx: mpsc::Sender<Vec<u8>>,
    }

    impl Write for PipeWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.tx
                .send(buf.to_vec())
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))?;
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn pipe() -> (PipeWriter, PipeReader) {
        let (tx, rx) = mpsc::channel();
        (
            PipeWriter { tx },
            PipeReader {
                rx,
                buf: VecDeque::new(),
            },
        )
    }

    struct InProcessDaemonTransport {
        opens: AtomicUsize,
        wrong_protocol: bool,
        stderr_on_eof: Option<String>,
    }

    impl TunnelTransport for InProcessDaemonTransport {
        fn open(&self) -> Result<TransportStream, TunnelError> {
            self.opens.fetch_add(1, Ordering::Relaxed);
            let (c2s_w, c2s_r) = pipe();
            let (s2c_w, s2c_r) = pipe();
            let wrong_proto = self.wrong_protocol;
            let stderr_tail = self
                .stderr_on_eof
                .clone()
                .map(|msg| Arc::new(Mutex::new(msg)));

            if self.stderr_on_eof.is_some() {
                // Simulate immediate SSH auth/hostkey disconnect before any stdout frame.
                drop(s2c_w);
                drop(c2s_r);
            } else {
                std::thread::spawn(move || {
                    if !wrong_proto {
                        let cfg = DaemonConfig::default();
                        let _ = serve_streams(BufReader::new(c2s_r), BufWriter::new(s2c_w), &cfg);
                        return;
                    }
                    let mut reader = BufReader::new(c2s_r);
                    let mut writer = BufWriter::new(s2c_w);
                    if let Ok(Some(line)) = read_frame(&mut reader, MAX_FRAME_BYTES) {
                        if let Ok(req) = serde_json::from_str::<RpcRequest>(line.trim()) {
                            let resp = RpcResponse {
                                protocol: "waylode-daemon/v99".to_string(),
                                id: req.id,
                                result: Some(serde_json::json!({
                                    "protocol": "waylode-daemon/v99",
                                    "client_accepted": false,
                                })),
                                error: None,
                            };
                            let encoded = serde_json::to_string(&resp).unwrap();
                            let _ = writer.write_all(encoded.as_bytes());
                            let _ = writer.write_all(b"\n");
                            let _ = writer.flush();
                        }
                    }
                });
            }

            Ok(TransportStream {
                writer: Box::new(c2s_w),
                reader: Box::new(BufReader::new(s2c_r)),
                close_hook: None,
                stderr_tail,
            })
        }
    }

    #[test]
    fn control_plane_reuses_single_stream_and_tracks_rx_bytes_and_heartbeat() {
        let cp = RemoteControlPlane::new();
        let transport = Arc::new(InProcessDaemonTransport {
            opens: AtomicUsize::new(0),
            wrong_protocol: false,
            stderr_on_eof: None,
        });
        let fp = "SHA256:1du51XbS2iM93jG0GybHe/gSsXwq0auILyUfZ0dzeSg";
        cp.register_identity(fp, "devbox.local", Some("192.168.1.50:22"))
            .unwrap();

        let c1 = cp
            .connect_or_get_with_transport(
                "devbox.local",
                Arc::clone(&transport) as Arc<dyn TunnelTransport>,
                Duration::from_secs(2),
                ReconnectPolicy::default(),
                RemotePosture::Ungated,
            )
            .unwrap();
        let c2 = cp
            .connect_or_get_with_transport(
                fp,
                Arc::clone(&transport) as Arc<dyn TunnelTransport>,
                Duration::from_secs(2),
                ReconnectPolicy::default(),
                RemotePosture::Ungated,
            )
            .unwrap();

        assert!(Arc::ptr_eq(&c1, &c2));
        assert_eq!(transport.opens.load(Ordering::Relaxed), 1);

        let ping = c1.ping().unwrap();
        assert!(ping.ok);

        let now = now_unix_ms();
        let snap = cp.supervisor_snapshot("devbox.local", now).unwrap();
        assert_eq!(snap.state, MachineConnectionState::Connected);
        assert!(snap.total_rx_bytes > 0);

        // Concurrent heartbeat sweep succeeds without spawning extra tunnels.
        let sweep = cp.heartbeat_sweep(now + 1_000);
        assert_eq!(sweep.checked, 1);
        assert_eq!(sweep.pings_ok, 1);
        assert_eq!(transport.opens.load(Ordering::Relaxed), 1);

        // Silent-line timeout > 60s triggers silent timeout + fast retry reconnect.
        let silent = cp.heartbeat_sweep(now + 120_000);
        assert_eq!(silent.silent_timeouts, 1);
        assert_eq!(silent.reconnects_attempted, 1);
        assert_eq!(silent.reconnects_succeeded, 1);
        assert_eq!(transport.opens.load(Ordering::Relaxed), 2);

        cp.shutdown_all();
    }

    #[test]
    fn protocol_mismatch_transitions_to_needs_update_with_no_auto_retry() {
        let cp = RemoteControlPlane::new();
        let transport = Arc::new(InProcessDaemonTransport {
            opens: AtomicUsize::new(0),
            wrong_protocol: true,
            stderr_on_eof: None,
        });

        let err = cp
            .connect_or_get_with_transport(
                "r-mismatch",
                Arc::clone(&transport) as Arc<dyn TunnelTransport>,
                Duration::from_secs(2),
                ReconnectPolicy::default(),
                RemotePosture::Ungated,
            )
            .err()
            .expect("protocol mismatch must fail");
        assert!(matches!(err, TunnelError::Protocol(_)));

        let snap = cp.supervisor_snapshot("r-mismatch", now_unix_ms()).unwrap();
        assert_eq!(snap.state, MachineConnectionState::NeedsUpdate);
        assert_eq!(snap.next_retry_after_ms, None);

        // Second connect attempt is refused without opening another transport.
        let err2 = cp
            .connect_or_get_with_transport(
                "r-mismatch",
                Arc::clone(&transport) as Arc<dyn TunnelTransport>,
                Duration::from_secs(2),
                ReconnectPolicy::default(),
                RemotePosture::Ungated,
            )
            .err()
            .expect("NeedsUpdate must not auto-retry");
        assert!(matches!(err2, TunnelError::Protocol(_)));
        assert_eq!(transport.opens.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn auth_and_hostkey_stderr_stop_fast_retries_immediately() {
        let cp = RemoteControlPlane::new();
        let hostkey_transport = Arc::new(InProcessDaemonTransport {
            opens: AtomicUsize::new(0),
            wrong_protocol: false,
            stderr_on_eof: Some("Host key verification failed.\n".to_string()),
        });

        let err = cp
            .connect_or_get_with_transport(
                "r-hostkey",
                Arc::clone(&hostkey_transport) as Arc<dyn TunnelTransport>,
                Duration::from_secs(2),
                ReconnectPolicy::default(),
                RemotePosture::Ungated,
            )
            .err()
            .expect("host key error must fail");
        assert!(matches!(
            err,
            TunnelError::Refused {
                code: Code::HostKeyUnknown,
                ..
            }
        ));
        let snap = cp.supervisor_snapshot("r-hostkey", now_unix_ms()).unwrap();
        assert_eq!(snap.state, MachineConnectionState::Unreachable);
        assert_eq!(
            snap.last_disconnect_cause,
            Some(DisconnectCause::HostKeyRejected)
        );
        assert_eq!(snap.next_retry_after_ms, None);

        let auth_transport = Arc::new(InProcessDaemonTransport {
            opens: AtomicUsize::new(0),
            wrong_protocol: false,
            stderr_on_eof: Some("user@box: Permission denied (publickey).\n".to_string()),
        });
        let err = cp
            .connect_or_get_with_transport(
                "r-auth",
                Arc::clone(&auth_transport) as Arc<dyn TunnelTransport>,
                Duration::from_secs(2),
                ReconnectPolicy::default(),
                RemotePosture::Ungated,
            )
            .err()
            .expect("auth error must fail");
        assert!(matches!(
            err,
            TunnelError::Refused {
                code: Code::SshAuthFailed,
                ..
            }
        ));
        let snap = cp.supervisor_snapshot("r-auth", now_unix_ms()).unwrap();
        assert_eq!(snap.state, MachineConnectionState::NeedsLogin);
        assert_eq!(
            snap.last_disconnect_cause,
            Some(DisconnectCause::AuthDenied)
        );
        // Anti-fail2ban backoff (>= 2m = 120_000ms), never fast-retried.
        assert!(snap.next_retry_after_ms.unwrap_or(0) >= 110_000);
    }

    #[cfg(unix)]
    #[test]
    fn auth_sock_broker_is_opt_in_and_refuses_untrusted_repos() {
        let cp = RemoteControlPlane::new();
        let dir = tempfile::Builder::new()
            .prefix("gp-cp-as")
            .tempdir_in("/tmp")
            .unwrap();
        let link_dir = dir.path().join("links");

        // Default disabled.
        assert_eq!(
            cp.select_auth_sock("r-1", AuthSockPolicy::default(), &[], None, &link_dir)
                .unwrap(),
            AuthSockOutcome::Disabled
        );

        // Opt-in on untrusted repo is refused fail-closed.
        let err = cp
            .select_auth_sock("r-1", AuthSockPolicy::opt_in(false), &[], None, &link_dir)
            .unwrap_err();
        assert_eq!(err.code, Code::InvalidConfig);
    }
}
