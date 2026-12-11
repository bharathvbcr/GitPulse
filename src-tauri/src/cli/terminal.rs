//! `waylode attach`, `waylode sessions`, and `waylode tui` CLI commands.
//!
//! Powered by [`waylode_ptyd_client`] over either the local `waylode-ptyd`
//! Unix socket or a remote `ssh <host> waylode-ptyd connect` exec pipe.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use waylode_ptyd_client::{
    AttachOptions, AttachOutcome, ConnectOptions, Endpoint, PtydClient, SessionSummary, SshTarget,
};
use waylode_ptyd_proto::{CapabilityFlags, ClientRole, PROTOCOL};

/// Resolves the [`Endpoint`] for local or SSH `waylode-ptyd` attachment.
fn resolve_endpoint(ssh: Option<&str>, dir: Option<&str>) -> Result<Endpoint, String> {
    if let Some(host) = ssh {
        return Ok(Endpoint::Ssh(SshTarget::new(host)));
    }
    let host_dir = match dir {
        Some(custom) => PathBuf::from(custom),
        None => default_ptyd_dir()?,
    };
    let sock = host_dir.join(format!("ptyd-v{PROTOCOL}.sock"));
    Ok(Endpoint::LocalSocket(sock))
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
    let opts = if read_only {
        ConnectOptions::read_only()
    } else {
        ConnectOptions {
            role: ClientRole::Controller,
            capabilities: CapabilityFlags::CONTROLLER_ALL,
            ..ConnectOptions::default()
        }
    };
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
        Ok(AttachOutcome::Detached) => {
            eprintln!("\r\n[detached from session '{target_session}']");
            0
        }
        Ok(AttachOutcome::SessionEnded) => {
            eprintln!("\r\n[session '{target_session}' ended]");
            0
        }
        Ok(AttachOutcome::ConnectionClosed) => {
            eprintln!("\r\n[waylode-ptyd connection closed]");
            0
        }
        Err(err) => {
            eprintln!("waylode attach: {err}");
            1
        }
    }
}

/// Interactive terminal session picker and attach loop (`waylode tui`).
pub fn run_tui(ssh: Option<&str>, dir: Option<&str>, read_only: bool) -> i32 {
    let endpoint = match resolve_endpoint(ssh, dir) {
        Ok(ep) => ep,
        Err(err) => {
            eprintln!("waylode tui: {err}");
            return 1;
        }
    };
    let mut client = match PtydClient::connect(&endpoint, &ConnectOptions::read_only()) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("waylode tui: failed to connect to waylode-ptyd: {err}");
            return 1;
        }
    };
    let sessions = match client.list_sessions() {
        Ok(list) => list,
        Err(err) => {
            eprintln!("waylode tui: {err}");
            return 1;
        }
    };
    drop(client);

    if sessions.is_empty() {
        println!("No active waylode-ptyd sessions.");
        return 0;
    }
    if sessions.len() == 1 {
        return run_attach(Some(&sessions[0].id), ssh, dir, read_only);
    }

    println!("Active waylode-ptyd sessions (detach with Ctrl-] d or Ctrl-] .):");
    for (idx, s) in sessions.iter().enumerate() {
        println!("  [{}] {}  ({})", idx + 1, s.id, s.cwd);
    }
    print!("Select session [1-{}] (or q to quit): ", sessions.len());
    let _ = io::stdout().flush();

    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line).is_err() {
        return 1;
    }
    let choice = line.trim();
    if choice.is_empty() || choice.eq_ignore_ascii_case("q") {
        return 0;
    }
    match choice.parse::<usize>() {
        Ok(n) if (1..=sessions.len()).contains(&n) => {
            run_attach(Some(&sessions[n - 1].id), ssh, dir, read_only)
        }
        _ => {
            eprintln!("waylode tui: invalid selection {choice:?}");
            2
        }
    }
}
