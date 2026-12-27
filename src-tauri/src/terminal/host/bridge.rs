// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode-ptyd connect`: stdio-to-socket bridge for remote terminal transport.
//!
//! Bridges a caller's stdin/stdout (for example, over `ssh <host> waylode-ptyd connect`)
//! to a local `waylode-ptyd` Unix domain socket, auto-starting the detached
//! daemon if none is listening yet. Supports both:
//! - **Binary framed mode** (`proto::read_frame` / `proto::write_frame`), detected
//!   when the first byte on stdin is a length-prefix byte (not JSON).
//! - **NDJSON mode**, detected when the first byte on stdin is `{` or ASCII
//!   whitespace, translating newline-delimited JSON `Envelope` requests and
//!   `HostFrame` replies (with optional base64 `payload_b64`) over stdio.

#![cfg(unix)]

use super::proto::{self, Envelope};
use super::server;
use super::takeover;
use crate::procguard::LockedSpawn as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Maximum time `waylode-ptyd connect` waits for an auto-started daemon socket.
const CONNECT_SPAWN_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_POLL_INTERVAL: Duration = Duration::from_millis(25);
/// How long our input may take to say how it ended after the host is gone.
const INPUT_GRACE: Duration = Duration::from_millis(100);
const COPY_BUF_BYTES: usize = 16 * 1024;
const MAX_NDJSON_LINE_BYTES: usize = proto::MAX_HEADER_BYTES + proto::MAX_PAYLOAD_BYTES * 2;

/// Connects to the `waylode-ptyd` socket in `dir`, spawning a detached daemon
/// if needed, and bridges process stdin/stdout to the socket. Takes the place of
/// an earlier `connect` for `dir` ([`takeover`]), unless [`takeover::RESPECT_ENV`]
/// says to leave it.
pub fn run_connect(dir: Option<PathBuf>, idle_exit: Option<Duration>) -> i32 {
    let Some(dir) = dir.or_else(super::default_dir) else {
        eprintln!(
            "waylode-ptyd connect: the application config directory is unavailable; pass --dir"
        );
        return server::exit_code::FAILED;
    };
    let hook_dir = dir.clone();
    crate::procguard::set_shutdown_hook(move || {
        if takeover::displaced(&hook_dir) {
            eprintln!("waylode-ptyd connect: {}", takeover::TAKEN_OVER);
        }
    });
    let earlier = if std::env::var_os(takeover::RESPECT_ENV).is_some_and(|v| v == "1") {
        takeover::Earlier::Respect
    } else {
        takeover::Earlier::End
    };
    let Ok(turn) = takeover::take_turn(&dir, earlier) else {
        eprintln!("waylode-ptyd connect: {}", takeover::IN_USE);
        return server::exit_code::FAILED;
    };
    let connected = connect_or_spawn(&dir, idle_exit);
    drop(turn);
    let stream = match connected {
        Ok(stream) => stream,
        Err(err) => {
            eprintln!("waylode-ptyd connect: {err}");
            return server::exit_code::FAILED;
        }
    };
    let stdin = io::stdin();
    let stdout = io::stdout();
    match bridge_streams(stdin, stdout, stream) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("waylode-ptyd connect: bridge error: {err}");
            server::exit_code::FAILED
        }
    }
}

/// Connects to `<dir>/ptyd-v<PROTOCOL>.sock`, spawning a detached `waylode-ptyd`
/// daemon when the socket is not yet listening.
pub fn connect_or_spawn(dir: &Path, idle_exit: Option<Duration>) -> io::Result<UnixStream> {
    let socket = dir.join(super::socket_name(super::PROTOCOL));
    if let Ok(stream) = UnixStream::connect(&socket) {
        return Ok(stream);
    }
    spawn_detached_daemon(dir, idle_exit)?;
    let deadline = Instant::now() + CONNECT_SPAWN_TIMEOUT;
    loop {
        match UnixStream::connect(&socket) {
            Ok(stream) => return Ok(stream),
            Err(err) => {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        err.kind(),
                        format!(
                            "timed out waiting for waylode-ptyd socket at {}: {err}",
                            socket.display()
                        ),
                    ));
                }
                std::thread::sleep(CONNECT_POLL_INTERVAL);
            }
        }
    }
}

fn spawn_detached_daemon(dir: &Path, idle_exit: Option<Duration>) -> io::Result<()> {
    use std::os::unix::process::CommandExt as _;
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg("--dir").arg(dir);
    // This `connect`'s own; the host and its sessions outlive it.
    cmd.env_remove(takeover::RESPECT_ENV);
    if let Some(idle) = idle_exit {
        cmd.arg("--idle-exit-ms").arg(idle.as_millis().to_string());
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Put the daemon in its own session so it outlives the SSH connect pipe.
    // SAFETY: `setsid()` is async-signal-safe and takes no pointers.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let _child = cmd.spawn_locked()?;
    Ok(())
}

/// Bridges `stdin`/`stdout` with a connected `waylode-ptyd` Unix socket,
/// auto-detecting binary `proto` framing vs NDJSON handshake/framing from the
/// first byte received on `stdin`.
pub fn bridge_streams<R, W>(mut stdin: R, stdout: W, stream: UnixStream) -> io::Result<()>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let mut first = [0u8; 1];
    if !read_one(&mut stdin, &mut first)? {
        let _ = stream.shutdown(Shutdown::Both);
        return Ok(());
    }
    let is_ndjson = matches!(first[0], b'{' | b' ' | b'\t' | b'\r' | b'\n');
    let chained = io::Cursor::new(first).chain(stdin);
    if is_ndjson {
        bridge_ndjson(chained, stdout, stream)
    } else {
        bridge_binary(chained, stdout, stream)
    }
}

fn read_one(reader: &mut impl Read, buf: &mut [u8; 1]) -> io::Result<bool> {
    loop {
        match reader.read(buf) {
            Ok(0) => return Ok(false),
            Ok(_) => return Ok(true),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

/// The direction from our input to the host, on a thread of its own, and how it
/// ended. A panic in it is recorded by the supervisor and is an error here.
struct Copying {
    thread: std::thread::JoinHandle<()>,
    ended: std::sync::mpsc::Receiver<io::Result<()>>,
}

impl Copying {
    fn start(copy: impl FnOnce() -> io::Result<()> + Send + 'static) -> io::Result<Self> {
        let (tell, ended) = std::sync::mpsc::sync_channel(1);
        let thread = crate::supervisor::spawn_one_of_many(
            "ptyd-bridge-input",
            "terminal host bridge",
            move || {
                let _ = tell.send(copy());
            },
        )?;
        Ok(Self { thread, ended })
    }

    /// How the direction ended, once the host closed its side. It may still wait
    /// on an input that stays open and silent (SSH keeps it open until this
    /// process ends), so one that has not ended is left behind, not waited for.
    fn result(self) -> io::Result<()> {
        use std::sync::mpsc::RecvTimeoutError;
        match self.ended.recv_timeout(INPUT_GRACE) {
            Ok(result) => {
                let _ = self.thread.join();
                result
            }
            Err(RecvTimeoutError::Timeout) => Ok(()),
            Err(RecvTimeoutError::Disconnected) => {
                Err(io::Error::other("stdin bridge thread panicked"))
            }
        }
    }
}

fn bridge_binary<R, W>(mut stdin: R, mut stdout: W, stream: UnixStream) -> io::Result<()>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let mut sock_write = stream.try_clone()?;
    let mut sock_read = stream;

    let to_sock = Copying::start(move || {
        let mut buf = [0u8; COPY_BUF_BYTES];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    sock_write.write_all(&buf[..n])?;
                    sock_write.flush()?;
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
        let _ = sock_write.shutdown(Shutdown::Write);
        Ok(())
    })?;

    let mut out_err: io::Result<()> = Ok(());
    let mut buf = [0u8; COPY_BUF_BYTES];
    loop {
        match sock_read.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if let Err(err) = stdout.write_all(&buf[..n]).and_then(|()| stdout.flush()) {
                    out_err = Err(err);
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                out_err = Err(err);
                break;
            }
        }
    }
    let _ = sock_read.shutdown(Shutdown::Both);
    let in_res = to_sock.result();
    out_err?;
    in_res
}

fn bridge_ndjson<R, W>(stdin: R, mut stdout: W, stream: UnixStream) -> io::Result<()>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let mut sock_write = stream.try_clone()?;
    let mut sock_read = BufReader::new(stream);

    let to_sock = Copying::start(move || {
        let mut reader = BufReader::new(stdin);
        let mut line = String::new();
        loop {
            line.clear();
            let n = read_bounded_line(&mut reader, &mut line, MAX_NDJSON_LINE_BYTES)?;
            if n == 0 {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut value: serde_json::Value = serde_json::from_str(trimmed)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
            let payload = match value
                .as_object_mut()
                .and_then(|obj| obj.remove("payload_b64"))
            {
                Some(serde_json::Value::String(b64)) => BASE64
                    .decode(b64)
                    .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?,
                Some(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "payload_b64 must be a base64 string",
                    ));
                }
                None => Vec::new(),
            };
            let envelope: Envelope = serde_json::from_value(value)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
            proto::write_frame(&mut sock_write, &envelope, &payload)?;
        }
        let _ = sock_write.shutdown(Shutdown::Write);
        Ok(())
    })?;

    let mut out_err: io::Result<()> = Ok(());
    loop {
        match proto::read_frame(&mut sock_read) {
            Ok(None) => break,
            Ok(Some((header, payload))) => {
                let mut val: serde_json::Value = match serde_json::from_slice(&header) {
                    Ok(v) => v,
                    Err(err) => {
                        out_err = Err(io::Error::new(io::ErrorKind::InvalidData, err));
                        break;
                    }
                };
                if !payload.is_empty() {
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert(
                            "payload_b64".to_string(),
                            serde_json::Value::String(BASE64.encode(&payload)),
                        );
                    }
                }
                let serialized = match serde_json::to_string(&val) {
                    Ok(s) => s,
                    Err(err) => {
                        out_err = Err(io::Error::other(err));
                        break;
                    }
                };
                if let Err(err) = writeln!(stdout, "{serialized}").and_then(|()| stdout.flush()) {
                    out_err = Err(err);
                    break;
                }
            }
            Err(err) => {
                out_err = Err(err);
                break;
            }
        }
    }
    let _ = sock_read.get_ref().shutdown(Shutdown::Both);
    let in_res = to_sock.result();
    out_err?;
    in_res
}

fn read_bounded_line(
    reader: &mut impl BufRead,
    out: &mut String,
    max_bytes: usize,
) -> io::Result<usize> {
    let mut total = 0;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(total);
        }
        let newline_pos = available.iter().position(|&b| b == b'\n');
        let take = newline_pos.map_or(available.len(), |idx| idx + 1);
        if total + take > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "NDJSON line exceeds maximum frame size",
            ));
        }
        let chunk = std::str::from_utf8(&available[..take])
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        out.push_str(chunk);
        reader.consume(take);
        total += take;
        if newline_pos.is_some() {
            return Ok(total);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::host::proto::{Hello, HostFrame, Request, Retired, PROTOCOL};

    fn start_test_server(dir: PathBuf) -> (std::thread::JoinHandle<i32>, PathBuf) {
        let socket = dir.join(crate::terminal::host::socket_name(PROTOCOL));
        let serve_dir = dir.clone();
        let handle = std::thread::spawn(move || {
            server::serve(server::ServeConfig {
                dir: serve_dir,
                idle_exit: Duration::from_secs(10),
                wakeups: None,
            })
        });
        assert!(
            crate::test_support::wait_until(Duration::from_secs(5), || {
                UnixStream::connect(&socket).is_ok()
            }),
            "the test server never listened on {}",
            socket.display()
        );
        (handle, socket)
    }

    fn retire_test_server(socket: &Path) {
        let mut stream = UnixStream::connect(socket).unwrap();
        proto::write_frame(
            &mut stream,
            &Envelope {
                id: 99,
                request: Request::Retire,
            },
            b"",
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
        assert!(retired.retired);
    }

    #[test]
    fn binary_stdio_framing_round_trips_against_ptyd_server() {
        let dir = tempfile::tempdir().unwrap();
        let (server_thread, socket) = start_test_server(dir.path().to_path_buf());
        let stream = UnixStream::connect(&socket).unwrap();

        let (in_read, mut in_write) = std::os::unix::net::UnixStream::pair().unwrap();
        let (mut out_read, out_write) = std::os::unix::net::UnixStream::pair().unwrap();
        let bridge_thread = std::thread::spawn(move || bridge_streams(in_read, out_write, stream));

        proto::write_frame(
            &mut in_write,
            &Envelope {
                id: 1,
                request: Request::Hello {
                    protocol: PROTOCOL,
                    build: "test-bin".into(),
                },
            },
            b"",
        )
        .unwrap();
        proto::write_frame(
            &mut in_write,
            &Envelope {
                id: 2,
                request: Request::List,
            },
            b"",
        )
        .unwrap();

        let (h1, p1) = proto::read_frame(&mut out_read).unwrap().unwrap();
        assert!(p1.is_empty());
        let frame1: HostFrame = proto::decode(&h1).unwrap();
        let HostFrame::Reply {
            id: 1,
            ok: Some(val),
            error: None,
        } = frame1
        else {
            panic!("unexpected hello reply: {frame1:?}");
        };
        let hello: Hello = serde_json::from_value(val).unwrap();
        assert_eq!(hello.protocol, PROTOCOL);
        assert_eq!(hello.sessions, 0);

        let (h2, _) = proto::read_frame(&mut out_read).unwrap().unwrap();
        let frame2: HostFrame = proto::decode(&h2).unwrap();
        let HostFrame::Reply {
            id: 2,
            ok: Some(val),
            error: None,
        } = frame2
        else {
            panic!("unexpected list reply: {frame2:?}");
        };
        let sessions: Vec<serde_json::Value> = serde_json::from_value(val).unwrap();
        assert!(sessions.is_empty());

        drop(in_write);
        bridge_thread.join().unwrap().unwrap();
        retire_test_server(&socket);
        assert_eq!(server_thread.join().unwrap(), 0);
    }

    /// The host died while SSH still held our input open: `connect` must end, or
    /// the app keeps a connection that looks alive and never answers.
    #[test]
    fn a_host_that_goes_away_ends_the_bridge_while_input_stays_open() {
        for first in [&b"\0"[..], b"\n"] {
            let (host, stream) = UnixStream::pair().unwrap();
            let (in_read, mut in_write) = UnixStream::pair().unwrap();
            let (_out_read, out_write) = UnixStream::pair().unwrap();
            in_write.write_all(first).unwrap();
            let (tell, ended) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tell.send(bridge_streams(in_read, out_write, stream));
            });
            drop(host);
            // Whether it ends in an error depends on whether the byte was sent.
            let _ = ended
                .recv_timeout(Duration::from_secs(10))
                .expect("the bridge ends with the host");
            drop(in_write);
        }
    }

    #[test]
    fn ndjson_handshake_round_trips_against_ptyd_server() {
        let dir = tempfile::tempdir().unwrap();
        let (server_thread, socket) = start_test_server(dir.path().to_path_buf());
        let stream = UnixStream::connect(&socket).unwrap();

        let (in_read, mut in_write) = std::os::unix::net::UnixStream::pair().unwrap();
        let (out_read, out_write) = std::os::unix::net::UnixStream::pair().unwrap();
        let bridge_thread = std::thread::spawn(move || bridge_streams(in_read, out_write, stream));

        let ndjson_in = format!(
            "{{\"id\":1,\"op\":\"hello\",\"protocol\":{PROTOCOL},\"build\":\"test-ndjson\"}}\n\
             {{\"id\":2,\"op\":\"list\"}}\n"
        );
        in_write.write_all(ndjson_in.as_bytes()).unwrap();
        in_write.flush().unwrap();

        let mut reader = BufReader::new(out_read);
        let mut line1 = String::new();
        reader.read_line(&mut line1).unwrap();
        let reply1: serde_json::Value = serde_json::from_str(line1.trim()).unwrap();
        assert_eq!(reply1["kind"], "reply");
        assert_eq!(reply1["id"], 1);
        assert_eq!(reply1["ok"]["protocol"], PROTOCOL);

        let mut line2 = String::new();
        reader.read_line(&mut line2).unwrap();
        let reply2: serde_json::Value = serde_json::from_str(line2.trim()).unwrap();
        assert_eq!(reply2["kind"], "reply");
        assert_eq!(reply2["id"], 2);
        assert_eq!(reply2["ok"], serde_json::json!([]));

        drop(in_write);
        bridge_thread.join().unwrap().unwrap();
        retire_test_server(&socket);
        assert_eq!(server_thread.join().unwrap(), 0);
    }
}
