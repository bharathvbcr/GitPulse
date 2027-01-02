//! Integration tests for Windows SSH runners and cross-platform
//! `RemotePtydClient` transport parity (protocol 6 framing, loopback TCP
//! bridge fallback, Windows local SSH path validation/normalization,
//! Windows-safe `core.sshCommand`, and `waylode-ptyd` -> `tmux` fallback).

use std::io::Cursor;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use tauri::ipc::{Channel, InvokeResponseBody};

use waylode_lib::alerts::Notice;
use waylode_lib::runner::error::Code;
use waylode_lib::runner::ptyd::{
    select_transport, RemotePtydClient, SessionTransport, ViewBinding,
};
use waylode_lib::runner::registry::Tools;
use waylode_lib::runner::service::platform_supported;
use waylode_lib::runner::ssh::{
    git_ssh_command_for_platform, is_local_ssh_path, stdio_forward_argv, SshEnv,
};
use waylode_lib::runner::transport::{format_known_hosts_option, normalize_ssh_path};
use waylode_lib::terminal::host::proto::{
    self, Envelope, Hello, HostFrame, Request, SpawnReply, WireEnded, MAX_HEADER_BYTES,
    MAX_PAYLOAD_BYTES,
};
use waylode_lib::terminal::host::takeover::{IN_USE, RESPECT_ENV, TAKEN_OVER};
use waylode_lib::terminal::host::PROTOCOL;
use waylode_lib::terminal::{
    OutputSink, Place, SessionEnded, SessionEvents, SpawnRequest, TerminalExitPayload,
    TerminalListing, TerminalLossPayload, TerminalSpawned,
};

#[derive(Default)]
struct CaptureTab {
    output: Mutex<Vec<u8>>,
    exits: Mutex<Vec<SessionEnded>>,
    ended: (Mutex<bool>, Condvar),
}

impl SessionEvents for CaptureTab {
    fn loss(&self, _: TerminalLossPayload) {}
    fn notice(&self, _: Notice) {}
    fn scan_drops(&self, _: u64) {}
    fn exit(&self, ended: SessionEnded) {
        self.exits.lock().unwrap().push(ended);
        *self.ended.0.lock().unwrap() = true;
        self.ended.1.notify_all();
    }
}

impl CaptureTab {
    fn bind(self: &Arc<Self>, local_id: &str) -> ViewBinding {
        let out = Arc::clone(self);
        let channel = Channel::new(move |body| {
            if let InvokeResponseBody::Raw(bytes) = body {
                out.output.lock().unwrap().extend_from_slice(&bytes);
            }
            Ok(())
        });
        ViewBinding {
            local_id: local_id.to_string(),
            sink: OutputSink::channel(channel),
            events: Some(Arc::clone(self) as Arc<dyn SessionEvents>),
            on_exit: None,
        }
    }

    fn wait_for_exit(&self, timeout: Duration) -> bool {
        let guard = self.ended.0.lock().unwrap();
        let (guard, _) = self
            .ended
            .1
            .wait_timeout_while(guard, timeout, |done| !*done)
            .unwrap();
        *guard
    }
}

fn test_hello(build: &str, sessions: usize) -> Hello {
    Hello {
        protocol: PROTOCOL,
        build: build.into(),
        pid: 4242,
        sessions,
        encrypts_saved_output: false,
        reports_prompts: false,
        withholds_env: false,
    }
}

fn spawn_mock_ptyd_tcp_server() -> (SocketAddr, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_nodelay(true);
        let mut active: Vec<String> = Vec::new();
        while let Ok(Some((header, payload))) = proto::read_frame(&mut stream) {
            let env: Envelope = match proto::decode(&header) {
                Ok(env) => env,
                Err(_) => break,
            };
            match env.request {
                Request::Hello { .. } => {
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(
                            serde_json::to_value(test_hello("test-ptyd", active.len())).unwrap(),
                        ),
                        error: None,
                    };
                    let _ = proto::write_frame(&mut stream, &reply, b"");
                }
                Request::List => {
                    let list: Vec<TerminalListing> = active
                        .iter()
                        .map(|id| TerminalListing {
                            id: id.clone(),
                            shell: "/bin/sh".into(),
                            cwd: "/srv/repo".into(),
                            repo: "/srv/repo".into(),
                            launcher: None,
                            run_id: None,
                            detached: false,
                            ending: false,
                            parent_session_id: None,
                            title: None,
                            name: None,
                            quiet_ms: None,
                            protected: false,
                            isolation: None,
                        })
                        .collect();
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::to_value(list).unwrap()),
                        error: None,
                    };
                    let _ = proto::write_frame(&mut stream, &reply, b"");
                }
                Request::Spawn { request } => {
                    let sid = request.session_id.clone();
                    if !active.contains(&sid) {
                        active.push(sid.clone());
                    }
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(
                            serde_json::to_value(SpawnReply {
                                spawned: TerminalSpawned {
                                    id: sid.clone(),
                                    shell: "/bin/sh".into(),
                                    cwd: "/srv/repo".into(),
                                    isolation: None,
                                },
                                process: None,
                                process_error: None,
                            })
                            .unwrap(),
                        ),
                        error: None,
                    };
                    let _ = proto::write_frame(&mut stream, &reply, b"");
                    let _ = proto::write_frame(
                        &mut stream,
                        &HostFrame::Output { session: sid },
                        b"hello\r\n\x00\xffworld\n",
                    );
                }
                Request::Attach { session, .. } => {
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(
                            serde_json::to_value(TerminalSpawned {
                                id: session,
                                shell: "/bin/sh".into(),
                                cwd: "/srv/repo".into(),
                                isolation: None,
                            })
                            .unwrap(),
                        ),
                        error: None,
                    };
                    let _ = proto::write_frame(&mut stream, &reply, b"");
                }
                Request::Write { session } => {
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::Value::Null),
                        error: None,
                    };
                    let _ = proto::write_frame(&mut stream, &reply, b"");
                    let _ =
                        proto::write_frame(&mut stream, &HostFrame::Output { session }, &payload);
                }
                Request::Resize { .. } | Request::Ack { .. } => {
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::Value::Null),
                        error: None,
                    };
                    let _ = proto::write_frame(&mut stream, &reply, b"");
                }
                Request::Detach { .. } => {
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::Value::Bool(true)),
                        error: None,
                    };
                    let _ = proto::write_frame(&mut stream, &reply, b"");
                }
                Request::Kill { session } => {
                    active.retain(|s| s != &session);
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::Value::Null),
                        error: None,
                    };
                    let _ = proto::write_frame(&mut stream, &reply, b"");
                    let _ = proto::write_frame(
                        &mut stream,
                        &HostFrame::End {
                            session: session.clone(),
                        },
                        b"",
                    );
                    let _ = proto::write_frame(
                        &mut stream,
                        &HostFrame::Exit {
                            ended: WireEnded {
                                payload: TerminalExitPayload {
                                    id: session,
                                    exit_code: Some(0),
                                    signal: String::new(),
                                    error: None,
                                    reaped: true,
                                    ended_by_gitpulse: true,
                                },
                                ended_by_gitpulse: true,
                                program: "/bin/sh".into(),
                                cwd: "/srv/repo".into(),
                                run_id: None,
                            },
                        },
                        b"",
                    );
                }
                _ => {
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: None,
                        error: Some("unsupported op in mock".into()),
                    };
                    let _ = proto::write_frame(&mut stream, &reply, b"");
                }
            }
        }
    });
    (addr, handle)
}

#[test]
fn platform_supported_is_true_on_unix_and_windows() {
    assert_eq!(platform_supported(), cfg!(any(unix, windows)));
}

#[test]
fn windows_local_ssh_paths_validated_and_normalized() {
    assert!(is_local_ssh_path(r"C:\Users\alice\.ssh\known_hosts"));
    assert!(is_local_ssh_path(r"C:\Users\Alice Smith\.ssh\id_ed25519"));
    assert!(is_local_ssh_path("/Users/alice/.ssh/known_hosts"));
    assert!(!is_local_ssh_path(r"\\server\share\known_hosts"));
    assert!(!is_local_ssh_path(r"\\?\C:\Users\alice\.ssh\id_ed25519"));
    assert!(!is_local_ssh_path(r"\\.\pipe\openssh-ssh-agent"));
    assert!(!is_local_ssh_path(r"C:\Users\alice\"));
    assert!(!is_local_ssh_path(r"C:\Users\alice\\known_hosts"));
    assert!(!is_local_ssh_path(r"relative\path"));

    assert_eq!(
        normalize_ssh_path(r"C:\Users\alice\.ssh\known_hosts"),
        "C:/Users/alice/.ssh/known_hosts"
    );
    assert_eq!(
        format_known_hosts_option(Path::new(r"C:\Users\Alice Smith\.ssh\known_hosts")).unwrap(),
        r#"UserKnownHostsFile="C:/Users/Alice Smith/.ssh/known_hosts""#
    );
    assert!(format_known_hosts_option(Path::new(r"\\server\share\kh")).is_err());
}

#[test]
fn windows_git_ssh_command_and_stdio_forward_argv() {
    let win_env = SshEnv {
        ssh: PathBuf::from(r"C:\Windows\System32\OpenSSH\ssh.exe"),
        config_file: Some(PathBuf::from(r"C:\Users\Alice Smith\.ssh\config")),
        known_hosts_file: Some(PathBuf::from(r"C:\Users\Alice Smith\.ssh\known_hosts")),
        control_dir: None,
    };
    let scrubbed = vec!["SSH_CLIENT".to_string(), "SSH_CONNECTION".to_string()];
    let win_cmd =
        git_ssh_command_for_platform(&win_env, &scrubbed, true).expect("windows core.sshCommand");
    assert!(!win_cmd.contains("/usr/bin/env"));
    assert!(win_cmd.contains("C:/Windows/System32/OpenSSH/ssh.exe"));
    assert!(win_cmd.contains("C:/Users/Alice Smith/.ssh/config"));
    assert!(win_cmd.contains("C:/Users/Alice Smith/.ssh/known_hosts"));
    assert!(win_cmd.contains("RemoteCommand=none"));
    assert!(win_cmd.contains("ControlPath=none"));

    let unix_env = SshEnv {
        ssh: PathBuf::from("/usr/bin/ssh"),
        config_file: None,
        known_hosts_file: Some(PathBuf::from("/tmp/known_hosts")),
        control_dir: None,
    };
    let unix_cmd =
        git_ssh_command_for_platform(&unix_env, &scrubbed, false).expect("unix core.sshCommand");
    assert!(unix_cmd.contains("/usr/bin/env"));
    assert!(unix_cmd.contains("SSH_CLIENT"));

    let argv = stdio_forward_argv(&win_env, "my-box", "127.0.0.1:4242").unwrap();
    assert!(argv.contains(&"-W".to_string()));
    assert!(argv.contains(&"127.0.0.1:4242".to_string()));
    assert!(argv.contains(&"BatchMode=yes".to_string()));
    assert!(argv.contains(&"RemoteCommand=none".to_string()));
    assert!(argv.contains(&"ControlPath=none".to_string()));
}

#[test]
fn protocol_6_and_takeover_constants_cross_platform_binary_fidelity() {
    assert_eq!(PROTOCOL, 6);
    assert!(!IN_USE.is_empty());
    assert!(!TAKEN_OVER.is_empty());
    assert!(!RESPECT_ENV.is_empty());

    let mut wire = Vec::new();
    let payload: Vec<u8> = (0u8..=255u8)
        .chain(b"\r\n\n\r\0\x1b[31mhi\x1b[0m\r\n".iter().copied())
        .collect();
    let env = Envelope {
        id: 7,
        request: Request::Write {
            session: "wl-0123456789abcdef".into(),
        },
    };
    proto::write_frame(&mut wire, &env, &payload).unwrap();
    let mut cursor = Cursor::new(wire);
    let (header, got_payload) = proto::read_frame(&mut cursor).unwrap().unwrap();
    let decoded: Envelope = proto::decode(&header).unwrap();
    assert_eq!(decoded, env);
    assert_eq!(got_payload, payload);
    const {
        assert!(MAX_HEADER_BYTES > 0 && MAX_PAYLOAD_BYTES >= 64 * 1024);
    }
}

#[test]
fn remote_ptyd_client_loopback_tcp_full_lifecycle_and_hello_latency() {
    let remote_sid = "wl-0123456789abcdef";
    let (addr, server) = spawn_mock_ptyd_tcp_server();

    let t0 = Instant::now();
    let client = RemotePtydClient::connect_loopback_tcp(addr, "win-tcp", "/opt/waylode-ptyd")
        .expect("loopback TCP Hello handshake succeeds");
    let hello_us = t0.elapsed().as_micros();
    eprintln!("HELLO_LATENCY_US={hello_us}");

    assert!(client.is_alive());
    assert!(client.answers());
    assert!(client.list().unwrap().is_empty());

    let tab = Arc::new(CaptureTab::default());
    let spawned = client
        .spawn(
            SpawnRequest {
                session_id: remote_sid.into(),
                place: Place::Repo {
                    repo_path: "/srv/repo".into(),
                    start_dir: None,
                },
                rows: 24,
                cols: 80,
                program: Some("/bin/sh".into()),
                args: None,
                env: None,
                run_id: None,
                parent_session_id: None,
                child_launcher: None,
                child_title: None,
                token_hash_hex: None,
                isolation: None,
            },
            tab.bind("tab-1"),
        )
        .unwrap();
    assert_eq!(spawned.id, "tab-1");
    assert_eq!(client.list().unwrap().len(), 1);

    client.write(remote_sid, b"echo\r\n\x00ok").unwrap();
    client.resize(remote_sid, 40, 120).unwrap();
    client.ack(remote_sid, 16).unwrap();

    let tab2 = Arc::new(CaptureTab::default());
    let attached = client
        .attach(remote_sid, 40, 120, tab2.bind("tab-2"))
        .unwrap();
    assert_eq!(attached.id, "tab-2");
    assert!(tab.wait_for_exit(Duration::from_secs(2)));

    client.kill(remote_sid).unwrap();
    assert!(tab2.wait_for_exit(Duration::from_secs(2)));
    assert!(client.list().unwrap().is_empty());

    client.close();
    assert!(!client.is_alive());
    server.join().unwrap();
}

#[test]
fn remote_ptyd_client_loopback_tcp_rejects_non_loopback_and_unblocks_silent_reader_on_close() {
    let non_loopback: SocketAddr = "192.0.2.1:2222".parse().unwrap();
    let err =
        RemotePtydClient::connect_loopback_tcp(non_loopback, "remote-tcp", "/opt/waylode-ptyd")
            .unwrap_err();
    assert_eq!(err.code, Code::InvalidConfig);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (header, _) = proto::read_frame(&mut stream).unwrap().unwrap();
        let env: Envelope = proto::decode(&header).unwrap();
        let reply = HostFrame::Reply {
            id: env.id,
            ok: Some(serde_json::to_value(test_hello("silent", 0)).unwrap()),
            error: None,
        };
        proto::write_frame(&mut stream, &reply, b"").unwrap();
        let (header, _) = proto::read_frame(&mut stream).unwrap().unwrap();
        let env: Envelope = proto::decode(&header).unwrap();
        let reply = HostFrame::Reply {
            id: env.id,
            ok: Some(serde_json::Value::Bool(false)),
            error: None,
        };
        proto::write_frame(&mut stream, &reply, b"").unwrap();
        let (header, _) = proto::read_frame(&mut stream).unwrap().unwrap();
        let env: Envelope = proto::decode(&header).unwrap();
        let reply = HostFrame::Reply {
            id: env.id,
            ok: Some(
                serde_json::to_value(TerminalSpawned {
                    id: "wl-0123456789abcdef".into(),
                    shell: "/bin/sh".into(),
                    cwd: "/srv/repo".into(),
                    isolation: None,
                })
                .unwrap(),
            ),
            error: None,
        };
        proto::write_frame(&mut stream, &reply, b"").unwrap();
        let _ = release_rx.recv_timeout(Duration::from_secs(5));
    });

    let client =
        RemotePtydClient::connect_loopback_tcp(addr, "silent-tcp", "/opt/waylode-ptyd").unwrap();
    let tab = Arc::new(CaptureTab::default());
    client
        .attach("wl-0123456789abcdef", 24, 80, tab.bind("tab-silent"))
        .unwrap();

    let close_start = Instant::now();
    client.close();
    assert!(
        tab.wait_for_exit(Duration::from_secs(2)),
        "reader thread did not unblock after loopback socket shutdown"
    );
    assert!(close_start.elapsed() < Duration::from_secs(2));
    let _ = release_tx.send(());
    server.join().unwrap();
}

#[test]
fn select_transport_prefers_waylode_ptyd_with_tmux_fallback() {
    let with_ptyd = Tools {
        git: "/usr/bin/git".into(),
        git_receive_pack: "/usr/bin/git-receive-pack".into(),
        git_upload_pack: "/usr/bin/git-upload-pack".into(),
        tmux: "/usr/bin/tmux".into(),
        waylode_ptyd: Some("/usr/local/bin/waylode-ptyd".into()),
        claude: None,
        codex: None,
        login_path: "/usr/local/bin:/usr/bin:/bin".into(),
        claude_version: None,
        claude_signed_in: None,
    };
    assert_eq!(
        select_transport(&with_ptyd).unwrap(),
        SessionTransport::WaylodePtyd("/usr/local/bin/waylode-ptyd")
    );

    let tmux_only = Tools {
        waylode_ptyd: None,
        ..with_ptyd
    };
    assert_eq!(
        select_transport(&tmux_only).unwrap(),
        SessionTransport::Tmux("/usr/bin/tmux")
    );
}
