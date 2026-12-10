//! Remote control plane host modules for `wayloded --relay`.
//!
//! All Noise `IK` E2EE, 1024-bit sliding replay windows, Ed25519 WS signing,
//! `DeviceCertificate` v2, `SignedRevocationList`, hardware P-256 approval &
//! steering verification, and canonical JSON hashing delegate strictly to the
//! single audited `waylode-protocol` crate (Opus R1/M4/#31).

pub mod codex_app_server;
pub mod config;
pub mod manvi_tickets;
pub mod pty_gate;
pub mod ptyd_handoff;
pub mod revocations;
pub mod tunnel;

#[cfg(test)]
mod tests;

use config::{
    acquire_relay_lock, discover_trusted_repositories, evaluate_relay_gate, EffectiveRelayConfig,
    KeychainStatus, RemoteControlConfig, EXIT_CODE_FREE_OR_DISABLED,
};
use ptyd_handoff::PtydHandoffCoordinator;
use revocations::{
    PlatformTrustAnchor, RevocationCache, SignedRevocationList, TrustAnchorError,
    TrustAnchorProvider, DEFAULT_REVOCATION_STALE_TTL,
};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use tunnel::{
    now_unix_ms, now_unix_secs, run_host_tunnel_once, write_remote_approval_state,
    HostNoiseManager, HostTunnelParams, InboxSnapshotProvider, ReconnectBackoff,
    RemoteApprovalState, StaticInboxSnapshotProvider, TunnelSessionEnd,
};

/// Local Unix control socket filename under `<config_dir>/wayloded/` that
/// accepts `TakeoverPtydRequest` JSON lines from Waylode Desktop.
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

fn derive_host_device_id(identity_pub: &[u8; 32]) -> String {
    let mut suffix = String::with_capacity(16);
    for byte in &identity_pub[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut suffix, "{byte:02x}");
    }
    format!("host-{suffix}")
}

/// Spawns the local Unix control socket listener that coordinates
/// `TakeoverPtydRequest` -> `TakeoverAck` via [`PtydHandoffCoordinator`].
#[cfg(unix)]
fn spawn_ptyd_control_listener(
    socket_path: PathBuf,
    handoff: Arc<PtydHandoffCoordinator>,
    mut shutdown: watch::Receiver<bool>,
) -> Option<tokio::task::JoinHandle<()>> {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    if let Some(parent) = socket_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_file(&socket_path);
    let listener = match UnixListener::bind(&socket_path) {
        Ok(listener) => listener,
        Err(err) => {
            log::warn!(
                target: "wayloded",
                "failed to bind relay control socket {}: {err}",
                socket_path.display()
            );
            return None;
        }
    };
    let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));

    Some(tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else {
                        continue;
                    };
                    let handoff = Arc::clone(&handoff);
                    tokio::spawn(async move {
                        let (reader, mut writer) = stream.into_split();
                        let mut line = String::new();
                        let mut buf_reader = BufReader::new(reader);
                        if buf_reader.read_line(&mut line).await.is_ok() && !line.trim().is_empty() {
                            if let Ok(req) = serde_json::from_str::<ptyd_handoff::TakeoverPtydRequest>(line.trim()) {
                                let ack = handoff.handle_takeover(req);
                                if let Ok(mut payload) = serde_json::to_string(&ack) {
                                    payload.push('\n');
                                    let _ = writer.write_all(payload.as_bytes()).await;
                                    let _ = writer.flush().await;
                                }
                            }
                        }
                    });
                }
            }
        }
        let _ = std::fs::remove_file(&socket_path);
    }))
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
    mut shutdown_rx: watch::Receiver<bool>,
) -> i32 {
    let host_device_id = noise_mgr
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .host_device_id()
        .to_string();

    #[cfg(unix)]
    let control_socket = relay_control_socket_path(config_dir);
    #[cfg(unix)]
    let control_task =
        spawn_ptyd_control_listener(control_socket, Arc::clone(&handoff), shutdown_rx.clone());
    #[cfg(not(unix))]
    let _ = &handoff;

    let params = HostTunnelParams {
        relay_url: effective.relay_url.clone(),
        host_device_id,
        state_dir: config_dir.to_path_buf(),
        after_epoch: 0,
        after_seq: 0,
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

        let end = run_host_tunnel_once(
            &params,
            trust,
            &revocations,
            &noise_mgr,
            snapshot_provider,
            None,
            None,
            shutdown_rx.clone(),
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
                break EXIT_CODE_FREE_OR_DISABLED;
            }
            TunnelSessionEnd::KeychainLocked(reason) => {
                log::warn!(
                    target: "wayloded",
                    "trust anchor/keychain locked during relay session: {reason}; remote holds released"
                );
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
                let delay = backoff.next_delay();
                log::warn!(
                    target: "wayloded",
                    "revocation cache stale; remote holds released, retrying in {}ms",
                    delay.as_millis()
                );
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {
                        try_load_cached_revocations(config_dir, &revocations);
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

    #[cfg(unix)]
    if let Some(handle) = control_task {
        handle.abort();
        let _ = handle.await;
        let _ = std::fs::remove_file(relay_control_socket_path(config_dir));
    }

    exit_code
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

    let revocations = Arc::new(Mutex::new(RevocationCache::new(
        identity_pub,
        DEFAULT_REVOCATION_STALE_TTL,
    )));
    try_load_cached_revocations(config_dir, &revocations);

    let host_device_id = derive_host_device_id(&identity_pub);
    let noise_mgr = Arc::new(Mutex::new(HostNoiseManager::new(host_device_id, 1)));
    let snapshot_provider = StaticInboxSnapshotProvider::default();
    let handoff = Arc::new(PtydHandoffCoordinator::new());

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
            let _ = tokio::signal::ctrl_c().await;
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
