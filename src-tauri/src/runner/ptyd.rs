// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Multiplexed `waylode-ptyd connect` client over clean SSH pipes.
//!
//! `waylode-ptyd` enforces a single-client-per-daemon invariant
//! (`terminal::host::server`). [`RemotePtydClient`] maintains one persistent
//! non-TTY `ssh -T` stream per runner and multiplexes all RPCs (`Hello`,
//! `Spawn`, `Attach`, `List`, `Kill`, `Write`, `Resize`, `Ack`, `Detach`) and
//! streaming terminal output frames over that single stream using the frozen
//! binary `PROTOCOL = 6` frame format.

use super::error::{Code, RunnerRefusal};
use super::registry::Tools;
use super::ssh::SshEnv;
use super::transport;

/// Which remote session transport a runner uses, derived from its recorded [`Tools`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTransport<'a> {
    /// Multiplexed `waylode-ptyd connect` over clean non-TTY SSH pipes.
    WaylodePtyd(&'a str),
    /// Classic `tmux -L waylode` sessions over SSH.
    Tmux(&'a str),
}

/// Validates a recorded remote tool binary path (absolute, single-line,
/// bounded, and POSIX-quotable through [`transport::sh_quote_recorded`]).
fn validate_tool_path<'a>(path: &'a str, label: &str) -> Result<&'a str, RunnerRefusal> {
    if !path.starts_with('/') || !transport::is_remote_text(path) {
        return Err(RunnerRefusal::new(
            Code::RunnerNotReady,
            format!(
                "The recorded {label} path is empty, not absolute, or holds a line break, so \
                 Waylode will not run it on the runner."
            ),
        ));
    }
    let _ = transport::sh_quote_recorded(path)?;
    Ok(path)
}

/// Selects the session transport for a runner from its recorded [`Tools`].
///
/// - When `tools.waylode_ptyd` is `Some(path)`, validates `path` strictly
///   (failing closed with [`Code::RunnerNotReady`] if empty, multiline, or
///   non-absolute) and selects [`SessionTransport::WaylodePtyd`].
/// - Otherwise validates `tools.tmux` and selects [`SessionTransport::Tmux`],
///   failing closed with [`Code::RunnerNotReady`] when absent or invalid.
pub fn select_transport(tools: &Tools) -> Result<SessionTransport<'_>, RunnerRefusal> {
    if let Some(ptyd) = tools.waylode_ptyd.as_deref() {
        let valid = validate_tool_path(ptyd, "waylode-ptyd")?;
        return Ok(SessionTransport::WaylodePtyd(valid));
    }
    if !tools.tmux.is_empty() {
        let valid = validate_tool_path(&tools.tmux, "tmux")?;
        return Ok(SessionTransport::Tmux(valid));
    }
    Err(RunnerRefusal::new(
        Code::RunnerNotReady,
        "Neither waylode-ptyd nor tmux is recorded for this runner; probe it again.",
    ))
}

mod client {
    use super::super::ssh;
    use super::*;
    use crate::terminal::host::proto::{
        self, Envelope, Hello, HostFrame, Request, SpawnReply, PROTOCOL,
    };
    use crate::terminal::host::takeover::{IN_USE, TAKEN_OVER};
    use crate::terminal::{
        OutputSink, RemoteTerminalHandle, SessionEnded, SessionEvents, SpawnRequest,
        TerminalExitPayload, TerminalListing, TerminalSpawned,
    };
    use serde::de::DeserializeOwned;
    use std::collections::HashMap;
    use std::io::{BufReader, Read, Write};
    use std::net::{Shutdown, SocketAddr, TcpStream};
    use std::process::ChildStdin;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    const HELLO_TIMEOUT: Duration = Duration::from_secs(15);
    const CALL_TIMEOUT: Duration = Duration::from_secs(20);
    /// How long an open stream may stay silent before a person's request gives
    /// up on it and opens another.
    const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
    const SPAWN_TIMEOUT: Duration = Duration::from_secs(30);
    const IO_TIMEOUT: Duration = Duration::from_secs(10);
    /// How long a stopped session's exit has to arrive after the host's reply.
    const EXIT_GRACE: Duration = Duration::from_secs(2);
    /// How long a closed stream waits for what ssh still has to say on stderr.
    const STDERR_GRACE: Duration = Duration::from_millis(500);
    /// How long the kill switch leaves a runner another Waylode took over alone
    /// before it takes it back for a stop the person asked for.
    const TAKEN_OVER_PAUSE: Duration = Duration::from_secs(60);

    /// The runners another Waylode took over from this app, and when. Reconnecting
    /// takes a runner back, so a refresh must not: two laptops, or two aliases of
    /// one host, would end each other's tabs in turn. Only the person's own
    /// request ([`forget_taken_over`]) or a stop still owed lifts it.
    static TAKEN_OVER_AT: Mutex<Vec<(String, String, Instant)>> = Mutex::new(Vec::new());

    fn note_taken_over(alias: &str, waylode_ptyd: &str) {
        let mut taken = TAKEN_OVER_AT.lock().unwrap_or_else(PoisonError::into_inner);
        taken.retain(|(a, p, _)| !(a == alias && p == waylode_ptyd));
        taken.push((alias.to_string(), waylode_ptyd.to_string(), Instant::now()));
    }

    /// The person asked for this runner: the next connection may take it back.
    pub fn forget_taken_over(alias: &str, waylode_ptyd: &str) {
        TAKEN_OVER_AT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(a, p, _)| !(a == alias && p == waylode_ptyd));
    }

    /// The kill switch owes this runner a stop: it may take it back too, once
    /// the pause is over.
    pub fn forget_old_take_over(alias: &str, waylode_ptyd: &str) {
        TAKEN_OVER_AT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(a, p, at)| {
                !(a == alias && p == waylode_ptyd && at.elapsed() >= TAKEN_OVER_PAUSE)
            });
    }

    /// Refuses to connect to a runner another Waylode took over.
    fn check_not_taken_over(alias: &str, waylode_ptyd: &str) -> Result<(), RunnerRefusal> {
        let taken = TAKEN_OVER_AT.lock().unwrap_or_else(PoisonError::into_inner);
        if taken
            .iter()
            .any(|(a, p, _)| a == alias && p == waylode_ptyd)
        {
            return Err(RunnerRefusal::new(
                Code::RunnerUnreachable,
                "Another Waylode took over this runner's sessions. Reconnect to one of them \
                 here to take them back.",
            ));
        }
        Ok(())
    }

    /// What the end of a stream that said `tail` on stderr means.
    fn refusal_of(tail: &str) -> RunnerRefusal {
        if tail.contains(TAKEN_OVER) {
            return RunnerRefusal::new(
                Code::RunnerUnreachable,
                "Another Waylode took over this runner's sessions.",
            );
        }
        if tail.contains(IN_USE) {
            return RunnerRefusal::new(
                Code::RunnerUnreachable,
                "Another connection is using this runner's sessions. Reconnect to one of them \
                 here to move them to this app.",
            );
        }
        ssh::classify_failure(tail)
    }

    type Waiter = mpsc::Sender<Result<serde_json::Value, String>>;

    /// Callback invoked with the local tab id when a remote session exits.
    pub type ExitCallback = Arc<dyn Fn(&str) + Send + Sync>;

    /// Local tab output and exit callbacks bound to one remote `waylode-ptyd` session.
    #[derive(Clone)]
    pub struct ViewBinding {
        /// Local terminal tab id returned to the UI (`TerminalSpawned.id`).
        pub local_id: String,
        /// Sink that receives raw output bytes and the end-of-output marker.
        pub sink: OutputSink,
        /// Optional exit event emitter (desktop UI `AppEvents`).
        pub events: Option<Arc<dyn SessionEvents>>,
        /// Optional cleanup callback invoked when the remote session exits.
        pub on_exit: Option<ExitCallback>,
    }

    impl ViewBinding {
        /// Ends this tab without an exit from the runner: `why` is shown in it.
        /// `ours` says Waylode ended the view on purpose, so the tab offers no
        /// recovery. Call it only for a binding just taken out of `views`, so a
        /// tab never ends twice, and never with a lock held.
        fn end_without_exit(&self, why: String, ours: bool) {
            let _ = self.sink.end(&self.local_id);
            if let Some(events) = &self.events {
                events.exit(SessionEnded {
                    payload: TerminalExitPayload {
                        id: self.local_id.clone(),
                        exit_code: None,
                        signal: String::new(),
                        error: Some(why),
                        reaped: false,
                        ended_by_gitpulse: ours,
                    },
                    ended_by_gitpulse: ours,
                    program: String::new(),
                    // Not known here, and never the alias: this is read as a path.
                    cwd: String::new(),
                });
            }
            if let Some(on_exit) = &self.on_exit {
                on_exit(&self.local_id);
            }
        }
    }

    struct Inner {
        alias: String,
        waylode_ptyd: String,
        writer: Mutex<Option<Box<dyn Write + Send>>>,
        next_id: AtomicU64,
        pending: Mutex<HashMap<u64, Waiter>>,
        /// Never held over an RPC: the reader needs it to deliver output.
        views: Mutex<HashMap<String, ViewBinding>>,
        /// Held while a session's view changes hands, RPCs included, so a late
        /// `Detach` for the old view cannot let go of the new one.
        view_change: Mutex<()>,
        stderr_buf: Mutex<Vec<u8>>,
        /// Whether stderr has ended, and its waiter.
        stderr_ended: (Mutex<bool>, Condvar),
        alive: AtomicBool,
        /// Frames received so far.
        frames: AtomicU64,
        /// Set by [`Inner::close`]: this side ended the stream.
        closed_here: AtomicBool,
        child: Mutex<Option<ssh::StreamChild>>,
        /// Optional loopback TCP socket handle shut down on [`Inner::close`] so
        /// blocked reader threads wake immediately on both Windows and Unix.
        shutdown_socket: Mutex<Option<TcpStream>>,
    }

    impl Inner {
        /// Closes the stream, shuts down any loopback TCP bridge socket, then
        /// stops and reaps the process that carried it.
        fn close(&self) {
            self.closed_here.store(true, Ordering::SeqCst);
            self.alive.store(false, Ordering::SeqCst);
            // Shut down any loopback TCP socket first so a blocked reader
            // thread wakes immediately on Windows and Unix.
            let socket = self
                .shutdown_socket
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(socket) = socket {
                let _ = socket.shutdown(Shutdown::Both);
            }
            // The process next: a call blocked on a full pipe holds the writer,
            // and stopping/reaping the child (via procguard job/tree kill on
            // Windows and Unix) closes its stdout/stderr write handles so
            // reader threads unblock without leaking orphan ssh.exe children.
            let child = self
                .child
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some((mut child, registration)) = child {
                let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
            }
            let _ = self
                .writer
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
        }

        fn views(&self) -> MutexGuard<'_, HashMap<String, ViewBinding>> {
            self.views.lock().unwrap_or_else(PoisonError::into_inner)
        }

        fn is_bound(&self, remote_session_id: &str, local_id: &str) -> bool {
            self.views()
                .get(remote_session_id)
                .is_some_and(|view| view.local_id == local_id)
        }

        /// Removes the session's view only while it is `local_id`'s: another tab
        /// may have taken the session since.
        fn unbind(&self, remote_session_id: &str, local_id: &str) -> Option<ViewBinding> {
            let mut views = self.views();
            views
                .get(remote_session_id)
                .is_some_and(|view| view.local_id == local_id)
                .then(|| views.remove(remote_session_id))
                .flatten()
        }

        fn note_stderr_ended(&self) {
            *self
                .stderr_ended
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = true;
            self.stderr_ended.1.notify_all();
        }

        /// Waits briefly for the last of stderr, which says why ssh ended.
        fn wait_for_stderr(&self) {
            let ended = self
                .stderr_ended
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let _ = self
                .stderr_ended
                .1
                .wait_timeout_while(ended, STDERR_GRACE, |ended| !*ended)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            self.close();
        }
    }

    /// Persistent multiplexed client for one runner's `waylode-ptyd connect` stream.
    #[derive(Clone)]
    pub struct RemotePtydClient {
        inner: Arc<Inner>,
    }

    impl std::fmt::Debug for RemotePtydClient {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("RemotePtydClient")
                .field("alias", &self.inner.alias)
                .field("waylode_ptyd", &self.inner.waylode_ptyd)
                .field("alive", &self.is_alive())
                .finish()
        }
    }

    impl RemotePtydClient {
        /// Spawns a single clean non-TTY `ssh -T` process running
        /// `waylode-ptyd connect --dir "$HOME/.waylode-runner/ptyd"` and
        /// completes the `PROTOCOL = 6` `Request::Hello` handshake. `take_over`
        /// ends a connection that already serves someone; without it that one
        /// keeps the runner and this is refused.
        pub fn connect(
            env: &SshEnv,
            alias: &str,
            waylode_ptyd: &str,
            take_over: bool,
        ) -> Result<Self, RunnerRefusal> {
            Self::connect_over(env, alias, waylode_ptyd, take_over, ssh::stream_argv)
        }

        /// [`Self::connect`] over the connection a sign-in left open
        /// ([`ssh::shared_stream_argv`]).
        pub fn connect_shared(
            env: &SshEnv,
            alias: &str,
            waylode_ptyd: &str,
            take_over: bool,
        ) -> Result<Self, RunnerRefusal> {
            Self::connect_over(env, alias, waylode_ptyd, take_over, ssh::shared_stream_argv)
        }

        fn connect_over(
            env: &SshEnv,
            alias: &str,
            waylode_ptyd: &str,
            take_over: bool,
            argv: fn(&SshEnv, &str, &str) -> Result<Vec<String>, RunnerRefusal>,
        ) -> Result<Self, RunnerRefusal> {
            check_not_taken_over(alias, waylode_ptyd)?;
            let remote = ssh::ptyd_connect_command(waylode_ptyd, take_over)?;
            let child = ssh::spawn_stream(env, &argv(env, alias, &remote)?)?;
            Self::from_child(child, alias, waylode_ptyd, HELLO_TIMEOUT)
        }

        /// Spawns a single clean non-TTY transport process (such as
        /// `podman exec -i` / `docker exec -i`) running `waylode-ptyd connect`
        /// and completes the `PROTOCOL = 6` `Request::Hello` handshake.
        pub fn connect_transport(
            spec: &transport::via::TransportCommandSpec,
            alias: &str,
            waylode_ptyd: &str,
        ) -> Result<Self, RunnerRefusal> {
            check_not_taken_over(alias, waylode_ptyd)?;
            let child = ssh::spawn_transport_stream(spec)?;
            Self::from_child(child, alias, waylode_ptyd, HELLO_TIMEOUT)
        }

        /// Optional `ssh -W <remote_target>` stdio-forward fallback for
        /// environments where Windows pipe buffering or proxy wrappers disrupt
        /// raw binary `PROTOCOL = 6` framing over `ssh -T`.
        pub fn connect_stdio_forward(
            env: &SshEnv,
            alias: &str,
            remote_target: &str,
            waylode_ptyd: &str,
        ) -> Result<Self, RunnerRefusal> {
            check_not_taken_over(alias, waylode_ptyd)?;
            let argv = ssh::stdio_forward_argv(env, alias, remote_target)?;
            let child = ssh::spawn_stream(env, &argv)?;
            Self::from_child(child, alias, waylode_ptyd, HELLO_TIMEOUT)
        }

        /// Optional loopback TCP bridge fallback (`127.0.0.1` / `[::1]` only)
        /// for connecting `RemotePtydClient` over a local TCP forward without
        /// Windows pipe buffering. Rejects non-loopback addresses fail-closed.
        pub fn connect_loopback_tcp(
            addr: SocketAddr,
            alias: &str,
            waylode_ptyd: &str,
        ) -> Result<Self, RunnerRefusal> {
            if !addr.ip().is_loopback() {
                return Err(RunnerRefusal::new(
                    Code::InvalidConfig,
                    "Loopback TCP bridge only permits loopback addresses (127.0.0.1 or [::1]).",
                ));
            }
            check_not_taken_over(alias, waylode_ptyd)?;
            let stream = TcpStream::connect_timeout(&addr, HELLO_TIMEOUT).map_err(|err| {
                RunnerRefusal::new(
                    Code::RunnerUnreachable,
                    format!("Could not connect to loopback TCP bridge {addr}: {err}"),
                )
            })?;
            Self::from_tcp_stream(stream, None, alias, waylode_ptyd, HELLO_TIMEOUT)
        }

        /// Binds `RemotePtydClient` to an already-connected loopback `TcpStream`
        /// (optionally owned alongside a supervising `ssh` child process) and
        /// completes the `PROTOCOL = 6` `Request::Hello` handshake.
        pub(crate) fn from_tcp_stream(
            stream: TcpStream,
            child: Option<ssh::StreamChild>,
            alias: &str,
            waylode_ptyd: &str,
            hello_timeout: Duration,
        ) -> Result<Self, RunnerRefusal> {
            let _ = stream.set_nodelay(true);
            let reader = stream.try_clone().map_err(|err| {
                RunnerRefusal::new(
                    Code::RunnerUnreachable,
                    format!("Could not clone loopback TCP reader: {err}"),
                )
            })?;
            let shutdown_handle = stream.try_clone().map_err(|err| {
                RunnerRefusal::new(
                    Code::RunnerUnreachable,
                    format!("Could not clone loopback TCP shutdown handle: {err}"),
                )
            })?;
            let inner = Arc::new(Inner {
                alias: alias.to_string(),
                waylode_ptyd: waylode_ptyd.to_string(),
                writer: Mutex::new(Some(Box::new(stream))),
                next_id: AtomicU64::new(1),
                pending: Mutex::new(HashMap::new()),
                views: Mutex::new(HashMap::new()),
                view_change: Mutex::new(()),
                stderr_buf: Mutex::new(Vec::new()),
                stderr_ended: (Mutex::new(false), Condvar::new()),
                alive: AtomicBool::new(true),
                frames: AtomicU64::new(0),
                closed_here: AtomicBool::new(false),
                child: Mutex::new(child),
                shutdown_socket: Mutex::new(Some(shutdown_handle)),
            });
            inner.note_stderr_ended();
            Self::start(inner, reader, hello_timeout)
        }

        fn from_child(
            (mut child, registration): ssh::StreamChild,
            alias: &str,
            waylode_ptyd: &str,
            hello_timeout: Duration,
        ) -> Result<Self, RunnerRefusal> {
            let stdin: ChildStdin = child.stdin.take().ok_or_else(|| {
                RunnerRefusal::new(
                    Code::RunnerUnreachable,
                    "runner stream did not provide stdin.",
                )
            })?;
            let stdout = child.stdout.take().ok_or_else(|| {
                RunnerRefusal::new(
                    Code::RunnerUnreachable,
                    "runner stream did not provide stdout.",
                )
            })?;
            let stderr = child.stderr.take();

            let inner = Arc::new(Inner {
                alias: alias.to_string(),
                waylode_ptyd: waylode_ptyd.to_string(),
                writer: Mutex::new(Some(Box::new(stdin))),
                next_id: AtomicU64::new(1),
                pending: Mutex::new(HashMap::new()),
                views: Mutex::new(HashMap::new()),
                view_change: Mutex::new(()),
                stderr_buf: Mutex::new(Vec::new()),
                stderr_ended: (Mutex::new(false), Condvar::new()),
                alive: AtomicBool::new(true),
                frames: AtomicU64::new(0),
                closed_here: AtomicBool::new(false),
                child: Mutex::new(Some((child, registration))),
                shutdown_socket: Mutex::new(None),
            });

            if let Some(mut stderr_pipe) = stderr {
                let inner_err = Arc::clone(&inner);
                let started = crate::supervisor::spawn_one_of_many(
                    format!("ptyd-stderr-{alias}"),
                    "remote terminal host messages",
                    move || {
                        let mut buf = [0u8; 4096];
                        loop {
                            match stderr_pipe.read(&mut buf) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    let mut guard = inner_err
                                        .stderr_buf
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner);
                                    guard.extend_from_slice(&buf[..n]);
                                    if guard.len() > ssh::MAX_STDERR_TAIL * 2 {
                                        let drain = guard.len() - ssh::MAX_STDERR_TAIL;
                                        guard.drain(..drain);
                                    }
                                }
                            }
                        }
                        inner_err.note_stderr_ended();
                    },
                );
                if started.is_err() {
                    inner.note_stderr_ended();
                }
            } else {
                inner.note_stderr_ended();
            }

            Self::start(inner, stdout, hello_timeout)
        }

        /// Reads the stream and introduces this app. A stream whose hello fails
        /// is closed here: its threads keep it alive, so nothing else would, and
        /// the host could still accept it later as its one client.
        fn start<R: Read + Send + 'static>(
            inner: Arc<Inner>,
            reader: R,
            hello_timeout: Duration,
        ) -> Result<Self, RunnerRefusal> {
            Self::start_reader(Arc::clone(&inner), reader);
            let client = Self { inner };
            if let Err(err) = client.handshake(hello_timeout) {
                client.close();
                return Err(err);
            }
            Ok(client)
        }

        /// Creates a client directly over arbitrary `Read` + `Write` streams
        /// (used by in-process unit tests against `terminal::host::bridge`).
        #[cfg(test)]
        pub(crate) fn from_streams<R, W>(
            alias: &str,
            waylode_ptyd: &str,
            reader: R,
            writer: W,
        ) -> Result<Self, RunnerRefusal>
        where
            R: Read + Send + 'static,
            W: Write + Send + 'static,
        {
            let inner = Arc::new(Inner {
                alias: alias.to_string(),
                waylode_ptyd: waylode_ptyd.to_string(),
                writer: Mutex::new(Some(Box::new(writer))),
                next_id: AtomicU64::new(1),
                pending: Mutex::new(HashMap::new()),
                views: Mutex::new(HashMap::new()),
                view_change: Mutex::new(()),
                stderr_buf: Mutex::new(Vec::new()),
                stderr_ended: (Mutex::new(false), Condvar::new()),
                alive: AtomicBool::new(true),
                frames: AtomicU64::new(0),
                closed_here: AtomicBool::new(false),
                child: Mutex::new(None),
                shutdown_socket: Mutex::new(None),
            });
            inner.note_stderr_ended();
            Self::start(inner, reader, HELLO_TIMEOUT)
        }

        fn start_reader<R: Read + Send + 'static>(inner: Arc<Inner>, reader: R) {
            let name = format!("ptyd-reader-{}", inner.alias);
            let _ = crate::supervisor::spawn_one_of_many(name, "remote terminal host", move || {
                let mut reader = BufReader::new(reader);
                loop {
                    match proto::read_frame(&mut reader) {
                        Ok(Some((header, payload))) => {
                            inner.frames.fetch_add(1, Ordering::Relaxed);
                            let frame: HostFrame = match proto::decode(&header) {
                                Ok(frame) => frame,
                                Err(err) => {
                                    log::warn!(
                                        target: "runner",
                                        "remote waylode-ptyd frame decode error: {err}"
                                    );
                                    break;
                                }
                            };
                            dispatch_frame(&inner, frame, payload);
                        }
                        Ok(None) => break,
                        Err(err) => {
                            log::debug!(
                                target: "runner",
                                "remote waylode-ptyd stream ended: {err}"
                            );
                            break;
                        }
                    }
                }
                inner.alive.store(false, Ordering::SeqCst);
                let closed_here = inner.closed_here.load(Ordering::SeqCst);
                if !closed_here {
                    inner.wait_for_stderr();
                }
                let tail = stderr_snapshot(&inner);
                let taken_over = !closed_here && tail.contains(TAKEN_OVER);
                if taken_over {
                    note_taken_over(&inner.alias, &inner.waylode_ptyd);
                }
                let disconnect_msg = if tail.is_empty() {
                    "The connection to remote waylode-ptyd was closed.".to_string()
                } else {
                    tail.clone()
                };
                let waiters: Vec<Waiter> = inner
                    .pending
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .drain()
                    .map(|(_, tx)| tx)
                    .collect();
                for tx in waiters {
                    let _ = tx.send(Err(disconnect_msg.clone()));
                }
                // This also runs when Waylode closed the stream itself, so the
                // words fit both.
                let why = if taken_over {
                    "Another Waylode took over this runner's sessions. This session is still \
                     running there; reconnecting here takes it back."
                        .to_string()
                } else {
                    let said = if tail.is_empty() {
                        String::new()
                    } else {
                        format!(" SSH said: {tail}")
                    };
                    format!(
                        "The connection to the runner closed.{said} The remote session may still \
                         be running; reconnect to it from SSH Runners."
                    )
                };
                let views: Vec<ViewBinding> = inner.views().drain().map(|(_, v)| v).collect();
                for view in views {
                    view.end_without_exit(why.clone(), false);
                }
            });
        }

        fn handshake(&self, timeout: Duration) -> Result<(), RunnerRefusal> {
            let hello: Hello = self.call_rpc(
                Request::Hello {
                    protocol: PROTOCOL,
                    build: env!("CARGO_PKG_VERSION").to_string(),
                },
                b"",
                timeout,
            )?;
            if hello.protocol != PROTOCOL {
                return Err(RunnerRefusal::new(
                    Code::RunnerNotReady,
                    format!(
                        "Remote waylode-ptyd speaks protocol {} (expected {PROTOCOL}).",
                        hello.protocol
                    ),
                ));
            }
            Ok(())
        }

        /// Whether the underlying `waylode-ptyd connect` stream is still open.
        pub fn is_alive(&self) -> bool {
            self.inner.alive.load(Ordering::Acquire)
        }

        /// Whether the host still answers. An open stream may be dead (after a
        /// sleep or a change of network ssh notices only a minute later). One that
        /// is slow but still delivering is not.
        pub fn answers(&self) -> bool {
            self.answers_within(ANSWER_TIMEOUT)
        }

        fn answers_within(&self, timeout: Duration) -> bool {
            let before = self.inner.frames.load(Ordering::Relaxed);
            self.call_raw(Request::List, b"", timeout).is_ok()
                || (self.is_alive() && self.inner.frames.load(Ordering::Relaxed) != before)
        }

        /// Whether this client was opened for the same host alias and binary path.
        pub fn matches(&self, alias: &str, waylode_ptyd: &str) -> bool {
            self.inner.alias == alias && self.inner.waylode_ptyd == waylode_ptyd
        }

        /// Explicitly closes the stream and stops the SSH bridge process.
        pub fn close(&self) {
            self.inner.close();
        }

        /// Underlying pointer identity for `TabTransport` equality checks.
        pub fn ptr_eq(&self, other: &Self) -> bool {
            Arc::ptr_eq(&self.inner, &other.inner)
        }

        fn call_raw(
            &self,
            request: Request,
            payload: &[u8],
            timeout: Duration,
        ) -> Result<serde_json::Value, CallError> {
            if !self.is_alive() {
                return Err(CallError::Transport(self.classify_disconnect()));
            }
            let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
            let (tx, rx) = mpsc::channel();
            {
                let mut pending = self
                    .inner
                    .pending
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                pending.insert(id, tx);
            }
            let envelope = Envelope { id, request };
            let write_res = {
                let mut writer_guard = self
                    .inner
                    .writer
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                match writer_guard.as_mut() {
                    Some(writer) => proto::write_frame(writer, &envelope, payload),
                    None => Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "remote waylode-ptyd stream is closed",
                    )),
                }
            };
            if let Err(err) = write_res {
                self.inner
                    .pending
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&id);
                self.inner.alive.store(false, Ordering::SeqCst);
                return Err(CallError::Transport(self.classify_io_error(&err)));
            }
            match rx.recv_timeout(timeout) {
                Ok(Ok(val)) => Ok(val),
                Ok(Err(msg)) => {
                    if !self.is_alive() {
                        Err(CallError::Transport(self.classify_disconnect()))
                    } else {
                        Err(CallError::Remote(msg))
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    self.inner
                        .pending
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&id);
                    Err(CallError::Transport(RunnerRefusal::new(
                        Code::RunnerUnreachable,
                        "Timed out waiting for remote waylode-ptyd reply.",
                    )))
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.inner.alive.store(false, Ordering::SeqCst);
                    Err(CallError::Transport(self.classify_disconnect()))
                }
            }
        }

        fn call_rpc<T: DeserializeOwned>(
            &self,
            request: Request,
            payload: &[u8],
            timeout: Duration,
        ) -> Result<T, RunnerRefusal> {
            let value = self
                .call_raw(request, payload, timeout)
                .map_err(CallError::into_refusal)?;
            serde_json::from_value(value).map_err(|err| {
                RunnerRefusal::new(
                    Code::RemoteFailed,
                    format!("Remote waylode-ptyd returned an unexpected reply: {err}"),
                )
            })
        }

        fn classify_disconnect(&self) -> RunnerRefusal {
            // Give stderr a brief moment if the child just exited.
            if let Ok(mut guard) = self.inner.child.lock() {
                if let Some((child, registration)) = guard.as_mut() {
                    let _ = registration.poll(|| child.try_wait());
                }
            }
            let tail = stderr_snapshot(&self.inner);
            if !tail.is_empty() {
                return refusal_of(&tail);
            }
            RunnerRefusal::new(
                Code::RunnerUnreachable,
                "The remote waylode-ptyd connection closed unexpectedly.",
            )
        }

        fn classify_io_error(&self, err: &std::io::Error) -> RunnerRefusal {
            let tail = stderr_snapshot(&self.inner);
            if !tail.is_empty() {
                return refusal_of(&tail);
            }
            RunnerRefusal::new(
                Code::RunnerUnreachable,
                format!("Could not write to remote waylode-ptyd stream: {err}"),
            )
        }

        /// Lists active sessions held by the remote `waylode-ptyd` daemon.
        pub fn list(&self) -> Result<Vec<TerminalListing>, RunnerRefusal> {
            self.call_rpc(Request::List, b"", CALL_TIMEOUT)
        }

        /// Spawns a new PTY session on the remote `waylode-ptyd` daemon and binds
        /// its live output/exit stream to `binding`. A session a tab already shows
        /// is refused and that tab is left as it was.
        pub fn spawn(
            &self,
            request: SpawnRequest,
            binding: ViewBinding,
        ) -> Result<TerminalSpawned, RunnerRefusal> {
            let remote_id = request.session_id.clone();
            let local_id = binding.local_id.clone();
            {
                let mut views = self.inner.views();
                if views.contains_key(&remote_id) {
                    return Err(RunnerRefusal::new(
                        Code::RemoteFailed,
                        "This session is already shown in a tab.",
                    ));
                }
                views.insert(remote_id.clone(), binding);
            }
            let res: Result<SpawnReply, RunnerRefusal> =
                self.call_rpc(Request::Spawn { request }, b"", SPAWN_TIMEOUT);
            match res {
                Ok(mut reply) => {
                    reply.spawned.id = local_id;
                    Ok(reply.spawned)
                }
                Err(err) => {
                    self.inner.unbind(&remote_id, &local_id);
                    Err(err)
                }
            }
        }

        /// Attaches a new view to an already-running remote `waylode-ptyd` session
        /// without spawning a new process. A tab that already shows the session
        /// gives it up and is told so.
        pub fn attach(
            &self,
            remote_session_id: &str,
            rows: u16,
            cols: u16,
            binding: ViewBinding,
        ) -> Result<TerminalSpawned, RunnerRefusal> {
            let local_id = binding.local_id.clone();
            let _changing = self.view_change();
            // The host refuses a session a view still holds. Every view it knows
            // of is this client's, so let go of it first, also when no tab here
            // shows the session (a reloaded page, a start that timed out). If this
            // fails the tab that shows it now keeps it.
            self.call_raw(
                Request::Detach {
                    session: remote_session_id.to_string(),
                },
                b"",
                IO_TIMEOUT,
            )
            .map_err(CallError::into_refusal)?;
            // `None` too when the session ended meanwhile: that tab has its exit.
            let old = self
                .inner
                .views()
                .insert(remote_session_id.to_string(), binding);
            let res: Result<TerminalSpawned, RunnerRefusal> = self.call_rpc(
                Request::Attach {
                    session: remote_session_id.to_string(),
                    rows,
                    cols,
                },
                b"",
                CALL_TIMEOUT,
            );
            if res.is_err() {
                self.inner.unbind(remote_session_id, &local_id);
            }
            if let Some(old) = old {
                // Ended either way: after the Detach the host sends it nothing.
                let why = if res.is_ok() {
                    "This session was opened in another tab."
                } else {
                    "This session was being opened in another tab, and that failed. It may still \
                     be running; reconnect to it from SSH Runners."
                };
                old.end_without_exit(why.to_string(), true);
            }
            match res {
                Ok(mut spawned) => {
                    spawned.id = local_id;
                    Ok(spawned)
                }
                Err(err) => Err(err),
            }
        }

        fn view_change(&self) -> MutexGuard<'_, ()> {
            self.inner
                .view_change
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        }

        /// Kills a session on the remote `waylode-ptyd` daemon. Its tab keeps its
        /// view, because the host's `Exit` frame is what ends the tab; a session
        /// the host no longer has sends none, so its tab is ended here.
        pub fn kill(&self, remote_session_id: &str) -> Result<(), CallError> {
            let shown = self
                .inner
                .views()
                .get(remote_session_id)
                .map(|view| view.local_id.clone());
            let result = self.call_raw(
                Request::Kill {
                    session: remote_session_id.to_string(),
                },
                b"",
                CALL_TIMEOUT,
            );
            let gone = match &result {
                Ok(_) => true,
                Err(CallError::Remote(msg)) => msg.to_ascii_lowercase().contains("not found"),
                Err(CallError::Transport(_)) => false,
            };
            if let Some(local_id) = shown.filter(|_| gone) {
                let deadline = Instant::now() + EXIT_GRACE;
                while result.is_ok()
                    && self.inner.is_bound(remote_session_id, &local_id)
                    && Instant::now() < deadline
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                if let Some(view) = self.inner.unbind(remote_session_id, &local_id) {
                    view.end_without_exit(
                        "The session was stopped, and the runner did not say how it ended."
                            .to_string(),
                        true,
                    );
                }
            }
            result.map(|_| ())
        }

        /// Writes raw input bytes to a remote `waylode-ptyd` session.
        pub fn write(&self, remote_session_id: &str, data: &[u8]) -> Result<(), String> {
            self.call_raw(
                Request::Write {
                    session: remote_session_id.to_string(),
                },
                data,
                IO_TIMEOUT,
            )
            .map(|_| ())
            .map_err(CallError::into_message)
        }

        /// Resizes a remote `waylode-ptyd` session's PTY.
        pub fn resize(&self, remote_session_id: &str, rows: u16, cols: u16) -> Result<(), String> {
            self.call_raw(
                Request::Resize {
                    session: remote_session_id.to_string(),
                    rows,
                    cols,
                },
                b"",
                IO_TIMEOUT,
            )
            .map(|_| ())
            .map_err(CallError::into_message)
        }

        /// Acknowledges painted output bytes for a remote `waylode-ptyd` session.
        pub fn ack(&self, remote_session_id: &str, bytes: usize) -> Result<(), String> {
            self.call_raw(
                Request::Ack {
                    session: remote_session_id.to_string(),
                    bytes,
                },
                b"",
                IO_TIMEOUT,
            )
            .map(|_| ())
            .map_err(CallError::into_message)
        }

        /// Detaches `local_id`'s view from a remote `waylode-ptyd` session without
        /// killing the remote agent process. Does nothing when that tab no longer
        /// shows the session: the view on the host is another tab's.
        pub fn detach(&self, remote_session_id: &str, local_id: &str) -> Result<bool, String> {
            let _changing = self.view_change();
            if self.inner.unbind(remote_session_id, local_id).is_none() {
                return Ok(false);
            }
            let val = self
                .call_raw(
                    Request::Detach {
                        session: remote_session_id.to_string(),
                    },
                    b"",
                    IO_TIMEOUT,
                )
                .map_err(CallError::into_message)?;
            Ok(val.as_bool().unwrap_or(true))
        }

        /// Creates a [`RemoteTerminalHandle`] adapter for [`crate::terminal::TerminalSessions`]
        /// that acts only while `local_id` is the tab showing the session.
        pub fn handle_for(
            &self,
            remote_session_id: String,
            local_id: String,
        ) -> Arc<dyn RemoteTerminalHandle> {
            Arc::new(RemotePtydHandle {
                client: self.clone(),
                remote_session_id,
                local_id,
            })
        }
    }

    /// Distinguishes transport failures (unreachable/disconnected) from remote RPC errors.
    #[derive(Debug)]
    pub enum CallError {
        Transport(RunnerRefusal),
        Remote(String),
    }

    impl CallError {
        pub fn into_refusal(self) -> RunnerRefusal {
            match self {
                Self::Transport(r) => r,
                Self::Remote(msg) => RunnerRefusal::new(Code::RemoteFailed, msg),
            }
        }

        pub fn into_message(self) -> String {
            match self {
                Self::Transport(r) => r.message,
                Self::Remote(msg) => msg,
            }
        }
    }

    struct RemotePtydHandle {
        client: RemotePtydClient,
        remote_session_id: String,
        local_id: String,
    }

    impl RemotePtydHandle {
        /// A tab that lost the session must not type into it, resize it, or
        /// acknowledge output another tab is shown.
        fn check_bound(&self) -> Result<(), String> {
            if self
                .client
                .inner
                .is_bound(&self.remote_session_id, &self.local_id)
            {
                Ok(())
            } else {
                Err("This tab no longer shows the remote session.".into())
            }
        }
    }

    impl RemoteTerminalHandle for RemotePtydHandle {
        fn write(&self, data: &[u8]) -> Result<(), String> {
            self.check_bound()?;
            self.client.write(&self.remote_session_id, data)
        }

        fn resize(&self, rows: u16, cols: u16) -> Result<(), String> {
            self.check_bound()?;
            self.client.resize(&self.remote_session_id, rows, cols)
        }

        fn ack(&self, bytes: usize) -> Result<(), String> {
            self.check_bound()?;
            self.client.ack(&self.remote_session_id, bytes)
        }

        fn detach(&self) -> Result<bool, String> {
            self.client.detach(&self.remote_session_id, &self.local_id)
        }
    }

    fn stderr_snapshot(inner: &Inner) -> String {
        let guard = inner
            .stderr_buf
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        without_info_lines(&ssh::stderr_tail(&guard))
    }

    /// `connect` logs to the same stderr ssh reports a failure on. Its routine
    /// lines are not a reason for anything.
    fn without_info_lines(text: &str) -> String {
        let kept: Vec<&str> = text
            .lines()
            .filter(|line| !line.contains(" INFO ["))
            .collect();
        kept.join("\n")
    }

    fn dispatch_frame(inner: &Inner, frame: HostFrame, payload: Vec<u8>) {
        match frame {
            HostFrame::Reply { id, ok, error } => {
                let waiter = inner
                    .pending
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&id);
                if let Some(tx) = waiter {
                    let result = match (ok, error) {
                        (Some(val), None) => Ok(val),
                        (None, Some(err)) => Err(err),
                        (Some(val), Some(_)) => Ok(val),
                        (None, None) => Ok(serde_json::Value::Null),
                    };
                    let _ = tx.send(result);
                }
            }
            HostFrame::Output { session } => {
                let view = inner
                    .views
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(&session)
                    .cloned();
                if let Some(view) = view {
                    let _ = view.sink.bytes(&view.local_id, &payload);
                }
            }
            HostFrame::End { session } => {
                let view = inner
                    .views
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(&session)
                    .cloned();
                if let Some(view) = view {
                    let _ = view.sink.end(&view.local_id);
                }
            }
            HostFrame::Exit { ended } => {
                let view = inner
                    .views
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&ended.payload.id);
                if let Some(view) = view {
                    if let Some(events) = &view.events {
                        let mut payload = ended.payload;
                        payload.id = view.local_id.clone();
                        events.exit(SessionEnded {
                            payload,
                            ended_by_gitpulse: ended.ended_by_gitpulse,
                            program: ended.program,
                            cwd: ended.cwd,
                        });
                    }
                    if let Some(on_exit) = &view.on_exit {
                        on_exit(&view.local_id);
                    }
                }
            }
            HostFrame::Loss { .. } | HostFrame::Notice { .. } | HostFrame::ScanDrops { .. } => {}
        }
    }

    /// What happens to a runner tab when its stream, its session or its view goes
    /// away, against a scripted host.
    #[cfg(all(test, unix))]
    mod tests {
        use super::*;
        use crate::terminal::{Place, TerminalLossPayload};
        use std::os::unix::net::UnixStream;

        const RUNNER_BIN: &str = "/opt/waylode-ptyd";
        const REMOTE: &str = "wl-0123456789abcdef";

        /// One tab: how often its output ended, how often it was let go of, and every
        /// exit it was told.
        #[derive(Default)]
        struct Tab {
            output: Mutex<Vec<u8>>,
            ends: Mutex<usize>,
            released: Mutex<usize>,
            exits: Mutex<Vec<SessionEnded>>,
        }

        impl SessionEvents for Tab {
            fn loss(&self, _: TerminalLossPayload) {}
            fn notice(&self, _: crate::alerts::Notice) {}
            fn scan_drops(&self, _: u64) {}
            fn exit(&self, ended: SessionEnded) {
                // `ptyBus` rejects an exit that was not reaped and does not say why.
                assert!(ended.payload.reaped || ended.payload.error.is_some());
                assert_eq!(*self.ends.lock().unwrap(), 1, "the end marker comes first");
                self.exits.lock().unwrap().push(ended);
            }
        }

        impl Tab {
            fn bind(self: &Arc<Self>, local_id: &str) -> ViewBinding {
                let (sink, released) = (Arc::clone(self), Arc::clone(self));
                ViewBinding {
                    local_id: local_id.into(),
                    sink: OutputSink::from_fn(move |_, data| {
                        match data {
                            Some(bytes) => sink.output.lock().unwrap().extend_from_slice(bytes),
                            None => *sink.ends.lock().unwrap() += 1,
                        }
                        Ok(())
                    }),
                    events: Some(Arc::clone(self) as Arc<dyn SessionEvents>),
                    on_exit: Some(Arc::new(move |_| *released.released.lock().unwrap() += 1)),
                }
            }

            fn released(&self) -> usize {
                *self.released.lock().unwrap()
            }

            /// The one exit this tab was told, once it has been let go of.
            fn the_exit(&self) -> SessionEnded {
                assert!(
                    crate::test_support::wait_until(Duration::from_secs(10), || self.released()
                        > 0),
                    "the tab was never ended"
                );
                let exits = self.exits.lock().unwrap();
                assert_eq!(exits.len(), 1, "{exits:?}");
                assert_eq!(self.released(), 1);
                exits[0].clone()
            }

            fn untouched(&self) -> bool {
                self.exits.lock().unwrap().is_empty()
                    && self.released() == 0
                    && *self.ends.lock().unwrap() == 0
            }
        }

        type Answer = Result<serde_json::Value, String>;

        /// The host's end of a stream, answering with `script`; what it is asked goes to
        /// `asked`.
        struct FakeHost {
            client: RemotePtydClient,
            out: Arc<Mutex<UnixStream>>,
            asked: Arc<Mutex<Vec<String>>>,
        }

        impl FakeHost {
            fn start(script: impl Fn(&Request) -> Option<Answer> + Send + 'static) -> Self {
                let (near, far) = UnixStream::pair().unwrap();
                let out = Arc::new(Mutex::new(far.try_clone().unwrap()));
                let asked = Arc::new(Mutex::new(Vec::new()));
                let (reply_to, log) = (Arc::clone(&out), Arc::clone(&asked));
                std::thread::spawn(move || {
                    let mut far = far;
                    while let Ok(Some((header, _))) = proto::read_frame(&mut far) {
                        let Envelope { id, request } = proto::decode(&header).unwrap();
                        let answer = match &request {
                            Request::Hello { .. } => Some(Ok(hello())),
                            other => {
                                let name = format!("{other:?}");
                                let name = name.split([' ', '{']).next().unwrap().to_owned();
                                log.lock().unwrap().push(name);
                                script(other)
                            }
                        };
                        if let Some(answer) = answer {
                            send(&reply_to, &reply(id, answer), b"");
                        }
                    }
                });
                let client = RemotePtydClient::from_streams(
                    "fake",
                    RUNNER_BIN,
                    near.try_clone().unwrap(),
                    near,
                )
                .unwrap();
                Self { client, out, asked }
            }

            fn drop_link(&self) {
                let _ = self.out.lock().unwrap().shutdown(std::net::Shutdown::Both);
            }

            fn asked(&self) -> Vec<String> {
                self.asked.lock().unwrap().clone()
            }
        }

        fn hello() -> serde_json::Value {
            serde_json::json!({"protocol": PROTOCOL, "build": "test", "pid": 1, "sessions": 0})
        }

        fn reply(id: u64, answer: Answer) -> HostFrame {
            let (ok, error) = match answer {
                Ok(ok) => (Some(ok), None),
                Err(error) => (None, Some(error)),
            };
            HostFrame::Reply { id, ok, error }
        }

        fn send(out: &Mutex<UnixStream>, frame: &HostFrame, payload: &[u8]) {
            proto::write_frame(&mut *out.lock().unwrap(), frame, payload).unwrap();
        }

        fn exit_frame(session: &str) -> HostFrame {
            serde_json::from_value(serde_json::json!({
                "kind": "exit",
                "ended": {
                    "payload": {
                        "id": session, "exit_code": 0, "signal": "", "error": null,
                        "reaped": true, "ended_by_gitpulse": true,
                    },
                    "ended_by_gitpulse": true, "program": "/bin/sh", "cwd": "/", "run_id": null,
                },
            }))
            .unwrap()
        }

        fn spawned() -> serde_json::Value {
            serde_json::json!({"id": REMOTE, "shell": "/bin/sh", "cwd": "/", "isolation": null})
        }

        /// Yes to everything.
        fn agreeable(request: &Request) -> Option<Answer> {
            Some(Ok(match request {
                Request::Attach { .. } => spawned(),
                _ => serde_json::json!(true),
            }))
        }

        fn open(host: &FakeHost, local_id: &str) -> Arc<Tab> {
            let tab = Arc::new(Tab::default());
            host.client
                .attach(REMOTE, 24, 80, tab.bind(local_id))
                .unwrap();
            tab
        }

        #[test]
        fn a_dropped_link_ends_every_tab_once_and_says_why() {
            let host = FakeHost::start(agreeable);
            let (one, two, done) = (
                Arc::new(Tab::default()),
                Arc::new(Tab::default()),
                Arc::new(Tab::default()),
            );
            for (remote, local, tab) in
                [("a", "t-1", &one), ("b", "t-2", &two), ("c", "t-3", &done)]
            {
                host.client.attach(remote, 24, 80, tab.bind(local)).unwrap();
            }
            // The end marker precedes an exit, as the real host sends it.
            send(
                &host.out,
                &HostFrame::End {
                    session: "c".into(),
                },
                b"",
            );
            send(&host.out, &exit_frame("c"), b"");
            assert!(done.the_exit().payload.reaped);

            host.drop_link();
            for (tab, id) in [(&one, "t-1"), (&two, "t-2")] {
                let ended = tab.the_exit();
                assert_eq!(ended.payload.id, id);
                assert!(!ended.payload.reaped && !ended.ended_by_gitpulse);
                assert!(ended.payload.signal.is_empty() && ended.cwd.is_empty());
                let why = ended.payload.error.unwrap();
                assert!(why.contains("may still be running"), "{why}");
            }
            // A session that already ended is not ended again by the link.
            done.the_exit();
        }

        #[test]
        fn opening_a_shown_session_again_moves_it_and_tells_the_first_tab() {
            let host = FakeHost::start(agreeable);
            let first = open(&host, "t-1");
            let first_handle = host.client.handle_for(REMOTE.into(), "t-1".into());
            assert_eq!(first_handle.ack(1), Ok(()));

            let second = open(&host, "t-2");
            let ended = first.the_exit();
            assert!(ended.ended_by_gitpulse && ended.payload.ended_by_gitpulse);
            assert!(ended.payload.error.unwrap().contains("another tab"));
            // The host refuses a held session, so it is let go of before each attach.
            assert_eq!(
                host.asked(),
                ["Detach", "Attach", "Ack", "Detach", "Attach"]
            );

            // The first tab can no longer reach the session, and closing it does not
            // take the session from the second.
            assert!(first_handle.write(b"x").is_err());
            assert!(first_handle.ack(1).is_err());
            assert_eq!(first_handle.detach(), Ok(false));
            assert_eq!(host.asked().len(), 5, "{:?}", host.asked());
            send(
                &host.out,
                &HostFrame::Output {
                    session: REMOTE.into(),
                },
                b"live",
            );
            assert!(crate::test_support::wait_until(
                Duration::from_secs(10),
                || second.output.lock().unwrap().as_slice() == b"live"
            ));
            assert!(second.untouched());
        }

        #[test]
        fn a_tab_keeps_its_session_when_the_host_will_not_let_go_of_it() {
            let opened = AtomicBool::new(false);
            let host = FakeHost::start(move |request| match request {
                Request::Detach { .. } if opened.swap(true, Ordering::SeqCst) => {
                    Some(Err("busy".to_string()))
                }
                other => agreeable(other),
            });
            let first = open(&host, "t-1");
            let second = Arc::new(Tab::default());
            host.client
                .attach(REMOTE, 24, 80, second.bind("t-2"))
                .unwrap_err();
            send(
                &host.out,
                &HostFrame::Output {
                    session: REMOTE.into(),
                },
                b"still here",
            );
            assert!(crate::test_support::wait_until(
                Duration::from_secs(10),
                || first.output.lock().unwrap().as_slice() == b"still here"
            ));
            assert!(first.untouched() && second.untouched());
        }

        #[test]
        fn a_failed_move_ends_the_first_tab_and_binds_nothing() {
            let opened = AtomicBool::new(false);
            let host = FakeHost::start(move |request| match request {
                Request::Attach { .. } if opened.swap(true, Ordering::SeqCst) => {
                    Some(Err("no".to_string()))
                }
                other => agreeable(other),
            });
            let first = open(&host, "t-1");
            let second = Arc::new(Tab::default());
            host.client
                .attach(REMOTE, 24, 80, second.bind("t-2"))
                .unwrap_err();
            assert!(first
                .the_exit()
                .payload
                .error
                .unwrap()
                .contains("may still be running"));
            assert!(host.client.inner.views().is_empty());
        }

        #[test]
        fn a_refused_start_leaves_the_tab_that_shows_the_session_alone() {
            let host = FakeHost::start(agreeable);
            let first = open(&host, "t-1");
            let second = Arc::new(Tab::default());
            let request = SpawnRequest {
                session_id: REMOTE.into(),
                place: Place::Task { cwd: "/".into() },
                rows: 24,
                cols: 80,
                program: None,
                args: None,
                env: None,
                run_id: None,
                parent_session_id: None,
                child_launcher: None,
                child_title: None,
                token_hash_hex: None,
                isolation: None,
            };
            host.client.spawn(request, second.bind("t-2")).unwrap_err();
            assert!(first.untouched());
            assert!(host.client.inner.is_bound(REMOTE, "t-1"));
        }

        #[test]
        fn a_stopped_session_ends_its_tab_with_the_exit_the_host_sent() {
            let out: Arc<Mutex<Option<Arc<Mutex<UnixStream>>>>> = Arc::default();
            let script_out = Arc::clone(&out);
            let host = FakeHost::start(move |request| {
                if matches!(request, Request::Kill { .. }) {
                    let out = script_out.lock().unwrap().clone().unwrap();
                    send(
                        &out,
                        &HostFrame::End {
                            session: REMOTE.into(),
                        },
                        b"",
                    );
                    send(&out, &exit_frame(REMOTE), b"");
                }
                agreeable(request)
            });
            *out.lock().unwrap() = Some(Arc::clone(&host.out));
            let tab = open(&host, "t-1");
            host.client.kill(REMOTE).unwrap();
            let ended = tab.the_exit();
            assert_eq!(ended.payload.exit_code, Some(0));
            assert_eq!(ended.payload.id, "t-1");
        }

        /// The host sends no exit for a session it does not have.
        #[test]
        fn stopping_a_session_the_host_lost_still_ends_its_tab() {
            for answer in [
                Ok(serde_json::Value::Null),
                Err("Terminal session 'wl' not found".to_string()),
            ] {
                let host = FakeHost::start(move |request| match request {
                    Request::Kill { .. } => Some(answer.clone()),
                    other => agreeable(other),
                });
                let tab = open(&host, "t-1");
                let _ = host.client.kill(REMOTE);
                assert!(!tab.the_exit().payload.reaped);
            }
        }

        #[test]
        fn a_stop_that_fails_leaves_the_tab_showing_the_session() {
            let host = FakeHost::start(|request| match request {
                Request::Kill { .. } => Some(Err("retry Close".to_string())),
                other => agreeable(other),
            });
            let tab = open(&host, "t-1");
            assert!(host.client.kill(REMOTE).is_err());
            assert!(tab.untouched());
            assert!(host.client.inner.is_bound(REMOTE, "t-1"));
        }

        /// A stream whose "ssh" is `script`, run by `/bin/sh`.
        fn stream(script: &str) -> (ssh::StreamChild, i32) {
            let child = ssh::spawn_transport_stream(&transport::via::TransportCommandSpec {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
                stdio_clean: true,
                scrubbed_env: Vec::new(),
                windows_no_window: false,
            })
            .unwrap();
            let pid = i32::try_from(child.0.id()).unwrap();
            (child, pid)
        }

        fn is_reaped(pid: i32) -> bool {
            // SAFETY: signal 0 delivers nothing.
            unsafe { libc::kill(pid, 0) != 0 }
        }

        /// A file holding the host's answer to the hello.
        fn hello_file(dir: &std::path::Path) -> String {
            let path = dir.join("hello");
            let mut bytes = Vec::new();
            proto::write_frame(&mut bytes, &reply(1, Ok(hello())), b"").unwrap();
            std::fs::write(&path, bytes).unwrap();
            path.to_str().unwrap().to_owned()
        }

        /// Left running, it could still be accepted later as the host's one client.
        #[test]
        fn a_stream_that_never_answers_the_hello_is_stopped() {
            let (child, pid) = stream("exec cat >/dev/null");
            let error = RemotePtydClient::from_child(
                child,
                "silent-hello",
                RUNNER_BIN,
                Duration::from_millis(300),
            )
            .unwrap_err();
            assert_eq!(error.code, Code::RunnerUnreachable);
            assert!(is_reaped(pid), "the stream's process was left running");
        }

        /// A call blocked on a full pipe holds the writer, which `close` also needs.
        #[test]
        fn closing_releases_a_call_blocked_on_a_full_pipe() {
            let dir = tempfile::tempdir().unwrap();
            let (child, pid) = stream(&format!(
                "cat '{}'; exec sleep 1000",
                hello_file(dir.path())
            ));
            let client =
                RemotePtydClient::from_child(child, "full-pipe", RUNNER_BIN, HELLO_TIMEOUT)
                    .unwrap();
            let writers: Vec<_> = (0..4)
                .map(|_| {
                    let client = client.clone();
                    std::thread::spawn(move || client.write(REMOTE, &[0; 60 * 1024]))
                })
                .collect();
            assert!(
                crate::test_support::wait_until(Duration::from_secs(10), || {
                    client.inner.pending.lock().unwrap().len() == 4
                        && client.inner.writer.try_lock().is_err()
                }),
                "no call is blocked"
            );
            let closing = client.clone();
            let (tell, closed) = mpsc::channel();
            std::thread::spawn(move || {
                closing.close();
                let _ = tell.send(());
            });
            closed
                .recv_timeout(Duration::from_secs(8))
                .expect("close waited for the blocked call");
            assert!(is_reaped(pid));
            for writer in writers {
                assert!(writer.join().unwrap().is_err());
            }
        }

        #[test]
        fn a_runner_another_waylode_took_over_is_not_taken_back_at_once() {
            let dir = tempfile::tempdir().unwrap();
            let go = dir.path().join("go");
            let (child, _) = stream(&format!(
                "cat '{}'; while [ ! -e '{}' ]; do sleep 0.05; done; \
                 echo 'waylode-ptyd connect: {TAKEN_OVER}' >&2",
                hello_file(dir.path()),
                go.display()
            ));
            let client =
                RemotePtydClient::from_child(child, "taken-over", RUNNER_BIN, HELLO_TIMEOUT)
                    .unwrap();
            let tab = Arc::new(Tab::default());
            client.inner.views().insert(REMOTE.into(), tab.bind("t-1"));
            std::fs::write(&go, "").unwrap();
            let why = tab.the_exit().payload.error.unwrap();
            assert!(why.contains("Another Waylode took over"), "{why}");

            let spec = transport::via::TransportCommandSpec {
                program: "/bin/false".into(),
                args: Vec::new(),
                stdio_clean: true,
                scrubbed_env: Vec::new(),
                windows_no_window: false,
            };
            let refused =
                RemotePtydClient::connect_transport(&spec, "taken-over", RUNNER_BIN).unwrap_err();
            assert!(
                refused.message.contains("Another Waylode took over"),
                "{}",
                refused.message
            );
            // Only that runner is left alone.
            let other =
                RemotePtydClient::connect_transport(&spec, "other", RUNNER_BIN).unwrap_err();
            assert!(!other.message.contains("took over"), "{}", other.message);

            // A tick leaves it alone at first; the person's own request does not.
            forget_old_take_over("taken-over", RUNNER_BIN);
            assert!(check_not_taken_over("taken-over", RUNNER_BIN).is_err());
            forget_taken_over("taken-over", RUNNER_BIN);
            assert!(check_not_taken_over("taken-over", RUNNER_BIN).is_ok());
        }

        /// A link that died in a sleep: the stream is open and says nothing.
        #[test]
        fn an_open_stream_that_says_nothing_does_not_answer() {
            let dir = tempfile::tempdir().unwrap();
            let (child, _) = stream(&format!(
                "cat '{}'; exec sleep 1000",
                hello_file(dir.path())
            ));
            let client =
                RemotePtydClient::from_child(child, "silent", RUNNER_BIN, HELLO_TIMEOUT).unwrap();
            assert!(!client.answers_within(Duration::from_millis(200)));
            assert!(client.is_alive(), "the caller decides what to do with it");
        }

        /// A refresh refused because another computer has the runner says so.
        #[test]
        fn a_runner_in_use_elsewhere_is_said_in_words() {
            let refusal = refusal_of(&format!("waylode-ptyd connect: {IN_USE}"));
            assert_eq!(refusal.code, Code::RunnerUnreachable);
            assert!(refusal.message.contains("Another connection is using"));
        }

        #[test]
        fn the_bridges_routine_log_lines_are_not_a_reason() {
            let logged = "2026-12-25T01:05:08Z INFO [setup] open file limit already 20000";
            assert_eq!(without_info_lines(logged), "");
            assert_eq!(
                without_info_lines(&format!("{logged}\nTimeout, server mini not responding.")),
                "Timeout, server mini not responding."
            );
        }

        /// Closing the stream here is not a take-over, whatever ssh said before.
        #[test]
        fn a_stream_closed_here_can_be_opened_again() {
            let dir = tempfile::tempdir().unwrap();
            // Descriptor 3 keeps the stream open: without it the last `cat` ends
            // it from the far side, before the close below.
            let (child, _) = stream(&format!(
                "exec 3>&1; echo '{TAKEN_OVER}' >&2; cat '{}'; exec cat >/dev/null",
                hello_file(dir.path())
            ));
            let client =
                RemotePtydClient::from_child(child, "closed-here", RUNNER_BIN, HELLO_TIMEOUT)
                    .unwrap();
            let tab = Arc::new(Tab::default());
            client.inner.views().insert(REMOTE.into(), tab.bind("t-1"));
            client.close();
            tab.the_exit();
            assert!(check_not_taken_over("closed-here", RUNNER_BIN).is_ok());
        }
    }
}

pub use client::{
    forget_old_take_over, forget_taken_over, CallError, RemotePtydClient, ViewBinding,
};

#[cfg(test)]
mod cross_platform_tests {
    use super::*;
    use crate::terminal::host::proto::{
        self, Envelope, Hello, HostFrame, Request, SpawnReply, MAX_HEADER_BYTES, MAX_PAYLOAD_BYTES,
        PROTOCOL,
    };
    use crate::terminal::{
        OutputSink, Place, SessionEnded, SessionEvents, SpawnRequest, TerminalExitPayload,
        TerminalListing, TerminalLossPayload, TerminalSpawned,
    };
    use std::io::{Cursor, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    #[derive(Default)]
    struct CaptureTab {
        output: Mutex<Vec<u8>>,
        ended: (Mutex<bool>, Condvar),
        exits: Mutex<Vec<SessionEnded>>,
    }

    impl SessionEvents for CaptureTab {
        fn loss(&self, _: TerminalLossPayload) {}
        fn notice(&self, _: crate::alerts::Notice) {}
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
            let sink = OutputSink::from_fn(move |_, bytes| {
                if let Some(bytes) = bytes {
                    out.output.lock().unwrap().extend_from_slice(bytes);
                }
                Ok(())
            });
            ViewBinding {
                local_id: local_id.to_string(),
                sink,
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
                                serde_json::to_value(test_hello("test-ptyd", active.len()))
                                    .unwrap(),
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
                        // Emit raw binary output including CRLF and NUL bytes.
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
                        // Echo written binary bytes back as Output.
                        let _ = proto::write_frame(
                            &mut stream,
                            &HostFrame::Output { session },
                            &payload,
                        );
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
                                ended: proto::WireEnded {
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
    fn protocol_6_binary_frames_preserve_crlf_and_nul_bytes_without_translation() {
        let mut wire = Vec::new();
        let payload: Vec<u8> = (0u8..=255u8)
            .chain(b"\r\n\n\r\0\x1b[31mhi\x1b[0m\r\n".iter().copied())
            .collect();
        let env = Envelope {
            id: 42,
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

    /// The writer half of a socket, which ends the stream when it is dropped as
    /// a closed pipe to `ssh` does. Dropping a plain `TcpStream` does not: the
    /// reader's clone keeps the socket open, and the server waits for good.
    struct EndsStreamOnDrop(TcpStream);

    impl Write for EndsStreamOnDrop {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.write(buf)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.0.flush()
        }
    }

    impl Drop for EndsStreamOnDrop {
        fn drop(&mut self) {
            let _ = self.0.shutdown(std::net::Shutdown::Write);
        }
    }

    #[test]
    fn remote_ptyd_client_round_trip_lifecycle_over_loopback_tcp_and_from_streams() {
        let remote_sid = "wl-0123456789abcdef";

        // 1. Test `connect_loopback_tcp` (Windows loopback TCP bridge fallback).
        let (addr, server) = spawn_mock_ptyd_tcp_server();
        let t0 = Instant::now();
        let client = RemotePtydClient::connect_loopback_tcp(addr, "win-tcp", "/opt/waylode-ptyd")
            .expect("loopback TCP handshake succeeds");
        assert!(t0.elapsed() < Duration::from_secs(5));
        assert!(client.is_alive());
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

        // Re-attach to a second view (detaches tab-1 cleanly).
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

        // 2. Test `from_streams` over raw TcpStream reader/writer pair.
        let (addr2, server2) = spawn_mock_ptyd_tcp_server();
        let stream = TcpStream::connect(addr2).unwrap();
        let reader = stream.try_clone().unwrap();
        let client2 = RemotePtydClient::from_streams(
            "win-streams",
            "/opt/waylode-ptyd",
            reader,
            EndsStreamOnDrop(stream),
        )
        .unwrap();
        assert!(client2.list().unwrap().is_empty());
        client2.close();
        server2.join().unwrap();
    }

    #[test]
    fn loopback_tcp_bridge_rejects_non_loopback_addresses() {
        let non_loopback: SocketAddr = "192.0.2.1:2222".parse().unwrap();
        let err =
            RemotePtydClient::connect_loopback_tcp(non_loopback, "remote-tcp", "/opt/waylode-ptyd")
                .unwrap_err();
        assert_eq!(err.code, Code::InvalidConfig);
    }

    #[test]
    fn closing_loopback_tcp_bridge_unblocks_silent_reader_immediately() {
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
            // Answer Detach + Attach so the client binds a live view, then go silent.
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
            // Keep the server socket open until the test confirms client.close()
            // unblocked the reader thread on its own.
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
        });

        let client =
            RemotePtydClient::connect_loopback_tcp(addr, "silent-tcp", "/opt/waylode-ptyd")
                .unwrap();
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
    fn select_transport_prefers_waylode_ptyd_and_falls_back_to_tmux() {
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
}
