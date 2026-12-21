// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode-ptyd session {start,attach,list,kill}`: stateless CLI subcommands
//! backed by a runner host daemon at `$HOME/.waylode-runner/ptyd`.
//!
//! Enables `tmux`-less headless container and cloud runners to run the full
//! remote session lifecycle over per-command SSH invocations (`ssh -t` for
//! `start`/`attach`, batch SSH for `list`/`kill`).

#![cfg(unix)]

use super::bridge;
use super::proto::{self, Envelope, HostFrame, Request};
use super::server;
use crate::terminal::TerminalListing;
use std::collections::HashMap;
use std::io::{self, BufReader, ErrorKind, Write};
use std::net::Shutdown;
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// Prefix mapping a 16-hex runner session id `<sid>` to a valid terminal host
/// session id `term-0-<sid>`.
pub const RUNNER_SESSION_PREFIX: &str = "term-0-";

const DEFAULT_ROWS: u16 = 24;
const DEFAULT_COLS: u16 = 80;
const STDIN_BUF_BYTES: usize = 4096;

/// Parsed `waylode-ptyd session ...` subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCommand {
    Start {
        dir: Option<PathBuf>,
        idle_exit: Option<Duration>,
        sid: String,
        program: String,
        args: Vec<String>,
    },
    Attach {
        dir: Option<PathBuf>,
        sid: String,
    },
    List {
        dir: Option<PathBuf>,
    },
    Kill {
        dir: Option<PathBuf>,
        sid: String,
    },
}

/// Default runner host directory: `$HOME/.waylode-runner/ptyd`.
pub fn default_runner_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let home_path = Path::new(&home);
    if !home_path.is_absolute() {
        return None;
    }
    Some(home_path.join(crate::runner::wire::RUNNER_DIR).join("ptyd"))
}

/// Maps a validated runner session id `<sid>` to its daemon session id.
pub fn to_host_session_id(sid: &str) -> String {
    format!("{RUNNER_SESSION_PREFIX}{sid}")
}

/// Extracts a validated runner session id `<sid>` from a daemon session id.
pub fn from_host_session_id(id: &str) -> Option<&str> {
    id.strip_prefix(RUNNER_SESSION_PREFIX)
        .filter(|sid| crate::runner::wire::is_session_id(sid))
}

/// Executes a `waylode-ptyd session` subcommand and returns the process exit code.
pub fn run_session(cmd: SessionCommand) -> i32 {
    match cmd {
        SessionCommand::List { dir } => {
            let Some(dir) = dir.or_else(default_runner_dir) else {
                eprintln!("waylode-ptyd session list: HOME is unset or not absolute; pass --dir");
                return server::exit_code::FAILED;
            };
            match list_sessions(&dir) {
                Ok(sids) => {
                    let stdout = io::stdout();
                    let mut out = stdout.lock();
                    for sid in sids {
                        if let Err(err) = writeln!(out, "{sid}") {
                            eprintln!("waylode-ptyd session list: {err}");
                            return server::exit_code::FAILED;
                        }
                    }
                    0
                }
                Err(err) => {
                    eprintln!("waylode-ptyd session list: {err}");
                    server::exit_code::FAILED
                }
            }
        }
        SessionCommand::Kill { dir, sid } => {
            let Some(dir) = dir.or_else(default_runner_dir) else {
                eprintln!("waylode-ptyd session kill: HOME is unset or not absolute; pass --dir");
                return server::exit_code::FAILED;
            };
            match kill_session(&dir, &sid) {
                Ok(()) => 0,
                Err(err) => {
                    eprintln!("waylode-ptyd session kill: {err}");
                    server::exit_code::FAILED
                }
            }
        }
        SessionCommand::Start {
            dir,
            idle_exit,
            sid,
            program,
            args,
        } => {
            let Some(dir) = dir.or_else(default_runner_dir) else {
                eprintln!("waylode-ptyd session start: HOME is unset or not absolute; pass --dir");
                return server::exit_code::FAILED;
            };
            run_start(&dir, idle_exit, &sid, program, args)
        }
        SessionCommand::Attach { dir, sid } => {
            let Some(dir) = dir.or_else(default_runner_dir) else {
                eprintln!("waylode-ptyd session attach: HOME is unset or not absolute; pass --dir");
                return server::exit_code::FAILED;
            };
            run_attach(&dir, &sid)
        }
    }
}

/// Lists live runner session ids from the daemon in `dir`. Returns an empty
/// list when no daemon is currently listening.
pub fn list_sessions(dir: &Path) -> Result<Vec<String>, String> {
    let socket = dir.join(super::socket_name(super::PROTOCOL));
    let mut stream = match UnixStream::connect(&socket) {
        Ok(s) => s,
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(Vec::new());
        }
        Err(err) => return Err(format!("could not connect to {}: {err}", socket.display())),
    };
    proto::write_frame(
        &mut stream,
        &Envelope {
            id: 1,
            request: Request::List,
        },
        &[],
    )
    .map_err(|err| format!("failed to send list request: {err}"))?;
    let mut reader = BufReader::new(stream);
    let (header, _) = proto::read_frame(&mut reader)
        .map_err(|err| format!("failed to read list reply: {err}"))?
        .ok_or_else(|| "daemon closed connection before replying".to_string())?;
    let frame: HostFrame =
        proto::decode(&header).map_err(|err| format!("invalid list reply: {err}"))?;
    match frame {
        HostFrame::Reply {
            id: 1,
            ok: Some(val),
            error: None,
        } => {
            let listings: Vec<TerminalListing> = serde_json::from_value(val)
                .map_err(|err| format!("malformed session list: {err}"))?;
            let mut sids: Vec<String> = listings
                .into_iter()
                .filter(|item| !item.ending)
                .filter_map(|item| from_host_session_id(&item.id).map(str::to_owned))
                .collect();
            sids.sort();
            Ok(sids)
        }
        HostFrame::Reply {
            error: Some(err), ..
        } => Err(err),
        other => Err(format!("unexpected list reply: {other:?}")),
    }
}

/// Kills runner session `sid` on the daemon in `dir`.
pub fn kill_session(dir: &Path, sid: &str) -> Result<(), String> {
    let socket = dir.join(super::socket_name(super::PROTOCOL));
    let mut stream = match UnixStream::connect(&socket) {
        Ok(s) => s,
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) =>
        {
            return Err(format!("session '{sid}' not found"));
        }
        Err(err) => return Err(format!("could not connect to {}: {err}", socket.display())),
    };
    let host_sid = to_host_session_id(sid);
    proto::write_frame(
        &mut stream,
        &Envelope {
            id: 1,
            request: Request::Kill { session: host_sid },
        },
        &[],
    )
    .map_err(|err| format!("failed to send kill request: {err}"))?;
    let mut reader = BufReader::new(stream);
    let (header, _) = proto::read_frame(&mut reader)
        .map_err(|err| format!("failed to read kill reply: {err}"))?
        .ok_or_else(|| "daemon closed connection before replying".to_string())?;
    let frame: HostFrame =
        proto::decode(&header).map_err(|err| format!("invalid kill reply: {err}"))?;
    match frame {
        HostFrame::Reply {
            id: 1, error: None, ..
        } => Ok(()),
        HostFrame::Reply {
            error: Some(err), ..
        } => Err(err),
        other => Err(format!("unexpected kill reply: {other:?}")),
    }
}

fn run_start(
    dir: &Path,
    idle_exit: Option<Duration>,
    sid: &str,
    program: String,
    args: Vec<String>,
) -> i32 {
    let stream = match bridge::connect_or_spawn_runner(dir, idle_exit) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("waylode-ptyd session start: {err}");
            return server::exit_code::FAILED;
        }
    };
    let host_sid = to_host_session_id(sid);
    let (rows, cols) = query_tty_size();
    let cwd = std::env::current_dir()
        .ok()
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".to_string());
    let mut env = HashMap::new();
    for key in ["TERM", "COLORTERM"] {
        if let Ok(val) = std::env::var(key) {
            if !val.is_empty() {
                env.insert(key.to_string(), val);
            }
        }
    }
    let env = if env.is_empty() { None } else { Some(env) };
    let request = Request::CliStart {
        session: host_sid.clone(),
        cwd,
        rows,
        cols,
        program,
        args,
        env,
    };
    match handshake_and_attach(stream, host_sid, request) {
        HandshakeOutcome::Exited(code) => code,
        HandshakeOutcome::AlreadyExists => run_attach(dir, sid),
        HandshakeOutcome::Failed(err) => {
            eprintln!("waylode-ptyd session start: {err}");
            server::exit_code::FAILED
        }
    }
}

fn run_attach(dir: &Path, sid: &str) -> i32 {
    let socket = dir.join(super::socket_name(super::PROTOCOL));
    let stream = match UnixStream::connect(&socket) {
        Ok(s) => s,
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) =>
        {
            eprintln!("waylode-ptyd session attach: session '{sid}' not found");
            return server::exit_code::FAILED;
        }
        Err(err) => {
            eprintln!(
                "waylode-ptyd session attach: could not connect to {}: {err}",
                socket.display()
            );
            return server::exit_code::FAILED;
        }
    };
    let host_sid = to_host_session_id(sid);
    let (rows, cols) = query_tty_size();
    let request = Request::CliAttach {
        session: host_sid.clone(),
        rows,
        cols,
    };
    match handshake_and_attach(stream, host_sid, request) {
        HandshakeOutcome::Exited(code) => code,
        HandshakeOutcome::AlreadyExists => {
            eprintln!("waylode-ptyd session attach: unexpected already-exists reply");
            server::exit_code::FAILED
        }
        HandshakeOutcome::Failed(err) => {
            eprintln!("waylode-ptyd session attach: {err}");
            server::exit_code::FAILED
        }
    }
}

enum HandshakeOutcome {
    Exited(i32),
    AlreadyExists,
    Failed(String),
}

fn handshake_and_attach(
    stream: UnixStream,
    host_sid: String,
    request: Request,
) -> HandshakeOutcome {
    let writer = match stream.try_clone() {
        Ok(w) => Arc::new(Mutex::new(w)),
        Err(err) => return HandshakeOutcome::Failed(format!("socket clone failed: {err}")),
    };
    let next_id = Arc::new(AtomicU64::new(2));
    {
        let mut guard = writer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(err) = proto::write_frame(&mut *guard, &Envelope { id: 1, request }, &[]) {
            return HandshakeOutcome::Failed(format!("failed to send request: {err}"));
        }
    }
    let mut reader = BufReader::new(stream);
    let mut pending_output: Vec<Vec<u8>> = Vec::new();
    let mut saw_end = false;
    let mut exit_code: Option<i32> = None;

    // `CliAttach` replays buffered ring output onto the socket before sending
    // `Reply { id: 1 }`; buffer any early output until the reply confirms success.
    loop {
        let (header, payload) = match proto::read_frame(&mut reader) {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                return HandshakeOutcome::Failed(
                    "daemon closed connection before replying".to_string(),
                )
            }
            Err(err) => return HandshakeOutcome::Failed(format!("failed to read reply: {err}")),
        };
        let frame: HostFrame = match proto::decode(&header) {
            Ok(f) => f,
            Err(err) => return HandshakeOutcome::Failed(format!("invalid frame: {err}")),
        };
        match frame {
            HostFrame::Reply {
                id: 1,
                ok: Some(_),
                error: None,
            } => break,
            HostFrame::Reply {
                id: 1,
                error: Some(err),
                ..
            } => {
                if err.contains("already exists") {
                    return HandshakeOutcome::AlreadyExists;
                }
                return HandshakeOutcome::Failed(err);
            }
            HostFrame::Output { .. } => {
                if !payload.is_empty() {
                    pending_output.push(payload);
                }
            }
            HostFrame::End { .. } => {
                saw_end = true;
            }
            HostFrame::Exit { ended } => {
                exit_code = ended.payload.exit_code;
                saw_end = true;
            }
            _ => {}
        }
    }

    let _raw_guard = RawModeGuard::enter();
    {
        let stdout = io::stdout();
        let mut out = stdout.lock();
        for chunk in pending_output {
            if out.write_all(&chunk).is_err() || out.flush().is_err() {
                return HandshakeOutcome::Exited(0);
            }
            send_frame(
                &writer,
                &next_id,
                Request::Ack {
                    session: host_sid.clone(),
                    bytes: chunk.len(),
                },
                &[],
            );
        }
    }
    if saw_end {
        return HandshakeOutcome::Exited(exit_code.unwrap_or(0));
    }

    let stop_pipe = match make_nonblocking_pipe() {
        Ok(p) => p,
        Err(err) => return HandshakeOutcome::Failed(format!("pipe setup failed: {err}")),
    };
    let winch_guard = WinchGuard::install();
    let stdin_is_tty = unsafe { libc::isatty(libc::STDIN_FILENO) == 1 };

    let stop_read_fd = stop_pipe.0;
    let winch_read_fd = winch_guard.as_ref().map(|g| g.read_fd);
    let writer_in = writer.clone();
    let next_id_in = next_id.clone();
    let sid_in = host_sid.clone();
    let sock_for_shutdown = writer
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .try_clone()
        .ok();

    let input_thread = std::thread::spawn(move || {
        forward_stdin_and_winch(
            &writer_in,
            &next_id_in,
            &sid_in,
            stdin_is_tty,
            stop_read_fd,
            winch_read_fd,
            sock_for_shutdown,
        );
    });

    let stdout = io::stdout();
    let mut final_code: Option<i32> = None;
    let mut ended = false;
    loop {
        match proto::read_frame(&mut reader) {
            Ok(Some((header, payload))) => {
                let Ok(frame) = proto::decode::<HostFrame>(&header) else {
                    break;
                };
                match frame {
                    HostFrame::Output { .. } => {
                        if !payload.is_empty() {
                            let mut out = stdout.lock();
                            if out.write_all(&payload).is_err() || out.flush().is_err() {
                                break;
                            }
                            send_frame(
                                &writer,
                                &next_id,
                                Request::Ack {
                                    session: host_sid.clone(),
                                    bytes: payload.len(),
                                },
                                &[],
                            );
                        }
                    }
                    HostFrame::End { .. } => {
                        ended = true;
                        // Give the daemon a brief moment to deliver `HostFrame::Exit`
                        // with the child's exit code.
                        let _ = reader
                            .get_ref()
                            .set_read_timeout(Some(Duration::from_millis(250)));
                    }
                    HostFrame::Exit { ended: wire_ended } => {
                        final_code = wire_ended.payload.exit_code;
                        break;
                    }
                    _ => {}
                }
            }
            Ok(None) => break,
            Err(err)
                if ended
                    && matches!(
                        err.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
            {
                break;
            }
            Err(_) => break,
        }
    }

    // Wake the input/SIGWINCH thread and clean up.
    let byte = [1u8; 1];
    // SAFETY: `stop_pipe.1` is a valid open pipe write descriptor.
    unsafe {
        let _ = libc::write(stop_pipe.1, byte.as_ptr().cast(), 1);
    }
    let _ = input_thread.join();
    drop(winch_guard);
    // SAFETY: both ends of `stop_pipe` are owned by this function and closed once.
    unsafe {
        libc::close(stop_pipe.0);
        libc::close(stop_pipe.1);
    }
    HandshakeOutcome::Exited(final_code.unwrap_or(0))
}

fn send_frame(
    writer: &Arc<Mutex<UnixStream>>,
    next_id: &Arc<AtomicU64>,
    request: Request,
    payload: &[u8],
) -> bool {
    let id = next_id.fetch_add(1, Ordering::Relaxed);
    let mut guard = writer.lock().unwrap_or_else(PoisonError::into_inner);
    proto::write_frame(&mut *guard, &Envelope { id, request }, payload).is_ok()
}

fn forward_stdin_and_winch(
    writer: &Arc<Mutex<UnixStream>>,
    next_id: &Arc<AtomicU64>,
    host_sid: &str,
    stdin_is_tty: bool,
    stop_fd: RawFd,
    winch_fd: Option<RawFd>,
    sock_shutdown: Option<UnixStream>,
) {
    let mut watch_stdin = true;
    let mut buf = [0u8; STDIN_BUF_BYTES];

    loop {
        let mut fds = Vec::with_capacity(3);
        fds.push(libc::pollfd {
            fd: stop_fd,
            events: libc::POLLIN,
            revents: 0,
        });
        let winch_idx = if let Some(wfd) = winch_fd {
            let idx = fds.len();
            fds.push(libc::pollfd {
                fd: wfd,
                events: libc::POLLIN,
                revents: 0,
            });
            Some(idx)
        } else {
            None
        };
        let stdin_idx = if watch_stdin {
            let idx = fds.len();
            fds.push(libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            });
            Some(idx)
        } else {
            None
        };

        // SAFETY: `fds` is a valid contiguous slice of `pollfd` structs.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if fds[0].revents != 0 {
            break;
        }
        if let Some(idx) = winch_idx {
            if fds[idx].revents & libc::POLLIN != 0 {
                drain_fd(fds[idx].fd);
                let (rows, cols) = query_tty_size();
                if !send_frame(
                    writer,
                    next_id,
                    Request::Resize {
                        session: host_sid.to_string(),
                        rows,
                        cols,
                    },
                    &[],
                ) {
                    break;
                }
            }
        }
        if let Some(idx) = stdin_idx {
            let rev = fds[idx].revents;
            if rev & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                // SAFETY: `buf` is a valid writable buffer of `STDIN_BUF_BYTES`.
                let n =
                    unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
                if n > 0 {
                    if !send_frame(
                        writer,
                        next_id,
                        Request::Write {
                            session: host_sid.to_string(),
                        },
                        &buf[..n as usize],
                    ) {
                        break;
                    }
                } else if n == 0 {
                    if stdin_is_tty {
                        // Controlling PTY hung up: detach cleanly so the remote
                        // session continues running in `waylode-ptyd`.
                        if let Some(ref s) = sock_shutdown {
                            let _ = s.shutdown(Shutdown::Both);
                        }
                        break;
                    } else {
                        // Piped stdin reached EOF; keep waiting for remote output.
                        watch_stdin = false;
                    }
                } else if io::Error::last_os_error().kind() != ErrorKind::Interrupted {
                    break;
                }
            }
        }
    }
}

fn drain_fd(fd: RawFd) {
    let mut scratch = [0u8; 64];
    loop {
        // SAFETY: `scratch` is valid and `fd` is non-blocking.
        let n = unsafe { libc::read(fd, scratch.as_mut_ptr().cast(), scratch.len()) };
        if n <= 0 {
            break;
        }
    }
}

fn make_nonblocking_pipe() -> io::Result<(RawFd, RawFd)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` is a valid 2-int array.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    for fd in fds {
        // SAFETY: `fd` is an open pipe descriptor created above.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
            let fd_flags = libc::fcntl(fd, libc::F_GETFD);
            if fd_flags >= 0 {
                libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC);
            }
        }
    }
    Ok((fds[0], fds[1]))
}

/// Reads the current terminal window size from stdin or stdout, falling back
/// to 24x80 when not attached to a TTY.
pub fn query_tty_size() -> (u16, u16) {
    for fd in [libc::STDIN_FILENO, libc::STDOUT_FILENO] {
        // SAFETY: `winsize` is POD and `TIOCGWINSZ` writes into it.
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) };
        if rc == 0 && ws.ws_row > 0 && ws.ws_col > 0 {
            return (ws.ws_row, ws.ws_col);
        }
    }
    (DEFAULT_ROWS, DEFAULT_COLS)
}

struct RawModeGuard {
    orig: libc::termios,
}

impl RawModeGuard {
    fn enter() -> Option<Self> {
        // SAFETY: `isatty`, `tcgetattr`, `cfmakeraw`, and `tcsetattr` are called
        // on `STDIN_FILENO` with properly initialized `termios` structs.
        unsafe {
            if libc::isatty(libc::STDIN_FILENO) != 1 {
                return None;
            }
            let mut orig: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut orig) != 0 {
                return None;
            }
            let mut raw = orig;
            libc::cfmakeraw(&mut raw);
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) != 0 {
                return None;
            }
            Some(Self { orig })
        }
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        // SAFETY: restores the saved `termios` for `STDIN_FILENO`.
        unsafe {
            let _ = libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.orig);
        }
    }
}

static WINCH_WRITE_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn handle_sigwinch(_sig: libc::c_int) {
    let fd = WINCH_WRITE_FD.load(Ordering::Acquire);
    if fd >= 0 {
        let byte = [1u8; 1];
        // SAFETY: `write(2)` is async-signal-safe and `fd` is non-blocking.
        unsafe {
            let _ = libc::write(fd, byte.as_ptr().cast(), 1);
        }
    }
}

struct WinchGuard {
    read_fd: RawFd,
    write_fd: RawFd,
    prev: libc::sigaction,
}

impl WinchGuard {
    fn install() -> Option<Self> {
        let (read_fd, write_fd) = make_nonblocking_pipe().ok()?;
        WINCH_WRITE_FD.store(write_fd, Ordering::Release);
        // SAFETY: installs an async-signal-safe `SIGWINCH` handler and saves
        // the previous action for restoration on drop.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = handle_sigwinch as *const () as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            let mut prev: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(libc::SIGWINCH, &action, &mut prev) != 0 {
                WINCH_WRITE_FD.store(-1, Ordering::Release);
                libc::close(read_fd);
                libc::close(write_fd);
                return None;
            }
            Some(Self {
                read_fd,
                write_fd,
                prev,
            })
        }
    }
}

impl Drop for WinchGuard {
    fn drop(&mut self) {
        WINCH_WRITE_FD.store(-1, Ordering::Release);
        // SAFETY: restores previous `SIGWINCH` action and closes owned pipe fds.
        unsafe {
            let _ = libc::sigaction(libc::SIGWINCH, &self.prev, std::ptr::null_mut());
            libc::close(self.read_fd);
            libc::close(self.write_fd);
        }
    }
}

/// Ensures `as_raw_fd` import stays used if needed by platform helpers.
#[allow(dead_code)]
fn _assert_unix_stream_fd(s: &UnixStream) -> RawFd {
    s.as_raw_fd()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::host::proto::Retired;
    use crate::test_support::env::wait_until;

    fn start_runner_host(dir: PathBuf) -> (std::thread::JoinHandle<i32>, PathBuf) {
        let socket = dir.join(crate::terminal::host::socket_name(super::super::PROTOCOL));
        let serve_dir = dir.clone();
        let handle = std::thread::spawn(move || {
            server::serve_runner_for_unit_test(
                server::ServeConfig {
                    dir: serve_dir,
                    idle_exit: Duration::from_secs(30),
                    wakeups: None,
                },
                crate::terminal::Engine::default(),
            )
        });
        assert!(
            wait_until(Duration::from_secs(5), || socket.exists()),
            "runner host never bound its socket"
        );
        (handle, socket)
    }

    fn retire_host(socket: &Path) {
        let mut stream = UnixStream::connect(socket).unwrap();
        proto::write_frame(
            &mut stream,
            &Envelope {
                id: 99,
                request: Request::Retire,
            },
            &[],
        )
        .unwrap();
        let (h, _) = proto::read_frame(&mut stream).unwrap().unwrap();
        let frame: HostFrame = proto::decode(&h).unwrap();
        let HostFrame::Reply {
            id: 99,
            ok: Some(val),
            error: None,
        } = frame
        else {
            panic!("unexpected retire reply: {frame:?}");
        };
        let retired: Retired = serde_json::from_value(val).unwrap();
        assert!(retired.retired, "host should retire once sessions are gone");
    }

    #[test]
    fn session_id_mapping_round_trips_and_rejects_non_runner_ids() {
        let sid = "0123456789abcdef";
        let host_id = to_host_session_id(sid);
        assert_eq!(host_id, "term-0-0123456789abcdef");
        assert!(crate::terminal::is_session_id(&host_id));
        assert_eq!(from_host_session_id(&host_id), Some(sid));
        assert_eq!(from_host_session_id("term-123-0123456789abcdef"), None);
        assert_eq!(from_host_session_id("term-0-not-hex"), None);
    }

    #[test]
    fn list_and_kill_work_concurrently_while_multiple_sessions_are_attached() {
        let dir = tempfile::Builder::new()
            .prefix("ptyd-cli-")
            .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
            .unwrap();
        let (server_handle, socket) = start_runner_host(dir.path().to_path_buf());

        let sid1 = "1111111111111111";
        let sid2 = "2222222222222222";
        let host_sid1 = to_host_session_id(sid1);
        let host_sid2 = to_host_session_id(sid2);
        let cwd = dir.path().to_string_lossy().into_owned();

        // Start two concurrent CLI sessions and keep both sockets open (attached).
        let mut conn1 = UnixStream::connect(&socket).unwrap();
        proto::write_frame(
            &mut conn1,
            &Envelope {
                id: 1,
                request: Request::CliStart {
                    session: host_sid1.clone(),
                    cwd: cwd.clone(),
                    rows: 24,
                    cols: 80,
                    program: "/bin/sh".into(),
                    args: vec!["-c".into(), "echo ready1; exec sleep 30".into()],
                    env: None,
                },
            },
            &[],
        )
        .unwrap();
        let mut r1 = BufReader::new(conn1);
        loop {
            let (h, _) = proto::read_frame(&mut r1).unwrap().unwrap();
            if let HostFrame::Reply {
                id: 1, ok: Some(_), ..
            } = proto::decode(&h).unwrap()
            {
                break;
            }
        }

        let mut conn2 = UnixStream::connect(&socket).unwrap();
        proto::write_frame(
            &mut conn2,
            &Envelope {
                id: 1,
                request: Request::CliStart {
                    session: host_sid2.clone(),
                    cwd,
                    rows: 24,
                    cols: 80,
                    program: "/bin/sh".into(),
                    args: vec!["-c".into(), "echo ready2; exec sleep 30".into()],
                    env: None,
                },
            },
            &[],
        )
        .unwrap();
        let mut r2 = BufReader::new(conn2);
        loop {
            let (h, _) = proto::read_frame(&mut r2).unwrap().unwrap();
            if let HostFrame::Reply {
                id: 1, ok: Some(_), ..
            } = proto::decode(&h).unwrap()
            {
                break;
            }
        }

        // Concurrent `list` succeeds while both tabs are attached.
        let listed = list_sessions(dir.path()).unwrap();
        assert_eq!(listed, vec![sid1.to_string(), sid2.to_string()]);

        // Reattaching to sid1 while conn1 is still open takes over cleanly.
        let mut conn1_re = UnixStream::connect(&socket).unwrap();
        proto::write_frame(
            &mut conn1_re,
            &Envelope {
                id: 1,
                request: Request::CliAttach {
                    session: host_sid1.clone(),
                    rows: 30,
                    cols: 100,
                },
            },
            &[],
        )
        .unwrap();
        let mut r1_re = BufReader::new(conn1_re);
        loop {
            let (h, _) = proto::read_frame(&mut r1_re).unwrap().unwrap();
            if let HostFrame::Reply {
                id: 1, ok: Some(_), ..
            } = proto::decode(&h).unwrap()
            {
                break;
            }
        }

        // Concurrent `kill` stops sid1 while sid2 remains live.
        kill_session(dir.path(), sid1).unwrap();
        assert!(wait_until(Duration::from_secs(5), || {
            list_sessions(dir.path()).unwrap() == vec![sid2.to_string()]
        }));

        // Attaching to a missing session fails closed.
        let mut missing = UnixStream::connect(&socket).unwrap();
        proto::write_frame(
            &mut missing,
            &Envelope {
                id: 1,
                request: Request::CliAttach {
                    session: to_host_session_id("aaaaaaaaaaaaaaaa"),
                    rows: 24,
                    cols: 80,
                },
            },
            &[],
        )
        .unwrap();
        let (h, _) = proto::read_frame(&mut missing).unwrap().unwrap();
        let frame: HostFrame = proto::decode(&h).unwrap();
        assert!(
            matches!(
                frame,
                HostFrame::Reply {
                    id: 1,
                    ok: None,
                    error: Some(_)
                }
            ),
            "attach to missing session must fail: {frame:?}"
        );

        // Clean up sid2 and retire.
        kill_session(dir.path(), sid2).unwrap();
        drop(r1);
        drop(r1_re);
        drop(r2);
        assert!(wait_until(Duration::from_secs(5), || {
            list_sessions(dir.path()).unwrap().is_empty()
        }));
        retire_host(&socket);
        assert_eq!(server_handle.join().unwrap(), 0);
    }

    #[test]
    fn desktop_host_refuses_cli_session_requests() {
        let dir = tempfile::Builder::new()
            .prefix("ptyd-desk-")
            .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
            .unwrap();
        let socket = dir
            .path()
            .join(crate::terminal::host::socket_name(super::super::PROTOCOL));
        let serve_dir = dir.path().to_path_buf();
        let server_handle = std::thread::spawn(move || {
            server::serve_for_unit_test(
                server::ServeConfig {
                    dir: serve_dir,
                    idle_exit: Duration::from_secs(30),
                    wakeups: None,
                },
                crate::terminal::Engine::default(),
            )
        });
        assert!(wait_until(Duration::from_secs(5), || socket.exists()));

        // Desktop daemon must reject CliStart and unauthenticated List.
        assert!(list_sessions(dir.path()).is_err());
        let mut s = UnixStream::connect(&socket).unwrap();
        proto::write_frame(
            &mut s,
            &Envelope {
                id: 1,
                request: Request::CliAttach {
                    session: to_host_session_id("0123456789abcdef"),
                    rows: 24,
                    cols: 80,
                },
            },
            &[],
        )
        .unwrap();
        let (h, _) = proto::read_frame(&mut s).unwrap().unwrap();
        let frame: HostFrame = proto::decode(&h).unwrap();
        assert!(matches!(
            frame,
            HostFrame::Reply {
                id: 1,
                ok: None,
                error: Some(_)
            }
        ));

        retire_host(&socket);
        assert_eq!(server_handle.join().unwrap(), 0);
    }
}
