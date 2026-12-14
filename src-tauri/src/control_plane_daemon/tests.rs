use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::agent_mailbox::{self, IssuanceAnswer, Mailbox};
use crate::alerts::approval_broker::{self, SOCKET_NAME as BROKER_SOCKET_NAME};
use crate::alerts::control_plane::ControlPlaneService;
use crate::local_ipc::{self, LocalStream};
use crate::terminal::orchestrate::OrchestrateCall;

use super::{
    client, ControlPlaneDaemon, ControlPlaneRequest, DaemonConfig, StartOutcome, UiEvent,
    CONTROL_PLANE_SOCKET_NAME, PROTOCOL_VERSION,
};

fn start_test_daemon(dir: &std::path::Path, idle_exit: Option<Duration>) -> ControlPlaneDaemon {
    match ControlPlaneDaemon::start(DaemonConfig {
        config_dir: dir.to_path_buf(),
        idle_exit,
        connect_ptyd: false,
    })
    .expect("start control-plane daemon")
    {
        StartOutcome::Started(daemon) => daemon,
        StartOutcome::AlreadyOwned => panic!("expected first daemon to own control-plane.lock"),
    }
}

#[test]
fn single_owner_lock_prevents_second_daemon_and_first_answers_ping() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = start_test_daemon(dir.path(), None);

    // A second daemon on the same config_dir must observe AlreadyOwned.
    let second = ControlPlaneDaemon::start(DaemonConfig {
        config_dir: dir.path().to_path_buf(),
        idle_exit: None,
        connect_ptyd: false,
    })
    .expect("second start call");
    assert!(
        matches!(second, StartOutcome::AlreadyOwned),
        "second daemon must not steal control-plane.lock"
    );

    // The first daemon answers Ping with its pid and protocol version.
    let pong = client::send_request_at(
        dir.path(),
        &ControlPlaneRequest::Ping,
        Duration::from_secs(2),
        false,
    )
    .expect("ping reply");
    assert_eq!(pong["ok"], true);
    assert_eq!(pong["protocol"], PROTOCOL_VERSION);
    assert_eq!(pong["pid"], std::process::id());
    assert_eq!(pong["ui_attached"], false);

    drop(daemon);
}

#[test]
fn headless_agent_deliver_and_terminal_orchestrate_work_without_desktop_ui() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = crate::codeintel::tests::repo_with_one_generation();
    let repo = std::fs::canonicalize(repo_dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    crate::test_support::trust_repo(std::path::Path::new(&repo));

    let daemon = start_test_daemon(dir.path(), None);
    assert!(!daemon.is_ui_attached());

    // 1. TerminalOrchestrate::List works headlessly without any Desktop UI attached.
    let list_reply = client::send_request_at(
        dir.path(),
        &ControlPlaneRequest::TerminalOrchestrate {
            id: "orch-1".into(),
            call: OrchestrateCall::List {
                repo_path: repo.clone(),
                caller_session_id: None,
                caller_token: None,
                external_caller_id: Some("test-caller".into()),
                include_repo_shells: Some(false),
                label: None,
            },
        },
        Duration::from_secs(5),
        false,
    )
    .expect("terminal orchestrate list");
    assert!(list_reply.is_object(), "{list_reply}");

    // 2. AgentDeliver for an unknown peer queues for hook boundary headlessly.
    let deliver_reply = client::send_request_at(
        dir.path(),
        &ControlPlaneRequest::AgentDeliver {
            id: "deliver-1".into(),
            repo: repo.clone(),
            peer_id: "claude:nonexistent".into(),
            msg_id: "msg-1".into(),
            spawn: None,
            provider: None,
            branch: None,
            prompt: None,
            task_id: None,
        },
        Duration::from_secs(5),
        false,
    )
    .expect("agent deliver");
    assert_eq!(deliver_reply["ok"], true);
    assert_eq!(
        deliver_reply["delivery_outcome"],
        "queued_for_hook_boundary"
    );

    // 3. AgentDeliver terminal kickoff with no Desktop UI attached queues cleanly.
    let kickoff_reply = client::send_request_at(
        dir.path(),
        &ControlPlaneRequest::AgentDeliver {
            id: "kickoff-1".into(),
            repo: repo.clone(),
            peer_id: "kickoff:edit".into(),
            msg_id: "req-kickoff-1".into(),
            spawn: Some("terminal".into()),
            provider: Some("claude".into()),
            branch: Some("main".into()),
            prompt: Some("inspect the repository".into()),
            task_id: None,
        },
        Duration::from_secs(5),
        false,
    )
    .expect("kickoff terminal without ui");
    assert_eq!(kickoff_reply["ok"], true);
    assert_eq!(kickoff_reply["delivery_outcome"], "queued_for_main_wake");

    drop(daemon);
}

#[test]
fn desktop_ui_client_attaches_and_receives_live_ui_events_without_rebinding() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = crate::codeintel::tests::repo_with_one_generation();
    let repo = std::fs::canonicalize(repo_dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    crate::test_support::trust_repo(std::path::Path::new(&repo));

    let daemon = start_test_daemon(dir.path(), None);

    let (tx, rx) = mpsc::channel::<UiEvent>();
    let ui_handle = client::attach_ui_client(dir.path(), move |ev| {
        let _ = tx.send(ev);
    })
    .expect("attach ui client");

    // Wait briefly for the server to register the attached UI client.
    let deadline = Instant::now() + Duration::from_secs(2);
    while !daemon.is_ui_attached() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(daemon.is_ui_attached());

    // 1. AgentSessionMeta binds metadata and forwards UiEvent::AgentSessionMeta.
    client::send_request_at(
        dir.path(),
        &ControlPlaneRequest::AgentSessionMeta {
            terminal_id: "term-ui-1".into(),
            agent: "claude".into(),
            conversation_id: "ec33ebf9-0cba-4100-8142-c61503f6c587".into(),
            artifact_dir: None,
        },
        Duration::from_secs(2),
        false,
    )
    .expect("agent session meta");

    let ev1 = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("AgentSessionMeta UiEvent");
    assert!(matches!(
        ev1,
        UiEvent::AgentSessionMeta {
            ref terminal_id,
            ref agent,
            ..
        } if terminal_id == "term-ui-1" && agent == "claude"
    ));

    // 2. AgentTouchedFile forwards UiEvent::AgentTouchedFile.
    client::send_request_at(
        dir.path(),
        &ControlPlaneRequest::AgentTouchedFile {
            terminal_id: "term-ui-1".into(),
            repo: repo.clone(),
            path: "src/main.rs".into(),
            artifact: false,
        },
        Duration::from_secs(2),
        false,
    )
    .expect("agent touched file");

    let ev2 = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("AgentTouchedFile UiEvent");
    assert!(matches!(
        ev2,
        UiEvent::AgentTouchedFile {
            ref terminal_id,
            ref path,
            artifact: false,
            ..
        } if terminal_id == "term-ui-1" && path == "src/main.rs"
    ));

    // 3. Browse forwards UiEvent::Browse.
    client::send_request_at(
        dir.path(),
        &ControlPlaneRequest::Browse {
            repo: repo.clone(),
            url: "http://localhost:5173/preview".into(),
        },
        Duration::from_secs(2),
        false,
    )
    .expect("browse");

    let ev3 = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("Browse UiEvent");
    assert!(matches!(
        ev3,
        UiEvent::Browse { ref url, .. } if url == "http://localhost:5173/preview"
    ));

    // 4. Terminal kickoff with UI attached emits UiEvent::AgentKickoff and returns spawn_requested.
    let kickoff_reply = client::send_request_at(
        dir.path(),
        &ControlPlaneRequest::AgentDeliver {
            id: "kickoff-ui-1".into(),
            repo: repo.clone(),
            peer_id: "kickoff:edit".into(),
            msg_id: "req-kickoff-ui-1".into(),
            spawn: Some("terminal".into()),
            provider: Some("claude".into()),
            branch: Some("main".into()),
            prompt: Some("run tests".into()),
            task_id: None,
        },
        Duration::from_secs(5),
        false,
    )
    .expect("kickoff with ui attached");
    assert_eq!(kickoff_reply["delivery_outcome"], "spawn_requested");

    let ev4 = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("AgentKickoff UiEvent");
    assert!(matches!(ev4, UiEvent::AgentKickoff { .. }));

    drop(ui_handle);
    drop(daemon);
}

#[test]
fn hosted_approval_broker_verifies_recorded_issuance_and_rejects_forged_and_forbidden_ops() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = start_test_daemon(dir.path(), None);

    // Record a legitimate human issuance in-process on the daemon's control plane.
    daemon
        .control_plane()
        .record_human_issuance(
            "sess-cp-1",
            "msg-legit-1",
            "sha256:legit-digest",
            "desktop-ui",
        )
        .expect("record human issuance");

    // Verification through the hosted approval-broker socket succeeds.
    let verified = approval_broker::verify_human_issuance_at(
        daemon.broker_socket(),
        "sess-cp-1",
        "msg-legit-1",
        "sha256:legit-digest",
    );
    assert_eq!(verified, IssuanceAnswer::Verified);

    // A forged / unrecorded message is rejected (fail closed).
    let forged = approval_broker::verify_human_issuance_at(
        daemon.broker_socket(),
        "sess-cp-1",
        "msg-forged-1",
        "sha256:forged-digest",
    );
    assert_eq!(forged, IssuanceAnswer::Rejected);

    // End-to-end via Mailbox::verify_human_issuance (fail closed on all platforms).
    let mb = Mailbox::at(dir.path().join("agent-mailbox"));
    let _ = mb.ensure_layout();
    assert_eq!(
        agent_mailbox::verify_human_issuance_at(
            daemon.broker_socket(),
            "sess-cp-1",
            "msg-legit-1",
            "sha256:legit-digest",
        ),
        IssuanceAnswer::Verified
    );
    assert_eq!(
        agent_mailbox::verify_human_issuance_at(
            daemon.broker_socket(),
            "sess-cp-1",
            "msg-forged-1",
            "sha256:forged-digest",
        ),
        IssuanceAnswer::Rejected
    );

    // Security invariant: neither control-plane.sock nor approval-broker.sock
    // accepts approval resolution or record_human_issuance RPCs.
    for forbidden_kind in ["resolve_approval", "record_human_issuance"] {
        let mut cp_stream = LocalStream::connect(
            &dir.path().join(CONTROL_PLANE_SOCKET_NAME),
            Duration::from_secs(2),
        )
        .expect("connect control-plane.sock");
        let _ = cp_stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = cp_stream.set_write_timeout(Some(Duration::from_secs(2)));
        let frame = json!({
            "kind": forbidden_kind,
            "ticket_id": "t-1"
        });
        local_ipc::write_json_line(&mut cp_stream, &frame).expect("write forbidden frame");
        let raw = local_ipc::read_json_line(&mut cp_stream, 64 * 1024, Duration::from_secs(2))
            .expect("read refusal");
        let reply: Value = serde_json::from_slice(&raw).expect("parse refusal frame");
        assert_eq!(reply["ok"], false, "{reply}");
        assert!(
            reply["error"]
                .as_str()
                .is_some_and(|r| r.contains("forbidden_socket_op")),
            "control-plane.sock must reject {forbidden_kind} with forbidden_socket_op: {reply}"
        );

        let mut broker_stream =
            LocalStream::connect(&dir.path().join(BROKER_SOCKET_NAME), Duration::from_secs(2))
                .expect("connect approval-broker.sock");
        let _ = broker_stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = broker_stream.set_write_timeout(Some(Duration::from_secs(2)));
        let broker_req = json!({ "op": forbidden_kind, "ticket_id": "t-1" });
        local_ipc::write_json_line(&mut broker_stream, &broker_req).expect("write broker frame");
        let broker_raw =
            local_ipc::read_json_line(&mut broker_stream, 64 * 1024, Duration::from_secs(2))
                .expect("read broker refusal");
        let broker_reply: Value =
            serde_json::from_slice(&broker_raw).expect("parse broker refusal frame");
        assert_eq!(broker_reply["ok"], false, "{broker_reply}");
        assert!(
            broker_reply["error"]
                .as_str()
                .is_some_and(|r| r.contains("forbidden_socket_op")),
            "approval-broker.sock must reject {forbidden_kind} with forbidden_socket_op: {broker_reply}"
        );
    }

    drop(daemon);
}

#[test]
fn idle_retirement_exits_cleanly_and_releases_lock_and_sockets() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = start_test_daemon(dir.path(), Some(Duration::from_millis(120)));

    let control_sock = daemon.control_socket().to_path_buf();
    let broker_sock = daemon.broker_socket().to_path_buf();

    // Wait for idle retirement (daemon accept loop exits cleanly on its own).
    let deadline = Instant::now() + Duration::from_secs(4);
    while !daemon.is_stopped() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        daemon.is_stopped(),
        "daemon should retire cleanly after idle_exit elapses"
    );

    // Dropping the retired daemon cleans up sockets and releases control-plane.lock.
    drop(daemon);

    #[cfg(unix)]
    {
        assert!(
            !control_sock.exists(),
            "control-plane.sock should be removed"
        );
        assert!(
            !broker_sock.exists(),
            "approval-broker.sock should be removed"
        );
    }

    // A fresh daemon can now claim control-plane.lock immediately.
    let next = start_test_daemon(dir.path(), None);
    let pong = client::send_request_at(
        dir.path(),
        &ControlPlaneRequest::Ping,
        Duration::from_secs(2),
        false,
    )
    .expect("replacement daemon responds to ping");
    assert_eq!(pong["ok"], true);
    drop(next);
}
