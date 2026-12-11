//! Server loop for the standalone cross-platform checkpoint daemon.
//!
//! Owns the single-owner lockfile (`checkpointd.lock`), the user-private local
//! IPC listener, the global concurrency limiter (`MAX_CHECKPOINT_HANDLERS`),
//! idle-timeout shutdown, and graceful retirement for upgrades.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::protocol::{
    Envelope, Hello, Reply, Request, TurnCheckpointRequest, DEFAULT_IDLE_EXIT, LOCK_FILE,
    MAX_CHECKPOINT_HANDLERS, PROTOCOL, READ_TIMEOUT,
};
use super::transport::{
    self,
    platform::{AcceptResult, Listener, Stream},
};

/// Exit codes returned by [`serve`].
pub mod exit_code {
    pub const OK: i32 = 0;
    pub const FAILED: i32 = 1;
    pub const USAGE: i32 = 2;
    pub const OCCUPIED: i32 = 3;
}

/// Callback that executes one validated turn checkpoint capture.
pub type CheckpointHandler =
    Arc<dyn Fn(&Path, &TurnCheckpointRequest) -> Result<serde_json::Value, String> + Send + Sync>;

/// Configuration for [`serve`] and [`spawn_in_process`].
#[derive(Clone)]
pub struct ServeConfig {
    /// Profile directory holding `checkpointd.lock`, `checkpointd.sock` (Unix),
    /// and `tools.json`.
    pub dir: PathBuf,
    /// Exit after this duration with zero active handlers.
    pub idle_exit: Duration,
    /// Protocol version advertised in [`Hello`]. Defaults to [`PROTOCOL`];
    /// tests override this to simulate older or newer daemons.
    pub protocol_version: u32,
    /// Optional custom capture handler (defaults to
    /// [`crate::engine::turn_checkpoint::serve_turn_checkpoint_in`]).
    pub handler: Option<CheckpointHandler>,
}

impl ServeConfig {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            idle_exit: DEFAULT_IDLE_EXIT,
            protocol_version: PROTOCOL,
            handler: None,
        }
    }
}

/// Shared state across the accept loop and handler worker threads.
struct Shared {
    dir: PathBuf,
    protocol_version: u32,
    handler: CheckpointHandler,
    /// Number of active `RecordTurnCheckpoint` captures currently running.
    checkpointing: AtomicUsize,
    /// Total handler threads currently alive (for clean drain on retire/idle).
    active_workers: AtomicUsize,
    /// Monotonic counter bumped on every accepted connection or worker exit so
    /// the idle timer resets accurately.
    activity_seq: AtomicU64,
    /// Set when `Retire` is received or shutdown is requested externally.
    retire: AtomicBool,
    /// Condvar notified when a worker finishes so `drain_workers` wakes at once.
    drain_mu: Mutex<()>,
    drain_cv: Condvar,
}

impl Shared {
    fn touch(&self) {
        self.activity_seq.fetch_add(1, Ordering::AcqRel);
    }

    fn drain_workers(&self, max_wait: Duration) {
        let deadline = Instant::now() + max_wait;
        let mut guard = self
            .drain_mu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while self.active_workers.load(Ordering::Acquire) > 0 {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let (next, _) = self
                .drain_cv
                .wait_timeout(guard, rem)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = next;
        }
    }
}

struct WorkerGuard(Arc<Shared>);

impl WorkerGuard {
    fn enter(shared: &Arc<Shared>) -> Self {
        shared.active_workers.fetch_add(1, Ordering::AcqRel);
        shared.touch();
        Self(Arc::clone(shared))
    }
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.0.touch();
        let prev = self.0.active_workers.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            let _guard = self
                .0
                .drain_mu
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.0.drain_cv.notify_all();
        }
    }
}

/// One of the [`MAX_CHECKPOINT_HANDLERS`] global capture slots, released on drop.
struct CheckpointSlot<'a>(&'a Shared);

impl<'a> CheckpointSlot<'a> {
    fn try_take(shared: &'a Shared) -> Option<Self> {
        if shared.checkpointing.fetch_add(1, Ordering::AcqRel) >= MAX_CHECKPOINT_HANDLERS {
            shared.checkpointing.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self(shared))
    }
}

impl Drop for CheckpointSlot<'_> {
    fn drop(&mut self) {
        self.0.checkpointing.fetch_sub(1, Ordering::AcqRel);
    }
}

fn default_handler() -> CheckpointHandler {
    Arc::new(|dir, req| crate::engine::turn_checkpoint::serve_turn_checkpoint_in(dir, req))
}

/// Runs the checkpoint daemon in the current thread until idle timeout,
/// `Retire` request, or external stop signal.
pub fn serve(config: ServeConfig) -> i32 {
    match serve_with_stop(config, None, None) {
        Ok(code) => code,
        Err(err) => {
            log::error!(target: "checkpoint_daemon", "{err}");
            exit_code::FAILED
        }
    }
}

/// Handle to an in-process checkpoint daemon thread (used in tests).
pub struct InProcessDaemon {
    stop: Arc<AtomicBool>,
    listener_wake: Arc<dyn Fn() + Send + Sync>,
    join: Option<std::thread::JoinHandle<i32>>,
}

impl InProcessDaemon {
    /// Signals the daemon to retire and waits for its thread to exit.
    pub fn shutdown(mut self) -> i32 {
        self.stop.store(true, Ordering::Release);
        (self.listener_wake)();
        self.join
            .take()
            .and_then(|j| j.join().ok())
            .unwrap_or(exit_code::FAILED)
    }

    /// Waits for the daemon to exit on its own (e.g. via idle timeout or `Retire`).
    pub fn wait(mut self) -> i32 {
        self.join
            .take()
            .and_then(|j| j.join().ok())
            .unwrap_or(exit_code::FAILED)
    }
}

impl Drop for InProcessDaemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        (self.listener_wake)();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Starts a checkpoint daemon on a background thread and returns once its
/// lockfile and IPC listener are bound and accepting connections.
pub fn spawn_in_process(config: ServeConfig) -> Result<InProcessDaemon, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let (ready_tx, ready_rx) =
        std::sync::mpsc::channel::<Result<Arc<dyn Fn() + Send + Sync>, String>>();
    let join = std::thread::Builder::new()
        .name("checkpointd-server".into())
        .spawn(
            move || match serve_with_stop(config, Some(stop_bg), Some(ready_tx)) {
                Ok(code) => code,
                Err(err) => {
                    log::error!(target: "checkpoint_daemon", "{err}");
                    exit_code::FAILED
                }
            },
        )
        .map_err(|e| format!("failed to spawn checkpoint daemon thread: {e}"))?;

    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(wake)) => Ok(InProcessDaemon {
            stop,
            listener_wake: wake,
            join: Some(join),
        }),
        Ok(Err(err)) => {
            let _ = join.join();
            Err(err)
        }
        Err(_) => {
            stop.store(true, Ordering::Release);
            let _ = join.join();
            Err("checkpoint daemon timed out before binding".into())
        }
    }
}

fn serve_with_stop(
    config: ServeConfig,
    external_stop: Option<Arc<AtomicBool>>,
    ready_tx: Option<std::sync::mpsc::Sender<Result<Arc<dyn Fn() + Send + Sync>, String>>>,
) -> Result<i32, String> {
    if let Err(err) = std::fs::create_dir_all(&config.dir) {
        let msg = format!("cannot create {}: {err}", config.dir.display());
        if let Some(tx) = ready_tx {
            let _ = tx.send(Err(msg.clone()));
        }
        return Err(msg);
    }
    let dir = config
        .dir
        .canonicalize()
        .map_err(|e| format!("cannot canonicalize {}: {e}", config.dir.display()))?;

    let _lock = match crate::daemon_lock::acquire_named(&dir, LOCK_FILE, env!("CARGO_PKG_VERSION"))
    {
        crate::daemon_lock::Acquire::Held(lock) => lock,
        crate::daemon_lock::Acquire::Occupied(owner) => {
            let msg = format!(
                "another checkpoint daemon (pid {:?}, version {:?}) already owns {}",
                owner.pid,
                owner.version,
                dir.display()
            );
            if let Some(tx) = ready_tx {
                let _ = tx.send(Err(msg.clone()));
            }
            log::info!(target: "checkpoint_daemon", "{msg}");
            return Ok(exit_code::OCCUPIED);
        }
        crate::daemon_lock::Acquire::Unavailable(reason) => {
            if let Some(tx) = ready_tx {
                let _ = tx.send(Err(reason.clone()));
            }
            return Err(reason);
        }
    };

    let listener = match Listener::bind(&dir) {
        Ok(listener) => Arc::new(listener),
        Err(err) => {
            if let Some(tx) = ready_tx {
                let _ = tx.send(Err(err.clone()));
            }
            return Err(err);
        }
    };

    let shared = Arc::new(Shared {
        dir: dir.clone(),
        protocol_version: config.protocol_version,
        handler: config.handler.unwrap_or_else(default_handler),
        checkpointing: AtomicUsize::new(0),
        active_workers: AtomicUsize::new(0),
        activity_seq: AtomicU64::new(0),
        retire: AtomicBool::new(false),
        drain_mu: Mutex::new(()),
        drain_cv: Condvar::new(),
    });

    if let Some(tx) = ready_tx {
        let listener_for_wake = Arc::clone(&listener);
        let shared_for_wake = Arc::clone(&shared);
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            shared_for_wake.retire.store(true, Ordering::Release);
            listener_for_wake.notify_wake();
        });
        let _ = tx.send(Ok(wake));
    }

    let mut idle_since: Option<Instant> = None;
    let mut seen_seq = shared.activity_seq.load(Ordering::Acquire);

    loop {
        if shared.retire.load(Ordering::Acquire)
            || external_stop
                .as_ref()
                .is_some_and(|s| s.load(Ordering::Acquire))
        {
            break;
        }

        let now = Instant::now();
        let current_seq = shared.activity_seq.load(Ordering::Acquire);
        let active = shared.active_workers.load(Ordering::Acquire);
        if current_seq != seen_seq || active > 0 {
            seen_seq = current_seq;
            idle_since = None;
        } else if idle_since.is_none() {
            idle_since = Some(now);
        }

        let wait = if let Some(since) = idle_since {
            let elapsed = now.saturating_duration_since(since);
            if elapsed >= config.idle_exit {
                log::debug!(
                    target: "checkpoint_daemon",
                    "idle for {:?} with no active captures; exiting cleanly",
                    elapsed
                );
                break;
            }
            config
                .idle_exit
                .saturating_sub(elapsed)
                .min(Duration::from_millis(500))
                .max(Duration::from_millis(10))
        } else {
            Duration::from_millis(100)
        };

        match listener.accept_within(wait) {
            Ok(AcceptResult::Connected(stream)) => {
                idle_since = None;
                let shared_bg = Arc::clone(&shared);
                let listener_bg = Arc::clone(&listener);
                let worker_guard = WorkerGuard::enter(&shared_bg);
                if let Err(err) = std::thread::Builder::new()
                    .name("checkpointd-conn".into())
                    .spawn(move || {
                        let _guard = worker_guard;
                        handle_connection(stream, &shared_bg, &listener_bg);
                    })
                {
                    log::warn!(target: "checkpoint_daemon", "failed to spawn connection handler: {err}");
                }
            }
            Ok(AcceptResult::Woken) | Ok(AcceptResult::Timeout) => {}
            Err(err) => {
                log::error!(target: "checkpoint_daemon", "accept loop error: {err}");
                break;
            }
        }
    }

    // Stop accepting new peers and wait (bounded) for any in-flight capture to
    // finish cleanly before removing the socket and releasing the lockfile.
    listener.cleanup();
    shared.drain_workers(Duration::from_secs(5));
    Ok(exit_code::OK)
}

fn handle_connection(mut stream: Stream, shared: &Shared, listener: &Listener) {
    let _ = transport::platform::set_stream_timeouts(&stream, READ_TIMEOUT);
    let hello = Hello {
        v: shared.protocol_version,
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    };
    if transport::write_frame(&mut stream, &hello).is_err() {
        return;
    }

    let line = match transport::read_line_bounded(&mut stream) {
        Ok(Some(line)) => line,
        Ok(None) => return, // Liveness probe or peer disconnected silently.
        Err(err) => {
            let _ = transport::write_frame(&mut stream, &Reply::err(None, err));
            return;
        }
    };

    let envelope: Envelope = match serde_json::from_str(&line) {
        Ok(env) => env,
        Err(err) => {
            let _ = transport::write_frame(
                &mut stream,
                &Reply::err(None, format!("malformed request: {err}")),
            );
            return;
        }
    };

    if envelope.v != shared.protocol_version {
        let _ = transport::write_frame(
            &mut stream,
            &Reply::err(
                Some(envelope.request.id().to_string()),
                format!(
                    "protocol mismatch: daemon speaks v{}, client sent v{}",
                    shared.protocol_version, envelope.v
                ),
            ),
        );
        return;
    }

    if let Err(reason) = envelope.request.validate() {
        let _ = transport::write_frame(
            &mut stream,
            &Reply::err(Some(envelope.request.id().to_string()), reason),
        );
        return;
    }

    let reply = match &envelope.request {
        Request::Ping { id } => Reply::ok(
            id.clone(),
            serde_json::json!({
                "pid": std::process::id(),
                "protocol": shared.protocol_version,
                "version": env!("CARGO_PKG_VERSION"),
            }),
        ),
        Request::Retire { id } => {
            shared.retire.store(true, Ordering::Release);
            listener.notify_wake();
            Reply::ok(id.clone(), serde_json::json!({ "retiring": true }))
        }
        Request::RecordTurnCheckpoint { id, .. } => {
            let Some(_slot) = CheckpointSlot::try_take(shared) else {
                let _ = transport::write_frame(
                    &mut stream,
                    &Reply::err(Some(id.clone()), "the turn checkpoint is busy"),
                );
                return;
            };
            let Some(req) = envelope.request.as_checkpoint() else {
                return;
            };
            match (shared.handler)(&shared.dir, &req) {
                Ok(value) => Reply::ok(id.clone(), value),
                Err(reason) => Reply::err(Some(id.clone()), reason),
            }
        }
    };

    let _ = transport::write_frame(&mut stream, &reply);
}
