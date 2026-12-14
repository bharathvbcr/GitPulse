//! End-to-end multi-client peer protocol tests against a live `serve_for_unit_test` host.
//! Placed in a `*_tests.rs` file so `tests/supervised_threads.rs` and
//! `tests/hermetic_contract.rs` treat it as test code.

use super::*;
use crate::terminal::host::proto::{
    decode, read_frame, write_frame, CapabilityFlags, ClientRole, Envelope, HostFrame, Request,
    PROTOCOL,
};
use crate::terminal::{Place, SpawnRequest};
use crate::test_support::env::wait_until;
use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

struct PeerConn {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
    next_id: u64,
    buffered_output: Vec<u8>,
}

impl PeerConn {
    fn connect_peer(
        socket: &std::path::Path,
        role: ClientRole,
        capabilities: CapabilityFlags,
    ) -> (Self, serde_json::Value) {
        let stream = UnixStream::connect(socket).expect("connect to test host");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        let mut peer = Self {
            writer: stream,
            reader,
            next_id: 1,
            buffered_output: Vec::new(),
        };
        let reply = peer
            .rpc(Request::HelloPeer {
                protocol: PROTOCOL,
                build: crate::updates::CURRENT_VERSION.to_owned(),
                role,
                capabilities: Some(capabilities),
                min_protocol: None,
                max_protocol: None,
            })
            .expect("HelloPeer should succeed");
        (peer, reply)
    }

    fn rpc(&mut self, request: Request) -> Result<serde_json::Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        write_frame(&mut self.writer, &Envelope { id, request }, &[])
            .map_err(|e| format!("write_frame failed: {e}"))?;
        loop {
            let Some((header, payload)) =
                read_frame(&mut self.reader).map_err(|e| format!("read_frame failed: {e}"))?
            else {
                return Err("host closed connection".into());
            };
            let frame: HostFrame =
                decode(&header).map_err(|e| format!("decode HostFrame failed: {e}"))?;
            match frame {
                HostFrame::Reply {
                    id: reply_id,
                    ok,
                    error,
                } if reply_id == id => {
                    if let Some(err) = error {
                        return Err(err);
                    }
                    return Ok(ok.unwrap_or(serde_json::Value::Null));
                }
                HostFrame::Output { .. } => {
                    self.buffered_output.extend_from_slice(&payload);
                }
                _ => {}
            }
        }
    }

    fn wait_for_output(&mut self, needle: &[u8], timeout: Duration) -> Vec<u8> {
        let deadline = Instant::now() + timeout;
        let _ = self
            .reader
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(100)));
        while Instant::now() < deadline {
            if self
                .buffered_output
                .windows(needle.len())
                .any(|w| w == needle)
            {
                break;
            }
            match read_frame(&mut self.reader) {
                Ok(Some((header, payload))) => {
                    if let Ok(HostFrame::Output { .. }) = decode::<HostFrame>(&header) {
                        self.buffered_output.extend_from_slice(&payload);
                    }
                }
                Ok(None) => break,
                Err(_) => continue,
            }
        }
        let _ = self
            .reader
            .get_ref()
            .set_read_timeout(Some(Duration::from_secs(5)));
        self.buffered_output.clone()
    }
}

struct LiveHost {
    _dir: tempfile::TempDir,
    socket: std::path::PathBuf,
}

fn start_live_host() -> LiveHost {
    let dir = tempfile::Builder::new()
        .prefix("mc")
        .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
        .unwrap();
    let config = ServeConfig {
        dir: dir.path().to_path_buf(),
        idle_exit: Duration::from_secs(30),
        wakeups: None,
    };
    let socket = dir
        .path()
        .join(crate::terminal::host::socket_name(PROTOCOL));
    crate::supervisor::spawn_one_of_many(
        "unit-mc-ptyd",
        "unit test multi-client host",
        move || {
            let _ = serve_for_unit_test(config, crate::terminal::Engine::default());
        },
    )
    .unwrap();
    assert!(
        wait_until(Duration::from_secs(10), || socket.exists()),
        "test host never bound its socket"
    );
    LiveHost { _dir: dir, socket }
}

fn spawn_shell_request(session_id: &str, script: &str) -> Request {
    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    crate::test_support::trust_repo(std::path::Path::new(&repo_root));
    Request::Spawn {
        request: SpawnRequest {
            session_id: session_id.into(),
            place: Place::Repo {
                repo_path: repo_root,
                start_dir: None,
            },
            rows: 24,
            cols: 80,
            program: Some("/bin/sh".into()),
            args: Some(vec!["-c".into(), script.into()]),
            env: None,
            run_id: None,
            parent_session_id: None,
            child_launcher: None,
            child_title: None,
            token_hash_hex: None,
            isolation: None,
        },
    }
}

#[test]
fn two_controllers_and_observer_attach_concurrently_with_sanitized_ring_replay() {
    let host = start_live_host();

    let (mut ctrl_a, _) = PeerConn::connect_peer(
        &host.socket,
        ClientRole::Controller,
        CapabilityFlags::CONTROLLER_ALL,
    );
    let spawned = ctrl_a
        .rpc(spawn_shell_request(
            "term-901-1",
            "printf '\\033[6nhello-multi-client\\n'; sleep 3",
        ))
        .expect("spawn succeeds");
    let sid = spawned
        .pointer("/spawned/id")
        .and_then(|v| v.as_str())
        .expect("spawned id")
        .to_owned();

    // Wait for controller A to see the output so the ring definitely has it.
    let out_a = ctrl_a.wait_for_output(b"hello-multi-client", Duration::from_secs(5));
    assert!(
        out_a
            .windows(b"hello-multi-client".len())
            .any(|w| w == b"hello-multi-client"),
        "controller A should receive live PTY output"
    );

    // Second controller attaches concurrently without takeover error.
    let (mut ctrl_b, _) = PeerConn::connect_peer(
        &host.socket,
        ClientRole::Controller,
        CapabilityFlags::CONTROLLER_ALL,
    );
    ctrl_b
        .rpc(Request::Attach {
            session: sid.clone(),
            rows: 24,
            cols: 80,
        })
        .expect("second controller should attach without conflict");
    let out_b = ctrl_b.wait_for_output(b"hello-multi-client", Duration::from_secs(5));
    assert!(
        out_b
            .windows(b"hello-multi-client".len())
            .any(|w| w == b"hello-multi-client"),
        "second controller should receive ring replay"
    );
    assert!(
        !out_b.windows(4).any(|w| w == b"\x1b[6n"),
        "cursor query DSR must be stripped from controller ring replay"
    );

    // Observer attaches concurrently and receives sanitized ring replay.
    let (mut obs, _) = PeerConn::connect_peer(
        &host.socket,
        ClientRole::Observer,
        CapabilityFlags::READ_ONLY,
    );
    obs.rpc(Request::Attach {
        session: sid.clone(),
        rows: 24,
        cols: 80,
    })
    .expect("observer should attach without conflict");
    let out_obs = obs.wait_for_output(b"hello-multi-client", Duration::from_secs(5));
    assert!(
        out_obs
            .windows(b"hello-multi-client".len())
            .any(|w| w == b"hello-multi-client"),
        "observer should receive ring replay"
    );
    assert!(
        !out_obs.windows(4).any(|w| w == b"\x1b[6n"),
        "cursor query DSR must be stripped from observer ring replay"
    );

    // Observer remains strictly read-only for Write and Kill.
    let write_err = obs
        .rpc(Request::Write {
            session: sid.clone(),
            flags: 0,
        })
        .expect_err("observer Write must be rejected");
    assert!(
        write_err.to_lowercase().contains("observer"),
        "expected observer rejection, got: {write_err}"
    );
    let kill_err = obs
        .rpc(Request::Kill { session: sid })
        .expect_err("observer Kill must be rejected");
    assert!(
        kill_err.to_lowercase().contains("observer"),
        "expected observer rejection, got: {kill_err}"
    );
}

#[test]
fn observer_attaching_to_detached_session_receives_sanitized_ring_replay() {
    let host = start_live_host();

    let (mut ctrl, _) = PeerConn::connect_peer(
        &host.socket,
        ClientRole::Controller,
        CapabilityFlags::CONTROLLER_ALL,
    );
    let spawned = ctrl
        .rpc(spawn_shell_request(
            "term-902-1",
            "printf '\\033[6nbuffered-before-detach\\n'; sleep 3",
        ))
        .expect("spawn succeeds");
    let sid = spawned
        .pointer("/spawned/id")
        .and_then(|v| v.as_str())
        .expect("spawned id")
        .to_owned();

    ctrl.wait_for_output(b"buffered-before-detach", Duration::from_secs(5));
    ctrl.rpc(Request::Detach {
        session: sid.clone(),
    })
    .expect("controller detach succeeds");

    // Verify session is detached in List.
    let listed = ctrl.rpc(Request::List).expect("list succeeds");
    let is_detached = listed
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|s| s.get("id").and_then(|v| v.as_str()) == Some(&sid))
        })
        .and_then(|s| s.get("detached").and_then(|v| v.as_bool()));
    assert_eq!(
        is_detached,
        Some(true),
        "session must be detached after controller detaches"
    );

    // Observer attaches to detached session and immediately gets sanitized ring replay.
    let (mut obs, _) = PeerConn::connect_peer(
        &host.socket,
        ClientRole::Observer,
        CapabilityFlags::READ_ONLY,
    );
    obs.rpc(Request::Attach {
        session: sid.clone(),
        rows: 24,
        cols: 80,
    })
    .expect("observer attach to detached session succeeds");
    let out_obs = obs.wait_for_output(b"buffered-before-detach", Duration::from_secs(5));
    assert!(
        out_obs
            .windows(b"buffered-before-detach".len())
            .any(|w| w == b"buffered-before-detach"),
        "observer attaching to detached session must receive buffered ring output"
    );
    assert!(
        !out_obs.windows(4).any(|w| w == b"\x1b[6n"),
        "cursor queries must be stripped from detached session replay"
    );
}

#[test]
fn fast_reconnect_keeps_session_attached_when_new_controller_joins_before_old_drops() {
    let host = start_live_host();

    let (mut old_ctrl, _) = PeerConn::connect_peer(
        &host.socket,
        ClientRole::Controller,
        CapabilityFlags::CONTROLLER_ALL,
    );
    let spawned = old_ctrl
        .rpc(spawn_shell_request(
            "term-903-1",
            "printf 'initial-line\\n'; sleep 0.6; printf 'post-reconnect-line\\n'; sleep 3",
        ))
        .expect("spawn succeeds");
    let sid = spawned
        .pointer("/spawned/id")
        .and_then(|v| v.as_str())
        .expect("spawned id")
        .to_owned();
    old_ctrl.wait_for_output(b"initial-line", Duration::from_secs(5));

    // New controller registers and attaches BEFORE old controller disconnects.
    let (mut new_ctrl, _) = PeerConn::connect_peer(
        &host.socket,
        ClientRole::Controller,
        CapabilityFlags::CONTROLLER_ALL,
    );
    new_ctrl
        .rpc(Request::Attach {
            session: sid.clone(),
            rows: 24,
            cols: 80,
        })
        .expect("new controller attaches during fast reconnect");

    // Old controller disconnects abruptly.
    drop(old_ctrl);

    // Give server a moment to run disconnected() for old_ctrl.
    std::thread::sleep(Duration::from_millis(150));

    // Session must remain attached (not detached) because new_ctrl is still attached.
    let listed = new_ctrl.rpc(Request::List).expect("list succeeds");
    let is_detached = listed
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|s| s.get("id").and_then(|v| v.as_str()) == Some(&sid))
        })
        .and_then(|s| s.get("detached").and_then(|v| v.as_bool()));
    assert_eq!(
        is_detached,
        Some(false),
        "session must stay attached when a replacement controller is already attached"
    );

    // New controller still receives subsequent live PTY output.
    let out = new_ctrl.wait_for_output(b"post-reconnect-line", Duration::from_secs(5));
    assert!(
        out.windows(b"post-reconnect-line".len())
            .any(|w| w == b"post-reconnect-line"),
        "new controller must continue receiving live output after old controller disconnects"
    );
}

#[test]
fn resize_arbitration_allows_primary_and_promoted_mobile_rejects_secondary_and_observer() {
    let host = start_live_host();

    let (mut primary, _) = PeerConn::connect_peer(
        &host.socket,
        ClientRole::Controller,
        CapabilityFlags::CONTROLLER_ALL,
    );
    let spawned = primary
        .rpc(spawn_shell_request("term-904-1", "sleep 5"))
        .expect("spawn succeeds");
    let sid = spawned
        .pointer("/spawned/id")
        .and_then(|v| v.as_str())
        .expect("spawned id")
        .to_owned();

    let (mut secondary, _) = PeerConn::connect_peer(
        &host.socket,
        ClientRole::Controller,
        CapabilityFlags::CONTROLLER_ALL,
    );
    let (mut observer, _) = PeerConn::connect_peer(
        &host.socket,
        ClientRole::Observer,
        CapabilityFlags::READ_ONLY,
    );
    let mut mobile_caps = CapabilityFlags::READ_ONLY;
    mobile_caps.fit_to_phone_resize = true;
    let (mut mobile, _) = PeerConn::connect_peer(&host.socket, ClientRole::Observer, mobile_caps);

    // 1. Primary controller resize succeeds.
    primary
        .rpc(Request::Resize {
            session: sid.clone(),
            rows: 30,
            cols: 100,
        })
        .expect("primary controller resize should succeed");

    // 2. Secondary controller without override is rejected.
    let sec_err = secondary
        .rpc(Request::Resize {
            session: sid.clone(),
            rows: 20,
            cols: 60,
        })
        .expect_err("secondary controller resize must be rejected");
    assert!(
        sec_err.contains("primary controller"),
        "expected primary controller rejection, got: {sec_err}"
    );

    // 3. Observer resize is rejected.
    let obs_err = observer
        .rpc(Request::Resize {
            session: sid.clone(),
            rows: 20,
            cols: 60,
        })
        .expect_err("observer resize must be rejected");
    assert!(
        obs_err.to_lowercase().contains("observer"),
        "expected observer rejection, got: {obs_err}"
    );

    // 4. Mobile peer promoted with fit_to_phone_resize override is allowed to resize.
    mobile
        .rpc(Request::SetRole {
            role: ClientRole::Controller,
        })
        .expect("mobile SetRole(Controller) succeeds");
    mobile
        .rpc(Request::Resize {
            session: sid.clone(),
            rows: 40,
            cols: 50,
        })
        .expect("promoted fit_to_phone_resize peer should be allowed to resize");

    // 5. After primary disconnects, secondary is promoted to primary and can resize.
    drop(primary);
    assert!(
        wait_until(Duration::from_secs(3), || {
            secondary
                .rpc(Request::Resize {
                    session: sid.clone(),
                    rows: 28,
                    cols: 90,
                })
                .is_ok()
        }),
        "secondary controller should become primary after old primary disconnects"
    );
}
