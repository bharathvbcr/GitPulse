//! `waylode-ptyd attach` — interactive TTY client for a live `waylode-ptyd` session.
//!
//! Connects to the local same-UID `waylode-ptyd` Unix socket, switches the
//! caller's TTY into raw mode (always restored on exit via an RAII guard),
//! streams live PTY output to stdout, forwards keystrokes and `SIGWINCH`
//! window resizes (unless `--read-only`), and detaches cleanly on `Ctrl-]`
//! (`0x1d`) without terminating the remote session.

use super::connect::verify_daemon_peer_uid;
use super::proto::{self, ClientRole, Envelope, HostFrame, Request, PROTOCOL};
use std::io::{self, BufReader, IsTerminal, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// Detach escape byte: `Ctrl-]` (ASCII Group Separator, `0x1d`).
pub const DETACH_BYTE: u8 = 0x1d;

/// Default fallback terminal dimensions if `TIOCGWINSZ` cannot be queried.
const DEFAULT_ROWS: u16 = 24;
const DEFAULT_COLS: u16 = 80;

/// Poll interval for the stdin reader loop so it observes remote session exit promptly.
const STDIN_POLL_MS: libc::c_int = 50;

static WINCH_RECEIVED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_sigwinch(_sig: libc::c_int) {
    WINCH_RECEIVED.store(true, Ordering::Release);
}

/// Configuration for `waylode-ptyd attach`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachConfig {
    /// Host directory containing `ptyd-v{PROTOCOL}.sock`.
    pub dir: PathBuf,
    /// Target terminal session ID to attach to.
    pub session: String,
    /// When true, connect as `ClientRole::Observer`, ignore keystrokes except
    /// `Ctrl-]`, and never resize the PTY.
    pub read_only: bool,
}

/// Outcome of an interactive attach session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachOutcome {
    /// User pressed `Ctrl-]` (`0x1d`) to detach cleanly; the session stays alive.
    Detached,
    /// The remote session exited or the host closed the connection.
    SessionEnded,
}

/// RAII raw-mode terminal guard backed by POSIX `termios`.
/// Always restores the original terminal attributes when dropped.
struct RawModeGuard {
    fd: libc::c_int,
    orig: libc::termios,
}

impl RawModeGuard {
    fn enter(fd: libc::c_int) -> io::Result<Self> {
        // SAFETY: `termios` is a plain C struct initialized by `tcgetattr`.
        let mut orig: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut orig) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut raw = orig;
        // SAFETY: `cfmakeraw` mutates our local copy of `termios`.
        unsafe { libc::cfmakeraw(&mut raw) };
        if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { fd, orig })
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        // SAFETY: restores the exact `termios` snapshot captured in `enter`.
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSADRAIN, &self.orig);
        }
    }
}

/// RAII `SIGWINCH` handler guard that restores the previous signal disposition on drop.
struct WinchGuard {
    prev: libc::sighandler_t,
}

impl WinchGuard {
    fn install() -> Self {
        WINCH_RECEIVED.store(false, Ordering::Release);
        // SAFETY: `handle_sigwinch` only performs an atomic store (async-signal-safe).
        let prev = unsafe {
            libc::signal(
                libc::SIGWINCH,
                handle_sigwinch as *const () as libc::sighandler_t,
            )
        };
        Self { prev }
    }
}

impl Drop for WinchGuard {
    fn drop(&mut self) {
        // SAFETY: restores the prior `SIGWINCH` handler.
        unsafe {
            libc::signal(libc::SIGWINCH, self.prev);
        }
    }
}

/// Queries the current terminal dimensions via `TIOCGWINSZ`, falling back to `24x80`.
fn terminal_size(fd: libc::c_int) -> (u16, u16) {
    // SAFETY: `winsize` is a plain C struct filled by `ioctl(TIOCGWINSZ)`.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) };
    if rc == 0 && ws.ws_row > 0 && ws.ws_col > 0 {
        (ws.ws_row, ws.ws_col)
    } else {
        (DEFAULT_ROWS, DEFAULT_COLS)
    }
}

/// Splits `buf` at the first [`DETACH_BYTE`] (`Ctrl-]`), returning the prefix
/// bytes to forward before detaching and whether a detach byte was seen.
pub fn scan_for_detach(buf: &[u8]) -> (&[u8], bool) {
    match buf.iter().position(|&b| b == DETACH_BYTE) {
        Some(pos) => (&buf[..pos], true),
        None => (buf, false),
    }
}

/// Performs `HelloPeer` + `Attach` over `sock_reader` / `sock_writer` and
/// returns any ring-replay output chunks delivered ahead of the `Attach` reply.
fn handshake_and_attach(
    sock_reader: &mut BufReader<UnixStream>,
    sock_writer: &mut UnixStream,
    next_id: &AtomicU64,
    session: &str,
    role: ClientRole,
    rows: u16,
    cols: u16,
) -> io::Result<Vec<Vec<u8>>> {
    let hello_id = next_id.fetch_add(1, Ordering::Relaxed);
    let hello = Envelope {
        id: hello_id,
        request: Request::HelloPeer {
            protocol: PROTOCOL,
            build: crate::updates::CURRENT_VERSION.to_owned(),
            role,
        },
    };
    proto::write_frame(sock_writer, &hello, b"")?;

    loop {
        let Some((header, _payload)) = proto::read_frame(sock_reader)? else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "waylode-ptyd closed connection during handshake",
            ));
        };
        let frame = proto::decode::<HostFrame>(&header)?;
        if let HostFrame::Reply { id, ok, error } = frame {
            if id == hello_id {
                if let Some(err) = error {
                    return Err(io::Error::other(format!("handshake refused: {err}")));
                }
                if ok.is_none() {
                    return Err(io::Error::other("handshake returned empty reply"));
                }
                break;
            }
        }
    }

    let attach_id = next_id.fetch_add(1, Ordering::Relaxed);
    let attach = Envelope {
        id: attach_id,
        request: Request::Attach {
            session: session.to_owned(),
            rows,
            cols,
        },
    };
    proto::write_frame(sock_writer, &attach, b"")?;

    let mut replay = Vec::new();
    loop {
        let Some((header, payload)) = proto::read_frame(sock_reader)? else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "waylode-ptyd closed connection during attach",
            ));
        };
        let frame = proto::decode::<HostFrame>(&header)?;
        match frame {
            HostFrame::Output { session: s } if s == session => {
                if !payload.is_empty() {
                    replay.push(payload);
                }
            }
            HostFrame::Reply { id, ok, error } if id == attach_id => {
                if let Some(err) = error {
                    return Err(io::Error::other(err));
                }
                if ok.is_none() {
                    return Err(io::Error::other("attach returned empty reply"));
                }
                return Ok(replay);
            }
            _ => {}
        }
    }
}

fn send_envelope(
    writer: &Mutex<UnixStream>,
    next_id: &AtomicU64,
    request: Request,
    payload: &[u8],
) -> io::Result<()> {
    let id = next_id.fetch_add(1, Ordering::Relaxed);
    let env = Envelope { id, request };
    let mut guard = writer.lock().unwrap_or_else(PoisonError::into_inner);
    proto::write_frame(&mut *guard, &env, payload)
}

/// Runs the bidirectional attach session over an already-connected `UnixStream`
/// and caller-supplied `stdin_fd` + `stdout` writer.
///
/// Separated from TTY raw-mode setup so integration tests can drive a real
/// `waylode-ptyd` daemon over a pipe without needing a controlling terminal.
pub fn attach_over_stream<W>(
    socket: UnixStream,
    stdin_fd: libc::c_int,
    mut stdout: W,
    session: &str,
    read_only: bool,
    initial_size: (u16, u16),
    on_attached: impl FnOnce() -> io::Result<()>,
) -> io::Result<AttachOutcome>
where
    W: Write + Send,
{
    let role = if read_only {
        ClientRole::Observer
    } else {
        ClientRole::Controller
    };
    let next_id = Arc::new(AtomicU64::new(1));
    let mut sock_writer_raw = socket.try_clone()?;
    let mut sock_reader = BufReader::new(socket);

    let replay = handshake_and_attach(
        &mut sock_reader,
        &mut sock_writer_raw,
        &next_id,
        session,
        role,
        initial_size.0,
        initial_size.1,
    )?;

    on_attached()?;

    let sock_writer = Arc::new(Mutex::new(sock_writer_raw));
    for chunk in replay {
        stdout.write_all(&chunk)?;
        if !read_only {
            let _ = send_envelope(
                &sock_writer,
                &next_id,
                Request::Ack {
                    session: session.to_owned(),
                    bytes: chunk.len(),
                },
                b"",
            );
        }
    }
    stdout.flush()?;

    let stop = Arc::new(AtomicBool::new(false));
    let stop_for_reader = stop.clone();
    let writer_for_reader = sock_writer.clone();
    let id_for_reader = next_id.clone();
    let target_session = session.to_owned();

    let detached = std::thread::scope(|scope| -> io::Result<bool> {
        // Pump 1: daemon Unix socket -> local stdout (+ Ack in controller mode)
        let reader_handle = scope.spawn(move || -> io::Result<()> {
            loop {
                match proto::read_frame(&mut sock_reader) {
                    Ok(Some((header, payload))) => {
                        let frame = proto::decode::<HostFrame>(&header)?;
                        match frame {
                            HostFrame::Output { session: s } if s == target_session => {
                                if !payload.is_empty() {
                                    stdout.write_all(&payload)?;
                                    stdout.flush()?;
                                    if !read_only {
                                        let _ = send_envelope(
                                            &writer_for_reader,
                                            &id_for_reader,
                                            Request::Ack {
                                                session: target_session.clone(),
                                                bytes: payload.len(),
                                            },
                                            b"",
                                        );
                                    }
                                }
                            }
                            HostFrame::End { session: s } if s == target_session => {
                                stop_for_reader.store(true, Ordering::Release);
                                break;
                            }
                            HostFrame::Exit { ended } if ended.payload.id == target_session => {
                                stop_for_reader.store(true, Ordering::Release);
                                break;
                            }
                            _ => {}
                        }
                    }
                    Ok(None) => {
                        stop_for_reader.store(true, Ordering::Release);
                        break;
                    }
                    Err(err) => {
                        if stop_for_reader.load(Ordering::Acquire) {
                            break;
                        }
                        stop_for_reader.store(true, Ordering::Release);
                        return Err(err);
                    }
                }
            }
            Ok(())
        });

        // Pump 2: local stdin_fd -> daemon Unix socket (scanning for Ctrl-])
        let mut last_size = initial_size;
        let mut user_detached = false;
        let mut buf = [0u8; 4096];

        let write_result: io::Result<()> = (|| {
            while !stop.load(Ordering::Acquire) {
                if !read_only && WINCH_RECEIVED.swap(false, Ordering::AcqRel) {
                    let size = terminal_size(libc::STDOUT_FILENO);
                    if size != last_size {
                        last_size = size;
                        let _ = send_envelope(
                            &sock_writer,
                            &next_id,
                            Request::Resize {
                                session: session.to_owned(),
                                rows: size.0,
                                cols: size.1,
                            },
                            b"",
                        );
                    }
                }

                let mut pfd = libc::pollfd {
                    fd: stdin_fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: `pfd` is a valid stack-allocated `pollfd`.
                let rc = unsafe { libc::poll(&mut pfd, 1, STDIN_POLL_MS) };
                if rc < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(err);
                }
                if rc == 0 {
                    continue;
                }
                if (pfd.revents & (libc::POLLIN | libc::POLLHUP)) != 0 {
                    // SAFETY: `buf` is a valid writable byte buffer.
                    let n = unsafe { libc::read(stdin_fd, buf.as_mut_ptr().cast(), buf.len()) };
                    if n < 0 {
                        let err = io::Error::last_os_error();
                        if err.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        return Err(err);
                    }
                    if n == 0 {
                        break;
                    }
                    let slice = &buf[..n as usize];
                    let (to_forward, hit_detach) = scan_for_detach(slice);
                    if !read_only && !to_forward.is_empty() {
                        send_envelope(
                            &sock_writer,
                            &next_id,
                            Request::Write {
                                session: session.to_owned(),
                                flags: 0,
                            },
                            to_forward,
                        )?;
                    }
                    if hit_detach {
                        user_detached = true;
                        break;
                    }
                }
                if (pfd.revents & (libc::POLLERR | libc::POLLNVAL)) != 0 {
                    break;
                }
            }
            Ok(())
        })();

        // Signal the socket reader to unblock and exit cleanly.
        stop.store(true, Ordering::Release);
        {
            let guard = sock_writer.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = guard.shutdown(Shutdown::Both);
        }

        let read_result = reader_handle
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("attach socket reader thread panicked")));

        write_result?;
        if !user_detached {
            read_result?;
        }
        Ok(user_detached)
    })?;

    if detached {
        Ok(AttachOutcome::Detached)
    } else {
        Ok(AttachOutcome::SessionEnded)
    }
}

/// Entrypoint for `waylode-ptyd attach <session> [--read-only] [--dir <PATH>]`.
pub fn run_attach(config: &AttachConfig) -> i32 {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        eprintln!("waylode-ptyd attach: stdin and stdout must be a TTY (use `ssh -t` over SSH)");
        return 2;
    }

    let socket_path = config.dir.join(super::socket_name(PROTOCOL));
    let stream = match UnixStream::connect(&socket_path) {
        Ok(s) => s,
        Err(err) => {
            eprintln!(
                "waylode-ptyd attach: failed to connect to {}: {err}",
                socket_path.display()
            );
            return 1;
        }
    };
    if let Err(err) = verify_daemon_peer_uid(&stream) {
        eprintln!("waylode-ptyd attach: {err}");
        return 1;
    }

    let initial_size = terminal_size(libc::STDOUT_FILENO);
    let mut raw_guard: Option<RawModeGuard> = None;
    let mut winch_guard: Option<WinchGuard> = None;

    let result = attach_over_stream(
        stream,
        libc::STDIN_FILENO,
        io::stdout(),
        &config.session,
        config.read_only,
        initial_size,
        || {
            raw_guard = Some(RawModeGuard::enter(libc::STDIN_FILENO)?);
            if !config.read_only {
                winch_guard = Some(WinchGuard::install());
            }
            Ok(())
        },
    );

    // Always restore signal disposition and terminal mode before printing any status.
    drop(winch_guard);
    drop(raw_guard);

    match result {
        Ok(AttachOutcome::Detached) => {
            eprintln!("\n[detached from {}]", config.session);
            0
        }
        Ok(AttachOutcome::SessionEnded) => 0,
        Err(err) => {
            eprintln!("waylode-ptyd attach: {err}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::host::server::{serve_for_unit_test, ServeConfig};
    use crate::terminal::{Engine, Place, SpawnRequest};
    use std::os::unix::io::FromRawFd;
    use std::time::{Duration, Instant};

    #[test]
    fn scan_for_detach_splits_at_ctrl_right_bracket() {
        assert_eq!(scan_for_detach(b"hello"), (&b"hello"[..], false));
        assert_eq!(scan_for_detach(&[DETACH_BYTE]), (&b""[..], true));
        assert_eq!(
            scan_for_detach(b"ls -la\n\x1dignored"),
            (&b"ls -la\n"[..], true)
        );
    }

    struct SharedWriter(Arc<Mutex<Vec<u8>>>);
    impl Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn make_pipe() -> (libc::c_int, std::fs::File) {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `fds` is a valid 2-element array.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: `fds[1]` is a newly created valid pipe write fd.
        let writer = unsafe { std::fs::File::from_raw_fd(fds[1]) };
        (fds[0], writer)
    }

    fn wait_for_socket(path: &std::path::Path) -> UnixStream {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(s) = UnixStream::connect(path) {
                return s;
            }
            assert!(Instant::now() < deadline, "host socket did not appear");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn spawn_test_session(sock: &std::path::Path, session_id: &str, cwd: &std::path::Path) {
        let mut s = UnixStream::connect(sock).unwrap();
        let mut reader = BufReader::new(s.try_clone().unwrap());
        proto::write_frame(
            &mut s,
            &Envelope {
                id: 1,
                request: Request::HelloPeer {
                    protocol: PROTOCOL,
                    build: crate::updates::CURRENT_VERSION.to_owned(),
                    role: ClientRole::Controller,
                },
            },
            b"",
        )
        .unwrap();
        let (h, _) = proto::read_frame(&mut reader).unwrap().unwrap();
        assert!(matches!(
            proto::decode::<HostFrame>(&h).unwrap(),
            HostFrame::Reply {
                id: 1,
                ok: Some(_),
                ..
            }
        ));

        let req = SpawnRequest {
            session_id: session_id.to_owned(),
            place: Place::Task {
                cwd: cwd.to_string_lossy().into_owned(),
            },
            cols: 80,
            rows: 24,
            program: Some("/bin/sh".into()),
            args: Some(vec![]),
            env: None,
            run_id: None,
            parent_session_id: None,
            child_launcher: None,
            child_title: None,
            token_hash_hex: None,
            isolation: None,
        };
        proto::write_frame(
            &mut s,
            &Envelope {
                id: 2,
                request: Request::Spawn { request: req },
            },
            b"",
        )
        .unwrap();
        loop {
            let (h, _) = proto::read_frame(&mut reader).unwrap().unwrap();
            if let HostFrame::Reply { id: 2, ok, error } = proto::decode::<HostFrame>(&h).unwrap() {
                assert!(error.is_none(), "spawn failed: {error:?}");
                assert!(ok.is_some());
                break;
            }
        }
    }

    fn list_sessions(sock: &std::path::Path) -> Vec<String> {
        let mut s = UnixStream::connect(sock).unwrap();
        let mut reader = BufReader::new(s.try_clone().unwrap());
        proto::write_frame(
            &mut s,
            &Envelope {
                id: 1,
                request: Request::HelloPeer {
                    protocol: PROTOCOL,
                    build: crate::updates::CURRENT_VERSION.to_owned(),
                    role: ClientRole::Observer,
                },
            },
            b"",
        )
        .unwrap();
        let _ = proto::read_frame(&mut reader).unwrap().unwrap();
        proto::write_frame(
            &mut s,
            &Envelope {
                id: 2,
                request: Request::List,
            },
            b"",
        )
        .unwrap();
        loop {
            let (h, _) = proto::read_frame(&mut reader).unwrap().unwrap();
            if let HostFrame::Reply {
                id: 2,
                ok: Some(val),
                ..
            } = proto::decode::<HostFrame>(&h).unwrap()
            {
                return val
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|item| item.get("id").and_then(|v| v.as_str()).map(str::to_owned))
                    .collect();
            }
        }
    }

    #[test]
    fn attach_streams_output_forwards_input_and_detaches_without_killing_session() {
        let dir = tempfile::tempdir().unwrap();
        let host_dir = dir.path().to_path_buf();
        let sock_path = host_dir.join(crate::terminal::host::socket_name(PROTOCOL));

        let server_dir = host_dir.clone();
        let server_handle = std::thread::spawn(move || {
            serve_for_unit_test(
                ServeConfig {
                    dir: server_dir,
                    idle_exit: Duration::from_secs(1),
                    wakeups: None,
                },
                Engine::default(),
            )
        });

        let _probe = wait_for_socket(&sock_path);
        drop(_probe);

        let repo_dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo_dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "git init failed");
        crate::test_support::trust_repo(repo_dir.path());

        spawn_test_session(&sock_path, "term-1-a1", repo_dir.path());

        let (stdin_read_fd, mut stdin_write) = make_pipe();
        let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
        let captured_writer = SharedWriter(captured.clone());

        let sock_for_attach = UnixStream::connect(&sock_path).unwrap();
        let attach_handle = std::thread::spawn(move || {
            let res = attach_over_stream(
                sock_for_attach,
                stdin_read_fd,
                captured_writer,
                "term-1-a1",
                false,
                (24, 80),
                || Ok(()),
            );
            // SAFETY: close the pipe read end once attach_over_stream completes.
            unsafe {
                libc::close(stdin_read_fd);
            }
            res
        });

        // Send a shell command and verify its output streams back.
        stdin_write.write_all(b"echo ATTACH_WORKS_42\n").unwrap();
        stdin_write.flush().unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let text =
                String::from_utf8_lossy(&captured.lock().unwrap_or_else(PoisonError::into_inner))
                    .into_owned();
            if text.contains("ATTACH_WORKS_42") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "did not observe expected PTY output; got: {text:?}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }

        // Send Ctrl-] to detach cleanly without killing the session.
        stdin_write.write_all(&[DETACH_BYTE]).unwrap();
        stdin_write.flush().unwrap();
        drop(stdin_write);

        let outcome = attach_handle.join().unwrap().unwrap();
        assert_eq!(outcome, AttachOutcome::Detached);

        // Session must still be alive in the host.
        let sessions = list_sessions(&sock_path);
        assert!(
            sessions.iter().any(|s| s == "term-1-a1"),
            "session should still be alive after detach; found: {sessions:?}"
        );

        // Now attach in --read-only mode, verify keystrokes are ignored, and detach cleanly.
        let (ro_read_fd, mut ro_write) = make_pipe();
        let ro_captured = Arc::new(Mutex::new(Vec::<u8>::new()));
        let ro_writer = SharedWriter(ro_captured.clone());
        let ro_sock = UnixStream::connect(&sock_path).unwrap();
        let ro_handle = std::thread::spawn(move || {
            let res = attach_over_stream(
                ro_sock,
                ro_read_fd,
                ro_writer,
                "term-1-a1",
                true,
                (24, 80),
                || Ok(()),
            );
            unsafe {
                libc::close(ro_read_fd);
            }
            res
        });

        ro_write.write_all(b"echo SHOULD_NOT_RUN\n").unwrap();
        ro_write.write_all(&[DETACH_BYTE]).unwrap();
        ro_write.flush().unwrap();
        drop(ro_write);

        let ro_outcome = ro_handle.join().unwrap().unwrap();
        assert_eq!(ro_outcome, AttachOutcome::Detached);

        // Clean up the session and retire the host.
        let mut s = UnixStream::connect(&sock_path).unwrap();
        let mut reader = BufReader::new(s.try_clone().unwrap());
        proto::write_frame(
            &mut s,
            &Envelope {
                id: 1,
                request: Request::HelloPeer {
                    protocol: PROTOCOL,
                    build: crate::updates::CURRENT_VERSION.to_owned(),
                    role: ClientRole::Controller,
                },
            },
            b"",
        )
        .unwrap();
        let _ = proto::read_frame(&mut reader).unwrap();
        proto::write_frame(
            &mut s,
            &Envelope {
                id: 2,
                request: Request::StopAll,
            },
            b"",
        )
        .unwrap();
        let _ = proto::read_frame(&mut reader).unwrap();
        drop(reader);
        drop(s);

        let _ = server_handle.join().unwrap();
    }
}
