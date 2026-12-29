// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The single-instance guard, attacked from the outside.
//!
//! The in-process cases pin each branch of `claim`. The multi-process cases
//! are the ones that matter: launches really racing, an owner really killed,
//! and a flood of real senders — `flock` and unix sockets behave differently
//! across processes than across descriptors, and only a process can die.

use super::*;
use crate::procguard::LockedSpawn as _;
use crate::test_support::{coverage_relaxed, isolated_libtest_command};
use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Child, Stdio};
use std::sync::mpsc;

const CONTENDER: &str = "desktop::instance::tests::contender";
const ENV_DIR: &str = "GITPULSE_INSTANCE_TEST_DIR";
const ENV_MODE: &str = "GITPULSE_INSTANCE_TEST_MODE";
const ENV_EXPECT: &str = "GITPULSE_INSTANCE_TEST_EXPECT";
const ENV_GO: &str = "GITPULSE_INSTANCE_TEST_GO";
const ENV_PATH: &str = "GITPULSE_INSTANCE_TEST_PATH";

fn profile() -> tempfile::TempDir {
    // A short prefix: the socket path must fit in `sun_path`, and the per-user
    // temp dir on macOS is already ~50 bytes deep.
    let dir = tempfile::Builder::new()
        .prefix("gpi")
        .tempdir()
        .expect("profile dir");
    assert!(
        Paths::in_dir(dir.path()).socket_fits(),
        "fixture: {} is too deep for a socket",
        dir.path().display()
    );
    dir
}

/// A directory whose mailbox path is exactly `len` bytes long once resolved,
/// which is the path `claim` binds.
fn profile_with_socket_len(base: &Path, len: usize) -> PathBuf {
    let base = base.canonicalize().unwrap();
    let fixed = base.as_os_str().len() + 1 + 1 + SOCKET_FILE.len();
    assert!(len > fixed, "fixture: base too deep for a {len}-byte path");
    let dir = base.join("x".repeat(len - fixed));
    assert_eq!(Paths::in_dir(&dir).socket.as_os_str().len(), len);
    dir
}

fn primary(dir: &Path) -> Primary {
    match claim(dir, Duration::from_millis(200)) {
        Claim::Primary(primary) => {
            assert_eq!(primary.mailbox_error(), None);
            primary
        }
        other => panic!(
            "expected to own {}, got {}",
            dir.display(),
            describe(&other)
        ),
    }
}

fn secondary(dir: &Path) -> Secondary {
    match claim(dir, coverage_relaxed(CLAIM_DEADLINE)) {
        Claim::Secondary(secondary) => secondary,
        other => panic!(
            "expected an owner at {}, got {}",
            dir.display(),
            describe(&other)
        ),
    }
}

fn describe(claim: &Claim) -> String {
    match claim {
        Claim::Primary(p) => format!("Primary(mailbox_error={:?})", p.mailbox_error()),
        Claim::Secondary(s) => format!("Secondary(owner={})", s.owner_pid()),
        Claim::Blocked { pid, reason } => format!("Blocked(pid={pid:?}, {reason})"),
        Claim::Unavailable(reason) => format!("Unavailable({reason})"),
    }
}

fn recorder(primary: &Primary) -> mpsc::Receiver<Request> {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    primary.attach(move |request| {
        let _ = tx.lock().unwrap().send(request);
    });
    rx
}

/// A raw client that has read the greeting and can send anything.
fn raw(dir: &Path) -> (UnixStream, BufReader<UnixStream>) {
    let stream = UnixStream::connect(dir.join(SOCKET_FILE)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let hello = read_frame(&mut reader).unwrap().expect("greeting");
    assert!(hello.contains("\"v\":1"), "greeting: {hello}");
    (stream, reader)
}

fn ack_of(stream: &mut UnixStream, reader: &mut BufReader<UnixStream>, line: &[u8]) -> Ack {
    stream.write_all(line).unwrap();
    serde_json::from_str(&read_frame(reader).unwrap().expect("answer")).expect("ack json")
}

// ---------------------------------------------------------------------------
// Frames and requests
// ---------------------------------------------------------------------------

#[test]
fn requests_are_bounded_before_anything_acts_on_them() {
    let ok = [
        Request::Reveal,
        Request::Open {
            paths: vec!["/r".into()],
        },
        Request::Notification {
            id: "gitpulse-session-abc".into(),
            snooze: false,
        },
        Request::Browse {
            repo: "/r".into(),
            url: "http://localhost:5173/".into(),
        },
        Request::AgentSessionMeta {
            terminal_id: "term-123-1".into(),
            agent: "agy".into(),
            conversation_id: "ec33ebf9-0cba-4100-8142-c61503f6c587".into(),
            artifact_dir: Some("/Users/dev/.gemini/antigravity/brain/ec33ebf9".into()),
        },
        Request::AgentSessionMeta {
            terminal_id: "term-123-1".into(),
            agent: "codex".into(),
            conversation_id: "ec33ebf9-0cba-4100-8142-c61503f6c587".into(),
            artifact_dir: None,
        },
        Request::AgentTouchedFile {
            terminal_id: "term-123-1".into(),
            repo: "/Users/dev/repo".into(),
            path: "src/lib/app.ts".into(),
            artifact: false,
        },
        Request::AgentTouchedFile {
            terminal_id: "term-123-1".into(),
            repo: "/Users/dev/repo".into(),
            path: "implementation_plan.md".into(),
            artifact: true,
        },
    ];
    for request in ok {
        assert_eq!(request.validate(), Ok(()), "{request:?}");
    }
    let refused = [
        Request::Open { paths: vec![] },
        Request::Open {
            paths: vec!["relative/repo".into()],
        },
        Request::Open {
            paths: vec![String::new()],
        },
        Request::Open {
            paths: vec!["/a\0b".into()],
        },
        Request::Open {
            paths: vec![format!("/{}", "x".repeat(MAX_PATH_BYTES))],
        },
        Request::Open {
            paths: vec!["/r".into(); MAX_PATHS + 1],
        },
        Request::Notification {
            id: String::new(),
            snooze: false,
        },
        Request::Notification {
            id: "a\nb".into(),
            snooze: true,
        },
        Request::Notification {
            id: "x".repeat(MAX_NATIVE_ID + 1),
            snooze: false,
        },
        Request::Browse {
            repo: "relative/repo".into(),
            url: "http://localhost:5173/".into(),
        },
        Request::Browse {
            repo: "/a\0b".into(),
            url: "http://localhost:5173/".into(),
        },
        Request::Browse {
            repo: "/r".into(),
            url: "file:///etc/passwd".into(),
        },
        Request::Browse {
            repo: "/r".into(),
            url: format!(
                "http://localhost/{}",
                "x".repeat(crate::browser::MAX_URL_CHARS)
            ),
        },
        Request::AgentSessionMeta {
            terminal_id: String::new(),
            agent: "agy".into(),
            conversation_id: "ec33ebf9-0cba-4100-8142-c61503f6c587".into(),
            artifact_dir: None,
        },
        Request::AgentSessionMeta {
            terminal_id: "term-123-1".into(),
            agent: "unknown".into(),
            conversation_id: "ec33ebf9-0cba-4100-8142-c61503f6c587".into(),
            artifact_dir: None,
        },
        Request::AgentSessionMeta {
            terminal_id: "term-123-1".into(),
            agent: "agy".into(),
            conversation_id: "not-a-uuid".into(),
            artifact_dir: None,
        },
        Request::AgentSessionMeta {
            terminal_id: "term-123-1".into(),
            agent: "agy".into(),
            conversation_id: "ec33ebf9-0cba-4100-8142-c61503f6c587".into(),
            artifact_dir: Some("relative/artifacts".into()),
        },
        Request::AgentTouchedFile {
            terminal_id: String::new(),
            repo: "/Users/dev/repo".into(),
            path: "src/lib/app.ts".into(),
            artifact: false,
        },
        Request::AgentTouchedFile {
            terminal_id: "term-123-1".into(),
            repo: "relative/repo".into(),
            path: "src/lib/app.ts".into(),
            artifact: false,
        },
        Request::AgentTouchedFile {
            terminal_id: "term-123-1".into(),
            repo: "/Users/dev/repo".into(),
            path: "/etc/passwd".into(),
            artifact: false,
        },
        Request::AgentTouchedFile {
            terminal_id: "term-123-1".into(),
            repo: "/Users/dev/repo".into(),
            path: "../escape.ts".into(),
            artifact: false,
        },
        Request::AgentTouchedFile {
            terminal_id: "term-123-1".into(),
            repo: "/Users/dev/repo".into(),
            path: "src/\0bad.ts".into(),
            artifact: false,
        },
    ];
    for request in refused {
        assert!(request.validate().is_err(), "accepted {request:?}");
    }
}

/// This request is an agent's, so a website is refused by the app and by the
/// sender, with the person's own setting at its open default.
#[test]
fn an_agents_browse_request_is_for_local_addresses_only() {
    let dir = profile();
    let site = Request::Browse {
        repo: "/r".into(),
        url: "https://example.com/".into(),
    };
    let local = Request::Browse {
        repo: "/r".into(),
        url: "http://localhost:5173/".into(),
    };
    let refused = site.validate().expect_err("the app refuses it");
    assert!(refused.contains("local addresses only"), "{refused}");
    let refused = crate::browser::ask_app_to_browse(dir.path(), "/r", "https://example.com/")
        .expect_err("the sender refuses it");
    assert!(refused.contains("local addresses only"), "{refused}");
    assert_eq!(local.validate(), Ok(()));
}

/// What `gitpulse_browser_open` sends reaches the owner's sink as is, and an
/// owner that does not know the request (a GitPulse built before browser
/// sessions) refuses it with a reason rather than accepting it silently. Where
/// there are no browser sessions nothing is sent, and the caller is told so.
#[test]
fn a_browse_request_reaches_the_owner_and_an_older_owner_refuses_it() {
    let dir = profile();
    let owner = primary(dir.path());
    let requests = recorder(&owner);
    let asked = crate::browser::ask_app_to_browse(dir.path(), "/repo", "http://localhost:5173/");
    if cfg!(target_os = "macos") {
        asked.expect("the owner takes a browse request");
        assert_eq!(
            requests
                .recv_timeout(Duration::from_secs(5))
                .expect("delivered"),
            Request::Browse {
                repo: "/repo".into(),
                url: "http://localhost:5173/".into(),
            }
        );
    } else {
        assert_eq!(asked, Err(crate::browser::UNSUPPORTED.to_owned()));
        // Handed over in order, so nothing came before this one.
        secondary(dir.path())
            .forward(&Request::Reveal)
            .expect("forward");
        assert_eq!(
            requests.recv_timeout(Duration::from_secs(5)),
            Ok(Request::Reveal)
        );
    }
    let refused = crate::browser::ask_app_to_browse(dir.path(), "/repo", "file:///etc/passwd")
        .expect_err("a file is refused before it is sent");
    assert!(refused.contains("local addresses only"), "{refused}");

    // The frame an older owner would have to parse: an unknown variant.
    let (mut stream, mut reader) = raw(dir.path());
    let ack = ack_of(
        &mut stream,
        &mut reader,
        b"{\"v\":1,\"request\":{\"kind\":\"browse_v2\",\"repo\":\"/r\",\"url\":\"http://localhost/\"}}\n",
    );
    assert!(!ack.accepted, "an unknown request is refused");
    assert!(
        ack.reason
            .as_deref()
            .is_some_and(|r| r.contains("malformed request")),
        "refusal: {:?}",
        ack.reason
    );
    drop(owner);
}

#[test]
fn a_browse_request_with_no_app_running_says_so() {
    let dir = profile();
    let error = crate::browser::ask_app_to_browse(dir.path(), "/repo", "http://localhost:5173/")
        .expect_err("nobody owns this profile");
    let said = if cfg!(target_os = "macos") {
        "not running"
    } else {
        crate::browser::UNSUPPORTED
    };
    assert!(error.contains(said), "{error}");
}

#[test]
fn frames_are_bounded_terminated_and_utf8() {
    let read = |bytes: &[u8]| read_frame(&mut std::io::Cursor::new(bytes.to_vec()));
    assert_eq!(read(b""), Ok(None));
    assert_eq!(read(b"{}\n"), Ok(Some("{}".into())));
    assert!(read(b"{}").is_err(), "an unterminated frame was accepted");
    assert!(
        read(b"\xff\xfe\n").is_err(),
        "a non-UTF-8 frame was accepted"
    );
    let mut huge = vec![b'a'; MAX_FRAME + 10];
    huge.push(b'\n');
    assert!(read(&huge).is_err(), "an oversized frame was accepted");
    let mut exact = vec![b'a'; MAX_FRAME];
    exact.push(b'\n');
    assert!(read(&exact).is_ok(), "a frame at the limit was refused");
}

#[test]
fn only_this_user_may_hand_the_owner_work() {
    assert!(peer_allowed(Some(501), 501));
    assert!(!peer_allowed(Some(0), 501));
    assert!(!peer_allowed(Some(502), 501));
    assert!(!peer_allowed(None, 501), "an unreadable peer was admitted");
}

// ---------------------------------------------------------------------------
// Claim, in process
// ---------------------------------------------------------------------------

#[test]
fn the_first_launch_owns_and_the_next_one_forwards() {
    let dir = profile();
    let owner = primary(dir.path());
    let received = recorder(&owner);
    let launch = secondary(dir.path());
    assert_eq!(launch.owner_pid(), std::process::id());
    launch.forward(&Request::Reveal).expect("forward");
    assert_eq!(
        received.recv_timeout(Duration::from_secs(5)),
        Ok(Request::Reveal)
    );
    let mode = |path: PathBuf| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode(dir.path().join(SOCKET_FILE)),
        0o600,
        "mailbox is reachable by other users"
    );
    assert_eq!(
        mode(dir.path().to_path_buf()),
        0o700,
        "profile is open to other users"
    );
    assert_eq!(
        read_pid(&dir.path().join(LOCK_FILE)),
        Some(std::process::id())
    );
}

#[test]
fn requests_before_the_window_exists_are_queued_in_order_and_bounded() {
    let dir = profile();
    let owner = primary(dir.path());
    for n in 0..MAX_QUEUED {
        secondary(dir.path())
            .forward(&Request::Open {
                paths: vec![format!("/r{n}")],
            })
            .expect("queued");
    }
    let overflow = secondary(dir.path()).forward(&Request::Reveal);
    assert!(overflow.is_err(), "the startup queue is unbounded");
    let received = recorder(&owner);
    for n in 0..MAX_QUEUED {
        assert_eq!(
            received.recv_timeout(Duration::from_secs(1)),
            Ok(Request::Open {
                paths: vec![format!("/r{n}")]
            })
        );
    }
    secondary(dir.path())
        .forward(&Request::Reveal)
        .expect("after attach");
    assert_eq!(
        received.recv_timeout(Duration::from_secs(5)),
        Ok(Request::Reveal)
    );
}

#[test]
fn malformed_frames_are_refused_and_the_owner_keeps_answering() {
    let dir = profile();
    let owner = primary(dir.path());
    let received = recorder(&owner);
    let refused: &[&[u8]] = &[
        b"not json\n",
        b"{\"v\":2,\"request\":{\"kind\":\"reveal\"}}\n",
        b"{\"v\":1,\"request\":{\"kind\":\"reveal\"},\"extra\":1}\n",
        b"{\"v\":1,\"request\":{\"kind\":\"launch_missiles\"}}\n",
        b"{\"v\":1,\"request\":{\"kind\":\"open\",\"paths\":[\"relative\"]}}\n",
        b"{\"v\":1,\"request\":{\"kind\":\"notification\",\"id\":\"\",\"snooze\":false}}\n",
        b"{\"v\":1,\"request\":{\"kind\":\"agent_session_meta\",\"terminal_id\":\"term-1\",\"agent\":\"claude\",\"conversation_id\":\"6f0a6d1e-1111-4222-8333-444455556666\",\"resume_argv\":[\"claude\",\"--resume\"]}}\n",
    ];
    for line in refused {
        let (mut stream, mut reader) = raw(dir.path());
        let ack = ack_of(&mut stream, &mut reader, line);
        assert!(!ack.accepted, "accepted {}", String::from_utf8_lossy(line));
        assert!(ack.reason.is_some());
    }
    // Oversized: refused or cut off, never acted on.
    let (mut stream, mut reader) = raw(dir.path());
    let mut huge = vec![b'x'; MAX_FRAME * 2];
    huge.push(b'\n');
    let _ = stream.write_all(&huge);
    if let Ok(Some(line)) = read_frame(&mut reader) {
        let ack: Ack = serde_json::from_str(&line).unwrap();
        assert!(!ack.accepted);
    }
    assert!(
        received.try_recv().is_err(),
        "a refused frame reached the app"
    );
    secondary(dir.path())
        .forward(&Request::Reveal)
        .expect("still answering");
    assert_eq!(
        received.recv_timeout(Duration::from_secs(5)),
        Ok(Request::Reveal)
    );
}

/// An owner that greets and then records what it was sent.
fn listening_fake(dir: &Path) -> (File, std::thread::JoinHandle<Vec<u8>>) {
    let paths = Paths::in_dir(dir);
    let held = open_lock(&paths.lock).unwrap();
    assert!(try_lock(&held).unwrap());
    let listener =
        crate::procguard::with_inheritance_lock(|| UnixListener::bind(&paths.socket)).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        // The client under test may refuse its request and hang up before this
        // thread has run: macOS then answers `setsockopt` with EINVAL and the
        // greeting write with EPIPE. Both mean "the peer left", which is what
        // is recorded below as nothing sent; neither is a failure of the fake.
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = stream.write_all(b"{\"v\":1,\"pid\":7}\n");
        let mut sent = Vec::new();
        let _ = stream.read_to_end(&mut sent);
        sent
    });
    (held, server)
}

/// The race `a_launch_never_sends_what_the_owner_would_refuse` lost 1 run in
/// 100 under load: a client that hangs up before the fake owner's thread has
/// run. Forced here by hanging up before the owner is ever scheduled.
#[test]
fn the_fake_owner_survives_a_client_that_hung_up_first() {
    for _ in 0..50 {
        let dir = profile();
        let (_held, server) = listening_fake(dir.path());
        drop(UnixStream::connect(dir.path().join(SOCKET_FILE)).expect("connect"));
        assert!(
            server
                .join()
                .expect("the fake owner must not panic")
                .is_empty(),
            "a client that sent nothing was recorded as sending"
        );
    }
}

#[test]
fn a_launch_never_sends_what_the_owner_would_refuse() {
    let invalid = [
        Request::Open {
            paths: vec!["relative".into()],
        },
        Request::Notification {
            id: String::new(),
            snooze: false,
        },
    ];
    for request in invalid {
        let dir = profile();
        let (_held, server) = listening_fake(dir.path());
        assert!(
            secondary(dir.path()).forward(&request).is_err(),
            "{request:?}"
        );
        assert!(server.join().unwrap().is_empty(), "sent {request:?} anyway");
    }
}

#[test]
fn the_largest_valid_request_fits_in_one_frame() {
    // Every path at its limit, every byte one JSON spells as six.
    let path = format!("/{}", "\u{1}".repeat(MAX_PATH_BYTES - 1));
    let request = Request::Open {
        paths: vec![path; MAX_PATHS],
    };
    assert_eq!(request.validate(), Ok(()));
    let dir = profile();
    let owner = primary(dir.path());
    let received = recorder(&owner);
    secondary(dir.path())
        .forward(&request)
        .expect("largest valid request");
    assert_eq!(received.recv_timeout(Duration::from_secs(5)), Ok(request));
}

#[test]
fn a_liveness_probe_that_sends_nothing_is_harmless() {
    let dir = profile();
    let owner = primary(dir.path());
    let received = recorder(&owner);
    for _ in 0..20 {
        drop(raw(dir.path()));
    }
    secondary(dir.path())
        .forward(&Request::Reveal)
        .expect("forward");
    assert_eq!(
        received.recv_timeout(Duration::from_secs(5)),
        Ok(Request::Reveal)
    );
    assert!(received.try_recv().is_err());
}

// ---------------------------------------------------------------------------
// How a conversation that ended early is classified (and so logged)
// ---------------------------------------------------------------------------

/// Runs one conversation over a socket pair: `peer` is the client end, handed
/// to the closure and dropped when it returns, then the owner answers it.
fn converse(peer: impl FnOnce(&mut UnixStream)) -> (Result<(), Ended>, Shared) {
    let (mut server, mut client) = UnixStream::pair().expect("socket pair");
    peer(&mut client);
    drop(client);
    // SAFETY: `getuid` has no preconditions.
    let shared = Shared::new(unsafe { libc::getuid() });
    (answer(&mut server, &shared), shared)
}

#[test]
fn a_peer_that_leaves_before_it_is_greeted_is_a_probe_logged_at_debug() {
    // What a hook's liveness check does: connect, close, never read or write.
    // The owner's greeting then meets a closed socket (EPIPE, or on macOS an
    // EINVAL setting the socket up) — 3,280 `warn` lines in the installed log.
    let (outcome, _) = converse(|_| {});
    let Err(ended) = outcome else {
        panic!("a peer that left cannot have been served")
    };
    assert!(matches!(ended, Ended::Probe(_)), "{ended:?}");
    let (level, line) = ended.log_line();
    assert_eq!(level, log::Level::Debug, "{line}");
}

#[test]
fn a_failed_greeting_is_a_probe_only_when_the_peer_is_gone_and_sent_nothing() {
    // The 3,033 installed-log lines: the greeting write failed with EPIPE. The
    // classifier is the same whichever step failed first, so it is checked on
    // its own against each state the peer can be in.
    let epipe = || "write: Broken pipe (os error 32)".to_string();

    let (server, client) = UnixStream::pair().unwrap();
    drop(client);
    assert_eq!(
        Ended::before_first_frame(&server, epipe()),
        Ended::Probe(epipe()),
        "gone, and it never wrote"
    );

    let (server, _held) = UnixStream::pair().unwrap();
    assert_eq!(
        Ended::before_first_frame(&server, epipe()),
        Ended::Refused(epipe()),
        "still connected: the failure is not explained by a probe leaving"
    );

    let (server, mut client) = UnixStream::pair().unwrap();
    client.write_all(b"{\"v\":1").unwrap();
    drop(client);
    assert_eq!(
        Ended::before_first_frame(&server, epipe()),
        Ended::Refused(epipe()),
        "gone, but it had started to say something"
    );
}

#[test]
fn a_peer_that_leaves_after_the_greeting_without_a_frame_ends_quietly() {
    let (mut server, client) = UnixStream::pair().unwrap();
    // SAFETY: `getuid` has no preconditions.
    let shared = Shared::new(unsafe { libc::getuid() });
    let reader = std::thread::spawn(move || {
        let mut greeting = BufReader::new(client);
        read_frame(&mut greeting).unwrap().expect("greeting");
    });
    // The client closes after reading the greeting: end of file, not an error.
    let outcome = answer(&mut server, &shared);
    reader.join().unwrap();
    assert_eq!(outcome, Ok(()));
}

#[test]
fn a_peer_that_sent_part_of_a_frame_is_refused_at_warn() {
    // Hello reaches the peer, which answers with half a request and goes.
    let (mut server, client) = UnixStream::pair().unwrap();
    // SAFETY: `getuid` has no preconditions.
    let shared = Shared::new(unsafe { libc::getuid() });
    let peer = std::thread::spawn(move || {
        let mut writer = client.try_clone().unwrap();
        let mut greeting = BufReader::new(client);
        read_frame(&mut greeting).unwrap().expect("greeting");
        writer
            .write_all(b"{\"v\":1,\"request\":{\"op\":\"reve")
            .unwrap();
    });
    let outcome = answer(&mut server, &shared);
    peer.join().unwrap();
    let Err(ended) = outcome else {
        panic!("half a frame cannot be served")
    };
    assert!(matches!(ended, Ended::Refused(_)), "{ended:?}");
    let (level, line) = ended.log_line();
    assert_eq!(level, log::Level::Warn);
    assert!(line.contains("refused a launch"), "{line}");
    assert!(line.contains("newline"), "{line}");
}

#[test]
fn a_peer_that_sent_bytes_and_left_before_the_greeting_is_still_refused() {
    // The greeting fails with the same EPIPE a probe causes, but this peer
    // asked for something: that it left is not a reason to stop saying so.
    let (outcome, _) = converse(|peer| {
        peer.write_all(b"{\"v\":1,\"request\":{\"op\":\"revea")
            .unwrap();
    });
    let Err(ended) = outcome else {
        panic!("a peer that left cannot have been served")
    };
    assert!(matches!(ended, Ended::Refused(_)), "{ended:?}");
    assert_eq!(ended.log_line().0, log::Level::Warn);
}

#[test]
fn a_broken_pipe_while_answering_a_real_request_is_refused_at_warn() {
    // A complete, valid request whose answer cannot be delivered: the greeting
    // reaches the peer, the request arrives whole, and the ack write is the
    // EPIPE. That is after the first frame, so not a probe.
    //
    // The EPIPE is made on the server's own socket (its write half shut down
    // while the answer is held back), not by the peer leaving. On macOS only a
    // full `close` of the peer's end gives the other side EPIPE (`shutdown` of
    // either half does not, verified), and a full close is not in the test's
    // hands: a concurrent test that forks holds a copy of the peer's
    // descriptor until its child execs, so the peer had "left" and the write
    // still succeeded, which is the failure this test showed in parallel runs.
    // Holding the inbox lock, which `admit` takes right before the ack, orders
    // the shutdown before the write.
    let (mut server, client) = UnixStream::pair().unwrap();
    // SAFETY: `getuid` has no preconditions.
    let shared = Shared::new(unsafe { libc::getuid() });
    let line = serde_json::to_string(&Envelope {
        v: PROTOCOL,
        request: Request::Reveal,
    })
    .unwrap();
    let control = server.try_clone().unwrap();
    let held = shared.inbox.lock().unwrap();
    let outcome = std::thread::scope(|scope| {
        let served = scope.spawn(|| answer(&mut server, &shared));
        let mut writer = client.try_clone().unwrap();
        let mut reader = BufReader::new(client);
        read_frame(&mut reader).unwrap().expect("greeting");
        writer.write_all(format!("{line}\n").as_bytes()).unwrap();
        control.shutdown(std::net::Shutdown::Write).unwrap();
        drop(held);
        served.join().unwrap()
    });
    let Err(ended) = outcome else {
        panic!("an unanswerable request is not a served one")
    };
    assert!(
        matches!(&ended, Ended::Refused(reason) if reason.starts_with("write:")),
        "{ended:?}"
    );
    assert_eq!(ended.log_line().0, log::Level::Warn);
}

/// Adversarial review of W5-L3: the pre-lane shape of the broken-pipe test,
/// where the PEER fully leaves (every descriptor of its end closes) after
/// sending a whole frame. `peer_hung_up_silently` reads true for such a peer,
/// so an ack failure routed through `Ended::before_first_frame` would be
/// logged as a probe. The lane's rewritten test keeps the peer connected, so
/// that recv answers `EAGAIN` and the same misrouting still reads as Refused.
/// It waits for the hang-up before the ack, so a forking test's copy of the
/// peer's descriptor cannot make it flaky; it is the only shape that catches
/// routing `answer`'s ack write through
/// `Ended::before_first_frame` (shown: the rewritten test passes under it).
#[test]
fn a_full_frame_from_a_peer_that_then_left_is_refused_not_probed() {
    let (mut server, client) = UnixStream::pair().unwrap();
    // SAFETY: `getuid` has no preconditions.
    let shared = Shared::new(unsafe { libc::getuid() });
    let line = serde_json::to_string(&Envelope {
        v: PROTOCOL,
        request: Request::Reveal,
    })
    .unwrap();
    // The ack is held back (the inbox lock `admit` takes just before it) until
    // the server's socket reports the hang-up. Joining the peer thread is not
    // enough: a concurrent test that forks holds a copy of the peer's
    // descriptor until its child execs, so the peer has "left" while the socket
    // is still open and the ack write succeeds. POLLHUP is the kernel saying
    // every copy is gone, and it is waited for, bounded.
    let control = server.try_clone().unwrap();
    let held = shared.inbox.lock().unwrap();
    let outcome = std::thread::scope(|scope| {
        let served = scope.spawn(|| answer(&mut server, &shared));
        let peer = scope.spawn(move || {
            let mut writer = client.try_clone().unwrap();
            let mut reader = BufReader::new(client.try_clone().unwrap());
            read_frame(&mut reader).unwrap().expect("greeting");
            client.shutdown(std::net::Shutdown::Read).unwrap();
            writer.write_all(format!("{line}\n").as_bytes()).unwrap();
        });
        peer.join().unwrap();
        let until = std::time::Instant::now()
            + crate::test_support::coverage_relaxed(Duration::from_secs(30));
        loop {
            let mut watched = libc::pollfd {
                fd: std::os::fd::AsRawFd::as_raw_fd(&control),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one initialised `pollfd` for a descriptor `control` owns.
            unsafe { libc::poll(&mut watched, 1, 10) };
            if watched.revents & libc::POLLHUP != 0 {
                break;
            }
            assert!(
                std::time::Instant::now() < until,
                "the peer's descriptors were never all closed, so it never hung up"
            );
        }
        drop(held);
        served.join().unwrap()
    });
    let Err(ended) = outcome else {
        panic!("an unanswerable request is not a served one")
    };
    assert!(
        matches!(&ended, Ended::Refused(reason) if reason.starts_with("write:")),
        "{ended:?}"
    );
    assert_eq!(ended.log_line().0, log::Level::Warn);
}

/// Waits, bounded, until every descriptor of the peer's end is closed: the
/// kernel's POLLHUP, which a forking test's copy of the descriptor would delay.
fn wait_for_hang_up(control: &UnixStream) {
    let until = std::time::Instant::now() + coverage_relaxed(Duration::from_secs(30));
    loop {
        let mut watched = libc::pollfd {
            fd: std::os::fd::AsRawFd::as_raw_fd(control),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one initialised `pollfd` for a descriptor `control` owns.
        unsafe { libc::poll(&mut watched, 1, 10) };
        if watched.revents & libc::POLLHUP != 0 {
            return;
        }
        assert!(
            std::time::Instant::now() < until,
            "the peer's descriptors were never all closed, so it never hung up"
        );
    }
}

#[test]
fn a_gate_asker_that_left_before_its_verdict_is_not_a_refused_launch() {
    // The 13 "instance mailbox refused a launch: write: Broken pipe" warnings
    // of one loaded session: an edit hook asks for a verdict, waits its 750 ms
    // (`GATE_APP_DEADLINE`), judges the command itself and leaves. The owner's
    // late verdict then meets a closed socket. Nothing was refused and no launch
    // was involved; what is worth keeping is which answer was late, and by how
    // much.
    let (mut server, client) = UnixStream::pair().unwrap();
    // SAFETY: `getuid` has no preconditions.
    let shared = Shared::new(unsafe { libc::getuid() });
    let control = server.try_clone().unwrap();
    *shared.gate.lock().unwrap() = Some(Arc::new(move |_cwd: &str, _command: &str| {
        wait_for_hang_up(&control);
        Ok(serde_json::json!({ "decision": "allow" }))
    }));
    let line = serde_json::to_string(&Envelope {
        v: PROTOCOL,
        request: Request::GateCommand {
            id: "g1".into(),
            cwd: "/".into(),
            command: "ls".into(),
        },
    })
    .unwrap();
    let outcome = std::thread::scope(|scope| {
        let served = scope.spawn(|| answer(&mut server, &shared));
        let mut writer = client.try_clone().unwrap();
        let mut reader = BufReader::new(client);
        read_frame(&mut reader).unwrap().expect("greeting");
        writer.write_all(format!("{line}\n").as_bytes()).unwrap();
        drop(writer);
        drop(reader);
        served.join().unwrap()
    });
    let Err(ended) = outcome else {
        panic!("an answer nobody was left to read was not delivered")
    };
    assert!(matches!(ended, Ended::Unheard(_)), "{ended:?}");
    let (level, line) = ended.log_line();
    assert_eq!(level, log::Level::Info, "{line}");
    assert!(!line.contains("refused a launch"), "{line}");
    assert!(line.contains("the gate"), "names what was asked: {line}");
    assert!(
        line.contains(" ms"),
        "says how long the answer took: {line}"
    );
}

#[test]
fn an_undelivered_answer_stays_loud_unless_the_ask_was_read_only_and_its_asker_left() {
    let epipe = || "write: Broken pipe (os error 32)".to_string();
    let started = std::time::Instant::now();

    // A delivery, orchestration or op record has already acted when its ack
    // cannot be written: the asker does not know it happened.
    let (server, client) = UnixStream::pair().unwrap();
    drop(client);
    let ended = Ended::after_ask(&server, "the agent delivery", false, started, epipe());
    assert!(matches!(ended, Ended::Refused(_)), "{ended:?}");
    let (level, line) = ended.log_line();
    assert_eq!(level, log::Level::Warn);
    assert!(line.contains("the agent delivery"), "{line}");

    // A read-only ask whose asker is still connected: the failure is not
    // explained by its leaving.
    let (server, _held) = UnixStream::pair().unwrap();
    let ended = Ended::after_ask(&server, "the collision scan", true, started, epipe());
    assert!(matches!(ended, Ended::Refused(_)), "{ended:?}");
    assert_eq!(ended.log_line().0, log::Level::Warn);

    // A read-only ask whose asker is gone fell back on its own deadline.
    let (server, client) = UnixStream::pair().unwrap();
    drop(client);
    let ended = Ended::after_ask(&server, "the insights read", true, started, epipe());
    assert!(matches!(ended, Ended::Unheard(_)), "{ended:?}");
    assert_eq!(ended.log_line().0, log::Level::Info);
}

#[test]
fn an_op_record_asker_that_gave_up_is_not_a_refused_launch() {
    // The installed log's "instance mailbox refused a launch: write: Broken
    // pipe" lines carry no "ms after asking", so they are not an asked read:
    // they are the op log. A git write's hook waits `OP_RECORD_DEADLINE`, lets
    // the write run and leaves; the snapshot's ack then meets a closed socket.
    // Nothing was refused and no launch was involved.
    let (mut server, client) = UnixStream::pair().unwrap();
    // SAFETY: `getuid` has no preconditions.
    let shared = Shared::new(unsafe { libc::getuid() });
    let control = server.try_clone().unwrap();
    *shared.op_record.lock().unwrap() = Some(Arc::new(move |_, _| {
        wait_for_hang_up(&control);
        Ok(serde_json::json!({ "snapshotted": true }))
    }));
    let line = serde_json::to_string(&Envelope {
        v: PROTOCOL,
        request: op_request("op-gone"),
    })
    .unwrap();
    let outcome = std::thread::scope(|scope| {
        let served = scope.spawn(|| answer(&mut server, &shared));
        let mut writer = client.try_clone().unwrap();
        let mut reader = BufReader::new(client);
        read_frame(&mut reader).unwrap().expect("greeting");
        writer.write_all(format!("{line}\n").as_bytes()).unwrap();
        drop(writer);
        drop(reader);
        served.join().unwrap()
    });
    let Err(ended) = outcome else {
        panic!("an answer nobody was left to read was not delivered")
    };
    let (level, line) = ended.log_line();
    assert_eq!(level, log::Level::Info, "{line}");
    assert!(matches!(ended, Ended::Unheard(_)), "{ended:?}");
    assert!(!line.contains("refused a launch"), "{line}");
    assert!(line.contains("the op log"), "names what was asked: {line}");
    assert!(line.contains(" ms"), "says how long it took: {line}");
}

/// A pair whose client end is gone, waited for until the server's socket says
/// so. The ask is then abandoned before the owner so much as looks at it, which
/// is the state a handler reaches after queueing behind a busy pool.
fn abandoned_pair() -> (UnixStream, Shared) {
    let (server, client) = UnixStream::pair().unwrap();
    let control = server.try_clone().unwrap();
    drop(client);
    wait_for_hang_up(&control);
    // SAFETY: `getuid` has no preconditions.
    (server, Shared::new(unsafe { libc::getuid() }))
}

#[test]
fn a_read_only_ask_whose_asker_hung_up_before_its_verdict_is_not_computed() {
    // The asker of a gate, a scan or an insights read gives up after a few
    // seconds and works the answer out itself, so an owner that computes it
    // anyway does the work twice and feeds the git spawn budget for nothing.
    let calls = Arc::new(AtomicUsize::new(0));
    let reply = || Ok(serde_json::json!({ "decision": "allow" }));

    let (mut server, shared) = abandoned_pair();
    let seen = Arc::clone(&calls);
    *shared.gate.lock().unwrap() = Some(Arc::new(move |_: &str, _: &str| {
        seen.fetch_add(1, Ordering::SeqCst);
        reply()
    }));
    let gate = answer_gate(&mut server, &shared, "g1", "/", "ls");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "the gate verdict was computed"
    );
    assert!(gate.is_err(), "nothing was answered: {gate:?}");

    let (mut server, shared) = abandoned_pair();
    let seen = Arc::clone(&calls);
    *shared.collision.lock().unwrap() = Some(Arc::new(move |_: &str, _: &str| {
        seen.fetch_add(1, Ordering::SeqCst);
        reply()
    }));
    let scan = answer_scan(&mut server, &shared, "s1", "/", "a");
    assert_eq!(calls.load(Ordering::SeqCst), 0, "the collision scan ran");
    assert!(scan.is_err(), "nothing was answered: {scan:?}");

    let (mut server, shared) = abandoned_pair();
    let seen = Arc::clone(&calls);
    *shared.insights.lock().unwrap() = Some(Arc::new(move |_: &str| {
        seen.fetch_add(1, Ordering::SeqCst);
        reply()
    }));
    let insights = answer_insights(&mut server, &shared, "i1", "/");
    assert_eq!(calls.load(Ordering::SeqCst), 0, "the insights read ran");
    let reason = insights.expect_err("nothing was answered");

    // Logged once, at INFO, as the asker leaving, with the same shape as the
    // line a late answer gets.
    let ended = Ended::after_ask(&server, "the insights read", true, Instant::now(), reason);
    let (level, line) = ended.log_line();
    assert!(matches!(ended, Ended::Unheard(_)), "{line}");
    assert_eq!(level, log::Level::Info, "{line}");
    assert!(line.contains("no answer was worked out"), "{line}");
}

/// What a gate sink that works through several git stages saw, for the tests of
/// an asker that leaves while its verdict is being computed.
struct Stages {
    /// Git children started while the asker was still connected.
    before: Vec<String>,
    /// Git children started after the asker hung up.
    after: Vec<String>,
    /// Stages that came back as a cancellation rather than an answer.
    cancelled: usize,
    /// How the first stage, run while the asker was connected, ended.
    first: Result<String, String>,
}

impl Default for Stages {
    fn default() -> Self {
        Self {
            before: Vec::new(),
            after: Vec::new(),
            cancelled: 0,
            first: Ok(String::new()),
        }
    }
}

/// One git stage of a verdict, recorded in `into` with the children it spawned.
fn git_stage(repo: &std::path::Path, into: &mut Vec<String>) -> Result<String, String> {
    let (outcome, spawned) = crate::engine::process::spawn_labels_during(|| {
        crate::engine::git_cli::git_text(repo, &["status", "--porcelain"])
    });
    into.extend(spawned);
    outcome.map_err(|error| error.message().to_string())
}

/// A gate sink that spawns one git stage, holds the computation open on
/// `started` until its asker has hung up and the owner has noticed, then goes
/// on with `later` more stages. The owner's notice is the cancel flag the
/// computation runs under; a computation that runs under none does not wait.
fn gate_in_stages(
    repo: std::path::PathBuf,
    started: Mutex<mpsc::Sender<()>>,
    gone: UnixStream,
    later: usize,
    seen: Arc<Mutex<Stages>>,
) -> GateSink {
    Arc::new(move |_: &str, _: &str| {
        let mut stages = Stages::default();
        stages.first = git_stage(&repo, &mut stages.before);
        // Whatever the first stage did, the test is waiting to hang up.
        started.lock().unwrap().send(()).unwrap();
        wait_for_hang_up(&gone);
        let _ = crate::test_support::env::wait_until(Duration::from_secs(30), || {
            !crate::engine::process::read_cancel::current().is_some_and(|flag| !flag.is_cancelled())
        });
        for _ in 0..later {
            if git_stage(&repo, &mut stages.after).is_err() {
                stages.cancelled += 1;
            }
        }
        *seen.lock().unwrap() = stages;
        Ok(serde_json::json!({ "decision": "allow" }))
    })
}

/// Asks a gate on a fresh connection and has the asker leave mid-computation:
/// it hangs up once the sink has started, then reports what the sink saw.
fn gate_asker_leaves_midway(later: usize) -> (Result<(), String>, Stages) {
    let repo = crate::test_support::git_repo();
    let (mut server, client) = UnixStream::pair().unwrap();
    // SAFETY: `getuid` has no preconditions.
    let shared = Shared::new(unsafe { libc::getuid() });
    let (started, running) = mpsc::channel();
    let seen = Arc::new(Mutex::new(Stages::default()));
    *shared.gate.lock().unwrap() = Some(gate_in_stages(
        repo.path().to_path_buf(),
        Mutex::new(started),
        server.try_clone().unwrap(),
        later,
        Arc::clone(&seen),
    ));
    let answered = std::thread::scope(|scope| {
        let served = scope.spawn(|| answer_gate(&mut server, &shared, "g-mid", "/", "ls"));
        running
            .recv_timeout(coverage_relaxed(Duration::from_secs(60)))
            .expect("the verdict never started");
        drop(client);
        served.join().unwrap()
    });
    let stages = std::mem::take(&mut *seen.lock().unwrap());
    (answered, stages)
}

#[test]
fn an_asker_that_leaves_while_its_verdict_is_computed_costs_no_further_git_spawn() {
    // The card's remainder: an asker gone before the verdict is skipped, but one
    // that left a few seconds in still paid for the whole computation.
    let (answered, stages) = gate_asker_leaves_midway(4);
    assert_eq!(
        stages.before.len(),
        1,
        "a connected asker's verdict spawns ({:?}): {:?}",
        stages.first,
        stages.before
    );
    assert!(
        stages.after.is_empty(),
        "git children started for an asker that had hung up: {:?}",
        stages.after
    );
    assert!(stages.first.is_ok(), "{:?}", stages.first);
    assert_eq!(stages.cancelled, 4, "every later stage came back cancelled");
    assert!(answered.is_err(), "nothing was answered: {answered:?}");
}

#[test]
fn an_asker_that_left_midway_is_logged_as_leaving_not_as_a_refusal() {
    let (answered, _) = gate_asker_leaves_midway(1);
    let reason = answered.expect_err("nothing was answered");
    let (server, client) = UnixStream::pair().unwrap();
    drop(client);
    wait_for_hang_up(&server.try_clone().unwrap());
    let ended = Ended::after_ask(&server, "the gate", true, Instant::now(), reason);
    assert!(matches!(ended, Ended::Unheard(_)), "{ended:?}");
}

#[test]
fn a_cancelled_computation_does_not_leave_its_flag_on_the_handler_thread() {
    let (_, _) = gate_asker_leaves_midway(1);
    assert!(
        crate::engine::process::read_cancel::current().is_none(),
        "this thread served no ask, and the scope of one must not outlive it"
    );
    // The handler thread of a pool is reused: a gate that follows an abandoned
    // one on the same thread starts with a live flag.
    let (mut server, client) = UnixStream::pair().unwrap();
    // SAFETY: `getuid` has no preconditions.
    let shared = Shared::new(unsafe { libc::getuid() });
    let live = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&live);
    *shared.gate.lock().unwrap() = Some(Arc::new(move |_: &str, _: &str| {
        let flag =
            crate::engine::process::read_cancel::current().expect("an abandonable ask has a flag");
        if !flag.is_cancelled() {
            seen.fetch_add(1, Ordering::SeqCst);
        }
        Ok(serde_json::json!({ "decision": "allow" }))
    }));
    answer_gate(&mut server, &shared, "g-next", "/", "ls").expect("answered");
    drop(client);
    assert_eq!(live.load(Ordering::SeqCst), 1);
}

#[test]
fn a_verdict_whose_asker_stays_is_computed_in_full_and_delivered() {
    let repo = crate::test_support::git_repo();
    let (mut server, client) = UnixStream::pair().unwrap();
    // SAFETY: `getuid` has no preconditions.
    let shared = Shared::new(unsafe { libc::getuid() });
    let path = repo.path().to_path_buf();
    let spawned = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&spawned);
    // The watch counts each look at the socket; the sink does not finish until
    // it has looked a few times while the asker stays.
    let looks = Arc::new(AtomicUsize::new(0));
    ASKER_WATCH_LOOKS.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&looks)));
    let looked = Arc::clone(&looks);
    *shared.gate.lock().unwrap() = Some(Arc::new(move |_: &str, _: &str| {
        let mut into = Vec::new();
        for _ in 0..3 {
            git_stage(&path, &mut into)?;
        }
        assert!(
            crate::test_support::env::wait_until(Duration::from_secs(10), || {
                looked.load(Ordering::Acquire) >= 3
            }),
            "the asker watch never looked three times while the asker stayed"
        );
        record.lock().unwrap().extend(into);
        Ok(serde_json::json!({ "decision": "allow" }))
    }));
    answer_gate(&mut server, &shared, "g-stay", "/", "ls").expect("answered");
    ASKER_WATCH_LOOKS.with(|slot| *slot.borrow_mut() = None);
    let mut reader = BufReader::new(client);
    let ack: Ack = serde_json::from_str(&read_frame(&mut reader).unwrap().expect("ack")).unwrap();
    assert!(ack.accepted, "{:?}", ack.reason);
    assert_eq!(ack.reply.unwrap()["decision"], "allow");
    assert_eq!(spawned.lock().unwrap().len(), 3);
}

#[test]
fn an_asker_that_hangs_up_as_the_verdict_completes_ends_cleanly_either_way() {
    // The hang-up and the completion race. Whichever wins, the handler returns,
    // its watch ends with it, and nothing is delivered to a closed socket as if
    // it had been heard: a verdict is either written or the ask ends as left.
    for round in 0..20 {
        let (mut server, client) = UnixStream::pair().unwrap();
        // SAFETY: `getuid` has no preconditions.
        let shared = Shared::new(unsafe { libc::getuid() });
        let go = Arc::new(std::sync::Barrier::new(2));
        let at = Arc::clone(&go);
        *shared.gate.lock().unwrap() = Some(Arc::new(move |_: &str, _: &str| {
            at.wait();
            Ok(serde_json::json!({ "decision": "allow" }))
        }));
        let answered = std::thread::scope(|scope| {
            let served = scope.spawn(|| answer_gate(&mut server, &shared, "g-edge", "/", "ls"));
            go.wait();
            if round % 2 == 0 {
                std::thread::yield_now();
            }
            drop(client);
            served.join().unwrap()
        });
        if let Err(reason) = answered {
            let ended = Ended::after_ask(&server, "the gate", true, Instant::now(), reason);
            assert!(
                matches!(ended, Ended::Unheard(_) | Ended::Refused(_)),
                "{ended:?}"
            );
        }
        assert!(crate::engine::process::read_cancel::current().is_none());
    }
}

#[test]
fn an_ask_that_acts_runs_under_no_cancel_flag_even_when_its_asker_leaves() {
    // An op record's work is for the world, not the asker: nothing may stop its
    // git children because the asker gave up.
    let (mut server, client) = UnixStream::pair().unwrap();
    // SAFETY: `getuid` has no preconditions.
    let shared = Shared::new(unsafe { libc::getuid() });
    let flagged = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&flagged);
    let control = server.try_clone().unwrap();
    *shared.op_record.lock().unwrap() = Some(Arc::new(move |_, _| {
        wait_for_hang_up(&control);
        std::thread::sleep(Duration::from_millis(100));
        if crate::engine::process::read_cancel::current().is_some() {
            seen.fetch_add(1, Ordering::SeqCst);
        }
        Ok(serde_json::json!({ "snapshotted": true }))
    }));
    std::thread::scope(|scope| {
        let served = scope.spawn(|| {
            answer_op_record(
                &mut server,
                &shared,
                "op-flag",
                &op_request("op-flag"),
                Instant::now(),
            )
        });
        drop(client);
        let _ = served.join().unwrap();
    });
    assert_eq!(flagged.load(Ordering::SeqCst), 0);
}

#[test]
fn many_askers_leaving_midway_each_stop_and_the_ones_that_stay_are_answered() {
    let results: Vec<(bool, Result<(), String>, Stages)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|n| {
                scope.spawn(move || {
                    if n % 2 == 0 {
                        let (answered, stages) = gate_asker_leaves_midway(3);
                        (true, answered, stages)
                    } else {
                        let repo = crate::test_support::git_repo();
                        let (mut server, client) = UnixStream::pair().unwrap();
                        // SAFETY: `getuid` has no preconditions.
                        let shared = Shared::new(unsafe { libc::getuid() });
                        let path = repo.path().to_path_buf();
                        *shared.gate.lock().unwrap() = Some(Arc::new(move |_: &str, _: &str| {
                            git_stage(&path, &mut Vec::new())?;
                            Ok(serde_json::json!({ "decision": "allow" }))
                        }));
                        let answered = answer_gate(&mut server, &shared, "g-many", "/", "ls");
                        drop(client);
                        (false, answered, Stages::default())
                    }
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    for (left, answered, stages) in results {
        if left {
            assert!(
                stages.after.is_empty(),
                "spawned after hang-up: {:?}",
                stages.after
            );
            assert!(answered.is_err());
        } else {
            answered.expect("an asker that stayed is answered");
        }
    }
}

#[test]
fn an_ask_that_acts_is_still_carried_out_when_its_asker_hung_up() {
    // A delivery or an op record does its work for the world, not for the
    // asker: skipping it because nobody is left to hear the ack would lose it.
    let (mut server, shared) = abandoned_pair();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    *shared.op_record.lock().unwrap() = Some(Arc::new(move |_, _| {
        seen.fetch_add(1, Ordering::SeqCst);
        Ok(serde_json::json!({ "snapshotted": true }))
    }));
    let _ = answer_op_record(
        &mut server,
        &shared,
        "op-1",
        &op_request("op-1"),
        Instant::now(),
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1, "the op record was skipped");
}

#[test]
fn a_read_only_ask_whose_asker_is_still_connected_is_answered_as_before() {
    let (mut server, client) = UnixStream::pair().unwrap();
    // SAFETY: `getuid` has no preconditions.
    let shared = Shared::new(unsafe { libc::getuid() });
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    *shared.gate.lock().unwrap() = Some(Arc::new(move |_: &str, command: &str| {
        seen.fetch_add(1, Ordering::SeqCst);
        Ok(serde_json::json!({ "decision": "allow", "command": command }))
    }));
    answer_gate(&mut server, &shared, "g2", "/", "ls").expect("answered");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let mut reader = BufReader::new(client);
    let ack: Ack = serde_json::from_str(&read_frame(&mut reader).unwrap().expect("ack")).unwrap();
    assert!(ack.accepted, "{:?}", ack.reason);
    assert_eq!(ack.id.as_deref(), Some("g2"));
    assert_eq!(ack.reply.unwrap()["command"], "ls");
}

#[test]
fn a_write_error_says_its_peer_left_only_for_the_errors_a_departed_peer_causes() {
    let os = |code: i32| {
        format!(
            "write: {} (os error {code})",
            std::io::Error::from_raw_os_error(code)
        )
    };
    for code in [libc::EPIPE, libc::ECONNRESET, libc::ENOTCONN] {
        assert!(write_says_peer_left(&os(code)), "{}", os(code));
    }
    // A timeout is a peer that is still there and slow; a full disk or a
    // permission error is ours. Both stay refusals.
    for code in [libc::EAGAIN, libc::ETIMEDOUT, libc::EACCES, libc::ENOSPC] {
        assert!(!write_says_peer_left(&os(code)), "{}", os(code));
    }
    assert!(!write_says_peer_left("the op log is not attached"));
    assert!(!write_says_peer_left("write: Broken pipe"));
}

#[test]
fn a_valid_frame_is_handled_and_logs_nothing() {
    let (mut server, client) = UnixStream::pair().unwrap();
    // SAFETY: `getuid` has no preconditions.
    let shared = Shared::new(unsafe { libc::getuid() });
    let line = serde_json::to_string(&Envelope {
        v: PROTOCOL,
        request: Request::Reveal,
    })
    .unwrap();
    let peer = std::thread::spawn(move || {
        let mut writer = client.try_clone().unwrap();
        let mut reader = BufReader::new(client);
        read_frame(&mut reader).unwrap().expect("greeting");
        writer.write_all(format!("{line}\n").as_bytes()).unwrap();
        let ack: Ack =
            serde_json::from_str(&read_frame(&mut reader).unwrap().expect("ack")).unwrap();
        ack
    });
    let outcome = answer(&mut server, &shared);
    let ack = peer.join().unwrap();
    assert_eq!(outcome, Ok(()));
    assert!(ack.accepted, "ack: {:?}", ack.reason);
    assert_eq!(shared.inbox.lock().unwrap().queued.len(), 1);
}

#[test]
fn a_stranger_is_refused_at_warn_not_taken_for_a_probe() {
    // Held open: the peer is connected and silent, and it is not our user.
    let (mut server, _client) = UnixStream::pair().unwrap();
    // SAFETY: `getuid` has no preconditions.
    let own = unsafe { libc::getuid() };
    let shared = Shared::new(own.wrapping_add(1));
    let outcome = answer(&mut server, &shared);
    let Err(ended) = outcome else {
        panic!("another user's connection must not be served")
    };
    assert!(matches!(ended, Ended::Refused(_)), "{ended:?}");
    assert_eq!(ended.log_line().0, log::Level::Warn);
}

#[test]
fn senders_that_stall_cannot_starve_a_launch() {
    let dir = profile();
    let owner = primary(dir.path());
    let received = recorder(&owner);
    // Fill every handler with a connection that greets and then says nothing.
    let stalled: Vec<_> = (0..MAX_HANDLERS).map(|_| raw(dir.path())).collect();
    let started = Instant::now();
    secondary(dir.path())
        .forward(&Request::Reveal)
        .expect("forward past stalled senders");
    let waited = started.elapsed();
    assert!(
        waited < coverage_relaxed(CLAIM_DEADLINE),
        "waited {waited:?}, past the claim deadline"
    );
    assert_eq!(
        received.recv_timeout(Duration::from_secs(5)),
        Ok(Request::Reveal)
    );
    drop(stalled);
}

#[test]
fn an_owner_that_never_answers_blocks_the_launch_instead_of_doubling() {
    let dir = profile();
    let paths = Paths::in_dir(dir.path());
    let mut held = open_lock(&paths.lock).unwrap();
    assert!(try_lock(&held).unwrap());
    write!(held, "4242").unwrap();
    let deadline = Duration::from_millis(400);
    let started = Instant::now();
    match claim(dir.path(), deadline) {
        Claim::Blocked { pid, .. } => assert_eq!(pid, Some(4242)),
        other => panic!("expected Blocked, got {}", describe(&other)),
    }
    let waited = started.elapsed();
    assert!(waited >= deadline, "gave up early: {waited:?}");
    assert!(
        waited < deadline + coverage_relaxed(Duration::from_secs(1)),
        "overran: {waited:?}"
    );
}

#[test]
fn an_owner_still_starting_is_waited_for() {
    let dir = profile();
    // As `claim` would: the mailbox is bound on the resolved path.
    let paths = Paths::in_dir(&dir.path().canonicalize().unwrap());
    let held = open_lock(&paths.lock).unwrap();
    assert!(try_lock(&held).unwrap());
    // Lock taken, mailbox not yet bound: the window an owner's startup has.
    let starter = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        Primary::start(held, paths)
    });
    let launch = secondary(dir.path());
    let owner = starter.join().unwrap();
    let received = recorder(&owner);
    launch.forward(&Request::Reveal).expect("forward");
    assert_eq!(
        received.recv_timeout(Duration::from_secs(5)),
        Ok(Request::Reveal)
    );
}

#[test]
fn a_launch_during_a_quit_becomes_the_next_owner() {
    let dir = profile();
    let owner = primary(dir.path());
    owner.shutdown();
    assert!(
        !dir.path().join(SOCKET_FILE).exists(),
        "quit left the mailbox up"
    );
    let leaving = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        drop(owner);
    });
    let next = primary_within(dir.path(), coverage_relaxed(Duration::from_secs(3)));
    leaving.join().unwrap();
    let received = recorder(&next);
    secondary(dir.path())
        .forward(&Request::Reveal)
        .expect("the new owner answers");
    assert_eq!(
        received.recv_timeout(Duration::from_secs(5)),
        Ok(Request::Reveal)
    );
}

fn primary_within(dir: &Path, deadline: Duration) -> Primary {
    match claim(dir, deadline) {
        Claim::Primary(primary) => primary,
        other => panic!(
            "expected to own {}, got {}",
            dir.display(),
            describe(&other)
        ),
    }
}

#[test]
fn a_quitting_owner_refuses_work_it_could_not_do() {
    let dir = profile();
    let owner = primary(dir.path());
    let _received = recorder(&owner);
    let launch = secondary(dir.path());
    owner.shutdown();
    assert!(
        launch.forward(&Request::Reveal).is_err(),
        "a quitting owner accepted work"
    );
}

#[test]
fn a_deleted_lock_file_does_not_crown_a_second_owner() {
    let dir = profile();
    let owner = primary(dir.path());
    let received = recorder(&owner);
    std::fs::remove_file(dir.path().join(LOCK_FILE)).unwrap();
    // This launch locks a brand-new file, so the lock alone says "yours". The
    // live mailbox must outrank it.
    secondary(dir.path())
        .forward(&Request::Reveal)
        .expect("forward");
    assert_eq!(
        received.recv_timeout(Duration::from_secs(5)),
        Ok(Request::Reveal)
    );
}

#[test]
fn an_owner_that_steps_down_leaves_no_mailbox_behind() {
    let dir = profile();
    let owner = primary(dir.path());
    assert!(dir.path().join(SOCKET_FILE).exists());
    drop(owner);
    assert!(
        !dir.path().join(SOCKET_FILE).exists(),
        "a dropped owner left its socket"
    );
    // And the profile is free for the next launch at once.
    drop(primary(dir.path()));
}

#[test]
fn a_file_squatting_on_the_mailbox_is_never_deleted() {
    let dir = profile();
    let squatter = dir.path().join(SOCKET_FILE);
    std::fs::write(&squatter, b"not ours").unwrap();
    let owner = match claim(dir.path(), Duration::from_millis(200)) {
        Claim::Primary(owner) => owner,
        other => panic!("expected Primary, got {}", describe(&other)),
    };
    let error = owner.mailbox_error().expect("bound over a regular file");
    assert!(error.contains("not a socket"), "{error}");
    drop(owner);
    assert_eq!(std::fs::read(&squatter).unwrap(), b"not ours");
}

#[test]
fn a_profile_reached_through_a_symlink_is_the_same_profile() {
    let base = profile();
    let real = base.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = base.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let owner = primary(&link);
    let received = recorder(&owner);
    // One launch names the profile through the link, the next directly.
    secondary(&real).forward(&Request::Reveal).expect("forward");
    assert_eq!(
        received.recv_timeout(Duration::from_secs(5)),
        Ok(Request::Reveal)
    );
}

#[test]
fn a_dead_owners_socket_is_replaced() {
    let dir = profile();
    let socket = dir.path().join(SOCKET_FILE);
    crate::test_support::dead_socket(&socket);
    assert!(socket.exists(), "fixture: stale socket file");
    let owner = primary(dir.path());
    let received = recorder(&owner);
    secondary(dir.path())
        .forward(&Request::Reveal)
        .expect("forward");
    assert_eq!(
        received.recv_timeout(Duration::from_secs(5)),
        Ok(Request::Reveal)
    );
}

/// 0.2.0-beta.2 keeps its lock and its mailbox in the settings folder on Linux,
/// so neither is where this build has its own.
#[cfg(not(target_os = "macos"))]
#[test]
fn an_app_that_locks_in_the_settings_folder_keeps_the_profile() {
    use crate::test_support::env::{bind_env, env_serial, profile_vars};
    let home = profile();
    let serial = env_serial();
    let mut env = bind_env(&serial).set("XDG_RUNTIME_DIR", home.path().join("r"));
    for name in ["HOME", "CONFIG_DIR", "STATE_DIR", "RUNTIME_DIR"] {
        env = env.remove(format!("WAYLODE_{name}"));
    }
    for (name, value) in profile_vars(home.path()) {
        env = env.set(name, value);
    }
    let settings = crate::path_layout::config_dir().unwrap();
    let runtime = crate::path_layout::runtime_dir().unwrap();
    assert!(settings.starts_with(home.path()) && runtime.starts_with(home.path()));

    let held = crate::daemon_lock::acquire_named(&settings, LOCK_FILE, "0.2.0-beta.2");
    assert!(matches!(held, crate::daemon_lock::Acquire::Held(_)));
    match claim(&runtime, Duration::from_millis(200)) {
        Claim::Blocked { pid, reason } => {
            assert_eq!(pid, Some(std::process::id()));
            assert!(reason.contains("earlier version"), "{reason}");
        }
        other => panic!("expected Blocked, got {}", describe(&other)),
    }
    // The file stays behind when its owner goes, and refuses nobody.
    drop(held);
    assert!(settings.join(LOCK_FILE).exists());
    drop(primary(&runtime));
    drop(env);
}

#[test]
fn a_socket_path_too_long_to_bind_still_keeps_one_owner() {
    let base = profile();
    let deep = base.path().join("d".repeat(120));
    let owner = match claim(&deep, Duration::from_millis(200)) {
        Claim::Primary(primary) => primary,
        other => panic!("expected Primary, got {}", describe(&other)),
    };
    assert!(owner.mailbox_error().is_some());
    let started = Instant::now();
    match claim(&deep, CLAIM_DEADLINE) {
        Claim::Blocked { pid, .. } => assert_eq!(pid, Some(std::process::id())),
        other => panic!("expected Blocked, got {}", describe(&other)),
    }
    assert!(
        started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(1)),
        "waited for a mailbox that cannot exist"
    );
}

#[test]
fn the_longest_bindable_socket_path_is_used_and_one_longer_is_not() {
    let base = profile();
    let limit = crate::local_socket::max_path_bytes();
    let longest = profile_with_socket_len(base.path(), limit);
    let owner = primary(&longest);
    let received = recorder(&owner);
    secondary(&longest)
        .forward(&Request::Reveal)
        .expect("forward at the limit");
    assert_eq!(
        received.recv_timeout(Duration::from_secs(5)),
        Ok(Request::Reveal)
    );

    let over = profile_with_socket_len(base.path(), limit + 1);
    match claim(&over, Duration::from_millis(200)) {
        Claim::Primary(owner) => assert!(owner.mailbox_error().is_some()),
        other => panic!("expected Primary, got {}", describe(&other)),
    }
}

#[test]
fn an_unusable_profile_is_reported_not_assumed_alone() {
    let base = profile();
    let file = base.path().join("file");
    std::fs::write(&file, b"").unwrap();
    assert!(matches!(
        claim(&file.join("profile"), CLAIM_DEADLINE),
        Claim::Unavailable(_)
    ));
}

#[test]
fn an_owner_on_another_protocol_is_still_an_owner() {
    for hold_lock in [true, false] {
        let dir = profile();
        let paths = Paths::in_dir(dir.path());
        let held = open_lock(&paths.lock).unwrap();
        if hold_lock {
            assert!(try_lock(&held).unwrap());
        } else {
            drop(held);
        }
        let listener =
            crate::procguard::with_inheritance_lock(|| UnixListener::bind(&paths.socket)).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(b"{\"v\":99,\"pid\":7}\n").unwrap();
            std::thread::sleep(Duration::from_millis(200));
        });
        match claim(dir.path(), CLAIM_DEADLINE) {
            Claim::Blocked { pid, .. } => assert_eq!(pid, Some(7), "hold_lock={hold_lock}"),
            other => panic!(
                "hold_lock={hold_lock}: expected Blocked, got {}",
                describe(&other)
            ),
        }
        server.join().unwrap();
    }
}

// ---------------------------------------------------------------------------
// Across processes
// ---------------------------------------------------------------------------

/// The other side of the multi-process cases. Does nothing in a normal run.
#[test]
fn contender() {
    let (Some(dir), Some(mode)) = (std::env::var_os(ENV_DIR), std::env::var(ENV_MODE).ok()) else {
        return;
    };
    let dir = PathBuf::from(dir);
    if let Some(go) = std::env::var_os(ENV_GO) {
        let go = PathBuf::from(go);
        let until = Instant::now() + Duration::from_secs(30);
        while !go.exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let outcome = claim(&dir, coverage_relaxed(CLAIM_DEADLINE));
    match (mode.as_str(), outcome) {
        ("race", Claim::Primary(owner)) => {
            let expect: usize = std::env::var(ENV_EXPECT).unwrap().parse().unwrap();
            let received = recorder(&owner);
            let mut count = 0;
            let until = Instant::now() + coverage_relaxed(Duration::from_secs(30));
            while count < expect && Instant::now() < until {
                if received.recv_timeout(Duration::from_millis(100)).is_ok() {
                    count += 1;
                }
            }
            println!("ROLE primary {count}");
        }
        ("race" | "forward", Claim::Secondary(launch)) => {
            let request = match std::env::var(ENV_PATH) {
                Ok(path) => Request::Open { paths: vec![path] },
                Err(_) => Request::Reveal,
            };
            match launch.forward(&request) {
                Ok(()) => println!("ROLE secondary ok"),
                Err(error) => println!("ROLE secondary failed {error}"),
            }
        }
        ("hold", Claim::Primary(owner)) => {
            let _received = recorder(&owner);
            // A child that would keep the lock alive if it were inherited.
            let mut sleeper = std::process::Command::new("/bin/sleep")
                .arg("60")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn_locked()
                .expect("spawn sleeper");
            println!("SLEEPER {}", sleeper.id());
            println!("READY");
            // The parent kills this process long before the sleeper ends.
            let _ = sleeper.wait();
        }
        (mode, other) => println!("ROLE unexpected {mode} {}", describe(&other)),
    }
}

/// Contender processes, all run from one copy of this test harness: copying a
/// 100+ MiB image per child made every launch a first exec of a new binary,
/// which the kernel validates one at a time — dozens of them at once wedged at
/// `_dyld_start` under load, and cost gigabytes of disk.
struct Contenders {
    _harness: crate::test_support::IsolatedHarnessGuard,
    exe: PathBuf,
    children: Vec<Child>,
}

impl Contenders {
    fn new() -> Self {
        let (_command, harness) = isolated_libtest_command(CONTENDER);
        let exe = harness.path().to_path_buf();
        Self {
            _harness: harness,
            exe,
            children: Vec::new(),
        }
    }

    fn spawn(&mut self, dir: &Path, mode: &str, extra: &[(&str, String)]) -> &mut Child {
        let mut command = std::process::Command::new(&self.exe);
        command
            .args(["--exact", CONTENDER, "--nocapture"])
            .env(ENV_DIR, dir)
            .env(ENV_MODE, mode)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (key, value) in extra {
            command.env(key, value);
        }
        self.children
            .push(command.spawn_locked().expect("spawn contender"));
        self.children.last_mut().unwrap()
    }

    /// Every child's `ROLE` lines. A child still running at `deadline` is
    /// killed and the test fails, rather than hanging the suite.
    fn roles(mut self, deadline: Duration) -> Vec<String> {
        let (tx, rx) = mpsc::channel();
        let pids: Vec<u32> = self.children.iter().map(Child::id).collect();
        let count = self.children.len();
        for child in self.children.drain(..) {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(child.wait_with_output());
            });
        }
        let until = Instant::now() + deadline;
        let mut roles = Vec::new();
        for _ in 0..count {
            let left = until.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(output) => roles.extend(
                    String::from_utf8_lossy(&output.expect("contender output").stdout)
                        .lines()
                        .filter(|line| line.starts_with("ROLE "))
                        .map(str::to_owned),
                ),
                Err(_) => {
                    for pid in &pids {
                        // SAFETY: signalling children this test spawned.
                        unsafe { libc::kill(*pid as i32, libc::SIGKILL) };
                    }
                    panic!("contenders still running after {deadline:?}; so far: {roles:#?}");
                }
            }
        }
        roles
    }
}

#[test]
fn racing_launches_elect_exactly_one_owner_and_lose_no_request() {
    const ROUNDS: usize = 8;
    const LAUNCHES: usize = 16;
    for round in 0..ROUNDS {
        let dir = profile();
        let go = dir.path().join("go");
        let mut contenders = Contenders::new();
        for _ in 0..LAUNCHES {
            contenders.spawn(
                dir.path(),
                "race",
                &[
                    (ENV_EXPECT, (LAUNCHES - 1).to_string()),
                    (ENV_GO, go.display().to_string()),
                ],
            );
        }
        std::fs::write(&go, b"").unwrap();
        let roles = contenders.roles(coverage_relaxed(Duration::from_secs(60)));
        let owners: Vec<_> = roles
            .iter()
            .filter(|r| r.starts_with("ROLE primary"))
            .collect();
        let forwarded = roles.iter().filter(|r| *r == "ROLE secondary ok").count();
        assert_eq!(owners.len(), 1, "round {round}: {roles:#?}");
        assert_eq!(forwarded, LAUNCHES - 1, "round {round}: {roles:#?}");
        assert_eq!(
            owners[0],
            &format!("ROLE primary {}", LAUNCHES - 1),
            "round {round}: {roles:#?}"
        );
    }
}

#[test]
fn a_flood_of_launches_reaches_the_owner_exactly_once_each() {
    const LAUNCHES: usize = 48;
    let dir = profile();
    let owner = primary(dir.path());
    let received = recorder(&owner);
    let go = dir.path().join("go");
    let mut contenders = Contenders::new();
    for n in 0..LAUNCHES {
        contenders.spawn(
            dir.path(),
            "forward",
            &[
                (ENV_PATH, format!("/flood/{n}")),
                (ENV_GO, go.display().to_string()),
            ],
        );
    }
    std::fs::write(&go, b"").unwrap();
    let roles = contenders.roles(coverage_relaxed(Duration::from_secs(60)));
    assert_eq!(
        roles.iter().filter(|r| *r == "ROLE secondary ok").count(),
        LAUNCHES,
        "{roles:#?}"
    );
    let mut seen = BTreeSet::new();
    while let Ok(request) = received.recv_timeout(Duration::from_millis(500)) {
        let Request::Open { paths } = request else {
            panic!("unexpected {request:?}")
        };
        assert!(
            seen.insert(paths[0].clone()),
            "delivered twice: {}",
            paths[0]
        );
    }
    assert_eq!(seen.len(), LAUNCHES);
}

#[test]
fn a_killed_owner_frees_the_profile_even_if_its_child_lives_on() {
    let dir = profile();
    let mut contenders = Contenders::new();
    let owner = contenders.spawn(dir.path(), "hold", &[]);
    let mut lines = BufReader::new(owner.stdout.take().unwrap()).lines();
    let mut sleeper = None;
    for line in lines.by_ref() {
        let line = line.unwrap();
        if let Some(pid) = line.strip_prefix("SLEEPER ") {
            sleeper = Some(pid.parse::<i32>().unwrap());
        }
        if line == "READY" {
            break;
        }
    }
    let sleeper = sleeper.expect("owner reported its child");
    // While it lives, it owns.
    secondary(dir.path())
        .forward(&Request::Reveal)
        .expect("live owner answers");
    owner.kill().unwrap();
    owner.wait().unwrap();
    // SAFETY: signalling a pid this test spawned and still owns.
    let alive = unsafe { libc::kill(sleeper, 0) } == 0;
    let next = claim(dir.path(), coverage_relaxed(Duration::from_secs(3)));
    // SAFETY: as above; reap the sleeper whatever the claim said.
    unsafe { libc::kill(sleeper, libc::SIGKILL) };
    assert!(alive, "fixture: the owner's child should outlive it");
    match next {
        Claim::Primary(primary) => assert_eq!(primary.mailbox_error(), None),
        other => panic!("a dead owner still holds the profile: {}", describe(&other)),
    }
}

#[test]
fn a_panicking_mailbox_handler_releases_its_slot() {
    let shared = Arc::new(Shared::new(0));
    // More panics than there are slots: without release-on-drop the mailbox
    // would be full after MAX_HANDLERS of them and refuse every later launch.
    for _ in 0..MAX_HANDLERS * 2 {
        shared.active.fetch_add(1, Ordering::AcqRel);
        let slot = HandlerSlot(shared.clone());
        let panicked = std::thread::spawn(move || {
            let _slot = slot;
            panic!("handler panicked");
        })
        .join();
        assert!(panicked.is_err());
    }
    assert_eq!(shared.active.load(Ordering::Acquire), 0);
}

#[test]
fn a_panicking_job_keeps_its_worker_and_gives_back_its_slot() {
    let shared = Arc::new(Shared::new(0));
    let pool = HandlerPool::new(shared.clone());
    shared.active.fetch_add(1, Ordering::AcqRel);
    let slot = HandlerSlot(shared.clone());
    pool.submit(Box::new(move || {
        let _slot = slot;
        panic!("handler panicked");
    }))
    .unwrap();
    // The job unwinds (and prints) on the worker; its slot comes back as it
    // does, and the worker goes back to waiting.
    let waited = Instant::now();
    while shared.active.load(Ordering::Acquire) != 0 || pool.lock().idle != 1 {
        assert!(
            waited.elapsed() < coverage_relaxed(Duration::from_secs(5)),
            "the panicking job never gave back its slot, or its worker ended"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let (done, finished) = mpsc::channel();
    pool.submit(Box::new(move || done.send(()).unwrap()))
        .unwrap();
    finished
        .recv_timeout(Duration::from_secs(5))
        .expect("the next job was never run");
    assert_eq!(
        shared.handler_threads.load(Ordering::Relaxed),
        1,
        "the surviving worker should have taken the next job"
    );
    pool.close();
}

#[test]
fn the_pool_never_starts_more_threads_than_the_mailbox_admits() {
    let shared = Arc::new(Shared::new(0));
    let pool = HandlerPool::new(shared.clone());
    let release = Arc::new(AtomicBool::new(false));
    let ran = Arc::new(AtomicUsize::new(0));
    let jobs = HandlerPool::MAX_WORKERS + 6;
    for _ in 0..jobs {
        let (release, ran) = (release.clone(), ran.clone());
        pool.submit(Box::new(move || {
            while !release.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(2));
            }
            ran.fetch_add(1, Ordering::SeqCst);
        }))
        .unwrap();
    }
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        shared.handler_threads.load(Ordering::Relaxed),
        HandlerPool::MAX_WORKERS
    );
    release.store(true, Ordering::Release);
    let waited = Instant::now();
    while ran.load(Ordering::SeqCst) < jobs {
        assert!(
            waited.elapsed() < coverage_relaxed(Duration::from_secs(5)),
            "queued jobs were not run"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    pool.close();
}

#[test]
fn closing_the_pool_ends_idle_workers() {
    let shared = Arc::new(Shared::new(0));
    let pool = HandlerPool::new(shared);
    let (done, finished) = mpsc::channel();
    pool.submit(Box::new(move || done.send(()).unwrap()))
        .unwrap();
    finished.recv_timeout(Duration::from_secs(5)).unwrap();
    let waited = Instant::now();
    while pool.lock().idle < 1 {
        assert!(
            waited.elapsed() < coverage_relaxed(Duration::from_secs(5)),
            "the worker never went back to waiting"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(pool.lock().idle, 1, "the worker should be waiting");
    pool.close();
    let waited = Instant::now();
    while pool.lock().workers > 0 {
        assert!(
            waited.elapsed() < coverage_relaxed(Duration::from_secs(5)),
            "an idle worker outlived the pool"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

// ---------------------------------------------------------------------------
// What an idle mailbox costs
// ---------------------------------------------------------------------------

/// An owner nobody is talking to has nothing to accept, so its accept thread
/// must not wake to find that out. It used to poll its listener every 500 ms
/// only to notice a shutdown, which is two wakeups a second for as long as the
/// app was open.
#[test]
fn an_idle_mailbox_never_wakes_its_accept_thread() {
    let dir = profile();
    let owner = primary(dir.path());
    std::thread::sleep(Duration::from_millis(1300));
    let wakes = owner.shared.accept_wakes.load(Ordering::Relaxed);
    assert_eq!(wakes, 0, "the accept thread woke {wakes} times while idle");
}

/// The wait that no longer times out must still end when the owner steps down.
#[test]
fn shutdown_ends_a_blocked_accept_thread_promptly() {
    let dir = profile();
    let owner = primary(dir.path());
    let shared = owner.shared.clone();
    // Let the thread reach its wait.
    std::thread::sleep(Duration::from_millis(100));
    let stepped_down = Instant::now();
    owner.shutdown();
    while !shared.accept_exited.load(Ordering::Acquire) {
        assert!(
            stepped_down.elapsed() < coverage_relaxed(Duration::from_secs(5)),
            "the accept thread did not end after shutdown"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        stepped_down.elapsed() < coverage_relaxed(Duration::from_millis(100)),
        "the accept thread took {:?} to notice shutdown",
        stepped_down.elapsed()
    );
}

/// Answering a launch used to start a thread for it. The owner is asked about
/// as often as a hook fires, so those starts and exits were a steady drip; the
/// handlers are a pool that keeps its threads.
#[test]
fn successive_launches_are_answered_by_the_same_handler_threads() {
    let dir = profile();
    let owner = primary(dir.path());
    let received = recorder(&owner);
    for _ in 0..6 {
        secondary(dir.path())
            .forward(&Request::Reveal)
            .expect("forward");
        assert_eq!(
            received.recv_timeout(Duration::from_secs(5)),
            Ok(Request::Reveal)
        );
        // The handler gives its slot back just after it has answered.
        std::thread::sleep(Duration::from_millis(30));
    }
    let started = owner.shared.handler_threads.load(Ordering::Relaxed);
    assert!(
        started <= 2,
        "six launches started {started} handler threads"
    );
}

// ---------------------------------------------------------------------------
// Hook verdicts over the mailbox
// ---------------------------------------------------------------------------

fn gate_request(id: &str) -> Request {
    Request::GateCommand {
        id: id.into(),
        cwd: "/".into(),
        command: "ls".into(),
    }
}

#[test]
fn a_gate_request_is_bounded_before_anything_acts_on_it() {
    assert_eq!(gate_request("g-1").validate(), Ok(()));
    let refused = [
        Request::GateCommand {
            id: String::new(),
            cwd: "/".into(),
            command: "ls".into(),
        },
        Request::GateCommand {
            id: "g\n1".into(),
            cwd: "/".into(),
            command: "ls".into(),
        },
        Request::GateCommand {
            id: "g".into(),
            cwd: "relative".into(),
            command: "ls".into(),
        },
        Request::GateCommand {
            id: "g".into(),
            cwd: "/a\0b".into(),
            command: "ls".into(),
        },
        Request::GateCommand {
            id: "g".into(),
            cwd: "/".into(),
            command: String::new(),
        },
        Request::GateCommand {
            id: "g".into(),
            cwd: "/".into(),
            command: "x".repeat(MAX_GATE_COMMAND_BYTES + 1),
        },
    ];
    for request in refused {
        assert!(request.validate().is_err(), "{request:?}");
    }
}

#[test]
fn a_gate_request_is_refused_until_a_gate_is_attached() {
    let dir = profile();
    let owner = primary(dir.path());
    let socket = Paths::in_dir(&dir.path().canonicalize().unwrap()).socket;
    let secondary = Secondary::connect(&socket).ok().expect("reach the owner");
    let refused = secondary.gate(&gate_request("g-1"), Duration::from_secs(5));
    assert!(refused.is_err(), "answered with no gate attached");
    drop(owner);
}

#[test]
fn a_gate_answer_carries_the_sinks_verdict_and_the_requests_id() {
    let dir = profile();
    let owner = primary(dir.path());
    owner.attach_gate(Arc::new(|cwd, command| {
        Ok(serde_json::json!({"cwd": cwd, "command": command}))
    }));
    let socket = Paths::in_dir(&dir.path().canonicalize().unwrap()).socket;
    let reply = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .gate(&gate_request("g-7"), Duration::from_secs(5))
        .expect("answered");
    assert_eq!(reply, serde_json::json!({"cwd": "/", "command": "ls"}));

    // A sink that errors is a refusal, never a reply.
    owner.attach_gate(Arc::new(|_, _| Err("no verdict".into())));
    let refused = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .gate(&gate_request("g-8"), Duration::from_secs(5));
    assert_eq!(refused, Err("no verdict".to_string()));
}

fn scan_request(id: &str) -> Request {
    Request::CollisionScan {
        id: id.into(),
        repo: "/repo".into(),
        path: "src/lib.rs".into(),
    }
}

#[test]
fn a_scan_request_is_bounded_before_anything_acts_on_it() {
    assert_eq!(scan_request("s-1").validate(), Ok(()));
    let with = |id: &str, repo: &str, path: &str| Request::CollisionScan {
        id: id.into(),
        repo: repo.into(),
        path: path.into(),
    };
    let refused = [
        with("", "/repo", "a.rs"),
        with("s\n1", "/repo", "a.rs"),
        with(&"s".repeat(MAX_NATIVE_ID + 1), "/repo", "a.rs"),
        with("s", "repo", "a.rs"),
        with("s", "", "a.rs"),
        with("s", "/re\0po", "a.rs"),
        with("s", &format!("/{}", "r".repeat(MAX_PATH_BYTES)), "a.rs"),
        with("s", "/repo", ""),
        with("s", "/repo", "/etc/passwd"),
        with("s", "/repo", "a\0.rs"),
        with("s", "/repo", &"p".repeat(MAX_PATH_BYTES + 1)),
    ];
    for request in refused {
        assert!(request.validate().is_err(), "{request:?}");
    }
}

#[test]
fn a_scan_request_is_refused_until_a_scan_sink_is_attached_whatever_the_gate_does() {
    let dir = profile();
    let owner = primary(dir.path());
    // A gate is not a scan: attaching one must not make the other answer.
    owner.attach_gate(Arc::new(|_, _| Ok(serde_json::json!({"gate": true}))));
    let socket = Paths::in_dir(&dir.path().canonicalize().unwrap()).socket;
    let refused = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .collisions(&scan_request("s-1"), Duration::from_secs(5));
    assert_eq!(
        refused,
        Err("the collision scan is not attached".to_string())
    );

    // And the other way round: a scan sink answers no gate request.
    let other = profile();
    let owner_two = primary(other.path());
    owner_two.attach_collision(Arc::new(|_, _| Ok(serde_json::json!({"scan": true}))));
    let socket = Paths::in_dir(&other.path().canonicalize().unwrap()).socket;
    let refused = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .gate(&gate_request("g-1"), Duration::from_secs(5));
    assert_eq!(refused, Err("the gate is not attached".to_string()));
    drop((owner, owner_two));
}

#[test]
fn a_scan_answer_carries_the_sinks_reply_and_the_requests_id() {
    let dir = profile();
    let owner = primary(dir.path());
    owner.attach_collision(Arc::new(|repo, path| {
        Ok(serde_json::json!({"repo": repo, "path": path}))
    }));
    let socket = Paths::in_dir(&dir.path().canonicalize().unwrap()).socket;
    let reply = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .collisions(&scan_request("s-7"), Duration::from_secs(5))
        .expect("answered");
    assert_eq!(
        reply,
        serde_json::json!({"repo": "/repo", "path": "src/lib.rs"})
    );

    // A sink that errors is a refusal, never a reply; the hook scans for itself.
    owner.attach_collision(Arc::new(|_, _| Err("no scan".into())));
    let refused = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .collisions(&scan_request("s-8"), Duration::from_secs(5));
    assert_eq!(refused, Err("no scan".to_string()));

    // The two request kinds are not interchangeable at the client either.
    let mismatched = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .gate(&scan_request("s-9"), Duration::from_secs(5));
    assert_eq!(mismatched, Err("not a gate request".to_string()));
}

#[test]
fn an_owner_that_predates_scans_refuses_the_request_instead_of_answering_it() {
    // What an older app sees: a `kind` it does not know. The frame does not
    // parse as an envelope, so it is refused and the hook scans for itself.
    let dir = profile();
    let owner = primary(dir.path());
    let received = recorder(&owner);
    let (mut stream, mut reader) = raw(dir.path());
    let ack = ack_of(
        &mut stream,
        &mut reader,
        b"{\"v\":1,\"request\":{\"kind\":\"collision_scan_next\",\"id\":\"x\",\"repo\":\"/r\",\"path\":\"p\"}}\n",
    );
    assert!(!ack.accepted && ack.reason.is_some() && ack.reply.is_none());
    assert!(
        received.try_recv().is_err(),
        "a refused frame reached the app"
    );
}

fn insights_request(id: &str) -> Request {
    Request::InsightsRead {
        id: id.into(),
        repo: "/repo".into(),
    }
}

#[test]
fn an_insights_request_is_bounded_before_anything_acts_on_it() {
    assert_eq!(insights_request("i-1").validate(), Ok(()));
    let with = |id: &str, repo: &str| Request::InsightsRead {
        id: id.into(),
        repo: repo.into(),
    };
    let refused = [
        with("", "/repo"),
        with("i\n1", "/repo"),
        with(&"i".repeat(MAX_NATIVE_ID + 1), "/repo"),
        with("i", "repo"),
        with("i", ""),
        with("i", "/re\0po"),
        with("i", &format!("/{}", "r".repeat(MAX_PATH_BYTES))),
    ];
    for request in refused {
        assert!(request.validate().is_err(), "{request:?}");
    }
}

#[test]
fn an_insights_request_is_refused_until_its_own_sink_is_attached() {
    let dir = profile();
    let owner = primary(dir.path());
    // Neither a gate nor a collision scan is an insights read.
    owner.attach_gate(Arc::new(|_, _| Ok(serde_json::json!({"gate": true}))));
    owner.attach_collision(Arc::new(|_, _| Ok(serde_json::json!({"scan": true}))));
    let socket = Paths::in_dir(&dir.path().canonicalize().unwrap()).socket;
    let refused = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .insights(&insights_request("i-1"), Duration::from_secs(5));
    assert_eq!(
        refused,
        Err("the insights read is not attached".to_string())
    );

    // And an insights sink answers neither of them.
    let other = profile();
    let owner_two = primary(other.path());
    owner_two.attach_insights(Arc::new(|_| Ok(serde_json::json!({"insights": true}))));
    let socket = Paths::in_dir(&other.path().canonicalize().unwrap()).socket;
    let refused = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .collisions(&scan_request("s-1"), Duration::from_secs(5));
    assert_eq!(
        refused,
        Err("the collision scan is not attached".to_string())
    );
    drop((owner, owner_two));
}

#[test]
fn an_insights_answer_carries_the_sinks_reply_and_the_requests_id() {
    let dir = profile();
    let owner = primary(dir.path());
    owner.attach_insights(Arc::new(|repo| Ok(serde_json::json!({"repo": repo}))));
    let socket = Paths::in_dir(&dir.path().canonicalize().unwrap()).socket;
    let reply = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .insights(&insights_request("i-7"), Duration::from_secs(5))
        .expect("answered");
    assert_eq!(reply, serde_json::json!({"repo": "/repo"}));

    // A sink that errors is a refusal, never a reply; the asker reads itself.
    owner.attach_insights(Arc::new(|_| Err("no read".into())));
    let refused = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .insights(&insights_request("i-8"), Duration::from_secs(5));
    assert_eq!(refused, Err("no read".to_string()));

    let mismatched = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .insights(&scan_request("s-9"), Duration::from_secs(5));
    assert_eq!(mismatched, Err("not an insights request".to_string()));
}

#[test]
fn an_owner_that_predates_insights_reads_refuses_the_request_instead_of_answering_it() {
    // What an older app sees: a `kind` it does not know. Today's owner without
    // an insights sink behaves the same from the asker's side, and a frame with
    // an unknown kind is refused whole.
    let dir = profile();
    let owner = primary(dir.path());
    let received = recorder(&owner);
    let (mut stream, mut reader) = raw(dir.path());
    let ack = ack_of(
        &mut stream,
        &mut reader,
        b"{\"v\":1,\"request\":{\"kind\":\"insights_read_next\",\"id\":\"x\",\"repo\":\"/r\"}}\n",
    );
    assert!(!ack.accepted && ack.reason.is_some() && ack.reply.is_none());
    assert!(
        received.try_recv().is_err(),
        "a refused frame reached the app"
    );
}

#[test]
fn an_insights_answer_too_big_for_one_frame_is_refused_at_once() {
    let dir = profile();
    let owner = primary(dir.path());
    owner.attach_insights(Arc::new(|_| {
        Ok(serde_json::json!({"blob": "x".repeat(MAX_FRAME)}))
    }));
    let socket = Paths::in_dir(&dir.path().canonicalize().unwrap()).socket;
    let started = Instant::now();
    let refused = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .insights(&insights_request("i-big"), Duration::from_secs(5))
        .expect_err("an oversized answer was delivered");
    assert!(refused.contains("the answer is"), "{refused}");
    assert!(
        started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(3)),
        "the asker waited out its deadline"
    );
}

#[test]
fn insights_reads_are_bounded_and_never_starve_the_edit_hooks() {
    let dir = profile();
    let owner = primary(dir.path());
    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let entered = Arc::new(AtomicUsize::new(0));
    {
        let release = release.clone();
        let entered = entered.clone();
        owner.attach_insights(Arc::new(move |_| {
            entered.fetch_add(1, Ordering::AcqRel);
            let (open, wake) = &*release;
            let mut open = open.lock().unwrap();
            while !*open {
                open = wake.wait(open).unwrap();
            }
            Ok(serde_json::json!({"ok": true}))
        }));
    }
    owner.attach_collision(Arc::new(|_, _| Ok(serde_json::json!({"scan": true}))));
    let socket = Paths::in_dir(&dir.path().canonicalize().unwrap()).socket;
    let held: Vec<_> = (0..MAX_INSIGHTS_HANDLERS)
        .map(|n| {
            let socket = socket.clone();
            std::thread::spawn(move || {
                Secondary::connect(&socket)
                    .ok()
                    .expect("reach the owner")
                    .insights(
                        &insights_request(&format!("i-{n}")),
                        Duration::from_secs(30),
                    )
            })
        })
        .collect();
    assert!(
        crate::test_support::env::wait_until(Duration::from_secs(10), || {
            entered.load(Ordering::Acquire) >= MAX_INSIGHTS_HANDLERS
        }),
        "reads never filled"
    );

    // One past the cap is told it is busy, at once.
    let over = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .insights(&insights_request("i-over"), Duration::from_secs(5));
    assert_eq!(over, Err("the insights read is busy".to_string()));
    // While every insights slot is held a hook's collision scan is still taken.
    let scan = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .collisions(&scan_request("s-1"), Duration::from_secs(5));
    assert_eq!(scan, Ok(serde_json::json!({"scan": true})));

    {
        let (open, wake) = &*release;
        *open.lock().unwrap() = true;
        wake.notify_all();
    }
    for worker in held {
        assert!(worker.join().unwrap().is_ok());
    }
}

/// Twice the 24 connections the mailbox admits, all asking for insights while
/// four reads are held: every extra one is refused or dropped, none is served,
/// and a relaunch and a hook's collision scan are still taken afterwards.
#[test]
fn a_burst_of_insights_asks_past_the_accept_cap_never_starves_a_relaunch_or_a_hook() {
    let dir = profile();
    let owner = primary(dir.path());
    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let entered = Arc::new(AtomicUsize::new(0));
    {
        let release = release.clone();
        let entered = entered.clone();
        owner.attach_insights(Arc::new(move |_| {
            entered.fetch_add(1, Ordering::AcqRel);
            let (open, wake) = &*release;
            let mut open = open.lock().unwrap();
            while !*open {
                open = wake.wait(open).unwrap();
            }
            Ok(serde_json::json!({"ok": true}))
        }));
    }
    owner.attach_collision(Arc::new(|_, _| Ok(serde_json::json!({"scan": true}))));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    owner.attach(move |request| sink.lock().unwrap().push(request));
    let socket = Paths::in_dir(&dir.path().canonicalize().unwrap()).socket;
    let ask = |n: usize, within: Duration| {
        let socket = socket.clone();
        std::thread::spawn(move || {
            Secondary::connect(&socket)
                .ok()
                .map(|owner| owner.insights(&insights_request(&format!("i-{n}")), within))
        })
    };
    let held: Vec<_> = (0..MAX_INSIGHTS_HANDLERS)
        .map(|n| ask(n, Duration::from_secs(30)))
        .collect();
    assert!(
        crate::test_support::env::wait_until(Duration::from_secs(10), || {
            entered.load(Ordering::Acquire) >= MAX_INSIGHTS_HANDLERS
        }),
        "reads never filled"
    );

    let burst: Vec<_> = (0..(MAX_HANDLERS + MAX_GATE_HANDLERS) * 2)
        .map(|n| ask(100 + n, Duration::from_secs(5)))
        .collect();
    // A relaunch and a hook reach the owner while the burst is in flight,
    // retrying as a real one does if the accept cap turns a connection away.
    let patiently = |attempt: &dyn Fn() -> bool| {
        assert!(
            crate::test_support::env::wait_until(Duration::from_secs(10), attempt),
            "the owner never took it"
        );
    };
    patiently(&|| {
        Secondary::connect(&socket)
            .ok()
            .is_some_and(|owner| owner.forward(&Request::Reveal).is_ok())
    });
    patiently(&|| {
        Secondary::connect(&socket).ok().is_some_and(|owner| {
            owner.collisions(&scan_request("s-1"), Duration::from_secs(5))
                == Ok(serde_json::json!({"scan": true}))
        })
    });
    for asker in burst {
        match asker.join().unwrap() {
            // Turned away at the accept cap: no greeting at all.
            None => {}
            Some(answer) => assert!(
                answer.is_err(),
                "an ask past the insights cap was served: {answer:?}"
            ),
        }
    }
    assert_eq!(entered.load(Ordering::Acquire), MAX_INSIGHTS_HANDLERS);

    {
        let (open, wake) = &*release;
        *open.lock().unwrap() = true;
        wake.notify_all();
    }
    for asker in held {
        assert!(asker.join().unwrap().is_some_and(|answer| answer.is_ok()));
    }
    assert!(
        crate::test_support::env::wait_until(Duration::from_secs(5), || {
            seen.lock().unwrap().contains(&Request::Reveal)
        }),
        "the relaunch was acknowledged but never delivered"
    );
}

#[test]
fn a_burst_of_hooks_is_bounded_and_never_starves_a_relaunch() {
    let dir = profile();
    let owner = primary(dir.path());
    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let entered = Arc::new(AtomicUsize::new(0));
    {
        let release = release.clone();
        let entered = entered.clone();
        owner.attach_gate(Arc::new(move |_, _| {
            entered.fetch_add(1, Ordering::AcqRel);
            let (open, wake) = &*release;
            let mut open = open.lock().unwrap();
            while !*open {
                open = wake.wait(open).unwrap();
            }
            Ok(serde_json::json!({"ok": true}))
        }));
    }
    let socket = Paths::in_dir(&dir.path().canonicalize().unwrap()).socket;
    let held: Vec<_> = (0..MAX_GATE_HANDLERS)
        .map(|n| {
            let socket = socket.clone();
            std::thread::spawn(move || {
                Secondary::connect(&socket)
                    .ok()
                    .expect("reach the owner")
                    .gate(&gate_request(&format!("g-{n}")), Duration::from_secs(30))
            })
        })
        .collect();
    let started = Instant::now();
    while entered.load(Ordering::Acquire) < MAX_GATE_HANDLERS {
        assert!(
            started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(10)),
            "gates never filled"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    // One past the cap is told it is busy, at once.
    let over = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .gate(&gate_request("g-over"), Duration::from_secs(5));
    assert_eq!(over, Err("the gate is busy".to_string()));
    // And a relaunch is still taken while every gate slot is held.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    owner.attach(move |request| sink.lock().unwrap().push(request));
    Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .forward(&Request::Reveal)
        .expect("a relaunch was starved by hook traffic");

    {
        let (open, wake) = &*release;
        *open.lock().unwrap() = true;
        wake.notify_all();
    }
    for worker in held {
        assert!(worker.join().unwrap().is_ok());
    }
}

#[test]
fn terminal_orchestrate_roundtrips_over_the_mailbox_and_refuses_when_unattached() {
    let dir = profile();
    let owner = primary(dir.path());
    let token = crate::terminal::orchestrate::mint_session_token().expect("token");
    let call = crate::terminal::orchestrate::OrchestrateCall::List {
        repo_path: "/repo".into(),
        caller_session_id: Some("term-100-1".into()),
        caller_token: Some(token.clone()),
        external_caller_id: None,
        include_repo_shells: None,
        label: None,
    };

    // Before `attach_terminal_orchestrate`, the owner fails closed with an explicit reason.
    let unattached = secondary(dir.path()).orchestrate("req-unattached", call.clone());
    assert!(
        unattached
            .as_ref()
            .is_err_and(|e| e.contains("terminal orchestration is not attached")),
        "unattached: {unattached:?}"
    );

    owner.attach_terminal_orchestrate(Arc::new(move |incoming| match incoming {
        crate::terminal::orchestrate::OrchestrateCall::List {
            repo_path,
            caller_session_id,
            caller_token,
            ..
        } => {
            assert_eq!(repo_path, "/repo");
            assert_eq!(caller_session_id.as_deref(), Some("term-100-1"));
            assert_eq!(caller_token.as_deref(), Some(token.as_str()));
            Ok(serde_json::json!({
                "parent_session_id": caller_session_id,
                "children": [],
                "total": 0
            }))
        }
        other => Err(format!("unexpected call: {other:?}")),
    }));

    let reply = secondary(dir.path())
        .orchestrate("req-attached", call)
        .expect("attached orchestrate succeeds");
    assert_eq!(reply["total"], 0);
    assert_eq!(reply["parent_session_id"], "term-100-1");
}

/// Who asks is what `AgentDeliver` gained. A request that names nobody keeps the
/// frame an older owner accepts (the enum refuses unknown fields), and only a
/// teardown or a kickoff may name anyone.
#[test]
fn agent_deliver_names_its_caller_for_a_teardown_or_a_kickoff_only() {
    let deliver = |peer_id: &str, caller_token: Option<&str>| Request::AgentDeliver {
        id: "agtdlv-1".into(),
        repo: "/repo/wt".into(),
        peer_id: peer_id.into(),
        msg_id: "teardown".into(),
        spawn: None,
        provider: None,
        branch: Some("term-1-1".into()),
        prompt: None,
        task_id: None,
        caller_token: caller_token.map(str::to_string),
        caller_session_id: None,
        caller_thread: None,
    };
    let token = format!("gpst_{}", "a".repeat(64));

    let bare = deliver("teardown:idle", None);
    assert_eq!(bare.validate(), Ok(()));
    let frame = serde_json::to_value(&bare).unwrap();
    for field in ["caller_token", "caller_session_id", "caller_thread"] {
        assert!(frame.get(field).is_none(), "{frame}");
    }

    let with_token = deliver("teardown:terminal:force", Some(&token));
    assert_eq!(with_token.validate(), Ok(()));
    let frame = serde_json::to_string(&with_token).unwrap();
    assert_eq!(
        serde_json::from_str::<Request>(&frame).unwrap(),
        with_token,
        "{frame}"
    );

    assert!(deliver("peer-agy-1", Some(&token)).validate().is_err());
    assert!(deliver("teardown:managed", Some("")).validate().is_err());
    assert!(deliver("teardown:managed", Some("gpst_\n"))
        .validate()
        .is_err());
    let long = "a".repeat(MAX_NATIVE_ID + 1);
    assert!(deliver("teardown:managed", Some(&long)).validate().is_err());

    let from = |peer_id: &str, on: Option<&str>, session: Option<&str>, thread: Option<&str>| {
        Request::AgentDeliver {
            id: "agtdlv-2".into(),
            repo: "/repo/wt".into(),
            peer_id: peer_id.into(),
            msg_id: "msg-1".into(),
            spawn: on.map(str::to_string),
            provider: Some("claude".into()),
            branch: None,
            prompt: None,
            task_id: None,
            caller_token: session.map(|_| token.clone()),
            caller_session_id: session.map(str::to_string),
            caller_thread: thread.map(str::to_string),
        }
    };
    for request in [
        from("kickoff:edit", Some("terminal"), Some("term-1-1"), None),
        from("kickoff-check:terminal:edit", None, Some("term-1-1"), None),
        from("kickoff-check:managed:", None, None, Some("a-thread")),
    ] {
        assert_eq!(request.validate(), Ok(()));
        let frame = serde_json::to_string(&request).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&frame).unwrap(), request);
    }
    for (session, thread) in [
        (Some("term-1-1"), None),
        (None, Some("a-thread")),
        (Some(""), None),
        (None, Some("a\nb")),
    ] {
        assert!(from("peer-agy-1", None, session, thread)
            .validate()
            .is_err());
    }
    assert!(from("kickoff:edit", Some("terminal"), None, Some("a\nb"))
        .validate()
        .is_err());
}

#[test]
fn agent_deliver_echoes_request_id_and_caps_concurrent_handlers_at_four() {
    let dir = profile();
    let owner = primary(dir.path());
    let socket = Paths::in_dir(&dir.path().canonicalize().unwrap()).socket;

    let req = |id: &str| Request::AgentDeliver {
        id: id.into(),
        repo: "/repo/wt".into(),
        peer_id: "peer-agy-1".into(),
        msg_id: "msg-1".into(),
        spawn: None,
        provider: None,
        branch: None,
        prompt: None,
        task_id: None,
        caller_token: None,
        caller_session_id: None,
        caller_thread: None,
    };

    // Unattached owner refuses cleanly.
    let unattached = Secondary::connect(&socket)
        .ok()
        .expect("reach owner")
        .agent_deliver(&req("d-0"), Duration::from_secs(5));
    assert_eq!(unattached, Err("the agent delivery is not attached".into()));
    // Its slot is given back just after the answer, and all four are needed.
    assert!(
        crate::test_support::env::wait_until(Duration::from_secs(10), || {
            owner.shared.delivering.load(Ordering::Acquire) == 0
        }),
        "the refused delivery kept its slot"
    );

    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let entered = Arc::new(AtomicUsize::new(0));
    {
        let release = release.clone();
        let entered = entered.clone();
        owner.attach_agent_deliver(Arc::new(move |request| {
            let Request::AgentDeliver {
                peer_id, msg_id, ..
            } = request
            else {
                return Err("unexpected request".into());
            };
            entered.fetch_add(1, Ordering::AcqRel);
            let (open, wake) = &*release;
            let mut open = open.lock().unwrap();
            while !*open {
                open = wake.wait(open).unwrap();
            }
            Ok(serde_json::json!({
                "ok": true,
                "peer_id": peer_id,
                "msg_id": msg_id,
                "delivery_outcome": "woken_immediately"
            }))
        }));
    }

    let held: Vec<_> = (0..MAX_DELIVER_HANDLERS)
        .map(|n| {
            let socket = socket.clone();
            let r = req(&format!("d-{n}"));
            std::thread::spawn(move || {
                Secondary::connect(&socket)
                    .ok()
                    .expect("reach owner")
                    .agent_deliver(&r, Duration::from_secs(30))
            })
        })
        .collect();

    assert!(
        crate::test_support::env::wait_until(Duration::from_secs(10), || {
            entered.load(Ordering::Acquire) >= MAX_DELIVER_HANDLERS
        }),
        "deliver handlers never filled"
    );

    // 5th concurrent AgentDeliver is answered busy immediately and matches `is_busy_refusal`.
    let over = Secondary::connect(&socket)
        .ok()
        .expect("reach owner")
        .agent_deliver(&req("d-over"), Duration::from_secs(5))
        .expect_err("5th deliver must be refused as busy");
    assert_eq!(over, "the agent delivery is busy");
    assert!(is_busy_refusal(&over));

    {
        let (open, wake) = &*release;
        *open.lock().unwrap() = true;
        wake.notify_all();
    }
    for worker in held {
        let reply = worker.join().unwrap().expect("deliver reply");
        assert_eq!(reply["delivery_outcome"], "woken_immediately");
    }
}

#[test]
fn turn_checkpoints_have_their_own_small_cap_and_never_starve_a_gate_request() {
    let dir = profile();
    let owner = primary(dir.path());
    let socket = Paths::in_dir(&dir.path().canonicalize().unwrap()).socket;
    let req = |id: &str| Request::RecordTurnCheckpoint {
        id: id.into(),
        cwd: "/repo/wt".into(),
        session_id: None,
        event: "turn_start".into(),
        label: None,
    };
    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let entered = Arc::new(AtomicUsize::new(0));
    {
        let release = release.clone();
        let entered = entered.clone();
        owner.attach_turn_checkpointer(Arc::new(move |_| {
            entered.fetch_add(1, Ordering::AcqRel);
            let (open, wake) = &*release;
            let mut open = open.lock().unwrap();
            while !*open {
                open = wake.wait(open).unwrap();
            }
            Ok(serde_json::json!({"outcome": "captured"}))
        }));
    }
    owner.attach_gate(Arc::new(|_, _| Ok(serde_json::json!({"ok": true}))));

    let held: Vec<_> = (0..MAX_CHECKPOINT_HANDLERS)
        .map(|n| {
            let socket = socket.clone();
            let r = req(&format!("c-{n}"));
            std::thread::spawn(move || {
                Secondary::connect(&socket)
                    .ok()
                    .expect("reach the owner")
                    .record_turn_checkpoint(&r, Duration::from_secs(30))
            })
        })
        .collect();
    assert!(
        crate::test_support::env::wait_until(Duration::from_secs(10), || {
            entered.load(Ordering::Acquire) >= MAX_CHECKPOINT_HANDLERS
        }),
        "checkpoint handlers never filled"
    );

    // One past the cap is told it is busy, at once, and that matches the
    // refusal every hook treats as "the owner is alive but occupied".
    let over = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .record_turn_checkpoint(&req("c-over"), Duration::from_secs(5))
        .expect_err("a checkpoint past the cap must be refused as busy");
    assert_eq!(over, "the turn checkpoint is busy");
    assert!(is_busy_refusal(&over));

    // A gate-class asked request is still answered while the cap is full.
    let gate = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .gate(&gate_request("g-while-held"), Duration::from_secs(5));
    assert!(gate.is_ok(), "{gate:?}");

    {
        let (open, wake) = &*release;
        *open.lock().unwrap() = true;
        wake.notify_all();
    }
    for worker in held {
        let reply = worker.join().unwrap().expect("checkpoint reply");
        assert_eq!(reply["outcome"], "captured");
    }
    // The slots come back: a request after the burst is served, not refused.
    let after = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .record_turn_checkpoint(&req("c-after"), Duration::from_secs(10));
    assert!(after.is_ok(), "{after:?}");
}

fn op_request(id: &str) -> Request {
    Request::RecordGitOp {
        id: id.into(),
        cwd: "/".into(),
        command: "git reset --hard HEAD".into(),
        session_id: Some("s-1".into()),
        task_id: None,
    }
}

/// The request an installed app has always understood. The enum refuses
/// unknown fields, so a newer hook that added one would make every git write
/// of an older app "unsnapshotted"; this is what keeps the wire the same.
#[test]
fn the_record_git_op_request_keeps_the_fields_it_has_always_had() {
    let envelope = Envelope {
        v: PROTOCOL,
        request: op_request("op-1"),
    };
    assert_eq!(
        serde_json::to_value(&envelope).unwrap(),
        serde_json::json!({
            "v": 1,
            "request": {
                "kind": "record_git_op",
                "id": "op-1",
                "cwd": "/",
                "command": "git reset --hard HEAD",
                "session_id": "s-1",
            }
        })
    );
    let with_task = Request::RecordGitOp {
        id: "op-2".into(),
        cwd: "/".into(),
        command: "git reset --hard HEAD".into(),
        session_id: None,
        task_id: Some("t-1".into()),
    };
    let wire = serde_json::to_value(&with_task).unwrap();
    let mut keys: Vec<&str> = wire
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["command", "cwd", "id", "kind", "task_id"]);
    assert_eq!(PROTOCOL, 1, "the protocol version is not bumped for this");

    // The reason the shape is frozen: a field this build does not know is refused.
    let extra = r#"{"kind":"record_git_op","id":"x","cwd":"/","command":"c","deadline_ms":2000}"#;
    assert!(serde_json::from_str::<Request>(extra).is_err());
}

#[test]
fn the_op_budget_is_one_constant_the_hook_and_the_app_both_read() {
    assert_eq!(OP_RECORD_DEADLINE, Duration::from_secs(2));
}

#[test]
fn an_op_record_exchange_says_how_far_it_got() {
    let dir = profile();
    let owner = primary(dir.path());
    let socket = Paths::in_dir(&dir.path().canonicalize().unwrap()).socket;
    let connect = || Secondary::connect(&socket).ok().expect("reach the owner");
    let within = Duration::from_secs(5);

    // Nothing attached: the owner reads the request and refuses it.
    let sent = AtomicBool::new(false);
    let refused = connect()
        .record_git_op(&op_request("op-a"), within, &sent)
        .expect_err("refused");
    assert_eq!(refused.reached, Reached::Refused, "{refused:?}");
    assert!(sent.load(Ordering::Acquire), "a refusal is after the send");

    // A request that is not an op record never leaves.
    let sent = AtomicBool::new(false);
    let never = connect()
        .record_git_op(&gate_request("g-1"), within, &sent)
        .expect_err("not an op request");
    assert_eq!(never.reached, Reached::NotSent);
    assert!(!sent.load(Ordering::Acquire));

    // An invalid request is refused before anything is written.
    let sent = AtomicBool::new(false);
    let invalid = connect()
        .record_git_op(&op_request(""), within, &sent)
        .expect_err("empty id");
    assert_eq!(invalid.reached, Reached::NotSent, "{invalid:?}");
    assert!(!sent.load(Ordering::Acquire));

    // The sink gets the instant the mailbox received the request.
    let received = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&received);
    owner.attach_op_recorder(Arc::new(move |_, at| {
        *seen.lock().unwrap() = Some(at);
        Ok(serde_json::json!({"snapshotted": true}))
    }));
    let before = Instant::now();
    let sent = AtomicBool::new(false);
    let reply = connect()
        .record_git_op(&op_request("op-b"), within, &sent)
        .expect("answered");
    assert_eq!(reply["snapshotted"], true);
    let at = received
        .lock()
        .unwrap()
        .expect("the sink was handed the receipt");
    assert!(at >= before && at <= Instant::now());
    drop(owner);
}

/// The instant the sink is handed is no later than the asker's send, however
/// long the asker took between reading the greeting and sending. An instant
/// taken after the request was read and parsed would fall after the asker's
/// send, and a budget counted from it could outlast the asker's own wait.
#[test]
fn the_op_record_budget_starts_before_the_greeting_not_after_the_request_is_read() {
    let dir = profile();
    let owner = primary(dir.path());
    let socket = Paths::in_dir(&dir.path().canonicalize().unwrap()).socket;
    let handed = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&handed);
    owner.attach_op_recorder(Arc::new(move |_, at| {
        *seen.lock().unwrap() = Some(at);
        Ok(serde_json::json!({"snapshotted": true}))
    }));

    let asker = Secondary::connect(&socket).ok().expect("reach the owner");
    let greeting_read = Instant::now();
    // A long gap between the greeting and the send, made by spinning until it
    // has really passed, so the order below does not depend on a fast host.
    // It is a floor the test waits out, not a limit a loaded host could miss.
    let gap = Duration::from_millis(20);
    let send_no_earlier_than = greeting_read + gap;
    while Instant::now() < send_no_earlier_than {
        std::thread::yield_now();
    }
    let sent = AtomicBool::new(false);
    asker
        .record_git_op(&op_request("op-gap"), Duration::from_secs(5), &sent)
        .expect("answered");
    let send_completed = Instant::now();

    let at = handed
        .lock()
        .unwrap()
        .expect("the sink was handed an instant");
    assert!(
        at <= greeting_read,
        "the budget must start before the asker could have sent, not when the request was parsed"
    );
    assert!(
        send_completed.duration_since(at) >= gap,
        "the asker's gap is inside the app's budget: the app's deadline is the earlier one"
    );
    drop(owner);
}

#[test]
fn an_op_record_that_goes_unanswered_after_the_send_is_sent_unanswered() {
    let dir = profile();
    let owner = primary(dir.path());
    let socket = Paths::in_dir(&dir.path().canonicalize().unwrap()).socket;
    // The sink holds the answer until the test lets it go, so the asker's read
    // deadline is what ends the exchange: no timing decides the outcome.
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    owner.attach_op_recorder(Arc::new(move |_, _| {
        let _ = release_rx.lock().unwrap().recv();
        Ok(serde_json::json!({"snapshotted": true}))
    }));
    let sent = AtomicBool::new(false);
    let unanswered = Secondary::connect(&socket)
        .ok()
        .expect("reach the owner")
        .record_git_op(&op_request("op-c"), Duration::from_millis(1500), &sent)
        .expect_err("no answer in time");
    assert_eq!(
        unanswered.reached,
        Reached::SentUnanswered,
        "{unanswered:?}"
    );
    assert!(sent.load(Ordering::Acquire));
    release_tx.send(()).unwrap();
    drop(owner);
}

fn thread_call(op: &str) -> crate::delegation::ThreadCall {
    let mut call = serde_json::json!({
        "op": op, "caller": "ext-mavi-0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b",
    });
    match op {
        "wait" => call["delegation_ids"] = serde_json::json!(["dlg-1"]),
        _ => call["delegation_id"] = serde_json::json!("dlg-1"),
    }
    serde_json::from_value(call).unwrap()
}

#[test]
fn a_delegation_call_carries_its_repository_and_is_refused_until_attached() {
    let dir = profile();
    let owner = primary(dir.path());
    let early = secondary(dir.path()).mavi_orchestrate("t-0", "/repo", thread_call("stop"));
    assert_eq!(early, Err("thread delegation is not attached".into()));
    owner.attach_mavi_orchestrate(Arc::new(|repo, call, gone| {
        assert!(!gone(), "the asker waits for this");
        Ok(serde_json::json!({ "repo": repo, "call": call }))
    }));
    let call = thread_call("status");
    let answer = secondary(dir.path())
        .mavi_orchestrate("t-1", "/repo", call.clone())
        .unwrap();
    assert_eq!(answer, serde_json::json!({ "repo": "/repo", "call": call }));
    let relative = secondary(dir.path()).mavi_orchestrate("t-2", "repo", call);
    assert!(relative.unwrap_err().contains("absolute"));
}

/// Parents that all wait must not keep one of them from stopping a thread, and
/// must not use the terminals' places.
#[test]
fn waits_leave_places_for_other_delegation_calls() {
    let dir = profile();
    let owner = primary(dir.path());
    let entered = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(AtomicBool::new(false));
    {
        let (entered, release) = (entered.clone(), release.clone());
        owner.attach_mavi_orchestrate(Arc::new(move |_, call, _| {
            if call.is_wait() {
                entered.fetch_add(1, Ordering::AcqRel);
                assert!(crate::test_support::wait_until(
                    Duration::from_secs(30),
                    || release.load(Ordering::Acquire)
                ));
            }
            Ok(serde_json::json!({}))
        }));
    }
    let ask = |op: &'static str| {
        let dir = dir.path().to_path_buf();
        std::thread::spawn(move || secondary(&dir).mavi_orchestrate("t", "/repo", thread_call(op)))
    };
    let waits: Vec<_> = (0..MAX_MAVI_WAITS).map(|_| ask("wait")).collect();
    assert!(crate::test_support::wait_until(
        Duration::from_secs(20),
        || entered.load(Ordering::Acquire) == MAX_MAVI_WAITS
    ));
    let over = ask("wait").join().unwrap().unwrap_err();
    assert!(is_busy_refusal(&over), "{over}");
    ask("stop").join().unwrap().unwrap();
    assert_eq!(owner.shared.orchestrating.load(Ordering::Acquire), 0);
    release.store(true, Ordering::Release);
    for wait in waits {
        wait.join().unwrap().unwrap();
    }
    ask("wait").join().unwrap().unwrap();
}

/// A parent agent that is ended closes its connection. Its wait must learn that
/// while it lasts: a result it then read would count as heard.
#[test]
fn a_wait_learns_that_its_asker_has_gone() {
    let dir = profile();
    let owner = primary(dir.path());
    let (told, saw_it_go) = std::sync::mpsc::channel();
    let told = Mutex::new(told);
    let entered = Arc::new(AtomicBool::new(false));
    let began = Arc::clone(&entered);
    owner.attach_mavi_orchestrate(Arc::new(move |_, _, gone| {
        began.store(true, Ordering::Release);
        let went = crate::test_support::wait_until(Duration::from_secs(20), gone);
        let _ = told.lock().unwrap().send(went);
        Err("gone".into())
    }));
    let mut asker = secondary(dir.path());
    write_frame(
        &mut asker.stream,
        &Envelope {
            v: PROTOCOL,
            request: Request::MaviOrchestrate {
                id: "t".into(),
                repo: "/repo".into(),
                call: thread_call("wait"),
            },
        },
    )
    .unwrap();
    // One that left before its call began would not be asked about at all.
    assert!(crate::test_support::wait_until(
        Duration::from_secs(20),
        || entered.load(Ordering::Acquire)
    ));
    drop(asker);
    assert!(saw_it_go.recv_timeout(Duration::from_secs(30)).unwrap());
}

#[test]
fn an_agent_is_told_what_a_failed_delegation_call_means() {
    // The very words an owner that lacks a request kind refuses it with.
    let unknown = serde_json::from_str::<Request>(r#"{"kind":"not_a_request"}"#).unwrap_err();
    let older = AskFailure {
        reached: Reached::Refused,
        why: format!("malformed request: {unknown}"),
    };
    assert!(delegation_failure(older, true).contains("older than this tool"));
    let silent = || AskFailure::unanswered("read: timed out");
    assert!(delegation_failure(silent(), true).contains("waylode_thread_status"));
    assert_eq!(delegation_failure(silent(), false), "read: timed out");
    let refused = AskFailure {
        reached: Reached::Refused,
        why: "A delegated thread cannot delegate further.".into(),
    };
    assert!(delegation_failure(refused, true).ends_with("delegate further."));
}
