//! Remote control plane host modules for `wayloded --relay`.
//!
//! All Noise `IK` E2EE, 1024-bit sliding replay windows, Ed25519 WS signing,
//! `DeviceCertificate` v2, `SignedRevocationList`, hardware P-256 approval &
//! steering verification, and canonical JSON hashing delegate strictly to the
//! single audited `waylode-protocol` crate (Opus R1/M4/#31).

pub mod codex_app_server;
pub mod commands;
pub mod config;
pub mod control_socket;
pub mod manvi_tickets;
pub mod pty_gate;
pub mod pty_stream;
pub mod ptyd_handoff;
pub mod revocations;
pub mod session_ops;
pub mod tunnel;
pub mod workspace_broker;

#[cfg(test)]
mod tests;

#[cfg(unix)]
use crate::alerts::approval_broker::ApprovalBrokerServer;
use crate::alerts::approval_broker::{
    default_presence_provider, ApprovalBroker, TrustedApprovalKeyStore,
    SOCKET_NAME as APPROVAL_BROKER_SOCKET,
};
use crate::alerts::control_plane::{ControlPlaneLock, ControlPlaneOwnerMode};
use crate::runner::transport::supervisor::{DisconnectCause, MachineSupervisor};
use config::{
    acquire_relay_lock, discover_trusted_repositories, evaluate_relay_gate, EffectiveRelayConfig,
    KeychainStatus, RemoteControlConfig, EXIT_CODE_FREE_OR_DISABLED,
};
use ptyd_handoff::PtydHandoffCoordinator;
#[cfg(unix)]
use ptyd_handoff::{TakeoverAck, TakeoverPtydRequest};
use revocations::{
    PlatformTrustAnchor, RevocationCache, SignedRevocationList, TrustAnchorError,
    TrustAnchorProvider, DEFAULT_REVOCATION_STALE_TTL,
};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tunnel::{
    approve_relay_enrollment, build_relay_http_client, fetch_pending_enrollments,
    fetch_signed_revocation_list, now_unix_ms, now_unix_secs, relay_ws_to_http_base,
    run_host_tunnel_once, run_host_tunnel_once_with_refresh_interval, write_remote_approval_state,
    ControlPlaneEvent, EnrollmentApprover, HostNoiseManager, HostTunnelParams,
    InboxSnapshotProvider, ReconnectBackoff, RelayWireMessage, RemoteApprovalState,
    StaticInboxSnapshotProvider, TunnelSessionEnd, DEFAULT_REVOCATION_REFRESH_INTERVAL,
};

/// Local Unix control socket filename under `<config_dir>/wayloded/` that
/// accepts [`control_socket::RelayControlRequest`] (and bare
/// `TakeoverPtydRequest`) JSON lines from Waylode Desktop.
pub const RELAY_CONTROL_SOCKET_FILE: &str = "relay-control.sock";

/// Cached signed revocation list filename under `<config_dir>/wayloded/`.
pub const RELAY_REVOCATIONS_FILE: &str = "revocations.json";

/// Returns the local control socket path for `wayloded --relay`.
pub fn relay_control_socket_path(config_dir: &Path) -> PathBuf {
    config_dir.join("wayloded").join(RELAY_CONTROL_SOCKET_FILE)
}

/// Attempts to load and verify a cached `SignedRevocationList` from disk into
/// `cache`. Invalid or missing files are ignored so the cache fails closed.
fn try_load_cached_revocations(config_dir: &Path, cache: &Arc<Mutex<RevocationCache>>) {
    let path = config_dir.join("wayloded").join(RELAY_REVOCATIONS_FILE);
    let Ok(bytes) = std::fs::read(&path) else {
        return;
    };
    let Ok(list) = serde_json::from_slice::<SignedRevocationList>(&bytes) else {
        return;
    };
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = guard.update(list, now_unix_secs());
}

/// Starts the private local control socket (`0600` in a `0700` directory,
/// peer-UID checked) that Waylode Desktop uses to reach `wayloded --relay`:
/// status, in-memory PTY consent leases, revocation propagation, paired
/// certificate registration, `TakeoverPtyd` handoff, and clean shutdown.
/// A bare `TakeoverPtydRequest` line is still answered with a bare
/// `TakeoverAck` (see [`control_socket::RelayControlServer`]).
#[cfg(unix)]
fn start_relay_control_server(
    config_dir: &Path,
    handoff: Arc<PtydHandoffCoordinator>,
    revocations: Arc<Mutex<RevocationCache>>,
    noise_mgr: Arc<Mutex<HostNoiseManager>>,
    pty_gate: Arc<pty_gate::PtyInputGate>,
    shutdown_tx: Arc<watch::Sender<bool>>,
) -> Option<control_socket::RelayControlServer> {
    use control_socket::{RelayControlRequest, RelayControlResponse};

    let result = control_socket::RelayControlServer::bind_and_start(config_dir, move |req| {
        match req {
            RelayControlRequest::Status => {
                let (host_device_id, host_epoch) = {
                    let mgr = noise_mgr
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    (mgr.host_device_id().to_string(), mgr.host_epoch())
                };
                let revocation_version = revocations
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .current_version();
                RelayControlResponse::Status {
                    host_device_id,
                    host_epoch,
                    revocation_version,
                    connected_devices: Vec::new(),
                    active_consents: pty_gate.list_active_consents(now_unix_secs()),
                    owns_control_plane: false,
                }
            }
            RelayControlRequest::GrantPtyConsent {
                session_id,
                mobile_device_id,
                ttl_secs,
            } => match pty_gate.grant_desktop_consent(
                session_id,
                mobile_device_id,
                ttl_secs,
                now_unix_secs(),
            ) {
                Ok(token) => RelayControlResponse::PtyConsentGranted { token },
                Err(e) => RelayControlResponse::Error {
                    message: e.to_string(),
                },
            },
            RelayControlRequest::RevokePtyConsent { token_id } => {
                RelayControlResponse::PtyConsentRevoked {
                    revoked: pty_gate.revoke_consent(&token_id),
                }
            }
            RelayControlRequest::ListPtyConsents => RelayControlResponse::PtyConsents {
                consents: pty_gate.list_active_consents(now_unix_secs()),
            },
            RelayControlRequest::ApplyRevocationList { list } => {
                let version = list.version;
                let revoked_ids = list.revoked_device_ids.clone();
                let mut rev = revocations
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match rev.update(list, now_unix_secs()) {
                    Ok(()) => {
                        let evicted_sessions = noise_mgr
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .evict_revoked(&rev);
                        let revoked_consents = revoked_ids
                            .iter()
                            .map(|id| pty_gate.revoke_consents_for_device(id))
                            .sum();
                        RelayControlResponse::RevocationApplied {
                            version,
                            evicted_sessions,
                            revoked_consents,
                        }
                    }
                    Err(e) => RelayControlResponse::Error {
                        message: format!("revocation update rejected: {e}"),
                    },
                }
            }
            RelayControlRequest::RegisterPairedCert { cert } => {
                // Certificates arrive with the mobile `noise_ik_init` frame and
                // are verified there; the daemon only acknowledges the pairing.
                RelayControlResponse::PairedCertRegistered {
                    device_id: cert.device_id,
                }
            }
            RelayControlRequest::TakeoverPtyd { req } => RelayControlResponse::TakeoverAck {
                ack: handoff.handle_takeover(req),
            },
            RelayControlRequest::Shutdown => {
                let _ = shutdown_tx.send(true);
                RelayControlResponse::ShuttingDown
            }
        }
    });
    match result {
        Ok(server) => Some(server),
        Err(err) => {
            log::warn!(target: "wayloded", "relay control socket unavailable: {err}");
            None
        }
    }
}

/// Supervised relay runtime: runs the local `PtydHandoffCoordinator` control
/// listener alongside a jittered-backoff reconnect loop calling
/// [`run_host_tunnel_once`].
///
/// Returns exit code `0` on graceful shutdown, or [`EXIT_CODE_FREE_OR_DISABLED`]
/// (`4`) when the relay closes with `4003` (revoked/downgraded) or the platform
/// Keychain locks.
#[allow(clippy::too_many_arguments)]
pub async fn run_relay_runtime_with_components(
    config_dir: &Path,
    effective: &EffectiveRelayConfig,
    trust: &dyn TrustAnchorProvider,
    revocations: Arc<Mutex<RevocationCache>>,
    noise_mgr: Arc<Mutex<HostNoiseManager>>,
    snapshot_provider: &dyn InboxSnapshotProvider,
    handoff: Arc<PtydHandoffCoordinator>,
    shutdown_rx: watch::Receiver<bool>,
) -> i32 {
    run_relay_runtime_with_broker_keys(
        config_dir,
        effective,
        trust,
        revocations,
        noise_mgr,
        snapshot_provider,
        handoff,
        shutdown_rx,
        Arc::new(TrustedApprovalKeyStore::new()),
        DEFAULT_REVOCATION_REFRESH_INTERVAL,
    )
    .await
}

/// Synchronizes [`TrustedApprovalKeyStore`] with the pinned Account `IdentityKey`
/// and the latest verified [`SignedRevocationList`] from [`RevocationCache`].
pub fn sync_broker_trusted_keys(
    broker_keys: &TrustedApprovalKeyStore,
    rev_cache: &RevocationCache,
    now_secs: i64,
) {
    broker_keys.set_identity_pub_ed25519(*rev_cache.identity_pub_ed25519());
    if let Some(list) = rev_cache.current_list() {
        if let Err(err) = broker_keys.install_revocation_list(list.clone(), now_secs) {
            log::warn!(target: "wayloded", "broker revocation sync rejected: {err}");
        }
    }
}

/// Fetches the relay `SignedRevocationList` once with the shared relay HTTP
/// client, ingests it into `revocations`, evicts revoked Noise sessions and
/// re-synchronizes `broker_keys`. Returns `true` when a new list was accepted.
async fn refresh_revocations_from_relay(
    rev_http: &Result<(String, reqwest::Client), String>,
    host_device_id: &str,
    host_seed: &[u8; 32],
    revocations: &Arc<Mutex<RevocationCache>>,
    noise_mgr: &Arc<Mutex<HostNoiseManager>>,
    broker_keys: &TrustedApprovalKeyStore,
) -> bool {
    let (http_base, http) = match rev_http {
        Ok(pair) => pair,
        Err(err) => {
            log::warn!(target: "wayloded", "revocation refresh unavailable: {err}");
            return false;
        }
    };
    let list = match fetch_signed_revocation_list(http, http_base, host_device_id, host_seed).await
    {
        Ok(list) => list,
        Err(err) => {
            log::warn!(target: "wayloded", "revocation refresh failed: {err}");
            return false;
        }
    };
    let now_s = now_unix_secs();
    let mut rev = revocations
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Err(err) = rev.update(list, now_s) {
        log::warn!(target: "wayloded", "revocation refresh rejected: {err}");
        return false;
    }
    sync_broker_trusted_keys(broker_keys, &rev, now_s);
    let evicted = noise_mgr
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .evict_revoked(&rev);
    if !evicted.is_empty() {
        log::info!(target: "wayloded", "evicted revoked Noise sessions: {evicted:?}");
    }
    true
}

/// [`run_relay_runtime_with_components`] with an explicit
/// [`TrustedApprovalKeyStore`] and SRL refresh interval (tests pass short
/// intervals and inspect the key store).
///
/// On top of the tunnel loop this:
/// - synchronizes `broker_keys` with the pinned `IdentityKey` and the verified SRL;
/// - runs the local [`ApprovalBroker`] / `ApprovalBrokerServer` when it acquires
///   `control-plane.lock`;
/// - fetches the SRL from the relay when the cache is missing or stale, then
///   polls it every `revocation_refresh_interval`, evicting revoked sessions and,
///   once stale past TTL, dropping every Noise session and releasing remote
///   approval holds to `ReleasedToNative { reason: "revocation_list_stale" }`.
#[allow(clippy::too_many_arguments)]
pub async fn run_relay_runtime_with_broker_keys(
    config_dir: &Path,
    effective: &EffectiveRelayConfig,
    trust: &dyn TrustAnchorProvider,
    revocations: Arc<Mutex<RevocationCache>>,
    noise_mgr: Arc<Mutex<HostNoiseManager>>,
    snapshot_provider: &dyn InboxSnapshotProvider,
    handoff: Arc<PtydHandoffCoordinator>,
    shutdown_rx: watch::Receiver<bool>,
    broker_keys: Arc<TrustedApprovalKeyStore>,
    revocation_refresh_interval: Duration,
) -> i32 {
    let host_device_id = noise_mgr
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .host_device_id()
        .to_string();

    // Merge the caller's shutdown signal with a local one the control socket's
    // `Shutdown` request can raise.
    let (merged_shutdown_tx, merged_shutdown_rx) = watch::channel(*shutdown_rx.borrow());
    let merged_shutdown_tx = Arc::new(merged_shutdown_tx);
    let shutdown_forwarder = {
        let tx = Arc::clone(&merged_shutdown_tx);
        let mut external = shutdown_rx.clone();
        tokio::spawn(async move {
            loop {
                if *external.borrow() {
                    let _ = tx.send(true);
                    break;
                }
                if external.changed().await.is_err() {
                    break;
                }
            }
        })
    };
    let mut shutdown_rx = merged_shutdown_rx;

    #[cfg(unix)]
    let control_server = start_relay_control_server(
        config_dir,
        Arc::clone(&handoff),
        Arc::clone(&revocations),
        Arc::clone(&noise_mgr),
        Arc::new(pty_gate::PtyInputGate::new(
            host_device_id.clone(),
            effective.pty_input_entitled,
            effective.remote_approval_policy,
        )),
        Arc::clone(&merged_shutdown_tx),
    );
    #[cfg(not(unix))]
    let _ = (&handoff, &merged_shutdown_tx);

    {
        let rev = revocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sync_broker_trusted_keys(&broker_keys, &rev, now_unix_secs());
    }

    // Run the local ApprovalBroker only when this daemon owns control-plane.lock.
    let broker_sock = config_dir.join(APPROVAL_BROKER_SOCKET);
    let cp_lock =
        ControlPlaneLock::try_acquire(config_dir, ControlPlaneOwnerMode::Daemon, &broker_sock)
            .ok()
            .flatten();
    let approval_broker = cp_lock.as_ref().map(|_| {
        let broker = Arc::new(ApprovalBroker::new(
            host_device_id.clone(),
            config_dir.join("agent-mailbox"),
            default_presence_provider(),
            Arc::clone(&broker_keys),
        ));
        broker.set_remote_approval_active(true);
        broker
    });
    #[cfg(unix)]
    let broker_server = approval_broker.as_ref().and_then(|broker| {
        ApprovalBrokerServer::bind_and_start(broker_sock.clone(), Arc::clone(broker)).ok()
    });

    // One relay HTTP client (`build_relay_http_client`) for SRL refreshes.
    let rev_http = relay_ws_to_http_base(&effective.relay_url)
        .and_then(|base| build_relay_http_client(&base).map(|client| (base, client)));
    let host_seed = trust.host_device_ed25519_seed().ok();

    // Fetch the SRL before the first tunnel when the cache is missing or stale.
    if let Some(seed) = host_seed.as_ref() {
        let stale = revocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .should_bypass_remote_holds(now_unix_secs());
        if stale {
            refresh_revocations_from_relay(
                &rev_http,
                &host_device_id,
                seed,
                &revocations,
                &noise_mgr,
                &broker_keys,
            )
            .await;
        }
    }

    // Background periodic SRL refresh + broker sync + fail-closed staleness guard.
    let rev_task = host_seed.map(|seed| {
        let rev_http = relay_ws_to_http_base(&effective.relay_url)
            .and_then(|base| build_relay_http_client(&base).map(|client| (base, client)));
        let dev_id = host_device_id.clone();
        let rev_arc = Arc::clone(&revocations);
        let mgr_arc = Arc::clone(&noise_mgr);
        let keys_arc = Arc::clone(&broker_keys);
        let broker_opt = approval_broker.clone();
        let state_dir = config_dir.to_path_buf();
        let mut rev_shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval_at(
                tokio::time::Instant::now() + revocation_refresh_interval,
                revocation_refresh_interval,
            );
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = rev_shutdown.changed() => {
                        if *rev_shutdown.borrow() {
                            break;
                        }
                    }
                    _ = interval.tick() => {
                        let updated = refresh_revocations_from_relay(
                            &rev_http,
                            &dev_id,
                            &seed,
                            &rev_arc,
                            &mgr_arc,
                            &keys_arc,
                        )
                        .await;
                        let is_stale = rev_arc
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .should_bypass_remote_holds(now_unix_secs());
                        if is_stale {
                            mgr_arc
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .clear_sessions();
                            if let Some(b) = &broker_opt {
                                b.release_all_holds("revocation_list_stale");
                                b.set_remote_approval_active(false);
                            }
                            let _ = write_remote_approval_state(
                                &state_dir,
                                &RemoteApprovalState::ReleasedToNative {
                                    reason: "revocation_list_stale".into(),
                                    updated_at_ms: now_unix_ms(),
                                },
                            );
                        } else if updated {
                            if let Some(b) = &broker_opt {
                                b.set_remote_approval_active(true);
                            }
                        }
                    }
                }
            }
        })
    });

    let params = HostTunnelParams {
        relay_url: effective.relay_url.clone(),
        host_device_id: host_device_id.clone(),
        state_dir: config_dir.to_path_buf(),
        after_epoch: 0,
        after_seq: 0,
        heartbeat_interval: None,
        read_timeout: None,
    };
    let mut backoff = ReconnectBackoff::default();

    let exit_code = loop {
        if *shutdown_rx.borrow() {
            let _ = write_remote_approval_state(
                config_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason: "daemon_stopped".into(),
                    updated_at_ms: now_unix_ms(),
                },
            );
            break 0;
        }

        let end = run_host_tunnel_once_with_refresh_interval(
            &params,
            trust,
            &revocations,
            &noise_mgr,
            snapshot_provider,
            None,
            None,
            None,
            shutdown_rx.clone(),
            revocation_refresh_interval,
        )
        .await;

        match end {
            TunnelSessionEnd::Shutdown => {
                let _ = write_remote_approval_state(
                    config_dir,
                    &RemoteApprovalState::ReleasedToNative {
                        reason: "daemon_stopped".into(),
                        updated_at_ms: now_unix_ms(),
                    },
                );
                break 0;
            }
            TunnelSessionEnd::RevokedOrDowngraded(reason) => {
                log::warn!(
                    target: "wayloded",
                    "relay closed with 4003 (revoked/downgraded): {reason}; remote holds released"
                );
                if let Some(b) = &approval_broker {
                    b.release_all_holds("relay_close_4003");
                    b.set_remote_approval_active(false);
                }
                break EXIT_CODE_FREE_OR_DISABLED;
            }
            TunnelSessionEnd::KeychainLocked(reason) => {
                log::warn!(
                    target: "wayloded",
                    "trust anchor/keychain locked during relay session: {reason}; remote holds released"
                );
                if let Some(b) = &approval_broker {
                    b.release_all_holds("keychain_locked");
                    b.set_remote_approval_active(false);
                }
                break EXIT_CODE_FREE_OR_DISABLED;
            }
            TunnelSessionEnd::GoingAway(reason) => {
                let delay = backoff.next_delay();
                log::info!(
                    target: "wayloded",
                    "relay going away ({reason}); reconnecting in {}ms",
                    delay.as_millis()
                );
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            let _ = write_remote_approval_state(
                                config_dir,
                                &RemoteApprovalState::ReleasedToNative {
                                    reason: "daemon_stopped".into(),
                                    updated_at_ms: now_unix_ms(),
                                },
                            );
                            break 0;
                        }
                    }
                }
            }
            TunnelSessionEnd::TransportError(reason) => {
                let delay = backoff.next_delay();
                log::warn!(
                    target: "wayloded",
                    "relay transport error ({reason}); reconnecting in {}ms",
                    delay.as_millis()
                );
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            let _ = write_remote_approval_state(
                                config_dir,
                                &RemoteApprovalState::ReleasedToNative {
                                    reason: "daemon_stopped".into(),
                                    updated_at_ms: now_unix_ms(),
                                },
                            );
                            break 0;
                        }
                    }
                }
            }
            TunnelSessionEnd::RevocationStale => {
                if let Some(b) = &approval_broker {
                    b.release_all_holds("revocation_list_stale");
                    b.set_remote_approval_active(false);
                }
                let delay = backoff.next_delay();
                log::warn!(
                    target: "wayloded",
                    "revocation cache stale; remote holds released, retrying in {}ms",
                    delay.as_millis()
                );
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {
                        try_load_cached_revocations(config_dir, &revocations);
                        let refreshed = match host_seed.as_ref() {
                            Some(seed) => {
                                refresh_revocations_from_relay(
                                    &rev_http,
                                    &params.host_device_id,
                                    seed,
                                    &revocations,
                                    &noise_mgr,
                                    &broker_keys,
                                )
                                .await
                            }
                            None => false,
                        };
                        if refreshed {
                            if let Some(b) = &approval_broker {
                                b.set_remote_approval_active(true);
                            }
                            backoff.reset();
                        }
                    }
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            let _ = write_remote_approval_state(
                                config_dir,
                                &RemoteApprovalState::ReleasedToNative {
                                    reason: "daemon_stopped".into(),
                                    updated_at_ms: now_unix_ms(),
                                },
                            );
                            break 0;
                        }
                    }
                }
            }
        }
    };

    shutdown_forwarder.abort();
    if let Some(task) = rev_task {
        task.abort();
    }
    #[cfg(unix)]
    drop(control_server);
    #[cfg(unix)]
    if let Some(mut srv) = broker_server {
        srv.shutdown();
    }
    drop(cp_lock);

    exit_code
}

/// Control-plane commands handled concurrently with the outbound relay tunnel.
#[derive(Debug)]
pub enum RelayControlCommand {
    /// Desktop asks `wayloded --relay` to detach and close its `waylode-ptyd`
    /// link so Desktop can take over within [`ptyd_handoff::HandoffRetryPolicy`].
    #[cfg(unix)]
    TakeoverPtyd {
        request: TakeoverPtydRequest,
        reply: tokio::sync::oneshot::Sender<TakeoverAck>,
    },
    /// Desktop disconnected cleanly; daemon may re-attach to `waylode-ptyd`.
    DesktopDisconnected,
}

/// Summary returned when [`run_supervised_relay_loop`] exits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisedRelayOutcome {
    pub exit_code: i32,
    pub last_end: TunnelSessionEnd,
    pub attempts: u32,
    pub reconnects: u32,
    pub takeovers_handled: u32,
}

/// Runs the supervised `wayloded --relay` outbound tunnel loop alongside a
/// concurrent [`PtydHandoffCoordinator`] control-plane handler.
///
/// - Reconnects on [`TunnelSessionEnd::GoingAway`] and
///   [`TunnelSessionEnd::TransportError`] using jittered [`ReconnectBackoff`]
///   while updating [`crate::runner::transport::MachineSupervisor`].
/// - Stops immediately (fail-closed, exit code `4`) on
///   [`TunnelSessionEnd::RevokedOrDowngraded`],
///   [`TunnelSessionEnd::KeychainLocked`], or
///   [`TunnelSessionEnd::RevocationStale`].
/// - Processes [`RelayControlCommand::TakeoverPtyd`] concurrently so Desktop
///   always receives [`TakeoverAck`] without waiting for tunnel reconnects.
#[allow(clippy::too_many_arguments)]
pub async fn run_supervised_relay_loop(
    params: HostTunnelParams,
    trust: &dyn TrustAnchorProvider,
    revocations: Arc<Mutex<RevocationCache>>,
    noise_mgr: Arc<Mutex<HostNoiseManager>>,
    snapshot_provider: Arc<dyn InboxSnapshotProvider>,
    handoff: Arc<PtydHandoffCoordinator>,
    control_rx: Option<mpsc::Receiver<RelayControlCommand>>,
    mut shutdown: watch::Receiver<bool>,
    inbound_tx: Option<mpsc::Sender<(String, ControlPlaneEvent)>>,
    mut outbound_rx: Option<mpsc::Receiver<RelayWireMessage>>,
) -> SupervisedRelayOutcome {
    let takeovers_handled = Arc::new(AtomicU32::new(0));

    // Spawn the ptyd handoff control handler so Desktop takeover requests are
    // serviced immediately even while the tunnel is in reconnect backoff.
    let control_task = control_rx.map(|mut rx| {
        let handoff = Arc::clone(&handoff);
        let takeovers = Arc::clone(&takeovers_handled);
        let mut ctrl_shutdown = shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = ctrl_shutdown.changed() => {
                        if *ctrl_shutdown.borrow() {
                            break;
                        }
                    }
                    maybe_cmd = rx.recv() => {
                        let Some(cmd) = maybe_cmd else {
                            break;
                        };
                        match cmd {
                            #[cfg(unix)]
                            RelayControlCommand::TakeoverPtyd { request, reply } => {
                                let ack = handoff.handle_takeover(request);
                                takeovers.fetch_add(1, Ordering::Relaxed);
                                let _ = reply.send(ack);
                            }
                            RelayControlCommand::DesktopDisconnected => {
                                handoff.on_desktop_disconnected();
                            }
                        }
                    }
                }
            }
        })
    });

    let mut supervisor = MachineSupervisor::new(
        format!("relay:{}", params.host_device_id),
        crate::runner::transport::RemotePosture::default(),
        now_unix_ms() as u64,
    );
    let mut backoff = ReconnectBackoff::default();
    let mut attempts: u32 = 0;
    let mut reconnects: u32 = 0;

    let (exit_code, last_end) = loop {
        if *shutdown.borrow() {
            break (0, TunnelSessionEnd::Shutdown);
        }

        attempts = attempts.saturating_add(1);
        let end = run_host_tunnel_once(
            &params,
            trust,
            &revocations,
            &noise_mgr,
            snapshot_provider.as_ref(),
            inbound_tx.as_ref(),
            outbound_rx.as_mut(),
            shutdown.clone(),
        )
        .await;

        match end {
            TunnelSessionEnd::Shutdown => {
                break (0, TunnelSessionEnd::Shutdown);
            }
            TunnelSessionEnd::RevokedOrDowngraded(reason) => {
                log::error!(
                    target: "wayloded",
                    "relay closed with 4003 (revoked/downgraded): {reason}"
                );
                let _ = supervisor.on_disconnect(DisconnectCause::AuthDenied, now_unix_ms() as u64);
                break (
                    EXIT_CODE_FREE_OR_DISABLED,
                    TunnelSessionEnd::RevokedOrDowngraded(reason),
                );
            }
            TunnelSessionEnd::KeychainLocked(reason) => {
                log::error!(
                    target: "wayloded",
                    "relay stopping because platform trust anchor is locked/unavailable: {reason}"
                );
                let _ = supervisor.on_disconnect(DisconnectCause::AuthDenied, now_unix_ms() as u64);
                break (
                    EXIT_CODE_FREE_OR_DISABLED,
                    TunnelSessionEnd::KeychainLocked(reason),
                );
            }
            TunnelSessionEnd::RevocationStale => {
                log::warn!(
                    target: "wayloded",
                    "relay stopping because revocation cache is stale past TTL"
                );
                let _ = supervisor.on_disconnect(DisconnectCause::AuthDenied, now_unix_ms() as u64);
                break (
                    EXIT_CODE_FREE_OR_DISABLED,
                    TunnelSessionEnd::RevocationStale,
                );
            }
            TunnelSessionEnd::GoingAway(reason) => {
                reconnects = reconnects.saturating_add(1);
                let delay = backoff.next_delay();
                let _ =
                    supervisor.on_disconnect(DisconnectCause::NetworkDrop, now_unix_ms() as u64);
                log::info!(
                    target: "wayloded",
                    "relay sent 1001 GoingAway ({reason}); reconnecting in {}ms (attempt {attempts})",
                    delay.as_millis()
                );
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break (0, TunnelSessionEnd::Shutdown);
                        }
                    }
                }
            }
            TunnelSessionEnd::TransportError(reason) => {
                reconnects = reconnects.saturating_add(1);
                let delay = backoff.next_delay();
                let _ =
                    supervisor.on_disconnect(DisconnectCause::NetworkDrop, now_unix_ms() as u64);
                log::warn!(
                    target: "wayloded",
                    "relay transport error ({reason}); reconnecting in {}ms (attempt {attempts})",
                    delay.as_millis()
                );
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break (0, TunnelSessionEnd::Shutdown);
                        }
                    }
                }
            }
        }
    };

    // Release any held waylode-ptyd link on shutdown so Desktop never blocks.
    #[cfg(unix)]
    if handoff.holds_ptyd_link() {
        let _ = handoff.handle_takeover(TakeoverPtydRequest {
            desktop_pid: std::process::id(),
        });
    }

    if let Some(handle) = control_task {
        handle.abort();
    }

    if matches!(last_end, TunnelSessionEnd::Shutdown) {
        let _ = write_remote_approval_state(
            &params.state_dir,
            &RemoteApprovalState::ReleasedToNative {
                reason: "daemon_stopped".into(),
                updated_at_ms: now_unix_ms(),
            },
        );
    }

    SupervisedRelayOutcome {
        exit_code,
        last_end,
        attempts,
        reconnects,
        takeovers_handled: takeovers_handled.load(Ordering::Relaxed),
    }
}

/// Stable per-host device id derived from the host device Ed25519 public key
/// (from its seed), so distinct hosts sharing one pinned identity never collide.
pub(crate) fn derive_host_device_id(seed: &[u8; 32]) -> String {
    let pub_bytes = waylode_protocol::crypto::ed25519_public_from_secret(seed);
    let mut hex = String::with_capacity(16);
    for byte in &pub_bytes[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("host-{hex}")
}

/// Structured NDJSON status report emitted by `wayloded --relay` on startup
/// or `--once` health probe.
#[derive(Debug, Clone, Serialize)]
pub struct RelayStartupReport {
    pub mode: &'static str,
    pub tier: &'static str,
    pub relay_url: String,
    pub org_id: Option<String>,
    pub trusted_repos: usize,
    pub skipped_untrusted_repos: usize,
    pub keychain_status: KeychainStatus,
    pub pty_input_entitled: bool,
    pub status: String,
}

/// Production entrypoint for `wayloded --relay`.
///
/// Always enforces:
/// 1. **Hard Free/Local Invariant:** checks [`evaluate_relay_gate`] BEFORE
///    acquiring any lock or opening any Unix/network socket; exits **`4`** on
///    `free` tier or when `remote_control_enabled == false`.
/// 2. **Production Trust Anchor Invariant (Opus #15 & #31):** loads the
///    OS-backed [`PlatformTrustAnchor`] (macOS Data Protection Keychain Access
///    Group / Linux Secret Service) and NEVER falls back to an in-memory or
///    agent-writable file anchor. If no real platform trust anchor is
///    provisioned or the Keychain is locked, refuses with exit **`4`** and
///    emits `trust_anchor_unavailable` / `keychain_locked`.
pub fn run_relay_mode(
    config_dir: &Path,
    once: bool,
    pinned_org_key: Option<&ed25519_dalek::VerifyingKey>,
) -> i32 {
    let cfg = match RemoteControlConfig::load_from_dir(config_dir) {
        Ok(cfg) => cfg,
        Err(err) => {
            log::error!(target: "wayloded", "failed to load remote-control config: {err}");
            return 1;
        }
    };

    let effective: EffectiveRelayConfig =
        match evaluate_relay_gate(&cfg, pinned_org_key, now_unix_secs()) {
            Ok(effective) => effective,
            Err(refusal) => {
                log::error!(target: "wayloded", "{refusal}");
                return refusal.exit_code();
            }
        };

    // Production trust anchor ONLY — never falls back to an in-memory anchor!
    let platform_trust = PlatformTrustAnchor::new(&effective.keychain_access_group);
    run_relay_with_trust_anchor(config_dir, once, &effective, &platform_trust)
}

/// Loads the pinned Enterprise org Ed25519 verifying key from `trust` when
/// `cfg` is Enterprise tier with an `org_policy_bundle`. Returns `None` for
/// non-Enterprise configs or when the Keychain item is absent/locked (causing
/// `evaluate_relay_gate` to fail closed on Enterprise bundles).
pub fn load_pinned_org_key_for_config(
    cfg: &RemoteControlConfig,
    trust: &dyn TrustAnchorProvider,
) -> Option<ed25519_dalek::VerifyingKey> {
    if cfg.tier != config::Tier::Enterprise || cfg.org_policy_bundle.is_none() {
        return None;
    }
    match trust.pinned_org_verifying_key() {
        Ok(key) => Some(key),
        Err(err) => {
            log::warn!(
                target: "wayloded",
                "enterprise org verifying key unavailable from trust anchor: {err}"
            );
            None
        }
    }
}

/// Evaluates the relay gate using the pinned org key loaded from `trust` and
/// executes [`run_relay_with_trust_anchor`].
pub fn run_relay_mode_with_anchor(
    config_dir: &Path,
    once: bool,
    trust: &dyn TrustAnchorProvider,
) -> i32 {
    let cfg = match RemoteControlConfig::load_from_dir(config_dir) {
        Ok(cfg) => cfg,
        Err(err) => {
            log::error!(target: "wayloded", "failed to load remote-control config: {err}");
            return 1;
        }
    };

    let pinned_org_key = load_pinned_org_key_for_config(&cfg, trust);
    let effective: EffectiveRelayConfig =
        match evaluate_relay_gate(&cfg, pinned_org_key.as_ref(), now_unix_secs()) {
            Ok(effective) => effective,
            Err(refusal) => {
                log::error!(target: "wayloded", "{refusal}");
                return refusal.exit_code();
            }
        };

    run_relay_with_trust_anchor(config_dir, once, &effective, trust)
}

/// Core relay lifecycle parameterized over [`TrustAnchorProvider`].
///
/// Production [`run_relay_mode`] always supplies [`PlatformTrustAnchor`]; tests
/// may call this directly with a mock anchor to exercise the post-anchor path
/// without weakening production's fail-closed `PlatformTrustAnchor` requirement.
pub fn run_relay_with_trust_anchor(
    config_dir: &Path,
    once: bool,
    effective: &EffectiveRelayConfig,
    trust: &dyn TrustAnchorProvider,
) -> i32 {
    if let Err(err) = trust.verify_ready() {
        let code_reason = match &err {
            TrustAnchorError::KeychainLocked(reason) => format!("keychain_locked: {reason}"),
            TrustAnchorError::Unavailable(reason) => format!("trust_anchor_unavailable: {reason}"),
            TrustAnchorError::InvalidKeyMaterial(reason) => {
                format!("trust_anchor_unavailable: {reason}")
            }
        };
        log::error!(target: "wayloded", "refusing --relay startup: {code_reason}");
        let _ = write_remote_approval_state(
            config_dir,
            &RemoteApprovalState::ReleasedToNative {
                reason: code_reason,
                updated_at_ms: now_unix_ms(),
            },
        );
        return EXIT_CODE_FREE_OR_DISABLED;
    }

    let lock_dir = config_dir.join("wayloded");
    let _relay_lock = match acquire_relay_lock(&lock_dir, env!("CARGO_PKG_VERSION")) {
        crate::daemon_lock::Acquire::Held(lock) => lock,
        crate::daemon_lock::Acquire::Occupied(owner) => {
            log::error!(
                target: "wayloded",
                "another wayloded --relay already runs for this profile (pid {}, version {}); not starting a second",
                owner.pid.map_or("unknown".into(), |pid| pid.to_string()),
                owner.version.as_deref().unwrap_or("unknown"),
            );
            return 3;
        }
        crate::daemon_lock::Acquire::Unavailable(reason) => {
            log::error!(target: "wayloded", "the relay daemon lock could not be taken: {reason}");
            return 1;
        }
    };

    let keychain_status = trust.keychain_status();
    let discovery = discover_trusted_repositories(&effective.workspace_roots);
    let report = RelayStartupReport {
        mode: "relay",
        tier: effective.tier.as_str(),
        relay_url: effective.relay_url.clone(),
        org_id: effective.org_id.clone(),
        trusted_repos: discovery.trusted.len(),
        skipped_untrusted_repos: discovery.skipped_untrusted.len(),
        keychain_status,
        pty_input_entitled: effective.pty_input_entitled,
        status: "ready".into(),
    };

    if let Ok(line) = serde_json::to_string(&report) {
        println!("{line}");
    }

    if once {
        return 0;
    }

    let identity_pub = match trust.pinned_identity_key_ed25519() {
        Ok(pub_key) => pub_key,
        Err(err) => {
            log::error!(target: "wayloded", "refusing --relay runtime: {err}");
            let _ = write_remote_approval_state(
                config_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason: err.to_string(),
                    updated_at_ms: now_unix_ms(),
                },
            );
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };
    let host_seed = match trust.host_device_ed25519_seed() {
        Ok(seed) => seed,
        Err(err) => {
            log::error!(target: "wayloded", "failed to load host Ed25519 seed: {err}");
            let _ = write_remote_approval_state(
                config_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason: err.to_string(),
                    updated_at_ms: now_unix_ms(),
                },
            );
            return EXIT_CODE_FREE_OR_DISABLED;
        }
    };

    let revocations = Arc::new(Mutex::new(RevocationCache::new(
        identity_pub,
        DEFAULT_REVOCATION_STALE_TTL,
    )));
    try_load_cached_revocations(config_dir, &revocations);

    let host_device_id = derive_host_device_id(&host_seed);
    let noise_mgr = Arc::new(Mutex::new(HostNoiseManager::new(host_device_id, 1)));
    let snapshot_provider = StaticInboxSnapshotProvider::default();
    let handoff = Arc::new(PtydHandoffCoordinator::new());
    #[cfg(unix)]
    let _broker_guard = match crate::alerts::approval_broker::HostedApprovalBroker::try_start(
        config_dir,
        config_dir.join(crate::alerts::approval_broker::SOCKET_NAME),
        crate::alerts::control_plane::ControlPlaneOwnerMode::Daemon,
    ) {
        Ok(Some(hosted)) => Some(hosted),
        Ok(None) => {
            log::info!(
                target: "wayloded",
                "approval broker socket already owned by another control-plane host"
            );
            None
        }
        Err(err) => {
            log::warn!(
                target: "wayloded",
                "approval broker socket did not start: {err}"
            );
            None
        }
    };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            log::error!(target: "wayloded", "failed to start relay async runtime: {err}");
            return 1;
        }
    };

    rt.block_on(async move {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let signal_task = tokio::spawn(async move {
            #[cfg(unix)]
            {
                use tokio::signal::unix::{signal, SignalKind};
                let mut sigterm = signal(SignalKind::terminate()).ok();
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = async {
                        match sigterm.as_mut() {
                            Some(s) => {
                                let _ = s.recv().await;
                            }
                            None => std::future::pending::<()>().await,
                        }
                    } => {}
                }
            }
            #[cfg(not(unix))]
            {
                let _ = tokio::signal::ctrl_c().await;
            }
            let _ = shutdown_tx.send(true);
        });
        let exit_code = run_relay_runtime_with_components(
            config_dir,
            effective,
            trust,
            revocations,
            noise_mgr,
            &snapshot_provider,
            handoff,
            shutdown_rx,
        )
        .await;
        signal_task.abort();
        exit_code
    })
}

/// Terminal outcome of [`run_relay_supervisor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorExit {
    Shutdown,
    RevokedOrDowngraded(String),
    KeychainLocked(String),
    Fatal(String),
}

const REVOCATION_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);
const ENROLLMENT_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Refreshes `SignedRevocationList` from the relay, updates `RevocationCache`,
/// and evicts any newly revoked mobile sessions from `HostNoiseManager`.
pub async fn sync_revocations_once(
    http: &reqwest::Client,
    http_base: &str,
    host_device_id: &str,
    trust: &dyn TrustAnchorProvider,
    revocations: &Arc<Mutex<RevocationCache>>,
    noise_mgr: &Arc<Mutex<HostNoiseManager>>,
) -> Result<(), String> {
    let seed = trust
        .host_device_ed25519_seed()
        .map_err(|e| e.to_string())?;
    let list = fetch_signed_revocation_list(http, http_base, host_device_id, &seed).await?;
    let now = now_unix_secs();
    let evicted = {
        let mut rev = revocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rev.update(list, now).map_err(|e| e.to_string())?;
        let mut mgr = noise_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        mgr.evict_revoked(&rev)
    };
    if !evicted.is_empty() {
        log::info!(
            target: "wayloded",
            "evicted {} revoked mobile session(s) after SignedRevocationList refresh",
            evicted.len()
        );
    }
    Ok(())
}

/// Polls pending mobile enrollments (`GET /v1/enrolments`) and submits signed
/// `DeviceCertificate` v2 approvals (`POST /v1/enrolments/{id}/approve`) for
/// any enrollment authorized by `enrollment_approver`.
pub async fn process_pending_enrollments_once(
    http: &reqwest::Client,
    http_base: &str,
    host_device_id: &str,
    trust: &dyn TrustAnchorProvider,
    enrollment_approver: &dyn EnrollmentApprover,
) -> Result<usize, String> {
    let seed = trust
        .host_device_ed25519_seed()
        .map_err(|e| e.to_string())?;
    let pending = fetch_pending_enrollments(http, http_base, host_device_id, &seed).await?;
    let mut approved_count = 0usize;
    for entry in &pending {
        if let Some(approval) = enrollment_approver.approve_pending(entry) {
            approve_relay_enrollment(
                http,
                http_base,
                host_device_id,
                &seed,
                &entry.device_id,
                &approval,
            )
            .await?;
            approved_count += 1;
        }
    }
    Ok(approved_count)
}

/// Supervised async relay host loop:
/// 1. Refreshes `SignedRevocationList` and processes pending enrollments.
/// 2. Runs [`run_host_tunnel_once`] outbound to `/v1/tunnel/ws`.
/// 3. Stops immediately without reconnecting on WS close `4003` or locked Keychain.
/// 4. Reconnects with jittered [`ReconnectBackoff`] on `1001` GoingAway, transient
///    transport errors, or stale revocation list.
#[allow(clippy::too_many_arguments)]
pub async fn run_relay_supervisor(
    state_dir: &Path,
    relay_url: &str,
    host_device_id: &str,
    trust: &dyn TrustAnchorProvider,
    revocations: &Arc<Mutex<RevocationCache>>,
    noise_mgr: &Arc<Mutex<HostNoiseManager>>,
    snapshot_provider: &dyn InboxSnapshotProvider,
    enrollment_approver: &dyn EnrollmentApprover,
    mut shutdown: watch::Receiver<bool>,
) -> SupervisorExit {
    let http_base = match relay_ws_to_http_base(relay_url) {
        Ok(base) => base,
        Err(err) => return SupervisorExit::Fatal(err),
    };
    let http = match build_relay_http_client(&http_base) {
        Ok(client) => client,
        Err(err) => return SupervisorExit::Fatal(err),
    };

    let mut backoff = ReconnectBackoff::default();
    let mut last_rev_refresh: Option<tokio::time::Instant> = None;
    let mut last_enrol_poll: Option<tokio::time::Instant> = None;

    loop {
        if *shutdown.borrow() {
            return SupervisorExit::Shutdown;
        }

        // Refresh SignedRevocationList before connecting or when due.
        let rev_due = last_rev_refresh
            .map(|t| t.elapsed() >= REVOCATION_REFRESH_INTERVAL)
            .unwrap_or(true)
            || revocations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_stale(now_unix_secs());
        if rev_due {
            match sync_revocations_once(
                &http,
                &http_base,
                host_device_id,
                trust,
                revocations,
                noise_mgr,
            )
            .await
            {
                Ok(()) => last_rev_refresh = Some(tokio::time::Instant::now()),
                Err(err) => {
                    log::warn!(target: "wayloded", "revocation refresh failed: {err}");
                }
            }
        }

        // Poll and process any pending enrollments.
        let enrol_due = last_enrol_poll
            .map(|t| t.elapsed() >= ENROLLMENT_POLL_INTERVAL)
            .unwrap_or(true);
        if enrol_due {
            match process_pending_enrollments_once(
                &http,
                &http_base,
                host_device_id,
                trust,
                enrollment_approver,
            )
            .await
            {
                Ok(n) if n > 0 => {
                    log::info!(target: "wayloded", "approved {n} pending mobile enrollment(s)");
                }
                Ok(_) => {}
                Err(err) => {
                    log::debug!(target: "wayloded", "pending enrollment poll skipped/failed: {err}");
                }
            }
            last_enrol_poll = Some(tokio::time::Instant::now());
        }

        let host_epoch = noise_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .host_epoch();
        let params = HostTunnelParams {
            relay_url: relay_url.to_string(),
            host_device_id: host_device_id.to_string(),
            state_dir: state_dir.to_path_buf(),
            after_epoch: host_epoch,
            after_seq: 0,
            heartbeat_interval: None,
            read_timeout: None,
        };

        let end = run_host_tunnel_once(
            &params,
            trust,
            revocations,
            noise_mgr,
            snapshot_provider,
            None,
            None,
            shutdown.clone(),
        )
        .await;

        match end {
            TunnelSessionEnd::Shutdown => return SupervisorExit::Shutdown,
            TunnelSessionEnd::RevokedOrDowngraded(reason) => {
                log::error!(
                    target: "wayloded",
                    "relay closed tunnel with 4003 ({reason}); stopping without reconnect"
                );
                return SupervisorExit::RevokedOrDowngraded(reason);
            }
            TunnelSessionEnd::KeychainLocked(reason) => {
                log::error!(
                    target: "wayloded",
                    "keychain locked or trust anchor unavailable ({reason}); stopping without reconnect"
                );
                return SupervisorExit::KeychainLocked(reason);
            }
            TunnelSessionEnd::GoingAway(reason) => {
                log::info!(target: "wayloded", "relay going away ({reason}); reconnecting");
                backoff.reset();
            }
            TunnelSessionEnd::RevocationStale => {
                log::warn!(target: "wayloded", "revocation cache stale; retrying after backoff");
                last_rev_refresh = None;
            }
            TunnelSessionEnd::TransportError(reason) => {
                log::warn!(target: "wayloded", "relay tunnel disconnected ({reason}); retrying after backoff");
            }
        }

        let delay = backoff.next_delay();
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    return SupervisorExit::Shutdown;
                }
            }
            _ = tokio::time::sleep(delay) => {}
        }
    }
}
