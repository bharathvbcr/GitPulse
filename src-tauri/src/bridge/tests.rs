//! Tests for the local `wayloded` control-plane bridge:
//! - Peer-UID socket isolation and `0700` / `0600` filesystem permissions
//! - Desktop restart preserving `MachineSupervisorRegistry` state & cached liveness
//! - Daemon restart recovery on the same socket path
//! - Version handshake mismatch detection
//! - `SshTunnelTransport` `stderr_tail` -> `classify_ssh_disconnect` -> `MachineSupervisor`
//! - Local-only `--bridge` mode strictly offline for relay traffic

use super::client::{BridgeClient, BridgeConnectStatus};
use super::protocol::{BridgeRequest, BridgeResponse};
use super::state::BridgeState;
use super::{bridge_socket_path, run_local_bridge_mode, BRIDGE_PROTOCOL_VERSION};
use crate::remote::ptyd_handoff::{PtydHandoffCoordinator, TakeoverPtydRequest};
use crate::runner::error::Code;
use crate::runner::service::{Deps, RunnerService};
use crate::runner::ssh::SshEnv;
use crate::runner::transport::supervisor::{DisconnectCause, MachineConnectionState};
use crate::runner::transport::RemotePosture;
use crate::runner::tunnel::{
    ReconnectPolicy, RemoteWorkspaceClient, StderrTail, TransportStream, TunnelError,
    TunnelTransport,
};
use std::io::{BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

fn stub_runner_service(dir: &std::path::Path) -> RunnerService {
    RunnerService::new(Deps {
        state_path: Some(dir.join("runners.json")),
        ssh: SshEnv {
            ssh: PathBuf::from("/usr/bin/false"),
            config_file: Some(dir.join("ssh_config")),
            known_hosts_file: None,
            control_dir: None,
        },
        multiplexing_note: None,
        confirm: Arc::new(|_, _| false),
        clock: Arc::new(|| 1_700_000_000_000),
        max_bundle_bytes: 1024 * 1024,
        provisioner: None,
        tokens: Arc::new(crate::runner::mac_signin::NoTokens),
    })
}

/// Pure pipe helper for simulating an SSH stream that immediately exits with
/// stderr output (e.g. `Permission denied (publickey)` or `Host key verification failed`).
struct FailingStderrTransport {
    stderr_text: String,
}

struct SinkWriter;
impl Write for SinkWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct EmptyReader;
impl Read for EmptyReader {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Ok(0)
    }
}

impl TunnelTransport for FailingStderrTransport {
    fn open(&self) -> Result<TransportStream, TunnelError> {
        Ok(TransportStream {
            writer: Box::new(SinkWriter),
            reader: Box::new(BufReader::new(EmptyReader)),
            close_hook: None,
            stderr_tail: Some(StderrTail::from_text(self.stderr_text.clone())),
        })
    }
}

#[test]
fn ssh_tunnel_stderr_classifies_auth_denied_and_feeds_machine_supervisor() {
    let dir = tempfile::tempdir().unwrap();
    let state = BridgeState::with_service(
        stub_runner_service(dir.path()),
        Arc::new(PtydHandoffCoordinator::new()),
        false,
    );
    let observer = state.disconnect_observer_for("runner-prod-1");
    let transport = Arc::new(FailingStderrTransport {
        stderr_text: "Permission denied (publickey).".to_string(),
    });

    let err = RemoteWorkspaceClient::connect_with_transport_and_observer(
        transport,
        Duration::from_secs(2),
        ReconnectPolicy {
            max_attempts: 2,
            initial_delay: Duration::ZERO,
            max_delay: Duration::ZERO,
            multiplier: 1,
        },
        Some(observer),
    )
    .err()
    .expect("auth-denied SSH stream must fail handshake");

    match err {
        TunnelError::Refused { code, .. } => {
            assert_eq!(code, Code::SshAuthFailed, "expected SshAuthFailed refusal");
        }
        other => panic!("expected TunnelError::Refused(SshAuthFailed), got {other:?}"),
    }

    let snapshots = state.machine_snapshots();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].machine_id, "runner-prod-1");
    assert_eq!(snapshots[0].state, MachineConnectionState::NeedsLogin);
    assert_eq!(
        snapshots[0].last_disconnect_cause,
        Some(DisconnectCause::AuthDenied)
    );
    assert_eq!(snapshots[0].consecutive_auth_failures, 1);
    assert!(
        snapshots[0].next_retry_after_ms.is_some(),
        "anti-fail2ban auth backoff should schedule next retry"
    );
}

#[test]
fn ssh_tunnel_stderr_classifies_host_key_mismatch_as_non_transient_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let state = BridgeState::with_service(
        stub_runner_service(dir.path()),
        Arc::new(PtydHandoffCoordinator::new()),
        false,
    );
    let observer = state.disconnect_observer_for("runner-hostkey");
    let transport = Arc::new(FailingStderrTransport {
        stderr_text: "REMOTE HOST IDENTIFICATION HAS CHANGED!\nHost key verification failed."
            .to_string(),
    });

    let err = RemoteWorkspaceClient::connect_with_transport_and_observer(
        transport,
        Duration::from_secs(2),
        ReconnectPolicy::default(),
        Some(observer),
    )
    .err()
    .expect("host key mismatch must fail");

    assert!(
        !err.is_transient(),
        "host key refusal must never be classified as transient"
    );
    let snap = state
        .machine_snapshots()
        .into_iter()
        .find(|s| s.machine_id == "runner-hostkey")
        .expect("supervisor entry recorded");
    assert_eq!(snap.state, MachineConnectionState::Unreachable);
    assert_eq!(
        snap.last_disconnect_cause,
        Some(DisconnectCause::HostKeyRejected)
    );
    assert_eq!(
        snap.next_retry_after_ms, None,
        "host key mismatch must require manual intervention, never auto-retry"
    );
}

#[cfg(unix)]
#[test]
fn peer_uid_verification_fails_closed_on_mismatch_or_missing_credentials() {
    use super::server::verify_peer_uid;
    assert!(verify_peer_uid(Some(1000), 1000).is_ok());
    let mismatch = verify_peer_uid(Some(1001), 1000).unwrap_err();
    assert!(mismatch.contains("1001"), "{mismatch}");
    let missing = verify_peer_uid(None, 1000).unwrap_err();
    assert!(missing.contains("could not be established"), "{missing}");
}

#[cfg(unix)]
#[test]
fn bridge_socket_enforces_0700_dir_0600_sock_preserves_state_across_client_reconnects_and_recovers_after_daemon_restart(
) {
    use std::os::unix::fs::PermissionsExt;

    // Use a short directory under /tmp so sun_path stays well under 104 bytes on macOS.
    let dir = tempfile::Builder::new()
        .prefix("wl-br-")
        .tempdir_in("/tmp")
        .unwrap();
    let sock_path = bridge_socket_path(dir.path());

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    // --- Generation 1: start bridge server, seed supervisor state, connect & disconnect ---
    let state1 = Arc::new(BridgeState::with_service(
        stub_runner_service(dir.path()),
        Arc::new(PtydHandoffCoordinator::new()),
        false,
    ));
    {
        let mut reg = state1.supervisors().lock().unwrap();
        let sup = reg.ensure_machine("host-alpha", RemotePosture::Gated, 1_000);
        sup.on_connected(1_000);
        sup.observe_rx_bytes(4096, 1_500);
    }

    let (tx1, rx1) = tokio::sync::watch::channel(false);
    let sock1 = sock_path.clone();
    let st1 = Arc::clone(&state1);
    let srv1 = rt.spawn(async move {
        super::server::serve_bridge_socket(&sock1, st1, tx1, rx1)
            .await
            .unwrap();
    });

    // Wait for socket to bind.
    for _ in 0..50 {
        if sock_path.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(sock_path.exists(), "bridge socket must be bound");

    // Verify 0700 directory and 0600 socket permissions.
    let dir_mode = std::fs::metadata(sock_path.parent().unwrap())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700, "bridge parent directory must be 0700");
    let sock_mode = std::fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(sock_mode, 0o600, "bridge socket must be 0600");

    // Desktop client #1 connects and verifies handshake + cached supervisor snapshot.
    let client = BridgeClient::new(sock_path.clone());
    match client.handshake() {
        BridgeConnectStatus::Connected {
            daemon_version,
            relay_active,
            ..
        } => {
            assert_eq!(daemon_version, env!("CARGO_PKG_VERSION"));
            assert!(!relay_active, "local bridge must be offline for relay");
        }
        other => panic!("expected Connected handshake, got {other:?}"),
    }

    // Version mismatch check: client sending a different version sees version_match == false.
    let mismatch_reply = client
        .call(&BridgeRequest::Handshake {
            client_version: "0.0.0-mismatch".into(),
            client_pid: 42,
        })
        .unwrap();
    match mismatch_reply {
        BridgeResponse::Handshake {
            protocol,
            version_match,
            ..
        } => {
            assert_eq!(protocol, BRIDGE_PROTOCOL_VERSION);
            assert!(!version_match);
        }
        other => panic!("expected Handshake reply, got {other:?}"),
    }

    // Desktop app "restarts" (fresh BridgeClient): cached supervisor state persists!
    let client_after_gui_restart = BridgeClient::new(sock_path.clone());
    let (status, machines) = client_after_gui_restart.runner_status().unwrap();
    assert_eq!(status.build, "present");
    assert_eq!(machines.len(), 1);
    assert_eq!(machines[0].machine_id, "host-alpha");
    assert_eq!(machines[0].state, MachineConnectionState::Connected);
    assert_eq!(machines[0].total_rx_bytes, 4096);

    // Trigger Shutdown on daemon generation 1 and wait for clean exit.
    client_after_gui_restart.shutdown().unwrap();
    rt.block_on(srv1).unwrap();

    // While daemon is stopped, client reports Unavailable cleanly.
    assert!(matches!(
        client_after_gui_restart.handshake(),
        BridgeConnectStatus::Unavailable(_)
    ));

    // --- Generation 2: daemon restarts on the same socket path and recovers ---
    let state2 = Arc::new(BridgeState::with_service(
        stub_runner_service(dir.path()),
        Arc::new(PtydHandoffCoordinator::new()),
        false,
    ));
    let (tx2, rx2) = tokio::sync::watch::channel(false);
    let sock2 = sock_path.clone();
    let srv2 = rt.spawn(async move {
        super::server::serve_bridge_socket(&sock2, state2, tx2, rx2)
            .await
            .unwrap();
    });

    for _ in 0..50 {
        if sock_path.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(matches!(
        client_after_gui_restart.handshake(),
        BridgeConnectStatus::Connected {
            relay_active: false,
            ..
        }
    ));

    // Verify TakeoverPtyd works over the bridge socket.
    let ack = client_after_gui_restart.takeover_ptyd(1234).unwrap();
    assert!(!ack.released_prior_link);

    client_after_gui_restart.shutdown().unwrap();
    rt.block_on(srv2).unwrap();
}

#[test]
fn local_bridge_once_mode_exits_zero_and_stays_strictly_offline_for_relay() {
    let dir = tempfile::tempdir().unwrap();
    let code = run_local_bridge_mode(dir.path(), true);
    assert_eq!(code, 0);
    assert!(
        !dir.path()
            .join(crate::remote::config::REMOTE_APPROVAL_STATE_FILE)
            .exists(),
        "local-only --bridge mode must never touch relay approval state"
    );
}

#[cfg(unix)]
#[test]
fn ptyd_handoff_coordinator_marks_desktop_active_on_bridge_takeover() {
    let dir = tempfile::tempdir().unwrap();
    let handoff = Arc::new(PtydHandoffCoordinator::new());
    let state =
        BridgeState::with_service(stub_runner_service(dir.path()), Arc::clone(&handoff), true);
    assert!(!handoff.is_desktop_active());

    let (resp, should_shutdown) =
        state.handle_request(BridgeRequest::TakeoverPtyd(TakeoverPtydRequest {
            desktop_pid: 9999,
        }));
    assert!(!should_shutdown);
    assert!(matches!(resp, BridgeResponse::TakeoverPtyd(_)));
    assert!(handoff.is_desktop_active());

    let (resp2, _) = state.handle_request(BridgeRequest::DesktopDisconnected);
    assert!(matches!(resp2, BridgeResponse::Ack));
    assert!(!handoff.is_desktop_active());
}
