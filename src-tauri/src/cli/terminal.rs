//! `waylode attach`, `waylode sessions`, and `waylode tui` CLI commands.
//!
//! Powered by [`waylode_ptyd_client`] over either the local `waylode-ptyd`
//! Unix socket or a remote `ssh <host> waylode-ptyd connect` exec pipe.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use waylode_ptyd_client::{
    discover_local_socket, AttachOptions, AttachOutcome, ConnectOptions, Endpoint, PtydClient,
    SessionSummary, SshTarget,
};
use waylode_ptyd_proto::{CapabilityFlags, ClientRole, PROTOCOL};

/// Resolves the [`Endpoint`] for local or SSH `waylode-ptyd` attachment.
fn resolve_endpoint(ssh: Option<&str>, dir: Option<&str>) -> Result<Endpoint, String> {
    if let Some(host) = ssh {
        let mut target = SshTarget::new(host);
        if let Some(remote_dir) = dir.map(str::trim).filter(|s| !s.is_empty()) {
            target = target.with_remote_dir(remote_dir);
        }
        return Ok(Endpoint::Ssh(target));
    }
    let host_dir = match dir {
        Some(custom) => PathBuf::from(custom),
        None => default_ptyd_dir()?,
    };
    let sock = discover_local_socket(&host_dir)
        .unwrap_or_else(|| host_dir.join(format!("ptyd-v{PROTOCOL}.sock")));
    Ok(Endpoint::LocalSocket(sock))
}

fn connect_options_for_mode(read_only: bool) -> ConnectOptions {
    if read_only {
        ConnectOptions::read_only()
    } else {
        ConnectOptions {
            role: ClientRole::Controller,
            capabilities: CapabilityFlags::CONTROLLER_ALL,
            ..ConnectOptions::default()
        }
    }
}

fn exit_code_for_attach_outcome(target_session: &str, outcome: AttachOutcome) -> i32 {
    match outcome {
        AttachOutcome::Detached => {
            eprintln!("\r\n[detached from session '{target_session}']");
            0
        }
        AttachOutcome::SessionEnded => {
            eprintln!("\r\n[session '{target_session}' ended]");
            0
        }
        AttachOutcome::ConnectionClosed => {
            eprintln!("\r\n[waylode-ptyd connection closed]");
            1
        }
    }
}

#[cfg(unix)]
fn default_ptyd_dir() -> Result<PathBuf, String> {
    waylode_lib::terminal::host::default_dir().ok_or_else(|| {
        "could not determine Waylode config directory; pass --dir <path>".to_string()
    })
}

#[cfg(not(unix))]
fn default_ptyd_dir() -> Result<PathBuf, String> {
    Err("local waylode-ptyd Unix sockets are only supported on Unix; pass --ssh <host>".to_string())
}

/// Lists active `waylode-ptyd` sessions (`waylode sessions`).
pub fn run_sessions(ssh: Option<&str>, dir: Option<&str>, json: bool) -> i32 {
    let endpoint = match resolve_endpoint(ssh, dir) {
        Ok(ep) => ep,
        Err(err) => {
            eprintln!("waylode sessions: {err}");
            return 1;
        }
    };
    let mut client = match PtydClient::connect(&endpoint, &ConnectOptions::read_only()) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("waylode sessions: failed to connect to waylode-ptyd: {err}");
            return 1;
        }
    };
    let sessions = match client.list_sessions() {
        Ok(list) => list,
        Err(err) => {
            eprintln!("waylode sessions: {err}");
            return 1;
        }
    };
    if json {
        match serde_json::to_string_pretty(&sessions) {
            Ok(rendered) => {
                println!("{rendered}");
                return 0;
            }
            Err(err) => {
                eprintln!("waylode sessions: failed to serialize JSON: {err}");
                return 1;
            }
        }
    }
    print_sessions_table(&sessions);
    0
}

fn print_sessions_table(sessions: &[SessionSummary]) {
    if sessions.is_empty() {
        println!("No active waylode-ptyd sessions.");
        return;
    }
    println!("{:<24} {:<16} CWD", "SESSION", "SHELL");
    for s in sessions {
        let shell = s
            .shell
            .rsplit('/')
            .next()
            .filter(|n| !n.is_empty())
            .unwrap_or(&s.shell);
        println!("{:<24} {:<16} {}", s.id, shell, s.cwd);
    }
}

/// Attaches the current terminal to a `waylode-ptyd` session (`waylode attach`).
pub fn run_attach(
    session_id: Option<&str>,
    ssh: Option<&str>,
    dir: Option<&str>,
    read_only: bool,
) -> i32 {
    let endpoint = match resolve_endpoint(ssh, dir) {
        Ok(ep) => ep,
        Err(err) => {
            eprintln!("waylode attach: {err}");
            return 1;
        }
    };
    let opts = connect_options_for_mode(read_only);
    let mut client = match PtydClient::connect(&endpoint, &opts) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("waylode attach: failed to connect to waylode-ptyd: {err}");
            return 1;
        }
    };
    let target_session = match session_id {
        Some(id) => id.to_string(),
        None => match client.list_sessions() {
            Ok(list) if list.len() == 1 => list[0].id.clone(),
            Ok(list) if list.is_empty() => {
                eprintln!("waylode attach: no active terminal sessions found");
                return 1;
            }
            Ok(list) => {
                eprintln!("waylode attach: multiple sessions active; pass <session-id>:");
                print_sessions_table(&list);
                return 2;
            }
            Err(err) => {
                eprintln!("waylode attach: failed to list sessions: {err}");
                return 1;
            }
        },
    };
    let attach_opts = AttachOptions {
        read_only,
        ..AttachOptions::default()
    };
    match client.attach_interactive(&target_session, &attach_opts) {
        Ok(outcome) => exit_code_for_attach_outcome(&target_session, outcome),
        Err(err) => {
            eprintln!("waylode attach: {err}");
            1
        }
    }
}

/// Interactive terminal session picker and attach loop (`waylode tui`).
///
/// Reuses one persistent [`PtydClient`] connection across session listing,
/// attachment, detach, and switching to another session.
pub fn run_tui(ssh: Option<&str>, dir: Option<&str>, read_only: bool) -> i32 {
    let endpoint = match resolve_endpoint(ssh, dir) {
        Ok(ep) => ep,
        Err(err) => {
            eprintln!("waylode tui: {err}");
            return 1;
        }
    };
    let opts = connect_options_for_mode(read_only);
    let mut client = match PtydClient::connect(&endpoint, &opts) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("waylode tui: failed to connect to waylode-ptyd: {err}");
            return 1;
        }
    };
    let attach_opts = AttachOptions {
        read_only,
        ..AttachOptions::default()
    };
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    run_tui_loop(
        &mut client,
        &attach_opts,
        &mut stdin,
        &mut stdout,
        |c, sid, aopts| c.attach_interactive(sid, aopts),
    )
}

fn run_tui_loop<R, W, A>(
    client: &mut PtydClient,
    attach_opts: &AttachOptions,
    input: &mut R,
    output: &mut W,
    mut attach_fn: A,
) -> i32
where
    R: BufRead,
    W: Write,
    A: FnMut(
        &mut PtydClient,
        &str,
        &AttachOptions,
    ) -> Result<AttachOutcome, waylode_ptyd_client::ClientError>,
{
    let mut line = String::new();
    loop {
        let sessions = match client.list_sessions() {
            Ok(list) => list,
            Err(err) => {
                eprintln!("waylode tui: {err}");
                return 1;
            }
        };

        if sessions.is_empty() {
            let _ = writeln!(output, "No active waylode-ptyd sessions.");
            let _ = output.flush();
            return 0;
        }

        let _ = writeln!(
            output,
            "Active waylode-ptyd sessions (detach with Ctrl-] d or Ctrl-] .):"
        );
        for (idx, s) in sessions.iter().enumerate() {
            let _ = writeln!(output, "  [{}] {}  ({})", idx + 1, s.id, s.cwd);
        }
        let _ = write!(
            output,
            "Select session [1-{}] (r to refresh, q to quit): ",
            sessions.len()
        );
        let _ = output.flush();

        line.clear();
        match input.read_line(&mut line) {
            Ok(0) => return 0,
            Ok(_) => {}
            Err(_) => return 1,
        }
        let choice = line.trim();
        if choice.is_empty() || choice.eq_ignore_ascii_case("q") {
            return 0;
        }
        if choice.eq_ignore_ascii_case("r") {
            continue;
        }
        let selected_id = match choice.parse::<usize>() {
            Ok(n) if (1..=sessions.len()).contains(&n) => sessions[n - 1].id.clone(),
            _ => {
                eprintln!("waylode tui: invalid selection {choice:?}");
                return 2;
            }
        };

        match attach_fn(client, &selected_id, attach_opts) {
            Ok(AttachOutcome::Detached) => {
                eprintln!("\r\n[detached from session '{selected_id}']");
            }
            Ok(AttachOutcome::SessionEnded) => {
                eprintln!("\r\n[session '{selected_id}' ended]");
            }
            Ok(AttachOutcome::ConnectionClosed) => {
                eprintln!("\r\n[waylode-ptyd connection closed]");
                return 1;
            }
            Err(err) => {
                eprintln!("waylode tui: {err}");
                return 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn resolve_endpoint_forwards_dir_for_ssh_and_discovers_local_socket() {
        let ep = resolve_endpoint(Some("dev@box"), Some("/srv/ptyd")).unwrap();
        match ep {
            Endpoint::Ssh(target) => {
                assert_eq!(target.host, "dev@box");
                assert_eq!(target.remote_dir.as_deref(), Some("/srv/ptyd"));
            }
            other => panic!("expected SSH endpoint, got {other:?}"),
        }

        let dir = tempfile::tempdir().unwrap();
        let v6_sock = dir.path().join("ptyd-v6.sock");
        std::fs::write(&v6_sock, b"").unwrap();
        let local_ep = resolve_endpoint(None, Some(dir.path().to_str().unwrap())).unwrap();
        assert_eq!(local_ep, Endpoint::LocalSocket(v6_sock));
    }

    #[test]
    fn attach_outcome_connection_closed_returns_nonzero_exit_code() {
        assert_eq!(
            exit_code_for_attach_outcome("s1", AttachOutcome::Detached),
            0
        );
        assert_eq!(
            exit_code_for_attach_outcome("s1", AttachOutcome::SessionEnded),
            0
        );
        assert_ne!(
            exit_code_for_attach_outcome("s1", AttachOutcome::ConnectionClosed),
            0
        );
    }

    #[cfg(unix)]
    #[test]
    fn tui_loop_reuses_single_client_across_multiple_list_and_attach_cycles() {
        use std::os::unix::net::UnixStream;
        use waylode_ptyd_proto::{self as proto, Envelope, Hello, HostFrame, Request};

        let (client_sock, mut daemon_sock) = UnixStream::pair().unwrap();
        let daemon = std::thread::spawn(move || {
            let mut reader = io::BufReader::new(daemon_sock.try_clone().unwrap());
            let mut list_count = 0usize;
            while let Some((hdr, _)) = proto::read_frame(&mut reader).unwrap() {
                let env: Envelope = proto::decode(&hdr).unwrap();
                match env.request {
                    Request::HelloPeer { .. } => {
                        let reply = HostFrame::<
                            serde_json::Value,
                            serde_json::Value,
                            serde_json::Value,
                        >::Reply {
                            id: env.id,
                            ok: Some(
                                serde_json::to_value(Hello {
                                    protocol: PROTOCOL,
                                    build: "test".into(),
                                    pid: 1,
                                    sessions: 2,
                                    negotiated_protocol: Some(PROTOCOL),
                                    granted_capabilities: Some(CapabilityFlags::CONTROLLER_ALL),
                                })
                                .unwrap(),
                            ),
                            error: None,
                        };
                        proto::write_frame(&mut daemon_sock, &reply, b"").unwrap();
                    }
                    Request::List => {
                        list_count += 1;
                        let reply = HostFrame::<
                            serde_json::Value,
                            serde_json::Value,
                            serde_json::Value,
                        >::Reply {
                            id: env.id,
                            ok: Some(serde_json::json!([
                                {"id": "term-a", "shell": "/bin/sh", "cwd": "/tmp/a"},
                                {"id": "term-b", "shell": "/bin/sh", "cwd": "/tmp/b"}
                            ])),
                            error: None,
                        };
                        proto::write_frame(&mut daemon_sock, &reply, b"").unwrap();
                    }
                    _ => {}
                }
            }
            list_count
        });

        let writer_sock = client_sock.try_clone().unwrap();
        let mut client = PtydClient::from_stream(
            Box::new(client_sock),
            Box::new(writer_sock),
            None,
            &ConnectOptions::default(),
        )
        .unwrap();

        let mut input = Cursor::new(b"1\n2\nq\n".to_vec());
        let mut output = Vec::new();
        let mut attached = Vec::new();
        let code = run_tui_loop(
            &mut client,
            &AttachOptions::default(),
            &mut input,
            &mut output,
            |_c, sid, _opts| {
                attached.push(sid.to_string());
                Ok(AttachOutcome::Detached)
            },
        );
        drop(client);
        let list_count = daemon.join().unwrap();

        assert_eq!(code, 0);
        assert_eq!(attached, vec!["term-a", "term-b"]);
        assert_eq!(list_count, 3);
    }
}
