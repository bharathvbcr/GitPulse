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

#[cfg(unix)]
mod unix_client {
    use super::super::ssh;
    use super::*;
    use crate::terminal::host::proto::{
        self, Envelope, Hello, HostFrame, Request, SpawnReply, PROTOCOL,
    };
    use crate::terminal::{
        OutputSink, RemoteTerminalHandle, SessionEnded, SessionEvents, SpawnRequest,
        TerminalListing, TerminalSpawned,
    };
    use serde::de::DeserializeOwned;
    use std::collections::HashMap;
    use std::io::{BufReader, Read, Write};
    use std::process::{Child, ChildStdin};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{mpsc, Arc, Mutex, PoisonError};
    use std::time::Duration;

    const HELLO_TIMEOUT: Duration = Duration::from_secs(15);
    const CALL_TIMEOUT: Duration = Duration::from_secs(20);
    const SPAWN_TIMEOUT: Duration = Duration::from_secs(30);
    const IO_TIMEOUT: Duration = Duration::from_secs(10);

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

    struct Inner {
        alias: String,
        waylode_ptyd: String,
        writer: Mutex<Option<Box<dyn Write + Send>>>,
        next_id: AtomicU64,
        pending: Mutex<HashMap<u64, Waiter>>,
        views: Mutex<HashMap<String, ViewBinding>>,
        stderr_buf: Mutex<Vec<u8>>,
        alive: AtomicBool,
        child: Mutex<Option<Child>>,
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            self.alive.store(false, Ordering::SeqCst);
            if let Ok(mut w) = self.writer.lock() {
                let _ = w.take();
            }
            if let Ok(mut guard) = self.child.lock() {
                if let Some(mut child) = guard.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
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
        /// completes the `PROTOCOL = 6` `Request::Hello` handshake.
        pub fn connect(
            env: &SshEnv,
            alias: &str,
            waylode_ptyd: &str,
        ) -> Result<Self, RunnerRefusal> {
            let remote = ssh::ptyd_connect_command(waylode_ptyd)?;
            let argv = ssh::batch_argv(env, alias, &remote)?;
            let child = ssh::spawn_stream(env, &argv)?;
            Self::from_child(child, alias, waylode_ptyd)
        }

        /// Spawns a single clean non-TTY transport process (such as
        /// `podman exec -i` / `docker exec -i`) running `waylode-ptyd connect`
        /// and completes the `PROTOCOL = 6` `Request::Hello` handshake.
        pub fn connect_transport(
            spec: &transport::via::TransportCommandSpec,
            alias: &str,
            waylode_ptyd: &str,
        ) -> Result<Self, RunnerRefusal> {
            let child = ssh::spawn_transport_stream(spec)?;
            Self::from_child(child, alias, waylode_ptyd)
        }

        fn from_child(
            mut child: Child,
            alias: &str,
            waylode_ptyd: &str,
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
                stderr_buf: Mutex::new(Vec::new()),
                alive: AtomicBool::new(true),
                child: Mutex::new(Some(child)),
            });

            if let Some(mut stderr_pipe) = stderr {
                let inner_err = Arc::clone(&inner);
                let _ = crate::supervisor::spawn_one_of_many(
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
                    },
                );
            }

            Self::start_reader(Arc::clone(&inner), stdout);
            let client = Self { inner };
            client.handshake()?;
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
                stderr_buf: Mutex::new(Vec::new()),
                alive: AtomicBool::new(true),
                child: Mutex::new(None),
            });
            Self::start_reader(Arc::clone(&inner), reader);
            let client = Self { inner };
            client.handshake()?;
            Ok(client)
        }

        fn start_reader<R: Read + Send + 'static>(inner: Arc<Inner>, reader: R) {
            let name = format!("ptyd-reader-{}", inner.alias);
            let _ = crate::supervisor::spawn_one_of_many(name, "remote terminal host", move || {
                let mut reader = BufReader::new(reader);
                loop {
                    match proto::read_frame(&mut reader) {
                        Ok(Some((header, payload))) => {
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
                let tail = stderr_snapshot(&inner);
                let disconnect_msg = if tail.is_empty() {
                    "The connection to remote waylode-ptyd was closed.".to_string()
                } else {
                    tail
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
                let views: Vec<ViewBinding> = inner
                    .views
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .drain()
                    .map(|(_, v)| v)
                    .collect();
                for view in views {
                    let _ = view.sink.end(&view.local_id);
                    if let Some(on_exit) = &view.on_exit {
                        on_exit(&view.local_id);
                    }
                }
            });
        }

        fn handshake(&self) -> Result<(), RunnerRefusal> {
            let hello: Hello = self.call_rpc(
                Request::Hello {
                    protocol: PROTOCOL,
                    build: env!("CARGO_PKG_VERSION").to_string(),
                },
                b"",
                HELLO_TIMEOUT,
            )?;
            if hello.protocol != PROTOCOL {
                self.close();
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

        /// Whether this client was opened for the same host alias and binary path.
        pub fn matches(&self, alias: &str, waylode_ptyd: &str) -> bool {
            self.inner.alias == alias && self.inner.waylode_ptyd == waylode_ptyd
        }

        /// Explicitly closes the stream and stops the SSH bridge process.
        pub fn close(&self) {
            self.inner.alive.store(false, Ordering::SeqCst);
            if let Ok(mut w) = self.inner.writer.lock() {
                let _ = w.take();
            }
            if let Ok(mut guard) = self.inner.child.lock() {
                if let Some(mut child) = guard.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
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
                if let Some(child) = guard.as_mut() {
                    let _ = child.try_wait();
                }
            }
            let tail = stderr_snapshot(&self.inner);
            if !tail.is_empty() {
                return ssh::classify_failure(&tail);
            }
            RunnerRefusal::new(
                Code::RunnerUnreachable,
                "The remote waylode-ptyd connection closed unexpectedly.",
            )
        }

        fn classify_io_error(&self, err: &std::io::Error) -> RunnerRefusal {
            let tail = stderr_snapshot(&self.inner);
            if !tail.is_empty() {
                return ssh::classify_failure(&tail);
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
        /// its live output/exit stream to `binding`.
        pub fn spawn(
            &self,
            request: SpawnRequest,
            binding: ViewBinding,
        ) -> Result<TerminalSpawned, RunnerRefusal> {
            let remote_id = request.session_id.clone();
            let local_id = binding.local_id.clone();
            self.inner
                .views
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(remote_id.clone(), binding);
            let res: Result<SpawnReply, RunnerRefusal> =
                self.call_rpc(Request::Spawn { request }, b"", SPAWN_TIMEOUT);
            match res {
                Ok(mut reply) => {
                    reply.spawned.id = local_id;
                    Ok(reply.spawned)
                }
                Err(err) => {
                    self.inner
                        .views
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&remote_id);
                    Err(err)
                }
            }
        }

        /// Attaches a new view to an already-running remote `waylode-ptyd` session
        /// without spawning a new process.
        pub fn attach(
            &self,
            remote_session_id: &str,
            rows: u16,
            cols: u16,
            binding: ViewBinding,
        ) -> Result<TerminalSpawned, RunnerRefusal> {
            let local_id = binding.local_id.clone();
            self.inner
                .views
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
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
            match res {
                Ok(mut spawned) => {
                    spawned.id = local_id;
                    Ok(spawned)
                }
                Err(err) => {
                    self.inner
                        .views
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(remote_session_id);
                    Err(err)
                }
            }
        }

        /// Kills a session on the remote `waylode-ptyd` daemon.
        pub fn kill(&self, remote_session_id: &str) -> Result<(), CallError> {
            self.inner
                .views
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(remote_session_id);
            let _ = self.call_raw(
                Request::Kill {
                    session: remote_session_id.to_string(),
                },
                b"",
                CALL_TIMEOUT,
            )?;
            Ok(())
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

        /// Detaches the local view from a remote `waylode-ptyd` session without
        /// killing the remote agent process.
        pub fn detach(&self, remote_session_id: &str) -> Result<bool, String> {
            self.inner
                .views
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(remote_session_id);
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

        /// Creates a [`RemoteTerminalHandle`] adapter for [`crate::terminal::TerminalSessions`].
        pub fn handle_for(&self, remote_session_id: String) -> Arc<dyn RemoteTerminalHandle> {
            Arc::new(RemotePtydHandle {
                client: self.clone(),
                remote_session_id,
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
    }

    impl RemoteTerminalHandle for RemotePtydHandle {
        fn write(&self, data: &[u8]) -> Result<(), String> {
            self.client.write(&self.remote_session_id, data)
        }

        fn resize(&self, rows: u16, cols: u16) -> Result<(), String> {
            self.client.resize(&self.remote_session_id, rows, cols)
        }

        fn ack(&self, bytes: usize) -> Result<(), String> {
            self.client.ack(&self.remote_session_id, bytes)
        }

        fn detach(&self) -> Result<bool, String> {
            self.client.detach(&self.remote_session_id)
        }
    }

    fn stderr_snapshot(inner: &Inner) -> String {
        let guard = inner
            .stderr_buf
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        ssh::stderr_tail(&guard)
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
}

#[cfg(unix)]
pub use unix_client::{CallError, RemotePtydClient, ViewBinding};

#[cfg(not(unix))]
mod non_unix_client {
    use super::*;

    #[derive(Debug, Clone)]
    pub struct RemotePtydClient;

    impl RemotePtydClient {
        pub fn connect(
            _env: &SshEnv,
            _alias: &str,
            _waylode_ptyd: &str,
        ) -> Result<Self, RunnerRefusal> {
            Err(RunnerRefusal::new(
                Code::PlatformUnsupported,
                "waylode-ptyd remote transport is only supported on Unix.",
            ))
        }

        pub fn connect_transport(
            _spec: &transport::via::TransportCommandSpec,
            _alias: &str,
            _waylode_ptyd: &str,
        ) -> Result<Self, RunnerRefusal> {
            Err(RunnerRefusal::new(
                Code::PlatformUnsupported,
                "waylode-ptyd remote transport is only supported on Unix.",
            ))
        }

        pub fn is_alive(&self) -> bool {
            false
        }

        pub fn matches(&self, _alias: &str, _waylode_ptyd: &str) -> bool {
            false
        }

        pub fn close(&self) {}

        pub fn ptr_eq(&self, _other: &Self) -> bool {
            true
        }
    }
}

#[cfg(not(unix))]
pub use non_unix_client::RemotePtydClient;
