//! The app's side of the terminal host.
//!
//! [`HostClient`] is what `TerminalSessions` holds when the host backend is
//! selected. Every `terminal::` function routes here; the callers do not know.
//! It owns the connection (starting the host when nothing answers), a proxy per
//! session the host holds (where its output goes in this app, and its run
//! observer), and the work only the app can do: the run's bookkeeping, the
//! incident record and the Tauri events.
//!
//! When the app starts it connects, adopts every session the host still holds,
//! and records every exit that happened while it was gone (`Request::Receipts`),
//! before the workbench reconciles its runs: an agent that finished while the
//! app was down gets its real exit status, and one still running is not
//! released as abandoned.

use super::proto::{
    self, Envelope, Hello, HostFrame, Request, Retired, SessionEnvelope, SessionHostFrame,
    SessionRequest, SpawnReply, WireEnded, PROTOCOL,
};
use crate::terminal::executor::Executor;
use crate::terminal::sink::OutputSlot;
use crate::terminal::{
    MasterHold, OutputSink, SessionEnded, SessionEvents, SessionObserver, SpawnRequest,
    TerminalContext, TerminalListing, TerminalLossPayload, TerminalSpawned, SHED_NOTICE,
};
use serde::de::DeserializeOwned;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

/// What a call that lost its connection is told.
const LOST: &str = "The connection to the terminal host was lost; the terminal kept running there.";
/// What a per-session data call that lost its session socket is told.
const SESSION_DATA_LOST: &str =
    "The data stream for this terminal session closed; the terminal kept running in the host.";
/// What a connect that the app's quit overtook is told.
const QUIT: &str = "Waylode is quitting and has let the terminal host go.";
/// The longest an ordinary request waits for its answer.
const CALL_DEADLINE: Duration = Duration::from_secs(10);
/// A spawn checks the repository and its trust and forks.
const SPAWN_DEADLINE: Duration = Duration::from_secs(30);
/// A close waits out a hangup grace, and stopping every session waits for all.
const KILL_DEADLINE: Duration = Duration::from_secs(15);
const STOP_ALL_DEADLINE: Duration = Duration::from_secs(30);
/// How long the app waits for a host it started to listen.
const START_DEADLINE: Duration = Duration::from_secs(5);
/// How long a closed session's exit may take to be recorded here once the
/// host has reaped it.
const EXIT_RECORD_DEADLINE: Duration = Duration::from_secs(5);
/// How late an expired call may be failed: what a caller allows beyond its
/// deadline before it stops waiting for the sweeper.
const SWEEP_EVERY: Duration = Duration::from_millis(250);
/// The longest a call waits by default. An idle sweeper sleeps this long, and
/// a call due sooner wakes it.
const LONGEST_CALL: Duration = CALL_DEADLINE;
/// A probe of another protocol's host.
const PROBE_DEADLINE: Duration = Duration::from_secs(2);
/// Session ids whose exit was recorded, kept to recognise a second report of it.
const REMEMBERED_EXITS: usize = 1024;
/// How long a spawn the host has not yet answered is vouched for to
/// `holds_session`: a hook in the new process can report before the reply is
/// read. The reply normally follows within milliseconds; a host that never
/// answers is not vouched for past this, though the call waits `SPAWN_DEADLINE`.
const STARTING_GRACE: Duration = Duration::from_secs(1);
/// Base waits before each reconnect attempt after a connection is lost
/// (exponential backoff totaling ~30s before jitter so a macOS sleep/wake
/// cycle does not permanently drop terminal vouching).
const RECONNECT_DELAYS: [Duration; 7] = [
    Duration::ZERO,
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(15),
];

/// Bounded +/-20% jitter applied to non-zero reconnect delays.
fn jittered_reconnect_delay(base: Duration, attempt: usize) -> Duration {
    if base.is_zero() {
        return Duration::ZERO;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    // Deterministic mix of subsec nanos and attempt index in [800, 1200] permille.
    let mixed = nanos ^ ((attempt as u32).wrapping_mul(2_654_435_761));
    let permille = 800 + u64::from(mixed % 401);
    let ms = (base.as_millis() as u64)
        .saturating_mul(permille)
        .saturating_div(1000)
        .max(1);
    Duration::from_millis(ms)
}
/// The waits before each attempt to adopt again after a listing failed.
const ADOPTION_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// Where the host lives and how to start it.
#[derive(Debug, Clone)]
pub struct HostConfig {
    /// The host directory: socket, lock, receipts, log.
    pub dir: PathBuf,
    /// The host executable. `None` is the one beside this app (or
    /// `GITPULSE_PTYD`).
    pub binary: Option<PathBuf>,
    /// Passed to a host this app starts; `None` is the host's default.
    pub idle_exit: Option<Duration>,
    /// Where a host this app starts writes its durable log
    /// (`logging::LOG_DIR_ENV`). `None` is the user's log directory, as for
    /// every other GitPulse binary; a test names its own, so a test host
    /// never writes into the real log.
    pub log_dir: Option<PathBuf>,
}

impl HostConfig {
    /// The app's own host, in its config directory.
    pub fn for_app() -> Result<Self, String> {
        Ok(Self {
            dir: super::default_dir().ok_or("Application config directory unavailable")?,
            binary: None,
            idle_exit: None,
            log_dir: None,
        })
    }
}

/// Runs a waiter with the answer to its call (and any attached session data
/// socket passed via `SCM_RIGHTS`).
type Waiter = Box<dyn FnOnce(Result<(serde_json::Value, Option<UnixStream>), String>) + Send>;
/// Makes the run observer for a task run whose own observer died with an
/// earlier app.
pub(crate) type Adopter = Arc<dyn Fn(&str) -> Option<Arc<dyn SessionObserver>> + Send + Sync>;

/// One open control connection to the host.
struct Connection {
    writer: Mutex<UnixStream>,
    control: UnixStream,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, (Instant, Waiter)>>,
    closed: AtomicBool,
    /// The host's pid, from its hello; 0 until it has answered.
    host_pid: std::sync::atomic::AtomicU32,
    /// What the deadline sweeper sleeps on, with `pending`'s lock.
    sweep_wake: std::sync::Condvar,
    /// When the sweeper next wakes of its own accord, in milliseconds after
    /// `epoch`. A call due earlier than that wakes it; one due later does not,
    /// so ordinary traffic never wakes it at all.
    sweep_at_ms: AtomicU64,
    epoch: Instant,
    /// How many times the sweeper has looked. Idle, that is almost never.
    sweeps: AtomicU64,
    /// Number of non-reply control frames (`Exit`, `ScanDrops`) processed by
    /// `read_loop`, used by unit tests to wait until `note_ended` has run.
    #[cfg(test)]
    delivered: Mutex<u64>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Connection {
    /// A connection over `stream`, with nothing pending and no sweeper yet.
    fn over(stream: &UnixStream) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            writer: Mutex::new(stream.try_clone().map_err(|e| e.to_string())?),
            control: stream.try_clone().map_err(|e| e.to_string())?,
            next_id: AtomicU64::new(1),
            pending: Mutex::default(),
            closed: AtomicBool::new(false),
            host_pid: std::sync::atomic::AtomicU32::new(0),
            sweep_wake: std::sync::Condvar::new(),
            sweep_at_ms: AtomicU64::new(0),
            epoch: Instant::now(),
            sweeps: AtomicU64::new(0),
            #[cfg(test)]
            delivered: Mutex::new(0),
        }))
    }

    fn ms_after_epoch(&self, at: Instant) -> u64 {
        u64::try_from(at.saturating_duration_since(self.epoch).as_millis()).unwrap_or(u64::MAX)
    }

    fn send(
        &self,
        request: Request,
        payload: &[u8],
        waiter: Option<(Duration, Waiter)>,
    ) -> Result<(), String> {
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
        if let Err(error) = proto::write_frame(&mut *writer, &Envelope { id, request }, payload) {
            drop(writer);
            lock(&self.pending).remove(&id);
            self.close();
            return Err(format!("{LOST} ({error})"));
        }
        Ok(())
    }

    fn call_with_fd(
        &self,
        request: Request,
        payload: &[u8],
        within: Duration,
    ) -> Result<(serde_json::Value, Option<UnixStream>), String> {
        let (answer, answered) = mpsc::sync_channel(1);
        self.send(
            request,
            payload,
            Some((
                within,
                Box::new(move |result| {
                    let _ = answer.send(result);
                }),
            )),
        )?;
        // The sweeper fails the call at its deadline; this bound is only for
        // a sweeper that is itself gone.
        answered
            .recv_timeout(within + SWEEP_EVERY * 4)
            .unwrap_or_else(|_| Err(LOST.into()))
    }

    fn call(
        &self,
        request: Request,
        payload: &[u8],
        within: Duration,
    ) -> Result<serde_json::Value, String> {
        self.call_with_fd(request, payload, within)
            .map(|(value, _)| value)
    }

    fn resolve(&self, id: u64, result: Result<(serde_json::Value, Option<UnixStream>), String>) {
        let waiter = lock(&self.pending).remove(&id);
        if let Some((_, waiter)) = waiter {
            waiter(result);
        }
    }

    /// Fails every call at its deadline until the connection closes.
    ///
    /// It sleeps until the earliest deadline, or `LONGEST_CALL` when nothing is
    /// pending (no call waits longer without waking it: see `send`), and is
    /// woken early only by a call due sooner than that or by `close`. It used to
    /// look every 250 ms whether or not anything was pending.
    fn sweep_until_closed(&self) {
        let mut pending = lock(&self.pending);
        loop {
            self.sweeps.fetch_add(1, Ordering::Relaxed);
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
                // A waiter may take this lock (a call that gives up, a retry).
                drop(pending);
                for waiter in expired {
                    waiter(Err("The terminal host did not answer in time.".into()));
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
        // After the lock above: a sweeper that read `closed` as false still
        // held it, so it is waiting by now and hears this.
        self.sweep_wake.notify_all();
        for waiter in pending {
            waiter(Err(LOST.into()));
        }
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

/// One attached session's dedicated Unix data socket.
///
/// Carries `Write`, `Resize`, and `Ack` to the host and receives `Reply`,
/// `Output`, `End`, `Loss`, `Notice`, and `ReplayDone` directly for this
/// session's [`OutputSlot`] without touching `Inner.proxies` or any sibling
/// session's stream.
struct SessionDataClient {
    session: String,
    writer: Mutex<UnixStream>,
    control: UnixStream,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, mpsc::SyncSender<Result<serde_json::Value, String>>>>,
    closed: AtomicBool,
    replay_done: (Mutex<bool>, std::sync::Condvar),
    delivery_drained: (Mutex<bool>, std::sync::Condvar),
}

impl SessionDataClient {
    fn start(
        inner: Weak<Inner>,
        session: String,
        stream: UnixStream,
        output: Arc<OutputSlot>,
        failing: Arc<AtomicBool>,
        end_sent: Arc<AtomicBool>,
    ) -> Result<Arc<Self>, String> {
        stream
            .set_write_timeout(Some(super::server::WRITE_DEADLINE))
            .map_err(|e| e.to_string())?;
        let data = Arc::new(Self {
            session: session.clone(),
            writer: Mutex::new(stream.try_clone().map_err(|e| e.to_string())?),
            control: stream.try_clone().map_err(|e| e.to_string())?,
            next_id: AtomicU64::new(1),
            pending: Mutex::default(),
            closed: AtomicBool::new(false),
            replay_done: (Mutex::new(false), std::sync::Condvar::new()),
            delivery_drained: (Mutex::new(false), std::sync::Condvar::new()),
        });
        let (deliver_tx, deliver_rx) = mpsc::channel::<(SessionHostFrame, Vec<u8>)>();
        {
            let inner = inner.clone();
            let data_delivery = data.clone();
            let session_delivery = session.clone();
            let spawned = crate::supervisor::spawn_one_of_many(
                "terminal-session-delivery",
                "terminal session delivery",
                move || {
                    for (frame, payload) in deliver_rx {
                        let Some(inner) = inner.upgrade() else {
                            break;
                        };
                        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| {
                            inner.deliver_session_frame(
                                &data_delivery,
                                &session_delivery,
                                &output,
                                &failing,
                                &end_sent,
                                frame,
                                &payload,
                            );
                        })) {
                            crate::supervisor::note_stopped(
                                "terminal session delivery frame panic",
                                panic.as_ref(),
                            );
                        }
                    }
                    data_delivery.mark_replay_done();
                    data_delivery.mark_delivery_drained();
                },
            );
            if let Err(error) = spawned {
                data.mark_delivery_drained();
                data.close();
                return Err(format!(
                    "The terminal session data delivery could not start: {error}"
                ));
            }
        }
        {
            let data_reader = data.clone();
            let spawned = crate::supervisor::spawn_one_of_many(
                "terminal-session-reader",
                "terminal session reader",
                move || session_read_loop(inner, data_reader, BufReader::new(stream), deliver_tx),
            );
            if let Err(error) = spawned {
                data.close();
                return Err(format!(
                    "The terminal session data reader could not start: {error}"
                ));
            }
        }
        Ok(data)
    }

    fn send(&self, request: SessionRequest, payload: &[u8]) -> Result<(), String> {
        if self.closed.load(Ordering::Acquire) {
            return Err(SESSION_DATA_LOST.into());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut writer = lock(&self.writer);
        if let Err(error) =
            proto::write_frame(&mut *writer, &SessionEnvelope { id, request }, payload)
        {
            drop(writer);
            self.close();
            return Err(format!("{SESSION_DATA_LOST} ({error})"));
        }
        Ok(())
    }

    fn call(
        &self,
        request: SessionRequest,
        payload: &[u8],
        within: Duration,
    ) -> Result<serde_json::Value, String> {
        if self.closed.load(Ordering::Acquire) {
            return Err(SESSION_DATA_LOST.into());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::sync_channel(1);
        lock(&self.pending).insert(id, tx);
        {
            let mut writer = lock(&self.writer);
            if let Err(error) =
                proto::write_frame(&mut *writer, &SessionEnvelope { id, request }, payload)
            {
                drop(writer);
                lock(&self.pending).remove(&id);
                self.close();
                return Err(format!("{SESSION_DATA_LOST} ({error})"));
            }
        }
        match rx.recv_timeout(within) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                lock(&self.pending).remove(&id);
                Err("The terminal host did not answer in time.".into())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(SESSION_DATA_LOST.into()),
        }
    }

    fn resolve(&self, id: u64, result: Result<serde_json::Value, String>) {
        if let Some(tx) = lock(&self.pending).remove(&id) {
            let _ = tx.send(result);
        }
    }

    fn mark_replay_done(&self) {
        let (done_lock, cond) = &self.replay_done;
        let mut done = lock(done_lock);
        *done = true;
        cond.notify_all();
    }

    fn wait_replay_done(&self, within: Duration) -> Result<(), String> {
        let (done_lock, cond) = &self.replay_done;
        let deadline = Instant::now() + within;
        let mut done = lock(done_lock);
        while !*done && !self.is_closed() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(
                    "The terminal host answered, but what it sent first was not delivered in time."
                        .into(),
                );
            }
            done = cond
                .wait_timeout(done, left.min(SWEEP_EVERY))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        Ok(())
    }

    fn mark_delivery_drained(&self) {
        let (done_lock, cond) = &self.delivery_drained;
        let mut done = lock(done_lock);
        *done = true;
        cond.notify_all();
    }

    fn wait_delivery_drained(&self, within: Duration) {
        let (done_lock, cond) = &self.delivery_drained;
        let deadline = Instant::now() + within;
        let mut done = lock(done_lock);
        while !*done {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            done = cond
                .wait_timeout(done, left.min(SWEEP_EVERY))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = self.control.shutdown(std::net::Shutdown::Both);
        let pending: Vec<_> = lock(&self.pending).drain().map(|(_, tx)| tx).collect();
        for tx in pending {
            let _ = tx.send(Err(SESSION_DATA_LOST.into()));
        }
        self.mark_replay_done();
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

/// A session the host holds, as this app knows it.
struct Proxy {
    /// Where its output goes in this app: the view's channel, or nowhere.
    output: Arc<OutputSlot>,
    observer: Option<Arc<dyn SessionObserver>>,
    run_id: Option<String>,
    /// A view in this app shows it.
    viewed: bool,
    /// Its start has not been recorded yet; an exit that arrives first waits.
    starting: bool,
    deferred_exit: Option<WireEnded>,
    /// Sending its output to the view is failing (logged once per run).
    failing: Arc<AtomicBool>,
    /// The host's end marker has been passed to the view.
    end_sent: Arc<AtomicBool>,
    /// Dedicated Unix data socket while attached, `None` when detached.
    data: Option<Arc<SessionDataClient>>,
    /// This session's keystrokes and resizes, in order, one at a time — the
    /// app's own lanes, as in-process: a full queue is refused at once, and a
    /// call dropped before its turn is skipped rather than sent.
    input: Executor,
    geometry: Executor,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        if let Some(data) = self.data.take() {
            data.close();
        }
    }
}

impl Proxy {
    fn new(
        output: OutputSink,
        observer: Option<Arc<dyn SessionObserver>>,
        run_id: Option<String>,
        viewed: bool,
        starting: bool,
    ) -> Self {
        let (input, geometry) = crate::terminal::session_lanes();
        Self {
            output: Arc::new(OutputSlot::new(output)),
            observer,
            run_id,
            viewed,
            starting,
            deferred_exit: None,
            failing: Arc::default(),
            end_sent: Arc::default(),
            data: None,
            input,
            geometry,
        }
    }
}

/// A sink that sends nowhere: a session with no view in this app.
fn nowhere() -> OutputSink {
    OutputSink::from_fn(|_, _| Ok(()))
}

/// What this app may vouch for to `HostClient::holds_session`: sessions the
/// host listed on the connection that is open now, less those that have since
/// ended. It is kept apart from `proxies`, whose lock is held across store
/// reads and every output frame, so asking it never waits on those.
#[derive(Default)]
struct Vouched {
    /// A connection is open and has listed the host's sessions. False means
    /// "cannot tell": before the first list, while reconnecting, once the
    /// reconnects have given up, and after the app let the host go.
    live: bool,
    /// The sessions that list named, plus spawns the host has since confirmed,
    /// less exits since reported.
    held: HashSet<String>,
    /// Spawns sent and not yet answered, and when.
    starting: HashMap<String, Instant>,
    /// Sessions whose exit has been reported, newest last: a listing taken
    /// before the exit must not bring one back.
    exited: VecDeque<String>,
    /// `exited` has dropped its oldest: an id absent from it may be one that
    /// ended long ago, so a listing is trusted only for ids already held.
    wrapped: bool,
    /// An `adopt` is between asking for the listing and finishing.
    adopting: bool,
    /// Spawns the host confirmed while `adopting`: the listing was taken
    /// before them, so neither publishing it nor reconciling against it may
    /// drop them.
    late: HashSet<String>,
}

impl Vouched {
    /// Nothing is vouched for until a connection lists again. `held` stays as
    /// the ids a stricter later listing may be checked against.
    fn revoke(&mut self) {
        self.live = false;
    }
}

/// An `adopt` is under way: spawns confirmed meanwhile are kept apart, however
/// it ends.
struct AdoptionWindow<'a>(&'a Inner);

impl<'a> AdoptionWindow<'a> {
    fn open(inner: &'a Inner) -> Self {
        let mut vouched = lock(&inner.vouched);
        vouched.adopting = true;
        vouched.late.clear();
        Self(inner)
    }
}

impl Drop for AdoptionWindow<'_> {
    fn drop(&mut self) {
        let mut vouched = lock(&self.0.vouched);
        vouched.adopting = false;
        vouched.late.clear();
    }
}

/// Who records an exit, as `Inner::claim_exit` decided it.
enum ExitClaim<'a> {
    /// Another reporter is recording it now.
    Recording,
    /// It was recorded, and the host told to forget it.
    Recorded,
    /// This reporter records it.
    Mine(Recording<'a>),
}

/// An exit this reporter is recording. Dropping it makes the exit recorded.
struct Recording<'a> {
    inner: &'a Inner,
    id: String,
}

impl Drop for Recording<'_> {
    fn drop(&mut self) {
        let mut recording = lock(&self.inner.recording);
        {
            let mut recorded = lock(&self.inner.ended);
            recorded.push_back(self.id.clone());
            while recorded.len() > REMEMBERED_EXITS {
                recorded.pop_front();
            }
        }
        recording.remove(&self.id);
    }
}

/// Clears `retrying` when the retry ends, even by a panic.
struct Retrying<'a>(&'a AtomicBool);

impl Drop for Retrying<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[cfg(test)]
type HostStarter = Arc<dyn Fn(&HostConfig) -> Result<(), String> + Send + Sync>;

struct Inner {
    config: HostConfig,
    vouched: Mutex<Vouched>,
    /// A retry of a failed adoption is waiting or running.
    retrying: AtomicBool,
    conn: Mutex<Option<Arc<Connection>>>,
    connecting: Mutex<()>,
    proxies: Mutex<HashMap<String, Proxy>>,
    events: Mutex<Option<Arc<dyn SessionEvents>>>,
    adopter: Mutex<Option<Adopter>>,
    /// Sessions whose exit this app has recorded, newest last.
    ended: Mutex<VecDeque<String>>,
    /// Sessions whose exit a reporter is recording now: the claim
    /// `record_exit` makes before it runs any bookkeeping.
    recording: Mutex<HashSet<String>>,
    /// Every session the host holds has a proxy here: set once a connection
    /// has listed them. Until then, whether a run's terminal is held is not
    /// known, and is answered as held.
    adopted: AtomicBool,
    limit: AtomicUsize,
    stall_ms: AtomicU64,
    /// The app is quitting and has let the host go: no reconnecting.
    leaving: AtomicBool,
    /// What is wrong with the host, said plainly, when something is.
    trouble: Mutex<Vec<String>>,
    /// Hosts of other protocols that still hold sessions, as the last probe
    /// found them (`probe_other_protocols`), including the ones that could not
    /// be listed. Replaced, not appended to, by every probe.
    legacy: Mutex<Vec<super::legacy::LegacyHostReport>>,
    /// Permanent host-directory initialization failure; every connect refuses
    /// immediately without attempting socket setup or falling back in-process.
    unavailable: Option<String>,
    /// Test-only in-process server launcher substituted for spawning the external
    /// `gitpulse-ptyd` binary.
    #[cfg(test)]
    starter: Option<HostStarter>,
    /// Shared orchestration registry so child terminals hosted in `gitpulse-ptyd`
    /// stream output into their `vt100` parser and revoke capability tokens on exit.
    orchestration: Arc<crate::terminal::orchestrate::OrchestrationRegistry>,
    /// Shared `SessionStart` metadata map so adopted sessions keep their
    /// `conversation_id` and `artifact_dir` across GUI restarts.
    agent_meta: Arc<Mutex<HashMap<String, crate::terminal::AgentSessionMeta>>>,
    /// Run once by `adopt`, between its scan of `proxies` and its read of
    /// `vouched.late`, so a test can confirm a spawn exactly there.
    #[cfg(test)]
    adopt_seam: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

/// The app's handle on the terminal host. Cheap to clone.
#[derive(Clone)]
pub struct HostClient {
    inner: Arc<Inner>,
}

/// A handle that does not keep the host connection open: the connection closes
/// when the last [`HostClient`] goes, however many of these remain. For a
/// callback stored where the client itself is reachable (the orchestration
/// registry), which would otherwise hold its owner open for ever.
#[derive(Clone)]
pub(crate) struct WeakHostClient(std::sync::Weak<Inner>);

impl WeakHostClient {
    pub(crate) fn upgrade(&self) -> Option<HostClient> {
        self.0.upgrade().map(|inner| HostClient { inner })
    }
}

impl HostClient {
    pub(crate) fn downgrade(&self) -> WeakHostClient {
        WeakHostClient(Arc::downgrade(&self.inner))
    }

    pub fn new(config: HostConfig) -> Self {
        Self::with_shared_state(config, Arc::default(), Arc::default())
    }

    pub(crate) fn with_shared_state(
        config: HostConfig,
        orchestration: Arc<crate::terminal::orchestrate::OrchestrationRegistry>,
        agent_meta: Arc<Mutex<HashMap<String, crate::terminal::AgentSessionMeta>>>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                vouched: Mutex::default(),
                retrying: AtomicBool::new(false),
                conn: Mutex::default(),
                connecting: Mutex::default(),
                proxies: Mutex::default(),
                events: Mutex::default(),
                adopter: Mutex::default(),
                ended: Mutex::default(),
                recording: Mutex::default(),
                adopted: AtomicBool::new(false),
                limit: AtomicUsize::new(0),
                stall_ms: AtomicU64::new(0),
                leaving: AtomicBool::new(false),
                trouble: Mutex::default(),
                legacy: Mutex::default(),
                unavailable: None,
                #[cfg(test)]
                starter: None,
                orchestration,
                agent_meta,
                #[cfg(test)]
                adopt_seam: Mutex::default(),
            }),
        }
    }

    /// A client whose host directory could not be resolved: fails every host
    /// operation closed with `reason` and reports `reason` in `trouble()`.
    pub(crate) fn unavailable(
        reason: String,
        orchestration: Arc<crate::terminal::orchestrate::OrchestrationRegistry>,
        agent_meta: Arc<Mutex<HashMap<String, crate::terminal::AgentSessionMeta>>>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                config: HostConfig {
                    dir: PathBuf::new(),
                    binary: None,
                    idle_exit: None,
                    log_dir: None,
                },
                vouched: Mutex::default(),
                retrying: AtomicBool::new(false),
                conn: Mutex::default(),
                connecting: Mutex::default(),
                proxies: Mutex::default(),
                events: Mutex::default(),
                adopter: Mutex::default(),
                ended: Mutex::default(),
                recording: Mutex::default(),
                adopted: AtomicBool::new(false),
                limit: AtomicUsize::new(0),
                stall_ms: AtomicU64::new(0),
                leaving: AtomicBool::new(false),
                trouble: Mutex::new(vec![reason.clone()]),
                legacy: Mutex::default(),
                unavailable: Some(reason),
                #[cfg(test)]
                starter: None,
                orchestration,
                agent_meta,
                #[cfg(test)]
                adopt_seam: Mutex::default(),
            }),
        }
    }

    /// HostClient backed by a caller-provided in-process server starter for
    /// unit tests inside `crate::terminal`.
    #[cfg(test)]
    pub(in crate::terminal) fn for_unit_test_with_shared_state(
        config: HostConfig,
        orchestration: Arc<crate::terminal::orchestrate::OrchestrationRegistry>,
        agent_meta: Arc<Mutex<HashMap<String, crate::terminal::AgentSessionMeta>>>,
        starter: impl Fn(&HostConfig) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                vouched: Mutex::default(),
                retrying: AtomicBool::new(false),
                conn: Mutex::default(),
                connecting: Mutex::default(),
                proxies: Mutex::default(),
                events: Mutex::default(),
                adopter: Mutex::default(),
                ended: Mutex::default(),
                recording: Mutex::default(),
                adopted: AtomicBool::new(false),
                limit: AtomicUsize::new(0),
                stall_ms: AtomicU64::new(0),
                leaving: AtomicBool::new(false),
                trouble: Mutex::default(),
                legacy: Mutex::default(),
                unavailable: None,
                starter: Some(Arc::new(starter)),
                orchestration,
                agent_meta,
                adopt_seam: Mutex::default(),
            }),
        }
    }

    pub fn config(&self) -> &HostConfig {
        &self.inner.config
    }

    /// Where session events go in this app (the Tauri events, the incident
    /// record). Set from every spawn and once at startup.
    pub(crate) fn set_events(&self, events: Arc<dyn SessionEvents>) {
        *lock(&self.inner.events) = Some(events);
    }

    /// How a task run whose observer died with an earlier app is observed.
    pub(crate) fn set_adopter(&self, adopter: Adopter) {
        *lock(&self.inner.adopter) = Some(adopter);
    }

    /// What is wrong with the host, if anything: version skew, a host that
    /// would not start. Empty when nothing is known to be wrong.
    pub fn trouble(&self) -> Vec<String> {
        lock(&self.inner.trouble).clone()
    }

    /// Hosts of another protocol that still hold sessions, as the last
    /// connection found them: each with its sessions when they could be
    /// listed, or why they could not. Empty before a connection has probed and
    /// when no such host exists. An idle other-protocol host is not here: it is
    /// asked to exit.
    pub fn legacy_hosts(&self) -> Vec<super::legacy::LegacyHostReport> {
        lock(&self.inner.legacy).clone()
    }

    /// `legacy_hosts()` asked again: every recorded host is re-inspected, so a
    /// session stopped since the last probe is no longer listed. A host that
    /// exited with its last session leaves the record (`after_rescan`). The
    /// sockets are asked without the record locked.
    pub fn legacy_rescan(&self) -> Vec<super::legacy::LegacyHostReport> {
        let before = self.legacy_hosts();
        let after: Vec<_> = before
            .into_iter()
            .filter_map(|report| {
                let dir = report.socket.parent().unwrap_or(&self.inner.config.dir);
                let status = report
                    .status
                    .after_rescan(super::legacy::inspect(dir, report.protocol))?;
                Some(super::legacy::LegacyHostReport { status, ..report })
            })
            .collect();
        *lock(&self.inner.legacy) = after.clone();
        after
    }

    fn legacy_dirs_for(&self, protocol: u32) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        for report in lock(&self.inner.legacy)
            .iter()
            .filter(|report| report.protocol == protocol)
        {
            if let Some(parent) = report.socket.parent() {
                let path = parent.to_path_buf();
                if !dirs.contains(&path) {
                    dirs.push(path);
                }
            }
        }
        if dirs.is_empty() {
            dirs.push(self.inner.config.dir.clone());
        }
        dirs
    }

    /// Stops `session` on the host of the earlier `protocol`, then drops the
    /// connection (so that host's own app can return). Opens its own
    /// connection: it does not touch this app's host connection.
    pub fn legacy_kill(
        &self,
        protocol: u32,
        session: &str,
    ) -> Result<(), super::legacy::LegacyError> {
        let dirs = self.legacy_dirs_for(protocol);
        let mut last_err = None;
        for dir in dirs {
            match super::legacy::LegacyHost::connect(&dir, protocol)
                .and_then(|mut host| host.kill(session))
            {
                Ok(()) => return Ok(()),
                Err(
                    err @ (super::legacy::LegacyError::Host(_)
                    | super::legacy::LegacyError::Unreachable(_)),
                ) => {
                    last_err = Some(err);
                }
                Err(err) => return Err(err),
            }
        }
        Err(last_err.unwrap_or_else(|| {
            super::legacy::LegacyError::Unreachable("no matching legacy host directory".into())
        }))
    }

    /// The newest `max_bytes` of `session`'s saved output on the host of the
    /// earlier `protocol`, read-only.
    pub fn legacy_transcript(
        &self,
        protocol: u32,
        session: &str,
        max_bytes: usize,
        redact: bool,
    ) -> Result<crate::terminal::TranscriptRead, super::legacy::LegacyError> {
        let dirs = self.legacy_dirs_for(protocol);
        let mut last_err = None;
        for dir in dirs {
            match super::legacy::LegacyHost::connect(&dir, protocol)
                .and_then(|mut host| host.transcript_tail(session, max_bytes, redact))
            {
                Ok(read) => return Ok(read),
                Err(
                    err @ (super::legacy::LegacyError::Host(_)
                    | super::legacy::LegacyError::Unreachable(_)),
                ) => {
                    last_err = Some(err);
                }
                Err(err) => return Err(err),
            }
        }
        Err(last_err.unwrap_or_else(|| {
            super::legacy::LegacyError::Unreachable("no matching legacy host directory".into())
        }))
    }

    /// Connects (starting the host if nothing answers), adopts what it holds
    /// and records what ended while this app was away.
    pub fn connect(&self) -> Result<(), String> {
        self.inner.ensure_connected().map(|_| ())
    }

    /// The app is quitting and leaving every session running: the connection
    /// closes, the host detaches every view and keeps every process.
    pub fn disconnect(&self) {
        self.inner.leaving.store(true, Ordering::Release);
        let conn = {
            let mut current = lock(&self.inner.conn);
            lock(&self.inner.vouched).revoke();
            current.take()
        };
        if let Some(conn) = conn {
            conn.close();
        }
        self.inner.close_all_session_data();
    }

    fn conn(&self) -> Result<Arc<Connection>, String> {
        self.inner.ensure_connected()
    }

    fn call<T: DeserializeOwned>(&self, request: Request, within: Duration) -> Result<T, String> {
        let value = self.conn()?.call(request, &[], within)?;
        serde_json::from_value(value)
            .map_err(|e| format!("The terminal host answered in a form this app cannot read: {e}"))
    }

    pub(crate) fn spawn(
        &self,
        events: Arc<dyn SessionEvents>,
        request: SpawnRequest,
        output: OutputSink,
        observer: Option<Arc<dyn SessionObserver>>,
    ) -> Result<super::super::Started, String> {
        self.set_events(events);
        let conn = self.conn()?;
        let session = request.session_id.clone();
        // The run's claim names the session before the process exists, as it
        // does in-process.
        if let Some(observer) = &observer {
            observer.before_spawn(&session)?;
        }
        // Before the request: output, and even the exit of a program that
        // ends at once, can arrive before the reply.
        lock(&self.inner.proxies).insert(
            session.clone(),
            Proxy::new(output, observer.clone(), request.run_id.clone(), true, true),
        );
        lock(&self.inner.vouched)
            .starting
            .insert(session.clone(), Instant::now());
        let reply = conn
            .call_with_fd(Request::Spawn { request }, &[], SPAWN_DEADLINE)
            .and_then(|(value, fd)| {
                let parsed = serde_json::from_value::<SpawnReply>(value).map_err(|e| {
                    format!("The terminal host answered in a form this app cannot read: {e}")
                })?;
                Ok((parsed, fd))
            });
        let (reply, data_stream) = match reply {
            Ok(reply) => reply,
            Err(error) => {
                lock(&self.inner.vouched).starting.remove(&session);
                let proxy = lock(&self.inner.proxies).remove(&session);
                if let Some(observer) = &observer {
                    observer.spawn_failed(&session, &error);
                }
                // A process that started after all (the answer was lost) still
                // reports its exit; with no proxy it is filed by its run.
                if let Some(ended) = proxy.and_then(|mut p| p.deferred_exit.take()) {
                    self.inner.record_exit(ended);
                }
                return Err(error);
            }
        };
        if let Some(stream) = data_stream {
            if let Err(error) = self.inner.bind_session_data(&session, stream) {
                log::warn!(target: "terminal", "could not bind session data socket for '{session}': {error}");
            }
        }
        let process = match (reply.process, reply.process_error) {
            (Some(process), _) => Ok(process),
            (None, error) => Err(error.unwrap_or_else(|| "PTY did not report a process ID".into())),
        };
        let start_error = observer
            .as_ref()
            .and_then(|observer| observer.started(&session, process.clone()).err());
        {
            // The host has confirmed the session, unless its exit has been
            // reported: that one is not held. Before the proxy stops being
            // `starting`, so an adoption that reads the proxies meanwhile
            // already finds it in `late`.
            let mut vouched = lock(&self.inner.vouched);
            vouched.starting.remove(&session);
            if !vouched.exited.contains(&session) {
                vouched.held.insert(session.clone());
                if vouched.adopting {
                    vouched.late.insert(session.clone());
                }
            }
        }
        // Started: an exit that overtook the reply is recorded now.
        let deferred = {
            let mut proxies = lock(&self.inner.proxies);
            proxies.get_mut(&session).and_then(|proxy| {
                proxy.starting = false;
                proxy.deferred_exit.take()
            })
        };
        if let Some(ended) = deferred {
            self.inner.record_exit(ended);
        } else if let Some(error) = start_error.as_ref() {
            if let Err(close) = self.kill(&session) {
                log::error!(target: "terminal", "could not stop a task session after bookkeeping failure: {close}");
            }
            log::warn!(target: "terminal", "a task session was stopped: its start could not be recorded: {error}");
        }
        if let Some(error) = start_error {
            return Err(format!("Task process bookkeeping failed; the child was asked to stop. Inspect the run before another attempt: {error}"));
        }
        Ok(super::super::Started {
            spawned: reply.spawned,
            process,
        })
    }

    /// Types `bytes` into `session`, answered once the host's lane has
    /// delivered them. Called on the session's input lane.
    pub fn write_blocking(&self, session: &str, bytes: &[u8]) -> Result<(), String> {
        self.write_blocking_with_origin(session, bytes, crate::terminal::InputOrigin::Human)
    }

    pub(crate) fn write_blocking_with_origin(
        &self,
        session: &str,
        bytes: &[u8],
        origin: crate::terminal::InputOrigin,
    ) -> Result<(), String> {
        let data = self.inner.session_data(session)?;
        data.call(SessionRequest::Write, bytes, CALL_DEADLINE)
            .map(|_| ())?;
        // Every keystroke into a hosted session passes here; only human
        // keystrokes dismiss standing dialogs or latch a human draft.
        self.inner
            .orchestration
            .note_input_with_origin(session, bytes, origin);
        Ok(())
    }

    /// Resizes `session`'s PTY and keeps the app's headless `vt100` parser in sync.
    pub fn resize_blocking(&self, session: &str, rows: u16, cols: u16) -> Result<(), String> {
        let data = self.inner.session_data(session)?;
        data.call(SessionRequest::Resize { rows, cols }, &[], CALL_DEADLINE)
            .map(|_| ())?;
        self.inner.orchestration.resize(session, rows, cols);
        Ok(())
    }

    /// Repays credit for output the view has painted, and says when the
    /// window refused it.
    pub fn ack(&self, session: &str, bytes: usize) -> Result<(), String> {
        // An acknowledgement after the session detached or connection went is
        // for a window the host has already reset; there is nothing left to
        // repay.
        let Some(data) = lock(&self.inner.proxies)
            .get(session)
            .and_then(|p| p.data.clone())
            .filter(|d| !d.is_closed())
        else {
            return Ok(());
        };
        match data.call(SessionRequest::Ack { bytes }, &[], CALL_DEADLINE) {
            Ok(_) => Ok(()),
            // If the session's data socket closed while this ack was in flight
            // (e.g., the process exited right after emitting its final output),
            // there is no window left to repay.
            Err(_) if data.is_closed() => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// `HostClient::ack` sent without waiting for the host's answer: the
    /// price of the one-way form, for `terminal/tests/ack_cost.rs` to read.
    #[cfg(test)]
    pub(in crate::terminal) fn ack_one_way(
        &self,
        session: &str,
        bytes: usize,
    ) -> Result<(), String> {
        let Some(data) = lock(&self.inner.proxies)
            .get(session)
            .and_then(|p| p.data.clone())
            .filter(|d| !d.is_closed())
        else {
            return Ok(());
        };
        match data.send(SessionRequest::Ack { bytes }, &[]) {
            Ok(()) => Ok(()),
            Err(_) if data.is_closed() => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// The lane that carries `session`'s keystrokes.
    pub(crate) fn input_lane(&self, session: &str) -> Result<Executor, String> {
        lock(&self.inner.proxies)
            .get(session)
            .map(|p| p.input.clone())
            .ok_or_else(|| format!("Terminal session '{session}' not found"))
    }

    /// The lane that carries `session`'s resizes.
    pub(crate) fn geometry_lane(&self, session: &str) -> Result<Executor, String> {
        lock(&self.inner.proxies)
            .get(session)
            .map(|p| p.geometry.clone())
            .ok_or_else(|| format!("Terminal session '{session}' not found"))
    }

    /// Threads alive on this app's lanes for the sessions it knows.
    pub fn lane_threads(&self) -> usize {
        lock(&self.inner.proxies)
            .values()
            .map(|p| p.input.workers() + p.geometry.workers())
            .sum()
    }

    /// The host process's id, once connected. For tests that measure what
    /// the process holding the PTYs gives back.
    pub fn host_pid(&self) -> Option<u32> {
        self.inner
            .current()
            .map(|conn| conn.host_pid.load(Ordering::Acquire))
            .filter(|pid| *pid > 0)
    }

    pub fn list(&self) -> Result<Vec<TerminalListing>, String> {
        self.call(Request::List, CALL_DEADLINE)
    }

    /// The newest `max_bytes` of `session`'s saved output, from the host's
    /// disk: a live session's, a finished one's, or one a host that has since
    /// restarted wrote. Read-only; it never attaches. The wait is the call
    /// deadline, which covers the host finishing the writes it had queued.
    pub fn transcript(
        &self,
        session: &str,
        max_bytes: usize,
        redact: bool,
        run_id: Option<&str>,
    ) -> Result<crate::terminal::TranscriptRead, String> {
        self.call(
            Request::Transcript {
                session: session.to_owned(),
                max_bytes,
                redact,
                run_id: run_id.map(str::to_owned),
            },
            CALL_DEADLINE,
        )
    }

    pub fn context(&self, session: &str) -> Result<TerminalContext, String> {
        self.call(
            Request::Context {
                session: session.to_owned(),
            },
            CALL_DEADLINE,
        )
    }

    /// Lightweight foreground process probe (avoids full-host PID scans),
    /// falling back to `Request::Context` on an older host process.
    pub(crate) fn foreground_fast(
        &self,
        session: &str,
    ) -> Result<crate::terminal::ForegroundFast, String> {
        match self.call::<crate::terminal::ForegroundFast>(
            Request::Foreground {
                session: session.to_owned(),
            },
            CALL_DEADLINE,
        ) {
            Ok(fast) => Ok(fast),
            Err(_) => {
                let ctx = self.context(session)?;
                Ok(crate::terminal::ForegroundFast {
                    process: ctx.process,
                    busy: ctx.busy,
                })
            }
        }
    }

    /// Whether a view in this app is currently attached to `session` (so live
    /// `HostFrame::Output` bytes are already streaming into `orchestration`).
    pub fn is_attached(&self, session: &str) -> bool {
        lock(&self.inner.proxies)
            .get(session)
            .is_some_and(|proxy| proxy.viewed)
    }

    /// Reads live loopback TCP `LISTEN` ports owned by `session` and its descendants.
    pub fn listening_ports(&self, session: &str) -> Result<Vec<u16>, String> {
        self.call(
            Request::ListeningPorts {
                session: session.to_owned(),
            },
            CALL_DEADLINE,
        )
    }

    /// Reads `session`'s authoritative OSC 7 / 133 / 7501 + loopback telemetry
    /// from `gitpulse-ptyd`'s `SessionWatcher`.
    pub fn telemetry(
        &self,
        session: &str,
    ) -> Result<Option<crate::terminal::SessionTelemetry>, String> {
        self.call(
            Request::Telemetry {
                session: session.to_owned(),
            },
            CALL_DEADLINE,
        )
    }

    /// Best-effort mirror of `SessionStart` metadata into `gitpulse-ptyd` so an
    /// app restart adopts `conversation_id` and `artifact_dir` intact.
    pub fn set_agent_meta(&self, session: &str, meta: crate::terminal::AgentSessionMeta) {
        if let Some(conn) = self.inner.current() {
            let _ = conn.send(
                Request::SetAgentMeta {
                    session: session.to_owned(),
                    meta,
                },
                &[],
                None,
            );
        }
    }

    pub fn detach(&self, session: &str) -> Result<bool, String> {
        let old_data = lock(&self.inner.proxies)
            .get_mut(session)
            .and_then(|proxy| {
                proxy.viewed = false;
                proxy.data.take()
            });
        if let Some(data) = old_data {
            data.close();
        }
        self.call(
            Request::Detach {
                session: session.to_owned(),
            },
            CALL_DEADLINE,
        )
    }

    pub fn detach_all(&self) -> Result<usize, String> {
        let old_data: Vec<_> = lock(&self.inner.proxies)
            .values_mut()
            .filter_map(|proxy| {
                proxy.viewed = false;
                proxy.data.take()
            })
            .collect();
        for data in old_data {
            data.close();
        }
        if !self.inner.is_live_or_socket_present() {
            return Ok(0);
        }
        self.call(Request::DetachAll, CALL_DEADLINE)
    }

    /// Hands a detached session to `output`. The ring's replay is the first
    /// thing the host sends it on its dedicated data socket, so the slot is
    /// switched before the request and this waits for `ReplayDone`.
    pub fn attach(
        &self,
        session: &str,
        rows: u16,
        cols: u16,
        output: OutputSink,
    ) -> Result<TerminalSpawned, String> {
        let conn = self.conn()?;
        let slot = {
            let mut proxies = lock(&self.inner.proxies);
            let proxy = proxies
                .get_mut(session)
                .ok_or_else(|| format!("Terminal session '{session}' has ended"))?;
            if proxy.viewed {
                return Err("This terminal is already shown in a tab.".into());
            }
            proxy.viewed = true;
            proxy.output.clone()
        };
        let previous = slot.current();
        slot.replace(output);
        self.inner
            .orchestration
            .reset_parser_for_attach_replay(session, rows, cols);
        let attached = conn
            .call_with_fd(
                Request::Attach {
                    session: session.to_owned(),
                    rows,
                    cols,
                },
                &[],
                CALL_DEADLINE,
            )
            .and_then(|(value, fd)| {
                let spawned =
                    serde_json::from_value::<TerminalSpawned>(value).map_err(|e| e.to_string())?;
                let stream = fd.ok_or_else(|| {
                    "The terminal host did not provide a session data socket.".to_string()
                })?;
                let data = self.inner.bind_session_data(session, stream)?;
                data.wait_replay_done(CALL_DEADLINE)?;
                Ok(spawned)
            });
        if attached.is_err() {
            slot.replace(previous);
            let old = lock(&self.inner.proxies)
                .get_mut(session)
                .and_then(|proxy| {
                    proxy.viewed = false;
                    proxy.data.take()
                });
            if let Some(data) = old {
                data.close();
            }
            self.inner
                .orchestration
                .mark_needs_transcript_refresh(session);
        }
        attached
    }

    pub fn attach_tracked(
        &self,
        run_id: &str,
        rows: u16,
        cols: u16,
        output: OutputSink,
    ) -> Option<TerminalSpawned> {
        let conn = self.conn().ok()?;
        let (session, slot) = {
            let mut proxies = lock(&self.inner.proxies);
            let (id, proxy) = proxies
                .iter_mut()
                .find(|(_, p)| p.run_id.as_deref() == Some(run_id) && !p.starting)?;
            proxy.viewed = true;
            (id.clone(), proxy.output.clone())
        };
        let previous = slot.current();
        slot.replace(output);
        self.inner
            .orchestration
            .reset_parser_for_attach_replay(&session, rows, cols);
        let attached = conn
            .call_with_fd(
                Request::AttachTracked {
                    run_id: run_id.to_owned(),
                    rows,
                    cols,
                },
                &[],
                CALL_DEADLINE,
            )
            .and_then(|(value, fd)| {
                let parsed = serde_json::from_value::<Option<TerminalSpawned>>(value)
                    .map_err(|e| e.to_string())?;
                Ok((parsed, fd))
            });
        match attached {
            Ok((Some(spawned), Some(stream))) if spawned.id == session => {
                match self
                    .inner
                    .bind_session_data(&session, stream)
                    .and_then(|data| data.wait_replay_done(CALL_DEADLINE))
                {
                    Ok(()) => Some(spawned),
                    Err(error) => {
                        slot.replace(previous);
                        let old = lock(&self.inner.proxies)
                            .get_mut(&session)
                            .and_then(|proxy| {
                                proxy.viewed = false;
                                proxy.data.take()
                            });
                        if let Some(data) = old {
                            data.close();
                        }
                        log::warn!(target: "terminal", "a task terminal data stream could not be attached: {error}");
                        None
                    }
                }
            }
            Ok((other, _)) => {
                slot.replace(previous);
                if let Some(proxy) = lock(&self.inner.proxies).get_mut(&session) {
                    proxy.viewed = false;
                }
                other
            }
            Err(error) => {
                slot.replace(previous);
                if let Some(proxy) = lock(&self.inner.proxies).get_mut(&session) {
                    proxy.viewed = false;
                }
                log::warn!(target: "terminal", "a task terminal could not be taken over: {error}");
                None
            }
        }
    }

    /// Closes a session and waits until its exit has been recorded here, as
    /// the in-process close waits for its reader.
    pub fn kill(&self, session: &str) -> Result<(), String> {
        self.call::<serde_json::Value>(
            Request::Kill {
                session: session.to_owned(),
            },
            KILL_DEADLINE,
        )?;
        self.inner
            .wait_until(EXIT_RECORD_DEADLINE, |proxies| {
                !proxies.contains_key(session)
            })
            .then_some(())
            .ok_or_else(|| "Terminal process has not finished cleanup; retry Close".into())
    }

    /// Stops every session the host holds and waits for their exits.
    pub fn stop_all(&self) -> Result<(), String> {
        if !self.inner.is_live_or_socket_present() {
            return Ok(());
        }
        self.call::<serde_json::Value>(Request::StopAll, STOP_ALL_DEADLINE)?;
        if self
            .inner
            .wait_until(EXIT_RECORD_DEADLINE, HashMap::is_empty)
        {
            Ok(())
        } else {
            let left = lock(&self.inner.proxies).len();
            Err(format!(
                "{left} terminal processes have not finished cleanup"
            ))
        }
    }

    /// Whether a session of `run_id` is held. Answered "held" until the host
    /// has been asked: a run is never released on a list that was not read.
    pub fn tracks_run(&self, run_id: &str) -> bool {
        if !self.inner.adopted.load(Ordering::Acquire) {
            return true;
        }
        lock(&self.inner.proxies)
            .values()
            .any(|p| p.run_id.as_deref() == Some(run_id))
    }

    /// Whether the host holds `session`, as far as this app can say without
    /// asking it: a session the host listed on the connection that is open
    /// now (one still ending counts), or one this app spawned and the host has
    /// confirmed, or one whose spawn is still unanswered after less than
    /// `STARTING_GRACE`; and not one whose exit has been reported since.
    /// `None` when that cannot be said: before the first list, while the
    /// connection is down or after the reconnects gave up, and once the app has
    /// let the host go. It sends no request, reconnects nothing and starts no
    /// host, and takes only a short lock that no I/O is done under, so it never
    /// waits on a host that is slow or gone. It lags the host only by an `Exit`
    /// frame not yet read.
    pub fn holds_session(&self, session: &str) -> Option<bool> {
        self.holds_session_at(session, Instant::now())
    }

    fn holds_session_at(&self, session: &str, now: Instant) -> Option<bool> {
        let vouched = lock(&self.inner.vouched);
        if !vouched.live {
            return None;
        }
        Some(
            vouched.held.contains(session)
                || vouched
                    .starting
                    .get(session)
                    .is_some_and(|since| now.saturating_duration_since(*since) < STARTING_GRACE),
        )
    }

    pub fn set_background(&self, sessions: &[String]) {
        if let Some(conn) = self.inner.current() {
            if let Err(error) = conn.send(
                Request::Background {
                    sessions: sessions.to_vec(),
                },
                &[],
                None,
            ) {
                log::warn!(target: "terminal", "hidden tabs were not reported to the terminal host: {error}");
            }
        }
    }

    pub fn set_limit(&self, limit: usize) {
        self.inner.limit.store(limit, Ordering::Release);
        if let Some(conn) = self.inner.current() {
            let _ = conn.send(Request::Limit { limit }, &[], None);
        }
    }

    pub fn set_stall(&self, stall: Duration) {
        let ms = stall.as_millis() as u64;
        self.inner.stall_ms.store(ms, Ordering::Release);
        if let Some(conn) = self.inner.current() {
            let _ = conn.send(Request::Stall { ms }, &[], None);
        }
    }

    pub fn wakeups(&self, session: &str) -> Result<Option<u64>, String> {
        self.call(
            Request::Wakeups {
                session: session.to_owned(),
            },
            CALL_DEADLINE,
        )
    }

    pub fn size(&self, session: &str) -> Result<(u16, u16), String> {
        self.call(
            Request::Size {
                session: session.to_owned(),
            },
            CALL_DEADLINE,
        )
    }

    pub fn hold(&self, session: &str) -> Result<MasterHold, String> {
        self.call::<serde_json::Value>(
            Request::Hold {
                session: session.to_owned(),
            },
            CALL_DEADLINE,
        )?;
        Ok(MasterHold::remote(self.clone(), session.to_owned()))
    }

    pub(crate) fn release(&self, session: &str) {
        if let Err(error) = self.call::<serde_json::Value>(
            Request::Release {
                session: session.to_owned(),
            },
            CALL_DEADLINE,
        ) {
            log::warn!(target: "terminal", "a held terminal master was not released: {error}");
        }
    }

    /// Sessions this app holds a proxy for.
    pub fn known_sessions(&self) -> usize {
        lock(&self.inner.proxies).len()
    }
}

/// The last handle is gone: the connection closes, so the host detaches every
/// view and, holding no session and no app, can exit.
impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(conn) = lock(&self.conn).take() {
            conn.close();
        }
        self.close_all_session_data();
    }
}

impl Inner {
    fn current(&self) -> Option<Arc<Connection>> {
        lock(&self.conn).clone().filter(|c| !c.is_closed())
    }

    fn session_data(&self, session: &str) -> Result<Arc<SessionDataClient>, String> {
        let proxies = lock(&self.proxies);
        let proxy = proxies
            .get(session)
            .ok_or_else(|| format!("Terminal session '{session}' not found"))?;
        proxy
            .data
            .clone()
            .filter(|d| !d.is_closed())
            .ok_or_else(|| format!("Terminal session '{session}' is not attached"))
    }

    fn bind_session_data(
        self: &Arc<Self>,
        session: &str,
        stream: UnixStream,
    ) -> Result<Arc<SessionDataClient>, String> {
        let (output, failing, end_sent) = {
            let proxies = lock(&self.proxies);
            let proxy = proxies
                .get(session)
                .ok_or_else(|| format!("Terminal session '{session}' has ended"))?;
            (
                proxy.output.clone(),
                proxy.failing.clone(),
                proxy.end_sent.clone(),
            )
        };
        let data = SessionDataClient::start(
            Arc::downgrade(self),
            session.to_owned(),
            stream,
            output,
            failing,
            end_sent,
        )?;
        let replaced = {
            let mut proxies = lock(&self.proxies);
            if let Some(proxy) = proxies.get_mut(session) {
                proxy.data.replace(data.clone())
            } else {
                drop(proxies);
                data.close();
                return Err(format!("Terminal session '{session}' has ended"));
            }
        };
        if let Some(old) = replaced {
            old.close();
        }
        Ok(data)
    }

    fn close_all_session_data(&self) {
        let all: Vec<_> = lock(&self.proxies)
            .values_mut()
            .filter_map(|p| p.data.take())
            .collect();
        for data in all {
            data.close();
        }
    }

    /// Called when one session's dedicated data socket closes unexpectedly
    /// (e.g., host-side `WRITE_DEADLINE` stall detach). Detaches only that
    /// session while leaving the control socket and sibling sessions untouched.
    fn session_data_lost(&self, data: &Arc<SessionDataClient>) {
        let mut proxies = lock(&self.proxies);
        if let Some(proxy) = proxies.get_mut(&data.session) {
            if proxy
                .data
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, data))
            {
                proxy.data = None;
                proxy.viewed = false;
            }
        }
    }

    fn events(&self) -> Option<Arc<dyn SessionEvents>> {
        lock(&self.events).clone()
    }

    /// Runs the test's hook, if one is set, holding no lock.
    #[cfg(test)]
    fn adopt_seam(&self) {
        let seam = lock(&self.adopt_seam).take();
        if let Some(seam) = seam {
            seam();
        }
    }

    fn adopt_observer(&self, run_id: &str) -> Option<Arc<dyn SessionObserver>> {
        let adopter = lock(&self.adopter).clone()?;
        adopter(run_id)
    }

    fn note_trouble(&self, trouble: String) {
        log::warn!(target: "terminal", "{trouble}");
        let mut list = lock(&self.trouble);
        if !list.contains(&trouble) {
            list.push(trouble);
            if list.len() > 8 {
                list.remove(0);
            }
        }
    }

    /// Waits until `done` holds of the proxies, or `within` passes.
    fn wait_until(&self, within: Duration, done: impl Fn(&HashMap<String, Proxy>) -> bool) -> bool {
        let deadline = Instant::now() + within;
        loop {
            if done(&lock(&self.proxies)) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn ensure_connected(self: &Arc<Self>) -> Result<Arc<Connection>, String> {
        self.connect(true)
    }

    /// `retry`: a listing that fails is tried again in the background (see
    /// `retry_adoption`). The attempts that are themselves such a retry, or a
    /// reconnect, pass false and are their own loop.
    fn is_live_or_socket_present(&self) -> bool {
        self.unavailable.is_none()
            && !self.leaving.load(Ordering::Acquire)
            && (self.current().is_some()
                || self.config.dir.join(super::socket_name(PROTOCOL)).exists())
    }

    fn connect(self: &Arc<Self>, retry: bool) -> Result<Arc<Connection>, String> {
        if let Some(reason) = &self.unavailable {
            return Err(reason.clone());
        }
        if let Some(conn) = self.current() {
            return Ok(conn);
        }
        if self.leaving.load(Ordering::Acquire) {
            return Err(QUIT.into());
        }
        let _connecting = lock(&self.connecting);
        if let Some(conn) = self.current() {
            return Ok(conn);
        }
        let socket = self.config.dir.join(super::socket_name(PROTOCOL));
        let stream = match UnixStream::connect(&socket) {
            Ok(stream) => stream,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                self.start_host()
                    .inspect_err(|trouble| self.note_trouble(trouble.clone()))?;
                self.wait_for_socket(&socket)?
            }
            Err(error) => {
                let trouble = format!(
                    "The terminal host at {} could not be reached: {error}",
                    socket.display()
                );
                self.note_trouble(trouble.clone());
                return Err(trouble);
            }
        };
        let (mut conn, hello) = self.open_with_hello(stream)?;
        // On a same-protocol app upgrade, an idle host from an older build is
        // retired and replaced immediately so patched daemon binaries take
        // effect without waiting for a reboot; one holding live sessions stays
        // up so no terminal is killed, and surfaces a non-fatal notice.
        if hello.build != crate::updates::CURRENT_VERSION {
            if hello.sessions == 0 {
                let stale_build = hello.build.clone();
                let stale_pid = hello.pid;
                conn.close();
                if try_retire_idle_socket(&socket) {
                    wait_for_socket_gone(&socket);
                    log::info!(
                        target: "terminal",
                        "retired idle terminal host build {stale_build} (pid {stale_pid}) to start {}",
                        crate::updates::CURRENT_VERSION
                    );
                    self.start_host()
                        .inspect_err(|trouble| self.note_trouble(trouble.clone()))?;
                    let fresh_stream = self.wait_for_socket(&socket)?;
                    conn = self.open_with_hello(fresh_stream)?.0;
                } else {
                    // Could not retire (e.g. a session started meanwhile, or the
                    // idle host exited on its own between close and retire).
                    match UnixStream::connect(&socket) {
                        Ok(retry_stream) => {
                            conn = self.open_with_hello(retry_stream)?.0;
                        }
                        Err(error)
                            if matches!(
                                error.kind(),
                                std::io::ErrorKind::NotFound
                                    | std::io::ErrorKind::ConnectionRefused
                            ) =>
                        {
                            self.start_host()
                                .inspect_err(|trouble| self.note_trouble(trouble.clone()))?;
                            let fresh_stream = self.wait_for_socket(&socket)?;
                            conn = self.open_with_hello(fresh_stream)?.0;
                        }
                        Err(error) => {
                            let trouble = format!(
                                "The terminal host at {} could not be reached: {error}",
                                socket.display()
                            );
                            self.note_trouble(trouble.clone());
                            return Err(trouble);
                        }
                    }
                }
            } else {
                self.note_trouble(format!(
                    "The terminal host from Waylode {} (pid {}) is still running {} active session(s); this app is {}. It will refresh once those sessions end.",
                    hello.build,
                    hello.pid,
                    hello.sessions,
                    crate::updates::CURRENT_VERSION
                ));
            }
        }
        {
            // Under the lock `disconnect` takes: a quit that came while this
            // was connecting either is seen here or finds this connection.
            let mut current = lock(&self.conn);
            if self.leaving.load(Ordering::Acquire) {
                drop(current);
                conn.close();
                return Err(QUIT.into());
            }
            // Nothing is vouched for on a connection that has not listed,
            // whatever an earlier one listed: its loss may not have been seen.
            lock(&self.vouched).revoke();
            *current = Some(conn.clone());
        }
        let limit = self.limit.load(Ordering::Acquire);
        if limit > 0 {
            let _ = conn.send(Request::Limit { limit }, &[], None);
        }
        let ms = self.stall_ms.load(Ordering::Acquire);
        if ms > 0 {
            let _ = conn.send(Request::Stall { ms }, &[], None);
        }
        if let Err(error) = self.adopt(&conn) {
            let trouble = format!("The terminal host's sessions could not be listed: {error}");
            self.note_trouble(trouble.clone());
            // A listing that was never read leaves nothing to vouch for, and a
            // connection kept would be reused without ever listing again.
            if !lock(&self.vouched).live {
                self.drop_connection(&conn);
                if retry && !self.leaving.load(Ordering::Acquire) {
                    self.retry_adoption();
                }
            }
            return Err(trouble);
        }
        self.probe_other_protocols();
        if let Some(events) = self.events() {
            events.host_adopted();
        }
        Ok(conn)
    }

    /// Opens a connection on `stream`: its reader, its deadline sweeper, and
    /// the introduction. A host that answers the hello as retiring (another
    /// app was granted its `Retire` between this app's accept and its hello)
    /// is on its way out: this waits, bounded, for its socket to go, starts
    /// another host and introduces itself there once, without recording
    /// trouble for a refusal that was never about this app.
    fn open_with_hello(
        self: &Arc<Self>,
        stream: UnixStream,
    ) -> Result<(Arc<Connection>, Hello), String> {
        let result = match self.hello_on(stream) {
            Err(HelloFailure::Retiring) => {
                let socket = self.config.dir.join(super::socket_name(PROTOCOL));
                wait_for_socket_gone(&socket);
                self.start_host()
                    .inspect_err(|trouble| self.note_trouble(trouble.clone()))?;
                let fresh = self.wait_for_socket(&socket)?;
                self.hello_on(fresh)
            }
            other => other,
        };
        result.map_err(|failure| {
            let trouble = failure.into_trouble();
            self.note_trouble(trouble.clone());
            trouble
        })
    }

    /// One attempt at [`Self::open_with_hello`]: no trouble is recorded here.
    fn hello_on(
        self: &Arc<Self>,
        stream: UnixStream,
    ) -> Result<(Arc<Connection>, Hello), HelloFailure> {
        stream
            .set_write_timeout(Some(super::server::WRITE_DEADLINE))
            .map_err(|e| HelloFailure::Trouble(e.to_string()))?;
        let conn = Connection::over(&stream).map_err(HelloFailure::Trouble)?;
        let reader = {
            let (inner, conn) = (Arc::downgrade(self), conn.clone());
            crate::supervisor::spawn_one_of_many(
                "terminal-host-reader",
                "terminal host reader",
                move || read_loop(inner, conn, stream),
            )
        };
        if let Err(error) = reader {
            conn.close();
            return Err(HelloFailure::Trouble(format!(
                "The terminal host connection could not start: {error}"
            )));
        }
        {
            let sweeping = conn.clone();
            let swept = crate::supervisor::spawn_one_of_many(
                "terminal-host-sweep",
                "terminal host deadlines",
                move || sweeping.sweep_until_closed(),
            );
            if let Err(error) = swept {
                conn.close();
                return Err(HelloFailure::Trouble(format!(
                    "The terminal host connection could not start: {error}"
                )));
            }
        }
        let hello = conn
            .call(
                Request::Hello {
                    protocol: PROTOCOL,
                    build: crate::updates::CURRENT_VERSION.to_owned(),
                },
                &[],
                CALL_DEADLINE,
            )
            .and_then(|value| serde_json::from_value::<Hello>(value).map_err(|e| e.to_string()));
        let hello = match hello {
            Ok(hello) => hello,
            Err(error) => {
                conn.close();
                return Err(if error == super::server::RETIRING {
                    HelloFailure::Retiring
                } else {
                    HelloFailure::Trouble(format!("The terminal host refused this app: {error}"))
                });
            }
        };
        if hello.protocol != PROTOCOL {
            conn.close();
            let trouble = format!(
                "The terminal host (pid {}, build {}) speaks protocol {}, and this app speaks {PROTOCOL}; it was not used.",
                hello.pid, hello.build, hello.protocol
            );
            return Err(HelloFailure::Trouble(trouble));
        }
        conn.host_pid.store(hello.pid, Ordering::Release);
        if hello.build != crate::updates::CURRENT_VERSION {
            log::info!(target: "terminal", "terminal host build {} (pid {}) serves app build {}", hello.build, hello.pid, crate::updates::CURRENT_VERSION);
        }
        Ok((conn, hello))
    }

    /// Every session the host holds gets a proxy; every exit recorded while
    /// this app was away is recorded now; a proxy whose session the host no
    /// longer holds, and that no receipt accounts for, is ended.
    fn adopt(self: &Arc<Self>, conn: &Arc<Connection>) -> Result<(), String> {
        let _window = AdoptionWindow::open(self);
        let listed: Vec<TerminalListing> =
            serde_json::from_value(conn.call(Request::List, &[], CALL_DEADLINE)?)
                .map_err(|e| e.to_string())?;
        let exited = self.publish_listing(conn, &listed)?;
        let reattach: Vec<String> = {
            let mut proxies = lock(&self.proxies);
            let mut reattach = Vec::new();
            for listing in &listed {
                match proxies.get_mut(&listing.id) {
                    // A view here still shows it: the connection was lost and
                    // the host detached it. It is taken over again below.
                    Some(proxy) if proxy.viewed && listing.detached && !listing.ending => {
                        proxy.viewed = false;
                        reattach.push(listing.id.clone());
                    }
                    Some(_) => {}
                    // Its exit was reported after the listing was taken.
                    None if exited.contains(&listing.id) => {}
                    None => {
                        let observer = listing
                            .run_id
                            .as_deref()
                            .and_then(|run| self.adopt_observer(run));
                        proxies.insert(
                            listing.id.clone(),
                            Proxy::new(nowhere(), observer, listing.run_id.clone(), false, false),
                        );
                    }
                }
            }
            reattach
        };
        self.adopted.store(true, Ordering::Release);
        if !listed.is_empty() {
            if let Ok(value) = conn.call(Request::OrchestrationSnapshot, &[], CALL_DEADLINE) {
                if value.is_array() {
                    if let Ok(snapshots) =
                        serde_json::from_value::<Vec<crate::terminal::HostedSessionMeta>>(value)
                    {
                        {
                            let mut meta_map = lock(&self.agent_meta);
                            for snap in &snapshots {
                                if let Some(meta) = &snap.agent_meta {
                                    meta_map.insert(snap.session_id.clone(), meta.clone());
                                }
                            }
                        }
                        self.orchestration.adopt_hosted_sessions(&snapshots);
                    }
                }
            }
        }
        let receipts: Result<Vec<WireEnded>, String> = conn
            .call(Request::Receipts, &[], CALL_DEADLINE)
            .and_then(|value| serde_json::from_value(value).map_err(|e| e.to_string()));
        // Receipts that cannot be read do not leave proxies for sessions the
        // host no longer holds: they are ended below as when none accounts for
        // them, and the call still reports the failure.
        let receipts_error = match receipts {
            Ok(receipts) => {
                if !receipts.is_empty() {
                    log::info!(target: "terminal", "{} terminal session(s) ended while this app was not connected; recording them", receipts.len());
                }
                for ended in receipts {
                    self.record_exit(ended);
                }
                None
            }
            Err(error) => Some(error),
        };
        // A proxy is ended here only if the host neither listed it nor
        // confirmed it nor reported its exit. The order of the next two reads
        // is the guard, and must not be swapped; `late` and `exited` are read
        // together, in one `vouched` critical section, after the scan.
        //
        // `spawn` runs, in this program order: (A) under `vouched`, remove
        // `starting`, and unless `exited` already holds the id, insert it in
        // `held` and, while `adopting`, in `late`; unlock; (B) under `proxies`,
        // clear `proxy.starting` and take any deferred exit; unlock; (C) record
        // that deferred exit. So a scan that sees a proxy not `starting` has
        // seen B, and through the `proxies` mutex A happens-before the later
        // `vouched` read: the id is then in `late`, or in `exited` (A skipped
        // it because the host had reported its exit, which C records), unless
        // it has since left one of them. Between A and the read `late` loses
        // an id only through `note_ended`, which puts it in `exited` first;
        // the window that clears `late` is this `adopt`'s own and stays open
        // until it returns, and `adopt` runs under the `connecting` lock, so
        // no other window clears it. `exited` loses an id only once
        // `REMEMBERED_EXITS` newer exits have pushed it out. A spawn the scan
        // saw `starting` is not a candidate, and one that began after the scan
        // has no proxy in it. Skipping `exited` ids matters beyond a spawn: an
        // exit the host reported is being recorded by its own reporter (B to C
        // above, or `record_exit` itself), and ending the proxy here would
        // announce the host's loss in place of the real status.
        // `record_exit` claims the id (`claim_exit`) before it runs, so were
        // both to run, the bookkeeping and the announcement still happen once,
        // and the later one touches neither the proxy nor the host.
        let unaccounted: Vec<String> = lock(&self.proxies)
            .iter()
            .filter(|(id, p)| !p.starting && !listed.iter().any(|l| &l.id == *id))
            .map(|(id, _)| id.clone())
            .collect();
        #[cfg(test)]
        self.adopt_seam();
        let gone: Vec<String> = {
            let vouched = lock(&self.vouched);
            unaccounted
                .into_iter()
                .filter(|id| !vouched.late.contains(id) && !vouched.exited.contains(id))
                .collect()
        };
        for id in gone {
            let run_id = lock(&self.proxies).get(&id).and_then(|p| p.run_id.clone());
            self.record_exit(WireEnded {
                payload: crate::terminal::TerminalExitPayload {
                    id,
                    exit_code: None,
                    signal: String::new(),
                    error: Some(super::receipts::HOST_ENDED.into()),
                    reaped: false,
                    ended_by_gitpulse: false,
                },
                ended_by_gitpulse: false,
                program: String::new(),
                cwd: String::new(),
                run_id,
            });
        }
        for id in reattach {
            self.reattach(conn, &id);
        }
        receipts_error.map_or(Ok(()), Err)
    }

    /// What the host just listed becomes what `holds_session` vouches for, as
    /// long as `conn` is still the open connection and the app has not let the
    /// host go: a listing read on one that has since been lost is not current.
    /// The listing was taken before any exit reported since, so those ids are
    /// left out (and returned, so no proxy is made for them), and before any
    /// spawn confirmed since, which are kept. Once the record of exits has
    /// wrapped, a reconnect vouches only for ids it already held. Done before
    /// the observers are read from the store, so the answer never waits on that.
    fn publish_listing(
        &self,
        conn: &Arc<Connection>,
        listed: &[TerminalListing],
    ) -> Result<HashSet<String>, String> {
        let current = lock(&self.conn);
        if self.leaving.load(Ordering::Acquire) {
            return Err(QUIT.into());
        }
        if !current.as_ref().is_some_and(|open| Arc::ptr_eq(open, conn)) {
            return Err(LOST.into());
        }
        let mut vouched = lock(&self.vouched);
        let strict = vouched.wrapped;
        let mut next = vouched.late.clone();
        let mut exited = HashSet::new();
        for listing in listed {
            if vouched.exited.contains(&listing.id) {
                exited.insert(listing.id.clone());
            } else if !strict || vouched.held.contains(&listing.id) {
                next.insert(listing.id.clone());
            }
        }
        vouched.held = next;
        vouched.live = true;
        Ok(exited)
    }

    /// Takes `conn` out of use if it is still the open connection, and says
    /// nothing is vouched for until a connection lists the host's sessions again.
    fn drop_connection(&self, conn: &Arc<Connection>) {
        let dropped = {
            let mut current = lock(&self.conn);
            if current.as_ref().is_some_and(|open| Arc::ptr_eq(open, conn)) {
                *current = None;
                lock(&self.vouched).revoke();
                true
            } else {
                false
            }
        };
        conn.close();
        if dropped {
            self.close_all_session_data();
        }
    }

    /// Shows a session again in the view that showed it before the connection
    /// was lost: the host replays its ring into that view over a fresh session
    /// data socket.
    fn reattach(self: &Arc<Self>, conn: &Arc<Connection>, session: &str) {
        let size = conn
            .call(
                Request::Size {
                    session: session.to_owned(),
                },
                &[],
                CALL_DEADLINE,
            )
            .and_then(|v| serde_json::from_value::<(u16, u16)>(v).map_err(|e| e.to_string()));
        let (rows, cols) = match size {
            Ok(size) => size,
            Err(error) => {
                log::warn!(target: "terminal", "a terminal could not be shown again after the host reconnected: {error}");
                return;
            }
        };
        if let Some(proxy) = lock(&self.proxies).get_mut(session) {
            proxy.viewed = true;
        }
        if let Some(events) = self.events() {
            events.loss(TerminalLossPayload {
                id: session.to_owned(),
                message: "The connection to the terminal host was lost and restored; the screen was redrawn from what it kept.".into(),
            });
        }
        self.orchestration
            .reset_parser_for_attach_replay(session, rows, cols);
        let attached = conn
            .call_with_fd(
                Request::Attach {
                    session: session.to_owned(),
                    rows,
                    cols,
                },
                &[],
                CALL_DEADLINE,
            )
            .and_then(|(_, fd)| {
                let stream = fd.ok_or_else(|| {
                    "The terminal host did not provide a session data socket.".to_string()
                })?;
                let data = self.bind_session_data(session, stream)?;
                data.wait_replay_done(CALL_DEADLINE)
            });
        if let Err(error) = attached {
            log::warn!(target: "terminal", "a terminal could not be shown again after the host reconnected: {error}");
            let old = lock(&self.proxies).get_mut(session).and_then(|proxy| {
                proxy.viewed = false;
                proxy.data.take()
            });
            if let Some(data) = old {
                data.close();
            }
        }
    }

    /// The host has said `id` ended: not held from now, however long recording
    /// it takes, and not again from a listing taken earlier. Idempotent; done
    /// on the delivery thread before the recording is handed off, so a recording
    /// that is slow or never starts cannot leave the session vouched for.
    fn note_ended(&self, id: &str) {
        let mut vouched = lock(&self.vouched);
        vouched.held.remove(id);
        vouched.late.remove(id);
        vouched.starting.remove(id);
        if !vouched.exited.iter().any(|ended| ended == id) {
            vouched.exited.push_back(id.to_owned());
            while vouched.exited.len() > REMEMBERED_EXITS {
                vouched.exited.pop_front();
                vouched.wrapped = true;
            }
        }
    }

    /// The one place `record_exit` decides who records an exit. Under the
    /// `recording` lock, with `ended` read inside it, an id is exactly one of
    /// in flight, recorded or unclaimed; the claim moves it from in flight to
    /// recorded (in that lock order) when dropped, even by a panic. In-flight
    /// ids are not part of `ended`'s bound: only recorded ones are pushed out
    /// of it, so a claim in progress is never forgotten and a late report of
    /// it is always recognised.
    fn claim_exit(&self, id: &str) -> ExitClaim<'_> {
        let mut recording = lock(&self.recording);
        if recording.contains(id) {
            return ExitClaim::Recording;
        }
        if lock(&self.ended).iter().any(|recorded| recorded == id) {
            return ExitClaim::Recorded;
        }
        recording.insert(id.to_owned());
        ExitClaim::Mine(Recording {
            inner: self,
            id: id.to_owned(),
        })
    }

    /// Records one session's exit: its run's receipt, the incident record and
    /// `terminal-exit`, then lets the host forget it. The bookkeeping runs for
    /// one report per session: the first reporter claims the id (see
    /// `claim_exit`) before it runs anything. A second report that arrives
    /// while the first is still recording returns at once, touching neither
    /// the proxy nor the host: the first reporter removes the proxy and sends
    /// the host's `Forget` itself, after its run's receipt is written, so a
    /// copy the host drops early cannot outlive an exit that was never
    /// recorded. A second report that arrives after the first is done only
    /// clears the host's copy.
    fn record_exit(&self, ended: WireEnded) {
        let id = ended.payload.id.clone();
        self.note_ended(&id);
        {
            let mut proxies = lock(&self.proxies);
            if let Some(proxy) = proxies.get_mut(&id).filter(|p| p.starting) {
                proxy.deferred_exit = Some(ended);
                return;
            }
        }
        // Wait for any in-flight final Output/End frames on this session's
        // dedicated data socket to finish delivering before emitting exit.
        let data_to_drain = lock(&self.proxies).get(&id).and_then(|p| p.data.clone());
        if let Some(data) = data_to_drain {
            data.wait_delivery_drained(EXIT_RECORD_DEADLINE);
        }
        // Taken before the claim, so the winner has them whatever a loser does
        // to the proxy afterwards.
        let (observer, slot) = {
            let proxies = lock(&self.proxies);
            let proxy = proxies.get(&id);
            (
                proxy.and_then(|p| p.observer.clone()),
                proxy
                    .filter(|p| !p.end_sent.load(Ordering::Acquire))
                    .map(|p| p.output.clone()),
            )
        };
        let (mine, _recording) = match self.claim_exit(&id) {
            ExitClaim::Recording => return,
            ExitClaim::Recorded => (false, None),
            ExitClaim::Mine(recording) => (true, Some(recording)),
        };
        if mine {
            let observer = observer.or_else(|| {
                ended
                    .run_id
                    .as_deref()
                    .and_then(|run| self.adopt_observer(run))
            });
            // A panic in the bookkeeping must not keep the exit from being
            // announced or the proxy from going.
            if let Some(observer) = observer {
                if let Err(panic) =
                    catch_unwind(AssertUnwindSafe(|| observer.finished(&ended.payload)))
                {
                    crate::supervisor::note_stopped("terminal observer panic", panic.as_ref());
                }
            }
            lock(&self.proxies).remove(&id);
            self.orchestration.mark_ended(&id, ended.payload.exit_code);
            // The host sent its own end marker if the session's view was
            // live; a session ended while the connection was down never did.
            if let Some(slot) = slot {
                let _ = slot.current().end(&id);
            }
            log::info!(
                target: "terminal",
                "terminal session ended in the host: exit_code={:?} signal={:?} reaped={} error={:?}",
                ended.payload.exit_code, ended.payload.signal, ended.payload.reaped, ended.payload.error
            );
            match self.events() {
                Some(events) => events.exit(SessionEnded {
                    payload: ended.payload,
                    ended_by_gitpulse: ended.ended_by_gitpulse,
                    program: ended.program,
                    cwd: ended.cwd,
                }),
                None => {
                    log::warn!(target: "terminal", "a terminal exit had nowhere to be announced")
                }
            }
        } else {
            lock(&self.proxies).remove(&id);
        }
        // `_recording` is dropped after this: the exit counts as recorded only once
        // the host has been told to forget it.
        if let Some(conn) = self.current() {
            if let Err(error) = conn.send(Request::Forget { session: id }, &[], None) {
                log::warn!(target: "terminal", "a recorded exit stays in the host for the next connect: {error}");
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn deliver_session_frame(
        &self,
        data: &SessionDataClient,
        session: &str,
        output: &OutputSlot,
        failing: &AtomicBool,
        end_sent: &AtomicBool,
        frame: SessionHostFrame,
        payload: &[u8],
    ) {
        match frame {
            SessionHostFrame::Output => {
                self.deliver_session_output(data, session, output, failing, payload)
            }
            SessionHostFrame::End => {
                end_sent.store(true, Ordering::Release);
                if let Err(error) = output.current().end(session) {
                    log::warn!(target: "terminal", "could not mark the end of a terminal's output: {error}");
                }
            }
            SessionHostFrame::Loss { loss } => {
                if let Some(events) = self.events() {
                    events.loss(loss);
                }
            }
            SessionHostFrame::Notice { notice } => match notice.into_notice() {
                Ok(notice) => {
                    self.orchestration.note_prompt_notice(&notice);
                    crate::alerts::offer(notice);
                }
                Err(error) => log::warn!(target: "terminal", "{error}"),
            },
            SessionHostFrame::ReplayDone => data.mark_replay_done(),
            SessionHostFrame::Reply { id, .. } => {
                log::warn!(target: "terminal", "session reply {id} reached delivery; it is answered on the reader");
            }
        }
    }

    fn deliver_session_output(
        &self,
        data: &SessionDataClient,
        session: &str,
        output: &OutputSlot,
        failing: &AtomicBool,
        bytes: &[u8],
    ) {
        self.orchestration.observe_output_from_host(session, bytes);
        // Whether a view here that answers the program's queries was shown it.
        let mut answering = false;
        let sink = output.current();
        let delivered = match catch_unwind(AssertUnwindSafe(|| sink.bytes(session, bytes))) {
            Ok(Ok(())) => {
                failing.store(false, Ordering::Release);
                answering = sink.answers_queries();
                true
            }
            Ok(Err(error)) => {
                if !failing.swap(true, Ordering::AcqRel) {
                    log::warn!(target: "terminal", "terminal output could not be sent to its view, skipping output: {error}");
                    if let Some(events) = self.events() {
                        events.loss(TerminalLossPayload {
                            id: session.to_owned(),
                            message: SHED_NOTICE.into(),
                        });
                    }
                }
                false
            }
            Err(panic) => {
                crate::supervisor::note_stopped("terminal output delivery panic", panic.as_ref());
                if !failing.swap(true, Ordering::AcqRel) {
                    log::warn!(target: "terminal", "terminal output delivery panicked, skipping output");
                    if let Some(events) = self.events() {
                        let _ = catch_unwind(AssertUnwindSafe(|| {
                            events.loss(TerminalLossPayload {
                                id: session.to_owned(),
                                message: SHED_NOTICE.into(),
                            });
                        }));
                    }
                }
                false
            }
        };
        // The host's reader leaves a hosted session's cursor-position requests
        // to this app (its link is `relayed_to_views`), and each arrives whole
        // in one frame (`cursor_query::RequestCut`). A request no view here
        // that answers was shown (none attached, a sink nobody renders, a send
        // that failed) is answered here, once, as the reader answers its own.
        let requests = crate::terminal::cursor_query::count(bytes);
        if let Some(report) = crate::terminal::cursor_query::report_for(requests) {
            if !answering {
                if let Err(error) = data.send(SessionRequest::Write, &report) {
                    log::warn!(target: "terminal", "a hosted terminal's cursor report was not sent: {error}");
                }
            }
        }
        // Output no view here will acknowledge is repaid at once, so the
        // host's reader does not wait out a stall for a view that is not
        // there.
        if !delivered {
            let _ = data.send(SessionRequest::Ack { bytes: bytes.len() }, &[]);
        }
    }

    /// The connection ended. Calls in flight fail; every per-session data
    /// socket is closed cleanly; the sessions are the host's and are found
    /// again by reconnecting, unless the app is leaving.
    fn lost(self: &Arc<Self>, conn: &Arc<Connection>) {
        conn.close();
        {
            let mut current = lock(&self.conn);
            if current.as_ref().is_some_and(|c| Arc::ptr_eq(c, conn)) {
                *current = None;
                // Nothing is vouched for from here until a connection lists
                // the host's sessions again, including if none ever does.
                lock(&self.vouched).revoke();
            } else {
                return;
            }
        }
        self.close_all_session_data();
        if self.leaving.load(Ordering::Acquire) {
            return;
        }
        log::warn!(target: "terminal", "the connection to the terminal host was lost; reconnecting");
        let inner = self.clone();
        let spawned = crate::supervisor::spawn_one_of_many(
            "terminal-host-reconnect",
            "terminal host reconnect",
            move || inner.reconnect(&RECONNECT_DELAYS, true),
        );
        if let Err(error) = spawned {
            log::warn!(target: "terminal", "terminal host reconnect did not start: {error}");
        }
    }

    /// One attempt after each of `delays`, until one connects and adopts.
    /// `retry`: an attempt whose listing fails starts the adoption retry.
    fn reconnect(self: &Arc<Self>, delays: &[Duration], retry: bool) {
        for (attempt, delay) in delays.iter().enumerate() {
            let wait = if retry {
                jittered_reconnect_delay(*delay, attempt)
            } else {
                *delay
            };
            if !self.sleep_unless_leaving(wait) {
                return;
            }
            match self.connect(retry) {
                Ok(_) => return,
                Err(error) => {
                    log::warn!(target: "terminal", "terminal host reconnect failed: {error}")
                }
            }
        }
    }

    /// Sleeps for `total` in short slices so app quit (`leaving`) exits
    /// promptly instead of blocking on a long wake backoff. Returns `false` if
    /// `leaving` was set.
    fn sleep_unless_leaving(&self, total: Duration) -> bool {
        if self.leaving.load(Ordering::Acquire) {
            return false;
        }
        if total.is_zero() {
            return true;
        }
        let until = Instant::now() + total;
        loop {
            if self.leaving.load(Ordering::Acquire) {
                return false;
            }
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return true;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(100)));
        }
    }

    /// The host's sessions could not be listed: try again, a few times and
    /// ever further apart, without a caller having to ask. One retry runs at a
    /// time.
    fn retry_adoption(self: &Arc<Self>) {
        if self.retrying.swap(true, Ordering::AcqRel) {
            return;
        }
        let inner = self.clone();
        let spawned = crate::supervisor::spawn_one_of_many(
            "terminal-host-adopt-retry",
            "terminal host adoption retry",
            move || {
                let _retrying = Retrying(&inner.retrying);
                inner.reconnect(&ADOPTION_RETRY_DELAYS, false);
            },
        );
        if let Err(error) = spawned {
            self.retrying.store(false, Ordering::Release);
            log::warn!(target: "terminal", "terminal host adoption retry did not start: {error}");
        }
    }

    /// Starts `gitpulse-ptyd` in a session of its own, so nothing aimed at
    /// this app's process group or session reaches it, and nothing this app's
    /// quit sweeps (`procguard::reap_all`) tracks it.
    fn start_host(&self) -> Result<(), String> {
        #[cfg(test)]
        if let Some(starter) = &self.starter {
            return starter(&self.config);
        }
        let binary = match &self.config.binary {
            Some(binary) => binary.clone(),
            None => crate::insights::bundled_binary_compat(
                super::BINARY_ENV,
                super::LEGACY_BINARY_ENV,
                super::BINARY,
            )
            .map_err(|error| format!("The terminal host could not start: {error}"))?,
        };
        crate::local_socket::private_dir(&self.config.dir)?;
        let log_path = self.config.dir.join("ptyd.log");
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
        command.arg("--dir").arg(&self.config.dir);
        if let Some(dir) = &self.config.log_dir {
            command.env(crate::logging::LOG_DIR_ENV, dir);
        }
        if let Some(idle) = self.config.idle_exit {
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
            // SAFETY: `setsid` is async-signal-safe and touches nothing but
            // the child's own session, between fork and exec.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        // Under the inheritance lock, and not registered with procguard: its
        // quit sweep must never reach the host.
        let mut child = crate::procguard::LockedSpawn::spawn_locked(&mut command).map_err(|e| {
            format!(
                "The terminal host ({}) could not start: {e}",
                binary.display()
            )
        })?;
        log::info!(target: "terminal", "started the terminal host (pid {})", child.id());
        // Reaped when it ends, so a host that exits while this app runs is not
        // left a zombie. The app never signals it.
        let waited = crate::supervisor::spawn_one_of_many(
            "terminal-host-wait",
            "terminal host wait",
            move || match child.wait() {
                Ok(status) => log::info!(target: "terminal", "the terminal host exited: {status}"),
                Err(error) => {
                    log::warn!(target: "terminal", "could not wait for the terminal host: {error}")
                }
            },
        );
        if let Err(error) = waited {
            log::warn!(target: "terminal", "the terminal host will not be reaped by this app: {error}");
        }
        Ok(())
    }

    fn wait_for_socket(&self, socket: &std::path::Path) -> Result<UnixStream, String> {
        let deadline = Instant::now() + START_DEADLINE;
        loop {
            match UnixStream::connect(socket) {
                Ok(stream) => return Ok(stream),
                Err(error) if Instant::now() >= deadline => {
                    let log = std::fs::read_to_string(self.config.dir.join("ptyd.log"))
                        .unwrap_or_default();
                    let said: String = log.lines().rev().take(3).collect::<Vec<_>>().join(" / ");
                    let trouble = format!(
                        "The terminal host did not start listening within {}s ({error}){}",
                        START_DEADLINE.as_secs(),
                        if said.is_empty() {
                            String::new()
                        } else {
                            format!(": {said}")
                        }
                    );
                    self.note_trouble(trouble.clone());
                    return Err(trouble);
                }
                Err(_) => std::thread::sleep(Duration::from_millis(25)),
            }
        }
    }

    /// Hosts of other protocol versions in the host directory: one with no
    /// sessions is asked to go; one with sessions is left running, reported in
    /// `trouble()` (this version cannot attach to them), and recorded for
    /// `legacy_hosts()` with whatever the frozen dialect for its protocol could
    /// list of what it holds.
    fn probe_other_protocols(&self) {
        self.probe_other_protocols_for(PROTOCOL);
    }

    /// `probe_other_protocols` for an app that speaks `current`: the protocol
    /// is a parameter so a test can be the app of a later protocol without
    /// this build bumping its own.
    fn probe_other_protocols_for(&self, current: u32) {
        let legacy_dir = if super::default_dir().as_ref() == Some(&self.config.dir) {
            super::legacy_dir().filter(|dir| *dir != self.config.dir)
        } else {
            None
        };
        self.probe_other_protocols_in(current, legacy_dir.as_deref());
    }

    fn probe_other_protocols_in(&self, current: u32, legacy_dir: Option<&std::path::Path>) {
        let mut legacy = Vec::new();
        let dir = self.config.dir.as_path();
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten().take(64) {
                let name = entry.file_name();
                let Some(protocol) = name.to_str().and_then(super::socket_protocol) else {
                    continue;
                };
                if protocol == current {
                    continue;
                }
                let path = entry.path();
                let mut holds = |hello_build: &str, pid: u32, sessions: usize| {
                    // Asked first: what the message promises depends on whether
                    // the sessions could be listed (and so are in Sessions).
                    let status = super::legacy::inspect(dir, protocol);
                    let listed = matches!(status, super::legacy::LegacyStatus::Listed { .. });
                    self.note_trouble(skew(current, protocol, hello_build, pid, sessions, listed));
                    legacy.push(super::legacy::LegacyHostReport {
                        protocol,
                        socket: path.clone(),
                        status,
                    });
                };
                match probe(
                    &path,
                    Request::Hello {
                        protocol: current,
                        build: crate::updates::CURRENT_VERSION.to_owned(),
                    },
                )
                .and_then(|value| serde_json::from_value::<Hello>(value).map_err(|e| e.to_string()))
                {
                    Ok(hello) if hello.sessions == 0 => {
                        match probe(&path, Request::Retire).and_then(|value| {
                            serde_json::from_value::<Retired>(value).map_err(|e| e.to_string())
                        }) {
                            Ok(Retired { retired: true, .. }) => {
                                log::info!(target: "terminal", "an idle terminal host of protocol {protocol} (build {}) was asked to exit", hello.build)
                            }
                            Ok(Retired { sessions, .. }) => {
                                holds(&hello.build, hello.pid, sessions)
                            }
                            Err(error) => {
                                log::warn!(target: "terminal", "an idle terminal host of protocol {protocol} did not retire: {error}")
                            }
                        }
                    }
                    Ok(hello) => holds(&hello.build, hello.pid, hello.sessions),
                    // Nothing listening: a socket a dead host left. Not ours to
                    // delete; its own next start replaces it.
                    Err(error) => {
                        log::debug!(target: "terminal", "no terminal host answers at {}: {error}", path.display())
                    }
                }
            }
        }
        // The pre-rename `GitPulse/pty-host/` directory, when it is not this
        // app's own: live sessions started before the GitPulse -> Waylode
        // rename stay discoverable under Legacy Sessions. Every socket there is
        // looked at, the current protocol's too, each greeted in its own
        // protocol (`probe_legacy_dir_for`).
        if let Some(legacy_dir) = legacy_dir.filter(|dir| *dir != self.config.dir) {
            self.probe_legacy_dir_for(legacy_dir, current, &mut legacy);
        }
        *lock(&self.legacy) = legacy;
    }

    /// Probes a legacy `pty-host/` directory read-only, passing each socket's
    /// own parsed protocol in `Request::Hello` so older protocol hosts (e.g.
    /// protocol-4 `gitpulse-ptyd`) do not reject the handshake.
    pub(crate) fn probe_legacy_dir_for(
        &self,
        legacy_dir: &std::path::Path,
        current: u32,
        legacy: &mut Vec<super::legacy::LegacyHostReport>,
    ) {
        let Ok(entries) = std::fs::read_dir(legacy_dir) else {
            return;
        };
        for entry in entries.flatten().take(64) {
            let name = entry.file_name();
            let Some(protocol) = name.to_str().and_then(super::socket_protocol) else {
                continue;
            };
            let path = entry.path();
            if let Ok(hello) = probe(
                &path,
                Request::Hello {
                    protocol,
                    build: crate::updates::CURRENT_VERSION.to_owned(),
                },
            )
            .and_then(|value| serde_json::from_value::<Hello>(value).map_err(|e| e.to_string()))
            {
                if hello.sessions == 0 {
                    let _ = try_retire_idle_socket(&path);
                } else {
                    let status = super::legacy::inspect(legacy_dir, protocol);
                    let listed = matches!(status, super::legacy::LegacyStatus::Listed { .. });
                    self.note_trouble(skew(
                        current,
                        protocol,
                        &hello.build,
                        hello.pid,
                        hello.sessions,
                        listed,
                    ));
                    legacy.push(super::legacy::LegacyHostReport {
                        protocol,
                        socket: path,
                        status,
                    });
                }
            }
        }
    }
}

/// Why one hello did not introduce this app.
enum HelloFailure {
    /// The host was granted a `Retire` first and is about to exit.
    Retiring,
    /// Anything else, worded for the user.
    Trouble(String),
}

impl HelloFailure {
    fn into_trouble(self) -> String {
        match self {
            Self::Retiring => format!(
                "The terminal host refused this app: {}",
                super::server::RETIRING
            ),
            Self::Trouble(trouble) => trouble,
        }
    }
}

/// Waits, at most two seconds, until nothing accepts on `socket`: the host
/// that held it has exited, so a new one can bind it.
fn wait_for_socket_gone(socket: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if UnixStream::connect(socket).is_err() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Sends `Request::Retire` to a terminal host socket and returns `true` when
/// the host confirmed retirement (`sessions == 0` and no connected app).
pub(crate) fn try_retire_idle_socket(path: &std::path::Path) -> bool {
    probe(path, Request::Retire)
        .and_then(|value| serde_json::from_value::<Retired>(value).map_err(|e| e.to_string()))
        .is_ok_and(|retired| retired.retired)
}

fn skew(
    current: u32,
    protocol: u32,
    build: &str,
    pid: u32,
    sessions: usize,
    listed: bool,
) -> String {
    let head = format!(
        "A terminal host from another Waylode version (protocol {protocol}, build {build}, pid {pid}) is still running {sessions} session(s). This version speaks protocol {current}"
    );
    if listed {
        format!(
            "{head}: they are listed under Sessions, where they can be stopped or their output read, but cannot be typed into or shown in a tab. They keep running until they end or you stop them."
        )
    } else {
        format!(
            "{head} and could not list them, so they cannot be shown; they keep running until they end or that host is stopped."
        )
    }
}

/// One request on a connection of its own, for a host this app will not use.
fn probe(path: &std::path::Path, request: Request) -> Result<serde_json::Value, String> {
    let mut stream = UnixStream::connect(path).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(PROBE_DEADLINE))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(PROBE_DEADLINE))
        .map_err(|e| e.to_string())?;
    proto::write_frame(&mut stream, &Envelope { id: 1, request }, &[])
        .map_err(|e| e.to_string())?;
    let (header, _) = proto::read_frame(&mut stream)
        .map_err(|e| e.to_string())?
        .ok_or("the host closed the connection without answering")?;
    // Read loosely: a host of another protocol frames replies its own way
    // beyond the frozen fields.
    let reply: serde_json::Value = proto::decode(&header).map_err(|e| e.to_string())?;
    if let Some(error) = reply.get("error").and_then(|e| e.as_str()) {
        return Err(error.to_owned());
    }
    reply
        .get("ok")
        .cloned()
        .ok_or_else(|| "the host's answer carried nothing".into())
}

/// Reads the host's control frames (and any attached `SCM_RIGHTS` session data
/// socket fds). Must read directly from `UnixStream` without a `BufReader` so
/// ancillary fds are never misattributed or discarded.
fn read_loop(inner: Weak<Inner>, conn: Arc<Connection>, stream: UnixStream) {
    loop {
        let frame = match proto::read_frame_with_fd(&stream) {
            Ok(Some(frame)) => frame,
            Ok(None) => break,
            Err(error) => {
                if !conn.is_closed() {
                    log::warn!(target: "terminal", "the terminal host connection failed: {error}");
                }
                break;
            }
        };
        let (header, _payload, fd) = frame;
        match proto::decode::<HostFrame>(&header) {
            Ok(HostFrame::Reply { id, ok, error }) => {
                let data_stream = fd.map(UnixStream::from);
                conn.resolve(
                    id,
                    match error {
                        Some(error) => Err(error),
                        None => Ok((ok.unwrap_or(serde_json::Value::Null), data_stream)),
                    },
                );
            }
            Ok(HostFrame::ScanDrops { dropped }) => {
                crate::alerts::record_scan_drops(dropped);
                #[cfg(test)]
                {
                    *lock(&conn.delivered) += 1;
                }
            }
            Ok(HostFrame::Exit { ended }) => {
                if let Some(inner) = inner.upgrade() {
                    inner.note_ended(&ended.payload.id);
                    let recording = inner.clone();
                    if let Err(error) = crate::supervisor::spawn_one_of_many(
                        "terminal-host-exit",
                        "terminal host exit",
                        move || recording.record_exit(ended),
                    ) {
                        log::error!(target: "terminal", "a terminal exit could not be recorded now; the host keeps it for the next connect: {error}");
                    }
                }
                #[cfg(test)]
                {
                    *lock(&conn.delivered) += 1;
                }
            }
            Err(error) => {
                log::warn!(target: "terminal", "the terminal host sent a frame this app cannot read; disconnecting: {error}");
                break;
            }
        }
    }
    if let Some(inner) = inner.upgrade() {
        inner.lost(&conn);
    } else {
        conn.close();
    }
}

/// Reads one session's dedicated data socket. Replies are resolved here;
/// `Output`, `End`, `Loss`, `Notice`, and `ReplayDone` are forwarded in order
/// to this session's own delivery thread so synchronous `OutputSink` listeners
/// (e.g. `ack`) never deadlock on this reader thread.
fn session_read_loop(
    inner: Weak<Inner>,
    data: Arc<SessionDataClient>,
    mut reader: BufReader<UnixStream>,
    deliver: mpsc::Sender<(SessionHostFrame, Vec<u8>)>,
) {
    loop {
        let frame = match proto::read_frame(&mut reader) {
            Ok(Some(frame)) => frame,
            Ok(None) => break,
            Err(error) => {
                if !data.is_closed() {
                    log::warn!(target: "terminal", "session '{}' data stream failed: {error}", data.session);
                }
                break;
            }
        };
        let (header, payload) = frame;
        match proto::decode::<SessionHostFrame>(&header) {
            Ok(SessionHostFrame::Reply { id, ok, error }) => data.resolve(
                id,
                match error {
                    Some(error) => Err(error),
                    None => Ok(ok.unwrap_or(serde_json::Value::Null)),
                },
            ),
            Ok(frame) => {
                if deliver.send((frame, payload)).is_err() {
                    break;
                }
            }
            Err(error) => {
                log::warn!(target: "terminal", "session '{}' sent an unreadable data frame; detaching: {error}", data.session);
                break;
            }
        }
    }
    let unexpected = !data.is_closed();
    drop(deliver);
    data.close();
    if unexpected {
        if let Some(inner) = inner.upgrade() {
            inner.session_data_lost(&data);
        }
    }
}

/// Whether the registry holds the session `key`, asked without waiting on
/// anything (`HostClient::holds_session`). `None` when the host connection has
/// not listed yet, is down, or was disconnected.
///
/// Its natural home is beside `tracks_run` in `terminal/mod.rs`; it lives here
/// because a descendant module can read that file's private `host` field.
pub(crate) fn registry_holds(state: &crate::terminal::TerminalSessions, key: &str) -> Option<bool> {
    state.host.holds_session(key)
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "client_adversarial_tests.rs"]
mod adversarial;

#[cfg(test)]
#[path = "client_reconnect_tests.rs"]
mod reconnect_tests;

#[cfg(test)]
#[path = "client_upgrade_tests.rs"]
mod upgrade_tests;

#[cfg(test)]
mod sweep_tests {
    use super::*;

    /// A connection to a peer that never answers, with its sweeper running.
    fn silent_connection() -> (Arc<Connection>, UnixStream) {
        let (ours, peer) = UnixStream::pair().expect("socket pair");
        let conn = Connection::over(&ours).expect("connection");
        let sweeping = conn.clone();
        crate::supervisor::spawn_one_of_many(
            "unit-host-sweep",
            "unit test host deadlines",
            move || sweeping.sweep_until_closed(),
        )
        .expect("sweeper");
        (conn, peer)
    }

    /// The defect: the sweeper looked every 250 ms for as long as the
    /// connection lived, four wakeups a second for a host with nothing to say.
    #[test]
    fn an_idle_connection_does_not_wake_its_sweeper() {
        let (conn, _peer) = silent_connection();
        std::thread::sleep(Duration::from_millis(1200));
        let laps = conn.sweeps.load(Ordering::Relaxed);
        conn.close();
        assert!(
            laps <= 2,
            "the sweeper looked {laps} times in 1.2 s of idling"
        );
    }

    /// What the quiet must not cost: a call still fails when it is due, though
    /// the sweeper was asleep for far longer than that when it was made.
    #[test]
    fn a_call_due_sooner_than_the_sleeping_sweeper_still_fails_on_time() {
        let (conn, _peer) = silent_connection();
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        let outcome = conn.call(
            Request::Hello {
                protocol: PROTOCOL,
                build: String::new(),
            },
            &[],
            Duration::from_millis(300),
        );
        let waited = started.elapsed();
        conn.close();
        assert_eq!(
            outcome,
            Err("The terminal host did not answer in time.".to_string())
        );
        assert!(
            waited >= Duration::from_millis(300),
            "failed early: {waited:?}"
        );
        assert!(
            waited < crate::test_support::coverage_relaxed(Duration::from_millis(550)),
            "failed late: {waited:?}"
        );
    }

    /// Closing wakes the sweeper, which then stops: its thread is the only
    /// other holder of the connection, so the connection is back to one owner
    /// once it has returned. A sweeper that never heard the close would sit
    /// parked for `LONGEST_CALL` holding the connection and its stream
    /// descriptors, which a counter that merely stopped changing cannot tell
    /// from one that exited.
    #[test]
    fn closing_a_connection_ends_its_sweeper() {
        let (conn, _peer) = silent_connection();
        std::thread::sleep(Duration::from_millis(100));
        assert!(Arc::strong_count(&conn) > 1, "the sweeper is not running");
        conn.close();
        let limit = Instant::now() + crate::test_support::coverage_relaxed(Duration::from_secs(5));
        while Arc::strong_count(&conn) > 1 && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(
            Arc::strong_count(&conn),
            1,
            "the sweeper was still holding the connection after close"
        );
        assert!(conn.sweeps.load(Ordering::Relaxed) <= 3);
    }
}
