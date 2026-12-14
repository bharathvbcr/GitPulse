//! `waylode-ptyd` — the process that holds Waylode's terminals.
//!
//! On Unix the app starts it unconditionally (in a session of its own) and
//! talks to it over a private unix socket. Because the PTY masters live here,
//! a Waylode that quits, crashes or is killed takes no terminal with it; the
//! next Waylode finds them again. See `docs/TERMINAL_HOST.md`.
//!
//! It is not meant to be run by hand, but it can be: `--dir` names the host
//! directory (socket, lock, receipts, transcripts), and a host with no app and no sessions
//! for `--idle-exit-ms` exits on its own.

use std::time::Duration;

const USAGE: &str = "\
waylode-ptyd — Waylode terminal host

USAGE:
    waylode-ptyd [--dir <PATH>] [--idle-exit-ms <MS>]
    waylode-ptyd [--dir <PATH>] list
    waylode-ptyd [--dir <PATH>] kill --session <ID>
    waylode-ptyd [--dir <PATH>] attach --session <ID> [--existing | --command <PROG> [ARGS...]]

OPTIONS:
    --dir <PATH>          The host directory (default: Waylode's config directory, pty-host)
    --idle-exit-ms <MS>   Exit after this long with no app and no sessions
                          (default 30000, min 1000, max 3600000)
    --version             Print the build and protocol, and exit
    --help                Print this message

EXIT:
    0  idle, or retired by a newer app
    1  could not start (directory, socket, receipts)
    2  the arguments could not be understood, or this platform has no host
    3  another host already serves this protocol in that directory
";

const MIN_IDLE_EXIT: Duration = Duration::from_secs(1);
const MAX_IDLE_EXIT: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, PartialEq)]
enum Parsed {
    Help,
    Version,
    Run {
        dir: Option<std::path::PathBuf>,
        idle_exit: Option<Duration>,
    },
    List {
        dir: Option<std::path::PathBuf>,
    },
    Kill {
        dir: Option<std::path::PathBuf>,
        session: String,
    },
    Attach {
        dir: Option<std::path::PathBuf>,
        session: String,
        existing: bool,
        command: Vec<String>,
    },
    Error(String),
}

fn resolve_cli_dir(raw: &str, allow_relative: bool) -> Result<std::path::PathBuf, String> {
    let path = std::path::Path::new(raw);
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    if allow_relative {
        if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            return Ok(std::path::PathBuf::from(home).join(path));
        }
    }
    Err(format!("--dir must be an absolute path, not {raw:?}"))
}

fn parse(argv: &[String]) -> Parsed {
    let mut dir: Option<String> = None;
    let mut idle_exit = None;
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--help" | "-h" => return Parsed::Help,
            "--version" => return Parsed::Version,
            "--dir" => match argv.get(i + 1) {
                Some(path) => {
                    dir = Some(path.clone());
                    i += 2;
                }
                None => return Parsed::Error("--dir needs a path".into()),
            },
            "--idle-exit-ms" => match argv.get(i + 1).and_then(|ms| ms.parse::<u64>().ok()) {
                Some(ms) => {
                    let wanted = Duration::from_millis(ms);
                    if !(MIN_IDLE_EXIT..=MAX_IDLE_EXIT).contains(&wanted) {
                        return Parsed::Error(format!(
                            "--idle-exit-ms must be between {} and {}",
                            MIN_IDLE_EXIT.as_millis(),
                            MAX_IDLE_EXIT.as_millis()
                        ));
                    }
                    idle_exit = Some(wanted);
                    i += 2;
                }
                None => {
                    return Parsed::Error("--idle-exit-ms needs a number of milliseconds".into())
                }
            },
            "list" => {
                if i + 1 != argv.len() {
                    return Parsed::Error(format!("unexpected argument {:?}", argv[i + 1]));
                }
                let resolved = match dir.as_deref() {
                    Some(raw) => match resolve_cli_dir(raw, true) {
                        Ok(p) => Some(p),
                        Err(e) => return Parsed::Error(e),
                    },
                    None => None,
                };
                return Parsed::List { dir: resolved };
            }
            "kill" => {
                let mut session = None;
                let mut j = i + 1;
                while j < argv.len() {
                    match argv[j].as_str() {
                        "--session" => match argv.get(j + 1) {
                            Some(s) => {
                                session = Some(s.clone());
                                j += 2;
                            }
                            None => return Parsed::Error("--session needs an id".into()),
                        },
                        other => return Parsed::Error(format!("unexpected argument {other:?}")),
                    }
                }
                let Some(session) = session else {
                    return Parsed::Error("kill requires --session <ID>".into());
                };
                let resolved = match dir.as_deref() {
                    Some(raw) => match resolve_cli_dir(raw, true) {
                        Ok(p) => Some(p),
                        Err(e) => return Parsed::Error(e),
                    },
                    None => None,
                };
                return Parsed::Kill {
                    dir: resolved,
                    session,
                };
            }
            "attach" => {
                let mut session = None;
                let mut existing = false;
                let mut command = Vec::new();
                let mut j = i + 1;
                while j < argv.len() {
                    match argv[j].as_str() {
                        "--existing" => {
                            existing = true;
                            j += 1;
                        }
                        "--session" => match argv.get(j + 1) {
                            Some(s) => {
                                session = Some(s.clone());
                                j += 2;
                            }
                            None => return Parsed::Error("--session needs an id".into()),
                        },
                        "--command" => {
                            command.extend(argv[j + 1..].iter().cloned());
                            break;
                        }
                        other => return Parsed::Error(format!("unexpected argument {other:?}")),
                    }
                }
                let Some(session) = session else {
                    return Parsed::Error("attach requires --session <ID>".into());
                };
                if existing && !command.is_empty() {
                    return Parsed::Error("attach --existing cannot take --command".into());
                }
                let resolved = match dir.as_deref() {
                    Some(raw) => match resolve_cli_dir(raw, true) {
                        Ok(p) => Some(p),
                        Err(e) => return Parsed::Error(e),
                    },
                    None => None,
                };
                return Parsed::Attach {
                    dir: resolved,
                    session,
                    existing,
                    command,
                };
            }
            other => return Parsed::Error(format!("unexpected argument {other:?}")),
        }
    }
    let resolved = match dir.as_deref() {
        Some(raw) => match resolve_cli_dir(raw, false) {
            Ok(p) => Some(p),
            Err(e) => return Parsed::Error(e),
        },
        None => None,
    };
    Parsed::Run {
        dir: resolved,
        idle_exit,
    }
}

fn main() {
    // From the per-user spawn budget every GitPulse process shares, before any
    // spawn builds the gate.
    waylode_lib::engine::process::run_process_with_shared_spawn_budget();
    waylode_lib::logging::init();
    waylode_lib::logging::install_panic_hook();
    // Two descriptors per terminal, for every terminal the user has open.
    log::info!(target: "setup", "{}", waylode_lib::limits::raise_open_file_limit().describe());
    // A signal stops every session with the hangup grace and records each
    // exit (the shutdown hook `serve` registers), then exits.
    let signals = waylode_lib::procguard::install_signal_handlers();
    signals.log_setup();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let code = match parse(&argv) {
        Parsed::Help => {
            print!("{USAGE}");
            0
        }
        Parsed::Version => {
            #[cfg(unix)]
            let protocol = waylode_lib::terminal::host::PROTOCOL.to_string();
            #[cfg(not(unix))]
            let protocol = "none".to_string();
            println!(
                "waylode-ptyd {} protocol {protocol}",
                env!("CARGO_PKG_VERSION")
            );
            0
        }
        Parsed::Error(reason) => {
            eprintln!("waylode-ptyd: {reason}; run waylode-ptyd --help for usage");
            2
        }
        Parsed::Run { dir, idle_exit } => run(dir, idle_exit),
        Parsed::List { dir } => run_list(dir),
        Parsed::Kill { dir, session } => run_kill(dir, &session),
        Parsed::Attach {
            dir,
            session,
            existing,
            command,
        } => run_attach(dir, &session, existing, &command),
    };
    waylode_lib::procguard::exit(code);
}

#[cfg(unix)]
fn connect_host(dir: &std::path::Path) -> Result<std::os::unix::net::UnixStream, String> {
    use waylode_lib::terminal::host::{self, proto};
    let socket = dir.join(host::socket_name(host::PROTOCOL));
    let mut stream = std::os::unix::net::UnixStream::connect(&socket)
        .map_err(|e| format!("no host running in {} ({e})", dir.display()))?;
    proto::write_frame(
        &mut stream,
        &proto::Envelope {
            id: 1,
            request: proto::Request::Hello {
                protocol: host::PROTOCOL,
                build: env!("CARGO_PKG_VERSION").to_owned(),
            },
        },
        &[],
    )
    .map_err(|e| format!("handshake write failed: {e}"))?;
    let (hdr, _) = proto::read_frame(&mut stream)
        .map_err(|e| format!("handshake read failed: {e}"))?
        .ok_or_else(|| "host closed connection during handshake".to_string())?;
    let frame: proto::HostFrame = proto::decode(&hdr).map_err(|e| e.to_string())?;
    match frame {
        proto::HostFrame::Reply {
            ok: Some(_),
            error: None,
            ..
        } => Ok(stream),
        proto::HostFrame::Reply { error: Some(e), .. } => Err(e),
        _ => Err("unexpected handshake reply from host".into()),
    }
}

#[cfg(unix)]
fn call_host(
    stream: &mut std::os::unix::net::UnixStream,
    id: u64,
    request: waylode_lib::terminal::host::proto::Request,
) -> Result<serde_json::Value, String> {
    use waylode_lib::terminal::host::proto;
    proto::write_frame(stream, &proto::Envelope { id, request }, &[])
        .map_err(|e| format!("request write failed: {e}"))?;
    loop {
        let (hdr, _) = proto::read_frame(stream)
            .map_err(|e| format!("reply read failed: {e}"))?
            .ok_or_else(|| "host closed connection".to_string())?;
        let frame: proto::HostFrame = proto::decode(&hdr).map_err(|e| e.to_string())?;
        if let proto::HostFrame::Reply {
            id: rid, ok, error, ..
        } = frame
        {
            if rid == id {
                return match (ok, error) {
                    (Some(v), _) => Ok(v),
                    (_, Some(e)) => Err(e),
                    _ => Err("empty reply from host".into()),
                };
            }
        }
    }
}

#[cfg(unix)]
fn run_list(dir: Option<std::path::PathBuf>) -> i32 {
    let Some(dir) = dir.or_else(waylode_lib::terminal::host::default_dir) else {
        eprintln!("waylode-ptyd: host directory unavailable");
        return 1;
    };
    let mut stream = match connect_host(&dir) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("waylode-ptyd: {e}");
            return 1;
        }
    };
    match call_host(
        &mut stream,
        2,
        waylode_lib::terminal::host::proto::Request::List,
    ) {
        Ok(val) => {
            if let Ok(list) =
                serde_json::from_value::<Vec<waylode_lib::terminal::TerminalListing>>(val)
            {
                for item in list {
                    println!("{}", item.id);
                }
            }
            0
        }
        Err(e) => {
            eprintln!("waylode-ptyd: {e}");
            1
        }
    }
}

#[cfg(unix)]
fn run_kill(dir: Option<std::path::PathBuf>, session: &str) -> i32 {
    let Some(dir) = dir.or_else(waylode_lib::terminal::host::default_dir) else {
        eprintln!("waylode-ptyd: host directory unavailable");
        return 1;
    };
    let mut stream = match connect_host(&dir) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("waylode-ptyd: {e}");
            return 1;
        }
    };
    match call_host(
        &mut stream,
        2,
        waylode_lib::terminal::host::proto::Request::Kill {
            session: session.to_owned(),
        },
    ) {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("waylode-ptyd: {e}");
            1
        }
    }
}

#[cfg(unix)]
fn run_attach(
    dir: Option<std::path::PathBuf>,
    session: &str,
    existing: bool,
    command: &[String],
) -> i32 {
    use waylode_lib::terminal::host::{self, proto};
    let Some(dir) = dir.or_else(host::default_dir) else {
        eprintln!("waylode-ptyd: host directory unavailable");
        return 1;
    };
    let mut stream = match connect_host(&dir) {
        Ok(s) => s,
        Err(e) if existing => {
            eprintln!("waylode-ptyd: session not found: {session} ({e})");
            return 1;
        }
        Err(_) => {
            // Start a background host in `dir` and wait briefly for its socket.
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe)
                    .arg("--dir")
                    .arg(&dir)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
            }
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                match connect_host(&dir) {
                    Ok(s) => break s,
                    Err(e) if std::time::Instant::now() >= deadline => {
                        eprintln!("waylode-ptyd: {e}");
                        return 1;
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
            }
        }
    };

    if let Err(attach_err) = call_host(
        &mut stream,
        2,
        proto::Request::Attach {
            session: session.to_owned(),
            rows: 24,
            cols: 80,
        },
    ) {
        if existing || command.is_empty() {
            eprintln!("waylode-ptyd: session not found: {session} ({attach_err})");
            return 1;
        }
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "/".into());
        let spawn_req = waylode_lib::terminal::SpawnRequest {
            session_id: session.to_owned(),
            place: waylode_lib::terminal::Place::Task { cwd },
            rows: 24,
            cols: 80,
            program: Some(command[0].clone()),
            args: Some(command[1..].to_vec()),
            env: None,
            run_id: None,
            parent_session_id: None,
            child_launcher: None,
            child_title: None,
            token_hash_hex: None,
            isolation: None,
        };
        if let Err(e) = call_host(&mut stream, 3, proto::Request::Spawn { request: spawn_req }) {
            eprintln!("waylode-ptyd: failed to spawn {session}: {e}");
            return 1;
        }
    }
    // Stream output frames until End or Exit.
    use std::io::Write as _;
    let mut stdout = std::io::stdout();
    while let Ok(Some((hdr, payload))) = proto::read_frame(&mut stream) {
        if let Ok(frame) = proto::decode::<proto::HostFrame>(&hdr) {
            match frame {
                proto::HostFrame::Output { session: s } if s == session => {
                    let _ = stdout.write_all(&payload);
                    let _ = stdout.flush();
                }
                proto::HostFrame::End { session: s } if s == session => break,
                proto::HostFrame::Exit { ended } if ended.payload.id == session => break,
                _ => {}
            }
        }
    }
    0
}

#[cfg(not(unix))]
fn run_list(_dir: Option<std::path::PathBuf>) -> i32 {
    eprintln!("waylode-ptyd: this platform has no terminal host");
    2
}

#[cfg(not(unix))]
fn run_kill(_dir: Option<std::path::PathBuf>, _session: &str) -> i32 {
    eprintln!("waylode-ptyd: this platform has no terminal host");
    2
}

#[cfg(not(unix))]
fn run_attach(
    _dir: Option<std::path::PathBuf>,
    _session: &str,
    _existing: bool,
    _command: &[String],
) -> i32 {
    eprintln!("waylode-ptyd: this platform has no terminal host");
    2
}

#[cfg(unix)]
fn run(dir: Option<std::path::PathBuf>, idle_exit: Option<Duration>) -> i32 {
    use waylode_lib::terminal::host;
    let Some(dir) = dir.or_else(host::default_dir) else {
        eprintln!("waylode-ptyd: the application config directory is unavailable; pass --dir");
        return host::server::exit_code::FAILED;
    };
    host::server::serve(host::server::ServeConfig {
        dir,
        idle_exit: idle_exit.unwrap_or(host::server::DEFAULT_IDLE_EXIT),
        wakeups: None,
    })
}

#[cfg(not(unix))]
fn run(_dir: Option<std::path::PathBuf>, _idle_exit: Option<Duration>) -> i32 {
    eprintln!("waylode-ptyd: this platform has no terminal host; terminals stay in the app");
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn arguments_are_read_strictly() {
        assert_eq!(
            parse(&args(&[])),
            Parsed::Run {
                dir: None,
                idle_exit: None
            }
        );
        // `/x/y` has no drive, so Windows reads it as relative.
        let absolute = if cfg!(windows) { r"C:\x\y" } else { "/x/y" };
        assert_eq!(
            parse(&args(&["--dir", absolute, "--idle-exit-ms", "2500"])),
            Parsed::Run {
                dir: Some(absolute.into()),
                idle_exit: Some(Duration::from_millis(2500))
            }
        );
        assert_eq!(parse(&args(&["--help"])), Parsed::Help);
        assert_eq!(parse(&args(&["--version"])), Parsed::Version);
        for bad in [
            &["--dir"][..],
            &["--dir", "relative"],
            &["--idle-exit-ms", "5"],
            &["--idle-exit-ms", "999999999"],
            &["--idle-exit-ms", "soon"],
            &["--repo", "/x"],
        ] {
            assert!(matches!(parse(&args(bad)), Parsed::Error(_)), "{bad:?}");
        }
    }
}
