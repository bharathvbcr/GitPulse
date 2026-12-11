//! End-to-end integration tests against a live `waylode-ptyd` daemon binary.
//!
//! These tests locate `waylode-ptyd` via `WAYLODE_PTYD_BIN` or the workspace's
//! `src-tauri/target/debug/waylode-ptyd` build artifact. When the binary is not
//! built yet (e.g. standalone crate test runs), the tests return early.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

use serde_json::{json, Value};
use std::io::{BufReader, Read};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use waylode_ptyd_client::{ConnectOptions, Endpoint, PtydClient};
use waylode_ptyd_proto::{
    decode, read_frame, write_frame, CapabilityFlags, ClientRole, Envelope, Hello, HostFrame,
    Request, PROTOCOL,
};

fn find_ptyd_bin() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("WAYLODE_PTYD_BIN") {
        let p = PathBuf::from(path);
        if p.is_file() {
            return Some(p);
        }
    }
    let candidate =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/waylode-ptyd");
    if candidate.is_file() {
        return Some(candidate);
    }
    None
}

struct PtydGuard {
    child: Child,
    dir: PathBuf,
    sock: PathBuf,
}

impl PtydGuard {
    fn start(bin: &Path) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "wl-ptyd-e2e-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join(format!("ptyd-v{PROTOCOL}.sock"));
        let child = Command::new(bin)
            .arg("--dir")
            .arg(&dir)
            .arg("--idle-exit-ms")
            .arg("20000")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn waylode-ptyd");

        let deadline = Instant::now() + Duration::from_secs(5);
        while !sock.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            sock.exists(),
            "waylode-ptyd socket did not appear at {sock:?}"
        );
        Self { child, dir, sock }
    }
}

impl Drop for PtydGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn read_reply(
    reader: &mut BufReader<impl Read>,
    expected_id: u64,
) -> (Option<Value>, Option<String>) {
    loop {
        let (hdr, _payload) = read_frame(reader)
            .expect("read reply frame")
            .expect("unexpected EOF waiting for reply");
        let frame: HostFrame<Value, Value, Value> = decode(&hdr).expect("decode HostFrame");
        if let HostFrame::Reply { id, ok, error } = frame {
            if id == expected_id {
                return (ok, error);
            }
        }
    }
}

#[test]
fn protocol_5_client_negotiates_cleanly_with_live_protocol_6_daemon() {
    let Some(bin) = find_ptyd_bin() else {
        return;
    };
    let daemon = PtydGuard::start(&bin);

    let mut stream = UnixStream::connect(&daemon.sock).expect("connect to ptyd");
    let mut reader = BufReader::new(stream.try_clone().unwrap());

    // Simulate a legacy protocol-5-capable client negotiating with protocol-6 daemon.
    let hello_env = Envelope::<Value, Value> {
        id: 1,
        request: Request::HelloPeer {
            protocol: 5,
            min_protocol: Some(5),
            max_protocol: Some(5),
            build: "mobile-v5-client".to_string(),
            role: ClientRole::Observer,
            capabilities: Some(CapabilityFlags::MOBILE_INTERACTIVE),
        },
    };
    write_frame(&mut stream, &hello_env, b"").expect("write v5 HelloPeer");

    let (ok, error) = read_reply(&mut reader, 1);
    assert!(
        error.is_none(),
        "protocol-5 client must negotiate cleanly with protocol-6 daemon, got error: {error:?}"
    );
    let hello: Hello = serde_json::from_value(ok.expect("Hello payload")).unwrap();
    assert_eq!(hello.protocol, PROTOCOL);
    assert_eq!(hello.negotiated_protocol, Some(5));
    let granted = hello.granted_capabilities.expect("granted_capabilities");
    assert!(granted.can_write_input());
    assert!(granted.can_fit_to_phone_resize());
    assert!(!granted.has_full_control());

    // Follow-up List request must succeed on the same connection (proving daemon did not disconnect).
    let list_env = Envelope::<Value, Value> {
        id: 2,
        request: Request::List,
    };
    write_frame(&mut stream, &list_env, b"").expect("write List");
    let (list_ok, list_err) = read_reply(&mut reader, 2);
    assert!(
        list_err.is_none(),
        "List after v5 handshake failed: {list_err:?}"
    );
    assert!(list_ok.is_some());
}

#[test]
fn connect_bridge_enforces_mobile_capabilities_and_client_connects_locally_and_over_pipe() {
    let Some(bin) = find_ptyd_bin() else {
        return;
    };
    let daemon = PtydGuard::start(&bin);

    // 1. Launch `waylode-ptyd connect --role observer --capabilities read_only,write_input,fit_to_phone_resize`
    //    and verify negotiated capabilities:
    //    - HelloPeer grants write_input + fit_to_phone_resize without full_control
    //    - SetRole(Controller) succeeds (fit_to_phone_resize)
    //    - Write and Resize pass bridge & server capability checks (they reach the engine,
    //      which only reports missing session rather than capability/observer rejection)
    //    - Kill and Spawn are rejected by capability confinement.
    let mut bridge = Command::new(&bin)
        .arg("connect")
        .arg("--dir")
        .arg(&daemon.dir)
        .arg("--role")
        .arg("observer")
        .arg("--capabilities")
        .arg("read_only,write_input,fit_to_phone_resize")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn waylode-ptyd connect");
    let mut b_in = bridge.stdin.take().unwrap();
    let mut b_out = BufReader::new(bridge.stdout.take().unwrap());

    let mobile_hello = Envelope::<Value, Value> {
        id: 10,
        request: Request::HelloPeer {
            protocol: PROTOCOL,
            min_protocol: Some(5),
            max_protocol: Some(PROTOCOL),
            build: "mobile-e2e".to_string(),
            role: ClientRole::Observer,
            capabilities: Some(CapabilityFlags::MOBILE_INTERACTIVE),
        },
    };
    write_frame(&mut b_in, &mobile_hello, b"").unwrap();
    let (hello_ok, err) = read_reply(&mut b_out, 10);
    assert!(err.is_none(), "mobile bridge hello failed: {err:?}");
    let hello: Hello = serde_json::from_value(hello_ok.expect("Hello payload")).unwrap();
    let granted = hello.granted_capabilities.expect("granted_capabilities");
    assert!(granted.can_write_input());
    assert!(granted.can_fit_to_phone_resize());
    assert!(!granted.has_full_control());

    // SetRole(Controller) succeeds under fit_to_phone_resize capability.
    let set_role_env = Envelope::<Value, Value> {
        id: 12,
        request: Request::SetRole {
            role: ClientRole::Controller,
        },
    };
    write_frame(&mut b_in, &set_role_env, b"").unwrap();
    let (_, err) = read_reply(&mut b_out, 12);
    assert!(
        err.is_none(),
        "mobile SetRole(Controller) should succeed: {err:?}"
    );

    // Write and Resize are NOT blocked by capability confinement (they reach the engine).
    let write_env = Envelope::<Value, Value> {
        id: 11,
        request: Request::Write {
            session: "term-1-1".to_string(),
            flags: 0,
        },
    };
    write_frame(&mut b_in, &write_env, b"echo READY\n").unwrap();
    let (_, write_err) = read_reply(&mut b_out, 11);
    if let Some(msg) = write_err {
        assert!(
            !msg.contains("capability") && !msg.contains("observer"),
            "Write was blocked by capability/role confinement: {msg}"
        );
    }

    let resize_env = Envelope::<Value, Value> {
        id: 13,
        request: Request::Resize {
            session: "term-1-1".to_string(),
            rows: 30,
            cols: 90,
        },
    };
    write_frame(&mut b_in, &resize_env, b"").unwrap();
    let (_, resize_err) = read_reply(&mut b_out, 13);
    if let Some(msg) = resize_err {
        assert!(
            !msg.contains("capability") && !msg.contains("observer"),
            "Resize was blocked by capability/role confinement: {msg}"
        );
    }

    // Kill and Spawn MUST be rejected by capability confinement!
    let kill_env = Envelope::<Value, Value> {
        id: 14,
        request: Request::Kill {
            session: "term-1-1".to_string(),
        },
    };
    write_frame(&mut b_in, &kill_env, b"").unwrap();
    let (_, kill_err) = read_reply(&mut b_out, 14);
    let kill_err = kill_err.expect("mobile Kill MUST be rejected");
    assert!(
        kill_err.contains("capabilit")
            || kill_err.contains("observer")
            || kill_err.contains("kill"),
        "unexpected Kill error: {kill_err}"
    );

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let bad_spawn_env = Envelope::<Value, Value> {
        id: 15,
        request: Request::Spawn {
            request: json!({
                "session_id": "term-1-2",
                "place": {
                    "kind": "repo",
                    "repo_path": repo_root.to_string_lossy(),
                    "start_dir": null
                },
                "rows": 24,
                "cols": 80,
                "program": "/bin/sh",
                "args": null,
                "env": null,
                "run_id": null
            }),
        },
    };
    write_frame(&mut b_in, &bad_spawn_env, b"").unwrap();
    let (_, bad_spawn_err) = read_reply(&mut b_out, 15);
    let bad_spawn_err = bad_spawn_err.expect("mobile Spawn MUST be rejected");
    assert!(
        bad_spawn_err.contains("capabilit")
            || bad_spawn_err.contains("observer")
            || bad_spawn_err.contains("spawn"),
        "unexpected Spawn error: {bad_spawn_err}"
    );

    drop(b_in);
    let _ = bridge.wait();

    // 2. Verify `PtydClient` connects and lists sessions over local Unix socket.
    let mut local_client = PtydClient::connect(
        &Endpoint::LocalSocket(daemon.sock.clone()),
        &ConnectOptions::default(),
    )
    .expect("PtydClient local connect");
    assert_eq!(local_client.negotiated_protocol(), PROTOCOL);
    assert!(local_client.granted_capabilities().has_full_control());
    let sessions = local_client.list_sessions().expect("local list_sessions");
    assert!(sessions.is_empty());

    // 3. Verify `PtydClient` connects and lists sessions over piped `waylode-ptyd connect`
    //    (same stdio pipe transport used over SSH exec).
    let mut pipe_child = Command::new(&bin)
        .arg("connect")
        .arg("--dir")
        .arg(&daemon.dir)
        .arg("--role")
        .arg("controller")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn waylode-ptyd connect controller");
    let p_in = pipe_child.stdin.take().unwrap();
    let p_out = pipe_child.stdout.take().unwrap();

    let mut pipe_client = PtydClient::from_stream(
        Box::new(p_out),
        Box::new(p_in),
        Some(pipe_child),
        &ConnectOptions::default(),
    )
    .expect("PtydClient pipe connect");
    assert_eq!(pipe_client.negotiated_protocol(), PROTOCOL);
    let pipe_sessions = pipe_client.list_sessions().expect("pipe list_sessions");
    assert!(pipe_sessions.is_empty());
}
