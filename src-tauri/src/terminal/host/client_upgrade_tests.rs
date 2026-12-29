// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Upgrade-path cases for `client.rs`: a mock protocol-v4 host that answers Hello
//! and Retire, and the legacy-directory probe. A separate file so the raw thread
//! scan in `tests/supervised_threads.rs` sees it as test-only code.

use super::*;
use std::io::BufReader;
use std::os::unix::net::UnixListener;

/// Serves a single protocol-v4 socket that answers Hello (with configurable
/// build & session count) and Retire (exiting when sessions == 0).
fn spawn_mock_host(
    socket_path: PathBuf,
    build: &'static str,
    encrypts_saved_output: bool,
    reports_prompts: bool,
    withholds_env: bool,
    sessions: usize,
    retired_flag: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    let listener = UnixListener::bind(&socket_path).expect("bind mock socket");
    std::thread::spawn(move || {
        let mut served_connections = 0usize;
        while let Ok((stream, _)) = listener.accept() {
            served_connections += 1;
            if served_connections > 6 {
                break;
            }
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut should_exit = false;
            while let Ok(Some((header, _))) = proto::read_frame(&mut reader) {
                let env: Envelope = match proto::decode(&header) {
                    Ok(e) => e,
                    Err(_) => break,
                };
                let reply = match env.request {
                    Request::Hello { .. } => HostFrame::Reply {
                        id: env.id,
                        ok: Some(
                            serde_json::to_value(Hello {
                                protocol: PROTOCOL,
                                build: build.to_owned(),
                                pid: std::process::id(),
                                sessions,
                                encrypts_saved_output,
                                reports_prompts,
                                withholds_env,
                            })
                            .unwrap(),
                        ),
                        error: None,
                    },
                    Request::Retire => {
                        let retired = sessions == 0;
                        if retired {
                            retired_flag.store(true, Ordering::Release);
                            should_exit = true;
                        }
                        HostFrame::Reply {
                            id: env.id,
                            ok: Some(serde_json::to_value(Retired { retired, sessions }).unwrap()),
                            error: None,
                        }
                    }
                    Request::List => HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::json!([])),
                        error: None,
                    },
                    Request::Receipts => HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::json!([])),
                        error: None,
                    },
                    _ => HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::Value::Null),
                        error: None,
                    },
                };
                if proto::write_frame(&mut writer, &reply, &[]).is_err() {
                    break;
                }
                if should_exit {
                    break;
                }
            }
            if should_exit {
                let _ = std::fs::remove_file(&socket_path);
                break;
            }
        }
    })
}

#[test]
fn try_retire_idle_socket_retires_empty_host_and_leaves_busy_host_running() {
    let dir = tempfile::tempdir().unwrap();

    let idle_sock = dir.path().join(super::super::socket_name(PROTOCOL));
    let idle_retired = Arc::new(AtomicBool::new(false));
    let handle = spawn_mock_host(
        idle_sock.clone(),
        "0.9.0",
        false,
        true,
        true,
        0,
        idle_retired.clone(),
    );
    assert!(try_retire_idle_socket(&idle_sock));
    handle.join().unwrap();
    assert!(idle_retired.load(Ordering::Acquire));

    let busy_sock = dir.path().join("ptyd-v99.sock");
    let busy_retired = Arc::new(AtomicBool::new(false));
    let _busy = spawn_mock_host(
        busy_sock.clone(),
        "0.9.0",
        false,
        true,
        true,
        2,
        busy_retired.clone(),
    );
    assert!(!try_retire_idle_socket(&busy_sock));
    assert!(!busy_retired.load(Ordering::Acquire));
}

#[test]
fn legacy_discover_all_includes_same_protocol_sockets_in_legacy_profile_dir() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join(super::super::socket_name(PROTOCOL));
    let retired = Arc::new(AtomicBool::new(false));
    let _handle = spawn_mock_host(sock.clone(), "1.4.0", false, true, true, 1, retired);

    let scan = super::super::legacy::discover_all(dir.path());
    assert_eq!(scan.hosts.len(), 1);
    assert_eq!(scan.hosts[0].protocol, PROTOCOL);
    assert_eq!(scan.hosts[0].socket, sock);
    assert!(matches!(
        scan.hosts[0].status,
        super::super::legacy::LegacyStatus::Listed { .. }
    ));
}

/// An older host keeps its sessions through an update, and one that does not say
/// it encrypts what it saves is taken not to, whatever its version: a build of
/// 0.2.0-beta.2 from before it did is installed under that very number.
#[test]
fn the_notice_of_an_older_host_says_when_it_saves_plain_text() {
    let same = crate::updates::CURRENT_VERSION;
    for (build, encrypts) in [
        ("1.4.0", false),
        ("9.9.9", false),
        ("9.9.9", true),
        (same, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join(super::super::socket_name(PROTOCOL));
        let retired = Arc::new(AtomicBool::new(false));
        let _host = spawn_mock_host(socket, build, encrypts, true, true, 2, retired.clone());
        let client = client_for(dir.path());
        client.connect().unwrap();
        let notices = client.trouble();
        let notice = notices
            .iter()
            .find(|notice| notice.contains("still running 2 active session(s)"))
            .unwrap_or_else(|| panic!("{build}: {notices:?}"));
        assert_eq!(notice.contains("unencrypted"), !encrypts, "{notice}");
        assert_eq!(notice.contains("an earlier build of"), build == same);
        assert!(!retired.load(Ordering::Acquire));
        let hello = Hello {
            protocol: 4,
            build: build.to_owned(),
            pid: 1,
            sessions: 2,
            encrypts_saved_output: encrypts,
            reports_prompts: false,
            withholds_env: false,
        };
        let other = skew(PROTOCOL, 4, &hello, 2, true);
        assert_eq!(other.contains("unencrypted"), !encrypts, "{other}");
    }
    // This build's own host: nothing to say, and nothing to replace.
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let retired = Arc::new(AtomicBool::new(false));
    let _host = spawn_mock_host(socket, same, true, true, true, 0, retired.clone());
    let client = client_for(dir.path());
    client.connect().unwrap();
    assert!(client.trouble().is_empty(), "{:?}", client.trouble());
    assert!(!retired.load(Ordering::Acquire));
}

/// An idle host of this very version that does not say it encrypts is asked to
/// exit, so that this build's own can start, once: there is no other to start
/// here, which is what the error says.
#[test]
fn an_idle_host_that_does_not_say_it_encrypts_is_replaced_whatever_its_version() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let retired = Arc::new(AtomicBool::new(false));
    let build = crate::updates::CURRENT_VERSION;
    let host = spawn_mock_host(socket, build, false, true, true, 0, retired.clone());
    let client = client_for(dir.path());
    assert!(client.connect().is_err());
    assert!(retired.load(Ordering::Acquire));
    host.join().unwrap();
}

/// So is one that does not say its shells report their prompt.
#[test]
fn an_idle_host_that_does_not_say_its_shells_report_a_prompt_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let retired = Arc::new(AtomicBool::new(false));
    let build = crate::updates::CURRENT_VERSION;
    let host = spawn_mock_host(socket, build, true, false, true, 0, retired.clone());
    let client = client_for(dir.path());
    assert!(client.connect().is_err());
    assert!(retired.load(Ordering::Acquire));
    host.join().unwrap();
}

/// And one that does not say it keeps credentials from a session told to: it
/// would drop that part of the request and pass them on.
#[test]
fn an_idle_host_that_does_not_say_it_withholds_credentials_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join(super::super::socket_name(PROTOCOL));
    let retired = Arc::new(AtomicBool::new(false));
    let build = crate::updates::CURRENT_VERSION;
    let host = spawn_mock_host(socket, build, true, true, false, 0, retired.clone());
    let client = client_for(dir.path());
    assert!(client.connect().is_err());
    assert!(retired.load(Ordering::Acquire));
    host.join().unwrap();
}

fn client_for(dir: &std::path::Path) -> HostClient {
    HostClient::new(HostConfig {
        dir: dir.to_path_buf(),
        binary: Some("/nonexistent/waylode-ptyd".into()),
        idle_exit: None,
        log_dir: None,
    })
}

/// The defect: a retiring host closes its socket before it writes out its
/// transcripts and releases its lock. The replacement was started as soon as
/// the socket went, found the lock still held and exited, and the app was left
/// without a terminal host until something asked again.
#[test]
fn a_retiring_hosts_lock_is_waited_for_after_its_socket_goes() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join(super::super::socket_name(PROTOCOL));
    let lock_file = super::super::lock_name(PROTOCOL);
    let crate::daemon_lock::Acquire::Held(held) =
        crate::daemon_lock::acquire_named(dir.path(), &lock_file, "0.9.0")
    else {
        panic!("the lock of an empty directory was not acquired");
    };
    // The socket is already gone; the transcripts take longer than the lock's
    // own retry (80 ms).
    let flushing = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        drop(held);
    });
    wait_for_socket_gone(&sock);
    assert!(
        matches!(
            crate::daemon_lock::acquire_named(dir.path(), &lock_file, "1.0.0"),
            crate::daemon_lock::Acquire::Held(_)
        ),
        "a host started now would exit: the lock is still held"
    );
    flushing.join().unwrap();
}
