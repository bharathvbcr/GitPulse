//! Headless end-to-end integration tests for structured `waylode-vt` screen
//! snapshots over `waylode-ptyd` IPC (protocol 7).
//!
//! Spawns a real `waylode-ptyd` daemon on a temporary Unix socket, speaks the
//! framed protocol directly, and verifies:
//! - Protocol 7 `Hello` handshake (preserving frozen `Hello` / `Retire` shapes).
//! - Chunked `SnapshotChunk` delivery (`<= MAX_PAYLOAD_BYTES` per frame) when
//!   a session has accumulated >512 KiB of scrollback/styled output.
//! - Same-size reattach restores via snapshot with 0 `SIGWINCH`.
//! - Changed-size reattach emits a single `SIGWINCH` (`master.resize(target)`).
//! - `Request::ScreenRead` returns host-backed `waylode-vt` logical lines and
//!   `alt_screen` status.
#![cfg(unix)]

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use waylode_lib::terminal::host::proto::{
    decode, read_frame, write_frame, Envelope, Hello, HostFrame, Request, Retired,
    MAX_PAYLOAD_BYTES, PROTOCOL,
};
use waylode_lib::terminal::{Place, ScreenReadReply, SpawnRequest, TerminalSpawned};
use waylode_vt::VtSnapshot;

fn host_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_waylode-ptyd"))
}

fn spawn_ptyd(dir: &Path) -> (Child, UnixStream) {
    let sock = dir.join(waylode_lib::terminal::host::socket_name(PROTOCOL));
    let child = Command::new(host_binary())
        .arg("--dir")
        .arg(dir)
        .arg("--idle-exit-ms")
        .arg("5000")
        .env("WAYLODE_LOG_DIR", dir.join("logs"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn waylode-ptyd");

    let deadline = Instant::now() + Duration::from_secs(10);
    let stream = loop {
        match UnixStream::connect(&sock) {
            Ok(s) => break s,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => panic!("failed to connect to {}: {e}", sock.display()),
        }
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .expect("set_read_timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(15)))
        .expect("set_write_timeout");
    (child, stream)
}

struct Rpc {
    stream: UnixStream,
    next_id: u64,
    output_log: Vec<u8>,
}

impl Rpc {
    fn new(stream: UnixStream) -> Self {
        Self {
            stream,
            next_id: 1,
            output_log: Vec::new(),
        }
    }

    fn call(
        &mut self,
        request: Request,
        payload: &[u8],
    ) -> Result<(serde_json::Value, Vec<Vec<u8>>), String> {
        let id = self.next_id;
        self.next_id += 1;
        write_frame(&mut self.stream, &Envelope { id, request }, payload)
            .map_err(|e| format!("write_frame: {e}"))?;
        let mut chunks: Vec<Vec<u8>> = Vec::new();
        loop {
            let (header, body) = read_frame(&mut self.stream)
                .map_err(|e| format!("read_frame: {e}"))?
                .ok_or_else(|| "EOF from waylode-ptyd".to_string())?;
            let frame: HostFrame = decode(&header).map_err(|e| format!("decode: {e}"))?;
            match frame {
                HostFrame::SnapshotChunk {
                    request_id,
                    seq,
                    total_chunks,
                } if request_id == id => {
                    assert!(
                        body.len() <= MAX_PAYLOAD_BYTES,
                        "chunk payload {} exceeded MAX_PAYLOAD_BYTES {}",
                        body.len(),
                        MAX_PAYLOAD_BYTES
                    );
                    assert_eq!(seq as usize, chunks.len(), "chunks must arrive in order");
                    assert!(total_chunks > 0);
                    chunks.push(body);
                }
                HostFrame::Reply {
                    id: reply_id,
                    ok,
                    error,
                } if reply_id == id => {
                    if let Some(err) = error {
                        return Err(err);
                    }
                    return Ok((ok.unwrap_or(serde_json::Value::Null), chunks));
                }
                HostFrame::Output { .. } => {
                    self.output_log.extend_from_slice(&body);
                }
                _ => {}
            }
        }
    }

    fn drain_output_until(&mut self, needle: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let _ = self
            .stream
            .set_read_timeout(Some(Duration::from_millis(100)));
        let found = loop {
            if String::from_utf8_lossy(&self.output_log).contains(needle) {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            match read_frame(&mut self.stream) {
                Ok(Some((header, body))) => {
                    if let Ok(HostFrame::Output { .. }) = decode::<HostFrame>(&header) {
                        self.output_log.extend_from_slice(&body);
                    }
                }
                Ok(None) => break false,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => break false,
            }
        };
        let _ = self.stream.set_read_timeout(Some(Duration::from_secs(15)));
        found
    }

    fn drain_for(&mut self, duration: Duration) {
        let deadline = Instant::now() + duration;
        let _ = self
            .stream
            .set_read_timeout(Some(Duration::from_millis(50)));
        while Instant::now() < deadline {
            match read_frame(&mut self.stream) {
                Ok(Some((header, body))) => {
                    if let Ok(HostFrame::Output { .. }) = decode::<HostFrame>(&header) {
                        self.output_log.extend_from_slice(&body);
                    }
                }
                Ok(None) => break,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => break,
            }
        }
        let _ = self.stream.set_read_timeout(Some(Duration::from_secs(15)));
    }
}

fn init_trusted_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(Command::new("git")
        .args(["init", "-q"])
        .arg(dir.path())
        .status()
        .expect("git init")
        .success());
    let path = dir.path().to_str().unwrap();
    let preview = waylode_lib::repository_trust::inspect(path).expect("inspect trust");
    waylode_lib::repository_trust::grant(path, &preview.identity, true).expect("grant trust");
    dir
}

#[test]
fn ptyd_serves_chunked_vt_snapshots_screen_read_and_minimal_sigwinch() {
    let base = std::env::temp_dir().canonicalize().unwrap();
    let host_dir = tempfile::Builder::new()
        .prefix("vtipc")
        .tempdir_in(base)
        .unwrap();
    let repo = init_trusted_repo();

    let (mut child, stream) = spawn_ptyd(host_dir.path());
    let mut rpc = Rpc::new(stream);

    // 1. Hello handshake on protocol 7.
    let (hello_val, chunks) = rpc
        .call(
            Request::Hello {
                protocol: PROTOCOL,
                build: "test".into(),
            },
            &[],
        )
        .expect("Hello");
    assert!(chunks.is_empty());
    let hello: Hello = serde_json::from_value(hello_val).expect("decode Hello");
    assert_eq!(hello.protocol, 7);
    assert_eq!(hello.sessions, 0);

    // 2. Spawn a shell that emits >512 KiB of styled lines (enough to produce a
    //    multi-chunk VtSnapshot > 64 KiB) and traps SIGWINCH.
    let session_id = "term-1-abcdef01".to_string();
    let script = concat!(
        "trap 'printf WINCH_EVENT' WINCH; ",
        "i=1; while [ $i -le 1200 ]; do ",
        "printf '\\033[38;2;120;200;255mROW-%04d\\033[0m \\033[1;32mpayload-abcdefghijklmnopqrstuvwxyz-0123456789\\033[0m\\n' $i; ",
        "i=$((i+1)); ",
        "done; ",
        "printf 'SNAPSHOT_READY_MARKER\\n'; ",
        "while :; do sleep 0.05; done"
    );
    let (_spawn_val, _) = rpc
        .call(
            Request::Spawn {
                request: SpawnRequest {
                    session_id: session_id.clone(),
                    place: Place::Repo {
                        repo_path: repo.path().to_str().unwrap().to_string(),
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
            },
            &[],
        )
        .expect("Spawn");

    assert!(
        rpc.drain_output_until("SNAPSHOT_READY_MARKER", Duration::from_secs(15)),
        "shell did not reach SNAPSHOT_READY_MARKER"
    );
    // Ack output so window stays open.
    let ack_bytes = rpc.output_log.len();
    if ack_bytes > 0 {
        let _ = rpc.call(
            Request::Ack {
                session: session_id.clone(),
                bytes: ack_bytes,
            },
            &[],
        );
    }

    // 3. ScreenRead over IPC returns canonical waylode-vt logical lines.
    let (_sr_val, sr_chunks) = rpc
        .call(
            Request::ScreenRead {
                session: session_id.clone(),
            },
            &[],
        )
        .expect("ScreenRead");
    assert!(!sr_chunks.is_empty(), "ScreenRead must return chunked JSON");
    let sr_bytes: Vec<u8> = sr_chunks.into_iter().flatten().collect();
    let sr: ScreenReadReply = serde_json::from_slice(&sr_bytes).expect("decode ScreenReadReply");
    assert!(!sr.alt_screen, "normal screen expected");
    assert!(
        sr.lines.iter().any(|l| l.contains("SNAPSHOT_READY_MARKER")),
        "ScreenRead missing SNAPSHOT_READY_MARKER"
    );
    assert!(
        sr.lines.iter().any(|l| l.contains("ROW-1200")),
        "ScreenRead missing ROW-1200"
    );

    // 4. Detach and reattach at the SAME size (24x80):
    //    - Must stream multi-chunk VtSnapshot (> 64 KiB, each chunk <= 64 KiB)
    //    - Must emit 0 SIGWINCH
    rpc.call(
        Request::Detach {
            session: session_id.clone(),
        },
        &[],
    )
    .expect("Detach");
    rpc.output_log.clear();

    let (attach_val, snap_chunks) = rpc
        .call(
            Request::Attach {
                session: session_id.clone(),
                rows: 24,
                cols: 80,
            },
            &[],
        )
        .expect("Attach same size");
    assert!(
        snap_chunks.len() > 1,
        "expected multi-chunk snapshot (>64 KiB), got {} chunk(s)",
        snap_chunks.len()
    );
    let snap_bytes: Vec<u8> = snap_chunks.into_iter().flatten().collect();
    assert!(
        snap_bytes.len() > MAX_PAYLOAD_BYTES,
        "expected snapshot > 64 KiB, got {} bytes",
        snap_bytes.len()
    );
    let snap: VtSnapshot = serde_json::from_slice(&snap_bytes).expect("decode VtSnapshot");
    let spawned: TerminalSpawned = serde_json::from_value(attach_val).expect("decode Attach reply");
    assert!(
        spawned.snapshot.is_none(),
        "Attach reply header omits inline snapshot (sent via SnapshotChunk)"
    );
    assert_eq!((snap.rows, snap.cols), (24, 80));
    assert!(
        snap.scrollback_len > 500,
        "expected scrollback rows > 500, got {}",
        snap.scrollback_len
    );
    let all_text: String = snap
        .lines
        .iter()
        .map(|r| {
            r.runs
                .iter()
                .map(|run| run.text.as_str())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(all_text.contains("SNAPSHOT_READY_MARKER"));
    assert!(all_text.contains("ROW-1200"));

    rpc.drain_for(Duration::from_millis(600));
    let same_size_live = String::from_utf8_lossy(&rpc.output_log);
    assert!(
        !same_size_live.contains("WINCH_EVENT"),
        "same-size reattach emitted unexpected SIGWINCH: {same_size_live:?}"
    );

    // 5. Detach and reattach at a DIFFERENT size (30x100):
    //    - Must emit exactly 1 SIGWINCH.
    rpc.call(
        Request::Detach {
            session: session_id.clone(),
        },
        &[],
    )
    .expect("Detach 2");
    rpc.output_log.clear();

    let (_attach2_val, snap2_chunks) = rpc
        .call(
            Request::Attach {
                session: session_id.clone(),
                rows: 30,
                cols: 100,
            },
            &[],
        )
        .expect("Attach changed size");
    let snap2_bytes: Vec<u8> = snap2_chunks.into_iter().flatten().collect();
    let snap2: VtSnapshot = serde_json::from_slice(&snap2_bytes).expect("decode VtSnapshot 2");
    assert_eq!((snap2.rows, snap2.cols), (30, 100));

    assert!(
        rpc.drain_output_until("WINCH_EVENT", Duration::from_secs(5)),
        "changed-size reattach did not emit SIGWINCH"
    );
    rpc.drain_for(Duration::from_millis(300));
    let winch_count = String::from_utf8_lossy(&rpc.output_log)
        .matches("WINCH_EVENT")
        .count();
    assert_eq!(
        winch_count, 1,
        "changed-size reattach must emit exactly 1 SIGWINCH, got {winch_count}"
    );

    // 6. Clean up: kill session and retire host.
    rpc.call(
        Request::Kill {
            session: session_id,
        },
        &[],
    )
    .expect("Kill");
    let (retire_val, _) = rpc.call(Request::Retire, &[]).expect("Retire");
    let retired: Retired = serde_json::from_value(retire_val).expect("decode Retired");
    assert!(retired.retiring);
    let _ = child.wait();
}
