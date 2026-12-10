//! The app's client facade for `waylode-mavid`.
//!
//! Lazily connects to (or spawns with `setsid` outside `procguard::spawn`
//! `Ownership::Owned`) the dedicated `waylode-mavid` daemon over its private
//! Unix socket, forwards all Mavi RPC calls, relays live `mavi-event` and
//! `mavi-status` frames to the app's emitter, and detaches cleanly on app quit
//! without stopping live Mavi agents.

use super::proto::{self, Envelope, Hello, HostFrame, Request, Retired, PROTOCOL};
use crate::mavi::session::{Emit, MaviSummary};
use crate::mavi::{MaviAttachmentInput, MaviFileDiff, MaviReplay, StartRequest};
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const LOST: &str =
    "The connection to the Mavi host was lost; your Mavi threads kept running there.";
const QUIT: &str = "Waylode is quitting and has detached from the Mavi host.";
const CALL_DEADLINE: Duration = Duration::from_secs(15);
const START_DEADLINE: Duration = Duration::from_secs(5);
const START_SESSION_DEADLINE: Duration = Duration::from_secs(30);
const SEND_DEADLINE: Duration = Duration::from_secs(35);
const SET_MODE_DEADLINE: Duration = Duration::from_secs(35);
const FILE_DIFF_DEADLINE: Duration = Duration::from_secs(35);
const STOP_ALL_DEADLINE: Duration = Duration::from_secs(30);
const PROBE_DEADLINE: Duration = Duration::from_secs(2);
const SWEEP_EVERY: Duration = Duration::from_millis(250);
const LONGEST_CALL: Duration = CALL_DEADLINE;

const RECONNECT_DELAYS: [Duration; 5] = [
    Duration::ZERO,
    Duration::from_millis(250),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// Where `waylode-mavid` lives and how to start it.
#[derive(Debug, Clone)]
pub struct HostConfig {
    pub dir: PathBuf,
    pub binary: Option<PathBuf>,
    pub idle_exit: Option<Duration>,
    pub log_dir: Option<PathBuf>,
}

impl HostConfig {
    /// Default host directory under Waylode's config directory (`mavi-host`).
    pub fn for_app() -> Result<Self, String> {
        Ok(Self {
            dir: super::default_dir().ok_or("Application config directory unavailable")?,
            binary: None,
            idle_exit: None,
            log_dir: None,
        })
    }
}

type Waiter = Box<dyn FnOnce(Result<serde_json::Value, String>) + Send>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Connection {
    writer: Mutex<UnixStream>,
    control: UnixStream,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, (Instant, Waiter)>>,
    closed: AtomicBool,
    sweep_wake: Condvar,
    sweep_at_ms: AtomicU64,
    epoch: Instant,
}

impl Connection {
    fn over(stream: &UnixStream) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            writer: Mutex::new(stream.try_clone().map_err(|e| e.to_string())?),
            control: stream.try_clone().map_err(|e| e.to_string())?,
            next_id: AtomicU64::new(1),
            pending: Mutex::default(),
            closed: AtomicBool::new(false),
            sweep_wake: Condvar::new(),
            sweep_at_ms: AtomicU64::new(0),
            epoch: Instant::now(),
        }))
    }

    fn ms_after_epoch(&self, at: Instant) -> u64 {
        u64::try_from(at.saturating_duration_since(self.epoch).as_millis()).unwrap_or(u64::MAX)
    }

    fn send(&self, request: Request, waiter: Option<(Duration, Waiter)>) -> Result<(), String> {
        if self.closed.load(Ordering::Acquire) {
            return Err(LOST.into());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if let Some((within, waiter)) = waiter {
            let due = Instant::now() + within;
            lock(&self.pending).insert(id, (due, waiter));
            if self.ms_after_epoch(due) < self.sweep_at_ms.load(Ordering::Acquire) {
                self.sweep_wake.notify_one();
            }
        }
        let mut writer = lock(&self.writer);
        if let Err(error) = proto::write_frame(&mut *writer, &Envelope { id, request }, &[]) {
            drop(writer);
            lock(&self.pending).remove(&id);
            self.close();
            return Err(format!("{LOST} ({error})"));
        }
        Ok(())
    }

    fn call(&self, request: Request, within: Duration) -> Result<serde_json::Value, String> {
        let (answer, answered) = mpsc::sync_channel(1);
        self.send(
            request,
            Some((
                within,
                Box::new(move |result| {
                    let _ = answer.send(result);
                }),
            )),
        )?;
        answered
            .recv_timeout(within + SWEEP_EVERY * 4)
            .unwrap_or_else(|_| Err(LOST.into()))
    }

    fn resolve(&self, id: u64, result: Result<serde_json::Value, String>) {
        if let Some((_, waiter)) = lock(&self.pending).remove(&id) {
            waiter(result);
        }
    }

    fn sweep_until_closed(&self) {
        let mut pending = lock(&self.pending);
        loop {
            if self.closed.load(Ordering::Acquire) {
                return;
            }
            let now = Instant::now();
            let expired: Vec<Waiter> = {
                let ids: Vec<u64> = pending
                    .iter()
                    .filter(|(_, (deadline, _))| *deadline <= now)
                    .map(|(id, _)| *id)
                    .collect();
                ids.into_iter()
                    .filter_map(|id| pending.remove(&id).map(|(_, waiter)| waiter))
                    .collect()
            };
            if !expired.is_empty() {
                drop(pending);
                for waiter in expired {
                    waiter(Err("The Mavi host did not answer in time.".into()));
                }
                pending = lock(&self.pending);
                continue;
            }
            let wake_at = pending
                .values()
                .map(|(deadline, _)| *deadline)
                .min()
                .unwrap_or(now + LONGEST_CALL);
            self.sweep_at_ms
                .store(self.ms_after_epoch(wake_at), Ordering::Release);
            pending = self
                .sweep_wake
                .wait_timeout(pending, wake_at.saturating_duration_since(now))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = self.control.shutdown(std::net::Shutdown::Both);
        let pending: Vec<Waiter> = lock(&self.pending).drain().map(|(_, (_, w))| w).collect();
        self.sweep_wake.notify_all();
        for waiter in pending {
            waiter(Err(LOST.into()));
        }
    }
}

struct Inner {
    config: Option<HostConfig>,
    unavailable_reason: Option<String>,
    conn: Mutex<Option<Arc<Connection>>>,
    connect_lock: Mutex<()>,
    emit: Mutex<Option<Emit>>,
    leaving: AtomicBool,
}

/// Thin Unix-socket client facade for `waylode-mavid`.
#[derive(Clone)]
pub struct HostClient {
    inner: Arc<Inner>,
}

impl HostClient {
    /// Creates a client for `config` that delivers live events to `emit`.
    pub fn new(config: HostConfig, emit: Option<Emit>) -> Self {
        Self {
            inner: Arc::new(Inner {
                config: Some(config),
                unavailable_reason: None,
                conn: Mutex::new(None),
                connect_lock: Mutex::new(()),
                emit: Mutex::new(emit),
                leaving: AtomicBool::new(false),
            }),
        }
    }

    /// Fail-closed client used when the application config directory is unavailable.
    pub fn unavailable(reason: String) -> Self {
        Self {
            inner: Arc::new(Inner {
                config: None,
                unavailable_reason: Some(reason),
                conn: Mutex::new(None),
                connect_lock: Mutex::new(()),
                emit: Mutex::new(None),
                leaving: AtomicBool::new(false),
            }),
        }
    }

    /// Installs or replaces the emitter that receives `mavi-event` / `mavi-status`.
    pub fn set_emit(&self, emit: Emit) {
        *lock(&self.inner.emit) = Some(emit);
    }

    /// Detaches from `waylode-mavid` on app quit without stopping any Mavi sessions.
    pub fn detach(&self) {
        self.inner.leaving.store(true, Ordering::Release);
        if let Some(conn) = lock(&self.inner.conn).take() {
            conn.close();
        }
    }

    /// Ensures a live connection to `waylode-mavid`, spawning it if needed.
    pub fn connect(&self) -> Result<(), String> {
        let _ = self.inner.ensure_connected()?;
        Ok(())
    }

    pub fn start(&self, request: StartRequest) -> Result<MaviSummary, String> {
        self.call_typed(Request::Start { request }, START_SESSION_DEADLINE)
    }

    pub fn send_with_attachments(
        &self,
        id: String,
        text: String,
        attachments: Vec<MaviAttachmentInput>,
    ) -> Result<u64, String> {
        self.call_typed(
            Request::Send {
                id,
                text,
                attachments,
            },
            SEND_DEADLINE,
        )
    }

    pub fn answer(
        &self,
        id: String,
        request_id: String,
        decision: String,
        message: Option<String>,
    ) -> Result<(), String> {
        self.call_typed(
            Request::Answer {
                id,
                request_id,
                decision,
                message,
            },
            CALL_DEADLINE,
        )
    }

    pub fn interrupt(&self, id: String) -> Result<(), String> {
        self.call_typed(Request::Interrupt { id }, CALL_DEADLINE)
    }

    pub fn set_mode(
        &self,
        id: String,
        mode: String,
        acknowledged: bool,
    ) -> Result<MaviSummary, String> {
        self.call_typed(
            Request::SetMode {
                id,
                mode,
                acknowledged,
            },
            SET_MODE_DEADLINE,
        )
    }

    pub fn stop(&self, id: String) -> Result<(), String> {
        self.call_typed(Request::Stop { id }, CALL_DEADLINE)
    }

    pub fn stop_all(&self) -> Result<(), String> {
        self.call_typed(Request::StopAll, STOP_ALL_DEADLINE)
    }

    pub fn list(&self) -> Result<Vec<MaviSummary>, String> {
        self.call_typed(Request::List, CALL_DEADLINE)
    }

    pub fn events(&self, id: String, after: u64) -> Result<MaviReplay, String> {
        self.call_typed(Request::Events { id, after }, CALL_DEADLINE)
    }

    pub fn file_diff(&self, id: String, path: String) -> Result<MaviFileDiff, String> {
        self.call_typed(Request::FileDiff { id, path }, FILE_DIFF_DEADLINE)
    }

    fn call_typed<T: DeserializeOwned>(
        &self,
        request: Request,
        within: Duration,
    ) -> Result<T, String> {
        let conn = self.inner.ensure_connected()?;
        let value = conn.call(request, within)?;
        serde_json::from_value(value)
            .map_err(|error| format!("Unexpected reply from the Mavi host: {error}"))
    }
}

impl Inner {
    fn ensure_connected(self: &Arc<Self>) -> Result<Arc<Connection>, String> {
        if self.leaving.load(Ordering::Acquire) {
            return Err(QUIT.into());
        }
        if let Some(conn) = lock(&self.conn).clone() {
            if !conn.closed.load(Ordering::Acquire) {
                return Ok(conn);
            }
        }
        let _guard = lock(&self.connect_lock);
        if self.leaving.load(Ordering::Acquire) {
            return Err(QUIT.into());
        }
        if let Some(conn) = lock(&self.conn).clone() {
            if !conn.closed.load(Ordering::Acquire) {
                return Ok(conn);
            }
        }
        let Some(config) = self.config.as_ref() else {
            return Err(self
                .unavailable_reason
                .clone()
                .unwrap_or_else(|| "The Mavi host is unavailable.".into()));
        };
        crate::local_socket::private_dir(&config.dir)?;
        let socket = config.dir.join(super::socket_name(PROTOCOL));
        let stream = match UnixStream::connect(&socket) {
            Ok(stream) => stream,
            Err(_) => {
                self.start_host(config)?;
                self.wait_for_socket(config, &socket)?
            }
        };
        let conn = self.handshake(stream)?;
        *lock(&self.conn) = Some(Arc::clone(&conn));
        // Best-effort retirement of idle hosts from older protocol versions.
        let dir = config.dir.clone();
        let _ = crate::supervisor::spawn_one_of_many(
            "mavi-host-retire-old",
            "mavi host retire old",
            move || retire_idle_other_protocols(&dir),
        );
        Ok(conn)
    }

    fn handshake(self: &Arc<Self>, stream: UnixStream) -> Result<Arc<Connection>, String> {
        let _ = stream.set_read_timeout(Some(CALL_DEADLINE));
        let _ = stream.set_write_timeout(Some(CALL_DEADLINE));
        let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
        let conn = Connection::over(&stream)?;
        {
            let mut writer = lock(&conn.writer);
            proto::write_frame(
                &mut *writer,
                &Envelope {
                    id: 0,
                    request: Request::Hello {
                        protocol: PROTOCOL,
                        build: crate::updates::CURRENT_VERSION.to_owned(),
                    },
                },
                &[],
            )
            .map_err(|e| format!("Could not greet the Mavi host: {e}"))?;
        }
        let (header, _) = proto::read_frame(&mut reader)
            .map_err(|e| format!("Could not read the Mavi host greeting: {e}"))?
            .ok_or_else(|| "The Mavi host closed the connection during hello.".to_string())?;
        let frame = proto::decode::<HostFrame>(&header)
            .map_err(|e| format!("Invalid greeting from the Mavi host: {e}"))?;
        let hello: Hello = match frame {
            HostFrame::Reply { ok: Some(val), .. } => serde_json::from_value(val)
                .map_err(|e| format!("Malformed hello from the Mavi host: {e}"))?,
            HostFrame::Reply {
                error: Some(err), ..
            } => return Err(err),
            _ => return Err("Unexpected greeting frame from the Mavi host.".into()),
        };
        if hello.protocol != PROTOCOL {
            return Err(format!(
                "Mavi host protocol mismatch: expected {PROTOCOL}, got {}",
                hello.protocol
            ));
        }
        let _ = reader.get_ref().set_read_timeout(None);
        let _ = conn.control.set_write_timeout(Some(CALL_DEADLINE));

        let (event_tx, event_rx) = mpsc::channel::<(String, serde_json::Value)>();
        let deliver_inner = Arc::clone(self);
        crate::supervisor::spawn_one_of_many("mavi-host-deliver", "mavi host deliver", move || {
            for (name, payload) in event_rx {
                let emit = lock(&deliver_inner.emit).clone();
                if let Some(emit) = emit {
                    let static_name: &'static str = match name.as_str() {
                        crate::mavi::session::EVENT => crate::mavi::session::EVENT,
                        crate::mavi::session::STATUS_EVENT => crate::mavi::session::STATUS_EVENT,
                        _ => continue,
                    };
                    emit(static_name, payload);
                }
            }
        })
        .map_err(|e| e.to_string())?;

        let sweep_conn = Arc::clone(&conn);
        crate::supervisor::spawn_one_of_many("mavi-host-sweep", "mavi host sweep", move || {
            sweep_conn.sweep_until_closed();
        })
        .map_err(|e| e.to_string())?;

        let read_inner = Arc::clone(self);
        let read_conn = Arc::clone(&conn);
        crate::supervisor::spawn_one_of_many("mavi-host-read", "mavi host read", move || {
            loop {
                match proto::read_frame(&mut reader) {
                    Ok(Some((header, _))) => match proto::decode::<HostFrame>(&header) {
                        Ok(HostFrame::Reply { id, ok, error }) => {
                            let res = match (ok, error) {
                                (Some(v), None) => Ok(v),
                                (_, Some(err)) => Err(err),
                                (None, None) => Ok(serde_json::Value::Null),
                            };
                            read_conn.resolve(id, res);
                        }
                        Ok(HostFrame::Event { name, payload }) => {
                            let _ = event_tx.send((name, payload));
                        }
                        Err(error) => {
                            log::warn!(target: "mavi", "invalid frame from Mavi host: {error}");
                            break;
                        }
                    },
                    Ok(None) => break,
                    Err(error) => {
                        if !read_conn.closed.load(Ordering::Acquire) {
                            log::warn!(target: "mavi", "Mavi host read ended: {error}");
                        }
                        break;
                    }
                }
            }
            drop(event_tx);
            read_inner.lost(&read_conn);
        })
        .map_err(|e| e.to_string())?;

        Ok(conn)
    }

    fn lost(self: &Arc<Self>, conn: &Arc<Connection>) {
        conn.close();
        {
            let mut current = lock(&self.conn);
            if current.as_ref().is_some_and(|c| Arc::ptr_eq(c, conn)) {
                *current = None;
            } else {
                return;
            }
        }
        if self.leaving.load(Ordering::Acquire) {
            return;
        }
        log::warn!(target: "mavi", "connection to Mavi host was lost; reconnecting");
        let inner = Arc::clone(self);
        let _ = crate::supervisor::spawn_one_of_many(
            "mavi-host-reconnect",
            "mavi host reconnect",
            move || {
                for delay in RECONNECT_DELAYS {
                    if inner.leaving.load(Ordering::Acquire) {
                        return;
                    }
                    if !delay.is_zero() {
                        std::thread::sleep(delay);
                    }
                    if inner.leaving.load(Ordering::Acquire) {
                        return;
                    }
                    if inner.ensure_connected().is_ok() {
                        return;
                    }
                }
            },
        );
    }

    /// Starts `waylode-mavid` in its own session (`setsid`) outside
    /// `procguard::spawn(..., Ownership::Owned)` so Waylode's exit or crash
    /// never signals or reaps it.
    fn start_host(&self, config: &HostConfig) -> Result<(), String> {
        let binary = match &config.binary {
            Some(binary) => binary.clone(),
            None => crate::insights::bundled_binary_compat(
                super::BINARY_ENV,
                super::BINARY_ENV,
                super::BINARY,
            )
            .map_err(|error| format!("The Mavi host could not start: {error}"))?,
        };
        crate::local_socket::private_dir(&config.dir)?;
        let log_path = config.dir.join("mavid.log");
        let log = {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&log_path)
                .map_err(|e| format!("{}: {e}", log_path.display()))?
        };
        let mut command = std::process::Command::new(&binary);
        command.arg("--dir").arg(&config.dir);
        if let Some(dir) = &config.log_dir {
            command.env(crate::logging::LOG_DIR_ENV, dir);
        }
        if let Some(idle) = config.idle_exit {
            command
                .arg("--idle-exit-ms")
                .arg(idle.as_millis().to_string());
        }
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(log);
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: `setsid` is async-signal-safe and detaches the daemon into
            // its own session between fork and exec.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        // Spawned under the inheritance lock, NOT registered with procguard::spawn
        // Ownership::Owned: Waylode's quit sweep must never kill `waylode-mavid`.
        let mut child = crate::procguard::LockedSpawn::spawn_locked(&mut command)
            .map_err(|e| format!("The Mavi host ({}) could not start: {e}", binary.display()))?;
        log::info!(target: "mavi", "started the Mavi host (pid {})", child.id());
        let _ =
            crate::supervisor::spawn_one_of_many("mavi-host-wait", "mavi host wait", move || {
                match child.wait() {
                    Ok(status) => log::info!(target: "mavi", "the Mavi host exited: {status}"),
                    Err(error) => {
                        log::warn!(target: "mavi", "could not wait for the Mavi host: {error}")
                    }
                }
            });
        Ok(())
    }

    fn wait_for_socket(
        &self,
        config: &HostConfig,
        socket: &std::path::Path,
    ) -> Result<UnixStream, String> {
        let deadline = Instant::now() + START_DEADLINE;
        loop {
            match UnixStream::connect(socket) {
                Ok(stream) => return Ok(stream),
                Err(error) if Instant::now() >= deadline => {
                    let log =
                        std::fs::read_to_string(config.dir.join("mavid.log")).unwrap_or_default();
                    let said: String = log.lines().rev().take(3).collect::<Vec<_>>().join(" / ");
                    return Err(format!(
                        "The Mavi host did not start listening within {}s ({error}){}",
                        START_DEADLINE.as_secs(),
                        if said.is_empty() {
                            String::new()
                        } else {
                            format!(": {said}")
                        }
                    ));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(25)),
            }
        }
    }
}

fn retire_idle_other_protocols(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(proto) = super::socket_protocol(name_str) else {
            continue;
        };
        if proto == PROTOCOL {
            continue;
        }
        let path = entry.path();
        let Ok(mut stream) = UnixStream::connect(&path) else {
            continue;
        };
        let _ = stream.set_read_timeout(Some(PROBE_DEADLINE));
        let _ = stream.set_write_timeout(Some(PROBE_DEADLINE));
        let Ok(()) = proto::write_frame(
            &mut stream,
            &Envelope {
                id: 1,
                request: Request::Retire,
            },
            &[],
        ) else {
            continue;
        };
        if let Ok(Some((hdr, _))) = proto::read_frame(&mut stream) {
            if let Ok(HostFrame::Reply { ok: Some(val), .. }) = proto::decode::<HostFrame>(&hdr) {
                if let Ok(retired) = serde_json::from_value::<Retired>(val) {
                    if retired.retired {
                        log::info!(
                            target: "mavi",
                            "retired idle Mavi host of protocol {proto}"
                        );
                    } else if retired.sessions > 0 {
                        log::warn!(
                            target: "mavi",
                            "Mavi host of protocol {proto} still holds {} live session(s); left running",
                            retired.sessions
                        );
                    }
                }
            }
        }
    }
}
