// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `manvi serve` sidecar: one long-lived child process, NDJSON over stdio.
//!
//! Three properties are load-bearing here.
//!
//! * **The user's repository is never touched.** Every MANVI command first
//!   "prepares the repository it is standing in" — it creates a state
//!   directory and appends managed rules to `.gitignore`. A Git client that
//!   silently rewrote the `.gitignore` of every repository the user opened
//!   would be indefensible, so the child is spawned in a scratch directory of
//!   ours with `MANVI_HARNESS_INIT_ENABLED=false` and `MANVI_STATE_DIR`
//!   pointed away from the repository. The repository reaches the harness only
//!   as the `root` parameter of a policy call, which is read, never written.
//! * **A call that could not run is never reported as one that passed.** A
//!   missing binary, a dead child, a timeout and a refusal are four different
//!   outcomes and stay four different outcomes all the way to the UI.
//! * **Calls are correlated by id, never by lock.** Several requests may be
//!   outstanding on one connection; each response line is routed to the call
//!   whose id it carries, and a line nobody is waiting for is noise. The slot
//!   lock guards only the bookkeeping (which child, which backoff) and is
//!   never held across a round trip, so a slow `work.runs.managed.prepare`
//!   cannot make a `managed.stop` for another run wait, and a timed-out call
//!   cannot tear down a child that still hosts other sessions.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TrySendError};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use super::claude_key::CLAUDE_KEY_ENV;
use super::hosted;
use super::protocol::*;
use super::scratch::{self, ScratchDir};
use crate::tool_install::ExternalTool;

/// How long a single request may take before the child is considered wedged.
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(15);
/// How long `work.runs.managed.prepare` may take. It starts the provider and
/// waits for its handshake, and Claude's own handshake budget is 30 s, so the
/// default would time out a healthy launch. Matches Manvi's lane deadline.
pub const MANAGED_PREPARE_TIMEOUT: Duration = Duration::from_secs(180);
/// How long `work.runs.managed.stop` may take: it closes a provider, which can
/// outlast an ordinary call.
pub const MANAGED_STOP_TIMEOUT: Duration = Duration::from_secs(60);
/// How long `work.runs.managed.continue` may take. Manvi writes the follow-up
/// on the run's own drive loop and bounds that wait at 30 s inside a one-minute
/// lane deadline, so a healthy delivery can outlast the default; this is the
/// lane deadline plus [`ADVERTISED_DEADLINE_MARGIN`].
pub const MANAGED_CONTINUE_TIMEOUT: Duration = Duration::from_secs(65);

/// How long `work.enhancements.refine` may take: Manvi's model-call budget
/// (150 s) plus the 30 s it allows for grounding and board reads around it.
pub const REFINE_TIMEOUT: Duration = Duration::from_secs(180);
/// How long `work.assist.complete` may take: Manvi's 150 s model-call deadline
/// plus the 30 s it allows around it. The op has its own lane in Manvi, so it
/// never waits behind an enhancement.
pub const ASSIST_TIMEOUT: Duration = Duration::from_secs(180);
/// How long `work.scan.gaps` may take to *claim* a scan. The scan itself runs
/// on after the answer; this covers git, the index status and the lane's own
/// minute, which is Manvi's deadline for the request.
pub const SCAN_START_TIMEOUT: Duration = Duration::from_secs(65);

/// How long `work.review.pr` may take: several reviewers read the change one
/// after the other, so it gets the longest wait any op may have.
pub const PR_REVIEW_TIMEOUT: Duration = MAX_ADVERTISED_TIMEOUT;

/// The built-in deadline for one profile-worker operation, used only when the
/// sidecar's `hello` does not advertise one for it (see [`advertised_timeout`]).
/// The one fallback table: a caller does
/// not pick its own, so no op can be given less than its provider needs.
pub(crate) fn op_deadline(op: &str) -> Duration {
    match op {
        "work.runs.managed.prepare" | OP_MAVI_START => MANAGED_PREPARE_TIMEOUT,
        "work.runs.managed.stop" | OP_MAVI_STOP => MANAGED_STOP_TIMEOUT,
        "work.runs.managed.continue" => MANAGED_CONTINUE_TIMEOUT,
        "work.enhancements.refine" => REFINE_TIMEOUT,
        "work.assist.complete" => ASSIST_TIMEOUT,
        "work.scan.gaps" => SCAN_START_TIMEOUT,
        "work.review.pr" => PR_REVIEW_TIMEOUT,
        _ => DEFAULT_CALL_TIMEOUT,
    }
}
/// The ops that start, drive or end a managed run, whose deadlines are the
/// longest a child that hosts runs can be busy for.
const MANAGED_OPS: [&str; 4] = [
    "work.runs.managed.prepare",
    "work.runs.managed.activate",
    "work.runs.managed.stop",
    "work.runs.managed.continue",
];
/// How long a read of the live connection's bookkeeping waits for the slot. The
/// slot is held across no round trip, so a longer wait means a spawn is under
/// way, and the reader has nothing to ask yet.
const SLOT_PEEK: Duration = Duration::from_millis(200);
/// Wire slack added to an advertised deadline: Manvi's own deadline ends the
/// request, and the host's timeout must land after it so the refusal Manvi
/// writes is read instead of the child being declared wedged first.
pub(crate) const ADVERTISED_DEADLINE_MARGIN: Duration = Duration::from_secs(5);
/// Upper bound on a timeout taken from the server, so a bad advertisement can
/// never park a caller for longer than this. Covers Manvi's 20-minute
/// `defaultPRReviewTimeout` (1200 s) plus [`ADVERTISED_DEADLINE_MARGIN`].
pub(crate) const MAX_ADVERTISED_TIMEOUT: Duration = Duration::from_secs(20 * 60 + 5);

/// The client timeout for `op` from what the running Manvi advertised in
/// `hello`: its deadline plus [`ADVERTISED_DEADLINE_MARGIN`], clamped to
/// [`MAX_ADVERTISED_TIMEOUT`]. `None` when it did not say (an older Manvi, an
/// op it answers inline, or an unknown op), in which case the caller falls back
/// to [`op_deadline`].
pub(crate) fn advertised_timeout(hello: &HelloResult, op: &str) -> Option<Duration> {
    let limit = hello.op_limits.as_ref()?.get(op)?;
    if limit.deadline_ms == 0 {
        return None;
    }
    Some(
        (Duration::from_millis(limit.deadline_ms) + ADVERTISED_DEADLINE_MARGIN)
            .min(MAX_ADVERTISED_TIMEOUT),
    )
}

/// How a call's timeout is chosen.
#[derive(Clone, Copy)]
enum Budget {
    /// The caller's own figure.
    Fixed(Duration),
    /// The server's advertised deadline for the op, falling back to the table.
    PerOp,
}

/// Handshake budget. A cold `manvi serve` has to resolve its configuration
/// before it answers, so this is deliberately looser than a warm call.
const HELLO_TIMEOUT: Duration = Duration::from_secs(20);

fn hello_timeout() -> Duration {
    #[cfg(test)]
    {
        // llvm-cov plus the parallel lib suite can stall a fixture spawn
        // past 20s without the child being wedged.
        if std::env::var_os("CARGO_LLVM_COV").is_some()
            || std::env::var_os("LLVM_PROFILE_FILE").is_some()
        {
            return Duration::from_secs(90);
        }
    }
    HELLO_TIMEOUT
}
/// How long one write to the child's stdin may take before the child is
/// considered wedged mid-line. Only the child can drain its request pipe, so a
/// child that stops reading would block `write_all` forever — and with the
/// global slot held, every policy check and AI call behind it. The write
/// therefore runs on a worker thread under this deadline; a stall is reported
/// as [`HarnessError::Unavailable`] and drops the connection.
pub const WRITE_DEADLINE: Duration = Duration::from_secs(10);
/// How long a failed start is remembered before another spawn is attempted.
/// Without it, a machine with no `manvi` installed would fork a process per
/// status poll.
const RESPAWN_BACKOFF: Duration = Duration::from_secs(30);
/// How often [`acquire_slot`] re-tests a slot another call is holding.
/// `std::sync::Mutex` has no timed acquire, so waiting is a bounded spin;
/// this is the granularity of that spin, not a budget.
const SLOT_POLL_INTERVAL: Duration = Duration::from_millis(20);
/// How long a waiter sits on the reader lease or the mailbox before it looks
/// again, so a call whose deadline passed never waits on a wakeup that is not
/// coming.
const INBOX_SLICE: Duration = Duration::from_millis(50);
/// Lines of the child's stderr kept for diagnostics.
const STDERR_TAIL_LINES: usize = 40;
/// Grace period between closing the child's stdin (its documented clean
/// shutdown) and escalating to `kill` in [`Drop for Sidecar`]. A harness that
/// honors EOF exits in milliseconds; this only bounds the dishonorable case.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(500);
/// Refuse to send a line the harness would refuse anyway (its cap is 8 MiB).
/// Ours is lower on purpose: a request this large is a defect in our prompt
/// budgeting, and finding it here is cheaper than finding it as an E_TOO_LARGE.
const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
/// Upper bound on a single NDJSON frame read from the sidecar. Mirrors the
/// request budget: a legitimate reply never approaches this, so a longer
/// stream means the child is wedged or hostile and its frame is dropped.
const MAX_SIDECAR_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Upper bound on *everything* the sidecar may stream back during one
/// request cycle — answers, noise and foreign ids alike. A healthy reply is
/// one bounded frame; more than a handful of frames means the child is
/// flooding, and the cycle faults instead of reading forever within its
/// timeout window.
const MAX_RESPONSE_TOTAL_BYTES: usize = 32 * 1024 * 1024;
/// Frames that may wait between the stdout pump and the serial caller. The
/// per-call byte budget only applies while a request is actively draining the
/// queue; without a channel bound an idle or unsolicited child could retain
/// arbitrary `String` frames in this process. Eight maximum-sized frames match
/// [`MAX_RESPONSE_TOTAL_BYTES`]. A ninth faults the connection immediately.
const MAX_QUEUED_STDOUT_FRAMES: usize = MAX_RESPONSE_TOTAL_BYTES / MAX_SIDECAR_FRAME_BYTES;

/// Why the harness is not answering, in terms a user can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessError {
    /// No `manvi` binary was found.
    NotInstalled(String),
    /// The binary exists but the sidecar could not be started or handshaken.
    Unavailable(String),
    /// The call went out and the child did not answer in time.
    Timeout(String),
    /// The harness answered with `ok:false`.
    Refused(WireError),
    /// The harness answered something this client could not decode.
    Protocol(String),
    /// Another gated action held the sidecar slot for this caller's entire
    /// wait budget, so this request went out nowhere. Deliberately distinct
    /// from `Unavailable`: the harness may be perfectly healthy, just busy
    /// with one serial dispatch.
    Busy(String),
}

impl HarnessError {
    pub fn message(&self) -> String {
        match self {
            HarnessError::NotInstalled(m) => m.clone(),
            HarnessError::Unavailable(m) => m.clone(),
            HarnessError::Timeout(m) => m.clone(),
            HarnessError::Refused(e) => e.to_string(),
            HarnessError::Protocol(m) => m.clone(),
            HarnessError::Busy(m) => m.clone(),
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            HarnessError::NotInstalled(_) => "not_installed",
            HarnessError::Unavailable(_) => "unavailable",
            HarnessError::Timeout(_) => "timeout",
            HarnessError::Refused(_) => "refused",
            HarnessError::Protocol(_) => "protocol",
            HarnessError::Busy(_) => "busy",
        }
    }
}

impl std::fmt::Display for HarnessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

/// What is on the other end of the wire.
enum Peer {
    /// A `manvi serve` child of this process, on its stdio. It dies with us.
    Child {
        /// Shared with the two pipe-reader threads so an oversized or failed
        /// read can kill the child *immediately* instead of waiting for the
        /// next call to notice the disconnected channel.
        child: std::sync::Arc<Mutex<Child>>,
        /// The child's place in `procguard`'s registry, shared with the same
        /// two reader threads so whichever one kills the child clears the
        /// registry entry in the same breath. Without it a SIGTERM to
        /// GitPulse would leave a `manvi serve` running against a scratch
        /// directory nothing owns.
        guard: std::sync::Arc<crate::procguard::Registration>,
    },
    /// A `manvi serve --listen` process that nothing here owns: a connection
    /// to it, which can be dropped without ending it.
    #[cfg(unix)]
    Hosted(HostedPeer),
}

/// A connection to a hosted `manvi serve`.
#[cfg(unix)]
struct HostedPeer {
    /// The handle shutdown goes through: `shutdown` on any clone ends the
    /// reader's blocking read and the writer's blocking write.
    stream: std::os::unix::net::UnixStream,
    log: PathBuf,
    /// The server's process and the moment its owner id was stamped, set once
    /// `serve.status` has answered; what "is it still there" is judged by.
    identity: OnceLock<(u32, u128)>,
    /// Set when the server was started with a model selection other than this
    /// connection's and holds runs, so it cannot be replaced yet: what to tell
    /// a caller whose call depends on the model.
    model_pending: Mutex<Option<String>>,
    /// Set with `model_pending` when a check has to wait as well: not between
    /// two servers that both go to Claude.
    check_waits: std::sync::atomic::AtomicBool,
    /// Which connection this is, so a late end of an older one cannot undo the
    /// observation a newer one made (see [`hosted::observe_detached`]).
    conn_id: u64,
}

/// A running sidecar and the handshake it answered with.
struct Sidecar {
    peer: Peer,
    /// The write end of the wire. `None` once closed for shutdown. An `Option`
    /// is what lets [`Drop`] hand the pipe back to the OS without moving out
    /// of `&mut self`.
    stdin: Mutex<Option<Box<dyn Write + Send>>>,
    inbox: Inbox,
    stderr: std::sync::Arc<Mutex<VecDeque<String>>>,
    hello: HelloResult,
    binary: String,
    /// What else this Manvi was started with that may not come from inside a repository;
    /// see [`hosted::Origin`].
    handed: Vec<PathBuf>,
    next_id: AtomicU64,
    /// Calls currently waiting on this child, so a timeout is never read as
    /// "the child is wedged" while others are still being answered.
    in_flight: AtomicUsize,
    /// Runs whose `work.runs.managed.prepare` went out and whose
    /// `managed.stop` has not been answered: sessions this child may host. A
    /// child that may host one is not killed over a slow call.
    hosted: Mutex<HashSet<String>>,
    /// Deadline for one stdin write. Production always runs
    /// [`WRITE_DEADLINE`]; it is a field only so tests can shrink the deadline
    /// and exercise the stall path inside a unit-test budget.
    write_deadline: Duration,
    shutdown_grace: Duration,
    /// Set by [`Sidecar::terminate`] before it takes the child lock, and read by
    /// the stdout pump: from then on frames nobody will read are discarded
    /// instead of faulting a full queue (see [`spawn_stdout_pump`]).
    shutting_down: std::sync::Arc<AtomicBool>,
    /// The state directory this child was started in, which only a stdio child
    /// has. Removed by [`Sidecar::terminate`] once the child is reaped.
    scratch: Option<ScratchDir>,
    /// Consecutive calls that timed out with nothing answered in between; what
    /// bounds how long a child that may host runs is kept (see [`record_fault`]).
    stall: Mutex<Stall>,
}

/// How many timeouts in a row, each from a call issued after the one before it
/// had already timed out, a child that may host runs is kept for. Past this the
/// child is not slow, it is gone quiet: it is replaced and its runs are left to
/// reconciliation, which records a run whose Manvi is gone as released.
const MAX_CONSECUTIVE_TIMEOUTS: u32 = 3;

/// What a child that stopped answering has done so far.
#[derive(Default)]
struct Stall {
    /// Timeouts counted since the child last sent anything.
    count: u32,
    /// How long calls have been outstanding on a child that sent nothing,
    /// counted from the first timeout. Idle time between calls is not in it: a
    /// child nobody is waiting on is not stalled.
    quiet: Duration,
    /// When the latest was counted. A call issued before this timed out beside
    /// the one that was counted, so a burst of concurrent calls is one timeout.
    last: Option<Instant>,
    /// Real time already added to `quiet`, so overlapping calls add the time
    /// they were outstanding together once, not once each.
    seen: Option<Instant>,
}

impl Drop for Sidecar {
    fn drop(&mut self) {
        self.terminate();
    }
}

impl Stall {
    /// Counts a timeout of a call issued at `issued`, seen at `now`; returns
    /// how many have been counted since the child last answered and for how
    /// long. A call issued before the last counted timeout was in flight beside
    /// it, so a burst of concurrent calls is one timeout, not several.
    fn count_timeout(&mut self, issued: Instant, now: Instant) -> (u32, Duration) {
        match self.last {
            None => {
                self.count = 1;
                self.last = Some(now);
            }
            Some(last) => {
                // Only time not already added: a watermark, so calls that
                // overlapped are not summed.
                let from = issued.max(self.seen.unwrap_or(issued));
                self.quiet += now.saturating_duration_since(from);
                if issued > last {
                    self.count += 1;
                    self.last = Some(now);
                }
            }
        }
        self.seen = Some(self.seen.map_or(now, |seen| seen.max(now)));
        (self.count, self.quiet)
    }
}

/// Whether a child that may host runs has been kept long enough: it has timed
/// out [`MAX_CONSECUTIVE_TIMEOUTS`] times in a row, or has been quiet for
/// `bound` (its longest managed deadline).
fn keep_is_exhausted(timeouts: u32, quiet: Duration, bound: Duration) -> bool {
    timeouts >= MAX_CONSECUTIVE_TIMEOUTS || quiet >= bound
}

/// Where responses are routed to the call that is waiting for them.
///
/// There is no reader thread: whichever waiter holds the `rx` lease reads the
/// pump's channel and files every line under the id it carries, then wakes the
/// others. Nothing drains the channel while no call is waiting, so the
/// pump's bounded queue still faults an idle child that floods stdout.
struct Inbox {
    rx: Mutex<Receiver<String>>,
    /// One mailbox per call in flight; a line for an id with no mailbox is
    /// noise or a late answer to a call that already gave up.
    mail: Mutex<HashMap<String, VecDeque<String>>>,
    arrived: Condvar,
}

impl Inbox {
    fn new(rx: Receiver<String>) -> Self {
        Self {
            rx: Mutex::new(rx),
            mail: Mutex::new(HashMap::new()),
            arrived: Condvar::new(),
        }
    }
}

fn relock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Marks a call in flight and owns its mailbox, whichever way it ends.
struct Registered<'a> {
    sidecar: &'a Sidecar,
    id: String,
}

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        relock(&self.sidecar.inbox.mail).remove(&self.id);
        self.sidecar.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What one look at the inbox found for a call.
enum Inbound {
    Line(String),
    Idle,
    Closed,
}

/// Kills the child from a pipe-reader thread. A wedged or hostile child must
/// not stay alive merely because nobody happens to be mid-call when its
/// overflow is detected; the faulting reader reaps it here, and the
/// disconnected channel turns the next (or in-flight) call into a transport
/// fault that sets the respawn backoff.
fn force_kill(child: &Mutex<Child>, guard: &crate::procguard::Registration) {
    let mut child = child
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // The whole group, not just the direct child: a harness that forked a
    // helper holding our pipes is exactly the case this reader is faulting on.
    // No grace, because the fault is the answer: this connection is already
    // unusable, so there is nothing left to wait politely for.
    let _ = guard.stop_and_reap(&mut child, Duration::ZERO);
}

/// [`force_kill`] that never waits for the child lock: `false` means the lock
/// was busy and nothing was done. For the stdout pump's overflow, where waiting
/// is itself the fault: the lock is held for a whole shutdown grace, and a pump
/// parked on it stops reading and turns an honest child's farewell into a
/// SIGKILL. A busy lock means a shutdown or a brief liveness check is under
/// way; a child that is really flooding overflows again on its next frame and
/// is killed then.
fn try_force_kill(child: &Mutex<Child>, guard: &crate::procguard::Registration) -> bool {
    let mut child = match child.try_lock() {
        Ok(child) => child,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return false,
    };
    let _ = guard.stop_and_reap(&mut child, Duration::ZERO);
    true
}

/// How long a child that has closed its stdout gets to finish exiting before
/// its group is stopped. A child honouring a shutdown closes stdout as it goes
/// and exits within moments; the wait is only ever paid by one that does not.
const EOF_REAP_GRACE: Duration = Duration::from_millis(500);

/// Reaps the child from the pump that saw its stdout end, and sweeps any
/// helper it left in its group. A clean shutdown holds the child lock for its
/// own, longer grace, so this waits behind it and then finds nothing to do.
fn reap_after_eof(child: &Mutex<Child>, guard: &crate::procguard::Registration) {
    let mut child = child
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = guard.stop_and_reap(&mut child, EOF_REAP_GRACE);
}

/// Starts the one canonical stdout pump used by production and live sidecar
/// tests. The bounded channel covers time spent between calls, when no request
/// loop exists to enforce [`MAX_RESPONSE_TOTAL_BYTES`]. Backpressure alone is
/// insufficient here: it would leave a hostile child blocked on its pipe and
/// apparently healthy, so queue overflow kills and reaps the connection.
///
/// Once `shutting_down` is set nobody consumes the queue any more, and a child
/// answering its stdin EOF with more than a queue of lines would otherwise be
/// faulted by its own farewell: the overflow's kill waits on the child lock the
/// shutdown grace holds, the pump stops reading meanwhile, and the child blocks
/// on a full pipe until the grace ends in SIGKILL. During shutdown the pump
/// therefore keeps reading and drops what it cannot queue. An oversized frame
/// or a read error still kills, in either state.
fn spawn_stdout_pump(
    stdout: std::process::ChildStdout,
    child: std::sync::Arc<Mutex<Child>>,
    guard: std::sync::Arc<crate::procguard::Registration>,
    shutting_down: std::sync::Arc<AtomicBool>,
) -> Receiver<String> {
    spawn_pump(stdout, PumpEnd::Child { child, guard }, shutting_down)
}

/// What a pump does when its stream ends or faults: for a child, reap or kill
/// it; for a hosted server, drop the connection and leave the server alone.
enum PumpEnd {
    Child {
        child: std::sync::Arc<Mutex<Child>>,
        guard: std::sync::Arc<crate::procguard::Registration>,
    },
    #[cfg(unix)]
    Socket(std::os::unix::net::UnixStream),
}

impl PumpEnd {
    /// The stream ended cleanly.
    fn ended(&self) {
        match self {
            // The child closed its stdout: it is exiting or has exited. Reaped
            // here, not left a zombie holding its pid (and its runs "still
            // running") until some later call happens to look.
            PumpEnd::Child { child, guard } => reap_after_eof(child, guard),
            // The server closed the connection. Nothing to reap: the channel
            // closing is what tells every waiter.
            #[cfg(unix)]
            PumpEnd::Socket(_) => {}
        }
    }

    /// The stream faulted (a read error, an oversized frame): this connection
    /// is unusable.
    fn fault(&self) {
        match self {
            PumpEnd::Child { child, guard } => force_kill(child, guard),
            #[cfg(unix)]
            PumpEnd::Socket(stream) => {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        }
    }

    /// The queue overflowed. `false` means the fault could not be acted on
    /// yet (a child's lock was busy) and the pump keeps reading.
    fn overflow(&self) -> bool {
        match self {
            PumpEnd::Child { child, guard } => try_force_kill(child, guard),
            #[cfg(unix)]
            PumpEnd::Socket(stream) => {
                let _ = stream.shutdown(std::net::Shutdown::Both);
                true
            }
        }
    }
}

fn spawn_pump<R: std::io::Read + Send + 'static>(
    stream: R,
    end: PumpEnd,
    shutting_down: std::sync::Arc<AtomicBool>,
) -> Receiver<String> {
    let (tx, rx) = mpsc::sync_channel::<String>(MAX_QUEUED_STDOUT_FRAMES);
    let _ = crate::supervisor::spawn_once("sidecar-stdout", "sidecar stdout pump", move || {
        let mut reader = BufReader::new(stream);
        loop {
            match read_bounded_line(&mut reader, MAX_SIDECAR_FRAME_BYTES) {
                Ok(Some(line)) => {
                    if line.trim().is_empty() {
                        continue;
                    }
                    match tx.try_send(line) {
                        Ok(()) => {}
                        Err(TrySendError::Disconnected(_)) => return,
                        Err(TrySendError::Full(_)) => {
                            if shutting_down.load(Ordering::Acquire) {
                                continue;
                            }
                            if end.overflow() {
                                return;
                            }
                        }
                    }
                }
                Ok(None) => {
                    end.ended();
                    return;
                }
                Err(_) => {
                    end.fault();
                    return;
                }
            }
        }
    });
    rx
}

/// Clean-shutdown escalation ladder, factored out of [`Drop for Sidecar`]
/// because it is testable against arbitrary children.
///
/// 1. Close stdin. The harness's documented clean shutdown is EOF on its
///    request stream; an honorable child exits on its own.
/// 2. Wait up to `grace` for that exit.
/// 3. Kill whatever is left of its process *group*, so neither a wedged child
///    nor a helper an honorable one forked can leak past its owner.
///
/// Step 3 is [`crate::procguard::Registration::stop_and_reap`] and not a bare
/// [`Child::kill`] on purpose. A `manvi serve` that forks a helper is the whole
/// reason `procguard` puts each child in a group of its own, and this was the
/// one shutdown path that never used it: observed with a stub harness whose
/// helper survived the test binary that started it, reparented to init.
///
/// Returns whether the child was confirmed reaped: only then is anything it
/// was using safe to remove.
fn shutdown_child<W>(
    child: &mut Child,
    stdin: Option<W>,
    grace: Duration,
    guard: &crate::procguard::Registration,
) -> bool {
    // Dropping the write end is what sends EOF; there is no explicit close.
    drop(stdin);
    match guard.stop_and_reap(child, grace) {
        Ok(_) => true,
        Err(why) => {
            log::warn!(target: "harness", "could not confirm the sidecar child was reaped: {why}");
            false
        }
    }
}

impl Sidecar {
    /// Stops the child: closes stdin (its documented clean shutdown), waits
    /// the grace, then kills its process group. Idempotent, and what makes
    /// every call still waiting on this child see it exit instead of running
    /// out its own deadline.
    fn terminate(&self) {
        self.terminate_within(self.shutdown_grace);
    }

    /// [`Self::terminate`] with the child's grace given: zero kills at once.
    fn terminate_within(&self, grace: Duration) {
        // Before the child lock, which the grace holds: a pump that overflowed
        // first would queue on that lock and stop reading for the whole grace.
        self.shutting_down.store(true, Ordering::Release);
        let stdin = self
            .stdin
            .try_lock()
            .ok()
            .and_then(|mut stdin| stdin.take());
        match &self.peer {
            Peer::Child { child, guard } => {
                let mut child = relock(child);
                let reaped = shutdown_child(&mut child, stdin, grace, guard);
                // After the reap, never before: the child may be using it until
                // it is gone. A child that could not be confirmed gone keeps
                // its directory for the next sweep.
                if let Some(scratch) = &self.scratch {
                    if reaped {
                        scratch.remove();
                    } else if let Some(path) = scratch.path() {
                        log::warn!(target: "harness", "kept harness state dir {}: its child was not confirmed reaped", path.display());
                    }
                }
            }
            // A hosted server is disconnected from, never stopped: it holds
            // runs that are meant to outlive this connection. Ending them is
            // an explicit request ([`Sidecar::stop_hosted_runs`]).
            #[cfg(unix)]
            Peer::Hosted(hosted) => {
                drop(stdin);
                let _ = hosted.stream.shutdown(std::net::Shutdown::Both);
                hosted::observe_detached(hosted.conn_id);
            }
        }
    }

    /// The stdio child, for tests that watch it.
    #[cfg(test)]
    fn child(&self) -> &std::sync::Arc<Mutex<Child>> {
        match &self.peer {
            Peer::Child { child, .. } => child,
            #[cfg(unix)]
            Peer::Hosted(_) => panic!("a hosted connection has no child"),
        }
    }

    /// Whether this is a connection to a hosted server.
    fn is_hosted(&self) -> bool {
        match &self.peer {
            Peer::Child { .. } => false,
            #[cfg(unix)]
            Peer::Hosted(_) => true,
        }
    }

    /// Asks a hosted server to stop every run and waits a bounded time for
    /// them to end. The explicit end of the runs a quit chose to stop; a plain
    /// disconnect leaves them. `Ok` carries the ids that were still ending.
    fn stop_hosted_runs(&self) -> Result<Vec<String>, HarnessError> {
        if !self.is_hosted() {
            return Ok(Vec::new());
        }
        let wait = hosted::STOP_ALL_WAIT;
        let raw = self.call(
            OP_SERVE_STOP_ALL,
            Some(serde_json::json!({"wait_ms": wait.as_millis() as u64})),
            wait + ADVERTISED_DEADLINE_MARGIN,
        )?;
        #[derive(serde::Deserialize)]
        struct Stopped {
            #[serde(default)]
            pending: Vec<String>,
        }
        serde_json::from_value::<Stopped>(raw)
            .map(|stopped| stopped.pending)
            .map_err(|e| HarnessError::Protocol(format!("could not decode serve.stop_all: {e}")))
    }

    /// True when this child may host a session that a kill would take with it.
    fn hosts_sessions(&self) -> bool {
        !relock(&self.hosted).is_empty()
    }

    /// The runs this child may host.
    fn hosted_runs(&self) -> Vec<String> {
        let mut runs: Vec<String> = relock(&self.hosted).iter().cloned().collect();
        runs.sort();
        runs
    }

    /// Forgets runs that have ended without a `managed.stop` the child answered
    /// (they ended by themselves, or the app recorded their end), so a child
    /// holding only those is not kept alive for them.
    fn forget_runs(&self, ended: &[String]) {
        let mut hosted = relock(&self.hosted);
        for run in ended {
            hosted.remove(run);
        }
    }

    /// The child sent something, an answer to a call that already gave up
    /// included: whatever stall it was in is over.
    fn note_answered(&self) {
        *relock(&self.stall) = Stall::default();
    }

    /// Counts a timeout of a call issued at `issued`, and returns how many
    /// have been counted since the child last answered, and for how long.
    fn note_timeout(&self, issued: Instant, now: Instant) -> (u32, Duration) {
        relock(&self.stall).count_timeout(issued, now)
    }

    /// The longest a managed op may legitimately take on this child: its own
    /// advertised deadline or, without one, the table's. A child that has been
    /// quiet for longer than this has outlasted every call it could be busy
    /// with. Mavi threads count only on a child that serves them.
    fn longest_managed_deadline(&self) -> Duration {
        let mavi = [OP_MAVI_START, OP_MAVI_STOP]
            .into_iter()
            .filter(|op| serves(&self.hello, op));
        MANAGED_OPS
            .into_iter()
            .chain(mavi)
            .map(|op| advertised_timeout(&self.hello, op).unwrap_or_else(|| op_deadline(op)))
            .max()
            .unwrap_or(DEFAULT_CALL_TIMEOUT)
    }

    /// Keeps `hosted` true to the wire: a prepare that went out may have
    /// started a session whatever happens to its answer, and only an answered
    /// stop (or a refused prepare) says there is none.
    fn note_managed(
        &self,
        op: &str,
        params: Option<&Value>,
        outcome: Option<&Result<Value, HarnessError>>,
    ) {
        let Some(run) = params.and_then(|p| p.get("id")).and_then(Value::as_str) else {
            return;
        };
        let mut hosted = relock(&self.hosted);
        match (op, outcome) {
            ("work.runs.managed.prepare", None) => {
                hosted.insert(run.to_string());
            }
            ("work.runs.managed.prepare", Some(Err(HarnessError::Refused(_))))
            | ("work.runs.managed.stop", Some(Ok(_) | Err(HarnessError::Refused(_)))) => {
                hosted.remove(run);
            }
            _ => {}
        }
    }

    /// [`Self::note_managed`] for a Mavi thread, kept as [`mavi_key`]. An
    /// answered poll can also say that it is over.
    fn note_mavi(
        &self,
        op: &str,
        params: Option<&Value>,
        outcome: Option<&Result<Value, HarnessError>>,
    ) {
        if !op.starts_with("work.mavi.") {
            return;
        }
        let Some(session) = params
            .and_then(|p| p.get("session_id"))
            .and_then(Value::as_str)
        else {
            return;
        };
        let says =
            |answer: &Value, field: &str| answer.get(field).and_then(Value::as_bool) == Some(true);
        let over = match (op, outcome) {
            (OP_MAVI_START, None) => {
                relock(&self.hosted).insert(mavi_key(session));
                return;
            }
            (OP_MAVI_START | OP_MAVI_STOP, Some(Err(HarnessError::Refused(_)))) => true,
            (OP_MAVI_STOP, Some(Ok(answer))) => says(answer, "ok"),
            (OP_MAVI_POLL, Some(Ok(answer))) => says(answer, "ended"),
            _ => false,
        };
        if over {
            relock(&self.hosted).remove(&mavi_key(session));
        }
    }

    /// Files lines the lease holder read, or hands back the one that is `id`'s.
    fn next_for(&self, id: &str, remaining: Duration, response_bytes: &mut usize) -> Inbound {
        if let Some(line) = relock(&self.inbox.mail)
            .get_mut(id)
            .and_then(VecDeque::pop_front)
        {
            return Inbound::Line(line);
        }
        let slice = remaining.min(INBOX_SLICE);
        match self.inbox.rx.try_lock() {
            Ok(rx) => match rx.recv_timeout(slice) {
                Ok(raw) => {
                    *response_bytes += raw.len() + 1;
                    // Any frame says the child is alive and talking, whoever
                    // it was for, including a late answer nobody waits for.
                    self.note_answered();
                    match serde_json::from_str::<Value>(&raw)
                        .ok()
                        .and_then(|v| v.get("id").and_then(Value::as_str).map(String::from))
                    {
                        Some(owner) if owner == id => Inbound::Line(raw),
                        Some(owner) => {
                            if let Some(mailbox) = relock(&self.inbox.mail).get_mut(&owner) {
                                mailbox.push_back(raw);
                                self.inbox.arrived.notify_all();
                            }
                            Inbound::Idle
                        }
                        None => Inbound::Idle,
                    }
                }
                Err(RecvTimeoutError::Timeout) => Inbound::Idle,
                Err(RecvTimeoutError::Disconnected) => Inbound::Closed,
            },
            Err(std::sync::TryLockError::Poisoned(p)) => match p.into_inner().recv_timeout(slice) {
                Err(RecvTimeoutError::Disconnected) => Inbound::Closed,
                _ => Inbound::Idle,
            },
            Err(std::sync::TryLockError::WouldBlock) => {
                let mail = relock(&self.inbox.mail);
                if !mail.get(id).is_some_and(|m| !m.is_empty()) {
                    drop(
                        self.inbox
                            .arrived
                            .wait_timeout(mail, slice)
                            .unwrap_or_else(std::sync::PoisonError::into_inner),
                    );
                }
                Inbound::Idle
            }
        }
    }

    fn call(
        &self,
        op: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, HarnessError> {
        let id = (self.next_id.fetch_add(1, Ordering::AcqRel) + 1).to_string();
        let line = serde_json::to_string(&Request {
            id: id.clone(),
            op: op.to_string(),
            params: params.clone(),
        })
        .map_err(|e| HarnessError::Protocol(format!("could not encode {} request: {}", op, e)))?;

        if line.len() > MAX_REQUEST_BYTES {
            return Err(HarnessError::Protocol(format!(
                "{} request is {} bytes, past this client's {} byte cap",
                op,
                line.len(),
                MAX_REQUEST_BYTES
            )));
        }

        // Registered before the write, so the answer cannot beat its mailbox.
        relock(&self.inbox.mail).insert(id.clone(), VecDeque::new());
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        let _registered = Registered {
            sidecar: self,
            id: id.clone(),
        };
        self.note_managed(op, params.as_ref(), None);
        self.note_mavi(op, params.as_ref(), None);
        let outcome = self
            .write_request_line(&line, op)
            .and_then(|()| self.await_answer(op, &id, timeout));
        self.note_managed(op, params.as_ref(), Some(&outcome));
        self.note_mavi(op, params.as_ref(), Some(&outcome));
        if matches!(&outcome, Ok(_) | Err(HarnessError::Refused(_))) {
            self.note_answered();
        }
        outcome
    }

    /// Whether the child is known to have exited. Never waits for the child
    /// lock, which [`Sidecar::terminate`] holds for its whole grace: a busy lock
    /// is "not known", and the caller keeps waiting on the channel, which
    /// closes when the shutdown is over. A call must honour its own deadline.
    fn child_known_exited(&self) -> bool {
        match &self.peer {
            Peer::Child { child, guard } => match child.try_lock() {
                Ok(mut child) => guard.exited(&mut child),
                Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                    guard.exited(&mut poisoned.into_inner())
                }
                Err(std::sync::TryLockError::WouldBlock) => false,
            },
            // The server is not ours to wait on; its process is the evidence.
            // Until it has said who it is, the closing connection is.
            #[cfg(unix)]
            Peer::Hosted(hosted) => hosted.identity.get().is_some_and(|(pid, stamp)| {
                crate::workbench::process_birth::running_since(*pid, *stamp)
                    == crate::workbench::process_birth::Liveness::Gone
            }),
        }
    }

    fn await_answer(&self, op: &str, id: &str, timeout: Duration) -> Result<Value, HarnessError> {
        let deadline = Instant::now() + timeout;
        let mut response_bytes = 0usize;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(HarnessError::Timeout(format!(
                    "{} did not answer within {:?}; the harness was left running and the call \
                     can be retried{}",
                    op,
                    timeout,
                    self.stderr_hint()
                )));
            }
            match self.next_for(id, remaining, &mut response_bytes) {
                Inbound::Idle => {
                    // A child that died while a helper it forked still holds
                    // its stdout open never closes the channel; its exit status
                    // is the evidence, and every waiter fails on it at once.
                    if self.child_known_exited() {
                        return Err(HarnessError::Unavailable(format!(
                            "sidecar exited during {}{}",
                            op,
                            self.stderr_hint()
                        )));
                    }
                    // Every line this call read counts, including noise: a
                    // flood of unattributable lines is just as much a wedged
                    // child as one oversized frame.
                    if response_bytes > MAX_RESPONSE_TOTAL_BYTES {
                        return Err(HarnessError::Protocol(format!(
                            "{} streamed {} bytes past this client's {} byte \
                             response budget{}",
                            op,
                            response_bytes,
                            MAX_RESPONSE_TOTAL_BYTES,
                            self.stderr_hint()
                        )));
                    }
                }
                Inbound::Closed => {
                    return Err(HarnessError::Unavailable(format!(
                        "sidecar exited during {}{}",
                        op,
                        self.stderr_hint()
                    )))
                }
                Inbound::Line(raw) => match classify_line(&raw, id) {
                    LineOutcome::Ignore => continue,
                    LineOutcome::Answer(response) => {
                        if !response.ok {
                            return Err(HarnessError::Refused(response.error.unwrap_or(
                                WireError {
                                    code: "E_INTERNAL".into(),
                                    message: format!("{} failed without an error body", op),
                                    retryable: false,
                                },
                            )));
                        }
                        return Ok(response.result.unwrap_or(Value::Null));
                    }
                    // Addressed to this very call yet undecodable: the
                    // protocol itself is broken and retrying cannot help.
                    LineOutcome::Fault(message) => return Err(HarnessError::Protocol(message)),
                },
            }
        }
    }

    /// Sends one encoded request line to the child under a deadline.
    ///
    /// `write_all` on the child's stdin blocks once the kernel pipe buffer is
    /// full, and nothing in this process can drain it — only the child can.
    /// Running the write on a worker thread and bounding the wait with
    /// `recv_timeout` (the same shape the read loop uses below) keeps a wedged
    /// child from holding this thread, and with it the global slot lock, past
    /// [`WRITE_DEADLINE`].
    ///
    /// On a stall the pipe handle stays with the stuck worker; it unblocks
    /// with EPIPE when [`Drop for Sidecar`] kills the child. The handle is
    /// *not* restored here, so every later call fails fast with
    /// "stdin closed" and the [`HarnessError::Unavailable`] returned drops the
    /// sidecar so a fresh one respawns.
    fn write_request_line(&self, line: &str, op: &str) -> Result<(), HarnessError> {
        let hint = self.stderr_hint();
        // Held for the whole write: two callers must not interleave one line,
        // and a stalled write is bounded by `write_deadline` below.
        let mut slot = relock(&self.stdin);
        let mut stdin = slot
            .take()
            .ok_or_else(|| HarnessError::Unavailable("sidecar stdin closed".into()))?;
        let mut payload = line.as_bytes().to_vec();
        payload.push(b'\n');
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let outcome = stdin
                .write_all(&payload)
                .and_then(|()| stdin.flush())
                .map_err(|e| e.to_string());
            // After a timeout nobody is left receiving; sending anyway is what
            // lets the worker drop the pipe handle and finish once the child's
            // death unblocks the write.
            let _ = tx.send((stdin, outcome));
        });
        match rx.recv_timeout(self.write_deadline) {
            Ok((returned, Ok(()))) => {
                *slot = Some(returned);
                Ok(())
            }
            Ok((_, Err(e))) => Err(HarnessError::Unavailable(format!(
                "sidecar stdin closed during {}: {}{}",
                op, e, hint
            ))),
            Err(RecvTimeoutError::Timeout) => Err(HarnessError::Unavailable(format!(
                "sidecar did not accept {} within {:?}; its stdin write stalled \
                 and the connection is dropped{}",
                op, self.write_deadline, hint
            ))),
            Err(RecvTimeoutError::Disconnected) => Err(HarnessError::Unavailable(format!(
                "sidecar stdin writer stopped during {}{}",
                op, hint
            ))),
        }
    }

    fn stderr_hint(&self) -> String {
        #[cfg(unix)]
        if let Peer::Hosted(hosted) = &self.peer {
            let said = hosted::log_tail(&hosted.log);
            return if said.is_empty() {
                String::new()
            } else {
                format!(
                    " (last diagnostic: {})",
                    crate::engine::budget::truncate_chars_ellipsis(&said, 200)
                )
            };
        }
        let tail = self
            .stderr
            .lock()
            .map(|t| t.iter().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        match tail.last() {
            Some(last) if !last.is_empty() => {
                format!(
                    " (last diagnostic: {})",
                    crate::engine::budget::truncate_chars_ellipsis(last, 200)
                )
            }
            _ => String::new(),
        }
    }
}

/// What one raw sidecar stdout line means for the call waiting on it.
#[derive(Debug)]
enum LineOutcome {
    /// Log chatter, an undecodable line, or a response to some other call:
    /// none of these implicate the protocol, so the caller keeps waiting
    /// within its deadline instead of faulting a healthy sidecar.
    Ignore,
    /// The answer to this call.
    Answer(Response),
    /// A line addressed to this very call yet unparseable: the protocol
    /// itself is broken and the sidecar must be dropped.
    Fault(String),
}

/// Pure decision core of the read loop, so the ignore-vs-fault policy is
/// unit-testable without spawning a child.
fn classify_line(raw: &str, expected_id: &str) -> LineOutcome {
    match serde_json::from_str::<Response>(raw) {
        Ok(response) => {
            if response.id == expected_id {
                LineOutcome::Answer(response)
            } else {
                // Serial dispatch means a foreign id is either a leftover from
                // an earlier call or harness noise; it is not ours to act on.
                LineOutcome::Ignore
            }
        }
        Err(e) => {
            // Only treat the line as a breach when it carries OUR id: that is
            // the harness answering us in a shape we cannot read. Anything
            // else (plain text, partial JSON, other ids) stays noise.
            let addressed_to_us = serde_json::from_str::<Value>(raw)
                .ok()
                .and_then(|v| v.get("id").and_then(Value::as_str).map(String::from))
                .is_some_and(|id| id == expected_id);
            if addressed_to_us {
                LineOutcome::Fault(format!(
                    "sidecar answered {} with an undecodable response ({}): {}",
                    expected_id,
                    e,
                    crate::engine::budget::truncate_chars_ellipsis(raw, 200)
                ))
            } else {
                LineOutcome::Ignore
            }
        }
    }
}

#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;

/// Prepares an isolated, transient state directory for `manvi serve`.
///
/// MANVI creates SQLite and runtime state on disk. A user's home directory
/// is not ours to touch and is visible to any other process running as the
/// local user; this per-boot directory is process-unique, private
/// (`0o700` on Unix), and refuses to traverse a symlink at its own path.
/// The sidecar that made it removes it once its child is reaped
/// ([`Sidecar::terminate`]); one a process left behind (a hook exits without
/// running destructors, a crash runs none) is removed by a later process's
/// first spawn ([`sweep_stale_scratch_once`]), which keeps anything it cannot
/// prove is a dead process's own.
fn scratch_dir() -> Result<PathBuf, HarnessError> {
    let unique = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
            .hash(&mut hasher);
        // Two spawns in one clock tick must not share a name: the sequence
        // number is what tells them apart.
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        SEQUENCE.fetch_add(1, Ordering::Relaxed).hash(&mut hasher);
        format!("{}-{:016x}", std::process::id(), hasher.finish())
    };
    create_scratch_under(&scratch_root(), &unique)
        .map_err(|e| HarnessError::Unavailable(format!("could not prepare harness state dir: {e}")))
}

/// Where scratch directories live: the temp directory, or in a test the root it
/// bound ([`bind_test_scratch_root`]).
fn scratch_root() -> PathBuf {
    #[cfg(test)]
    if let Some(root) = TEST_SCRATCH_ROOT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
    {
        return root;
    }
    std::env::temp_dir()
}

/// The root last swept, so each root is swept by the first spawn that uses it
/// and a hook process pays for one directory read, not one per spawn.
static SWEPT_ROOT: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Removes the stale scratch directories under [`scratch_root`] the first time
/// a spawn uses that root. A sweep that fails is logged and never fails the
/// spawn: it is housekeeping, not part of starting a sidecar.
fn sweep_stale_scratch_once() {
    let root = scratch_root();
    {
        let mut swept = relock(&SWEPT_ROOT);
        if swept.as_deref() == Some(root.as_path()) {
            return;
        }
        *swept = Some(root.clone());
    }
    scratch::sweep_stale(&root, scratch::current_uid(), scratch::pid_alive);
}

/// Creates `<root>/gitpulse-harness-<unique>` fail-closed: refuses an
/// existing symlink at the target path, creates the directory privately on
/// Unix, and never follows someone else's pre-planted entry. Factored with
/// the root as a parameter so the refusal and privacy behavior are testable
/// without touching the real temp directory.
fn create_scratch_under(root: &std::path::Path, unique: &str) -> Result<PathBuf, String> {
    let dir = root.join(format!("gitpulse-harness-{unique}"));

    // symlink_metadata never follows the final component, so a symlink
    // planted at `dir` is detected even though it may point somewhere
    // innocuous. Any other pre-existing entry also fails closed below via
    // create_dir's AlreadyExists error.
    if let Ok(meta) = std::fs::symlink_metadata(&dir) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing {}: a symlink is planted at the harness state path",
                dir.display()
            ));
        }
    }

    #[cfg(unix)]
    {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("could not create {}: {}", dir.display(), e))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(&dir)
            .map_err(|e| format!("could not create {}: {}", dir.display(), e))?;
    }
    Ok(dir)
}

const MANVI_BIN_ENV: &str = "WAYLODE_MANVI_BIN";
const LEGACY_MANVI_BIN_ENV: &str = "GITPULSE_MANVI_BIN";
const MANVI_EXPLICIT_ENVS: &[&str] = &[MANVI_BIN_ENV, LEGACY_MANVI_BIN_ENV];

/// Resolves the `manvi` binary (cached, including negative answers).
///
/// Order: test override → `WAYLODE_MANVI_BIN` / `GITPULSE_MANVI_BIN` (refuse if set
/// but missing or not executable) → saved config → `WAYLODE_BIN_DIR` →
/// `current_exe().parent()` → `app_bin_dir_path()` → shared PATH + GUI-fallback search.
pub fn resolve_binary() -> Option<String> {
    #[cfg(test)]
    if test_binary_absent() {
        return None;
    }
    #[cfg(test)]
    if let Some(explicit) = test_binary_override() {
        return Some(explicit);
    }
    match crate::tool_install::companion::check_explicit_env(MANVI_EXPLICIT_ENVS) {
        Ok(Some(resolved)) => return Some(resolved.path),
        // A path somebody typed is a statement: do not search past a typo or non-executable file.
        Err(_) => return None,
        Ok(None) => {}
    }
    crate::tool_install::companion::resolve_cached(ExternalTool::Manvi, || {
        resolve_binary_uncached().ok_or_else(resolve_binary_absence)
    })
    .ok()
}

/// Whether the Manvi started from `binary` with `handed` may go on answering. Both were
/// picked for the repositories that were open then; one opened since can be the one they
/// are in. Judged against all of them together: they only get more while the app runs, so
/// one Manvi is not replaced back and forth for two repositories.
fn may_answer(binary: &str, handed: &[PathBuf]) -> bool {
    if binary.is_empty() || !crate::engine::process::none_is_inside_known_repositories(handed) {
        return false;
    }
    #[cfg(test)]
    if test_binary_override().as_deref() == Some(binary) {
        return true;
    }
    // Only a person names one by a relative path.
    let path = Path::new(binary);
    !path.is_absolute() || crate::tool_install::companion::may_answer(ExternalTool::Manvi, path)
}

/// What `command` hands the Manvi it starts: the folders of its `PATH`, and the store Waylode
/// picked. A store the person named, or one of Waylode's own, is taken as it is.
fn handed_to(command: &Command) -> Vec<PathBuf> {
    let value = |wanted: &str| {
        command
            .get_envs()
            .find(|(name, _)| name.eq_ignore_ascii_case(wanted))
            .and_then(|(_, value)| value)
    };
    let mut handed: Vec<PathBuf> = value("PATH")
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .collect();
    let named = std::env::var_os("MANVI_STORE_BINARY");
    handed.extend(
        value("MANVI_STORE_BINARY")
            .filter(|store| named.as_deref() != Some(*store))
            .map(PathBuf::from)
            .filter(|store| !crate::tool_install::companion::is_in_own_folder(store)),
    );
    handed
}

/// Why there is no Manvi to start. One that is only inside a project counts as a failed
/// gate, never as a machine without Manvi, on which actions run unchecked.
fn no_binary() -> HarnessError {
    match there_but_not_used() {
        Some(message) => HarnessError::Unavailable(message),
        None => HarnessError::NotInstalled(resolve_binary_absence()),
    }
}

/// What to tell the person when a Manvi is there and Waylode doesn't use it.
pub(crate) fn there_but_not_used() -> Option<String> {
    #[cfg(test)]
    if test_binary_absent() {
        return None;
    }
    crate::tool_install::companion::there_but_not_used(ExternalTool::Manvi)
}

/// Uncached resolve used by the capability cache and by tool_install status.
pub fn resolve_binary_uncached() -> Option<String> {
    #[cfg(test)]
    if test_binary_absent() {
        return None;
    }
    #[cfg(test)]
    if let Some(explicit) = test_binary_override() {
        return Some(explicit);
    }
    crate::tool_install::companion::resolve_companion(
        crate::tool_install::companion::CompanionQuery {
            bin_name: "manvi",
            explicit_envs: MANVI_EXPLICIT_ENVS,
            managed: Some(ExternalTool::Manvi),
        },
    )
    .ok()
    .map(|resolved| resolved.path)
}

/// Why [`resolve_binary`] returned `None` — broken override vs absent.
pub fn resolve_binary_absence() -> String {
    if let Err(err) = crate::tool_install::companion::check_explicit_env(MANVI_EXPLICIT_ENVS) {
        return err.into_message();
    }
    if crate::tool_config::is_disabled(crate::tool_install::ExternalTool::Manvi) {
        return "manvi is disabled in GitPulse settings".into();
    }
    there_but_not_used().unwrap_or_else(not_installed_message)
}

/// Test seam: a binary path [`resolve_binary`] returns ahead of every real
/// lookup. A process-global env var would race with tests running in
/// parallel; this stays inside `cfg(test)` builds only.
#[cfg(test)]
static TEST_BINARY: Mutex<Option<String>> = Mutex::new(None);
#[cfg(test)]
static TEST_SCRATCH_ROOT: Mutex<Option<PathBuf>> = Mutex::new(None);
#[cfg(test)]
pub(crate) static SLOT_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Proof that the holder has serialized against every other sidecar-touching
/// test. Obtained only from [`test_serial`].
///
/// The sidecar is one process-global slot: a test that installs a recording or
/// refusing fake installs it for *every* thread. Two failure modes follow, and
/// this crate has seen both:
///
/// - the fake's canned verdict answers an unrelated test's real request, so
///   that test asserts against a response nobody meant it to get;
/// - the unrelated test's request lands first in the fake's recording file, so
///   the installing test parses the wrong frame and reads absent fields as
///   "the feature did not work".
///
/// The second one merely fails. The first can just as easily *pass* — an
/// "allow everything" fake makes a gating assertion succeed while proving
/// nothing — which is the failure this type exists to make unrepresentable.
/// Reentrant on the owning thread. It has to be: [`call_policy`] takes this
/// same guard on every test-build call, so a test that holds it across an
/// install-then-request sequence would otherwise deadlock against its own
/// request. `std::sync::ReentrantLock` is still unstable, so the depth count
/// below is the reentrancy.
#[cfg(test)]
pub(crate) struct SidecarTestGuard {
    /// `None` for a re-entry: the outermost guard on this thread owns the
    /// mutex and is what will release it.
    #[allow(dead_code)]
    outer: Option<std::sync::MutexGuard<'static, ()>>,
    /// The process's one environment lock, taken *before* the slot lock and
    /// released after it (fields drop in declaration order). Which binary a
    /// spawn finds is decided by the environment, so a sidecar test is an
    /// environment test; holding the environment lock here is what lets it
    /// borrow this guard as the serial for `bind_env` through `Deref` without a
    /// second lock that nothing else takes.
    env: crate::test_support::env::EnvGuard,
}

#[cfg(test)]
impl std::ops::Deref for SidecarTestGuard {
    type Target = crate::test_support::env::EnvGuard;

    fn deref(&self) -> &Self::Target {
        &self.env
    }
}

#[cfg(test)]
static SLOT_TEST_OWNER: Mutex<Option<(std::thread::ThreadId, usize)>> = Mutex::new(None);

#[cfg(test)]
fn slot_test_owner() -> std::sync::MutexGuard<'static, Option<(std::thread::ThreadId, usize)>> {
    SLOT_TEST_OWNER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The one way to touch the sidecar from a test.
///
/// Poison-tolerant: a panicking test must not wedge every later one, and the
/// data behind this lock is the emptiness of `()`.
#[cfg(test)]
pub(crate) fn test_serial() -> SidecarTestGuard {
    let env = crate::test_support::env::env_serial();
    let me = std::thread::current().id();
    {
        let mut owner = slot_test_owner();
        if let Some((thread, depth)) = owner.as_mut() {
            if *thread == me {
                *depth += 1;
                return SidecarTestGuard { outer: None, env };
            }
        }
    }
    // Not the owner: block for the real lock, then claim it. Ownership is
    // recorded only after acquisition, so no other thread can mistake itself
    // for the owner in the window between the two.
    let guard = SLOT_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot_test_owner() = Some((me, 1));
    SidecarTestGuard {
        outer: Some(guard),
        env,
    }
}

#[cfg(test)]
thread_local! {
    /// Set on a worker thread whose spawner holds [`test_serial`] and is
    /// blocked until the worker finishes.
    static SERIAL_LENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the calling thread currently holds [`test_serial`].
#[cfg(test)]
pub(crate) fn test_serial_held_here() -> bool {
    matches!(*slot_test_owner(), Some((thread, _)) if thread == std::thread::current().id())
}

/// Marks the calling (worker) thread as acting for a spawner that holds
/// [`test_serial`] and waits for it: [`call_policy`] then does not take the
/// serial again, which on another thread would block on the spawner forever.
/// `held` is the spawner's [`test_serial_held_here`]; a spawner that holds
/// nothing lends nothing, and its workers serialize at the lock as any test
/// thread does.
#[cfg(test)]
pub(crate) fn lend_test_serial(held: bool) -> LentSerial {
    LentSerial(SERIAL_LENT.with(|lent| lent.replace(held)))
}

#[cfg(test)]
pub(crate) struct LentSerial(bool);

#[cfg(test)]
impl Drop for LentSerial {
    fn drop(&mut self) {
        SERIAL_LENT.with(|lent| lent.set(self.0));
    }
}

#[cfg(test)]
impl Drop for SidecarTestGuard {
    fn drop(&mut self) {
        let mut owner = slot_test_owner();
        if let Some((_, depth)) = owner.as_mut() {
            *depth -= 1;
            if *depth == 0 {
                *owner = None;
            }
        }
        // Ownership is cleared while the mutex is still held, so the next
        // thread in cannot observe a stale owner: `self.outer` releases the
        // mutex after this scope ends.
        drop(owner);
    }
}

/// Installs a fake sidecar binary for the whole process.
///
/// Private, and reachable only through [`bind_test_binary`], for the reason
/// documented there.
#[cfg(test)]
fn set_test_binary(path: Option<String>) {
    let mut current = TEST_BINARY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *current = path;
}

/// A fake `manvi` installed for the whole process, removed when this is dropped.
///
/// The only way to install one, which is the point. Callers used to install the
/// override and clear it on the last line of the test body, so a test that
/// panicked before that line left a process-global path to a fake sidecar
/// installed — pointing into a `TempDir` that unwinding then deleted. Every
/// later test that reached the harness gate failed with `could not start
/// …/profile-sidecar: No such file or directory`, and that is how one slow test
/// became nineteen failures across seven unrelated modules, each of which looked
/// like an independent flake because it passed when run on its own.
///
/// Requiring the serial guard keeps the other half of the contract: without it,
/// "I forgot to serialize" is a silent race, and with it the same mistake does
/// not compile.
#[cfg(test)]
pub(crate) struct TestBinaryBinding;

#[cfg(test)]
impl Drop for TestBinaryBinding {
    fn drop(&mut self) {
        set_test_binary(None);
        TEST_BINARY_ABSENT.with(|absent| absent.set(false));
        // The slot as well as the path: a sidecar already spawned from the fake
        // would otherwise stay cached and answer the next test from a binary
        // that no longer exists.
        reset();
    }
}

#[cfg(test)]
pub(crate) fn bind_test_binary(
    _serial: &SidecarTestGuard,
    path: impl Into<String>,
) -> TestBinaryBinding {
    set_test_binary(Some(path.into()));
    // Any sidecar cached from an earlier binary answers for that binary, so the
    // slot is dropped on the way in as well as on the way out.
    reset();
    TestBinaryBinding
}

#[cfg(test)]
thread_local! {
    /// Makes [`resolve_binary`] find no `manvi` on this thread, as on a
    /// machine with none installed, until the binding is dropped: what a test of
    /// the no-harness answer needs on a host whose `PATH` has a `manvi` on it.
    ///
    /// Per thread, unlike the stand-in path: `resolve_binary` is also asked
    /// outside the sidecar funnel (`manvi_use`, `tool_install`, the hosted
    /// probe), by tests that do not take [`test_serial`], and none of those
    /// may be told "not installed" because another test is running. A request
    /// through the funnel resolves on the asking thread, and the slot reset
    /// below is covered by the serial guard the binding requires, so no other
    /// test can respawn a real sidecar under it.
    static TEST_BINARY_ABSENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn test_binary_absent() -> bool {
    TEST_BINARY_ABSENT.with(std::cell::Cell::get)
}

/// [`bind_test_binary`] for "no harness installed".
#[cfg(test)]
pub(crate) fn bind_no_binary(_serial: &SidecarTestGuard) -> TestBinaryBinding {
    set_test_binary(None);
    TEST_BINARY_ABSENT.with(|absent| absent.set(true));
    reset();
    TestBinaryBinding
}

/// Points scratch directories (and the sweep of them) at `root` for the whole
/// process, until this is dropped. Needs the serial guard for the reason
/// [`TestBinaryBinding`] does.
#[cfg(all(test, unix))]
pub(crate) struct TestScratchRoot;

#[cfg(all(test, unix))]
pub(crate) fn bind_test_scratch_root(
    _serial: &SidecarTestGuard,
    root: impl Into<PathBuf>,
) -> TestScratchRoot {
    *TEST_SCRATCH_ROOT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(root.into());
    TestScratchRoot
}

#[cfg(all(test, unix))]
impl Drop for TestScratchRoot {
    fn drop(&mut self) {
        *TEST_SCRATCH_ROOT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

#[cfg(test)]
fn test_binary_override() -> Option<String> {
    TEST_BINARY.lock().ok().and_then(|current| current.clone())
}

/// Reads one newline-terminated frame without ever buffering more than
/// `max` bytes: the buffer is fed chunk-by-chunk from `fill_buf`, so a
/// sidecar streaming gigabytes without a newline cannot balloon memory.
/// Semantics:
/// - `Ok(Some(line))` — a complete in-budget line (trailing newline stripped)
/// - `Ok(None)` — end of stream
/// - `Err` — a frame beyond `max` was seen, or the stream errored. An
///   oversized frame is a protocol fault, not a quiet EOF: the caller kills
///   the child and sets the respawn backoff rather than treating a hostile
///   stream as a clean exit. The remainder is drained only up to its newline.
fn read_bounded_line<R: BufRead>(reader: &mut R, max: usize) -> std::io::Result<Option<String>> {
    // The framing itself lives in `crate::ndjson`, shared with the MCP server's
    // stdin reader — the two needed the identical guarantee and only this one
    // had it. The `io::Result` shape is kept because this module's callers key
    // on it to kill the child and set the respawn backoff.
    use crate::ndjson::FrameError;
    crate::ndjson::read_frame(reader, max).map_err(|error| match error {
        FrameError::Io(io) => io,
        FrameError::TooLong(cap) => std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("sidecar frame exceeds the {cap} byte cap"),
        ),
        FrameError::NotUtf8 => {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "sidecar sent non-UTF8")
        }
    })
}

/// "Where we looked for `manvi`", read back from the lookup that did the
/// looking.
///
/// The literal this replaced named only `~/.local/bin` while
/// [`resolve_binary`] searched five directories, so it sent anyone whose
/// `manvi` sat in a Homebrew or toolchain bin to check the wrong place. A
/// hand-written list of search locations goes stale the moment one is added;
/// deriving it means the message cannot disagree with the search.
fn not_installed_message() -> String {
    let searched = crate::engine::process::external_tool_fallback_dirs()
        .iter()
        .map(|dir| dir.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    format!("no `manvi` binary on PATH, in {searched}, or named by {MANVI_BIN_ENV} / {LEGACY_MANVI_BIN_ENV}")
}

/// The model the host selected for this Manvi session. Frozen into the
/// child's environment at spawn; changing it requires retiring the process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ModelSelection {
    /// A model on an OpenAI-compatible server on this machine.
    Local { base_url: String, model: String },
    /// A Claude model through Anthropic's API, billed to the account the
    /// machine's `anthropic-account` registry chooses (see
    /// [`super::anthropic_account`]), or else to the key saved in GitPulse's
    /// Keychain entry (see [`super::claude_key`]).
    Claude { model: String },
}

/// How a Claude-selected `manvi serve` gets its one credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ClaudeCredential {
    /// The key saved in GitPulse's own Keychain entry. Handed to Manvi over a
    /// pipe descriptor ([`attach_claude_key`]), never through its
    /// environment. Used only when the machine has no `~/.anthropic-accounts`
    /// registry.
    Key(String),
    /// The registry's chosen account. `manvi` is launched through
    /// `anthropic-account exec --credential-fd`, which reads that account's key
    /// and hands it to `manvi` on an inherited pipe (the workspace id of the
    /// same organisation stays in the environment, it is not secret), then
    /// execs `manvi`. GitPulse never sees the key.
    Account { program: PathBuf, home: PathBuf },
}

/// Whether a harness's own account of what it withholds from its children
/// covers the Claude key. Absent is not a promise: a build that predates the
/// fields omits them, and it does not withhold.
fn withholds_claude_key(withholds: Option<bool>, withheld: Option<&[String]>) -> bool {
    withholds == Some(true)
        && withheld.is_some_and(|names| names.iter().any(|name| name == CLAUDE_KEY_ENV))
}

/// Whether a `manvi version --json` answer says this Manvi reads its provider
/// credential from the descriptor named by `MANVI_CREDENTIAL_FD` ("credential fd
/// v1"). Absent is not a promise: an older Manvi reads only its environment.
fn accepts_credential_fd(version: &Value) -> bool {
    version
        .get("accepts_credential_fd")
        .and_then(Value::as_u64)
        .is_some_and(|protocol| protocol >= 1)
}

/// The variable naming the descriptor Manvi reads its credentials from.
const CREDENTIAL_FD_ENV: &str = "MANVI_CREDENTIAL_FD";
/// The variable selecting Manvi's PR review LLM provider. Stripped from ambient
/// env and pinned by `sidecar_command` to match the active `ModelSelection`.
const MANVI_PR_REVIEW_PROVIDER_ENV: &str = "MANVI_PR_REVIEW_PROVIDER";
/// The descriptor number the pipe has in Manvi (the first after stdio).
#[cfg(unix)]
const CREDENTIAL_FD: std::os::fd::RawFd = 3;

/// Gives `command` the saved Claude key without putting it in its environment.
///
/// The key travels as one JSON object on a pipe that is already written and
/// closed, inherited by the child as descriptor 3 and named by the
/// non-secret `MANVI_CREDENTIAL_FD`. The environment of a process is readable
/// by other processes of the same user, and by a sandboxed lane on macOS through
/// `sysctl KERN_PROCARGS2`; a descriptor is not. Only `ClaudeCredential::Key`
/// travels this way: a registry account is launched through `anthropic-account
/// exec` and carries no key from here. The command owns the parent's copy of the
/// read end, so dropping it after `spawn` closes it.
#[cfg(unix)]
fn attach_claude_key(
    command: &mut Command,
    claude: Option<&ClaudeCredential>,
) -> Result<(), HarnessError> {
    let Some(ClaudeCredential::Key(key)) = claude else {
        return Ok(());
    };
    let payload = serde_json::to_vec(&serde_json::json!({ CLAUDE_KEY_ENV: key }))
        .map_err(|e| HarnessError::Unavailable(format!("could not encode the Claude key: {e}")))?;
    let read = crate::procguard::pipe_holding(&payload).map_err(|e| {
        HarnessError::Unavailable(format!("could not hand Manvi your Claude key: {e}"))
    })?;
    crate::procguard::inherit_fd_at(command, read, CREDENTIAL_FD);
    command.env(CREDENTIAL_FD_ENV, CREDENTIAL_FD.to_string());
    Ok(())
}

/// There is no descriptor to inherit that a Windows child reads the same way, so
/// the saved key is refused rather than put in the environment.
#[cfg(not(unix))]
fn attach_claude_key(
    _command: &mut Command,
    claude: Option<&ClaudeCredential>,
) -> Result<(), HarnessError> {
    match claude {
        Some(ClaudeCredential::Key(_)) => Err(HarnessError::Unavailable(
            "Waylode cannot hand Manvi your saved Claude key on this platform without \
             putting it in Manvi's environment, which other local processes can read"
                .into(),
        )),
        _ => Ok(()),
    }
}

/// A one-shot `manvi <args>` the host asks a question with: the environment
/// cleared and rebuilt from [`sidecar_ambient_env`] (the same set a worker
/// gets, so a `MANVI_*` setting that would shadow Manvi's config is visible to
/// the question), and run from the temp directory so no checkout's own
/// settings are read. The one owner of that shape for `manvi version --json`
/// and `manvi use`.
pub(crate) fn manvi_probe_command(binary: &str, args: &[&str]) -> Command {
    let mut probe = Command::new(binary);
    probe.args(args).env_clear();
    for (name, value) in sidecar_ambient_env(std::env::vars_os()) {
        probe.env(name, value);
    }
    probe.current_dir(std::env::temp_dir());
    probe
}

/// The Claude credential for a spawn of `binary`, or why it may not have one.
///
/// Manvi runs a model-driven tool loop in a repository the user may not trust,
/// and everything that loop starts (git and its hooks, verifiers, coding
/// agents) must not inherit a paid credential. Manvi promises that in `manvi
/// version --json` before the process exists, so the promise is checked first
/// and the key read only once it holds. The handshake checks it again from the
/// running process.
///
/// A machine with an `~/.anthropic-accounts` registry gets its chosen account
/// (key and workspace together); a registry that cannot be read is an error,
/// never a quiet fall back to GitPulse's own key, which may belong to another
/// organisation.
fn claude_credential_for(binary: &str) -> Result<ClaudeCredential, HarnessError> {
    claude_credential_with(
        binary,
        super::anthropic_account::detect,
        super::claude_key::Keychain::system,
    )
}

/// [`claude_credential_for`] with the registry lookup and the Keychain passed
/// in. The Keychain is asked for only after the registry says there is none, and
/// only through `keychain`, which refuses a process that is not the app.
fn claude_credential_with(
    binary: &str,
    detect: impl FnOnce() -> super::anthropic_account::Detection,
    keychain: impl FnOnce() -> Result<super::claude_key::Keychain, String>,
) -> Result<ClaudeCredential, HarnessError> {
    let probe = manvi_probe_command(binary, &["version", "--json"]);
    let run = crate::engine::process::run_bounded_capped(
        probe,
        "manvi version",
        Duration::from_secs(10),
        None,
        64 * 1024,
    )
    .and_then(|run| run.require_complete("manvi version"))
    .map_err(|e| {
        HarnessError::Unavailable(format!(
            "could not ask `{binary}` what it withholds: {e}",
            e = e.message()
        ))
    })?;
    let version: Value = serde_json::from_slice(&run.stdout).unwrap_or(Value::Null);
    let withheld: Option<Vec<String>> = version
        .get("withheld_provider_env")
        .and_then(|names| serde_json::from_value(names.clone()).ok());
    if !run.success
        || !withholds_claude_key(
            version
                .get("withholds_provider_credentials")
                .and_then(Value::as_bool),
            withheld.as_deref(),
        )
    {
        return Err(HarnessError::Unavailable(format!(
            "`{binary}` does not promise to keep {CLAUDE_KEY_ENV} from the programs it starts, \
             so GitPulse will not give it your Claude API key. Update Manvi."
        )));
    }
    // Both routes hand the key over a descriptor (the saved key from here, a
    // registry account through `anthropic-account exec --credential-fd`), so
    // only a Manvi that reads one may have either; no key is read until then.
    if !accepts_credential_fd(&version) {
        return Err(HarnessError::Unavailable(
            "Update Manvi: this version can only receive your Claude key through its \
             environment, which other local processes can read"
                .into(),
        ));
    }
    match detect() {
        super::anthropic_account::Detection::Found { program, home, .. } => {
            return Ok(ClaudeCredential::Account { program, home })
        }
        super::anthropic_account::Detection::Broken(why) => {
            return Err(HarnessError::Unavailable(format!(
                "Manvi is set to use Claude, but the Anthropic account registry could not be \
                 read: {why}"
            )))
        }
        super::anthropic_account::Detection::Absent => {}
    }
    let keychain = keychain().map_err(HarnessError::Unavailable)?;
    keychain
        .load()
        .map_err(|e| HarnessError::Unavailable(e.into_message()))?
        .map(ClaudeCredential::Key)
        .ok_or_else(|| {
            HarnessError::Unavailable(
                "Manvi is set to use Claude, but no Claude API key is saved and no \
                 ~/.anthropic-accounts registry is set up. Add a key in the Manvi pane, or \
                 switch Manvi back to a local model."
                    .into(),
            )
        })
}

/// Ambient variables the harness child may inherit.
///
/// Manvi runs a model-driven tool loop in a repository the user may not trust,
/// so it starts from an empty environment and receives only what it needs to
/// locate its tools, talk to the network and find the user's git and ssh
/// setup. Credentials (`GITHUB_TOKEN`, `AWS_*`, provider API keys) and
/// repository-redirecting `GIT_*` variables are absent by construction rather
/// than by a denylist that has to know every name. `MANVI_*` settings pass
/// unless they look like a secret. Names compare case-insensitively because
/// Windows environment names are.
fn sidecar_ambient_env(
    vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    const EXACT: &[&str] = &[
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "SHELL",
        "TMPDIR",
        "TMP",
        "TEMP",
        "LANG",
        "LANGUAGE",
        "TZ",
        "TERM",
        "SSH_AUTH_SOCK",
        "SSH_ASKPASS",
        "GIT_ASKPASS",
        "GIT_SSH",
        "GIT_SSH_COMMAND",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "ALL_PROXY",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "DBUS_SESSION_BUS_ADDRESS",
        "SYSTEMROOT",
        "SYSTEMDRIVE",
        "WINDIR",
        "COMSPEC",
        "PATHEXT",
        "USERPROFILE",
        "USERNAME",
        "APPDATA",
        "LOCALAPPDATA",
        "PROGRAMDATA",
        "PROGRAMFILES",
        "PROGRAMFILES(X86)",
        "PROGRAMW6432",
        "HOMEDRIVE",
        "HOMEPATH",
        "COMPUTERNAME",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
        "CLAUDE_CONFIG_DIR",
        "CLAUDE_SECURESTORAGE_CONFIG_DIR",
        "ANTIGRAVITY_HOME",
        "CODEX_HOME",
    ];
    const SECRET_SUFFIXES: &[&str] = &["_KEY", "_TOKEN", "_SECRET", "_PASSWORD", "_PASSPHRASE"];
    vars.filter(|(name, value)| {
        let Some(name) = name.to_str() else {
            return false;
        };
        let upper = name.to_ascii_uppercase();
        if upper == crate::tool_install::companion::WAYLODE_BIN_DIR_ENV {
            return !value.is_empty() && Path::new(value).is_absolute();
        }
        EXACT.contains(&upper.as_str())
            || upper.starts_with("LC_")
            || upper.starts_with("XDG_")
            || (upper.starts_with("MANVI_")
                // Only this app names the descriptor; an inherited one would
                // point Manvi at whatever that number happens to be here.
                && upper != CREDENTIAL_FD_ENV
                // Legacy bridge alias rejected by older manvi binaries at startup;
                // sidecar_command resolves and injects canonical MANVI_PROXY_BRIDGE_BINARY.
                && upper != crate::tool_install::companion::MANVI_PROXY_BRIDGE_BIN_ENV
                // Waylode pins the PR review provider to match the active
                // ModelSelection; an ambient shell override must never leak in.
                && upper != MANVI_PR_REVIEW_PROVIDER_ENV
                && !SECRET_SUFFIXES.iter().any(|suffix| upper.ends_with(suffix)))
    })
    .collect()
}

/// The `manvi serve` invocation, built separately so its environment can be
/// asserted without starting a sidecar.
///
/// `claude` is set only for a Claude selection, after
/// [`claude_credential_for`] has checked the binary's promise; it is the one
/// credential this child is ever given. For a registry account the command is
/// `anthropic-account exec ... -- <binary>`, which becomes `<binary>` under the
/// same pid.
fn sidecar_command(
    binary: &str,
    dir: &Path,
    selection: Option<&ModelSelection>,
    claude: Option<&ClaudeCredential>,
) -> Command {
    let mut command = match (selection, claude) {
        (
            Some(ModelSelection::Claude { .. }),
            Some(ClaudeCredential::Account { program, home }),
        ) => {
            let mut wrapped = Command::new(program);
            super::anthropic_account::exec_prefix(&mut wrapped, home, binary);
            wrapped
        }
        _ => Command::new(binary),
    };
    command.env_clear();
    for (name, value) in sidecar_ambient_env(std::env::vars_os()) {
        command.env(name, value);
    }
    command
        .args(["serve", "--posture", "host"])
        .current_dir(dir)
        // Both of these keep the harness out of the working tree: the first
        // stops it preparing a repository at all, the second keeps its state
        // out of whatever directory it did start in.
        .env("MANVI_HARNESS_INIT_ENABLED", "false")
        .env("MANVI_STATE_DIR", dir.join("state"))
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Resolving `manvi` itself is not enough: it shells out to `git` and to
    // whatever the repository's own tooling needs, and a GUI launch would
    // hand all of that the minimal `/usr/bin:/bin:/usr/sbin:/sbin`. Same
    // reason the capture seam extends it — a tool found only because we
    // searched the fallback dirs must not then fail to find its own.
    // Without the folders inside a repository: this one process judges all of them.
    if let Some(child_path) = crate::engine::process::companion_child_path() {
        command.env("PATH", child_path);
    }
    crate::engine::process::look_on_path_alone(&mut command);
    #[cfg(target_os = "linux")]
    match crate::tool_install::companion::resolve_manvi_proxy_bridge(Some(binary)) {
        Ok(resolved) => {
            command.env(
                crate::tool_install::companion::MANVI_PROXY_BRIDGE_BINARY_ENV,
                resolved.path,
            );
        }
        Err(crate::tool_install::companion::ProxyBridgeResolveError::InvalidExplicitEnv(
            crate::tool_install::companion::CompanionResolveError::InvalidExplicitEnv {
                value, ..
            },
        )) => {
            // Preserve an invalid explicit override (including from legacy
            // MANVI_PROXY_BRIDGE_BIN) under the canonical variable so manvi
            // fails closed rather than falling back to a sibling binary.
            command.env(
                crate::tool_install::companion::MANVI_PROXY_BRIDGE_BINARY_ENV,
                value,
            );
        }
        Err(_) => {}
    }
    // Always pin or clear model env. An ambient shell `MANVI_*` would otherwise
    // leak into a GUI-launched child and contradict the Local model servers card.
    match selection {
        Some(ModelSelection::Local { base_url, model }) => {
            command
                .env("MANVI_LLM_PROVIDER_DEFAULT", "local")
                .env(MANVI_PR_REVIEW_PROVIDER_ENV, "local")
                .env("MANVI_MODEL", model)
                .env("MANVI_LLM_LOCAL_BASE_URL", base_url)
                .env_remove("MANVI_LLM_LOCAL_MODEL")
                // A tier that names a provider applies on a local session too,
                // and so would a check's critic. Empty means the main model.
                .env("MANVI_LLM_TIER_ADVISOR", "")
                .env("MANVI_LLM_TIER_ADVISOR_FALLBACK", "");
        }
        Some(ModelSelection::Claude { model }) => {
            // No credential is set here: a saved key is attached after, over a
            // descriptor ([`attach_claude_key`]), and a registry account's key
            // is set by `anthropic-account exec`. Without one Manvi answers
            // "no credential for anthropic", the honest failure.
            command
                .env("MANVI_LLM_PROVIDER_DEFAULT", "anthropic")
                .env(MANVI_PR_REVIEW_PROVIDER_ENV, "anthropic")
                .env("MANVI_MODEL", model)
                .env_remove("MANVI_LLM_LOCAL_BASE_URL")
                .env_remove("MANVI_LLM_LOCAL_MODEL");
        }
        None => {
            command
                .env_remove("MANVI_LLM_PROVIDER_DEFAULT")
                .env_remove(MANVI_PR_REVIEW_PROVIDER_ENV)
                .env_remove("MANVI_MODEL")
                .env_remove("MANVI_LLM_LOCAL_BASE_URL")
                .env_remove("MANVI_LLM_LOCAL_MODEL");
        }
    }
    command
}

const MANVI_BUDGET_DAILY_ENV: &str = "MANVI_BUDGET_DAILY_USD";
const MANVI_BUDGET_RUN_ENV: &str = "MANVI_BUDGET_RUN_USD";
const MANVI_BUDGET_LEDGER_ENV: &str = "MANVI_BUDGET_LEDGER";
/// The name an older Manvi reads its daily limit from. Never removed: that
/// would lift a limit the person set in their shell.
const MANVI_LEGACY_DAILY_ENV: &str = "MANVI_ANTHROPIC_BUDGET_USD";
const MANVI_BUDGET_LEDGER_FILE: &str = "manvi-budget.json";

/// The person's spend caps as Manvi is given them for its own Claude calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ManviCaps {
    daily: Option<String>,
    run: Option<String>,
    /// Where Manvi keeps its own count: amounts only.
    ledger: PathBuf,
}

#[cfg(unix)]
impl ManviCaps {
    /// Told apart in a hosted server's fingerprint, so a server started with
    /// other caps is replaced once it holds no run.
    fn label(&self) -> String {
        format!(
            "|caps={}/{}",
            self.daily.as_deref().unwrap_or("-"),
            self.run.as_deref().unwrap_or("-")
        )
    }
}

/// The saved caps, when the person turned on stopping agents at them.
/// Settings that cannot be read give Manvi nothing: the person may never have
/// turned it on, and the settings card shows the problem.
pub(crate) fn saved_manvi_caps() -> Option<ManviCaps> {
    manvi_caps_in(crate::insights::spend::effective_config_dir().as_deref())
}

fn manvi_caps_in(config_dir: Option<&Path>) -> Option<ManviCaps> {
    let caps = match crate::insights::spend::load_enforcement_in_dir(config_dir) {
        Ok(caps) => caps?,
        Err(why) => {
            log::warn!(target: "harness", "Manvi is started without the spend caps: {why}");
            return None;
        }
    };
    let daily = caps.daily_cap_usd.and_then(format_budget_usd);
    let run = caps.session_cap_usd.and_then(format_budget_usd);
    if daily.is_none() && run.is_none() {
        return None;
    }
    Some(ManviCaps {
        daily,
        run,
        ledger: config_dir?.join(MANVI_BUDGET_LEDGER_FILE),
    })
}

/// The caps for a `manvi serve` started with `selection`: only a Claude one
/// spends the person's money through Manvi itself.
fn resolve_manvi_caps(selection: Option<&ModelSelection>) -> Option<ManviCaps> {
    match selection {
        Some(ModelSelection::Claude { .. }) => saved_manvi_caps(),
        _ => None,
    }
}

/// `usd` as a plain decimal, never in scientific notation.
fn format_budget_usd(usd: f64) -> Option<String> {
    const NANO_PER_USD: u64 = 1_000_000_000;
    if !usd.is_finite() || usd <= 0.0 || usd > 1_000_000.0 {
        return None;
    }
    let nano = (usd * NANO_PER_USD as f64).round() as u64;
    if nano == 0 {
        return None;
    }
    let (whole, frac) = (nano / NANO_PER_USD, nano % NANO_PER_USD);
    if frac == 0 {
        return Some(whole.to_string());
    }
    let digits = format!("{frac:09}");
    Some(format!("{whole}.{}", digits.trim_end_matches('0')))
}

/// The value `command` already carries under `name`, when it is not empty.
fn carried(command: &Command, name: &str) -> Option<std::ffi::OsString> {
    command
        .get_envs()
        .find(|(key, _)| *key == std::ffi::OsStr::new(name))
        .and_then(|(_, value)| value)
        .filter(|value| !value.is_empty())
        .map(std::ffi::OsStr::to_owned)
}

/// Gives `command` the caps. A lower limit the person's shell already set
/// stays, whichever name it came under, and so does a ledger they named:
/// another one would start their count again. The legacy names are left as
/// they are.
fn apply_manvi_caps(command: &mut Command, caps: &ManviCaps) {
    let lowest = |command: &Command, cap: &str, names: &[&str]| {
        let mut lowest = (cap.parse::<f64>().unwrap_or(f64::MAX), cap.to_string());
        for name in names {
            let Some(value) = carried(command, name).and_then(|v| v.into_string().ok()) else {
                continue;
            };
            let value = value.trim();
            if let Ok(usd) = value.parse::<f64>() {
                if usd.is_finite() && usd >= 0.0 && usd < lowest.0 {
                    lowest = (usd, value.to_string());
                }
            }
        }
        lowest.1
    };
    if let Some(cap) = &caps.daily {
        let cap = lowest(
            command,
            cap,
            &[MANVI_BUDGET_DAILY_ENV, MANVI_LEGACY_DAILY_ENV],
        );
        command.env(MANVI_BUDGET_DAILY_ENV, cap);
    }
    if let Some(cap) = &caps.run {
        let cap = lowest(command, cap, &[MANVI_BUDGET_RUN_ENV]);
        command.env(MANVI_BUDGET_RUN_ENV, cap);
    }
    if carried(command, MANVI_BUDGET_LEDGER_ENV).is_none() {
        command.env(MANVI_BUDGET_LEDGER_ENV, &caps.ledger);
    }
}

/// The `manvi serve` command with its credential and spend caps attached: the
/// one owner of "build it, then give it the key on a descriptor", shared by the
/// stdio child and the hosted server so neither can carry the key another way.
fn serve_command(
    binary: &str,
    dir: &Path,
    selection: Option<&ModelSelection>,
    claude: Option<&ClaudeCredential>,
    caps: Option<&ManviCaps>,
) -> Result<Command, HarnessError> {
    let mut command = sidecar_command(binary, dir, selection, claude);
    if let Some(caps) = caps {
        apply_manvi_caps(&mut command, caps);
    }
    attach_claude_key(&mut command, claude)?;
    Ok(command)
}

const APPROVAL_KEY_FLAG: &str = "--approval-public-key";

/// Gives Manvi the public key the app signs approval tickets with, when this
/// process has a use for one ([`super::approval_ticket::public_key_for_manvi`]).
fn attach_approval_key(command: &mut Command, binary: &str) {
    let key = super::approval_ticket::public_key_for_manvi();
    pass_approval_key(command, key.as_deref(), || {
        serve_usage(binary, Duration::from_secs(3))
    });
}

/// `usage` is asked only when there is a key. A Manvi that does not know the
/// flag would refuse to start, and then nothing could be judged, so it is started
/// without the key: it admits no ticket and judges as it always did.
fn pass_approval_key(
    command: &mut Command,
    key: Option<&str>,
    usage: impl FnOnce() -> Result<String, String>,
) {
    let Some(key) = key else { return };
    match usage() {
        Ok(usage) if usage.contains(APPROVAL_KEY_FLAG.trim_start_matches('-')) => {
            command.args([APPROVAL_KEY_FLAG, key]);
        }
        Ok(_) => log::warn!(
            target: "harness",
            "the installed Manvi takes no approval tickets; update Manvi"
        ),
        Err(why) => log::warn!(
            target: "harness",
            "Manvi is started without the approval key: {why}"
        ),
    }
}

/// Point `manvi serve` at the profile workbench.
///
/// Manvi opens the profile through whichever `dcstore` it resolves:
/// `MANVI_STORE_BINARY`, else the first on `PATH`. A stale one there refuses
/// the profile's workbench schema, and nothing GitPulse shows would say which
/// binary did. So when GitPulse has verified a `dcstore` — its identity, and
/// that it opens the schema the vendored store opens — Manvi is handed that
/// one. Without one, Manvi resolves as it always did, and the component
/// inventory reports the stale or missing binary and why.
///
/// A Manvi with a workbench also runs the work in it, so its builds go through
/// the build leases, under the rule a terminal's agent follows. One without
/// only judges and answers, and is started as before.
fn attach_workbench(command: &mut Command, dir: &Path, profile: &Path, store: Option<&str>) {
    command.args([std::ffi::OsStr::new("--workbench-db"), profile.as_os_str()]);
    // The profile path is host-owned. Repository root overrides must not
    // redirect this session's configuration or initialization elsewhere.
    command.env("DEVCOUNCIL_ROOT", dir);
    if let Some(store) = store {
        command.env("MANVI_STORE_BINARY", store);
    }
    crate::sysload::lease::apply_agent_launch_env(command);
}

fn spawn() -> Result<Sidecar, HarnessError> {
    spawn_with_profile(None, None)
}

fn spawn_with_profile(
    profile: Option<&Path>,
    selection: Option<&ModelSelection>,
) -> Result<Sidecar, HarnessError> {
    let binary = resolve_binary().ok_or_else(no_binary)?;

    let claude = match selection {
        Some(ModelSelection::Claude { .. }) => Some(claude_credential_for(&binary)?),
        _ => None,
    };
    sweep_stale_scratch_once();
    let dir = scratch_dir()?;
    let scratch = ScratchDir::new(dir.clone());
    let caps = resolve_manvi_caps(selection);
    let served = serve_command(&binary, &dir, selection, claude.as_ref(), caps.as_ref());
    let mut command = match served {
        Ok(command) => command,
        Err(e) => {
            scratch.remove();
            return Err(e);
        }
    };
    attach_approval_key(&mut command, &binary);
    if let Some(profile) = profile {
        let store = crate::tool_install::components::verified_store_binary();
        attach_workbench(&mut command, &dir, profile, store.as_deref());
    }
    let handed = handed_to(&command);
    // Its own process group, and registered, so this long-lived child dies
    // with us rather than outliving the app that started it.
    let started = crate::procguard::spawn(
        &mut command,
        "manvi serve",
        crate::procguard::Ownership::Owned,
    );
    // The parent's copy of the key's pipe closes here, the child having its own.
    drop(command);
    let (mut child, guard) = match started {
        Ok(started) => started,
        Err(e) => {
            // Nothing was started, so nothing can be using the directory.
            scratch.remove();
            return Err(HarnessError::Unavailable(format!(
                "could not start `{} serve`: {}",
                binary, e
            )));
        }
    };

    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(abandon_spawn(
            &mut child,
            &guard,
            &scratch,
            "sidecar has no stdin, stdout or stderr",
        ));
    };

    let child = std::sync::Arc::new(Mutex::new(child));
    let guard = std::sync::Arc::new(guard);
    let shutting_down = std::sync::Arc::new(AtomicBool::new(false));
    let rx = spawn_stdout_pump(stdout, child.clone(), guard.clone(), shutting_down.clone());

    let tail = std::sync::Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL_LINES)));
    let tail_writer = tail.clone();
    let child_for_stderr = child.clone();
    let guard_for_stderr = guard.clone();
    let _ = crate::supervisor::spawn_once("sidecar-stderr", "sidecar stderr reader", move || {
        // Bounded exactly like stdout: stderr is untrusted bytes from the
        // same child, and `.lines()` would buffer an unlimited newline-less
        // flood just to keep a diagnostic tail. A frame past the cap faults
        // the child instead of feeding it.
        let mut reader = BufReader::new(stderr);
        loop {
            match read_bounded_line(&mut reader, MAX_SIDECAR_FRAME_BYTES) {
                Ok(Some(line)) => {
                    if let Ok(mut buf) = tail_writer.lock() {
                        if buf.len() == STDERR_TAIL_LINES {
                            buf.pop_front();
                        }
                        buf.push_back(line);
                    }
                }
                Ok(None) => return,
                Err(_) => {
                    force_kill(&child_for_stderr, &guard_for_stderr);
                    return;
                }
            }
        }
    });

    let sidecar = Sidecar {
        peer: Peer::Child { child, guard },
        stdin: Mutex::new(Some(Box::new(stdin))),
        inbox: Inbox::new(rx),
        stderr: tail,
        hello: HelloResult::default(),
        binary: binary.clone(),
        handed,
        next_id: AtomicU64::new(0),
        in_flight: AtomicUsize::new(0),
        hosted: Mutex::new(HashSet::new()),
        write_deadline: WRITE_DEADLINE,
        shutdown_grace: if profile.is_some() {
            Duration::from_secs(6)
        } else {
            SHUTDOWN_GRACE
        },
        shutting_down,
        scratch: Some(scratch),
        stall: Mutex::new(Stall::default()),
    };
    handshake_sidecar(sidecar, claude.is_some())
}

/// Ends a child that started but cannot be driven, and removes its state
/// directory once it is confirmed reaped, so a spawn that fails after the
/// process exists leaves neither behind.
fn abandon_spawn(
    child: &mut Child,
    guard: &crate::procguard::Registration,
    scratch: &ScratchDir,
    why: &str,
) -> HarnessError {
    match guard.stop_and_reap(child, Duration::ZERO) {
        Ok(_) => scratch.remove(),
        Err(error) => {
            log::warn!(target: "harness", "could not reap a sidecar child that failed to start: {error}");
        }
    }
    HarnessError::Unavailable(why.into())
}

/// The handshake every connection makes, over a pipe or a socket: `hello`, the
/// protocol this build speaks, and — when the process was given the Claude key
/// — its promise to keep that key from what it starts. Returning an error
/// drops `sidecar`, which stops a child and disconnects from a server.
fn handshake_sidecar(
    mut sidecar: Sidecar,
    holds_claude_key: bool,
) -> Result<Sidecar, HarnessError> {
    let raw = sidecar.call(
        OP_HELLO,
        Some(serde_json::json!({"protocol": PROTOCOL_VERSION, "host": "gitpulse"})),
        hello_timeout(),
    )?;
    let hello: HelloResult = serde_json::from_value(raw)
        .map_err(|e| HarnessError::Protocol(format!("could not decode hello: {}", e)))?;

    if hello.protocol != PROTOCOL_VERSION {
        return Err(HarnessError::Protocol(format!(
            "sidecar speaks protocol {} and this build speaks {}; refusing rather than \
             mis-reading a policy decision",
            hello.protocol, PROTOCOL_VERSION
        )));
    }
    match hello.contract_digest_status(super::protocol::COMPILED_CONTRACT_DIGEST) {
        super::protocol::ContractDigestStatus::Matched => {}
        super::protocol::ContractDigestStatus::Missing => {
            log::warn!(
                target: "harness",
                "manvi sidecar did not advertise contract_digest (older build); expected {} — upgrade manvi to enable contract digest verification",
                super::protocol::COMPILED_CONTRACT_DIGEST
            );
        }
        super::protocol::ContractDigestStatus::Mismatch { expected, actual } => {
            return Err(HarnessError::Protocol(format!(
                "manvi sidecar serve contract digest mismatch: sidecar advertised {actual}, \
                 this Waylode build expects {expected}; upgrade manvi or rebuild Waylode so both \
                 speak the same contracts/serve.ops.schema.json"
            )));
        }
    }
    // The probe in `claude_credential_for` asked the binary on disk; this asks the
    // process that actually holds the key. Returning drops `sidecar`, which
    // stops the child.
    if holds_claude_key
        && !withholds_claude_key(
            hello.withholds_provider_credentials,
            hello.withheld_provider_env.as_deref(),
        )
    {
        return Err(HarnessError::Unavailable(format!(
            "the running harness does not promise to keep {CLAUDE_KEY_ENV} from the programs \
             it starts; stopped it rather than leave your Claude API key with it"
        )));
    }
    sidecar.hello = hello;
    Ok(sidecar)
}

// ----- the hosted server --------------------------------------------------------

/// What `binary serve --help` prints, for the capability probe: run bounded,
/// from the temp directory, under the same environment allowlist every other
/// call of `manvi` gets. Starting nothing and creating nothing.
pub(crate) fn serve_usage(binary: &str, deadline: Duration) -> Result<String, String> {
    let mut command = Command::new(binary);
    command.args(["serve", "--help"]).env_clear();
    for (name, value) in sidecar_ambient_env(std::env::vars_os()) {
        command.env(name, value);
    }
    command.current_dir(std::env::temp_dir());
    let run = crate::engine::process::run_bounded_capped(
        command,
        "manvi serve --help",
        deadline,
        None,
        64 * 1024,
    )
    .and_then(|run| run.require_complete("manvi serve --help"))
    .map_err(|error| {
        format!(
            "could not ask `{binary}` how it serves: {}",
            error.message()
        )
    })?;
    if !run.success {
        return Err(format!(
            "`{binary} serve --help` exited with status {}",
            run.status_code
        ));
    }
    Ok(String::from_utf8_lossy(&run.stdout).into_owned())
}

/// Ops a hosted server must serve for a connection to it to be usable.
#[cfg(unix)]
const HOSTED_OPS: [&str; 2] = [OP_SERVE_STATUS, OP_SERVE_STOP_ALL];

/// Ops whose answer depends on the model the server was started with.
#[cfg(unix)]
const MODEL_BOUND_OPS: [&str; 4] = [
    "work.enhancements.generate",
    "work.enhancements.refine",
    "work.assist.complete",
    "work.review.pr",
];

/// How the profile worker came to ask for a hosted server.
#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum HostMode {
    /// Connect to the server, starting one if none is running.
    Start,
    /// Connect to a server that is already running, and only that.
    Adopt,
}

/// Why a hosted connection was not made.
#[cfg(unix)]
enum HostedFailure {
    /// Hosting cannot be used and nothing is left behind that the stdio child
    /// would collide with: run that instead, and say why. A server this call
    /// started and then could not use is ended first (`hosted::end_unusable`,
    /// best effort and logged; it held no run, and idles out if the signal
    /// could not be sent).
    Fallback(String),
    /// A server is there and this connection cannot use it. Nothing else is
    /// started beside it: two Manvi processes on one profile would each run
    /// the background work.
    Blocked(HarnessError),
    /// [`HostMode::Adopt`] found no server, or one with nothing to adopt.
    Gone,
}

/// What came of attaching to a server.
#[cfg(unix)]
enum Attach {
    Ready(Box<Sidecar>),
    /// The server held nothing and was asked to exit so a new one can start.
    Replaced,
    Failed(HostedFailure),
}

#[cfg(unix)]
fn socket_sidecar(
    stream: std::os::unix::net::UnixStream,
    paths: &hosted::HostPaths,
    binary: &str,
) -> std::io::Result<Sidecar> {
    let shutting_down = Arc::new(AtomicBool::new(false));
    let rx = spawn_pump(
        stream.try_clone()?,
        PumpEnd::Socket(stream.try_clone()?),
        shutting_down.clone(),
    );
    Ok(Sidecar {
        stdin: Mutex::new(Some(Box::new(stream.try_clone()?))),
        peer: Peer::Hosted(HostedPeer {
            stream,
            log: paths.log.clone(),
            identity: OnceLock::new(),
            model_pending: Mutex::new(None),
            check_waits: std::sync::atomic::AtomicBool::new(false),
            conn_id: hosted::next_conn_id(),
        }),
        inbox: Inbox::new(rx),
        stderr: Arc::new(Mutex::new(VecDeque::new())),
        hello: HelloResult::default(),
        binary: binary.to_string(),
        handed: Vec::new(),
        next_id: AtomicU64::new(0),
        in_flight: AtomicUsize::new(0),
        hosted: Mutex::new(HashSet::new()),
        write_deadline: WRITE_DEADLINE,
        shutdown_grace: Duration::ZERO,
        shutting_down,
        scratch: None,
        stall: Mutex::new(Stall::default()),
    })
}

/// What tells one hosted server's start from another's. Without caps it is what
/// it was before there were any, so nobody's server is replaced over them.
#[cfg(unix)]
fn hosted_fingerprint(
    selection: Option<&ModelSelection>,
    credential: impl FnOnce() -> String,
    caps: Option<&ManviCaps>,
) -> String {
    let mut wanted = hosted::fingerprint(selection);
    if matches!(selection, Some(ModelSelection::Claude { .. })) {
        wanted.push('|');
        wanted.push_str(&credential());
    }
    if let Some(caps) = caps {
        wanted.push_str(&caps.label());
    }
    wanted
}

/// Whether a hosted server recorded so sends to Claude: started for a Claude
/// model, or without one while Manvi's saved choice was cloud.
#[cfg(unix)]
fn goes_to_claude(fingerprint: &str) -> bool {
    fingerprint.starts_with("claude|") || fingerprint.starts_with("default|use=cloud|")
}

/// Connects to the hosted server (starting one in [`HostMode::Start`] when none
/// is running) and returns a handshaken connection to it.
///
/// One server per profile, at a fixed private path, so a second profile or
/// another user is never reached by this path.
#[cfg(unix)]
fn spawn_hosted(
    profile: &Path,
    selection: Option<&ModelSelection>,
    plan: &hosted::HostPlan,
    mode: HostMode,
) -> Result<Sidecar, HostedFailure> {
    use hosted::Reach;
    plan.paths.prepare().map_err(HostedFailure::Fallback)?;
    // A Claude server is also told apart by the credential it was started
    // with, so one still holding the in-app key (or another account) is
    // replaced rather than reused once the registry names a different one.
    // Keeps the `claude|` prefix `attach` reads to know the server holds a key.
    // The caps are read once, so the server is recorded with the ones it got.
    let caps = resolve_manvi_caps(selection);
    let wanted = hosted_fingerprint(
        selection,
        || super::anthropic_account::credential_label(&super::anthropic_account::detect()),
        caps.as_ref(),
    );
    let wanted = plan.tell_apart(selection, wanted);
    let binary = resolve_binary();
    // Twice: the second pass starts the server that replaced one which held
    // nothing and was out of date.
    for _ in 0..2 {
        // The server this pass started, if it did: when it cannot be used it
        // is ended, so the stdio child that replaces it is not beside it.
        let mut started: Option<hosted::Launched> = None;
        let mut origin = hosted::Origin::default();
        let stream = match hosted::connect(&plan.paths.socket) {
            Ok(stream) => stream,
            Err(Reach::Refused(why)) => {
                return Err(HostedFailure::Blocked(HarnessError::Unavailable(format!(
                    "the hosted Manvi's socket cannot be used: {why}"
                ))))
            }
            Err(Reach::Gone) => {
                if mode == HostMode::Adopt {
                    return Err(HostedFailure::Gone);
                }
                let binary = binary
                    .clone()
                    .ok_or_else(|| HostedFailure::Fallback(resolve_binary_absence()))?;
                match hosted::probe_support(&binary) {
                    hosted::Support::Supported => {}
                    hosted::Support::Unsupported(why) | hosted::Support::Unknown(why) => {
                        return Err(HostedFailure::Fallback(why))
                    }
                }
                let claude = match selection {
                    Some(ModelSelection::Claude { .. }) => Some(
                        claude_credential_for(&binary)
                            .map_err(|e| HostedFailure::Fallback(e.message()))?,
                    ),
                    _ => None,
                };
                let store = crate::tool_install::components::verified_store_binary();
                let mut command = serve_command(
                    &binary,
                    &plan.paths.dir,
                    selection,
                    claude.as_ref(),
                    caps.as_ref(),
                )
                .map_err(|e| HostedFailure::Fallback(e.message()))?;
                attach_approval_key(&mut command, &binary);
                attach_workbench(&mut command, &plan.paths.dir, profile, store.as_deref());
                command
                    .arg("--listen")
                    .arg(&plan.paths.socket)
                    .args(["--idle-exit", hosted::IDLE_EXIT]);
                origin = hosted::Origin {
                    handed: handed_to(&command),
                    program: binary,
                };
                let launched =
                    (plan.launch)(command, &plan.paths).map_err(HostedFailure::Fallback)?;
                let stream = match hosted::wait_for_socket(&plan.paths, &launched.exited) {
                    Ok(stream) => stream,
                    Err(why) => {
                        hosted::end_unusable(&launched);
                        return Err(HostedFailure::Fallback(why));
                    }
                };
                started = Some(launched);
                stream
            }
        };
        match attach(
            stream,
            origin,
            profile,
            &wanted,
            plan,
            mode,
            started.as_ref(),
        ) {
            Attach::Ready(sidecar) => return Ok(*sidecar),
            Attach::Replaced => continue,
            Attach::Failed(failure) => {
                if let (Some(launched), HostedFailure::Fallback(_)) = (&started, &failure) {
                    hosted::end_unusable(launched);
                }
                return Err(failure);
            }
        }
    }
    Err(HostedFailure::Blocked(HarnessError::Unavailable(
        "the hosted Manvi was replaced and the replacement could not be used".into(),
    )))
}

/// Takes control of the server on `stream`: a connection that is not the
/// controller is dropped and redialled until the previous controller's has
/// been served out, up to [`hosted::CONTROLLER_WAIT`]. Never `serve.takeover`:
/// GitPulse is a single-instance app, so another controller is not an earlier
/// GitPulse (the kernel closes that one's connection when it dies) but
/// something else driving the server, and cancelling its requests is not ours
/// to do.
#[cfg(unix)]
fn connect_as_controller(
    mut stream: std::os::unix::net::UnixStream,
    paths: &hosted::HostPaths,
    binary: &str,
) -> Result<(Sidecar, hosted::ServeStatus), HarnessError> {
    let deadline = Instant::now() + hosted::controller_wait();
    loop {
        let sidecar = socket_sidecar(stream, paths, binary)
            .map_err(|e| HarnessError::Unavailable(format!("could not use the socket: {e}")))?;
        // `serve.status` is answered to a connection that does not control the
        // server; nothing else is, hello included.
        let raw = sidecar.call(OP_SERVE_STATUS, None, hello_timeout())?;
        let status: hosted::ServeStatus = serde_json::from_value(raw)
            .map_err(|e| HarnessError::Protocol(format!("could not decode serve.status: {e}")))?;
        if status.controller {
            return Ok((sidecar, status));
        }
        drop(sidecar);
        if Instant::now() >= deadline {
            return Err(HarnessError::Unavailable(format!(
                "another client controls the hosted Manvi (owner {}); it was not taken over",
                status.owner_id
            )));
        }
        thread::sleep(Duration::from_millis(250));
        stream = hosted::connect(&paths.socket).map_err(|reach| match reach {
            hosted::Reach::Gone => {
                HarnessError::Unavailable("the hosted Manvi went away while it was busy".into())
            }
            hosted::Reach::Refused(why) => HarnessError::Unavailable(why),
        })?;
    }
}

/// Verifies whose server it is and makes a usable connection of `stream`.
/// `launched` is the server this call just started, if it did: the one process
/// the answering server must be, which is checked before anything is recorded. `origin` is
/// where that one came from; for a server that was already there the record says it.
#[cfg(unix)]
fn attach(
    stream: std::os::unix::net::UnixStream,
    mut origin: hosted::Origin,
    profile: &Path,
    wanted: &str,
    plan: &hosted::HostPlan,
    mode: HostMode,
    launched: Option<&hosted::Launched>,
) -> Attach {
    let fresh = launched.is_some();
    // A server this call just started that cannot be used is a reason to run
    // the stdio child; one that was already there is not (see HostedFailure).
    let fail = |error: HarnessError| {
        Attach::Failed(if fresh {
            HostedFailure::Fallback(error.message())
        } else {
            HostedFailure::Blocked(error)
        })
    };
    let (sidecar, status) = match connect_as_controller(stream, &plan.paths, &origin.program) {
        Ok(connected) => connected,
        Err(error) => return fail(error),
    };
    let (pid, stamp) = match status.verify_identity() {
        Ok(identity) => identity,
        Err(why) => return fail(HarnessError::Protocol(why)),
    };
    // The server answering at the path must be the process this call started:
    // another same-user server that got to the socket first (or replaced it) is
    // not GitPulse's, and writing its identity into `host.json` would make a
    // later connection adopt and stop it as if it were.
    if let Some(started) = launched {
        if status.process_id != started.pid {
            return fail(HarnessError::Unavailable(format!(
                "the Manvi answering at {} is process {}, not the process {} GitPulse just started; it was not recorded",
                plan.paths.socket.display(),
                status.process_id,
                started.pid
            )));
        }
    }
    let Some(peer) = sidecar.hosted_peer() else {
        return fail(HarnessError::Protocol("not a hosted connection".into()));
    };
    let _ = peer.identity.set((pid, stamp));
    let conn_id = peer.conn_id;

    // The selection the server was started with, which is what it holds (and
    // so whether it holds the Claude key). A server this call started was
    // started with `wanted`.
    let mut started_with = wanted.to_string();
    if !fresh {
        // Whose server this is: the one GitPulse started for this profile.
        let record = match hosted::read_record(&plan.paths) {
            Ok(Some(record)) => record,
            Ok(None) => {
                return fail(HarnessError::Unavailable(format!(
                    "a Manvi is serving at {} but GitPulse has no record of starting it, so it was not adopted",
                    plan.paths.socket.display()
                )))
            }
            Err(why) => return fail(HarnessError::Unavailable(why)),
        };
        match record.verify_socket(&plan.paths) {
            Ok(true) => {}
            Ok(false) => log::warn!(
                target: "harness",
                "the record of the hosted Manvi names no socket, so the socket it was started on could not be checked; adopting on its owner, process and profile"
            ),
            Err(why) => {
                return fail(HarnessError::Unavailable(format!(
                    "{why}; the Manvi serving there was not adopted"
                )))
            }
        }
        if record.owner_id != status.owner_id || record.process_id != status.process_id {
            return fail(HarnessError::Unavailable(format!(
                "the Manvi serving at {} is {} (pid {}), not the {} (pid {}) GitPulse started; it was not adopted",
                plan.paths.socket.display(),
                status.owner_id,
                status.process_id,
                record.owner_id,
                record.process_id
            )));
        }
        if record.profile != profile.display().to_string() {
            return fail(HarnessError::Unavailable(format!(
                "the Manvi serving at {} works on {}, not this profile; it was not adopted",
                plan.paths.socket.display(),
                record.profile
            )));
        }
        // Before it is asked anything: what it was started from, not what would be started
        // now. One that nobody knows about any more, or that is inside a project, goes.
        origin = record.origin.clone().unwrap_or_default();
        if !Path::new(&origin.program).is_absolute() || !may_answer(&origin.program, &origin.handed)
        {
            return match end_unused_server(&sidecar, &plan.paths, &record, &status) {
                Ok(()) if mode == HostMode::Adopt => Attach::Failed(HostedFailure::Gone),
                Ok(()) => Attach::Replaced,
                Err(why) => {
                    crate::logging::record_in_file(&format!(
                        "the hosted Manvi (pid {}) was not ended: {why}",
                        status.process_id
                    ));
                    fail(HarnessError::Unavailable(server_not_used(
                        status.process_id,
                    )))
                }
            };
        }
        started_with = record.selection.clone();
        // Judged against what this connection wants in either mode: an adopted
        // server that holds runs still keeps the model it was started with, and
        // a call that depends on the model waits for those runs
        // (`model_pending`) instead of quietly running on the old one.
        match hosted::judge_server(&record, wanted, status.jobs.len()) {
            hosted::Reuse::Yes => {}
            hosted::Reuse::Replace if mode == HostMode::Adopt => {
                // Nothing to adopt: it holds no run and is due for replacement,
                // which the first call that needs it does.
                return Attach::Failed(HostedFailure::Gone);
            }
            hosted::Reuse::Replace => {
                return match hosted::end_idle_server(&plan.paths, &record, &status)
                {
                    Ok(()) => {
                        drop(sidecar);
                        Attach::Replaced
                    }
                    Err(why) => fail(HarnessError::Unavailable(format!(
                        "the hosted Manvi was started with another model and could not be replaced: {why}"
                    ))),
                };
            }
            hosted::Reuse::KeepForRuns(runs) => {
                let without_caps = |s: &str| s.split("|caps=").next().unwrap_or(s).to_string();
                let (kept, waits) = if record.selection != wanted
                    && without_caps(&record.selection) == without_caps(wanted)
                {
                    ("spend caps", "the caps you saved apply")
                } else {
                    ("model", "the model you selected applies")
                };
                peer.check_waits.store(
                    record.key_changed
                        || (record.selection != wanted
                            && !(goes_to_claude(&record.selection) && goes_to_claude(wanted))),
                    std::sync::atomic::Ordering::Release,
                );
                *relock(&peer.model_pending) = Some(format!(
                    "The agent runtime is keeping {runs} managed run{} going with the {kept} it started with; {waits} once {} ended.",
                    if runs == 1 { "" } else { "s" },
                    if runs == 1 { "it has" } else { "they have" },
                ));
            }
        }
    }

    let holds_key = started_with.starts_with("claude|");
    let sidecar = match handshake_sidecar(sidecar, holds_key) {
        Ok(mut sidecar) => {
            sidecar.binary.clone_from(&origin.program);
            sidecar.handed.clone_from(&origin.handed);
            sidecar
        }
        Err(error) => return fail(error),
    };
    if let Some(missing) = HOSTED_OPS.iter().find(|op| !serves(&sidecar.hello, op)) {
        return fail(HarnessError::Protocol(format!(
            "the hosted Manvi does not serve {missing}"
        )));
    }
    if fresh {
        let record = hosted::Record {
            origin: Some(origin),
            ..hosted::Record::new(&plan.paths, &status, wanted, profile)
        };
        if let Err(why) = hosted::write_record(&plan.paths, &record) {
            return fail(HarnessError::Unavailable(format!(
                "could not record the hosted Manvi: {why}"
            )));
        }
    }
    hosted::observe_hosted(conn_id);
    Attach::Ready(Box::new(sidecar))
}

/// What to say about a server that is not used and is still there.
#[cfg(unix)]
pub(super) fn server_not_used(pid: u32) -> String {
    let why = format!(
        "The agent runtime that is still running (process {pid}) is not known to come from \
         outside your projects. Waylode doesn't use it and could not end it. End that process, \
         then try again."
    );
    crate::engine::process::not_used("manvi", why)
}

/// Ends a server that is not used any more, and the runs it holds with it: it would go on
/// judging what they do. It is asked to stop them first. One whose process is not the
/// recorded one is left alone.
#[cfg(unix)]
fn end_unused_server(
    sidecar: &Sidecar,
    paths: &hosted::HostPaths,
    record: &hosted::Record,
    status: &hosted::ServeStatus,
) -> Result<(), String> {
    hosted::is_ours_to_end(record, status)?;
    let mut runs: Vec<String> = status.jobs.iter().map(|job| job.id.clone()).collect();
    let going = if runs.is_empty() {
        Vec::new()
    } else {
        sidecar.stop_hosted_runs().unwrap_or_else(|error| {
            log::warn!(target: "harness", "the hosted Manvi did not stop its runs before it was ended: {error}");
            runs.clone()
        })
    };
    let ended = hosted::end_server(paths, record, status);
    // With the server gone they all ended. If it is still there, only the ones it stopped.
    if ended.is_err() {
        runs.retain(|run| !going.contains(run));
    }
    hosted::note_interrupted(runs);
    ended
}

/// The profile sidecar: hosted when the person chose that and it works,
/// otherwise the stdio child, with the reason recorded where Settings reads it.
fn start_profile_sidecar(
    profile: &Path,
    selection: Option<&ModelSelection>,
    hosting: Option<&hosted::HostPlan>,
) -> Result<Sidecar, HarnessError> {
    let Some(plan) = hosting else {
        return spawn_with_profile(Some(profile), selection);
    };
    #[cfg(unix)]
    match spawn_hosted(profile, selection, plan, HostMode::Start) {
        Ok(sidecar) => return Ok(sidecar),
        Err(HostedFailure::Blocked(error)) => {
            hosted::observe(hosted::Observed::Blocked(error.message()));
            return Err(error);
        }
        Err(HostedFailure::Fallback(why)) => {
            log::warn!(target: "harness", "managed runs end when GitPulse quits: {why}");
            hosted::observe(hosted::Observed::FellBack(why));
        }
        Err(HostedFailure::Gone) => {
            hosted::observe(hosted::Observed::FellBack(
                "no hosted server could be reached".into(),
            ));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = plan;
        hosted::observe(hosted::Observed::FellBack(
            "this platform cannot host the agent runtime".into(),
        ));
    }
    spawn_with_profile(Some(profile), selection)
}

#[cfg(unix)]
impl Sidecar {
    fn hosted_peer(&self) -> Option<&HostedPeer> {
        match &self.peer {
            Peer::Hosted(hosted) => Some(hosted),
            Peer::Child { .. } => None,
        }
    }

    /// The reason a model-dependent call must wait, when the server cannot yet
    /// be replaced.
    fn model_pending(&self) -> Option<String> {
        self.hosted_peer()
            .and_then(|peer| relock(&peer.model_pending).clone())
    }

    fn check_waits(&self) -> bool {
        self.hosted_peer()
            .is_some_and(|peer| peer.check_waits.load(std::sync::atomic::Ordering::Acquire))
    }

    /// How many jobs the hosted server holds now.
    fn hosted_job_count(&self) -> Result<usize, HarnessError> {
        let raw = self.call(OP_SERVE_STATUS, None, DEFAULT_CALL_TIMEOUT)?;
        serde_json::from_value::<hosted::ServeStatus>(raw)
            .map(|status| status.jobs.len())
            .map_err(|e| HarnessError::Protocol(format!("could not decode serve.status: {e}")))
    }

    /// What the server holds, for run reconciliation.
    fn hosted_view(&self) -> hosted::View {
        let status = self
            .call(OP_SERVE_STATUS, None, DEFAULT_CALL_TIMEOUT)
            .and_then(|raw| {
                serde_json::from_value::<hosted::ServeStatus>(raw).map_err(|e| {
                    HarnessError::Protocol(format!("could not decode serve.status: {e}"))
                })
            });
        match status {
            Ok(status) => match status.verify_identity() {
                Ok(_) if status.controller => hosted::View::from_status(&status),
                Ok(_) => hosted::View::Unknown("another client controls the hosted Manvi".into()),
                Err(why) => hosted::View::Unknown(why),
            },
            Err(error) => hosted::View::Unknown(error.message()),
        }
    }
}

/// Connections to hosted servers that a quit must settle, whoever holds them.
#[cfg(unix)]
fn live_hosted() -> &'static Mutex<Vec<std::sync::Weak<Sidecar>>> {
    static LIVE: OnceLock<Mutex<Vec<std::sync::Weak<Sidecar>>>> = OnceLock::new();
    LIVE.get_or_init(Mutex::default)
}

#[cfg(unix)]
fn register_hosted(sidecar: &Arc<Sidecar>) {
    let mut live = relock(live_hosted());
    live.retain(|weak| weak.strong_count() > 0);
    live.push(Arc::downgrade(sidecar));
}

/// The quit's end of one hosted connection: stop its runs if that was chosen
/// (bounded, and never under a lock), then disconnect. Disconnecting alone
/// leaves the runs going.
fn settle_hosted(sidecar: &Sidecar, choice: hosted::ExitChoice) {
    if sidecar.shutting_down.load(Ordering::Acquire) {
        return;
    }
    if choice == hosted::ExitChoice::Stop {
        match sidecar.stop_hosted_runs() {
            Ok(pending) if pending.is_empty() => {
                log::info!(target: "harness", "stopped every hosted managed run before quitting");
            }
            Ok(pending) => {
                log::warn!(target: "harness", "{} hosted managed run(s) were still ending when GitPulse quit: {}", pending.len(), pending.join(", "));
            }
            Err(error) => {
                log::warn!(target: "harness", "could not stop the hosted managed runs before quitting: {error}");
            }
        }
    } else if sidecar.is_hosted() {
        log::info!(target: "harness", "quitting with every hosted managed run left running");
    }
    sidecar.terminate();
}

/// The quit chose to stop a hosted server's runs and this worker is not
/// connected to it: dial it (never starting one), bounded by the controller
/// wait and the stop's own wait, and stop its runs. A server that cannot be
/// reached or used leaves its runs going, which is logged and not hidden.
#[cfg(unix)]
fn stop_unconnected_hosted(
    profile: &Path,
    selection: Option<&ModelSelection>,
    plan: &hosted::HostPlan,
) {
    match spawn_hosted(profile, selection, plan, HostMode::Adopt) {
        Ok(sidecar) => settle_hosted(&sidecar, hosted::ExitChoice::Stop),
        Err(HostedFailure::Gone) => {
            log::info!(target: "harness", "no hosted Manvi holds runs to stop");
        }
        Err(HostedFailure::Blocked(error)) => {
            log::warn!(target: "harness", "could not stop the hosted managed runs before quitting: {}", error.message());
        }
        Err(HostedFailure::Fallback(why)) => {
            log::warn!(target: "harness", "could not stop the hosted managed runs before quitting: {why}");
        }
    }
}

/// Settles every hosted connection for an exit that has not closed them yet:
/// what [`crate::teardown`] runs, so a quit that reaches teardown without
/// going through the profile worker's own shutdown still stops or leaves the
/// hosted runs as chosen.
pub(crate) fn settle_hosted_for_exit() {
    #[cfg(unix)]
    {
        let choice = hosted::exit_choice();
        let live: Vec<Arc<Sidecar>> = relock(live_hosted())
            .drain(..)
            .filter_map(|weak| weak.upgrade())
            .collect();
        for sidecar in live {
            settle_hosted(&sidecar, choice);
        }
    }
}

/// Settings' and the quit question's account of managed-run hosting. Blocking:
/// it may ask the installed Manvi whether it can serve on a socket (once per
/// binary), so call it off the async runtime.
pub fn managed_hosting() -> hosted::ManagedHosting {
    let requested = crate::tool_config::agent_defaults().keeps_terminals_running();
    let observed = hosted::observed();
    #[cfg(unix)]
    let support = (requested
        && matches!(
            observed,
            hosted::Observed::Untried | hosted::Observed::Detached
        ))
    .then(|| resolve_binary().map(|binary| hosted::probe_support(&binary)))
    .flatten();
    #[cfg(not(unix))]
    let support = None;
    let mut hosting = hosted::describe(requested, &observed, support.as_ref());
    if let Some(sentence) = hosted::interrupted_sentence() {
        // First, because the page shows only so much of it.
        hosting.detail = format!("{sentence} {}", hosting.detail);
    }
    hosting
}

/// The quit's choice for hosted managed runs (see `cmd_exit_app`).
pub(crate) fn set_managed_exit(choice: hosted::ExitChoice) {
    hosted::set_exit_choice(choice);
}

/// The process-wide sidecar, started on first use and restarted after a fault.
struct Slot {
    sidecar: Option<Arc<Sidecar>>,
    last_error: Option<HarnessError>,
    backoff_until: Option<Instant>,
    profile: Option<PathBuf>,
    selection: Option<ModelSelection>,
    closed: bool,
    /// Where to host the profile worker's `manvi serve`, when the person chose
    /// to keep agents running. `None` is the stdio child.
    hosting: Option<hosted::HostPlan>,
    /// Told, once the child is gone, which runs it may have hosted (see
    /// [`record_fault`]). Registered by whoever owns the connection and can
    /// record those runs as over.
    runs_lost: Option<RunsLost>,
}

/// What a connection's owner does when a replaced stdio child took runs with it.
pub(crate) type RunsLost = Arc<dyn Fn(Vec<String>) + Send + Sync>;

fn slot() -> &'static Mutex<Slot> {
    static SLOT: OnceLock<Mutex<Slot>> = OnceLock::new();
    SLOT.get_or_init(|| {
        Mutex::new(Slot {
            sidecar: None,
            last_error: None,
            backoff_until: None,
            profile: None,
            selection: None,
            closed: false,
            hosting: None,
            runs_lost: None,
        })
    })
}

/// The sidecar that answers the agent hook's command gate, over the app's
/// mailbox (`hooks::serve_gate`).
///
/// Its own slot, not [`slot`]. The shared sidecar also hosts GitPulse's own
/// gated actions, and a transport fault there drops the child and starts the
/// respawn backoff for everything on it. A hook asks once per Bash call an
/// agent makes, so sharing would let a burst of hook verdicts (or one slow
/// verdict) tear down the child a commit is waiting on, and the reverse. Here a
/// fault costs only the hook lane its own child.
fn hook_slot() -> &'static Mutex<Slot> {
    static SLOT: OnceLock<Mutex<Slot>> = OnceLock::new();
    SLOT.get_or_init(|| {
        Mutex::new(Slot {
            sidecar: None,
            last_error: None,
            backoff_until: None,
            profile: None,
            selection: None,
            closed: false,
            hosting: None,
            runs_lost: None,
        })
    })
}

/// Which process-wide sidecar a policy verdict is asked of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lane {
    /// GitPulse's own gated actions, and a hook process's one-shot sidecar.
    Shared,
    /// The long-lived child that serves agent hooks; see [`hook_slot`].
    Hook,
}

/// Recovers the slot guard from a poisoned lock, discarding what the panicking
/// holder left behind.
///
/// The panic can strike anywhere between [`Slot::ensure`] and the end of a
/// round trip, so a recovered session is trustworthy for nothing: the wire may
/// carry half a request line and the bookkeeping may disagree with reality.
/// The guarded child is dropped right here — its [`Drop`] shuts it down —
/// together with any stale error and backoff state, so the next caller starts
/// from a fresh spawn instead of silently inheriting wreckage it cannot see.
fn recover_slot(
    poisoned: std::sync::PoisonError<std::sync::MutexGuard<'_, Slot>>,
) -> std::sync::MutexGuard<'_, Slot> {
    recover_slot_for(slot(), poisoned)
}

fn recover_slot_for<'a>(
    owner: &Mutex<Slot>,
    poisoned: std::sync::PoisonError<std::sync::MutexGuard<'a, Slot>>,
) -> std::sync::MutexGuard<'a, Slot> {
    let mut guard = poisoned.into_inner();
    guard.drop_sidecar().notify();
    guard.last_error = None;
    guard.backoff_until = None;
    // `into_inner` recovers the data but leaves the poison flag raised: every
    // later plain `.lock()` would return Err forever, and the next caller that
    // forgets to recover would hang or fail on wreckage that no longer exists.
    // The guarded state above has just been made consistent, so the flag can
    // honestly go back down.
    owner.clear_poison();
    guard
}

/// What dropping a child took with it: the runs a stdio child may have hosted,
/// and who to tell. Returned by [`Slot::drop_sidecar`] so no way of dropping a
/// child can forget the runs it takes along; every caller says whether to
/// [`Dropped::notify`] or to leave it (a quit, a reset).
#[must_use]
#[derive(Default)]
struct Dropped {
    runs: Vec<String>,
    listener: Option<RunsLost>,
}

impl Dropped {
    /// Tells the slot's owner. The listener starts a pass on a thread of its
    /// own and neither blocks nor takes the slot, so this is safe with the
    /// slot guard still held; callers release it first where they can.
    fn notify(self) {
        if let (false, Some(listener)) = (self.runs.is_empty(), self.listener) {
            listener(self.runs);
        }
    }
}

impl Slot {
    /// Stops the child and forgets it. Stopping is explicit because callers
    /// still waiting on it hold their own handle: without it the process
    /// would outlive the slot until the last of them gave up.
    fn drop_sidecar(&mut self) -> Dropped {
        let Some(sidecar) = self.sidecar.take() else {
            return Dropped::default();
        };
        // A hosted server keeps its runs when a connection to it is dropped;
        // only a stdio child takes them with it.
        let runs = if sidecar.is_hosted() {
            Vec::new()
        } else {
            sidecar.hosted_runs()
        };
        sidecar.terminate();
        Dropped {
            runs,
            listener: self.runs_lost.clone(),
        }
    }

    /// Makes `sidecar` the live connection, registering a hosted one with the
    /// quit's settlement.
    fn install(&mut self, sidecar: Sidecar) {
        let sidecar = Arc::new(sidecar);
        #[cfg(unix)]
        if sidecar.is_hosted() {
            register_hosted(&sidecar);
        }
        self.sidecar = Some(sidecar);
    }

    fn ensure(&mut self) -> Result<Arc<Sidecar>, HarnessError> {
        if self.closed {
            return Err(HarnessError::Unavailable(
                "this harness session has been closed".into(),
            ));
        }
        // Before it is asked anything: a Manvi from inside a repository does not judge it.
        // The next one is looked for right below, and with none the caller is refused.
        if self
            .sidecar
            .as_ref()
            .is_some_and(|sidecar| !may_answer(&sidecar.binary, &sidecar.handed))
        {
            self.drop_sidecar().notify();
        }
        if self.sidecar.is_none() {
            if let Some(until) = self.backoff_until {
                if Instant::now() < until {
                    return Err(self.last_error.clone().unwrap_or_else(|| {
                        HarnessError::Unavailable("harness unavailable".into())
                    }));
                }
            }
            let started = match &self.profile {
                Some(profile) => {
                    start_profile_sidecar(profile, self.selection.as_ref(), self.hosting.as_ref())
                }
                None => spawn(),
            };
            if self.hosting.is_some() {
                Dropped {
                    runs: hosted::take_interrupted(),
                    listener: self.runs_lost.clone(),
                }
                .notify();
            }
            match started {
                Ok(s) => {
                    self.install(s);
                    self.last_error = None;
                    self.backoff_until = None;
                }
                Err(e) => {
                    self.last_error = Some(e.clone());
                    self.backoff_until = Some(Instant::now() + RESPAWN_BACKOFF);
                    return Err(e);
                }
            }
        }
        Ok(Arc::clone(
            self.sidecar.as_ref().expect("sidecar just ensured"),
        ))
    }
}

/// Waits for the process-wide slot until `deadline`, or gives up.
///
/// `std::sync::Mutex` offers no timed acquire, so this is a bounded spin
/// rather than a park. A poisoned slot is *recovered* rather than propagated
/// — through [`recover_slot`], which drops the possibly-corrupt session the
/// panicking holder left behind and clears the bookkeeping — because the
/// guard protects only this process's bookkeeping, and the recovered state is
/// consistent enough to retry from.
///
/// `None` means the slot was held for the entire budget. That is a real fault
/// worth reporting; merely being second in line is not.
fn acquire_slot(deadline: Instant) -> Option<std::sync::MutexGuard<'static, Slot>> {
    acquire_slot_for(slot(), deadline)
}

fn acquire_slot_for(
    owner: &Mutex<Slot>,
    deadline: Instant,
) -> Option<std::sync::MutexGuard<'_, Slot>> {
    use std::sync::TryLockError;
    loop {
        match owner.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => {
                return Some(recover_slot_for(owner, poisoned))
            }
            Err(TryLockError::WouldBlock) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return None;
                }
                thread::sleep(remaining.min(SLOT_POLL_INTERVAL));
            }
        }
    }
}

/// Issues one operation, starting the sidecar if it is not running.
///
/// A transport fault drops the child so the next call starts a fresh one; a
/// refusal by the harness leaves it running, because the harness is fine and
/// the request was not.
///
/// The slot lock is held only to pick (or start) the child and, afterwards,
/// to record a fault; never across the round trip. Responses are correlated by
/// id, so overlapping calls proceed side by side. Acquisition retries until
/// `timeout` (capped at [`DEFAULT_CALL_TIMEOUT`], since only a spawn can make
/// the slot slow) then fails with [`HarnessError::Busy`]: the harness may be
/// perfectly healthy, just starting.
pub fn call(op: &str, params: Option<Value>, timeout: Duration) -> Result<Value, HarnessError> {
    call_in_slot(slot(), op, params, Budget::Fixed(timeout), None)
}

/// How a Mavi thread is named among what a child hosts, apart from every run id.
fn mavi_key(session: &str) -> String {
    format!("mavi:{session}")
}

/// What to tell a person when the running Manvi does not advertise `op`: the
/// feature the op belongs to, so a missing `work.tasks.suggest` does not read
/// as a task-enhancement problem.
fn missing_op_message(op: &str) -> String {
    let feature = match op {
        "work.tasks.suggest" => "Suggest next",
        "work.tasks.organize" => "organising the board",
        "work.verify.task" | "work.verify.get" => "task verification",
        "work.scan.gaps" | "work.scan.get" | "work.scan.cancel" => "the repository gap scan",
        "work.runs.managed.prepare" | "work.runs.managed.activate" | "work.runs.managed.stop" => {
            "managed runs"
        }
        "work.runs.managed.continue" => "follow-ups to a managed run",
        "work.assist.complete" => "GitPulse's AI features through Manvi",
        "work.review.pr" => "pull request reviews",
        op if op.starts_with("work.mavi.") => "Manvi-run chat threads",
        _ => "task enhancements",
    };
    format!("This Manvi binary does not advertise {op}. Update Manvi to use {feature}.")
}

fn call_in_slot(
    owner: &Mutex<Slot>,
    op: &str,
    params: Option<Value>,
    budget: Budget,
    closing: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Value, HarnessError> {
    let timeout = match budget {
        Budget::Fixed(t) => t,
        Budget::PerOp => op_deadline(op),
    };
    let sidecar = {
        let mut guard = acquire_slot_for(owner, Instant::now() + timeout.min(DEFAULT_CALL_TIMEOUT))
            .ok_or_else(|| {
                HarnessError::Busy(format!(
                    "another gated action held the harness for the whole {timeout:?} budget; \
                     '{op}' was not sent. Retry once the current commit/push/pull settles."
                ))
            })?;
        if closing.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(HarnessError::Unavailable(
                "the profile worker is shutting down".into(),
            ));
        }
        let requires_capability = guard.profile.is_some();
        // Reassigned only where a hosted server can be replaced (below).
        #[cfg(unix)]
        let mut sidecar = guard.ensure()?;
        #[cfg(not(unix))]
        let sidecar = guard.ensure()?;
        // A hosted server keeps the model it was started with. When runs keep
        // it from being replaced, a call that depends on the model waits for
        // them rather than quietly running on the wrong one; once they have
        // ended, the server is replaced here and the call goes on.
        #[cfg(unix)]
        // A check waits too: it is not for a server that may send somewhere
        // else than the choice it was picked by.
        if MODEL_BOUND_OPS.contains(&op) || (op == "work.verify.task" && sidecar.check_waits()) {
            if let Some(why) = sidecar.model_pending() {
                if sidecar.hosted_job_count()? == 0 {
                    guard.drop_sidecar().notify();
                    sidecar = guard.ensure()?;
                } else {
                    return Err(HarnessError::Refused(WireError {
                        code: "model_pending".into(),
                        message: why,
                        retryable: true,
                    }));
                }
            }
        }
        if requires_capability && !serves(&sidecar.hello, op) {
            return Err(HarnessError::Refused(WireError {
                code: "unsupported_operation".into(),
                message: missing_op_message(op),
                retryable: false,
            }));
        }
        sidecar
    };
    let timeout = match budget {
        Budget::Fixed(t) => t,
        Budget::PerOp => match advertised_timeout(&sidecar.hello, op) {
            Some(t) => t,
            None => {
                note_deadline_fallback(&sidecar.hello, op);
                timeout
            }
        },
    };
    let issued = Instant::now();
    let outcome = sidecar.call(op, params, timeout);
    if let Err(e) = &outcome {
        if retriable_transport_fault(e) {
            record_fault(owner, &sidecar, e, issued);
        }
    }
    outcome
}

/// Says once per process that a timeout came from GitPulse's own table rather
/// than from the server, so a host sizing calls from a table that may have
/// drifted is visible in the log and not silent.
fn note_deadline_fallback(hello: &HelloResult, op: &str) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if hello.op_limits.is_some() || SAID.swap(true, Ordering::Relaxed) {
        return;
    }
    log::info!(
        target: "harness",
        "this Manvi does not advertise op deadlines (hello has no op_limits); '{op}' and other \
         profile-worker calls use GitPulse's built-in timeout table"
    );
}

/// Drops `sidecar` after a transport fault and arms the respawn backoff,
/// unless doing so would take work with it.
///
/// A *timeout* is not proof the child is wedged: it says one call outlasted
/// its deadline. While other calls are being answered, or the child may host a
/// managed session, the child is kept and the caller simply sees a retryable
/// error. That keep is bounded: once [`MAX_CONSECUTIVE_TIMEOUTS`] calls have
/// timed out one after another with nothing answered in between, or the child
/// has been quiet for longer than its longest managed deadline, it is gone
/// quiet, and it is replaced like any other fault. Anything else (exit, a
/// stalled stdin, a broken protocol) leaves the connection unusable, so it is
/// replaced and the sessions it hosted are left to reconciliation, which
/// records a run whose Manvi is gone as released.
///
/// `issued` is when the faulting call was sent.
///
/// The slot is changed only if it still holds this very child: a fault
/// reported by a call that outlived its connection must not drop its successor.
fn record_fault(
    owner: &Mutex<Slot>,
    sidecar: &Arc<Sidecar>,
    fault: &HarnessError,
    issued: Instant,
) {
    if matches!(fault, HarnessError::Timeout(_)) {
        let (timeouts, quiet) = sidecar.note_timeout(issued, Instant::now());
        let bound = sidecar.longest_managed_deadline();
        if sidecar.hosts_sessions() {
            // A child that may host runs is kept, but not for ever.
            if !keep_is_exhausted(timeouts, quiet, bound) {
                return;
            }
            log::warn!(
                target: "harness",
                "the sidecar sent nothing for {timeouts} timed-out call(s) over {quiet:?} (bounds: {MAX_CONSECUTIVE_TIMEOUTS} calls, {bound:?}); replacing it although it may host runs: {:?}",
                sidecar.hosted_runs()
            );
        } else if sidecar.in_flight.load(Ordering::Acquire) > 0 {
            // Others are being answered: one slow call is not a wedged child.
            return;
        }
    }
    let Some(mut guard) = acquire_slot_for(owner, Instant::now() + DEFAULT_CALL_TIMEOUT) else {
        return;
    };
    let mut dropped = Dropped::default();
    if guard
        .sidecar
        .as_ref()
        .is_some_and(|live| Arc::ptr_eq(live, sidecar))
    {
        dropped = guard.drop_sidecar();
        guard.last_error = Some(fault.clone());
        guard.backoff_until = Some(Instant::now() + RESPAWN_BACKOFF);
    }
    drop(guard);
    dropped.notify();
}

/// One lazy profile session using the same bounded transport as the policy
/// harness. Older Manvi binaries can refuse this optional session independently.
pub(crate) struct ProfileConnection {
    slot: Mutex<Slot>,
    /// What Manvi's choice read as when this worker was made, for one that
    /// names no model.
    default_use: Option<String>,
    closing: std::sync::atomic::AtomicBool,
}

impl ProfileConnection {
    #[cfg(test)]
    pub(crate) fn new(
        profile: PathBuf,
        selection: Option<ModelSelection>,
    ) -> Result<Self, HarnessError> {
        Self::new_hosting(profile, selection, None)
    }

    /// [`Self::new`] for a worker whose `manvi serve` is hosted outside this
    /// process when `hosting` is given: the app passes the plan its setting
    /// makes ([`hosted::HostPlan::from_settings`]); anything else is the
    /// stdio child it always was.
    pub(crate) fn new_hosting(
        profile: PathBuf,
        selection: Option<ModelSelection>,
        hosting: Option<hosted::HostPlan>,
    ) -> Result<Self, HarnessError> {
        if !profile.is_absolute() {
            return Err(HarnessError::Protocol(
                "workbench database path must be absolute".into(),
            ));
        }
        Ok(Self {
            slot: Mutex::new(Slot {
                sidecar: None,
                last_error: None,
                backoff_until: None,
                profile: Some(profile),
                selection,
                closed: false,
                hosting,
                runs_lost: None,
            }),
            closing: std::sync::atomic::AtomicBool::new(false),
            default_use: None,
        })
    }

    pub(crate) fn started_for(mut self, default_use: Option<String>) -> Self {
        self.default_use = default_use;
        self
    }

    pub(crate) fn default_use(&self) -> Option<&str> {
        self.default_use.as_deref()
    }

    pub(crate) fn call(&self, op: &str, params: Value) -> Result<Value, HarnessError> {
        self.call_within(op, params, Budget::PerOp)
    }

    /// [`Self::call`] with the caller's own timeout, so a test can wedge a call
    /// inside its budget.
    #[cfg(all(test, unix))]
    pub(crate) fn call_fixed(
        &self,
        op: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, HarnessError> {
        self.call_within(op, params, Budget::Fixed(timeout))
    }

    /// The live stdio child's pid, if one is running.
    #[cfg(all(test, unix))]
    pub(crate) fn child_pid(&self) -> Option<u32> {
        let slot = self.slot.lock().unwrap();
        slot.sidecar
            .as_ref()
            .map(|live| live.child().lock().unwrap().id())
    }

    /// The runs the live connection may host, read without starting one:
    /// `Some` (empty when there is no connection) when the slot was read, and
    /// `None` when it was busy, because a read that could not be had is not a
    /// claim that nothing is hosted.
    pub(crate) fn hosted_runs(&self) -> Option<Vec<String>> {
        let guard = acquire_slot_for(&self.slot, Instant::now() + SLOT_PEEK)?;
        Some(
            guard
                .sidecar
                .as_ref()
                .map(|live| live.hosted_runs())
                .unwrap_or_default(),
        )
    }

    /// Registers what to do when a stdio child that may have hosted runs is
    /// replaced after a fault: those runs went with it, and the owner can
    /// record them as over without waiting for its next periodic sweep.
    pub(crate) fn on_runs_lost(&self, listener: RunsLost) {
        match acquire_slot_for(&self.slot, Instant::now() + SLOT_PEEK) {
            Some(mut guard) => guard.runs_lost = Some(listener),
            None => {
                log::warn!(target: "harness", "could not register the lost-runs listener: the profile worker was busy")
            }
        }
    }

    /// Forgets the respawn backoff a fault armed, so a test can see the next
    /// call start a new child.
    #[cfg(all(test, unix))]
    pub(crate) fn clear_backoff(&self) {
        let mut guard = self.slot.lock().unwrap();
        guard.last_error = None;
        guard.backoff_until = None;
    }

    /// The app recorded these runs as over (they ended on their own, or were
    /// released): the live connection no longer counts them as hosted. Never
    /// starts a connection; a busy slot leaves them for the bounded keep rule
    /// ([`MAX_CONSECUTIVE_TIMEOUTS`]) rather than waiting here.
    pub(crate) fn runs_ended(&self, ended: &[String]) {
        if ended.is_empty() {
            return;
        }
        let Some(guard) = acquire_slot_for(&self.slot, Instant::now() + SLOT_PEEK) else {
            log::info!(target: "harness", "the profile worker was busy; {} ended run(s) stay counted as hosted for now", ended.len());
            return;
        };
        if let Some(live) = guard.sidecar.as_ref() {
            live.forget_runs(ended);
        }
    }

    fn call_within(&self, op: &str, params: Value, budget: Budget) -> Result<Value, HarnessError> {
        if !matches!(
            op,
            "work.enhancements.generate"
                | "work.enhancements.configuration"
                | "work.enhancements.wake"
                | "work.enhancements.worker"
                | "work.runs.managed.prepare"
                | "work.runs.managed.activate"
                | "work.runs.managed.stop"
                | "work.runs.managed.continue"
                | "work.verify.task"
                | "work.verify.get"
                | "work.enhancements.refine"
                | "work.assist.complete"
                | "work.scan.gaps"
                | "work.scan.get"
                | "work.scan.cancel"
                | "work.tasks.suggest"
                | "work.tasks.organize"
                | "work.review.pr"
                | "work.mavi.start"
        ) {
            return Err(HarnessError::Protocol(
                "unsupported profile worker operation".into(),
            ));
        }
        if self.closing.load(std::sync::atomic::Ordering::Acquire) {
            return Err(HarnessError::Unavailable(
                "the profile worker is shutting down".into(),
            ));
        }
        call_in_slot(&self.slot, op, Some(params), budget, Some(&self.closing))
    }

    /// Calls `op` for the Mavi thread `session` on the very Manvi that started
    /// it. One that was replaced took the thread with it, so this never starts
    /// or reaches another.
    #[cfg(any(feature = "gui", test))]
    pub(crate) fn call_mavi(
        &self,
        op: &str,
        session: &str,
        params: Value,
    ) -> Result<Value, HarnessError> {
        let live = acquire_slot_for(&self.slot, Instant::now() + DEFAULT_CALL_TIMEOUT)
            .ok_or_else(|| {
                HarnessError::Busy("the profile worker was busy for the whole budget".into())
            })?
            .sidecar
            .clone();
        let hosting = live.filter(|live| relock(&live.hosted).contains(mavi_key(session).as_str()));
        let Some(sidecar) = hosting else {
            return Err(HarnessError::Unavailable(
                "the Manvi that ran this thread is gone".into(),
            ));
        };
        let timeout = advertised_timeout(&sidecar.hello, op).unwrap_or_else(|| op_deadline(op));
        let issued = Instant::now();
        let outcome = sidecar.call(op, Some(params), timeout);
        if let Err(e) = &outcome {
            if retriable_transport_fault(e) {
                record_fault(&self.slot, &sidecar, e, issued);
            }
        }
        outcome
    }

    /// Whether what this worker starts keeps running when the app quits.
    /// `None` when it was too busy to say.
    #[cfg(feature = "gui")]
    pub(crate) fn outlives_app(&self) -> Option<bool> {
        acquire_slot_for(&self.slot, Instant::now() + DEFAULT_CALL_TIMEOUT)
            .map(|guard| guard.hosting.is_some())
    }

    /// What this worker's sidecar declared at handshake, spawning it if it has
    /// not run yet.
    ///
    /// Read from the *profile* slot on purpose. The policy slot spawns without
    /// a workbench module, so it never configures a managed lane and never
    /// publishes an adapter set — asking it would answer "did not say" for
    /// every build, new or old, and a gate fed that answer is no gate at all.
    pub(crate) fn handshake(&self) -> Result<(String, HelloResult), HarnessError> {
        if self.closing.load(std::sync::atomic::Ordering::Acquire) {
            return Err(HarnessError::Unavailable(
                "the profile worker is shutting down".into(),
            ));
        }
        let mut guard = acquire_slot_for(&self.slot, Instant::now() + DEFAULT_CALL_TIMEOUT)
            .ok_or_else(|| {
                HarnessError::Busy(
                    "the profile worker was busy for the whole handshake budget".into(),
                )
            })?;
        if guard.closed {
            return Err(HarnessError::Unavailable(
                "the profile worker is shutting down".into(),
            ));
        }
        let sidecar = guard.ensure()?;
        Ok((sidecar.binary.clone(), sidecar.hello.clone()))
    }

    /// Drops the live child (6 s grace) so the next call can spawn with a new
    /// model selection. Distinct from [`Self::shutdown`]: the connection stays
    /// reusable and does not refuse later work.
    pub(crate) fn retire(&self) -> bool {
        let Some(mut guard) =
            acquire_slot_for(&self.slot, Instant::now() + Duration::from_millis(1200))
        else {
            return false;
        };
        // A hosted server keeps what it was started with (the Claude key, the
        // model), and a retire is the signal that one of them changed. The
        // server is not stopped here — it may hold runs — but marked, so the
        // next connection that finds it holding none replaces it.
        #[cfg(unix)]
        if let Some(plan) = &guard.hosting {
            if let Err(why) = hosted::mark_restart(&plan.paths) {
                log::warn!(target: "harness", "could not mark the hosted Manvi for replacement: {why}");
            }
        }
        let dropped = guard.drop_sidecar();
        guard.last_error = None;
        guard.backoff_until = None;
        drop(guard);
        dropped.notify();
        true
    }

    /// Whether retiring this connection could end runs: they live in a stdio
    /// child, and a connection too busy to say may have one.
    pub(crate) fn would_end_runs(&self) -> bool {
        let Some(guard) =
            acquire_slot_for(&self.slot, Instant::now() + Duration::from_millis(1200))
        else {
            return true;
        };
        guard
            .sidecar
            .as_ref()
            .is_some_and(|sidecar| !sidecar.is_hosted() && !sidecar.hosted_runs().is_empty())
    }

    /// Closes the worker for an exit. A hosted server is disconnected from —
    /// and first told to stop its runs when the quit chose that — never
    /// killed. The round trip to stop them happens with the slot released.
    pub(crate) fn shutdown(&self) -> bool {
        self.closing
            .store(true, std::sync::atomic::Ordering::Release);
        let Some(mut guard) =
            acquire_slot_for(&self.slot, Instant::now() + Duration::from_millis(1200))
        else {
            return false;
        };
        // A repeat (a worker closed once by a refused call and again by the
        // quit) has nothing left to settle and must not dial again.
        #[cfg(unix)]
        let repeat = guard.closed;
        guard.closed = true;
        let sidecar = guard.sidecar.take();
        // What a dial to a server this worker is not connected to would need.
        #[cfg(unix)]
        let unconnected = guard.hosting.clone().map(|plan| {
            (
                guard.profile.clone().unwrap_or_default(),
                guard.selection.clone(),
                plan,
            )
        });
        drop(guard);
        match sidecar {
            Some(sidecar) if sidecar.is_hosted() => {
                settle_hosted(&sidecar, hosted::exit_choice());
            }
            Some(sidecar) => sidecar.terminate(),
            // No connection: a replaced or faulted one, or none made yet this
            // launch. A hosted server may still hold the runs from an earlier
            // launch, and a quit that chose to stop them must not leave them
            // because this worker happened not to be connected.
            None =>
            {
                #[cfg(unix)]
                if !repeat && hosted::exit_choice() == hosted::ExitChoice::Stop {
                    if let Some((profile, selection, plan)) = unconnected {
                        stop_unconnected_hosted(&profile, selection.as_ref(), &plan);
                    }
                }
            }
        }
        true
    }

    /// What the hosted server holds, for run reconciliation: connects to one
    /// that is already running (never starts one) and asks it.
    pub(crate) fn hosted_view(&self) -> hosted::View {
        #[cfg(not(unix))]
        return hosted::View::NotHosting;
        #[cfg(unix)]
        {
            let sidecar = {
                let Some(mut guard) =
                    acquire_slot_for(&self.slot, Instant::now() + Duration::from_secs(3))
                else {
                    return hosted::View::Unknown(
                        "the profile worker was busy for the whole budget".into(),
                    );
                };
                let Some(plan) = guard.hosting.clone() else {
                    return hosted::View::NotHosting;
                };
                if guard.closed {
                    return hosted::View::NotHosting;
                }
                match guard.sidecar.clone() {
                    Some(live) if live.is_hosted() => live,
                    // Running as the stdio child: the hosted server, if any,
                    // is not this worker's to read.
                    Some(_) => return hosted::View::NotHosting,
                    None => {
                        let profile = guard.profile.clone().unwrap_or_default();
                        match spawn_hosted(
                            &profile,
                            guard.selection.as_ref(),
                            &plan,
                            HostMode::Adopt,
                        ) {
                            Ok(adopted) => {
                                guard.install(adopted);
                                match guard.sidecar.clone() {
                                    Some(live) => live,
                                    None => return hosted::View::Gone,
                                }
                            }
                            Err(HostedFailure::Gone) => return hosted::View::Gone,
                            Err(HostedFailure::Blocked(error)) => {
                                hosted::observe(hosted::Observed::Blocked(error.message()));
                                return hosted::View::Unknown(error.message());
                            }
                            Err(HostedFailure::Fallback(why)) => return hosted::View::Unknown(why),
                        }
                    }
                }
            };
            sidecar.hosted_view()
        }
    }
}

/// Types a call's result, so every caller does not repeat the decode.
pub fn call_typed<T: serde::de::DeserializeOwned>(
    op: &str,
    params: impl Serialize,
    timeout: Duration,
) -> Result<T, HarnessError> {
    let params = serde_json::to_value(params)
        .map_err(|e| HarnessError::Protocol(format!("could not encode {} params: {}", op, e)))?;
    let raw = call(op, Some(params), timeout)?;
    serde_json::from_value(raw)
        .map_err(|e| HarnessError::Protocol(format!("could not decode {} result: {}", op, e)))
}

/// True for the faults that mean *this connection* broke, as opposed to a
/// definitive answer or a structural condition: exactly the set worth
/// retrying once on a freshly spawned child.
fn retriable_transport_fault(e: &HarnessError) -> bool {
    matches!(
        e,
        HarnessError::Timeout(_) | HarnessError::Unavailable(_) | HarnessError::Protocol(_)
    )
}

/// Issues one short policy-verdict operation, retrying once on a fresh
/// connection when the first attempt faults the transport.
///
/// A verdict is milliseconds of harness work; when it times out the likely
/// cause is a wedged connection, not a downed gate. Without the retry, one
/// slow verdict faults the sidecar and arms the respawn backoff — thirty
/// seconds in which every mutating action proceeds unchecked. This turns that
/// single unlucky round trip into a fresh spawn plus one more chance before
/// anything runs unchecked.
///
/// Long AI generations deliberately go through [`call_typed`] instead: they
/// legitimately run for many seconds, and re-issuing one against a fresh
/// child would double their worst-case cost for no safety gain.
pub fn call_policy<T: serde::de::DeserializeOwned>(
    op: &str,
    params: impl Serialize,
    timeout: Duration,
) -> Result<T, HarnessError> {
    // Every request to the one process-global sidecar serializes against the
    // tests that install a fake into it. Taken here, at the funnel, rather
    // than left to each test to remember: the consumers are every code path
    // that gates a command or a file write, which is not a list anyone can
    // keep current, and a test that forgets does not fail loudly — it asserts
    // against another test's canned verdict, which can just as easily pass.
    // Reentrant, so a test holding the guard across install-then-request does
    // not block against itself.
    #[cfg(test)]
    let _serial = (!SERIAL_LENT.with(std::cell::Cell::get)).then(test_serial);
    let params = serde_json::to_value(params)
        .map_err(|e| HarnessError::Protocol(format!("could not encode {} params: {}", op, e)))?;
    // A sidecar already inside its respawn backoff did not fault on this call:
    // its stored error is replayed without a spawn. Retrying then would clear
    // the backoff, so a `manvi serve` that dies at every start was respawned
    // twice per gated action instead of once per 30 s.
    let backing_off = in_respawn_backoff();
    match call_typed::<T>(op, Some(params.clone()), timeout) {
        Ok(v) => Ok(v),
        Err(e) if !backing_off && retriable_transport_fault(&e) => {
            // The first fault already dropped the child and armed the respawn
            // backoff inside [`call`]; clear it so the retry is allowed to
            // spawn at all, then let the second attempt decide the outcome.
            // Only the backoff is cleared: `reset` also kills whichever child
            // is live, and with several verdicts in flight that child is one
            // the other callers are still waiting on (or one a peer has just
            // respawned). A fault that warranted dropping the child already
            // dropped it, in `record_fault`.
            clear_respawn_backoff();
            call_typed::<T>(op, Some(params), timeout)
        }
        Err(e) => Err(e),
    }
}

/// [`call_policy`] on `lane`.
///
/// The hook lane makes one attempt and reports its fault: the caller is a hook
/// that holds a per-call path of its own to fall back on, so a retry here would
/// only spend the hook's deadline twice. A fault still drops this lane's child
/// (see [`record_fault`]), so the next request starts a fresh one.
pub(crate) fn call_policy_on<T: serde::de::DeserializeOwned>(
    lane: Lane,
    op: &str,
    params: impl Serialize,
    timeout: Duration,
) -> Result<T, HarnessError> {
    match lane {
        Lane::Shared => call_policy(op, params, timeout),
        // No `test_serial` here, unlike `call_policy`: this lane is reached from
        // the app's mailbox threads, and a test that holds the serial across a
        // hook-over-the-socket round trip would wait on its own handler. The
        // tests that drive it hold the serial for the whole round trip.
        Lane::Hook => {
            let params = serde_json::to_value(params).map_err(|e| {
                HarnessError::Protocol(format!("could not encode {} params: {}", op, e))
            })?;
            let raw = call_in_slot(hook_slot(), op, Some(params), Budget::Fixed(timeout), None)?;
            serde_json::from_value(raw).map_err(|e| {
                HarnessError::Protocol(format!("could not decode {} result: {}", op, e))
            })
        }
    }
}

/// What the sidecar answered at handshake, without provoking a spawn beyond
/// the first.
///
/// A poisoned slot is recovered through [`recover_slot`], which drops the
/// possibly-corrupt session the panicking holder left behind.
pub fn handshake() -> Result<(String, HelloResult), HarnessError> {
    // Same reasoning as `call`: a single `try_lock` turned a harness that is
    // merely busy into `HarnessStatus { available: false }`, which reads as
    // "no harness installed" everywhere it is consumed — including the guard
    // that decides whether the gate tests run at all.
    let mut guard = acquire_slot(Instant::now() + Duration::from_millis(500)).ok_or_else(|| {
        HarnessError::Busy("harness is busy with an in-flight operation".to_string())
    })?;
    let sidecar = guard.ensure()?;
    Ok((sidecar.binary.clone(), sidecar.hello.clone()))
}

/// Whether the next call would be refused by the respawn backoff rather than
/// reach a sidecar. A slot that is busy is talking to a live sidecar, so it is
/// not backing off.
fn in_respawn_backoff() -> bool {
    acquire_slot(Instant::now() + Duration::from_millis(50)).is_some_and(|slot| {
        slot.sidecar.is_none()
            && slot
                .backoff_until
                .is_some_and(|until| Instant::now() < until)
    })
}

/// Forgets the shared slot's respawn backoff without touching its child.
fn clear_respawn_backoff() {
    let mut guard = slot().lock().unwrap_or_else(recover_slot);
    guard.last_error = None;
    guard.backoff_until = None;
}

/// Forgets the backoff so the next call retries immediately. The UI's
/// "reconnect" affordance.
///
/// A poisoned slot is recovered through [`recover_slot`] rather than left
/// locked: the fields being cleared are plain bookkeeping, and leaving them
/// stale behind a poisoned lock would keep the 30s respawn backoff alive with
/// no way to reset it.
pub fn reset() {
    let mut guard = slot().lock().unwrap_or_else(recover_slot);
    let _ = guard.drop_sidecar();
    guard.last_error = None;
    guard.backoff_until = None;
    drop(guard);
    let mut hook = hook_slot()
        .lock()
        .unwrap_or_else(|poisoned| recover_slot_for(hook_slot(), poisoned));
    let _ = hook.drop_sidecar();
    hook.last_error = None;
    hook.backoff_until = None;
}

/// True when this build knows how to ask for `op` and the running sidecar
/// serves it.
pub fn serves(hello: &HelloResult, op: &str) -> bool {
    hello.ops.iter().any(|o| o == op)
}

/// Kills any live sidecar child, for application exit, and for a hook process
/// before it exits: a process that ends through `process::exit` runs no
/// destructor, so this is what removes its sidecars' state directories.
///
/// The slot lives in a static, and statics never drop — without this, a live
/// `manvi serve` would be orphaned when the UI process quits. Dropping the
/// slot's sidecar runs the full clean-shutdown escalation ladder (stdin EOF,
/// grace wait, kill). Idempotent by construction (second call sees `None`)
/// and safe to fire on both `RunEvent::ExitRequested` and `RunEvent::Exit`,
/// whichever the platform delivers: a later harness call simply respawns.
///
/// Lock safety: the slot lock is held only for bookkeeping, so this normally
/// gets it at once; it still retries `try_lock` for ~1.2s and then gives up
/// rather than stalling quit. Giving up is best-effort by design: once the
/// process exits, the child's stdin closes and its documented EOF shutdown
/// applies.
pub fn shutdown() {
    let deadline = Instant::now() + Duration::from_millis(1200);
    for owner in [slot(), hook_slot()] {
        drop_on_exit(owner, deadline);
    }
}

/// [`shutdown`] for a hook process that is about to exit, whose exit is held to
/// a budget the host enforces (a hook killed after its decision was printed
/// loses the decision). Each slot is tried once with no wait, and a child gets
/// no grace: it is killed and reaped at once and its state directory removed.
/// A slot a call still holds is left; `procguard::reap_all` takes its child
/// and the next process's sweep takes its directory.
pub fn shutdown_for_hook_exit() {
    for owner in [slot(), hook_slot()] {
        let sidecar = match owner.try_lock() {
            Ok(mut guard) => guard.sidecar.take(),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                poisoned.into_inner().sidecar.take()
            }
            Err(std::sync::TryLockError::WouldBlock) => None,
        };
        if let Some(sidecar) = sidecar {
            sidecar.terminate_within(Duration::ZERO);
        }
    }
}

fn drop_on_exit(owner: &Mutex<Slot>, deadline: Instant) {
    loop {
        match owner.try_lock() {
            // A quit is not told which runs went with the child: nothing is
            // left to record them.
            Ok(mut guard) => {
                let _ = guard.drop_sidecar();
                return;
            }
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                let _ = poisoned.into_inner().drop_sidecar();
                return;
            }
            // Another caller is mid-round-trip; wait briefly, then let exit
            // proceed. A bounded give-up is deliberate here.
            Err(std::sync::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return;
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // The shutdown tests below ask the same question `procguard`'s own do: did
    // a helper the fixture forked outlive the process that owned it.
    #[cfg(unix)]
    use crate::test_support::{announced_pid, process_alive, wait_gone};
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;

    /// Regression: an undecodable stdout line used to return
    /// HarnessError::Protocol, which drops a healthy sidecar and starts the
    /// 30s respawn backoff. Noise must be ignored instead; only a line
    /// addressed to this call that cannot decode is a protocol fault.
    #[test]
    fn undecodable_noise_is_ignored_not_faulted() {
        for noise in [
            "",
            "   ",
            "manvi: starting up",
            "[2026-08-25] notice",
            "{not json at all",
            r#"{"id": "999", "broken"#,
            // A valid response belonging to some other call.
            r#"{"id":"other","ok":true,"result":{"x":1}}"#,
        ] {
            assert!(
                matches!(classify_line(noise, "42"), LineOutcome::Ignore),
                "line {noise:?} must not fault the sidecar"
            );
        }
    }

    #[test]
    fn matching_id_yields_the_answer() {
        let line = r#"{"id":"7","ok":true,"result":{"allowed":true}}"#;
        match classify_line(line, "7") {
            LineOutcome::Answer(r) => {
                assert!(r.ok);
                assert_eq!(
                    r.result.unwrap_or(Value::Null)["allowed"],
                    Value::Bool(true)
                );
            }
            other => panic!("expected Answer, got {other:?}"),
        }
    }

    #[test]
    fn refused_answer_is_delivered_not_ignored() {
        let line = r#"{"id":"7","ok":false,"error":{"code":"E_BLOCKED","message":"no","retryable":false}}"#;
        match classify_line(line, "7") {
            LineOutcome::Answer(r) => {
                assert!(!r.ok);
                assert_eq!(r.error.unwrap().code, "E_BLOCKED");
            }
            other => panic!("expected Answer, got {other:?}"),
        }
    }

    #[test]
    fn malformed_response_with_our_id_is_a_fault() {
        // Carries our id, so it claims to answer us — but it lacks the
        // mandatory `ok` field. Retrying cannot help; this faults.
        let outcome = classify_line(r#"{"id":"9","result":null}"#, "9");
        assert!(
            matches!(outcome, LineOutcome::Fault(_)),
            "expected Fault, got {outcome:?}"
        );
    }

    /// Regression (slot-lock hardening, corrected): while one gated action
    /// holds the slot, a second caller must neither queue forever nor give up
    /// instantly. It waits out its own timeout, then reports `Busy`.
    ///
    /// This test previously asserted a *single* `try_lock` — fail fast,
    /// always. That expectation was wrong, and wrong in the dangerous
    /// direction. The slot is held across a whole round trip, so two
    /// overlapping gated actions — the ordinary case, since the UI polls
    /// harness status while a commit or push is being judged — produced a
    /// `Busy`, and `check_command` renders any error as an *unchecked*
    /// verdict, which does not block. `git push --force` went through the gate
    /// that exists to refuse it, recorded only as "unguarded". Fast-fail
    /// bought UI latency that no caller wanted: every one of them already runs
    /// off the UI thread.
    ///
    /// Both halves live in one test because they share the process-wide slot;
    /// as separate `#[test]`s cargo's threads would race them against
    /// each other.
    #[test]
    fn a_waiter_sits_out_the_holder_but_still_gives_up_bounded() {
        // Share the slot tests' serialization: the poisoned-slot fixture
        // holds a transiently poisoned mutex, and this test's plain `lock`
        // must never observe that window.
        let _serial = test_serial();
        // Held for the caller's whole budget: `Busy` is honest, but only
        // after the wait. Going through `super::call` keeps the real seam —
        // the one that renders an unchecked verdict — under test.
        let holder = slot().lock().expect("acquire slot to simulate a call");
        let started = Instant::now();
        let err = super::call("policy.check", None, Duration::from_millis(200))
            .expect_err("slot is held for the whole budget");
        let waited = started.elapsed();
        drop(holder);
        assert_eq!(err.code(), "busy");
        assert!(matches!(err, HarnessError::Busy(ref m) if m.contains("was not sent")));
        assert!(
            waited >= Duration::from_millis(150),
            "gave up after {waited:?} without waiting out its 200ms budget"
        );
        assert!(
            waited < Duration::from_secs(2),
            "waited {waited:?}; the caller queued instead of giving up"
        );

        // Released within the budget: the waiter gets the slot. This is the
        // case that used to fault instantly and un-gate the action.
        let held_for = Duration::from_millis(300);
        let (tx, rx) = mpsc::channel::<()>();
        let holder = thread::spawn(move || {
            let _guard = slot()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            tx.send(()).expect("signal that the slot is held");
            thread::sleep(held_for);
        });
        rx.recv().expect("holder took the slot");

        let started = Instant::now();
        let acquired = acquire_slot(Instant::now() + Duration::from_secs(5));
        assert!(
            acquired.is_some(),
            "a waiter within its budget must get the slot, not a Busy fault"
        );
        drop(acquired);
        assert!(
            started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(5)),
            "the waiter should wake as soon as the holder releases"
        );
        holder.join().expect("holder thread");
    }

    /// Spawns a shell script the way production spawns the harness — through
    /// `procguard`, so the child leads a process group and the shutdown ladder
    /// has the registration it needs. A child shape the tests can reach but
    /// production cannot is a child shape the tests are not really covering.
    fn registered_script(
        script: &str,
    ) -> (
        Child,
        crate::procguard::Registration,
        std::process::ChildStdin,
    ) {
        let mut command = Command::new("sh");
        command
            .args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, guard) = crate::procguard::spawn(
            &mut command,
            "shutdown fixture",
            crate::procguard::Ownership::Owned,
        )
        .expect("spawn fixture");
        let stdin = child.stdin.take().expect("piped stdin");
        (child, guard, stdin)
    }

    /// A child that honors stdin EOF exits on its own inside the grace
    /// window; no kill is needed and the exit status is its own.
    #[test]
    fn shutdown_closes_stdin_and_lets_an_honoring_child_exit_cleanly() {
        let (mut child, guard, stdin) = registered_script("cat > /dev/null; echo done >&2");

        let started = Instant::now();
        shutdown_child(
            &mut child,
            Some(stdin),
            crate::test_support::coverage_relaxed(Duration::from_millis(500)),
            &guard,
        );
        let status = child.wait().expect("reap");
        assert!(
            started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_millis(2_000)),
            "clean exit should not wait out the full grace"
        );
        assert!(status.success(), "child exited on EOF, not killed");
    }

    /// A child that ignores EOF is killed at the grace deadline; the total
    /// shutdown stays bounded by roughly the grace period.
    #[test]
    fn shutdown_escalates_to_kill_when_child_ignores_eof() {
        let (mut child, guard, stdin) = registered_script("sleep 30");

        let started = Instant::now();
        shutdown_child(&mut child, Some(stdin), Duration::from_millis(200), &guard);
        let elapsed = started.elapsed();
        let status = child.wait().expect("reap after kill");
        assert!(
            elapsed >= Duration::from_millis(180),
            "escalation fired early: {elapsed:?}"
        );
        assert!(
            elapsed < crate::test_support::coverage_relaxed(Duration::from_millis(3_000)),
            "shutdown exceeded grace materially: {elapsed:?}"
        );
        assert!(!status.success(), "a SIGKILLed sleep cannot report success");
    }

    /// Regression: the clean path escalated with `child.kill()` — the direct
    /// child and nothing else — so a harness that forked a helper and then
    /// ignored the EOF kept that helper. Observed while rewriting the retry
    /// test: four abandoned readers with ppid 1, the oldest 27 minutes old,
    /// outliving the test binary that started them.
    #[cfg(unix)]
    #[test]
    fn shutdown_takes_a_helper_a_stubborn_child_forked() {
        let (mut child, guard, stdin) = registered_script("sleep 30 & echo $!; exec sleep 30");
        let helper = announced_pid(&mut child);
        assert!(process_alive(helper), "fixture never started its helper");

        shutdown_child(&mut child, Some(stdin), Duration::from_millis(200), &guard);

        assert!(
            wait_gone(helper, Duration::from_secs(5)),
            "the helper survived an escalation aimed at its parent alone"
        );
    }

    /// The same leak from the other end of the ladder, and the harder half: an
    /// *honorable* child is reaped by the grace loop, and a pid that has been
    /// waited on is no longer ours to signal — so a shutdown that polls
    /// `try_wait` has already lost the right to clean up after it.
    #[cfg(unix)]
    #[test]
    fn shutdown_takes_a_helper_an_honoring_child_left_behind() {
        let (mut child, guard, stdin) = registered_script("sleep 30 & echo $!; cat > /dev/null");
        let helper = announced_pid(&mut child);
        assert!(process_alive(helper), "fixture never started its helper");

        shutdown_child(
            &mut child,
            Some(stdin),
            crate::test_support::coverage_relaxed(Duration::from_millis(500)),
            &guard,
        );

        let status = child.wait().expect("reap");
        assert!(
            status.success(),
            "the group sweep must not turn a clean exit into a kill: {status:?}"
        );
        assert!(
            wait_gone(helper, Duration::from_secs(5)),
            "the helper outlived the sidecar whose child forked it"
        );
    }

    /// Builds a live [`Sidecar`] around an arbitrary shell script, mirroring
    /// `spawn`'s reader plumbing but skipping its handshake — each test wants
    /// a different script and a different deadline.
    pub(super) fn scripted_sidecar(script: &str, write_deadline: Duration) -> Sidecar {
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Through the same seam production uses, so the helper cannot drift
        // into testing a child shape that never ships.
        let (mut child, guard) = crate::procguard::spawn(
            &mut command,
            "scripted sidecar",
            crate::procguard::Ownership::Owned,
        )
        .expect("spawn scripted sidecar");
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");

        let child = std::sync::Arc::new(Mutex::new(child));
        let guard = std::sync::Arc::new(guard);
        let shutting_down = std::sync::Arc::new(AtomicBool::new(false));
        let rx = spawn_stdout_pump(stdout, child.clone(), guard.clone(), shutting_down.clone());

        let tail = std::sync::Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL_LINES)));
        let tail_writer = tail.clone();
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if let Ok(mut buf) = tail_writer.lock() {
                    if buf.len() == STDERR_TAIL_LINES {
                        buf.pop_front();
                    }
                    buf.push_back(line);
                }
            }
        });

        Sidecar {
            peer: Peer::Child { child, guard },
            stdin: Mutex::new(Some(Box::new(stdin))),
            inbox: Inbox::new(rx),
            stderr: tail,
            hello: HelloResult::default(),
            binary: "scripted".into(),
            handed: Vec::new(),
            next_id: AtomicU64::new(0),
            in_flight: AtomicUsize::new(0),
            hosted: Mutex::new(HashSet::new()),
            write_deadline,
            shutdown_grace: SHUTDOWN_GRACE,
            shutting_down,
            scratch: None,
            stall: Mutex::new(Stall::default()),
        }
    }

    /// The defect: the stdout pump returned on EOF without reaping, so a child
    /// that exited stayed a zombie holding its pid, and its runs "still
    /// running", until the next harness call looked.
    #[cfg(unix)]
    #[test]
    fn a_child_that_closes_its_stdout_is_reaped_by_the_pump() {
        let sidecar = scripted_sidecar("exit 0", WRITE_DEADLINE);
        let pid = i32::try_from(relock(sidecar.child()).id()).expect("pid");
        let deadline = Instant::now() + Duration::from_secs(5);
        // SAFETY: signal 0 only probes; a zombie still answers it, a reaped
        // pid does not.
        while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            unsafe { libc::kill(pid, 0) } != 0,
            "the exited sidecar was left unreaped"
        );
    }

    /// A farewell larger than any pipe: `lines` lines of 100 bytes each, then a
    /// clean exit 0. `cat` consumes stdin first, so the output only starts once
    /// the owner has closed stdin.
    #[cfg(unix)]
    fn farewell_script(lines: usize, fd: &str) -> String {
        format!(
            "cat > /dev/null; yes '{}' | head -n {lines} >{fd}; exit 0",
            "x".repeat(99)
        )
    }

    /// Drops the sidecar (the production shutdown ladder: stdin EOF, grace,
    /// group kill) and returns how its child ended, so a test can tell a child
    /// that finished on its own (`code() == Some(0)`) from one that was
    /// SIGKILLed (`signal() == Some(9)`).
    #[cfg(unix)]
    fn status_after_shutdown(sidecar: Sidecar) -> (std::process::ExitStatus, Duration) {
        let child = sidecar.child().clone();
        let started = Instant::now();
        drop(sidecar);
        let took = started.elapsed();
        let status = relock(&child).wait().expect("cached status");
        (status, took)
    }

    /// Polls for the child's exit without holding its lock across the wait: the
    /// pumps reap through that lock, so a test that blocks in `wait()` under it
    /// would stop the very kill or reap it is observing.
    #[cfg(unix)]
    fn status_when_it_exits(child: &Mutex<Child>) -> std::process::ExitStatus {
        let deadline =
            Instant::now() + crate::test_support::coverage_relaxed(Duration::from_secs(10));
        loop {
            if let Some(status) = relock(child).try_wait().expect("poll child") {
                return status;
            }
            assert!(Instant::now() < deadline, "the child never exited");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Characterization (ft-487108b9), established against the unmodified
    /// code: a 1 MiB single-line farewell on stdout is drained by the pump
    /// through the grace (one frame, under the 4 MiB cap), so the child exits 0.
    #[cfg(unix)]
    #[test]
    fn shutdown_lets_a_child_write_a_megabyte_to_stdout_and_exit() {
        let mut sidecar = scripted_sidecar(
            "cat > /dev/null; head -c 1048576 /dev/zero | tr '\\0' x; echo; exit 0",
            WRITE_DEADLINE,
        );
        sidecar.shutdown_grace = crate::test_support::coverage_relaxed(Duration::from_secs(5));
        let (status, took) = status_after_shutdown(sidecar);
        assert_eq!(
            status.code(),
            Some(0),
            "reaped by SIGKILL, not its own exit"
        );
        assert!(took < Duration::from_secs(4), "shutdown took {took:?}");
    }

    /// The defect (ft-487108b9): a farewell of more lines than the stdout queue
    /// holds, and more bytes than a pipe holds. Nobody consumes the queue during
    /// `terminate`, so the pump's `Full` faulted the connection, and that kill
    /// queued on the child lock the grace held: the pump stopped reading, the
    /// child blocked on its full pipe, and the grace ended in SIGKILL.
    #[cfg(unix)]
    #[test]
    fn shutdown_lets_a_child_write_many_stdout_lines_and_exit() {
        let mut sidecar = scripted_sidecar(&farewell_script(20_000, "&1"), WRITE_DEADLINE);
        sidecar.shutdown_grace = crate::test_support::coverage_relaxed(Duration::from_secs(5));
        let (status, took) = status_after_shutdown(sidecar);
        assert_eq!(
            status.code(),
            Some(0),
            "killed during its own farewell: {status:?}"
        );
        assert!(took < Duration::from_secs(4), "shutdown took {took:?}");
    }

    /// Characterization: stderr is piped and read by its own thread for the
    /// life of the child, so a stderr-heavy farewell cannot wedge the grace.
    #[cfg(unix)]
    #[test]
    fn shutdown_lets_a_child_write_a_flood_to_stderr_and_exit() {
        let mut sidecar = scripted_sidecar(&farewell_script(20_000, "&2"), WRITE_DEADLINE);
        sidecar.shutdown_grace = crate::test_support::coverage_relaxed(Duration::from_secs(5));
        let (status, took) = status_after_shutdown(sidecar);
        assert_eq!(
            status.code(),
            Some(0),
            "stderr wedged the shutdown: {status:?}"
        );
        assert!(took < Duration::from_secs(4), "shutdown took {took:?}");
    }

    /// Characterization of the EOF path: the child closes stdout, the pump's
    /// `reap_after_eof` holds the child lock for `EOF_REAP_GRACE`, and the child
    /// then floods stderr. The stderr thread drains independently of that lock,
    /// so the child finishes on its own inside the grace.
    #[cfg(unix)]
    #[test]
    fn a_child_that_closes_stdout_then_floods_stderr_exits_on_its_own() {
        let sidecar = scripted_sidecar(
            &format!(
                "exec >&-; yes '{}' | head -n 20000 >&2; exit 0",
                "x".repeat(99)
            ),
            WRITE_DEADLINE,
        );
        let child = sidecar.child().clone();
        let status = status_when_it_exits(&child);
        assert_eq!(
            status.code(),
            Some(0),
            "SIGKILLed in the EOF grace: {status:?}"
        );
        drop(sidecar);
    }

    /// The hostile-child protection the shutdown carve-out must not remove: a
    /// queue overflow while the sidecar is NOT shutting down still kills. (The
    /// existing idle-flood test covers the bound itself; this one pins that the
    /// kill is by SIGKILL of a child that would otherwise run on.)
    #[cfg(unix)]
    #[test]
    fn a_stdout_flood_in_normal_operation_still_kills_the_child() {
        let script = format!(
            "i=0; while [ $i -lt {} ]; do printf 'noise-%s\\n' \"$i\"; i=$((i + 1)); done; exec sleep 30",
            MAX_QUEUED_STDOUT_FRAMES + 1
        );
        let sidecar = scripted_sidecar(&script, WRITE_DEADLINE);
        let child = sidecar.child().clone();
        let status = status_when_it_exits(&child);
        assert_eq!(status.signal(), Some(9), "flood did not kill: {status:?}");
        drop(sidecar);
    }

    /// The criterion "a policy check completes in under 1 s while a 10 s
    /// capability probe is in flight", against the real client path
    /// (`call_in_slot`, the slot, the multiplexed inbox) and a fake sidecar
    /// that holds the probe for 10 s while answering everything else at once.
    /// It passes on main: the slot is held only to pick the child, never across
    /// the round trip, and answers are routed by id. This is a regression
    /// guard for that, not a fix.
    #[test]
    fn a_policy_check_is_not_queued_behind_a_ten_second_probe() {
        let script = r#"while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
  case "$line" in
    *capability.probe*) ( sleep 10; printf '{"id":"%s","ok":true,"result":{}}\n' "$id" ) & ;;
    *) printf '{"id":"%s","ok":true,"result":{"verdict":"allow"}}\n' "$id" ;;
  esac
done"#;
        let sidecar = Arc::new(scripted_sidecar(script, WRITE_DEADLINE));
        let owner: &'static Mutex<Slot> = Box::leak(Box::new(Mutex::new(Slot {
            sidecar: Some(sidecar),
            last_error: None,
            backoff_until: None,
            profile: None,
            selection: None,
            closed: false,
            hosting: None,
            runs_lost: None,
        })));
        let probe = thread::spawn(move || {
            call_in_slot(
                owner,
                "capability.probe",
                None,
                Budget::Fixed(Duration::from_secs(20)),
                None,
            )
        });
        thread::sleep(Duration::from_millis(300));
        let started = Instant::now();
        let verdict = call_in_slot(
            owner,
            "policy.check",
            Some(serde_json::json!({"argv": ["git", "status"]})),
            Budget::Fixed(Duration::from_secs(5)),
            None,
        )
        .expect("the policy check was answered");
        let took = started.elapsed();
        assert_eq!(verdict["verdict"], "allow");
        assert!(
            took < Duration::from_secs(1),
            "the policy check waited {took:?} behind the probe"
        );
        assert!(!probe.is_finished(), "the probe should still be in flight");
        // Tear the fake down without waiting out the probe.
        let _ = relock(owner).drop_sidecar();
        let _ = probe.join();
    }

    /// A checkout with a `manvi` in it, by the files Git keeps, and that program's path.
    #[cfg(unix)]
    fn repository_with_a_manvi(top: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        for dir in [".git/objects", ".git/refs", "tools"] {
            std::fs::create_dir_all(top.join(dir)).expect("folder");
        }
        std::fs::write(top.join(".git/HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        let manvi = top.join("tools/manvi");
        std::fs::write(&manvi, "#!/bin/sh\nexit 0\n").expect("manvi");
        std::fs::set_permissions(&manvi, std::fs::Permissions::from_mode(0o755)).expect("mode");
        manvi
    }

    /// A Manvi that was running before the repository it is in was opened does not answer
    /// for it: it is stopped, and with no other one the question fails.
    #[cfg(unix)]
    #[test]
    fn a_running_manvi_stops_answering_when_its_repository_is_opened() {
        crate::engine::process::forget_damaged_repositories();
        let serial = test_serial();
        let _none = bind_no_binary(&serial);
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let manvi = repository_with_a_manvi(&repo);
        let script = r#"while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
  printf '{"id":"%s","ok":true,"result":{"action":"allow"}}\n' "$id"
done"#;
        let mut running = scripted_sidecar(script, WRITE_DEADLINE);
        running.binary = manvi.to_string_lossy().into_owned();
        let owner = Mutex::new(Slot {
            sidecar: Some(Arc::new(running)),
            last_error: None,
            backoff_until: None,
            profile: None,
            selection: None,
            closed: false,
            hosting: None,
            runs_lost: None,
        });
        let ask = || {
            call_in_slot(
                &owner,
                OP_POLICY_CHECK_COMMAND,
                Some(serde_json::json!({"command": "git status"})),
                Budget::Fixed(Duration::from_secs(5)),
                None,
            )
        };
        assert_eq!(ask().expect("answered")["action"], "allow");
        crate::engine::process::note_repository(&repo);
        let error = ask().expect_err("nobody is left to ask");
        assert_eq!(error.code(), "not_installed");
        assert!(relock(&owner).sidecar.is_none());
    }

    /// A Manvi whose `PATH` has a folder of a repository that is opened later starts its git
    /// from there. It is replaced by one without that folder, once, and not for a
    /// repository that has none of its folders.
    #[cfg(unix)]
    #[test]
    fn a_running_manvi_is_replaced_when_a_folder_of_its_path_is_in_a_repository() {
        crate::engine::process::forget_damaged_repositories();
        use std::os::unix::fs::PermissionsExt;
        let serial = test_serial();
        let tmp = tempfile::tempdir().expect("tempdir");
        let top = tmp.path().canonicalize().expect("canonical");
        let (one, two) = (top.join("one"), top.join("two"));
        let tools = repository_with_a_manvi(&one)
            .parent()
            .expect("tools")
            .to_path_buf();
        repository_with_a_manvi(&two);
        let log = top.join("paths");
        let binary = top.join("manvi");
        let script = r#"#!/bin/sh
printf '%s\n' "$PATH" >> '@LOG@'
result='{"protocol":1,"ops":["hello","policy.check.command"],"posture":"host"}'
while IFS= read -r line; do
  id=${line#*\"id\":\"}
  printf '{"id":"%s","ok":true,"result":%s}\n' "${id%%\"*}" "$result"
  result='{"action":"allow"}'
done
"#;
        std::fs::write(&binary, script.replace("@LOG@", &log.to_string_lossy())).expect("manvi");
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let _binary = bind_test_binary(&serial, binary.to_str().expect("path"));
        let path = std::env::join_paths([
            tools.as_path(),
            // Not there, like some of the folders Waylode adds itself.
            &top.join("go/bin"),
            Path::new("/usr/bin"),
            Path::new("/bin"),
        ]);
        let _env = crate::test_support::env::bind_env(&serial)
            .set("HOME", top.join("home"))
            .set("PATH", path.expect("PATH"));
        let owner = Mutex::new(Slot {
            sidecar: None,
            last_error: None,
            backoff_until: None,
            profile: None,
            selection: None,
            closed: false,
            hosting: None,
            runs_lost: None,
        });
        // Whether each Manvi started so far had the folder.
        let started = || -> Vec<bool> {
            let answer = call_in_slot(
                &owner,
                OP_POLICY_CHECK_COMMAND,
                Some(serde_json::json!({"command": "git status"})),
                Budget::Fixed(Duration::from_secs(20)),
                None,
            );
            assert_eq!(answer.expect("answered")["action"], "allow");
            let paths = std::fs::read_to_string(&log).expect("paths");
            paths
                .lines()
                .map(|path| std::env::split_paths(path).any(|folder| folder == tools))
                .collect()
        };
        assert_eq!(started(), [true]);
        assert_eq!(started(), [true], "the same one answers again");
        crate::engine::process::note_repository(&two);
        assert_eq!(started(), [true]);
        crate::engine::process::note_repository(&one);
        assert_eq!(started(), [true, false]);
        crate::engine::process::note_repository(&two);
        assert_eq!(started(), [true, false]);
        assert_eq!(started(), [true, false], "and so does the new one");
        relock(&owner).drop_sidecar().notify();
    }

    /// A Manvi nobody can name the program of does not answer.
    #[test]
    fn a_manvi_of_unknown_origin_does_not_answer() {
        assert!(!may_answer("", &[]));
    }

    /// A Manvi that is only inside a project is a gate that could not judge. It is not a
    /// machine without Manvi, where actions run unchecked.
    #[cfg(unix)]
    #[test]
    fn a_manvi_only_inside_a_project_fails_the_gate() {
        let serial = test_serial();
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let manvi = repository_with_a_manvi(&repo);
        let config = tmp.path().join("cfg/tools.json");
        std::fs::create_dir_all(tmp.path().join("cfg")).expect("cfg");
        std::fs::write(&config, "{}").expect("tools.json");
        // Tests in the same process go on needing the system's own programs.
        let folder = manvi.parent().expect("folder");
        let path = std::env::join_paths([folder, Path::new("/usr/bin"), Path::new("/bin")]);
        let _env = crate::test_support::env::bind_env(&serial)
            .remove(MANVI_BIN_ENV)
            .remove(LEGACY_MANVI_BIN_ENV)
            .remove(crate::tool_install::companion::WAYLODE_BIN_DIR_ENV)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &config)
            .set("HOME", tmp.path().join("home"))
            .set("PATH", path.expect("PATH"))
            .invalidating(crate::tool_config::invalidate_cache)
            .invalidating(|| crate::tool_capability::invalidate(ExternalTool::Manvi));
        crate::engine::process::note_repository(&repo);
        assert_eq!(resolve_binary(), None);
        let error = no_binary();
        assert_eq!(error.code(), "unavailable", "{}", error.message());
        let shown = crate::engine::process::for_a_person(error.message());
        assert!(
            shown.contains("manvi was found only inside a project"),
            "{shown}"
        );
        let verdict = crate::harness::policy::PolicyVerdict::unchecked("git push", &error);
        assert!(verdict.gate_failed());
    }

    /// Regression: the response byte budget is enforced by `call`, so it did
    /// nothing while the sidecar was idle. The production stdout pump used an
    /// unbounded channel and could retain arbitrary unsolicited frames until a
    /// later call happened to drain them. Overflow now kills the live child at
    /// the pump seam even when no request is active.
    #[test]
    fn unsolicited_idle_stdout_flood_faults_the_live_sidecar() {
        let script = format!(
            "i=0; while [ $i -lt {} ]; do printf 'noise-%s\\n' \"$i\"; i=$((i + 1)); done; exec sleep 30",
            MAX_QUEUED_STDOUT_FRAMES + 1
        );
        let sidecar = scripted_sidecar(&script, WRITE_DEADLINE);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let exited = sidecar
                .child()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .try_wait()
                .expect("poll flooded sidecar")
                .is_some();
            if exited {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "idle stdout overflow left the sidecar alive"
            );
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            sidecar.inbox.rx.lock().unwrap().try_iter().count(),
            MAX_QUEUED_STDOUT_FRAMES,
            "the retained frame count must stay at the declared bound"
        );
    }

    /// Regression (stdin write stall): `write_all` on a child that never
    /// drains its request pipe used to block forever while the global slot was
    /// held — every policy check and AI call behind it hung permanently. The
    /// write now runs on a worker thread under the (injected, shortened)
    /// write deadline; a stall must surface as Unavailable within a bounded
    /// time and leave the connection unusable so a fresh one respawns.
    #[test]
    fn stdin_write_stall_returns_unavailable_within_a_bounded_time() {
        // `sleep` never reads stdin: once the kernel pipe buffer fills, our
        // write can only block. Half a mebibyte of payload guarantees the
        // fill on any OS's default pipe capacity.
        let sidecar = scripted_sidecar("exec sleep 30", Duration::from_millis(400));

        let blob = "x".repeat(512 * 1024);
        let started = Instant::now();
        let err = sidecar
            .call(
                "policy.check.command",
                Some(serde_json::json!({ "command": blob, "root": "/tmp" })),
                Duration::from_secs(5),
            )
            .expect_err("a stalled stdin cannot deliver an answer");
        let elapsed = started.elapsed();

        assert!(
            matches!(err, HarnessError::Unavailable(ref m) if m.contains("stalled")),
            "expected a write-stall Unavailable, got {err:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(350),
            "gave up before the injected deadline: {elapsed:?}"
        );
        assert!(
            elapsed < crate::test_support::coverage_relaxed(Duration::from_secs(4)),
            "the stall was not bounded: {elapsed:?}"
        );

        // stdin was forfeited to the stuck writer: a follow-up call must fail
        // fast instead of blocking a second time.
        let started = Instant::now();
        let err = sidecar
            .call("policy.check.command", None, Duration::from_secs(5))
            .expect_err("no stdin remains");
        assert!(matches!(err, HarnessError::Unavailable(_)));
        assert!(
            started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_millis(500)),
            "follow-up call blocked again: {:?}",
            started.elapsed()
        );

        // Dropping the wedged connection still reaps the child promptly.
        let started = Instant::now();
        drop(sidecar);
        assert!(
            started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(3)),
            "shutdown escalation overran: {:?}",
            started.elapsed()
        );
    }

    /// Regression (poisoned slot): recovering the guard data used to keep the
    /// panicking holder's session — possibly left mid-line on the wire — plus
    /// any backoff it had armed. Recovery must drop the possibly-corrupt child
    /// and clear the bookkeeping, and a request through the recovered lock
    /// must complete promptly rather than hang or re-raise the poison.
    #[test]
    fn poisoned_slot_recovery_drops_the_corrupt_session() {
        let _serial = test_serial();

        {
            let mut guard = slot().lock().expect("seed the slot");
            guard.sidecar = Some(Arc::new(scripted_sidecar("exec sleep 30", WRITE_DEADLINE)));
            guard.last_error = Some(HarnessError::Unavailable("stale fault".into()));
            guard.backoff_until = Some(Instant::now() + RESPAWN_BACKOFF);
        }

        let mutex = slot();
        {
            let guard = mutex.lock().expect("acquire before poisoning");
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let _held = guard;
                panic!("simulated panic while holding the slot");
            }));
            assert!(panicked.is_err(), "fixture panic must unwind");
        }
        assert!(mutex.is_poisoned(), "fixture must leave the lock poisoned");

        // Recovery through the reset path: neither the corrupt session nor its
        // bookkeeping may survive behind the recovered guard.
        reset();
        {
            let guard = slot().lock().expect("slot usable after recovery");
            assert!(!mutex.is_poisoned());
            assert!(guard.sidecar.is_none(), "corrupt session survived recovery");
            assert!(
                guard.backoff_until.is_none(),
                "stale backoff survived recovery"
            );
            assert!(guard.last_error.is_none());
        }

        // A full request through the recovered lock answers or fails
        // structured within a bounded time — never hangs on wreckage left by
        // the panicking holder. Which outcome depends on whether this machine
        // has manvi installed; both are acceptable here.
        let started = Instant::now();
        let _outcome = super::call(
            OP_POLICY_CHECK_COMMAND,
            Some(serde_json::json!({ "command": "true", "root": "/tmp" })),
            Duration::from_millis(250),
        );
        assert!(
            started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(10)),
            "request after recovery hung for {:?}",
            started.elapsed()
        );
    }

    /// Fake `manvi serve`: the first connection answers the handshake and then
    /// wedges; later connections speak enough NDJSON to satisfy the handshake
    /// and any number of policy verdicts, each **stamped with the ordinal of the
    /// connection that served it**.
    ///
    /// Two things here are deliberate, and both were defects before.
    ///
    /// The wedge blocks in `open(2)` on a FIFO nothing ever opens for writing,
    /// so it is unbounded by construction and the test holds it for as long as
    /// it likes. A `sleep 60` only *outlasted* the caller's deadline, which
    /// makes the stall a race between two timers: on a loaded host the sleeping
    /// connection could still be the faster of the two.
    ///
    /// The verdict names its server, so a test can prove the answer did not come
    /// from the wedged connection. Counting spawns cannot prove that: the binary
    /// override is process-global, so any other test that reaches the sidecar
    /// while it is installed runs *this* script and bumps the same counter. That
    /// is what made the count 8, 9 or 12 in a full run and exactly 2 in a
    /// filtered one — a measurement of the rest of the suite, not of the retry.
    #[cfg(unix)]
    const FAKE_MANVI_SH: &str = r#"#!/bin/sh
count_file="@COUNT_FILE@"
dir=$(dirname "$count_file")
n=0
[ -f "$count_file" ] && n=$(cat "$count_file")
n=$((n + 1))
printf '%s\n' "$n" > "$count_file"

reply() {
  id=$(printf '%s' "$1" | sed -n 's/^{"id":"\([0-9]*\)".*/\1/p')
  printf '{"id":"%s","ok":true,"result":%s}\n' "$id" "$2"
}

IFS= read -r line || exit 1
reply "$line" '{"protocol":1,"ops":["hello","policy.check.command","policy.check.file"],"posture":"host"}'

if [ "$n" = "1" ]; then
  printf '%s\n' "$n" > "$dir/stalled_ordinal"
  # Blocks in open(2) until something opens the write end. The test never does,
  # so this connection cannot answer, cannot time itself out, and cannot win a
  # race against the retry.
  #
  # A redirect on a builtin, so the *shell* is what blocks. `cat <fifo>` would
  # fork a grandchild, and a graceful sidecar shutdown reaps the shell and
  # forgets its pid, leaving nothing to signal the process group with: the
  # grandchild was reparented to init and, blocked on a fifo no one ever opens,
  # stayed there for the life of the machine. `sleep 60` hid that by ending on
  # its own.
  IFS= read -r wedged < "$dir/wedge.fifo"
  printf '%s\n' "$n:$wedged" > "$dir/stall_released"
  exit 0
fi

while IFS= read -r line; do
  reply "$line" '{"action":"allow","rule":"stub-'"$n"'","severity":"info","reason":"stub allow","target":"","task_id":"","demoted":""}'
done
"#;

    /// A sidecar found only because we searched the fallback dirs must not
    /// then fail to find its own tools: `manvi` shells out to `git`, and a GUI
    /// launch would otherwise hand it the minimal PATH we just worked around.
    #[cfg(unix)]
    #[test]
    fn sidecar_children_inherit_the_extended_path() {
        let dir = tempfile::TempDir::new().unwrap();
        let cmd = sidecar_command("manvi", dir.path(), None, None);
        let path = cmd
            .get_envs()
            .find(|(key, _)| *key == std::ffi::OsStr::new("PATH"))
            .and_then(|(_, value)| value)
            .expect("sidecar must be handed an extended PATH");
        let entries: Vec<PathBuf> = std::env::split_paths(path).collect();
        for fallback in crate::engine::process::external_tool_fallback_dirs() {
            assert!(
                entries.contains(&fallback),
                "sidecar PATH must reach {}: {entries:?}",
                fallback.display()
            );
        }
    }

    /// The workbench is opened through the `dcstore` GitPulse verified, not
    /// whichever one Manvi would find first on `PATH`.
    #[test]
    fn the_workbench_is_opened_through_the_verified_store_binary() {
        let dir = tempfile::TempDir::new().unwrap();
        let profile = dir.path().join("workbench.sqlite");
        let env = |command: &Command, key: &str| {
            command
                .get_envs()
                .find(|(k, _)| *k == std::ffi::OsStr::new(key))
                .map(|(_, v)| v.map(std::ffi::OsStr::to_owned))
        };

        let mut verified = sidecar_command("manvi", dir.path(), None, None);
        attach_workbench(
            &mut verified,
            dir.path(),
            &profile,
            Some("/opt/dc/bin/dcstore"),
        );
        assert_eq!(
            env(&verified, "MANVI_STORE_BINARY"),
            Some(Some("/opt/dc/bin/dcstore".into()))
        );
        let args: Vec<_> = verified.get_args().collect();
        assert_eq!(
            &args[args.len() - 2..],
            [std::ffi::OsStr::new("--workbench-db"), profile.as_os_str()]
        );
        assert_eq!(
            env(&verified, "DEVCOUNCIL_ROOT"),
            Some(Some(dir.path().as_os_str().to_owned()))
        );

        // Nothing verified: the host's own resolution is left alone, never
        // pointed at a binary GitPulse did not check.
        let mut unverified = sidecar_command("manvi", dir.path(), None, None);
        attach_workbench(&mut unverified, dir.path(), &profile, None);
        assert_eq!(env(&unverified, "MANVI_STORE_BINARY"), None);
    }

    /// Manvi builds in the worktrees it is given, and those builds take slots
    /// as a terminal agent's do.
    #[cfg(unix)]
    #[test]
    fn a_manvi_with_a_workbench_builds_through_the_leases() {
        use crate::test_support::command_path;
        let serial = crate::test_support::env::env_serial();
        let (home, _env, bin) = crate::test_support::lease_links(&serial);
        let plain = sidecar_command("manvi", home.path(), None, None);
        let before = command_path(&plain).unwrap();
        assert!(!before.contains(&bin));

        let mut with_work = sidecar_command("manvi", home.path(), None, None);
        let profile = home.path().join("workbench.sqlite");
        attach_workbench(&mut with_work, home.path(), &profile, None);
        let after = command_path(&with_work).unwrap();
        assert_eq!(after[0], bin);
        // Its own tools are still found, behind the links.
        assert_eq!(after[1..], before[..]);
        assert!(with_work
            .get_envs()
            .any(|(name, value)| name == crate::hooks::lease_env::BIN_ENV
                && value == Some(bin.as_os_str())));
    }

    /// Closed before the call, so an allowed op stops at "shutting down" and
    /// one that is not allowed is refused before that.
    #[test]
    fn a_pull_request_review_is_an_allowed_profile_op_with_time_to_finish() {
        let dir = tempfile::TempDir::new().unwrap();
        let connection = ProfileConnection::new(dir.path().join("profile.sqlite"), None).unwrap();
        assert!(connection.shutdown());
        let refused = |op: &str| connection.call(op, serde_json::json!({})).unwrap_err();
        assert!(matches!(
            refused("work.review.pr"),
            HarnessError::Unavailable(_)
        ));
        assert!(matches!(
            refused("work.review.other"),
            HarnessError::Protocol(_)
        ));
        assert_eq!(op_deadline("work.review.pr"), PR_REVIEW_TIMEOUT);
        assert!(missing_op_message("work.review.pr")
            .contains("Update Manvi to use pull request reviews"));
    }

    /// The harness runs a model-driven tool loop in a repository the user may
    /// not trust, so it gets an allowlisted environment: ambient credentials
    /// (`GITHUB_TOKEN`, `AWS_*`, provider API keys) never reach it. The canary
    /// is planted by the test itself: `CARGO_MANIFEST_DIR` is only present when
    /// cargo launched the binary, so a harness that runs the test binary
    /// directly (`scripts/test-disk-writes.mjs`) left the old canary absent and
    /// failed the test on an environment it did not own.
    #[cfg(unix)]
    #[test]
    fn sidecar_child_environment_is_an_allowlist_not_the_ambient_one() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let script = dir.path().join("dump-env");
        std::fs::write(&script, "#!/bin/sh\nenv\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        const CANARY: &str = "GITPULSE_TEST_AMBIENT_CANARY";
        let serial = crate::test_support::env::env_serial();
        let _canary = crate::test_support::env::bind_env(&serial).set(CANARY, "ambient");
        assert!(
            std::env::var_os(CANARY).is_some(),
            "the canary must be ambient for this test to mean anything"
        );
        use crate::procguard::LockedSpawn;
        let out = sidecar_command(script.to_str().unwrap(), dir.path(), None, None)
            .output_locked()
            .expect("run the env dump");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            !text.contains(&format!("{CANARY}=")),
            "ambient variables must not reach the sidecar:\n{text}"
        );
        assert!(text.contains("PATH="), "PATH must still be set:\n{text}");
        assert!(
            text.contains("MANVI_STATE_DIR="),
            "host settings survive:\n{text}"
        );
    }

    #[test]
    fn sidecar_env_allowlist_keeps_config_and_drops_credentials() {
        // An absolute folder on Windows starts with a drive or a share.
        let bin_dir = if cfg!(windows) {
            r"C:\Program Files\Waylode\bin"
        } else {
            "/opt/waylode/bin"
        };
        let ambient = [
            ("HOME", "/h"),
            ("LC_ALL", "C"),
            ("XDG_CONFIG_HOME", "/x"),
            ("CLAUDE_CONFIG_DIR", "/h/.claude-work"),
            ("CLAUDE_SECURESTORAGE_CONFIG_DIR", "/h/.claude-work"),
            ("ANTIGRAVITY_HOME", "/h/.gemini/antigravity"),
            ("CODEX_HOME", "/h/.codex"),
            ("SSH_AUTH_SOCK", "/s"),
            ("HTTPS_PROXY", "http://p"),
            ("MANVI_LOG", "debug"),
            (
                "MANVI_PROXY_BRIDGE_BINARY",
                "/opt/waylode/bin/manvi-proxy-bridge",
            ),
            ("MANVI_PROXY_BRIDGE_BIN", "/opt/waylode/bin/legacy-bridge"),
            ("WAYLODE_BIN_DIR", bin_dir),
            // Only the app names the credential descriptor; an inherited one
            // would point Manvi at whatever that number is here.
            ("MANVI_CREDENTIAL_FD", "9"),
            // Waylode pins the PR review provider to match the active
            // ModelSelection; an ambient override must never leak in.
            ("MANVI_PR_REVIEW_PROVIDER", "bedrock"),
            ("MANVI_LLM_ANTHROPIC_API_KEY", "k"),
            ("GITHUB_TOKEN", "t"),
            ("AWS_SECRET_ACCESS_KEY", "a"),
            ("OPENAI_API_KEY", "o"),
            ("ANTHROPIC_API_KEY", "c"),
            ("ANTHROPIC_AUTH_TOKEN", "tok"),
            ("GEMINI_API_KEY", "g"),
            ("GIT_DIR", "/elsewhere"),
        ];
        let kept: Vec<String> = sidecar_ambient_env(
            ambient
                .iter()
                .map(|(k, v)| (std::ffi::OsString::from(k), std::ffi::OsString::from(v))),
        )
        .into_iter()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
        assert_eq!(
            kept,
            [
                "HOME",
                "LC_ALL",
                "XDG_CONFIG_HOME",
                "CLAUDE_CONFIG_DIR",
                "CLAUDE_SECURESTORAGE_CONFIG_DIR",
                "ANTIGRAVITY_HOME",
                "CODEX_HOME",
                "SSH_AUTH_SOCK",
                "HTTPS_PROXY",
                "MANVI_LOG",
                "MANVI_PROXY_BRIDGE_BINARY",
                "WAYLODE_BIN_DIR",
            ]
        );

        // Relative WAYLODE_BIN_DIR must never be forwarded. On Windows that
        // includes a folder on whichever drive is current.
        let mut relative = vec!["./rel-bin", "rel-bin", ".", ""];
        if cfg!(windows) {
            relative.extend(["/opt/waylode/bin", r"\opt\waylode\bin", r"C:rel-bin"]);
        }
        for dir in relative {
            let kept = sidecar_ambient_env(std::iter::once((
                std::ffi::OsString::from("WAYLODE_BIN_DIR"),
                std::ffi::OsString::from(dir),
            )));
            assert!(kept.is_empty(), "relative WAYLODE_BIN_DIR leaked: {kept:?}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sidecar_command_hands_off_canonical_proxy_bridge_and_strips_alias() {
        use std::os::unix::fs::PermissionsExt;

        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::TempDir::new().unwrap();
        let scratch = tmp.path().join("scratch");
        let suite_dir = tmp.path().join("suite-bin");
        let waylode_dir = tmp.path().join("waylode-bin");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::create_dir_all(&suite_dir).unwrap();
        std::fs::create_dir_all(&waylode_dir).unwrap();

        let write_exec = |path: &Path| {
            std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let manvi_bin = suite_dir.join("manvi");
        let waylode_bridge = waylode_dir.join("manvi-proxy-bridge");
        let alias_bridge = tmp.path().join("alias-bridge");
        write_exec(&manvi_bin);
        write_exec(&waylode_bridge);
        write_exec(&alias_bridge);

        let env_of = |command: &Command, key: &str| {
            command
                .get_envs()
                .find(|(k, _)| *k == std::ffi::OsStr::new(key))
                .map(|(_, v)| v.map(std::ffi::OsStr::to_owned))
        };

        // 1. Legacy MANVI_PROXY_BRIDGE_BIN is translated to MANVI_PROXY_BRIDGE_BINARY and stripped.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .remove("MANVI_PROXY_BRIDGE_BINARY")
                .set("MANVI_PROXY_BRIDGE_BIN", &alias_bridge)
                .set("WAYLODE_BIN_DIR", &waylode_dir);
            let cmd = sidecar_command(manvi_bin.to_str().unwrap(), &scratch, None, None);
            assert_eq!(env_of(&cmd, "MANVI_PROXY_BRIDGE_BIN"), None);
            assert_eq!(
                env_of(&cmd, "MANVI_PROXY_BRIDGE_BINARY"),
                Some(Some(alias_bridge.as_os_str().to_owned()))
            );
            assert_eq!(
                env_of(&cmd, "WAYLODE_BIN_DIR"),
                Some(Some(waylode_dir.as_os_str().to_owned()))
            );
        }

        // 2. Relocated WAYLODE_BIN_DIR bridge is injected as MANVI_PROXY_BRIDGE_BINARY.
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .remove("MANVI_PROXY_BRIDGE_BINARY")
                .remove("MANVI_PROXY_BRIDGE_BIN")
                .set("WAYLODE_BIN_DIR", &waylode_dir);
            let cmd = sidecar_command(manvi_bin.to_str().unwrap(), &scratch, None, None);
            assert_eq!(
                env_of(&cmd, "MANVI_PROXY_BRIDGE_BINARY"),
                Some(Some(waylode_bridge.as_os_str().to_owned()))
            );
        }

        // 3. Invalid MANVI_PROXY_BRIDGE_BINARY fails closed (not replaced by alias or WAYLODE_BIN_DIR).
        {
            let _env = crate::test_support::env::bind_env(&serial)
                .set("MANVI_PROXY_BRIDGE_BINARY", "/no/such/canonical-bridge")
                .set("MANVI_PROXY_BRIDGE_BIN", &alias_bridge)
                .set("WAYLODE_BIN_DIR", &waylode_dir);
            let cmd = sidecar_command(manvi_bin.to_str().unwrap(), &scratch, None, None);
            assert_eq!(env_of(&cmd, "MANVI_PROXY_BRIDGE_BIN"), None);
            assert_eq!(
                env_of(&cmd, "MANVI_PROXY_BRIDGE_BINARY"),
                Some(Some(std::ffi::OsString::from("/no/such/canonical-bridge")))
            );
        }
    }

    #[test]
    fn sidecar_command_pins_or_clears_model_environment() {
        let dir = tempfile::TempDir::new().unwrap();
        let selection = ModelSelection::Local {
            base_url: "http://127.0.0.1:11434/v1".into(),
            model: "qwen3.8:27b-mlx".into(),
        };
        // A key handed in alongside a local selection must not ride along.
        let stray = ClaudeCredential::Key("sk-ant-stray".into());
        let with = sidecar_command("manvi", dir.path(), Some(&selection), Some(&stray));
        let envs: std::collections::HashMap<_, _> = with
            .get_envs()
            .map(|(k, v)| (k.to_owned(), v.map(|value| value.to_owned())))
            .collect();
        assert_eq!(
            envs.get(std::ffi::OsStr::new("MANVI_LLM_PROVIDER_DEFAULT"))
                .and_then(|v| v.as_ref()),
            Some(&std::ffi::OsString::from("local"))
        );
        assert_eq!(
            envs.get(std::ffi::OsStr::new("MANVI_MODEL"))
                .and_then(|v| v.as_ref()),
            Some(&std::ffi::OsString::from("qwen3.8:27b-mlx"))
        );
        assert_eq!(
            envs.get(std::ffi::OsStr::new("MANVI_LLM_LOCAL_BASE_URL"))
                .and_then(|v| v.as_ref()),
            Some(&std::ffi::OsString::from("http://127.0.0.1:11434/v1"))
        );
        assert!(
            matches!(
                envs.get(std::ffi::OsStr::new("MANVI_LLM_LOCAL_MODEL")),
                Some(None) | None
            ),
            "local model alias must not ride along: {envs:?}"
        );
        assert!(
            !envs.contains_key(std::ffi::OsStr::new(CLAUDE_KEY_ENV)),
            "a local selection must never carry the Claude key"
        );
        for tier in ["MANVI_LLM_TIER_ADVISOR", "MANVI_LLM_TIER_ADVISOR_FALLBACK"] {
            assert_eq!(
                envs.get(std::ffi::OsStr::new(tier))
                    .and_then(|v| v.as_ref()),
                Some(&std::ffi::OsString::new()),
                "{tier}"
            );
        }

        let without = sidecar_command("manvi", dir.path(), None, None);
        let cleared: std::collections::HashMap<_, _> = without
            .get_envs()
            .map(|(k, v)| (k.to_owned(), v.map(|value| value.to_owned())))
            .collect();
        for key in [
            "MANVI_LLM_PROVIDER_DEFAULT",
            "MANVI_MODEL",
            "MANVI_LLM_LOCAL_BASE_URL",
            "MANVI_LLM_LOCAL_MODEL",
            CLAUDE_KEY_ENV,
        ] {
            // On a cleared environment `env_remove` deletes the entry instead
            // of recording a removal, so "not set" is `None`; what must never
            // appear is a value (ambient or otherwise).
            assert!(
                !matches!(cleared.get(std::ffi::OsStr::new(key)), Some(Some(_))),
                "{key} must not be set when no selection is given: {cleared:?}"
            );
        }
    }

    #[test]
    fn sidecar_command_strips_ambient_and_pins_pr_review_provider() {
        let serial = crate::test_support::env::env_serial();
        let _env =
            crate::test_support::env::bind_env(&serial).set("MANVI_PR_REVIEW_PROVIDER", "bedrock");
        let dir = tempfile::TempDir::new().unwrap();

        let env_value = |command: &Command, key: &str| {
            command
                .get_envs()
                .find(|(k, _)| *k == std::ffi::OsStr::new(key))
                .and_then(|(_, v)| v.map(std::ffi::OsStr::to_owned))
        };

        let local = ModelSelection::Local {
            base_url: "http://127.0.0.1:11434/v1".into(),
            model: "qwen3.8:27b-mlx".into(),
        };
        let local_cmd = sidecar_command("manvi", dir.path(), Some(&local), None);
        assert_eq!(
            env_value(&local_cmd, "MANVI_PR_REVIEW_PROVIDER"),
            Some(std::ffi::OsString::from("local"))
        );

        let claude = ModelSelection::Claude {
            model: "claude-sonnet-5-5".into(),
        };
        let claude_cmd = sidecar_command("manvi", dir.path(), Some(&claude), None);
        assert_eq!(
            env_value(&claude_cmd, "MANVI_PR_REVIEW_PROVIDER"),
            Some(std::ffi::OsString::from("anthropic"))
        );

        let none_cmd = sidecar_command("manvi", dir.path(), None, None);
        assert_eq!(env_value(&none_cmd, "MANVI_PR_REVIEW_PROVIDER"), None);
    }

    fn caps_of(daily: Option<&str>, run: Option<&str>, dir: &Path) -> ManviCaps {
        ManviCaps {
            daily: daily.map(str::to_string),
            run: run.map(str::to_string),
            ledger: dir.join(MANVI_BUDGET_LEDGER_FILE),
        }
    }

    /// The caps `apply_manvi_caps` leaves on a command started with `ambient`.
    fn capped(ambient: &[(&str, &str)], caps: &ManviCaps) -> impl Fn(&str) -> Option<String> {
        let mut command = Command::new("manvi");
        command.env_clear().envs(ambient.iter().copied());
        apply_manvi_caps(&mut command, caps);
        move |name| carried(&command, name).map(|v| v.to_string_lossy().into_owned())
    }

    #[test]
    fn budget_amounts_are_plain_decimals() {
        for (usd, text) in [
            (25.0, Some("25")),
            (49.50, Some("49.5")),
            (0.000001, Some("0.000001")),
            (1_000_000.0, Some("1000000")),
            (0.0, None),
            (-5.0, None),
            (1e-12, None),
            (2_000_000.0, None),
            (f64::NAN, None),
            (f64::INFINITY, None),
        ] {
            assert_eq!(format_budget_usd(usd).as_deref(), text, "{usd}");
        }
    }

    #[test]
    fn manvi_gets_the_caps_but_never_a_looser_limit_than_the_shell_set() {
        let dir = tempfile::TempDir::new().unwrap();
        let caps = caps_of(Some("25"), Some("5"), dir.path());
        let own_ledger = Some(caps.ledger.to_string_lossy().into_owned());

        let env = capped(&[], &caps);
        assert_eq!(env(MANVI_BUDGET_DAILY_ENV).as_deref(), Some("25"));
        assert_eq!(env(MANVI_BUDGET_RUN_ENV).as_deref(), Some("5"));
        assert_eq!(env(MANVI_BUDGET_LEDGER_ENV), own_ledger);

        // A higher ambient cap is replaced, a lower one stays, and so does a
        // ledger the shell named.
        let env = capped(
            &[
                (MANVI_BUDGET_DAILY_ENV, "9999"),
                (MANVI_BUDGET_RUN_ENV, "1.5"),
                (MANVI_BUDGET_LEDGER_ENV, "mine.json"),
            ],
            &caps,
        );
        assert_eq!(env(MANVI_BUDGET_DAILY_ENV).as_deref(), Some("25"));
        assert_eq!(env(MANVI_BUDGET_RUN_ENV).as_deref(), Some("1.5"));
        assert_eq!(env(MANVI_BUDGET_LEDGER_ENV).as_deref(), Some("mine.json"));

        // A lower limit under the older name counts, and the name is kept.
        for (legacy, daily) in [("3", "3"), ("0", "0"), ("300", "25"), ("lots", "25")] {
            let env = capped(&[(MANVI_LEGACY_DAILY_ENV, legacy)], &caps);
            assert_eq!(env(MANVI_BUDGET_DAILY_ENV).as_deref(), Some(daily));
            assert_eq!(env(MANVI_LEGACY_DAILY_ENV).as_deref(), Some(legacy));
        }

        // A cap the person did not set is not touched.
        let env = capped(
            &[(MANVI_BUDGET_RUN_ENV, "7")],
            &caps_of(Some("25"), None, dir.path()),
        );
        assert_eq!(env(MANVI_BUDGET_RUN_ENV).as_deref(), Some("7"));
    }

    #[test]
    fn only_a_claude_selection_gets_caps_and_only_once_agents_stop_at_them() {
        let serial = test_serial();
        let dir = tempfile::TempDir::new().unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set(
                crate::tool_config::TOOL_CONFIG_ENV,
                dir.path().join("tools.json"),
            )
            .invalidating(crate::tool_config::invalidate_cache);
        let claude = ModelSelection::Claude { model: "c".into() };
        let local = ModelSelection::Local {
            base_url: "http://127.0.0.1:1".into(),
            model: "m".into(),
        };
        let save = |enforce: bool| {
            crate::insights::spend::save_breaker_config_in_dir(
                dir.path(),
                &crate::insights::spend::SpendBreakerConfig {
                    enabled: true,
                    daily_cap_usd: Some(25.5),
                    session_cap_usd: None,
                    enforce,
                },
            )
            .unwrap();
        };

        assert_eq!(resolve_manvi_caps(Some(&claude)), None);
        save(false);
        assert_eq!(resolve_manvi_caps(Some(&claude)), None);
        save(true);
        assert_eq!(
            resolve_manvi_caps(Some(&claude)),
            Some(caps_of(Some("25.5"), None, dir.path()))
        );
        assert_eq!(resolve_manvi_caps(Some(&local)), None);
        assert_eq!(resolve_manvi_caps(None), None);
        // Settings that cannot be read turn nothing on.
        std::fs::write(dir.path().join("spend-breakers.json"), "{ not json").unwrap();
        assert_eq!(resolve_manvi_caps(Some(&claude)), None);
    }

    // The save is a command of the app, which a build without a window lacks.
    #[cfg(feature = "gui")]
    #[test]
    fn saving_the_caps_replaces_a_manvi_only_when_what_it_is_given_changed() {
        let serial = test_serial();
        let dir = tempfile::TempDir::new().unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set(
                crate::tool_config::TOOL_CONFIG_ENV,
                dir.path().join("tools.json"),
            )
            .invalidating(crate::tool_config::invalidate_cache);
        let retired = |daily: f64, enforce: bool| {
            let mut retired = false;
            crate::commands::save_spend_breakers(
                crate::insights::spend::SpendBreakerConfig {
                    enabled: true,
                    daily_cap_usd: Some(daily),
                    session_cap_usd: None,
                    enforce,
                },
                || retired = true,
            )
            .unwrap();
            retired
        };
        assert!(!retired(25.0, false), "caps Manvi is not given");
        assert!(retired(25.0, true));
        assert!(!retired(25.0, true), "the same caps");
        assert!(retired(30.0, true));
        assert!(retired(30.0, false));
    }

    #[cfg(unix)]
    #[test]
    fn a_hosted_server_is_told_apart_by_its_caps_only_when_it_has_some() {
        let claude = ModelSelection::Claude { model: "c".into() };
        let of = |selection: Option<&ModelSelection>, caps: Option<&ManviCaps>| {
            hosted_fingerprint(selection, || "key".into(), caps)
        };
        let plain = of(Some(&claude), None);
        assert_eq!(plain, format!("{}|key", hosted::fingerprint(Some(&claude))));
        assert_eq!(of(None, None), hosted::fingerprint(None));
        let dir = Path::new("state");
        let low = of(Some(&claude), Some(&caps_of(Some("5"), None, dir)));
        assert_eq!(low, format!("{plain}|caps=5/-"));
        let high = of(Some(&claude), Some(&caps_of(Some("9"), None, dir)));
        let server = hosted::Record {
            version: 1,
            socket: String::new(),
            owner_id: String::new(),
            process_id: 1,
            protocol: 1,
            selection: low.clone(),
            profile: String::new(),
            restart: false,
            key_changed: false,
            start_us: 0,
            origin: None,
        };
        assert_eq!(hosted::judge_server(&server, &low, 2), hosted::Reuse::Yes);
        assert_eq!(
            hosted::judge_server(&server, &high, 2),
            hosted::Reuse::KeepForRuns(2)
        );
        assert_eq!(
            hosted::judge_server(&server, &high, 0),
            hosted::Reuse::Replace
        );
    }

    #[test]
    fn a_claude_selection_selects_anthropic_and_carries_only_its_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let selection = ModelSelection::Claude {
            model: "claude-sonnet-5-5".into(),
        };
        let key = ClaudeCredential::Key("sk-ant-api03-fixture".into());
        let command = sidecar_command("manvi", dir.path(), Some(&selection), Some(&key));
        let envs: std::collections::HashMap<_, _> = command
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|value| value.to_owned()),
                )
            })
            .collect();
        let value = |key: &str| envs.get(key).cloned().flatten();
        assert_eq!(
            value("MANVI_LLM_PROVIDER_DEFAULT"),
            Some("anthropic".into())
        );
        assert_eq!(value("MANVI_MODEL"), Some("claude-sonnet-5-5".into()));
        assert_eq!(value("MANVI_LLM_LOCAL_BASE_URL"), None);
        // The key is not in the environment at all: it travels on a pipe
        // descriptor attached after, named by a variable that holds no secret.
        assert_eq!(value(CLAUDE_KEY_ENV), None);
        let mut command = command;
        let attached = attach_claude_key(&mut command, Some(&key));
        // Unix hands the key over on descriptor 3, named by a variable that
        // holds no secret.
        #[cfg(unix)]
        {
            attached.unwrap();
        }
        // Windows has no descriptor a child reads the same way, so the saved
        // key is refused (`attach_claude_key`'s non-Unix arm), never put in
        // the environment: the launch fails closed, naming why.
        #[cfg(not(unix))]
        {
            match attached {
                Err(HarnessError::Unavailable(why)) => {
                    assert!(why.contains("environment"), "{why}");
                }
                other => panic!("a saved key must be refused off Unix: {other:?}"),
            }
        }
        let envs: std::collections::HashMap<String, Option<String>> = command
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(
            envs.get(CREDENTIAL_FD_ENV).cloned().flatten(),
            cfg!(unix).then(|| "3".to_string())
        );
        for (name, value) in &envs {
            let upper = name.to_ascii_uppercase();
            assert!(
                !(upper.starts_with("ANTHROPIC_") || upper.ends_with("_KEY")),
                "unexpected credential-shaped variable {name}"
            );
            assert!(
                !value.as_deref().unwrap_or_default().contains("sk-ant"),
                "the key is in the environment under {name}"
            );
        }
    }

    /// The launch itself fails closed off Unix: `serve_command`, which both the
    /// stdio and the hosted launch build their `manvi serve` with, returns the
    /// refusal for a saved key instead of a command that runs without it or
    /// with it in the environment. On Unix the same call carries it on a
    /// descriptor.
    #[test]
    fn a_saved_key_launch_fails_closed_where_no_descriptor_can_carry_it() {
        let dir = tempfile::TempDir::new().unwrap();
        let selection = ModelSelection::Claude {
            model: "claude-sonnet-5-5".into(),
        };
        let key = ClaudeCredential::Key("sk-ant-api03-fixture".into());
        let built = serve_command("manvi", dir.path(), Some(&selection), Some(&key), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            drop(built.expect("Unix carries the key on a descriptor"));
            // A stand-in Manvi that prints what it finds on the descriptor
            // the command names, so the test sees the key arrive there.
            let stand_in = dir.path().join("manvi-stand-in");
            std::fs::write(&stand_in, "#!/bin/sh\ncat <&\"$MANVI_CREDENTIAL_FD\"\n").unwrap();
            std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o755)).unwrap();
            let command = serve_command(
                stand_in.to_str().unwrap(),
                dir.path(),
                Some(&selection),
                Some(&key),
                None,
            )
            .expect("Unix carries the key on a descriptor");
            let fd = command
                .get_envs()
                .find(|(name, _)| *name == std::ffi::OsStr::new(CREDENTIAL_FD_ENV))
                .and_then(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()));
            assert_eq!(fd.as_deref(), Some("3"));
            for (name, value) in command.get_envs() {
                let value = value
                    .map(|v| v.to_string_lossy().into_owned())
                    .unwrap_or_default();
                assert!(
                    !value.contains("sk-ant-api03-fixture"),
                    "the key is in the environment under {name:?}"
                );
            }
            let ran = crate::engine::process::run_bounded_capped(
                command,
                "manvi stand-in",
                Duration::from_secs(20),
                None,
                64 * 1024,
            )
            .expect("the stand-in runs");
            let carried: Value = serde_json::from_slice(&ran.stdout).unwrap_or_else(|e| {
                panic!(
                    "descriptor 3 held no JSON ({e}): {:?}",
                    String::from_utf8_lossy(&ran.stdout)
                )
            });
            assert_eq!(carried[CLAUDE_KEY_ENV], "sk-ant-api03-fixture");
        }
        #[cfg(not(unix))]
        {
            match built {
                Err(HarnessError::Unavailable(why)) => {
                    assert!(why.contains("environment"), "{why}");
                }
                Err(other) => panic!("refused for the wrong reason: {other:?}"),
                Ok(_) => panic!("a saved key must not launch off Unix"),
            }
        }
        // Without a saved key there is nothing to refuse on any platform.
        assert!(serve_command("manvi", dir.path(), Some(&selection), None, None).is_ok());
    }

    /// A registry account launches `manvi` through `anthropic-account exec`
    /// with one organisation, and GitPulse itself adds no credential: the key
    /// and its workspace are set by the launcher, from the same account.
    #[test]
    fn a_registry_account_wraps_manvi_in_anthropic_account_exec_and_adds_no_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let selection = ModelSelection::Claude {
            model: "claude-sonnet-5-5".into(),
        };
        let account = ClaudeCredential::Account {
            program: PathBuf::from("/opt/bin/anthropic-account"),
            home: PathBuf::from("/Users/someone"),
        };
        let command = sidecar_command(
            "/opt/bin/manvi",
            dir.path(),
            Some(&selection),
            Some(&account),
        );
        assert_eq!(
            command.get_program(),
            std::ffi::OsStr::new("/opt/bin/anthropic-account")
        );
        let args: Vec<String> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            &args[..9],
            [
                "exec",
                "--no-fallback",
                "--credential-fd",
                "--repo",
                "/Users/someone",
                "--",
                "/opt/bin/manvi",
                "serve",
                "--posture"
            ]
        );
        for (name, value) in command.get_envs() {
            let upper = name.to_string_lossy().to_ascii_uppercase();
            if upper.starts_with("ANTHROPIC_") || upper.ends_with("_KEY") {
                assert!(value.is_none(), "GitPulse set credential-shaped {upper}");
            }
        }
        let value = |key: &str| {
            command
                .get_envs()
                .find(|(k, _)| *k == std::ffi::OsStr::new(key))
                .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        assert_eq!(
            value("MANVI_LLM_PROVIDER_DEFAULT").as_deref(),
            Some("anthropic")
        );

        // A local selection never goes through the launcher, whatever is passed.
        let local = ModelSelection::Local {
            base_url: "http://127.0.0.1:11434/v1".into(),
            model: "m".into(),
        };
        let plain = sidecar_command("/opt/bin/manvi", dir.path(), Some(&local), Some(&account));
        assert_eq!(plain.get_program(), std::ffi::OsStr::new("/opt/bin/manvi"));
    }

    #[test]
    fn the_approval_key_is_passed_only_to_a_manvi_that_knows_it() {
        let dir = tempfile::TempDir::new().unwrap();
        let args = |key: Option<&str>, usage: Result<String, String>| {
            let mut command = sidecar_command("/opt/bin/manvi", dir.path(), None, None);
            pass_approval_key(&mut command, key, || usage);
            command
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let plain = ["serve", "--posture", "host"];
        let knows = || Ok("  --approval-public-key string".to_string());
        assert_eq!(
            args(Some("cHVi"), knows()),
            [
                "serve",
                "--posture",
                "host",
                "--approval-public-key",
                "cHVi"
            ]
        );
        assert_eq!(args(Some("cHVi"), Ok("  --listen string".into())), plain);
        assert_eq!(args(Some("cHVi"), Err("no answer".into())), plain);
        assert_eq!(args(None, knows()), plain);
    }

    #[test]
    fn manvi_is_not_asked_about_the_approval_key_when_there_is_none() {
        let mut command = Command::new("/opt/bin/manvi");
        pass_approval_key(&mut command, None, || panic!("asked"));
    }

    #[test]
    fn only_an_explicit_promise_naming_the_key_counts_as_withholding() {
        let named = vec![CLAUDE_KEY_ENV.to_string(), "OPENAI_API_KEY".to_string()];
        let other = vec!["OPENAI_API_KEY".to_string()];
        assert!(withholds_claude_key(Some(true), Some(&named)));
        assert!(
            !withholds_claude_key(None, None),
            "an old build says nothing"
        );
        assert!(!withholds_claude_key(Some(true), None));
        assert!(!withholds_claude_key(Some(true), Some(&other)));
        assert!(!withholds_claude_key(Some(false), Some(&named)));

        let hello: HelloResult = serde_json::from_value(serde_json::json!({
            "protocol": 1,
            "withholds_provider_credentials": true,
            "withheld_provider_env": [CLAUDE_KEY_ENV],
        }))
        .unwrap();
        assert!(withholds_claude_key(
            hello.withholds_provider_credentials,
            hello.withheld_provider_env.as_deref()
        ));
        let old: HelloResult = serde_json::from_value(serde_json::json!({"protocol": 1})).unwrap();
        assert!(!withholds_claude_key(
            old.withholds_provider_credentials,
            old.withheld_provider_env.as_deref()
        ));
    }

    /// The Keychain is never read for a binary that does not promise to keep
    /// the key from its children: each of these fails at the promise, which
    /// is why the error names it rather than a missing key.
    #[cfg(unix)]
    #[test]
    fn claude_key_is_refused_to_a_binary_that_does_not_promise_to_withhold_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        for (name, body) in [
            ("old", r#"echo '{"name":"manvi"}'"#),
            (
                "narrow",
                r#"echo '{"withholds_provider_credentials":true,"withheld_provider_env":["OPENAI_API_KEY"]}'"#,
            ),
            (
                "failing",
                r#"echo '{"withholds_provider_credentials":true,"withheld_provider_env":["ANTHROPIC_API_KEY"]}'; exit 3"#,
            ),
            ("garbage", "echo 'not json'"),
        ] {
            let binary = dir.path().join(name);
            std::fs::write(&binary, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
            let error = claude_credential_for(binary.to_str().unwrap()).unwrap_err();
            assert!(
                error.message().contains("does not promise"),
                "{name}: {}",
                error.message()
            );
        }
    }

    /// A `manvi` that makes the promises `claude_credential_with` checks: it
    /// withholds the key from its children and reads one from a descriptor.
    #[cfg(unix)]
    fn promising_manvi(dir: &std::path::Path) -> String {
        manvi_version_script(
            dir,
            r#"{"withholds_provider_credentials":true,"withheld_provider_env":["ANTHROPIC_API_KEY"],"accepts_credential_fd":1}"#,
        )
    }

    #[cfg(unix)]
    fn manvi_version_script(dir: &std::path::Path, json: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let binary = dir.join("manvi");
        std::fs::write(&binary, format!("#!/bin/sh\necho '{json}'\n")).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        binary.to_str().unwrap().to_string()
    }

    /// A headless process (any process that is not the app) with a Claude
    /// selection and no account registry gets no key, even though one is saved:
    /// `Unavailable`, and neither the item store nor `security` is asked.
    #[cfg(unix)]
    #[test]
    fn a_non_owner_gets_no_saved_claude_key() {
        use crate::harness::anthropic_account::Detection;
        let dir = tempfile::TempDir::new().unwrap();
        let binary = promising_manvi(dir.path());
        let mem = std::sync::Arc::new(crate::secitem::MemGenericPasswords::default());
        mem.put(
            crate::harness::claude_key::SERVICE,
            crate::harness::claude_key::ACCOUNT,
            "sk-ant-api03-Test_key-0123456789abcdef",
        );
        let program = dir.path().join("security");
        let error = claude_credential_with(
            &binary,
            || Detection::Absent,
            || {
                crate::harness::claude_key::Keychain::system_with(
                    false,
                    program.clone(),
                    mem.clone(),
                )
            },
        )
        .unwrap_err();
        assert!(
            matches!(error, HarnessError::Unavailable(_))
                && error
                    .message()
                    .contains("available only to the Waylode app"),
            "{}",
            error.message()
        );
        assert!(
            mem.ops().is_empty(),
            "the item store was asked: {:?}",
            mem.ops()
        );
        assert!(!program.exists(), "security was never created or run");

        // The production constructor refuses the test binary the same way.
        let error = claude_credential_with(
            &binary,
            || Detection::Absent,
            crate::harness::claude_key::Keychain::system,
        )
        .unwrap_err();
        assert!(
            error
                .message()
                .contains("available only to the Waylode app"),
            "{}",
            error.message()
        );
    }

    /// The account registry needs no Keychain item of ours, so a headless
    /// process keeps using it: the registry branch returns before the Keychain
    /// is constructed.
    #[cfg(unix)]
    #[test]
    fn a_non_owner_still_gets_its_anthropic_accounts_registry() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let binary = promising_manvi(dir.path());
        let home = dir.path().join("home");
        let bin = home.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(home.join(".anthropic-accounts"), "main wrkspc_01\n").unwrap();
        let launcher = bin.join("anthropic-account");
        std::fs::write(
            &launcher,
            "#!/bin/sh\nprintf '{\"account\":\"main\",\"source\":\"default\",\"workspace\":\"wrkspc_01\"}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
        let credential = claude_credential_with(
            &binary,
            || crate::harness::anthropic_account::detect_with(Some(&home), Some(bin.as_os_str())),
            || -> Result<crate::harness::claude_key::Keychain, String> {
                panic!("the Keychain must not be built when a registry answers")
            },
        );
        assert!(
            matches!(credential, Ok(ClaudeCredential::Account { .. })),
            "{:?}",
            credential.err().map(|e| e.message().to_string())
        );
    }

    /// A Manvi that withholds the key from its children but cannot read one from
    /// a descriptor would have to be given it through its environment, which other
    /// local processes can read: the saved key is refused, and the Keychain is
    /// not asked.
    #[cfg(unix)]
    #[test]
    fn saved_key_is_refused_to_a_manvi_that_cannot_read_a_credential_descriptor() {
        use crate::harness::anthropic_account::Detection;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        // A registry account is launched with `--credential-fd` too, so an old
        // Manvi is refused that route as well, before any launcher runs.
        {
            let home = dir.path().join("home");
            let bin = home.join(".local/bin");
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::write(home.join(".anthropic-accounts"), "main wrkspc_01\n").unwrap();
            let launcher = bin.join("anthropic-account");
            std::fs::write(&launcher, "#!/bin/sh\nprintf '{\"account\":\"main\",\"source\":\"default\",\"workspace\":\"wrkspc_01\"}'\n").unwrap();
            std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
            let old = manvi_version_script(
                dir.path(),
                r#"{"withholds_provider_credentials":true,"withheld_provider_env":["ANTHROPIC_API_KEY"]}"#,
            );
            let error = claude_credential_with(
                &old,
                || {
                    crate::harness::anthropic_account::detect_with(
                        Some(&home),
                        Some(bin.as_os_str()),
                    )
                },
                || -> Result<crate::harness::claude_key::Keychain, String> {
                    panic!("the Keychain must not be built when a registry answers")
                },
            )
            .unwrap_err();
            assert!(
                error.message().contains("Update Manvi"),
                "{}",
                error.message()
            );
        }
        for (name, json) in [
            (
                "absent",
                r#"{"withholds_provider_credentials":true,"withheld_provider_env":["ANTHROPIC_API_KEY"]}"#,
            ),
            (
                "zero",
                r#"{"withholds_provider_credentials":true,"withheld_provider_env":["ANTHROPIC_API_KEY"],"accepts_credential_fd":0}"#,
            ),
            (
                "wrong type",
                r#"{"withholds_provider_credentials":true,"withheld_provider_env":["ANTHROPIC_API_KEY"],"accepts_credential_fd":true}"#,
            ),
        ] {
            let binary = manvi_version_script(dir.path(), json);
            let mem = std::sync::Arc::new(crate::secitem::MemGenericPasswords::default());
            mem.put(
                crate::harness::claude_key::SERVICE,
                crate::harness::claude_key::ACCOUNT,
                "sk-ant-api03-Test_key-0123456789abcdef",
            );
            let program = dir.path().join("security");
            let error = claude_credential_with(
                &binary,
                || Detection::Absent,
                || {
                    crate::harness::claude_key::Keychain::system_with(
                        true,
                        program.clone(),
                        mem.clone(),
                    )
                },
            )
            .unwrap_err();
            assert!(
                error.message().contains("Update Manvi: this version can only receive your Claude key through its environment"),
                "{name}: {}",
                error.message()
            );
            assert!(
                mem.ops().is_empty(),
                "{name}: the item store was asked: {:?}",
                mem.ops()
            );
        }
    }

    /// Waits for `child` for at most `secs`, killing only that child on timeout.
    #[cfg(unix)]
    fn wait_bounded(child: &mut Child, secs: u64) -> std::process::ExitStatus {
        let mut status = None;
        crate::test_support::wait_until(Duration::from_secs(secs), || {
            status = child.try_wait().unwrap();
            status.is_some()
        });
        match status {
            Some(status) => status,
            None => {
                let _ = child.kill();
                panic!("the child did not finish within {secs}s (a leaked write end holds the pipe open)");
            }
        }
    }

    /// The saved key reaches a Manvi that accepts it on the descriptor named by
    /// `MANVI_CREDENTIAL_FD`, as one JSON object read to end-of-file, and is in
    /// no variable of its environment. An unrelated child started at the same
    /// time, from another thread, inherits no descriptor that is the key's pipe.
    ///
    /// The pipe is recognised by what it is, not by the number it has: Manvi
    /// records the identity (`st_dev:st_ino`) of its descriptor 3, and each
    /// unrelated child reports the identity of every descriptor from 3 up that
    /// it holds. A number alone cannot tell a leak from a descriptor the test
    /// process itself inherited (a CI runner left one open at 3, and every
    /// child then "leaked" it), and it misses a leak at any other number: the
    /// parent's copy of the read end sits at 10 or above. Beside the key, every
    /// descriptor a child holds must be one a calibration child already held
    /// before the run, so any other descriptor this process leaves inheritable
    /// while it runs fails the test too.
    ///
    /// Runs in a libtest process of its own, as the other descriptor-hygiene
    /// test (`procguard::tests::concurrent_spawns_never_inherit_a_siblings_descriptors`)
    /// does: it leaves a sentinel inheritable on purpose, which must not reach
    /// other tests' children under a threaded `cargo test`, and other tests'
    /// spawns must not add descriptors to its baseline. Under nextest that is
    /// one extra process.
    #[cfg(unix)]
    #[test]
    fn saved_key_reaches_manvi_on_a_descriptor_and_not_in_its_environment() {
        use std::os::unix::fs::PermissionsExt;
        const CHILD: &str = "GITPULSE_KEY_DESCRIPTOR_CHILD";
        // Said for the record: a descriptor 3 the runner leaves open in the
        // test process is what made every child "leak" one on Linux CI.
        #[cfg(target_os = "linux")]
        println!(
            "descriptor 3 in this test process: {:?}",
            std::fs::read_link("/proc/self/fd/3")
        );
        if std::env::var_os(CHILD).is_none() {
            let (mut command, _harness) = crate::test_support::isolated_libtest_command(
                "harness::sidecar::tests::saved_key_reaches_manvi_on_a_descriptor_and_not_in_its_environment",
            );
            command.arg("--test-threads=1");
            command.env(CHILD, "1");
            let run = crate::engine::process::run_bounded_capped(
                command,
                "key descriptor fixture",
                Duration::from_secs(600),
                None,
                256 * 1024,
            )
            .expect("run fixture");
            let (stdout, stderr) = (
                String::from_utf8_lossy(&run.stdout),
                String::from_utf8_lossy(&run.stderr),
            );
            println!("{stdout}\n{stderr}");
            assert!(run.success, "{stdout}\n{stderr}");
            assert!(
                stdout.contains("1 passed"),
                "fixture was not collected: {stdout}"
            );
            return;
        }
        const KEY: &str = "sk-ant-api03-fd-fixture-0123456789";
        // GNU stat on Linux, BSD stat elsewhere; both print a descriptor's
        // device and inode the same way through `-L` and a `/dev/fd` path.
        const STAT: &str = if cfg!(target_os = "linux") {
            "/usr/bin/stat -L -c '%d:%i'"
        } else {
            "/usr/bin/stat -L -f '%d:%i'"
        };
        let dir = tempfile::TempDir::new().unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let binary = dir.path().join("manvi");
        std::fs::write(
            &binary,
            format!(
                "#!/bin/sh\n/usr/bin/env > '{out}/env'\n{STAT} \"/dev/fd/$MANVI_CREDENTIAL_FD\" >> '{out}/key-ids' 2>> '{out}/key-errors'\n/bin/cat <&\"$MANVI_CREDENTIAL_FD\" > '{out}/payload'\nexit 0\n",
                out = out.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let selection = ModelSelection::Claude {
            model: "claude-sonnet-5-5".into(),
        };
        let credential = ClaudeCredential::Key(KEY.into());

        // Another thread starts plain children for the whole of the run, each
        // reporting "<number> <dev>:<ino>" for every descriptor from 3 up it
        // holds. None may ever hold the key's pipe.
        //
        // A sentinel the children must all report: a descriptor this process
        // leaves inheritable on purpose, so it reaches them the way a leaked
        // key would, by plain inheritance and through no helper. A probe that
        // cannot see it (a spawn path that starts closing what it does not
        // name, say) could not see a leak either, and fails here instead of
        // passing on nothing.
        let (sentinel_pipe, _sentinel_writer) = std::io::pipe().unwrap();
        let sentinel = {
            use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
            // SAFETY: plain fcntl on a descriptor this test owns; `F_DUPFD`
            // (not `_CLOEXEC`) is the point.
            let raw = unsafe { libc::fcntl(sentinel_pipe.as_raw_fd(), libc::F_DUPFD, 64) };
            assert!(raw >= 0, "{}", std::io::Error::last_os_error());
            // SAFETY: `raw` is a fresh descriptor from `F_DUPFD`.
            unsafe { OwnedFd::from_raw_fd(raw) }
        };
        let sentinel_fd = std::os::fd::AsRawFd::as_raw_fd(&sentinel);
        // "<number> <dev>:<ino>" for every descriptor from 3 up a fresh child
        // holds; a number whose identity could not be read (the shell's own
        // directory handle, closed by then) has none and is left out.
        fn held_by_a_child(probe: &str) -> Vec<String> {
            use crate::procguard::LockedSpawn;
            let mut plain = Command::new("/bin/sh");
            plain.args(["-c", probe]);
            let output = plain.output_locked().unwrap();
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter(|line| line.split_once(' ').is_some_and(|(_, id)| !id.is_empty()))
                .map(str::to_owned)
                .collect()
        }
        let probe = format!(
            "for f in /dev/fd/*; do n=${{f##*/}}; [ \"$n\" -ge 3 ] 2>/dev/null || continue; \
             printf '%s ' \"$n\"; {STAT} \"$f\" 2>/dev/null || echo; done"
        );
        // What a child holds before anything below runs: whatever this process
        // inherited and the sentinel. Calibrated, not written down.
        let baseline: std::collections::BTreeSet<String> =
            (0..3).flat_map(|_| held_by_a_child(&probe)).collect();
        assert!(
            baseline
                .iter()
                .any(|line| line.starts_with(&format!("{sentinel_fd} "))),
            "the calibration children did not report the sentinel: {baseline:?}"
        );
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let finished = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let watcher = {
            let stop = stop.clone();
            let finished = finished.clone();
            std::thread::spawn(move || {
                let mut seen: Vec<(usize, Vec<String>)> = Vec::new();
                while !stop.load(Ordering::Acquire) && seen.len() < 4000 {
                    let held = held_by_a_child(&probe);
                    seen.push((seen.len() + 1, held));
                    finished.fetch_add(1, Ordering::Release);
                }
                seen
            })
        };
        // Stops the watcher if an assertion below unwinds before `stop` is set.
        struct StopOnDrop(std::sync::Arc<AtomicBool>);
        impl Drop for StopOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let _stop_watcher = StopOnDrop(stop.clone());
        for round in 0..12 {
            let mut command = sidecar_command(
                binary.to_str().unwrap(),
                dir.path(),
                Some(&selection),
                Some(&credential),
            );
            attach_claude_key(&mut command, Some(&credential)).unwrap();
            // Unrelated children start while this process holds the key's
            // pipe, the window a leak would use. Spawns are serialised, so
            // without this wait the watcher could miss it every round.
            let before = finished.load(Ordering::Acquire);
            assert!(
                crate::test_support::wait_until(Duration::from_secs(20), || {
                    finished.load(Ordering::Acquire) >= before + 2
                }),
                "round {round}: no unrelated child ran while the key's pipe was open"
            );
            let started = crate::procguard::spawn(
                &mut command,
                "fake manvi",
                crate::procguard::Ownership::Owned,
            );
            drop(command);
            let (mut child, _guard) = started.unwrap();
            let status = wait_bounded(&mut child, 20);
            assert!(status.success(), "round {round}: {status}");
            let payload = std::fs::read_to_string(out.join("payload")).unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&payload).unwrap(),
                serde_json::json!({ "ANTHROPIC_API_KEY": KEY }),
                "round {round}"
            );
            let env = std::fs::read_to_string(out.join("env")).unwrap();
            assert!(
                env.lines().any(|line| line == "MANVI_CREDENTIAL_FD=3"),
                "round {round}: {env}"
            );
            assert!(
                !env.lines()
                    .any(|line| line.starts_with("ANTHROPIC_API_KEY")),
                "round {round}: the key is in the environment"
            );
            assert!(
                !env.contains(KEY),
                "round {round}: the key is in the environment"
            );
        }
        stop.store(true, Ordering::Release);
        let seen = watcher.join().unwrap();
        assert!(!seen.is_empty(), "the concurrent children never ran");

        let key_ids: Vec<String> = std::fs::read_to_string(out.join("key-ids"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(
            key_ids.len(),
            12,
            "Manvi recorded its descriptor every round: {key_ids:?} {:?}",
            std::fs::read_to_string(out.join("key-errors")).unwrap_or_default()
        );
        assert!(
            key_ids.iter().all(|id| id
                .split_once(':')
                .is_some_and(|(dev, ino)| !dev.is_empty() && !ino.is_empty())),
            "{key_ids:?}"
        );
        // The probe works: every child reports the inherited sentinel, with
        // one identity, and that identity is not the key's.
        let sentinel_line = |held: &[String]| {
            held.iter()
                .find_map(|line| line.strip_prefix(&format!("{sentinel_fd} ")))
                .map(str::to_owned)
        };
        let sentinel_id = sentinel_line(&seen[0].1).unwrap_or_default();
        assert!(
            sentinel_id.contains(':'),
            "the first child did not report the inherited sentinel {sentinel_fd}: {:?}",
            seen[0]
        );
        let blind: Vec<&(usize, Vec<String>)> = seen
            .iter()
            .filter(|(_, held)| sentinel_line(held).as_deref() != Some(sentinel_id.as_str()))
            .collect();
        assert!(
            blind.is_empty(),
            "{} of {} children did not report the inherited sentinel as {sentinel_id}, so \
             the probe could not have seen a leak: {:?}",
            blind.len(),
            seen.len(),
            blind.first()
        );
        assert!(
            !key_ids.contains(&sentinel_id),
            "{sentinel_id} is in {key_ids:?}"
        );
        drop(sentinel);

        let leaks: Vec<&(usize, Vec<String>)> = seen
            .iter()
            .filter(|(_, held)| {
                held.iter().any(|line| {
                    line.split_once(' ')
                        .is_some_and(|(_, id)| key_ids.iter().any(|key| key == id))
                })
            })
            .collect();
        assert!(
            leaks.is_empty(),
            "the key's pipe leaked into {} of {} unrelated children: {leaks:?} (key {key_ids:?})",
            leaks.len(),
            seen.len()
        );
        // Nor any other descriptor this process left inheritable after the
        // baseline: a leak of something other than the key is a leak too.
        let unexpected: Vec<(usize, Vec<&String>)> = seen
            .iter()
            .map(|(n, held)| {
                (
                    *n,
                    held.iter()
                        .filter(|line| !baseline.contains(*line))
                        .collect(),
                )
            })
            .filter(|(_, extra): &(usize, Vec<&String>)| !extra.is_empty())
            .collect();
        assert!(
            unexpected.is_empty(),
            "{} of {} unrelated children held descriptors no calibration child held \
             (baseline {baseline:?}): {:?}",
            unexpected.len(),
            seen.len(),
            unexpected.first()
        );
    }

    /// The hosted server is started by `hosted::launch_detached` (its own
    /// session, no `procguard`), a different spawn path from the stdio child's.
    /// The key must still arrive on the descriptor there and be in no variable.
    #[cfg(unix)]
    #[test]
    fn the_hosted_launch_delivers_the_key_on_the_descriptor_and_not_in_the_environment() {
        use std::os::unix::fs::PermissionsExt;
        const KEY: &str = "sk-ant-api03-hosted-fixture-0123456789";
        let dir = tempfile::TempDir::new().unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let binary = dir.path().join("manvi");
        std::fs::write(
            &binary,
            format!(
                "#!/bin/sh\n/usr/bin/env > '{out}/env'\n/bin/cat <&\"$MANVI_CREDENTIAL_FD\" > '{out}/payload'\n: > '{out}/done'\n",
                out = out.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let selection = ModelSelection::Claude {
            model: "claude-sonnet-5-5".into(),
        };
        let credential = ClaudeCredential::Key(KEY.into());
        let host = dir.path().join("h");
        std::fs::create_dir_all(&host).unwrap();
        let plan = hosted::HostPlan::detached(hosted::HostPaths::under(&host));
        // The same builder `spawn_hosted` uses, handed to the real launcher.
        let command = serve_command(
            binary.to_str().unwrap(),
            &plan.paths.dir,
            Some(&selection),
            Some(&credential),
            None,
        )
        .unwrap();
        let launched = (plan.launch)(command, &plan.paths).unwrap();
        assert!(
            crate::test_support::wait_until(Duration::from_secs(20), || {
                launched.exited.load(Ordering::Acquire) && out.join("done").exists()
            }),
            "the hosted fake did not finish"
        );
        let payload = std::fs::read_to_string(out.join("payload")).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&payload).unwrap(),
            serde_json::json!({ "ANTHROPIC_API_KEY": KEY })
        );
        let env = std::fs::read_to_string(out.join("env")).unwrap();
        assert!(env.lines().any(|l| l == "MANVI_CREDENTIAL_FD=3"), "{env}");
        assert!(
            !env.contains(KEY),
            "the key is in the hosted server's environment"
        );
        assert!(
            !env.lines().any(|l| l.starts_with("ANTHROPIC_API_KEY")),
            "{env}"
        );
    }

    /// Ignored by default: points the version probe and fd delivery at a REAL
    /// `manvi` binary (`WAYLODE_TEST_REAL_MANVI=/path/to/manvi`) with a fake key.
    /// The probe must accept it; a valid payload on the descriptor must let
    /// `manvi version --json` start (it reads the descriptor before anything
    /// else), and an unknown provider name must make it exit non-zero without
    /// echoing the payload, which proves it read the descriptor we gave it.
    #[cfg(unix)]
    #[test]
    #[ignore = "needs WAYLODE_TEST_REAL_MANVI=/path/to/a manvi that accepts_credential_fd"]
    fn a_real_manvi_accepts_the_probe_and_reads_the_key_from_the_descriptor() {
        use crate::harness::anthropic_account::Detection;
        const KEY: &str = "sk-ant-api03-real-manvi-fixture-0123456789";
        let binary = std::env::var("WAYLODE_TEST_REAL_MANVI").expect("WAYLODE_TEST_REAL_MANVI");
        let dir = tempfile::TempDir::new().unwrap();
        let mem = std::sync::Arc::new(crate::secitem::MemGenericPasswords::default());
        mem.put(
            crate::harness::claude_key::SERVICE,
            crate::harness::claude_key::ACCOUNT,
            KEY,
        );
        let program = dir.path().join("security");
        let credential = claude_credential_with(
            &binary,
            || Detection::Absent,
            || {
                Ok(crate::harness::claude_key::Keychain::at(
                    program.clone(),
                    mem.clone(),
                ))
            },
        )
        .unwrap_or_else(|e| panic!("the real manvi was refused: {}", e.message()));
        assert_eq!(credential, ClaudeCredential::Key(KEY.into()));

        let run = |payload: &str| {
            let mut command = manvi_probe_command(&binary, &["version", "--json"]);
            let read = crate::procguard::pipe_holding(payload.as_bytes()).unwrap();
            crate::procguard::inherit_fd_at(&mut command, read, CREDENTIAL_FD);
            command.env(CREDENTIAL_FD_ENV, CREDENTIAL_FD.to_string());
            crate::engine::process::run_bounded_capped(
                command,
                "manvi version",
                Duration::from_secs(20),
                None,
                64 * 1024,
            )
            .unwrap()
        };
        let good = run(&serde_json::json!({ CLAUDE_KEY_ENV: KEY }).to_string());
        assert!(good.success, "{}", String::from_utf8_lossy(&good.stdout));
        let bad = run(r#"{"NOT_A_PROVIDER_CREDENTIAL":"sk-ant-never-echoed"}"#);
        assert!(!bad.success, "an unknown credential name must fail closed");
        let shown = String::from_utf8_lossy(&bad.stdout);
        assert!(!shown.contains("sk-ant-never-echoed"), "{shown}");
    }

    #[cfg(unix)]
    #[test]
    fn a_secret_larger_than_a_pipe_holds_is_refused_before_anything_is_written() {
        let big = vec![b'x'; crate::procguard::PIPED_SECRET_MAX + 1];
        assert!(crate::procguard::pipe_holding(&big).is_err());
        let exact = vec![b'x'; crate::procguard::PIPED_SECRET_MAX];
        assert!(crate::procguard::pipe_holding(&exact).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn profile_connection_is_lazy_reuses_transport_and_refuses_unadvertised_ops() {
        use std::os::unix::fs::PermissionsExt;
        let serial = test_serial();
        let dir = tempfile::TempDir::new().unwrap();
        let binary = dir.path().join("profile-sidecar");
        let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/^{"id":"\([0-9]*\)".*/\1/p')
  case "$line" in
    *'"op":"hello"'*) result='{"protocol":1,"ops":["hello","work.enhancements.configuration"],"posture":"host"}' ;;
    *) result='{"ok":true,"provider":"local","model":"fixture-model","model_source":"none","providers":["local"]}' ;;
  esac
  printf '{"id":"%s","ok":true,"result":%s}\n' "$id" "$result"
done
"#;
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Bound, not installed-and-cleared-at-the-end: this test is the one that
        // leaked the override process-wide when a loaded host made its first
        // `call` time out, and the nineteen failures that followed were other
        // modules trying to spawn its deleted `TempDir`.
        let _binary = bind_test_binary(&serial, binary.to_str().unwrap());
        let connection =
            ProfileConnection::new(dir.path().join("profile with spaces.sqlite"), None).unwrap();
        assert!(connection.slot.lock().unwrap().sidecar.is_none());
        let result = connection
            .call("work.enhancements.configuration", serde_json::json!({}))
            .unwrap();
        assert_eq!(result["model"], "fixture-model");
        let first_pid = connection
            .slot
            .lock()
            .unwrap()
            .sidecar
            .as_ref()
            .unwrap()
            .child()
            .lock()
            .unwrap()
            .id();
        connection
            .call("work.enhancements.configuration", serde_json::json!({}))
            .unwrap();
        let second_pid = connection
            .slot
            .lock()
            .unwrap()
            .sidecar
            .as_ref()
            .unwrap()
            .child()
            .lock()
            .unwrap()
            .id();
        assert_eq!(first_pid, second_pid);
        let error = connection
            .call("work.enhancements.generate", serde_json::json!({}))
            .unwrap_err();
        assert!(
            matches!(error, HarnessError::Refused(WireError { code, .. }) if code == "unsupported_operation")
        );
        assert!(connection.shutdown());
        assert!(connection.slot.lock().unwrap().sidecar.is_none());
        assert!(connection
            .call("work.enhancements.configuration", serde_json::json!({}))
            .is_err());
    }

    #[test]
    fn a_missing_op_names_its_own_feature() {
        for (op, feature) in [
            ("work.tasks.suggest", "Suggest next"),
            ("work.tasks.organize", "organising the board"),
            ("work.verify.task", "task verification"),
            ("work.scan.gaps", "the repository gap scan"),
            ("work.runs.managed.prepare", "managed runs"),
            ("work.runs.managed.continue", "follow-ups to a managed run"),
            ("work.enhancements.generate", "task enhancements"),
        ] {
            let message = missing_op_message(op);
            assert!(message.contains(op), "{message}");
            assert!(
                message.ends_with(&format!("Update Manvi to use {feature}.")),
                "{message}"
            );
        }
        assert!(!missing_op_message("work.tasks.suggest").contains("enhancements"));
    }

    #[test]
    fn profile_connection_refuses_unscoped_or_foreign_operations_before_spawn() {
        assert!(ProfileConnection::new(PathBuf::from("relative.sqlite"), None).is_err());
        let dir = tempfile::TempDir::new().unwrap();
        let connection = ProfileConnection::new(dir.path().join("profile.sqlite"), None).unwrap();
        assert!(connection
            .call("policy.check.command", serde_json::json!({}))
            .is_err());
        assert!(connection.slot.lock().unwrap().sidecar.is_none());
        assert!(connection.shutdown());
    }

    /// A fake `manvi serve` with managed lanes: every request is handled in the
    /// background, so a slow `work.runs.managed.prepare` does not stop the
    /// others being answered (what Manvi's lane dispatch does). A session is
    /// a file holding the pid of the sidecar that hosts it, so a session whose
    /// sidecar was replaced or killed can no longer be stopped.
    #[cfg(unix)]
    const FAKE_MANAGED_SH: &str = r#"#!/bin/sh
DIR="@DIR@"
reply() { printf '{"id":"%s","ok":true,"result":%s}\n' "$1" "$2"; }
refuse() { printf '{"id":"%s","ok":false,"error":{"code":"no_session","message":"no such session","retryable":false}}\n' "$1"; }
handle() {
  id=$(printf '%s' "$1" | sed -n 's/^{"id":"\([0-9]*\)".*/\1/p')
  run=$(printf '%s' "$1" | sed -n 's/.*"params":{"id":"\([A-Za-z0-9_-]*\)".*/\1/p')
  [ -f "$DIR/slow-$run" ] && sleep "$(cat "$DIR/slow-$run")"
  case "$1" in
    *'"op":"hello"'*)
      if [ -f "$DIR/advertise" ]; then
        reply "$id" '{"protocol":1,"ops":["hello","work.runs.managed.prepare","work.runs.managed.activate","work.runs.managed.stop"],"posture":"host","op_limits":{"work.runs.managed.activate":{"lane":"managed","deadline_ms":1}}}'
      else
        reply "$id" '{"protocol":1,"ops":["hello","work.runs.managed.prepare","work.runs.managed.activate","work.runs.managed.stop"],"posture":"host"}'
      fi ;;
    *'managed.prepare'*)
      printf '%s\n' "$$" > "$DIR/live-$run"
      reply "$id" '{}' ;;
    *'managed.activate'*) printf '%s\n' "$$" > "$DIR/live-$run"; reply "$id" '{}' ;;
    *'managed.stop'*)
      [ "$run" = crash ] && { kill -9 "$$"; exit; }
      if [ "$(cat "$DIR/live-$run" 2>/dev/null)" = "$$" ]; then reply "$id" '{"stopped":true}'; else refuse "$id"; fi ;;
  esac
}
while IFS= read -r line; do handle "$line" & done
"#;

    /// Installs [`FAKE_MANAGED_SH`] and returns the connection over it.
    #[cfg(unix)]
    fn managed_fixture(
        serial: &SidecarTestGuard,
        dir: &tempfile::TempDir,
    ) -> (TestBinaryBinding, ProfileConnection) {
        use std::os::unix::fs::PermissionsExt;
        let binary = dir.path().join("managed-sidecar");
        let script = FAKE_MANAGED_SH.replace("@DIR@", &dir.path().display().to_string());
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let binding = bind_test_binary(serial, binary.to_str().unwrap());
        let connection = ProfileConnection::new(dir.path().join("profile.sqlite"), None).unwrap();
        (binding, connection)
    }

    /// Reproduction: one slow `managed.prepare` used to outlast the call
    /// timeout, drop the sidecar and take every other hosted session with it
    /// (the real-time form of this test waited out the old 15 s), and hold the
    /// slot meanwhile so a stop for another run was refused.
    #[cfg(unix)]
    #[test]
    fn a_slow_prepare_neither_blocks_another_runs_stop_nor_kills_its_session() {
        let serial = test_serial();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("slow-slow"), "3").unwrap();
        let (_binary, connection) = managed_fixture(&serial, &dir);
        let connection = std::sync::Arc::new(connection);
        connection
            .call(
                "work.runs.managed.activate",
                serde_json::json!({"id": "live"}),
            )
            .unwrap();
        let pid = connection.child_pid().expect("sidecar running");

        let slow = {
            let connection = connection.clone();
            thread::spawn(move || {
                let started = Instant::now();
                let outcome = connection.call_within(
                    "work.runs.managed.prepare",
                    serde_json::json!({"id": "slow"}),
                    Budget::Fixed(Duration::from_secs(1)),
                );
                (outcome, started.elapsed())
            })
        };
        thread::sleep(Duration::from_millis(300));

        let started = Instant::now();
        let stopped = connection.call("work.runs.managed.stop", serde_json::json!({"id": "live"}));
        assert!(
            stopped.is_ok(),
            "stop for another run failed behind a slow prepare: {stopped:?}"
        );
        assert!(
            started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(1)),
            "stop waited {:?} behind the slow prepare",
            started.elapsed()
        );

        let (prepared, took) = slow.join().unwrap();
        let error = prepared.expect_err("the slow prepare outlasted its deadline");
        assert!(
            matches!(&error, HarnessError::Timeout(m) if m.contains("can be retried")),
            "expected a retryable timeout, got {error:?}"
        );
        assert!(
            took < Duration::from_millis(2500),
            "timeout was not bounded: {took:?}"
        );
        assert_eq!(
            connection.child_pid(),
            Some(pid),
            "a timed-out call dropped a sidecar that hosts sessions"
        );
        // The slow prepare finishes later, on the same child; its session is
        // reachable and stoppable, and nothing was respawned or backed off.
        thread::sleep(Duration::from_secs(3));
        connection
            .call("work.runs.managed.stop", serde_json::json!({"id": "slow"}))
            .expect("the prepare that timed out still owns a stoppable session");
        assert_eq!(connection.child_pid(), Some(pid));
        connection.shutdown();
    }

    /// The defect: a run that ends by itself never gets a `managed.stop`, so it
    /// stayed in `hosted` for the sidecar's life.
    #[cfg(unix)]
    #[test]
    fn a_run_the_app_records_as_ended_stops_counting_as_hosted() {
        let serial = test_serial();
        let dir = tempfile::TempDir::new().unwrap();
        let (_binary, connection) = managed_fixture(&serial, &dir);
        connection
            .call("work.runs.managed.prepare", serde_json::json!({"id": "x"}))
            .unwrap();
        let hosts = |c: &ProfileConnection| {
            c.slot
                .lock()
                .unwrap()
                .sidecar
                .as_ref()
                .is_some_and(|s| s.hosts_sessions())
        };
        assert!(hosts(&connection));
        assert_eq!(connection.hosted_runs(), Some(vec!["x".to_string()]));
        connection.runs_ended(&["x".to_string()]);
        assert!(
            !hosts(&connection),
            "an ended run is still counted as hosted"
        );
        connection.shutdown();
    }

    /// A child that has stopped answering is replaced after at most
    /// [`MAX_CONSECUTIVE_TIMEOUTS`] timeouts in a row even though it hosts a
    /// run, and not before; an answer in between starts the count again.
    #[cfg(unix)]
    #[test]
    fn a_silent_child_that_hosts_runs_is_replaced_after_a_bounded_number_of_timeouts() {
        let serial = test_serial();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("slow-wedge"), "30").unwrap();
        let (_binary, connection) = managed_fixture(&serial, &dir);
        connection
            .call(
                "work.runs.managed.activate",
                serde_json::json!({"id": "live"}),
            )
            .unwrap();
        let pid = connection.child_pid().expect("sidecar running");
        let wedge = |c: &ProfileConnection| {
            c.call_fixed(
                "work.runs.managed.prepare",
                serde_json::json!({"id": "wedge"}),
                Duration::from_millis(300),
            )
        };
        for round in 1..MAX_CONSECUTIVE_TIMEOUTS {
            assert!(matches!(wedge(&connection), Err(HarnessError::Timeout(_))));
            assert_eq!(connection.child_pid(), Some(pid), "kept at timeout {round}");
        }
        // An answer from the child ends the stall: the count starts again.
        connection
            .call("work.runs.managed.stop", serde_json::json!({"id": "live"}))
            .unwrap();
        for round in 1..MAX_CONSECUTIVE_TIMEOUTS {
            assert!(matches!(wedge(&connection), Err(HarnessError::Timeout(_))));
            assert_eq!(
                connection.child_pid(),
                Some(pid),
                "an answer did not reset the count; replaced at timeout {round}"
            );
        }
        assert!(matches!(wedge(&connection), Err(HarnessError::Timeout(_))));
        assert_eq!(
            connection.child_pid(),
            None,
            "a child that answered nothing for {MAX_CONSECUTIVE_TIMEOUTS} calls was kept"
        );
        // The next call starts a new child, not the old one.
        connection.clear_backoff();
        connection
            .call(
                "work.runs.managed.activate",
                serde_json::json!({"id": "again"}),
            )
            .unwrap();
        let fresh = connection.child_pid();
        assert!(
            fresh.is_some() && fresh != Some(pid),
            "no new child was started: {fresh:?} (old {pid})"
        );
        connection.shutdown();
    }

    /// Any frame from the child ends the stall, a late answer to a call that
    /// already gave up included: a child that is still talking is slow, not
    /// silent.
    #[cfg(unix)]
    #[test]
    fn a_late_answer_to_a_timed_out_call_resets_the_count() {
        let serial = test_serial();
        let dir = tempfile::TempDir::new().unwrap();
        // The late answer must land after the first call gave up and before
        // the second does, whatever the host's speed: one scale for all three.
        let scale = crate::test_support::coverage_relaxed(Duration::from_secs(1));
        let late_secs = scale.as_secs_f64().ceil() as u64;
        let short = scale.mul_f64(0.3);
        let long = scale.mul_f64(2.5) + Duration::from_secs(late_secs);
        let wedge_secs = (long + short).as_secs() + 30;
        std::fs::write(dir.path().join("slow-late"), late_secs.to_string()).unwrap();
        std::fs::write(dir.path().join("slow-wedge"), wedge_secs.to_string()).unwrap();
        let (_binary, connection) = managed_fixture(&serial, &dir);
        connection
            .call(
                "work.runs.managed.activate",
                serde_json::json!({"id": "live"}),
            )
            .unwrap();
        let pid = connection.child_pid().expect("sidecar running");
        let call = |run: &str, window: Duration| {
            connection.call_fixed(
                "work.runs.managed.prepare",
                serde_json::json!({"id": run}),
                window,
            )
        };
        // Timeout one; its answer arrives later, while the next call is
        // waiting, and is read and dropped there.
        assert!(matches!(call("late", short), Err(HarnessError::Timeout(_))));
        assert!(matches!(call("wedge", long), Err(HarnessError::Timeout(_))));
        // Three timeouts so far, but the late answer came between them.
        assert!(matches!(
            call("wedge", short),
            Err(HarnessError::Timeout(_))
        ));
        assert_eq!(
            connection.child_pid(),
            Some(pid),
            "a child that was still answering was replaced"
        );
        connection.shutdown();
    }

    #[test]
    fn a_burst_of_concurrent_timeouts_counts_once_and_only_outstanding_time_is_quiet_time() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut stall = Stall::default();
        // Three calls issued together time out together: one timeout.
        assert_eq!(stall.count_timeout(at(0), at(100)).0, 1);
        assert_eq!(stall.count_timeout(at(0), at(101)).0, 1);
        assert_eq!(stall.count_timeout(at(10), at(102)).0, 1);
        // A call issued after that one timed out is a second.
        let (count, quiet) = stall.count_timeout(at(200), at(300));
        assert_eq!(count, 2);
        // Real elapsed time since the first timeout is 200 ms, but of that the
        // stragglers overlapped the first call for 1 ms and 1 ms past the
        // watermark, and the second call was outstanding for 100 ms: 102 ms,
        // each moment counted once.
        assert_eq!(quiet, Duration::from_millis(102));
    }

    /// A silent child polled twice a second with 15 s calls: the calls
    /// overlap, and the quiet bound (180 s) must not trip on their summed
    /// lengths. Quiet time can never exceed the real time since the first
    /// timeout.
    #[test]
    fn overlapping_calls_never_make_a_child_quieter_than_the_clock_says() {
        let bound = op_deadline("work.runs.managed.prepare");
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut stall = Stall::default();
        let mut first = None;
        // A call is issued every 500 ms and times out 15 s later.
        for issued_ms in (0..60_000u64).step_by(500) {
            let now = at(issued_ms + 15_000);
            let (count, quiet) = stall.count_timeout(at(issued_ms), now);
            let first = *first.get_or_insert(now);
            let elapsed = now.saturating_duration_since(first);
            assert!(
                quiet <= elapsed,
                "{quiet:?} of quiet time in {elapsed:?} of real time"
            );
            assert!(
                quiet < bound,
                "the quiet bound tripped after {elapsed:?} (count {count})"
            );
        }
    }

    /// Time between calls is not time stalled: a child nobody was waiting on
    /// for longer than the bound is not quiet in the sense the bound means.
    #[test]
    fn idle_time_between_timeouts_is_not_quiet_time() {
        let bound = op_deadline("work.runs.managed.prepare");
        let t0 = Instant::now();
        let mut stall = Stall::default();
        stall.count_timeout(t0, t0 + Duration::from_millis(300));
        let later = t0 + bound * 3;
        let (count, quiet) = stall.count_timeout(later, later + Duration::from_millis(300));
        assert_eq!(count, 2);
        assert_eq!(quiet, Duration::from_millis(300));
        assert!(!keep_is_exhausted(count, quiet, bound));
    }

    #[test]
    fn the_keep_ends_on_the_count_or_on_the_longest_managed_deadline_whichever_is_first() {
        let bound = op_deadline("work.runs.managed.prepare");
        assert!(!keep_is_exhausted(1, Duration::from_secs(1), bound));
        assert!(keep_is_exhausted(
            MAX_CONSECUTIVE_TIMEOUTS,
            Duration::from_secs(1),
            bound
        ));
        assert!(keep_is_exhausted(1, bound, bound));
        assert!(bound >= op_deadline("work.runs.managed.stop"));
        assert!(bound >= op_deadline("work.runs.managed.continue"));
    }

    /// `None` is "could not read", never "nothing hosted".
    #[cfg(unix)]
    #[test]
    fn hosted_runs_says_none_when_the_slot_is_busy() {
        let serial = test_serial();
        let dir = tempfile::TempDir::new().unwrap();
        let (_binary, connection) = managed_fixture(&serial, &dir);
        connection
            .call("work.runs.managed.prepare", serde_json::json!({"id": "x"}))
            .unwrap();
        assert_eq!(connection.hosted_runs(), Some(vec!["x".to_string()]));
        let held = connection.slot.lock().unwrap();
        assert_eq!(connection.hosted_runs(), None);
        drop(held);
        assert_eq!(connection.hosted_runs(), Some(vec!["x".to_string()]));
        connection.shutdown();
    }

    /// The bound is for a child that hosts runs. One that hosts none and has
    /// another call being answered is kept however many calls time out, as it
    /// always was.
    #[cfg(unix)]
    #[test]
    fn a_child_that_hosts_nothing_is_kept_while_another_call_is_in_flight() {
        let serial = test_serial();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("slow-wedge"), "30").unwrap();
        std::fs::write(dir.path().join("slow-hold"), "30").unwrap();
        let (_binary, connection) = managed_fixture(&serial, &dir);
        connection
            .call(
                "work.runs.managed.activate",
                serde_json::json!({"id": "up"}),
            )
            .unwrap();
        let pid = connection.child_pid().expect("sidecar running");
        thread::scope(|scope| {
            scope.spawn(|| {
                let _ = connection.call_fixed(
                    "work.runs.managed.activate",
                    serde_json::json!({"id": "hold"}),
                    crate::test_support::coverage_relaxed(Duration::from_secs(20)),
                );
            });
            // The held call is in flight before the others start.
            assert!(crate::test_support::env::wait_until(
                Duration::from_secs(10),
                || connection
                    .slot
                    .lock()
                    .unwrap()
                    .sidecar
                    .as_ref()
                    .is_some_and(|s| s.in_flight.load(Ordering::Acquire) > 0)
            ));
            for _ in 0..(MAX_CONSECUTIVE_TIMEOUTS + 2) {
                let outcome = connection.call_fixed(
                    "work.runs.managed.activate",
                    serde_json::json!({"id": "wedge"}),
                    Duration::from_millis(300),
                );
                assert!(matches!(outcome, Err(HarnessError::Timeout(_))));
            }
            assert_eq!(connection.child_pid(), Some(pid), "the child was replaced");
            connection.shutdown();
        });
    }

    /// A child that cannot be driven is reaped and its directory removed. The
    /// missing-handle case itself cannot be produced (a piped child always has
    /// its handles), so this drives the function that case calls.
    #[cfg(unix)]
    #[test]
    fn abandoning_a_spawn_reaps_the_child_and_removes_its_directory() {
        let root = tempfile::TempDir::new().unwrap();
        let dir = create_scratch_under(root.path(), "abandon").unwrap();
        let scratch = ScratchDir::new(dir.clone());
        let mut command = Command::new("sleep");
        command.arg("30");
        let (mut child, guard) = crate::procguard::spawn(
            &mut command,
            "abandon test",
            crate::procguard::Ownership::Owned,
        )
        .unwrap();
        let pid = child.id();
        let error = abandon_spawn(&mut child, &guard, &scratch, "no handles");
        assert!(matches!(error, HarnessError::Unavailable(_)));
        assert!(!dir.exists(), "the directory was left behind");
        assert!(!process_alive(pid), "the abandoned child is still running");
    }

    /// A retire drops a stdio child that may host runs, and the lost-runs
    /// listener hears of them as it does after a fault.
    #[cfg(unix)]
    #[test]
    fn retiring_a_child_that_hosts_runs_tells_the_listener() {
        let serial = test_serial();
        let dir = tempfile::TempDir::new().unwrap();
        let (_binary, connection) = managed_fixture(&serial, &dir);
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        connection.on_runs_lost(Arc::new(move |runs| {
            let _ = relock(&tx).send(runs);
        }));
        connection
            .call("work.runs.managed.prepare", serde_json::json!({"id": "x"}))
            .unwrap();
        assert!(connection.retire());
        let limit = crate::test_support::coverage_relaxed(Duration::from_secs(10));
        let told = rx.recv_timeout(limit);
        assert_eq!(told, Ok(vec!["x".to_string()]));
        connection.shutdown();
    }

    fn limits(entries: &[(&str, u64)]) -> HelloResult {
        HelloResult {
            op_limits: Some(
                entries
                    .iter()
                    .map(|(op, ms)| {
                        (
                            (*op).to_owned(),
                            OpLimit {
                                lane: "work".into(),
                                deadline_ms: *ms,
                            },
                        )
                    })
                    .collect(),
            ),
            ..HelloResult::default()
        }
    }

    #[test]
    fn an_advertised_deadline_plus_margin_is_the_client_timeout() {
        let hello = limits(&[("work.verify.task", 60_000)]);
        assert_eq!(
            advertised_timeout(&hello, "work.verify.task"),
            Some(Duration::from_secs(60) + ADVERTISED_DEADLINE_MARGIN)
        );
    }

    #[test]
    fn an_advertised_deadline_is_clamped_to_a_sane_maximum() {
        let hello = limits(&[("work.enhancements.generate", u64::MAX / 2)]);
        assert_eq!(
            advertised_timeout(&hello, "work.enhancements.generate"),
            Some(MAX_ADVERTISED_TIMEOUT)
        );
    }

    #[test]
    fn pr_review_timeout_matches_manvi_twenty_minute_default() {
        assert!(
            MAX_ADVERTISED_TIMEOUT >= Duration::from_secs(1200),
            "MAX_ADVERTISED_TIMEOUT ({MAX_ADVERTISED_TIMEOUT:?}) must be at least 1200s"
        );
        assert!(
            PR_REVIEW_TIMEOUT >= Duration::from_secs(1200),
            "PR_REVIEW_TIMEOUT ({PR_REVIEW_TIMEOUT:?}) must be at least 1200s"
        );
        let hello = limits(&[("work.review.pr", 1_200_000)]);
        assert_eq!(
            advertised_timeout(&hello, "work.review.pr"),
            Some(Duration::from_secs(1200) + ADVERTISED_DEADLINE_MARGIN)
        );
    }

    #[test]
    fn nothing_advertised_means_the_table_not_a_guess() {
        // An older Manvi: no op_limits at all.
        assert_eq!(
            advertised_timeout(&HelloResult::default(), "work.verify.task"),
            None
        );
        // A newer one that does not name this op, or answers it inline (0).
        let hello = limits(&[("work.verify.get", 0)]);
        assert_eq!(advertised_timeout(&hello, "work.verify.get"), None);
        assert_eq!(advertised_timeout(&hello, "work.verify.task"), None);
    }

    #[test]
    fn hello_without_op_limits_decodes_as_not_said() {
        let hello: HelloResult =
            serde_json::from_value(serde_json::json!({"protocol": 1, "ops": ["hello"]})).unwrap();
        assert!(hello.op_limits.is_none());
        let hello: HelloResult = serde_json::from_value(serde_json::json!({
            "protocol": 1,
            "op_limits": {"work.verify.task": {"lane": "work", "deadline_ms": 60000}}
        }))
        .unwrap();
        assert_eq!(
            hello.op_limits.unwrap()["work.verify.task"].deadline_ms,
            60_000
        );
    }

    /// The call is bounded by what Manvi advertised, not by the built-in table:
    /// the table gives `managed.activate` 15 s and the fake sleeps 7 s, so only
    /// the advertised 1 ms + margin can end it.
    #[cfg(unix)]
    #[test]
    fn a_call_is_bounded_by_the_advertised_deadline_not_the_table() {
        let serial = test_serial();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("advertise"), "").unwrap();
        std::fs::write(dir.path().join("slow-late"), "7").unwrap();
        let (_binary, connection) = managed_fixture(&serial, &dir);
        let started = Instant::now();
        let error = connection
            .call(
                "work.runs.managed.activate",
                serde_json::json!({"id": "late"}),
            )
            .expect_err("the advertised deadline should have ended the call");
        assert!(matches!(error, HarnessError::Timeout(_)), "{error:?}");
        assert!(
            started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_millis(6_800)),
            "waited on the table, not the advertisement: {:?}",
            started.elapsed()
        );
        connection.shutdown();
    }

    /// Against a Manvi that advertises nothing the table still applies, and the
    /// same slow call completes inside it.
    #[cfg(unix)]
    #[test]
    fn without_an_advertisement_the_table_still_applies() {
        let serial = test_serial();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("slow-late"), "1").unwrap();
        let (_binary, connection) = managed_fixture(&serial, &dir);
        connection
            .call(
                "work.runs.managed.activate",
                serde_json::json!({"id": "late"}),
            )
            .expect("the table allows 15 s");
        connection.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn a_timeout_still_recycles_a_child_that_hosts_nothing() {
        let serial = test_serial();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("slow-wedge"), "5").unwrap();
        let (_binary, connection) = managed_fixture(&serial, &dir);
        connection
            .call(
                "work.runs.managed.activate",
                serde_json::json!({"id": "idle"}),
            )
            .unwrap();
        let error = connection
            .call_within(
                "work.runs.managed.activate",
                serde_json::json!({"id": "wedge"}),
                Budget::Fixed(Duration::from_millis(300)),
            )
            .unwrap_err();
        assert!(matches!(error, HarnessError::Timeout(_)));
        assert_eq!(connection.child_pid(), None, "a wedged child was kept");
        connection.shutdown();
    }

    /// A child that dies mid-call fails every call waiting on it at once and
    /// promptly, never leaving one to run out its own (here three minute)
    /// deadline; the connection is dropped so the next call starts afresh.
    #[cfg(unix)]
    #[test]
    fn a_child_that_dies_mid_call_fails_every_waiting_call_promptly() {
        let serial = test_serial();
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("slow-slow"), "30").unwrap();
        let (_binary, connection) = managed_fixture(&serial, &dir);
        let connection = std::sync::Arc::new(connection);
        connection
            .call(
                "work.runs.managed.activate",
                serde_json::json!({"id": "live"}),
            )
            .unwrap();
        let waiting = {
            let connection = connection.clone();
            thread::spawn(move || {
                connection.call(
                    "work.runs.managed.prepare",
                    serde_json::json!({"id": "slow"}),
                )
            })
        };
        thread::sleep(Duration::from_millis(300));
        let started = Instant::now();
        let crashed = connection.call("work.runs.managed.stop", serde_json::json!({"id": "crash"}));
        assert!(
            matches!(crashed, Err(HarnessError::Unavailable(_))),
            "{crashed:?}"
        );
        let waited = waiting.join().unwrap();
        assert!(
            matches!(waited, Err(HarnessError::Unavailable(_))),
            "{waited:?}"
        );
        assert!(
            started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(5)),
            "waiting calls outlived their dead child: {:?}",
            started.elapsed()
        );
        assert_eq!(connection.child_pid(), None);
        connection.shutdown();
    }

    #[test]
    fn managed_prepare_is_given_longer_than_claudes_handshake() {
        assert!(op_deadline("work.runs.managed.prepare") > Duration::from_secs(30));
        assert!(op_deadline("work.runs.managed.stop") > DEFAULT_CALL_TIMEOUT);
        assert_eq!(
            op_deadline("work.enhancements.configuration"),
            DEFAULT_CALL_TIMEOUT
        );
    }

    #[test]
    fn broken_manvi_bin_override_is_named_not_silent_absent() {
        let serial = test_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove("WAYLODE_MANVI_BIN")
            .set("GITPULSE_MANVI_BIN", "/no/such/manvi-override");
        let msg = resolve_binary_absence();
        assert!(
            msg.contains("GITPULSE_MANVI_BIN") && msg.contains("not a file"),
            "{msg}"
        );
        assert!(
            !msg.contains("PATH"),
            "must not look like a PATH miss: {msg}"
        );
    }

    /// The "not installed" message must name every directory the lookup
    /// actually searched. Derived on both sides from
    /// `external_tool_fallback_dirs`, so adding a search directory without
    /// telling the user about it fails here instead of shipping a message
    /// that points at the wrong place.
    #[test]
    fn not_installed_message_names_every_searched_directory() {
        let msg = not_installed_message();
        let dirs = crate::engine::process::external_tool_fallback_dirs();
        assert!(
            !dirs.is_empty(),
            "an empty search list would make this assertion vacuous"
        );
        for dir in &dirs {
            assert!(
                msg.contains(&dir.display().to_string()),
                "message must name searched dir {}: {msg}",
                dir.display()
            );
        }
        // The two locations that are not directories still have to be named,
        // or the message describes only part of the lookup.
        assert!(msg.contains("PATH"), "{msg}");
        assert!(msg.contains("GITPULSE_MANVI_BIN"), "{msg}");
    }

    /// Reentrancy is load-bearing, not a convenience: [`call_policy`] takes
    /// this guard on every test-build call, so a test that holds it across an
    /// install-then-request sequence acquires it twice on one thread. Without
    /// reentrancy that is a hard deadlock, and the suite would hang rather
    /// than fail.
    #[test]
    fn the_sidecar_test_guard_is_reentrant_on_one_thread() {
        let outer = test_serial();
        let middle = test_serial();
        let inner = test_serial();
        // Reaching here at all is the assertion: a non-reentrant lock would
        // never have returned from the second call.
        drop(inner);
        drop(middle);
        drop(outer);

        // And the lock is genuinely free again afterwards, from another
        // thread — a depth counter that failed to unwind would strand it.
        let taken = std::thread::spawn(|| {
            let _guard = test_serial();
            true
        })
        .join()
        .expect("a released guard must be retakeable");
        assert!(taken);
    }

    /// The other half: a different thread must actually be excluded, or the
    /// serialization is decorative and a fake sidecar still leaks across tests.
    #[test]
    fn the_sidecar_test_guard_excludes_other_threads() {
        let held = test_serial();
        let me = thread::current().id();
        let (tx, rx) = mpsc::channel();
        let contender = thread::spawn(move || {
            let _guard = test_serial();
            let _ = tx.send(());
        });

        assert!(
            rx.recv_timeout(crate::test_support::coverage_relaxed(
                Duration::from_millis(300)
            ))
            .is_err(),
            "a second thread must not acquire the guard while it is held"
        );
        drop(held);

        // What [`SidecarTestGuard::drop`] is actually for, asserted rather than
        // inferred from how soon the next thread gets in: ownership is cleared
        // while the mutex is still held, so nobody can observe a stale owner.
        // Whoever holds this now, it is no longer this thread.
        assert_ne!(
            slot_test_owner().map(|(thread, _)| thread),
            Some(me),
            "a released guard left this thread recorded as the owner — the next \
             thread in would read that as a re-entry and run unserialized"
        );

        // Liveness, which no number can bound honestly: every other sidecar
        // test takes this same lock, one of them holds it for a whole `manvi`
        // handshake, and `std::sync::Mutex` makes no fairness promise about who
        // is admitted next. The budget below is a hang guard — it turns a guard
        // that is never released into a failure instead of a suite that never
        // ends — and is deliberately far past any real wait, because it is not
        // measuring anything. The assertion above is what proves the release.
        rx.recv_timeout(crate::test_support::coverage_relaxed(Duration::from_secs(
            120,
        )))
        .expect("releasing the guard must let a waiting thread in");
        contender.join().expect("contender thread");
    }

    /// The override is process-global, so a test that fails while holding one
    /// used to hand every later test a path to a `TempDir` that unwinding had
    /// already deleted — and those tests then failed with `could not start
    /// …/profile-sidecar: No such file or directory`, in modules that never
    /// touch the sidecar. Nineteen failures across seven modules came from one
    /// slow test this way, each looking like an independent flake because each
    /// passed when run alone.
    ///
    /// Asserted here because the damage never shows up where it is caused.
    #[test]
    fn a_failing_test_cannot_leave_its_fake_binary_installed() {
        let serial = test_serial();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _binary = bind_test_binary(&serial, "/nonexistent/gitpulse-test/leaked-manvi");
            assert!(
                test_binary_override().is_some(),
                "the fixture must install an override before it fails"
            );
            panic!("simulated failure while holding the binary override");
        }));
        assert!(outcome.is_err(), "the fixture must actually have failed");
        assert_eq!(
            test_binary_override(),
            None,
            "the override outlived the test that installed it; every later test \
             reaching the harness gate would try to spawn a path that is gone"
        );
    }

    /// Regression (one policy timeout kills the gate): a single timed-out
    /// verdict used to drop the sidecar and arm the 30s respawn backoff, so
    /// every mutation in that window proceeded unchecked. `call_policy` must
    /// retry once on a FRESH connection and surface that attempt's verdict
    /// with no backoff left armed.
    #[cfg(unix)]
    #[test]
    fn policy_verdict_retries_once_on_a_fresh_connection() {
        let _serial = test_serial();

        let dir = tempfile::tempdir().expect("tempdir for fake-manvi");
        let count_file = dir.path().join("connections");
        let script_path = dir.path().join("fake-manvi");
        std::fs::write(
            &script_path,
            FAKE_MANVI_SH.replace("@COUNT_FILE@", &count_file.display().to_string()),
        )
        .expect("write fake-manvi script");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))
            .expect("make fake-manvi executable");

        // What the wedged connection blocks on. It must exist before the first
        // connection reaches it, or that connection would fail instead of
        // stalling and the retry would be provoked by the wrong fault.
        let wedge = dir.path().join("wedge.fifo");
        let wedge_c = std::ffi::CString::new(wedge.as_os_str().as_encoded_bytes())
            .expect("fifo path without NUL");
        // SAFETY: a NUL-terminated path this test owns, in a directory it just
        // created. 0o600 is the mode; no descriptor is created or retained here.
        assert_eq!(
            unsafe { libc::mkfifo(wedge_c.as_ptr(), 0o600) },
            0,
            "mkfifo {}: {}",
            wedge.display(),
            std::io::Error::last_os_error()
        );

        // Carries the guard the test already holds; the binding cannot outlive it,
        // and re-acquiring it would deadlock on unwind because `SLOT_TEST_LOCK`
        // is a plain, non-reentrant `std::sync::Mutex`.
        let _binary = bind_test_binary(&_serial, script_path.to_string_lossy());

        // Tests share the process-wide slot: an earlier test may have left a
        // live sidecar (spawned from the real manvi) sitting in it, which
        // would let this test's first attempt skip spawning entirely and
        // answer from that inherited child. Reset so both attempts provably
        // go through the overridden binary.
        super::reset();
        // Ordinals are counted from here, so "the wedged one was first" is a
        // statement about this call and not about whatever ran earlier in the
        // process.
        std::fs::write(&count_file, "0\n").expect("seed connection count");

        let started = Instant::now();
        let verdict = super::call_policy::<RawDecision>(
            OP_POLICY_CHECK_COMMAND,
            serde_json::json!({ "command": "true", "root": dir.path() }),
            crate::test_support::coverage_relaxed(Duration::from_millis(400)),
        );
        let elapsed = started.elapsed();

        let decision = verdict.expect("the fresh second connection must answer the verdict");
        assert_eq!(decision.action, "allow");
        assert!(
            elapsed < crate::test_support::coverage_relaxed(Duration::from_secs(10)),
            "retry exceeded any sane bound: {elapsed:?}"
        );

        // The first connection reached its wedge, so the fault the retry
        // answered really was a stall and not a crash or a bad handshake.
        let stalled = std::fs::read_to_string(dir.path().join("stalled_ordinal"))
            .expect("the first connection must reach the wedge");
        assert_eq!(stalled.trim(), "1");

        // The verdict names the connection that served it. This is the whole
        // assertion: the answer came from a *fresh* connection, and the wedged
        // one contributed nothing.
        let served: u32 = decision
            .rule
            .strip_prefix("stub-")
            .unwrap_or_else(|| panic!("verdict must come from the stub, got {:?}", decision.rule))
            .parse()
            .expect("stub ordinal");
        assert!(
            served >= 2,
            "the verdict must land on a connection after the stalled first, got {served}"
        );

        // Still wedged. Nothing opened the FIFO's write end, so the stall the
        // retry was provoked by outlasted the verdict rather than racing it.
        assert!(
            !dir.path().join("stall_released").exists(),
            "the stalled connection was released before the verdict was observed"
        );

        // Success must leave no respawn backoff armed: the next mutation gets
        // a checked verdict, not an unchecked one.
        let guard = slot().lock().expect("inspect slot after retry");
        assert!(
            guard.backoff_until.is_none(),
            "a successful retry must not leave respawn backoff armed"
        );
    }

    /// A `manvi serve` that dies at every start is spawned once per 30 s
    /// backoff, not twice per gated action: a call made while the backoff holds
    /// replays its error instead of clearing it and spawning again.
    #[cfg(unix)]
    #[test]
    fn a_policy_call_inside_the_respawn_backoff_does_not_respawn() {
        let _serial = test_serial();
        let dir = tempfile::tempdir().expect("tempdir for the crashing manvi");
        let spawns = dir.path().join("spawns");
        let script = dir.path().join("crashing-manvi");
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho x >> '{}'\nexit 1\n", spawns.display()),
        )
        .expect("write crashing manvi");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("make it executable");
        let _binary = bind_test_binary(&_serial, script.to_string_lossy());
        super::reset();
        let count = || {
            std::fs::read_to_string(&spawns)
                .map(|text| text.lines().count())
                .unwrap_or(0)
        };
        let ask = || {
            super::call_policy::<RawDecision>(
                OP_POLICY_CHECK_COMMAND,
                serde_json::json!({ "command": "true", "root": dir.path() }),
                Duration::from_secs(5),
            )
        };

        assert!(
            ask().is_err(),
            "a sidecar that cannot start gives no verdict"
        );
        let after_first = count();
        assert!(
            (1..=2).contains(&after_first),
            "the first call spawns, and may retry once: {after_first}"
        );
        assert!(in_respawn_backoff(), "the failure arms the backoff");

        for _ in 0..3 {
            assert!(ask().is_err());
        }
        assert_eq!(
            count(),
            after_first,
            "calls inside the backoff must not spawn again"
        );
        assert!(in_respawn_backoff(), "and must not clear it");
        super::reset();
    }

    /// Only transport faults are worth a fresh connection; refusals are real
    /// answers, and Busy / NotInstalled cannot improve by respawning.
    #[test]
    fn only_transport_faults_are_retried_for_policy_verdicts() {
        assert!(retriable_transport_fault(&HarnessError::Timeout(
            "t".into()
        )));
        assert!(retriable_transport_fault(&HarnessError::Unavailable(
            "u".into()
        )));
        assert!(retriable_transport_fault(&HarnessError::Protocol(
            "p".into()
        )));
        assert!(!retriable_transport_fault(&HarnessError::Refused(
            WireError {
                code: "E_BLOCKED".into(),
                message: "no".into(),
                retryable: false,
            }
        )));
        assert!(!retriable_transport_fault(&HarnessError::Busy(
            "held".into()
        )));
        assert!(!retriable_transport_fault(&HarnessError::NotInstalled(
            "gone".into()
        )));
    }

    // ---- adversarial review of the shutdown carve-out (adv-l2) ----

    /// Resident set of this test process in KiB, from `ps`.
    #[cfg(unix)]
    fn own_rss_kib() -> u64 {
        use crate::procguard::LockedSpawn;
        let out = Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output_locked()
            .expect("ps");
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .expect("rss")
    }

    /// True once the pump has exited (its sender dropped), draining what it
    /// queued on the way.
    #[cfg(unix)]
    fn pump_exits(sidecar: &Sidecar) -> bool {
        let deadline =
            Instant::now() + crate::test_support::coverage_relaxed(Duration::from_secs(10));
        loop {
            match relock(&sidecar.inbox.rx).try_recv() {
                Err(mpsc::TryRecvError::Disconnected) => return true,
                _ => {
                    if Instant::now() >= deadline {
                        return false;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    #[cfg(unix)]
    fn graceful(script: &str, grace_ms: u64) -> Sidecar {
        let mut sidecar = scripted_sidecar(script, WRITE_DEADLINE);
        sidecar.shutdown_grace =
            crate::test_support::coverage_relaxed(Duration::from_millis(grace_ms));
        sidecar
    }

    /// Attack 1: a child that floods stdout forever after stdin EOF is still
    /// killed within the grace plus slack, the pump exits, memory stays flat.
    #[cfg(unix)]
    #[test]
    fn adv_endless_flood_after_eof_is_killed_in_grace_with_bounded_memory() {
        let sidecar = graceful(&format!("cat > /dev/null; yes '{}'", "x".repeat(99)), 600);
        let before = own_rss_kib();
        let started = Instant::now();
        sidecar.terminate();
        let took = started.elapsed();
        let after = own_rss_kib();
        let status = status_when_it_exits(sidecar.child());
        assert_eq!(status.signal(), Some(9), "{status:?}");
        assert!(
            took < sidecar.shutdown_grace
                + crate::test_support::coverage_relaxed(Duration::from_secs(3)),
            "terminate took {took:?}"
        );
        assert!(pump_exits(&sidecar), "pump never exited");
        assert!(
            after.saturating_sub(before) < 256 * 1024,
            "rss grew {} KiB",
            after.saturating_sub(before)
        );
    }

    /// Attack 1b: an oversized frame during shutdown still ends in a kill, and
    /// so does one that follows a flood of ordinary lines.
    #[cfg(unix)]
    #[test]
    fn adv_oversized_frame_during_shutdown_still_kills() {
        for script in [
            "cat > /dev/null; head -c 8388608 /dev/zero | tr '\\0' x; exec sleep 30".to_string(),
            format!(
                "cat > /dev/null; yes '{}' | head -n 50; head -c 8388608 /dev/zero | tr '\\0' x; exec sleep 30",
                "x".repeat(99)
            ),
        ] {
            let sidecar = graceful(&script, 600);
            let started = Instant::now();
            sidecar.terminate();
            let took = started.elapsed();
            let status = status_when_it_exits(sidecar.child());
            assert_eq!(status.signal(), Some(9), "{status:?}");
            assert!(
                took < sidecar.shutdown_grace
                    + crate::test_support::coverage_relaxed(Duration::from_secs(3)),
                "terminate took {took:?}"
            );
            assert!(pump_exits(&sidecar), "pump never exited");
        }
    }

    /// Attack 2 (deterministic emulation): the pump has already hit `Full` and
    /// sits in `force_kill` behind the child lock when shutdown begins. The lock
    /// is held across a shutdown-shaped grace by the test thread. Nothing may
    /// hang: the pump must exit once the lock frees.
    #[cfg(unix)]
    #[test]
    fn adv_pump_queued_in_force_kill_before_flag_does_not_hang() {
        let script = format!(
            "yes '{}' | head -n 12; cat > /dev/null; yes '{}' | head -n 20000; exit 0",
            "x".repeat(99),
            "y".repeat(99)
        );
        let sidecar = graceful(&script, 600);
        let held = relock(sidecar.child());
        thread::sleep(crate::test_support::coverage_relaxed(
            Duration::from_millis(300),
        ));
        sidecar.shutting_down.store(true, Ordering::Release);
        drop(relock(&sidecar.stdin).take());
        thread::sleep(sidecar.shutdown_grace);
        drop(held);
        let status = status_when_it_exits(sidecar.child());
        assert!(pump_exits(&sidecar), "pump hung behind the child lock");
        assert_eq!(
            status.code(),
            Some(0),
            "the honest child was killed: {status:?}"
        );
    }

    /// A busy child lock must not turn a real flood into a free pass: the pump
    /// drops frames while the lock is held, and kills on the first overflow
    /// after it frees. The bound asserted is the lock's release plus scaled
    /// slack.
    #[cfg(unix)]
    #[test]
    fn a_flood_that_met_a_busy_lock_is_killed_once_it_frees() {
        let sidecar = scripted_sidecar(&format!("yes '{}'", "x".repeat(99)), WRITE_DEADLINE);
        let held = relock(sidecar.child());
        thread::sleep(Duration::from_millis(300));
        assert!(
            !sidecar.shutting_down.load(Ordering::Acquire),
            "not a shutdown"
        );
        let freed = Instant::now();
        drop(held);
        let status = status_when_it_exits(sidecar.child());
        assert_eq!(status.signal(), Some(9), "{status:?}");
        assert!(
            freed.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(3)),
            "kill took {:?} after the lock freed",
            freed.elapsed()
        );
    }

    /// Attack 2 (stress): shutdown at a spread of moments against a child that
    /// chatters continuously. Every terminate must return in bounded time and
    /// every pump must exit.
    #[cfg(unix)]
    #[test]
    fn adv_terminate_at_random_moments_against_a_chatty_child_never_hangs() {
        for step in 0..16u64 {
            let sidecar = graceful("while :; do echo chatter; sleep 0.001; done", 300);
            thread::sleep(Duration::from_millis(step * 2));
            let started = Instant::now();
            sidecar.terminate();
            let took = started.elapsed();
            assert!(
                took < sidecar.shutdown_grace
                    + crate::test_support::coverage_relaxed(Duration::from_secs(3)),
                "step {step}: terminate took {took:?}"
            );
            assert!(pump_exits(&sidecar), "step {step}: pump never exited");
            let status = status_when_it_exits(sidecar.child());
            assert_eq!(status.signal(), Some(9), "step {step}: {status:?}");
        }
    }

    /// Attack 3: the flag belongs to one sidecar. Terminating A must not make
    /// B drop a normal-operation flood instead of killing it, and terminate is
    /// idempotent.
    #[cfg(unix)]
    #[test]
    fn adv_flag_is_per_sidecar_and_a_fresh_one_still_kills_a_flood() {
        let a = graceful("cat > /dev/null; exit 0", 600);
        a.terminate();
        a.terminate();
        assert!(a.shutting_down.load(Ordering::Acquire));
        let script = format!(
            "i=0; while [ $i -lt {} ]; do printf 'noise-%s\\n' \"$i\"; i=$((i + 1)); done; exec sleep 30",
            MAX_QUEUED_STDOUT_FRAMES + 1
        );
        let b = scripted_sidecar(&script, WRITE_DEADLINE);
        assert!(!b.shutting_down.load(Ordering::Acquire));
        let status = status_when_it_exits(b.child());
        assert_eq!(status.signal(), Some(9), "{status:?}");
    }

    /// Attack 4: a call waiting for an answer while terminate runs against a
    /// child that floods after EOF. It must come back with an error, not hang.
    #[cfg(unix)]
    #[test]
    fn adv_in_flight_call_returns_an_error_when_terminate_runs() {
        let script = format!("read line; cat > /dev/null; yes '{}'", "x".repeat(99));
        let sidecar = Arc::new(graceful(&script, 600));
        let caller = {
            let sidecar = sidecar.clone();
            thread::spawn(move || {
                let started = Instant::now();
                let outcome = sidecar.call(
                    "policy.check",
                    None,
                    crate::test_support::coverage_relaxed(Duration::from_secs(20)),
                );
                (outcome, started.elapsed())
            })
        };
        thread::sleep(Duration::from_millis(200));
        sidecar.terminate();
        let (outcome, took) = caller.join().expect("caller");
        assert!(outcome.is_err(), "answered?! {outcome:?}");
        assert!(
            took < crate::test_support::coverage_relaxed(Duration::from_secs(8)),
            "call hung {took:?}"
        );
    }

    /// Attack 4b: the call's own deadline is shorter than the shutdown grace.
    /// Reports how late the call is delivered its Timeout/Unavailable.
    #[cfg(unix)]
    #[test]
    fn adv_in_flight_call_honours_its_deadline_while_terminate_holds_the_lock() {
        let sidecar = Arc::new(graceful("read line; exec sleep 30", 1500));
        let caller = {
            let sidecar = sidecar.clone();
            thread::spawn(move || {
                let started = Instant::now();
                let outcome = sidecar.call("policy.check", None, Duration::from_millis(300));
                (outcome, started.elapsed())
            })
        };
        thread::sleep(Duration::from_millis(100));
        sidecar.terminate();
        let (outcome, took) = caller.join().expect("caller");
        assert!(outcome.is_err());
        assert!(
            took < Duration::from_millis(300)
                + crate::test_support::coverage_relaxed(Duration::from_millis(500)),
            "a 300ms call outlived terminate's lock for {took:?}"
        );
    }

    /// Attack 5: stdout closed and stderr flooding forever, with the EOF reap
    /// and an explicit terminate racing for the child lock.
    #[cfg(unix)]
    #[test]
    fn adv_eof_reap_and_terminate_race_over_a_stderr_flood() {
        let sidecar = Arc::new(graceful(
            &format!("exec >&-; yes '{}' >&2", "x".repeat(99)),
            600,
        ));
        thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        sidecar.terminate();
        let took = started.elapsed();
        let status = status_when_it_exits(sidecar.child());
        assert_eq!(status.signal(), Some(9), "{status:?}");
        assert!(
            took < sidecar.shutdown_grace
                + crate::test_support::coverage_relaxed(Duration::from_secs(3)),
            "terminate took {took:?}"
        );
        assert!(pump_exits(&sidecar));
        assert!(relock(&sidecar.stderr).len() <= STDERR_TAIL_LINES);
    }
}

#[cfg(test)]
mod bounded_reader_tests {
    use super::read_bounded_line;
    use std::io::{Cursor, Read, Result};

    /// Wraps a cursor to yield one byte per fill_buf so chunk-boundary
    /// handling is exercised on every possible split point.
    struct OneByteAtATime<'a>(&'a [u8]);
    impl<'a> Read for OneByteAtATime<'a> {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
            if self.0.is_empty() || buf.is_empty() {
                return Ok(0);
            }
            buf[0] = self.0[0];
            self.0 = &self.0[1..];
            Ok(1)
        }
    }
    impl<'a> std::io::BufRead for OneByteAtATime<'a> {
        fn fill_buf(&mut self) -> Result<&[u8]> {
            if self.0.is_empty() {
                Ok(&[])
            } else {
                Ok(&self.0[..1])
            }
        }
        fn consume(&mut self, n: usize) {
            self.0 = &self.0[n.min(self.0.len())..];
        }
    }

    fn lines_of(data: &[u8], max: usize) -> Vec<String> {
        let mut cur = Cursor::new(data.to_vec());
        let mut out = Vec::new();
        while let Ok(Some(l)) = read_bounded_line(&mut cur, max) {
            out.push(l);
        }
        out
    }

    #[test]
    fn reads_simple_framed_lines() {
        assert_eq!(lines_of(b"a\nbb\nccc\n", 64), vec!["a", "bb", "ccc"]);
    }

    #[test]
    fn handles_missing_final_newline_and_blank_lines() {
        assert_eq!(lines_of(b"x\n\ny", 64), vec!["x", "", "y"]);
        assert_eq!(lines_of(b"", 64), Vec::<String>::new());
    }

    fn first_error(data: &[u8], max: usize) -> std::io::Error {
        let mut cur = Cursor::new(data.to_vec());
        loop {
            match read_bounded_line(&mut cur, max) {
                Ok(Some(_)) => continue,
                Ok(None) => panic!("expected a fault before end of stream"),
                Err(e) => return e,
            }
        }
    }

    /// Regression (audit F6): an oversized frame used to be swallowed as a
    /// quiet EOF, indistinguishable from a clean child exit. It must be an
    /// explicit fault naming the cap — and the 10 MiB flood must never be
    /// buffered whole against a 1 KiB cap.
    #[test]
    fn oversized_frame_is_a_fault_that_names_the_cap() {
        let mut flood = vec![b'x'; 10 * 1024 * 1024];
        flood.push(b'\n');
        let err = first_error(&flood, 1024);
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        let msg = err.to_string();
        assert!(msg.contains("cap") && msg.contains("1024"), "got: {msg}");
    }

    #[test]
    fn frames_at_exact_cap_pass_one_over_fails() {
        let exact = format!("{}\n", "e".repeat(16));
        assert_eq!(lines_of(exact.as_bytes(), 17), vec!["e".repeat(16)]);
        let over = format!("{}\n", "o".repeat(17));
        let err = first_error(over.as_bytes(), 17);
        assert!(err.to_string().contains("cap"), "got: {err}");
    }

    #[test]
    fn byte_split_boundaries_match_cursor_results() {
        let data: Vec<u8> = b"alpha\nbe\ta\nlonger line here\ntail".to_vec();
        let fast = lines_of(&data, 1024);
        let slow = {
            let mut r = OneByteAtATime(&data);
            let mut out = Vec::new();
            while let Ok(Some(l)) = read_bounded_line(&mut r, 1024) {
                out.push(l);
            }
            out
        };
        assert_eq!(fast, slow);
    }
}

#[cfg(test)]
mod scratch_dir_tests {
    use super::create_scratch_under;
    use std::path::PathBuf;

    /// An isolated root so tests never race the real temp dir or each other.
    fn root(tag: &str) -> PathBuf {
        let r = std::env::temp_dir().join(format!(
            "gitpulse-scratch-test-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&r);
        std::fs::create_dir_all(&r).expect("test root");
        r
    }

    #[test]
    fn creates_distinct_dirs_with_private_mode() {
        let root = root("unique");
        let a = create_scratch_under(&root, "alpha").expect("first");
        let b = create_scratch_under(&root, "beta").expect("second");
        assert_ne!(a, b, "per-boot names must not collide");
        assert!(a.is_dir());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&a)
                .expect("scratch dir exists")
                .permissions()
                .mode();
            assert_eq!(
                mode & 0o777,
                0o700,
                "scratch dir must be 0700, got {mode:o}"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_pre_planted_symlink_at_the_target_path() {
        let root = root("symlink");
        let planted = root.join("gitpulse-harness-planted");
        std::os::unix::fs::symlink("/etc", &planted).expect("plant symlink");
        let err = create_scratch_under(&root, "planted").expect_err("symlink must be refused");
        assert!(
            err.contains("refusing") && err.contains("symlink"),
            "refusal must be explicit, got: {err}"
        );
        // Fail closed also means fail clean: the planted entry is untouched.
        assert!(std::fs::symlink_metadata(&planted)
            .expect("entry survives")
            .file_type()
            .is_symlink());
        let _ = std::fs::remove_file(&planted);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fails_closed_when_target_already_exists() {
        let root = root("exists");
        create_scratch_under(&root, "dup").expect("first creation");
        assert!(
            create_scratch_under(&root, "dup").is_err(),
            "an existing entry must never be adopted"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(all(test, unix))]
mod scratch_lifecycle_tests {
    use super::*;

    /// A fake `manvi serve` that answers every request and exits when its
    /// stdin closes, so ending it costs no shutdown grace.
    const FAKE_ANSWERING_SH: &str = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/^{"id":"\([0-9]*\)".*/\1/p')
  case "$line" in
    *'"op":"hello"'*) printf '{"id":"%s","ok":true,"result":{"protocol":1,"ops":["hello"],"posture":"host"}}\n' "$id" ;;
    *) printf '{"id":"%s","ok":true,"result":{}}\n' "$id" ;;
  esac
done
"#;

    struct Fixture {
        _bin_dir: tempfile::TempDir,
        root: tempfile::TempDir,
        _binary: TestBinaryBinding,
        _scratch: TestScratchRoot,
    }

    fn fixture(serial: &SidecarTestGuard) -> Fixture {
        use std::os::unix::fs::PermissionsExt;
        let bin_dir = tempfile::TempDir::new().unwrap();
        let root = tempfile::TempDir::new().unwrap();
        let binary = bin_dir.path().join("answering-sidecar");
        std::fs::write(&binary, FAKE_ANSWERING_SH).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let bound = bind_test_binary(serial, binary.to_str().unwrap());
        let scratch = bind_test_scratch_root(serial, root.path());
        Fixture {
            _bin_dir: bin_dir,
            root,
            _binary: bound,
            _scratch: scratch,
        }
    }

    fn harness_dirs(root: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(root)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("gitpulse-harness-"))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_terminated_and_dropped_sidecar_leaves_no_state_directory() {
        let serial = test_serial();
        let fixture = fixture(&serial);
        let sidecar = spawn().expect("spawn the fake");
        assert_eq!(harness_dirs(fixture.root.path()).len(), 1);
        sidecar.terminate();
        drop(sidecar);
        assert_eq!(harness_dirs(fixture.root.path()), Vec::<String>::new());
    }

    #[test]
    fn a_hundred_one_shot_shared_judgements_leave_no_net_new_directories() {
        let serial = test_serial();
        let fixture = fixture(&serial);
        for round in 0..100 {
            let verdict: Value = call_policy_on(
                Lane::Shared,
                "policy.check.command",
                serde_json::json!({"command": "ls"}),
                Duration::from_secs(10),
            )
            .unwrap_or_else(|e| panic!("judgement {round}: {e:?}"));
            assert!(verdict.is_object());
            assert_eq!(
                harness_dirs(fixture.root.path()).len(),
                1,
                "judgement {round}: the live sidecar has exactly one directory"
            );
            // One hook process ends here: its exit calls this, because a
            // process that leaves through `process::exit` runs no destructor.
            shutdown_for_hook_exit();
        }
        assert_eq!(harness_dirs(fixture.root.path()), Vec::<String>::new());
    }

    /// The hook lane's own sidecar is ended by the same exit call.
    #[test]
    fn a_hook_lane_sidecar_is_removed_by_the_exit_call_too() {
        let serial = test_serial();
        let fixture = fixture(&serial);
        let verdict: Value = call_policy_on(
            Lane::Hook,
            "policy.check.command",
            serde_json::json!({"command": "ls"}),
            Duration::from_secs(10),
        )
        .expect("judgement");
        assert!(verdict.is_object());
        assert_eq!(harness_dirs(fixture.root.path()).len(), 1);
        let started = Instant::now();
        shutdown_for_hook_exit();
        let took = started.elapsed();
        assert_eq!(harness_dirs(fixture.root.path()), Vec::<String>::new());
        // The zero-grace kill and reap of a live child is bounded too: the
        // host's budget for the hook leaves no room for a grace.
        let limit = crate::test_support::coverage_relaxed(Duration::from_millis(500));
        assert!(took < limit, "ending a live child took {took:?}");
    }

    /// A call that holds the slot when the hook exits must not hold the exit:
    /// the host enforces the hook's budget and kills a hook past it, losing the
    /// decision it already printed. The slot is tried once, never waited for.
    #[test]
    fn the_hook_exit_does_not_wait_for_a_busy_slot() {
        let serial = test_serial();
        let _fixture = fixture(&serial);
        let held = slot().lock().unwrap();
        let started = Instant::now();
        shutdown_for_hook_exit();
        let took = started.elapsed();
        drop(held);
        assert!(
            took < Duration::from_millis(300),
            "the hook exit waited {took:?} for a busy slot"
        );
    }

    #[test]
    fn the_first_spawn_on_a_root_sweeps_a_dead_owners_directory_and_keeps_a_live_one() {
        let serial = test_serial();
        let fixture = fixture(&serial);
        let stale = fixture
            .root
            .path()
            .join("gitpulse-harness-4000001-0123456789abcdef");
        std::fs::create_dir(&stale).unwrap();
        let live = fixture.root.path().join(format!(
            "gitpulse-harness-{}-0123456789abcdef",
            std::process::id()
        ));
        std::fs::create_dir(&live).unwrap();

        let sidecar = spawn().expect("spawn the fake");

        assert!(
            !stale.exists(),
            "the dead owner's directory survived the sweep"
        );
        assert!(live.is_dir(), "a live owner's directory was swept");
        sidecar.terminate();
        drop(sidecar);
        assert!(live.is_dir());
    }
}

#[cfg(all(test, unix))]
#[path = "sidecar_attack_tests.rs"]
mod sidecar_attack_tests;

#[cfg(all(test, unix))]
#[path = "hosted_flow_tests.rs"]
mod hosted_flow_tests;
