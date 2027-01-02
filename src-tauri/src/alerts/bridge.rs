// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The local socket an agent hook reports through.
//!
//! Reading the PTY tells GitPulse *that* a session wants attention. It cannot
//! tell it *why*, because the conventions that carry a bell carry nothing else.
//! Claude Code, by contrast, fires a `Notification` hook whose matcher already
//! names the reason — `permission_prompt`, `idle_prompt`, `agent_completed` —
//! and a hook is a separate process with no way to write to the terminal it
//! was spawned under. So it needs a door.
//!
//! ## What this widens, precisely
//!
//! A `SOCK_STREAM` endpoint in GitPulse's own config directory, present only
//! while the app is running and only while the user has the bridge enabled.
//!
//! **The full set of effects a connected peer can cause.** The peer is the same
//! user (below), and a report is one of [`EVENTS`], so what it can do is:
//!
//! 1. raise a notification banner, whose heading GitPulse writes, whose body is
//!    stripped of control, format (bidi, zero-width, tag) and private-use
//!    characters by [`super::text`] and truncated, and whose activation focuses
//!    a GitPulse tab;
//! 2. set or clear what a session *stands asking for* (the pane's attention
//!    state and the tray's count), and take down that session's banner;
//! 3. advance that session's order stamp, which makes a report with an older
//!    stamp `stale`, and end its entry (`session_ended`);
//! 4. for a report from outside any terminal, create a `hook-<agent>-<place>`
//!    entry, `place` being a name the peer chooses;
//! 5. spend the global banner rate limit and the notification queue's hook
//!    reserve.
//!
//! Effects 1 to 3 apply only to a session the live terminal registry holds
//! ([`super::Host::knows`]); a report for any other terminal key is refused as
//! `unknown_session` and leaves nothing behind (no entry, no order stamp, no
//! twin memory). Effect 4 is bounded by one shared token bucket for the whole
//! class and goes first when tracking is full, so it cannot push a terminal
//! session out. A session's reports are also held to a token bucket
//! ([`super::limits`]); past it a report is refused as `rate_limited`. Both
//! refusals are counted as `bridge_rejected`. It cannot open a file, run a
//! command, or read anything back.
//!
//! **Security-impact statement (owner decision 6, 2026-10-24: approved as
//! hardening).** Who may connect is unchanged: same uid, socket `0600` in a
//! `0700` directory, peer credentials checked. Nobody gains access, and no
//! code path that accepted a report before accepts one it did not. The change
//! only narrows what a connected same-uid peer can do: it can no longer
//! invent sessions, create tracking entries for them, evict real sessions'
//! standing, or raise banners for them, and it cannot report faster than a
//! session can. A peer that knows a live session's id (`term-{pid}-{hex}`, in
//! that process's environment, readable by the same user) can still report
//! for that session within the rate limit, which is the declared boundary.
//!
//! Every defence is here because the peer is not authenticated by anything
//! stronger than being the same user:
//!
//! * The directory is created `0700` and refused if any ancestor is a symlink;
//!   the socket itself is made `0600` inside it, without touching the
//!   process-wide umask (`crate::local_socket`).
//! * Every connection's peer credentials are read and refused unless the uid
//!   matches this process's. On a Unix where neither `getpeereid` nor
//!   `SO_PEERCRED` is available the socket is **not bound at all** — a check
//!   that cannot run must not be reported as a check that passed.
//! * Reads are bounded in bytes and in wall-clock time: one deadline for the
//!   whole connection, shorter than the hook's own budget, and what a
//!   connection had sent when it ran out is dropped, never applied late. Each
//!   connection is read by its own worker, so a peer that says nothing holds
//!   that worker and never the accept loop; at most 100 are open at once and
//!   the next is answered `{"ok":false,"reason":"at_capacity"}` and closed
//!   unread. Every field is validated against a closed vocabulary before it
//!   reaches the hub, where the global rate limit applies to it as well.
//! * The reply is the truth about the report: `{"ok":true}` only when the
//!   notification worker took it. A refusal says why, from the closed set in
//!   [`Reason`], so a full queue or a report older than one already applied is
//!   never acknowledged as delivered.
//! * An `accept` that fails for want of descriptors or memory is waited out
//!   with a growing delay and the socket is left alone. A listener that fails
//!   outright is rebound a bounded number of times; past that the bridge
//!   reports that it is not listening and why.
//!
//! ## The protocol
//!
//! One report per connection, JSON, at most [`MAX_REPORT_BYTES`] serialized;
//! the peer half-closes and reads one line back.
//!
//! * **Report, v1.** `v` (must be [`PROTOCOL_VERSION`]) and `event` (a name in
//!   [`EVENTS`]) are required. Optional: `agent`, `session`, `cwd`, `message`,
//!   `subject`, `subagent`, `agent_id`, `fully_idle`, `provider_session_id`,
//!   and `seq`. Unrecognized non-argv fields are ignored, which lets benign
//!   fields be added without a new version; argv-like fields (`argv`,
//!   `resume_argv`, `resume_args`, `args`, `command`, `cmd`, etc.) are refused
//!   explicitly as `forbidden_argv_field` (hooks may report validated ids,
//!   never argv).
//! * **`agent_id`** names which subagent a report came from. It travels beside
//!   the `subagent` boolean, which stays for a bridge or hook that predates it,
//!   and is held to [`valid_key`]'s alphabet and length: one that is present
//!   and not a conforming string refuses the report as `malformed_field`,
//!   never dropped to a report that merely does not say.
//! * **`seq`** is the order stamp: the hook reads [`order_stamp_ns`] at process
//!   entry, before it reads stdin, so reports from one session are ordered by
//!   when their hooks began and not by which connection happened to be accepted
//!   or read first. A report without `seq` is ordered by its accept stamp, as
//!   before; see [`order_for`] for why the two compare and for the cap. A report
//!   older than one already applied for its session is refused as `stale`
//!   on the wire (nothing was applied), which the hook treats as delivered and
//!   superseded, not as a failure.
//! * **Reply.** `{"ok":true}` if the notification worker took the report, with
//!   nothing else in it. Otherwise `{"ok":false,"reason":"<token>"}`, the token
//!   one of [`Reason`]'s closed set (never text the peer sent), plus `"max_v"`
//!   (the newest version this bridge speaks) when the refusal is
//!   `unsupported_version`. A peer that reads only `ok` is unaffected; a hook
//!   that reads `reason` from an older bridge that sends none must say the
//!   reason is missing, not guess at one.
//! * **Message size.** A hook clips `message` against the *serialized* size, so
//!   a message full of control characters (six bytes each once escaped) is
//!   delivered clipped, not refused for size.
//!
//! On Windows the socket is not offered. The hook path there is a documented
//! gap rather than a silently missing feature.

mod reason;

#[cfg(unix)]
use super::Offer;
use super::{Notice, Origin};
pub use reason::Reason;
#[cfg(unix)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(unix)]
use std::sync::Arc;
use std::sync::{Mutex, OnceLock};

/// The file name inside GitPulse's config directory.
pub const SOCKET_NAME: &str = "agent-notify.sock";

/// The environment variable a launched agent's hooks read to find the socket.
pub const SOCKET_ENV: &str = "WAYLODE_NOTIFY_SOCKET";
/// Legacy environment variable for [`SOCKET_ENV`].
pub const LEGACY_SOCKET_ENV: &str = "GITPULSE_NOTIFY_SOCKET";

/// The environment variable that tells a hook which Waylode PTY it is under.
pub const SESSION_ENV: &str = "WAYLODE_SESSION_ID";
/// Legacy environment variable for [`SESSION_ENV`].
pub const LEGACY_SESSION_ENV: &str = "GITPULSE_SESSION_ID";

/// Largest report accepted from one connection.
pub const MAX_REPORT_BYTES: usize = 8 * 1024;

/// Wall-clock ceiling on one connection, from accept to the last byte read.
///
/// Under the hook's own `NOTIFY_BUDGET` (`hooks::NOTIFY_BUDGET`), which a test
/// checks: a connection still being read after the hook gave up serves nobody,
/// and its bytes would otherwise arrive as a report the hook already reported
/// as failed.
///
/// Only the Unix accept loop reads this. On Windows the socket is not offered,
/// and a constant with no caller fails `clippy -D warnings` there.
#[cfg(unix)]
const CONNECTION_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1200);

/// Connections open at once, being read or waiting to be. The next one is
/// refused at the door. A hook is one short exchange, so a hundred at a time is
/// far above any real load and far below what could exhaust descriptors or
/// threads.
#[cfg(unix)]
const MAX_OPEN_CONNECTIONS: usize = 100;

/// Consecutive fatal `accept` errors the loop answers by binding a fresh
/// listener before it gives up and reports why.
#[cfg(unix)]
const ACCEPT_REBIND_LIMIT: u32 = 3;

/// How long the accept loop waits after its first transient `accept` error:
/// doubling per consecutive error up to the maximum, reset by a connection.
#[cfg(unix)]
const ACCEPT_BACKOFF_FIRST: std::time::Duration = std::time::Duration::from_millis(10);

#[cfg(unix)]
const ACCEPT_BACKOFF_MAX: std::time::Duration = std::time::Duration::from_secs(1);

/// A backoff is slept in slices this long, so a retired loop leaves promptly.
#[cfg(unix)]
const ACCEPT_BACKOFF_SLICE: std::time::Duration = std::time::Duration::from_millis(20);

/// The wall-clock ceiling a connection is given, a test's override included.
#[cfg(unix)]
fn connection_budget() -> std::time::Duration {
    #[cfg(test)]
    if let Some(over) = tests::budget_override() {
        return over;
    }
    CONNECTION_TIMEOUT
}

#[derive(Debug, Clone, Default)]
pub struct BridgeStatus {
    pub listening: bool,
    pub path: Option<String>,
    pub error: Option<String>,
}

struct State {
    listening: AtomicBool,
    /// Bumped to retire a running accept loop. A loop whose generation is no
    /// longer current unlinks its socket and exits.
    generation: AtomicU64,
    path: Mutex<Option<String>>,
    error: Mutex<Option<String>>,
    /// Held for the whole of `start` and of `stop`. Without it a `stop` that
    /// lands between `start`'s generation bump and its `listening` store leaves
    /// the flag set and a socket file behind with no loop to serve it, and a
    /// retired loop no longer repairs that (it clears `listening` only while
    /// current).
    control: Mutex<()>,
    /// The current accept loop's wake pipe. Written by whoever retires the
    /// loop, so a loop that waits with no timeout still looks at `generation`.
    #[cfg(unix)]
    wake: Mutex<Option<Arc<crate::local_socket::Wake>>>,
    /// `(generation, times that generation's accept loop came out of its
    /// wait)`, for whatever reason. A loop adds to it only while its own
    /// generation is the one recorded, so a retired predecessor still draining
    /// its exit wake cannot count against its successor. An idle bridge should
    /// not move this. Test-only: the loop pays nothing for it in production.
    #[cfg(all(unix, test))]
    accept_wakes: Mutex<(u64, u64)>,
    /// Accept loops that have started and not yet finished their exit work.
    #[cfg(unix)]
    live_loops: AtomicUsize,
    /// Connections accepted and not yet finished, across generations.
    #[cfg(unix)]
    open_connections: AtomicUsize,
}

fn state() -> &'static State {
    static STATE: OnceLock<State> = OnceLock::new();
    STATE.get_or_init(|| State {
        listening: AtomicBool::new(false),
        generation: AtomicU64::new(0),
        path: Mutex::new(None),
        error: Mutex::new(None),
        control: Mutex::new(()),
        #[cfg(unix)]
        wake: Mutex::new(None),
        #[cfg(all(unix, test))]
        accept_wakes: Mutex::new((0, 0)),
        #[cfg(unix)]
        live_loops: AtomicUsize::new(0),
        #[cfg(unix)]
        open_connections: AtomicUsize::new(0),
    })
}

pub fn status() -> BridgeStatus {
    let state = state();
    BridgeStatus {
        listening: state.listening.load(Ordering::SeqCst),
        path: state.path.lock().ok().and_then(|p| p.clone()),
        error: state.error.lock().ok().and_then(|e| e.clone()),
    }
}

fn set_error(message: Option<String>) {
    if let Ok(mut slot) = state().error.lock() {
        *slot = message;
    }
}

/// The socket path this build would use, whether or not it is bound.
pub fn socket_path() -> Option<std::path::PathBuf> {
    crate::path_layout::runtime_socket_path(SOCKET_NAME)
}

/// Brings the listener into line with the user's setting.
///
/// Called at startup and again whenever the preference changes, so turning the
/// bridge off actually removes the endpoint rather than leaving it bound and
/// ignoring what arrives.
pub fn apply(enabled: bool) {
    apply_at(enabled, socket_path());
}

/// [`apply`] against a named path, so the accept loop can be driven end to end
/// in a test without a real configuration directory.
pub(crate) fn apply_at(enabled: bool, path: Option<std::path::PathBuf>) {
    if !enabled {
        stop();
        return;
    }
    start(path);
}

fn stop() {
    let state = state();
    let _control = state
        .control
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    stop_locked(state);
}

/// `stop` for a caller already holding `State::control`.
fn stop_locked(state: &State) {
    state.generation.fetch_add(1, Ordering::SeqCst);
    #[cfg(unix)]
    wake_retired_loop(state);
    state.listening.store(false, Ordering::SeqCst);
    // Remove the path we actually bound, which is not always the one
    // `socket_path` names today: a test binds elsewhere, and a configuration
    // directory can move under a running app.
    let bound = state.path.lock().ok().and_then(|mut slot| slot.take());
    set_error(None);
    #[cfg(unix)]
    if let Some(path) = bound {
        let _ = std::fs::remove_file(path);
    }
    #[cfg(not(unix))]
    let _ = bound;
}

/// Tells the loop a generation bump just retired to look at it. Called after
/// the bump, so the loop that wakes sees a generation that is no longer its
/// own; a byte written before it starts waiting is still there when it does.
#[cfg(unix)]
fn wake_retired_loop(state: &State) {
    let wake = state.wake.lock().ok().and_then(|mut slot| slot.take());
    if let Some(wake) = wake {
        wake.notify();
    }
}

#[cfg(not(unix))]
fn start(_path: Option<std::path::PathBuf>) {
    state().listening.store(false, Ordering::SeqCst);
    set_error(Some(
        "Agent hook reports need a Unix socket, which this platform does not offer.".into(),
    ));
}

#[cfg(unix)]
fn start(path: Option<std::path::PathBuf>) {
    let state = state();
    let _control = state
        .control
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.listening.load(Ordering::SeqCst) {
        return;
    }
    let generation = state.generation.fetch_add(1, Ordering::SeqCst) + 1;
    #[cfg(test)]
    {
        *state
            .accept_wakes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = (generation, 0);
    }
    wake_retired_loop(state);
    // Before the socket, so a listener is never bound that cannot be told to
    // stop. There is no polling fallback: the cost of one would be paid by
    // every idle second of the app, so a failure is shown instead.
    let wake = match crate::local_socket::Wake::new() {
        Ok(wake) => Arc::new(wake),
        Err(error) => {
            state.listening.store(false, Ordering::SeqCst);
            set_error(Some(format!(
                "Hook bridge could not create its wake pipe: {error}"
            )));
            return;
        }
    };
    let listener = match bind(path) {
        Ok((listener, path)) => {
            if let Ok(mut slot) = state.path.lock() {
                *slot = Some(path.display().to_string());
            }
            set_error(None);
            listener
        }
        Err(error) => {
            state.listening.store(false, Ordering::SeqCst);
            set_error(Some(error));
            return;
        }
    };
    state.listening.store(true, Ordering::SeqCst);
    if let Ok(mut slot) = state.wake.lock() {
        *slot = Some(wake.clone());
    }
    let spawned =
        crate::supervisor::spawn_once("gitpulse-alert-bridge", "alert bridge", move || {
            accept_loop(listener, generation, &wake)
        });
    if let Err(error) = spawned {
        state.listening.store(false, Ordering::SeqCst);
        stop_locked(state);
        set_error(Some(format!("Hook bridge could not start: {error}")));
    }
}

/// The one hardened bind every GitPulse socket shares; see `local_socket`.
#[cfg(unix)]
fn bind(
    path: Option<std::path::PathBuf>,
) -> Result<(std::os::unix::net::UnixListener, std::path::PathBuf), String> {
    let path = path.ok_or("Application config directory unavailable")?;
    let listener = crate::local_socket::bind_private(&path, "notification socket")?;
    Ok((listener, path))
}

/// Counts one return from the wait against `generation`, if it is still the
/// generation being counted.
#[cfg(all(unix, test))]
fn count_wake(state: &State, generation: u64) {
    tests::hold_after_wait();
    let mut counted = state
        .accept_wakes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if counted.0 == generation {
        counted.1 += 1;
    }
}

/// One `accept`. The accepted descriptor is made close-on-exec only after
/// `accept` returns; the inheritance lock keeps a concurrent spawn from copying
/// it in between. Non-blocking, so the lock covers one syscall. A test can
/// queue errors for it to return first.
#[cfg(unix)]
fn accept_next(
    listener: &std::os::unix::net::UnixListener,
) -> std::io::Result<(
    std::os::unix::net::UnixStream,
    std::os::unix::net::SocketAddr,
)> {
    #[cfg(test)]
    if let Some(error) = tests::injected_accept_error() {
        return Err(error);
    }
    crate::procguard::with_inheritance_lock(|| listener.accept())
}

/// The order stamp: nanoseconds on `CLOCK_MONOTONIC`.
///
/// One system-wide clock, so a stamp taken in the hook process and one taken
/// here compare. The bridge takes it when it accepts a connection, before the
/// connection is handed to a worker, and the hub drops a report older than the
/// newest already seen for its session. A hook that stamps its own report at
/// entry with this same function (the planned `seq` field) is ordered by when
/// it ran rather than when its connection happened to be accepted.
///
/// `pub` rather than `pub(crate)` because `gitpulse-hook` is a separate crate.
#[cfg(unix)]
pub fn order_stamp_ns() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid, writable `timespec` for the call's duration.
    let read = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    if read != 0 {
        return 0;
    }
    u64::try_from(now.tv_sec)
        .unwrap_or(0)
        .saturating_mul(1_000_000_000)
        .saturating_add(u64::try_from(now.tv_nsec).unwrap_or(0))
}

/// The error text an accept loop has put in the status, so that it takes down
/// that text and never another's: a bridge error from elsewhere (a failed
/// start, a message from the user's own action) outlives a backoff, and a loop
/// that has been retired writes nothing at all.
#[cfg(unix)]
struct LoopNote {
    state: &'static State,
    generation: u64,
    text: Option<String>,
}

#[cfg(unix)]
impl LoopNote {
    fn new(state: &'static State, generation: u64) -> Self {
        Self {
            state,
            generation,
            text: None,
        }
    }

    /// Shows `text`. With `overwrite` false it yields to an error already
    /// there. The generation is checked under the status lock, which `stop`
    /// takes after it bumps the generation, so a retired loop cannot write
    /// after `stop` has cleared the slot.
    fn set(&mut self, text: String, overwrite: bool) {
        let Ok(mut slot) = self.state.error.lock() else {
            return;
        };
        if self.state.generation.load(Ordering::SeqCst) != self.generation {
            return;
        }
        if !overwrite && slot.is_some() {
            return;
        }
        *slot = Some(text.clone());
        self.text = Some(text);
    }

    /// Takes down this loop's own text, if it is still what the status shows.
    fn clear(&mut self) {
        let Some(text) = self.text.take() else { return };
        let Ok(mut slot) = self.state.error.lock() else {
            return;
        };
        if self.state.generation.load(Ordering::SeqCst) == self.generation
            && slot.as_deref() == Some(text.as_str())
        {
            *slot = None;
        }
    }

    /// Leaves the text in the status for good: the loop is ending with it.
    fn keep(&mut self) {
        self.text = None;
    }
}

/// What an `accept` error asks of the loop.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AcceptFault {
    /// Nothing went wrong: no connection was ready, or a signal interrupted.
    Retry,
    /// The system is short of something that comes back (descriptors, memory,
    /// buffers) or the peer left before it was accepted. The listener and its
    /// socket file are fine; wait a growing moment and ask again.
    Transient,
    /// The listener itself is not usable. Bind a fresh one.
    Fatal,
}

#[cfg(unix)]
fn classify_accept_error(error: &std::io::Error) -> AcceptFault {
    use std::io::ErrorKind;
    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) {
        return AcceptFault::Retry;
    }
    match error.raw_os_error() {
        Some(libc::EMFILE | libc::ENFILE | libc::ENOMEM | libc::ENOBUFS | libc::ECONNABORTED) => {
            AcceptFault::Transient
        }
        Some(libc::EINTR | libc::EAGAIN) => AcceptFault::Retry,
        _ => AcceptFault::Fatal,
    }
}

/// The delay before the `attempt`th consecutive retry (counting from zero):
/// [`ACCEPT_BACKOFF_FIRST`], doubling, never past [`ACCEPT_BACKOFF_MAX`].
#[cfg(unix)]
fn accept_backoff(attempt: u32) -> std::time::Duration {
    let delay = ACCEPT_BACKOFF_FIRST
        .saturating_mul(1u32 << attempt.min(16))
        .min(ACCEPT_BACKOFF_MAX);
    #[cfg(test)]
    let delay = delay.max(tests::backoff_floor());
    delay
}

/// Sleeps `delay` in short slices, so retiring the loop is noticed within one
/// slice rather than after the whole backoff. False once `generation` is no
/// longer current.
#[cfg(unix)]
fn back_off(state: &State, generation: u64, delay: std::time::Duration) -> bool {
    let until = std::time::Instant::now() + delay;
    loop {
        if state.generation.load(Ordering::SeqCst) != generation {
            return false;
        }
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(ACCEPT_BACKOFF_SLICE));
    }
}

/// A fresh listener on the path the old one held. Under `State::control`, so a
/// `stop` that retires this loop either finishes before the check, and nothing
/// is bound, or after the bind, and unlinks it. `Ok(None)` means retired.
#[cfg(unix)]
fn rebind(
    state: &State,
    generation: u64,
    path: &std::path::Path,
) -> Result<Option<std::os::unix::net::UnixListener>, String> {
    let _control = state
        .control
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.generation.load(Ordering::SeqCst) != generation {
        return Ok(None);
    }
    crate::local_socket::bind_private(path, "notification socket").map(Some)
}

/// One of the [`MAX_OPEN_CONNECTIONS`]. Released when the connection's worker
/// ends, or is never started, or panics.
#[cfg(unix)]
struct Slot(&'static State);

#[cfg(unix)]
impl Slot {
    fn acquire(state: &'static State) -> Option<Slot> {
        let mut open = state.open_connections.load(Ordering::SeqCst);
        loop {
            if open >= MAX_OPEN_CONNECTIONS {
                return None;
            }
            match state.open_connections.compare_exchange_weak(
                open,
                open + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return Some(Slot(state)),
                Err(now) => open = now,
            }
        }
    }
}

#[cfg(unix)]
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.open_connections.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Hands one accepted, uid-checked connection to its own worker, so a peer that
/// says nothing holds a worker for its deadline and never the accept loop. At
/// the cap the connection is answered and closed here without being read.
#[cfg(unix)]
fn serve(state: &'static State, stream: std::os::unix::net::UnixStream, stamp: u64) {
    use std::io::Write;
    let Some(slot) = Slot::acquire(state) else {
        super::count_bridge_rejection();
        // A fresh socket's buffer is empty, so these few bytes cannot block;
        // non-blocking makes that a guarantee rather than an argument.
        let _ = stream.set_nonblocking(true);
        if let Some(reply) = Outcome::Refused(Reason::AtCapacity).reply() {
            let _ = (&stream).write_all(reply.as_bytes());
        }
        return;
    };
    let budget = connection_budget();
    let spawned = crate::supervisor::spawn_one_of_many(
        "gitpulse-alert-conn",
        "alert bridge connection",
        move || {
            let _slot = slot;
            let outcome = handle_into(stream, budget, &mut |notice, seq| {
                note_hook_prompt(&notice);
                super::offer_stamped(notice, order_for(seq, stamp))
            });
            if let Outcome::Refused(reason) = outcome {
                log::debug!(target: "alerts", "hook report refused: {}", reason.message());
            }
        },
    );
    if let Err(error) = spawned {
        // The closure went with the error: the slot is released and the peer
        // sees the connection close.
        super::count_bridge_rejection();
        log::warn!(target: "alerts", "hook bridge could not start a connection worker: {error}");
    }
}

#[cfg(unix)]
fn accept_loop(
    mut listener: std::os::unix::net::UnixListener,
    generation: u64,
    wake: &crate::local_socket::Wake,
) {
    use std::os::unix::io::AsRawFd;
    let state = state();
    state.live_loops.fetch_add(1, Ordering::SeqCst);
    // Counts the loop out only after its exit work, the unlink included.
    let _running = std::mem::DropGuard::new(state, |state| {
        state.live_loops.fetch_sub(1, Ordering::SeqCst);
    });
    // SAFETY: `getuid` reads this process's real user id and cannot fail.
    let own = unsafe { libc::getuid() };
    let path = listener
        .local_addr()
        .ok()
        .and_then(|addr| addr.as_pathname().map(std::path::Path::to_path_buf));
    // Consecutive failures of each kind, each reset by a connection accepted.
    let mut transient = 0u32;
    let mut fatal = 0u32;
    let mut note = LoopNote::new(state, generation);
    loop {
        if state.generation.load(Ordering::SeqCst) != generation {
            break;
        }
        // No timeout: nothing here needs to run unless a connection arrives or
        // `stop`/`start` retires this generation and writes to the wake pipe.
        let ready =
            crate::local_socket::wait_readable_or_woken(listener.as_raw_fd(), wake.reader_fd());
        #[cfg(test)]
        count_wake(state, generation);
        if ready.woken {
            wake.drain();
        }
        if !ready.listener {
            continue;
        }
        match accept_next(&listener) {
            Ok((stream, _)) => {
                // Before anything that can take time: this is the order the
                // reports arrived in, whichever worker finishes first.
                let stamp = order_stamp_ns();
                transient = 0;
                fatal = 0;
                if crate::local_socket::peer_uid(&stream) != Some(own) {
                    super::count_bridge_rejection();
                    continue;
                }
                serve(state, stream, stamp);
            }
            Err(error) => match classify_accept_error(&error) {
                AcceptFault::Retry => {}
                AcceptFault::Transient => {
                    // The listener is untouched and so is its socket file: a
                    // short supply of descriptors is not a reason to go dark.
                    note.set(
                        format!("Hook bridge is backing off after an accept error: {error}"),
                        false,
                    );
                    let kept_on = back_off(state, generation, accept_backoff(transient));
                    transient = transient.saturating_add(1);
                    note.clear();
                    if !kept_on {
                        break;
                    }
                }
                AcceptFault::Fatal => {
                    fatal += 1;
                    if fatal > ACCEPT_REBIND_LIMIT {
                        note.set(
                            format!(
                                "Hook bridge stopped accepting after {ACCEPT_REBIND_LIMIT} rebinds: {error}"
                            ),
                            true,
                        );
                        note.keep();
                        break;
                    }
                    // The listener is not trusted from here, so say so for as
                    // long as it takes to replace it.
                    note.set(
                        format!("Hook bridge is rebinding after an accept error: {error}"),
                        true,
                    );
                    if !back_off(state, generation, accept_backoff(fatal - 1)) {
                        break;
                    }
                    let rebound = match path.as_deref() {
                        Some(path) => rebind(state, generation, path),
                        None => Err("the listener has no path to rebind".into()),
                    };
                    match rebound {
                        Ok(Some(fresh)) => {
                            listener = fresh;
                            note.clear();
                        }
                        Ok(None) => break,
                        Err(cause) => note.set(
                            format!(
                                "Hook bridge could not rebind after an accept error ({error}): {cause}"
                            ),
                            true,
                        ),
                    }
                }
            },
        }
    }
    // Only if this loop is still the current one. `listening` and the error
    // now belong to the successor of a loop a restart retired, and a loop that
    // exits promptly would otherwise switch the new listener off.
    let current = state.generation.load(Ordering::SeqCst) == generation;
    if current {
        state
            .listening
            .compare_exchange(true, false, Ordering::SeqCst, Ordering::SeqCst)
            .ok();
    }
    let bound = listener
        .local_addr()
        .ok()
        .and_then(|addr| addr.as_pathname().map(std::path::Path::to_path_buf));
    drop(listener);
    // A loop retired by a restart must not delete the socket its successor has
    // already bound.
    if state.generation.load(Ordering::SeqCst) == generation {
        if let Some(path) = bound {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// How one connection ended. The single value a handler returns, so what is
/// said back to the peer and what is counted both follow from one place.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// The report parsed and the hub took it.
    Accepted,
    /// The report was not taken, and why. The peer is told.
    Refused(Reason),
    /// The deadline passed before the peer finished. Whatever it had sent is
    /// dropped: a half-read report is never applied, and never applied late.
    TimedOut,
}

#[cfg(unix)]
impl Outcome {
    /// What the peer is told, one line. `{"ok":true}` for an accepted report,
    /// exactly as before; a refusal adds `reason` (a [`Reason`] token) and, for
    /// a version this bridge does not speak, `max_v`, the newest it does. Both
    /// are additions: a peer that reads only `ok` sees what it always saw.
    /// `None` when there is nobody to tell.
    fn reply(self) -> Option<String> {
        match self {
            Outcome::Accepted => Some("{\"ok\":true}\n".to_owned()),
            Outcome::Refused(Reason::UnsupportedVersion) => Some(format!(
                "{{\"ok\":false,\"reason\":\"{}\",\"max_v\":{PROTOCOL_VERSION}}}\n",
                Reason::UnsupportedVersion.token()
            )),
            Outcome::Refused(reason) => Some(format!(
                "{{\"ok\":false,\"reason\":\"{}\"}}\n",
                reason.token()
            )),
            Outcome::TimedOut => None,
        }
    }
}

/// What the hub's answer to an offered report means for the connection.
#[cfg(unix)]
fn outcome_of(offer: Offer) -> Outcome {
    match offer {
        Offer::Accepted | Offer::Coalesced => Outcome::Accepted,
        Offer::Stale => Outcome::Refused(Reason::Stale),
        Offer::QueueFull => Outcome::Refused(Reason::QueueFull),
        Offer::NotRunning => Outcome::Refused(Reason::NotRunning),
        Offer::UnknownSession => Outcome::Refused(Reason::UnknownSession),
        Offer::RateLimited => Outcome::Refused(Reason::RateLimited),
    }
}

/// [`handle_into`] with the real ceiling and the real hub.
#[cfg(all(unix, test))]
fn handle(stream: std::os::unix::net::UnixStream) -> Outcome {
    handle_into(stream, CONNECTION_TIMEOUT, &mut |notice, _| {
        super::try_offer(notice)
    })
}

/// Reads one connection to the end, under one deadline, and answers it. The
/// budget and the destination of an accepted report are named so the deadline
/// and the "never applied late" rule can be driven in a test.
#[cfg(unix)]
fn handle_into(
    stream: std::os::unix::net::UnixStream,
    budget: std::time::Duration,
    deliver: &mut dyn FnMut(Notice, Option<u64>) -> Offer,
) -> Outcome {
    use crate::deadline::DeadlineStream;
    use std::io::{Read, Write};
    let _ = stream.set_nonblocking(false);
    // One deadline for the whole exchange, not a timeout per read: a peer that
    // keeps a byte in flight inside each read timeout would otherwise hold
    // this connection for as long as it likes.
    let mut stream = DeadlineStream::new(stream, std::time::Instant::now() + budget);
    let mut bytes = Vec::new();
    let read = (&mut stream)
        .take(MAX_REPORT_BYTES as u64 + 1)
        .read_to_end(&mut bytes);
    let outcome = match read {
        Ok(_) if bytes.len() > MAX_REPORT_BYTES => Outcome::Refused(Reason::Oversized),
        Ok(_) => match parse_report_stamped(&bytes) {
            Ok((notice, seq)) => outcome_of(deliver(notice, seq)),
            Err(reason) => Outcome::Refused(reason),
        },
        // `bytes` may hold part of a report. It is dropped with this frame.
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => Outcome::TimedOut,
        Err(_) => Outcome::Refused(Reason::Unreadable),
    };
    if outcome != Outcome::Accepted {
        super::count_bridge_rejection();
    }
    if let Some(reply) = outcome.reply() {
        let _ = stream.write_all(reply.as_bytes());
        let _ = stream.flush();
    }
    outcome
}

/// What an event asks of the user. The renderer's `ATTENTION_EVENTS` maps each
/// one to its own kind, and `sessionActivity.test.ts` reads this table to fail
/// if the two ever disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// The agent is blocked on the user: a permission, a question, input.
    Ask,
    /// The agent stopped because something failed.
    Error,
    /// The agent finished and is waiting to be read.
    Finished,
    /// Whatever the session was asking for has been answered.
    Clear,
}

/// How urgently an event asks for the user's attention.
///
/// Orthogonal to [`Need`] so existing wire consumers and contract tests that
/// map `Need` stay intact while the backend and UI can separate genuinely
/// blocking human prompts from passive reminders and completion notices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    /// Blocks forward progress until the user responds (permission, elicitation, input).
    Blocking,
    /// Execution failed and stopped on an error.
    Error,
    /// Passive notification (turn finished, work completed, idle reminder).
    Informational,
    /// Resolves or clears a prior request (prompt submitted, tool finished, exited).
    Clear,
}

impl Urgency {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Blocking => "blocking",
            Self::Error => "error",
            Self::Informational => "informational",
            Self::Clear => "clear",
        }
    }
}

/// What GitPulse does with an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The host chose to notify: a banner, subject to policy, and a state.
    Banner,
    /// A state the board shows at once, never a banner by itself. The host
    /// decides when a moment is worth interrupting someone for, and these
    /// events fire before (or instead of) that decision.
    State,
    /// Ends whatever stands, if it is what this event answers.
    Resolve,
}

/// One event an agent hook may report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    /// Spelled as the plugin manifest passes it.
    pub name: &'static str,
    /// How GitPulse words it.
    pub phrase: &'static str,
    pub need: Need,
    pub role: Role,
    pub urgency: Urgency,
}

/// Events an agent hook may report, and how GitPulse words each one.
///
/// A closed vocabulary rather than free text: the reason is GitPulse's
/// sentence, and a peer that could choose it could write a banner that looks
/// like it came from somewhere else.
///
/// The banner events are Claude Code's `Notification` matchers, spelled exactly
/// as the host spells them, because the plugin manifest routes one hook entry
/// per matcher and `hooks::tests` fails if the two lists stop matching. `error`
/// is `StopFailure`, which has its own matchers for *why* the API call failed
/// and is registered without one: a turn that ended on an error is worth the
/// same single sentence whichever error it was.
///
/// The rest come from lifecycle hooks and exist because a `Notification` says
/// when to interrupt, not what the session is doing. `permission_prompt` fires
/// about six seconds after the dialog appears; `PermissionRequest` fires as it
/// appears and names the tool. And nothing in `Notification` ever says the
/// question was answered — without `UserPromptSubmit`, `PostToolUse` and
/// `SessionEnd`, an agent approved from anywhere but its own GitPulse tab kept
/// "needs your permission" until someone typed into that tab.
pub const EVENTS: &[Event] = &[
    Event {
        name: "permission_prompt",
        phrase: "needs your permission",
        need: Need::Ask,
        role: Role::Banner,
        urgency: Urgency::Blocking,
    },
    Event {
        name: "idle_prompt",
        phrase: "is waiting for you",
        need: Need::Ask,
        role: Role::Banner,
        urgency: Urgency::Informational,
    },
    Event {
        name: "agent_needs_input",
        phrase: "needs your input",
        need: Need::Ask,
        role: Role::Banner,
        urgency: Urgency::Blocking,
    },
    Event {
        name: "agent_completed",
        phrase: "finished its work",
        need: Need::Finished,
        role: Role::Banner,
        urgency: Urgency::Informational,
    },
    Event {
        name: "elicitation_dialog",
        phrase: "is asking a question",
        need: Need::Ask,
        role: Role::Banner,
        urgency: Urgency::Blocking,
    },
    Event {
        name: "elicitation_url_dialog",
        phrase: "is asking you to open a link",
        need: Need::Ask,
        role: Role::Banner,
        urgency: Urgency::Blocking,
    },
    Event {
        name: "error",
        phrase: "stopped on an error",
        need: Need::Error,
        role: Role::Banner,
        urgency: Urgency::Error,
    },
    // `PermissionRequest`. Also fires when another hook is about to approve
    // the call itself, which is why it is never a banner: the `Notification`
    // that follows six seconds later, only if the dialog is still up, is.
    Event {
        name: "permission_request",
        phrase: "needs your permission",
        need: Need::Ask,
        role: Role::State,
        urgency: Urgency::Blocking,
    },
    // `Stop`: the turn ended. `idle_prompt` follows a minute later if nobody
    // answers, and that one may interrupt.
    Event {
        name: "turn_finished",
        phrase: "finished its turn",
        need: Need::Finished,
        role: Role::State,
        urgency: Urgency::Informational,
    },
    // Codex's `Interrupt`: the user stopped the turn, and no `Stop` follows.
    // Claude Code has no such hook. It answers no question and shows nothing:
    // only the terminal and the run timeline need to know.
    Event {
        name: "turn_interrupted",
        phrase: "was interrupted",
        need: Need::Clear,
        role: Role::Resolve,
        urgency: Urgency::Clear,
    },
    // `UserPromptSubmit`: the user answered, from wherever they answered.
    Event {
        name: "prompt_submitted",
        phrase: "is working again",
        need: Need::Clear,
        role: Role::Resolve,
        urgency: Urgency::Clear,
    },
    // `PostToolUse` / `PostToolUseFailure`: a tool ran, so the call it names
    // is no longer waiting for approval.
    Event {
        name: "tool_finished",
        phrase: "is working again",
        need: Need::Clear,
        role: Role::Resolve,
        urgency: Urgency::Clear,
    },
    // `SessionStart` (startup, resume, clear): the session before this one is
    // over, and the hooks that will report this one's permissions run.
    Event {
        name: "session_start",
        phrase: "started a session",
        need: Need::Clear,
        role: Role::Resolve,
        urgency: Urgency::Clear,
    },
    // `SessionEnd`, or the PTY's process exiting: nobody can answer a
    // question from a session that is gone.
    Event {
        name: "session_ended",
        phrase: "ended its session",
        need: Need::Clear,
        role: Role::Resolve,
        urgency: Urgency::Clear,
    },
];

/// The event named `name`, if it is one.
pub fn event(name: &str) -> Option<&'static Event> {
    EVENTS.iter().find(|event| event.name == name)
}

/// The longest tool-call fingerprint a report may carry.
pub const MAX_SUBJECT_CHARS: usize = 32;

fn valid_subject(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_SUBJECT_CHARS
        && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Agent identities a report may claim, and their display names.
pub const AGENTS: &[(&str, &str)] = &[
    ("claude", "Claude Code"),
    ("codex", "Codex"),
    ("manvi", "Manvi"),
    ("grok", "Grok"),
    ("agy", "Antigravity"),
    ("cursor", "Cursor"),
];

/// Told about a hook report that opens or closes a wait on the person: a
/// `permission_prompt` (the agent is parked on a dialog) or a resolving event
/// (a tool finished, a prompt was submitted, the session ended). The terminal
/// layer registers one, so `wait` and `read` know a hooked agent is waiting
/// as they know it of one whose dialog was read off its screen.
type PromptObserver = Box<dyn Fn(&Notice) + Send + Sync>;

static PROMPT_OBSERVER: std::sync::OnceLock<PromptObserver> = std::sync::OnceLock::new();

/// Registers the one observer of hook prompts and resolutions. A second
/// registration is ignored: there is one terminal registry per app.
pub(crate) fn observe_hook_prompts(observer: impl Fn(&Notice) + Send + Sync + 'static) {
    let _ = PROMPT_OBSERVER.set(Box::new(observer));
}

#[cfg(unix)]
fn note_hook_prompt(notice: &Notice) {
    // Forward all closed-vocabulary lifecycle events (`permission_prompt`,
    // `permission_request`, `agent_needs_input`, `elicitation_dialog`,
    // `turn_finished`, `idle_prompt`, `agent_completed`, `error`, and
    // `Role::Resolve`) so terminal orchestration sees real-time turn state
    // transitions alongside permission dialogs.
    let known = notice.event.and_then(event).is_some();
    if known {
        if let Some(observer) = PROMPT_OBSERVER.get() {
            observer(notice);
        }
    }
}

/// The channel of a notice an agent's hook reported.
pub(crate) const HOOK_CHANNEL: &str = "hook";

/// The channel of a notice read off a terminal screen (see [`screen_prompt_notice`]).
pub(crate) const SCREEN_CHANNEL: &str = "screen";

/// A notice about a dialog an agent is showing in its terminal, read off the
/// screen because that agent has no hook for it (agy asks permission in its
/// own UI). Built like a hook report (`permission_prompt` while it is open,
/// `prompt_submitted` once answered) so the hub stands, expires and resolves
/// it exactly as it does one an agent reported.
pub(crate) fn screen_prompt_notice(
    key: &str,
    label: &str,
    place: Option<String>,
    event: &'static str,
    detail: Option<String>,
) -> Notice {
    Notice {
        key: key.to_owned(),
        origin: Origin::Hook,
        label: label.to_owned(),
        place,
        event: Some(event),
        detail,
        is_agent: true,
        channel: SCREEN_CHANNEL,
        subject: None,
        subagent: false,
        agent_id: None,
        fully_idle: None,
        provider_session_id: None,
    }
}

pub(crate) fn valid_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The protocol version this bridge speaks, and the newest it will accept. A
/// refusal for any other `v` carries it back as `max_v`.
pub const PROTOCOL_VERSION: u64 = 1;

/// Turns one report into a notice, or refuses it.
///
/// The refusal is a plain string, the [`Reason::message`] of what went wrong.
/// The socket does not use this: it calls [`parse_report_stamped`], which keeps
/// the typed [`Reason`] so the reply can carry it.
pub fn parse_report(bytes: &[u8]) -> Result<Notice, &'static str> {
    parse_report_stamped(bytes)
        .map(|(notice, _)| notice)
        .map_err(Reason::message)
}

/// The stamp a report is ordered by: its own `seq` when it carries one, else
/// the stamp taken when its connection was accepted.
///
/// The two are comparable because both are [`order_stamp_ns`], one reading of
/// the one system-wide monotonic clock, the hook's taken at process entry and
/// the bridge's at accept. A `seq` is capped at the accept stamp: the hook took
/// its reading before it connected, so a larger one is a report claiming to be
/// from the future, and honouring it would let any peer of this user raise a
/// session's high-water mark past everything that follows and have the real
/// reports dropped as stale.
#[cfg(unix)]
pub fn order_for(seq: Option<u64>, accepted: u64) -> u64 {
    seq.map_or(accepted, |seq| seq.min(accepted))
}

fn is_forbidden_argv_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("argv")
        || matches!(
            lower.as_str(),
            "args" | "resume_args" | "resume_command" | "resume_cmd" | "command" | "cmd"
        )
}

fn contains_forbidden_argv_field(root: &serde_json::Map<String, serde_json::Value>) -> bool {
    let mut stack: Vec<&serde_json::Map<String, serde_json::Value>> = vec![root];
    while let Some(map) = stack.pop() {
        for (key, value) in map {
            if is_forbidden_argv_key(key) {
                return true;
            }
            if let Some(child) = value.as_object() {
                stack.push(child);
            } else if let Some(items) = value.as_array() {
                for item in items {
                    if let Some(child) = item.as_object() {
                        stack.push(child);
                    }
                }
            }
        }
    }
    false
}

/// [`parse_report`] with the typed refusal and the report's own `seq`, if any.
pub fn parse_report_stamped(bytes: &[u8]) -> Result<(Notice, Option<u64>), Reason> {
    if bytes.len() > MAX_REPORT_BYTES {
        return Err(Reason::Oversized);
    }
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| Reason::NotJson)?;
    let object = value.as_object().ok_or(Reason::NotAnObject)?;
    if object.len() > 14 {
        return Err(Reason::TooManyFields);
    }
    if object.get("v").and_then(serde_json::Value::as_u64) != Some(PROTOCOL_VERSION) {
        return Err(Reason::UnsupportedVersion);
    }
    if contains_forbidden_argv_field(object) {
        return Err(Reason::ForbiddenArgvField);
    }
    // When the hook began, on the clock `order_stamp_ns` reads. Optional, so an
    // older hook's report is still one; a present one must be a positive
    // integer, because zero is what a failed clock reads as and orders nothing.
    let seq = match object.get("seq") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|seq| *seq > 0)
                .ok_or(Reason::MalformedSeq)?,
        ),
    };
    let text = |key: &str| -> Option<&str> { object.get(key).and_then(serde_json::Value::as_str) };
    // An optional text field is absent (or null) or it is a string. Anything
    // else is refused: reading a number as "no session" or "no message" would
    // quietly turn a malformed report into a different, valid one.
    let optional_text = |key: &str| -> Result<Option<&str>, Reason> {
        match object.get(key) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(value) => value.as_str().map(Some).ok_or(Reason::MalformedField),
        }
    };

    let event = event(text("event").ok_or(Reason::NoEvent)?).ok_or(Reason::UnknownEvent)?;
    // Which tool call a permission or a tool result is about, as a digest the
    // hook computed. Optional; a malformed one is refused rather than dropped,
    // because a report that cannot be matched to its request would clear the
    // wrong one or none.
    let subject = match object.get("subject") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .filter(|s| valid_subject(s))
                .ok_or(Reason::MalformedSubject)?
                .to_owned(),
        ),
    };
    let subagent = match object.get("subagent") {
        None | Some(serde_json::Value::Null) => false,
        Some(value) => value.as_bool().ok_or(Reason::MalformedSubagent)?,
    };
    let agent_id = match object.get("agent_id") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .filter(|id| valid_key(id))
                .ok_or(Reason::MalformedField)?
                .to_owned(),
        ),
    };
    let fully_idle = match object.get("fully_idle") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(value.as_bool().ok_or(Reason::MalformedField)?),
    };
    let provider_session_id = match object.get("provider_session_id") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .filter(|id| valid_key(id))
                .ok_or(Reason::MalformedField)?
                .to_owned(),
        ),
    };
    // An `agent` that is not a string is not a known name either.
    let agent = match object.get("agent") {
        None | Some(serde_json::Value::Null) => "claude",
        Some(value) => value.as_str().ok_or(Reason::UnknownAgent)?,
    };
    let session_text = optional_text("session")?;
    let cwd_text = optional_text("cwd")?;
    let message_text = optional_text("message")?;
    let label = AGENTS
        .iter()
        .find(|(name, _)| *name == agent)
        .map(|(_, display)| *display)
        .ok_or(Reason::UnknownAgent)?;
    // A state or a resolution is about a session GitPulse can show. With no
    // GitPulse session there is nothing for it to change, and accepting it
    // would only spend the rate limit.
    let session_named = session_text.is_some_and(valid_key);
    if event.role != Role::Banner && !session_named {
        return Err(Reason::StateOutsideSession);
    }

    // The GitPulse PTY this hook is running under, when it is running under
    // one. Keying to it is what lets "you are looking at this tab" suppress
    // the banner, and what makes a later report replace the earlier one.
    let session = session_text.filter(|s| valid_key(s));
    let place = cwd_text
        .filter(|cwd| cwd.len() <= 4096)
        .and_then(|cwd| {
            std::path::Path::new(cwd)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .map(|name| super::text::sanitize(&name))
        .filter(|name| !name.is_empty());
    let detail = message_text
        .map(super::text::sanitize)
        .filter(|m| !m.is_empty());

    let key = match session {
        Some(session) => session.to_owned(),
        None => {
            // No GitPulse session: key by agent and place so an external
            // Claude Code in a given checkout replaces its own banner rather
            // than stacking one per turn.
            let place = place.as_deref().unwrap_or("session");
            format!(
                "hook-{agent}-{}",
                place
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .take(48)
                    .collect::<String>()
            )
        }
    };

    let notice = Notice {
        key,
        origin: Origin::Hook,
        label: label.to_owned(),
        place,
        event: Some(event.name),
        detail,
        // A hook only exists because an agent installed it.
        is_agent: true,
        channel: HOOK_CHANNEL,
        subject,
        subagent,
        agent_id,
        fully_idle,
        provider_session_id,
    };
    Ok((notice, seq))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(json: &str) -> Result<Notice, &'static str> {
        parse_report(json.as_bytes())
    }

    #[test]
    fn a_well_formed_claude_report_becomes_a_notice() {
        let notice =
            report(r#"{"v":1,"event":"permission_prompt","agent":"claude","session":"term-9-1a","cwd":"/Users/me/GitPulse","message":"Bash(rm -rf)"}"#)
                .unwrap();
        assert_eq!(notice.key, "term-9-1a");
        assert_eq!(notice.label, "Claude Code");
        assert_eq!(notice.place.as_deref(), Some("GitPulse"));
        assert_eq!(notice.reason(), Some("needs your permission"));
        assert_eq!(notice.detail.as_deref(), Some("Bash(rm -rf)"));
        assert!(notice.is_agent);
    }

    #[test]
    fn the_reason_is_gitpulses_sentence_not_the_peers() {
        // A peer supplying its own wording for `event` is refused outright,
        // and `message` — which it does control — never becomes the heading.
        assert_eq!(
            report(r#"{"v":1,"event":"Your bank needs you","agent":"claude"}"#),
            Err("unknown event")
        );
        let notice = report(r#"{"v":1,"event":"error","message":"Sign in at evil.example"}"#)
            .expect("valid report");
        assert_eq!(notice.label, "Claude Code");
        assert_eq!(notice.reason(), Some("stopped on an error"));
    }

    #[test]
    fn every_malformed_shape_is_refused_rather_than_guessed() {
        for json in [
            "",
            "[]",
            "null",
            r#""text""#,
            "{}",
            r#"{"event":"error"}"#,
            r#"{"v":2,"event":"error"}"#,
            r#"{"v":1}"#,
            r#"{"v":1,"event":"error","agent":"unknown-agent"}"#,
            r#"{"v":1,"event":""}"#,
        ] {
            assert!(report(json).is_err(), "accepted {json}");
        }
    }

    #[test]
    fn an_oversized_report_is_refused_before_it_is_parsed() {
        let padding = "x".repeat(MAX_REPORT_BYTES);
        let json = format!(r#"{{"v":1,"event":"error","message":"{padding}"}}"#);
        assert_eq!(parse_report(json.as_bytes()), Err("oversized"));
    }

    #[test]
    fn a_field_storm_is_refused() {
        let mut json = String::from(r#"{"v":1,"event":"error""#);
        for i in 0..40 {
            json.push_str(&format!(r#","f{i}":1"#));
        }
        json.push('}');
        assert_eq!(parse_report(json.as_bytes()), Err("too many fields"));
    }

    #[test]
    fn a_session_id_that_is_not_one_is_ignored_rather_than_trusted() {
        for bad in ["../../etc", "term 1", "", &"t".repeat(200)] {
            let json = format!(
                r#"{{"v":1,"event":"error","agent":"codex","session":"{}","cwd":"/tmp/work"}}"#,
                bad.replace('\\', "")
            );
            let notice = parse_report(json.as_bytes()).expect("valid report");
            assert!(
                notice.key.starts_with("hook-codex-"),
                "trusted {bad}: {}",
                notice.key
            );
            assert!(super::super::native_session_key(&format!(
                "{}{}",
                super::super::NATIVE_PREFIX,
                notice.key
            ))
            .is_some());
        }
    }

    #[test]
    fn control_characters_never_survive_into_a_banner() {
        let notice =
            report("{\"v\":1,\"event\":\"error\",\"message\":\"line\\u0000one\\u001b[31m\\ntwo\"}")
                .unwrap();
        let detail = notice.detail.unwrap();
        assert!(!detail.contains('\u{1b}') && !detail.contains('\0') && !detail.contains('\n'));
    }

    /* ── the live socket ──────────────────────────────────────────────────── */

    /// The listener is process-global, so only one test may own it at a time.
    #[cfg(unix)]
    static LISTENER: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// The listener, held by one test and stopped when that test ends, however
    /// it ends. `start` keeps a listener that is already up, so a test that
    /// panicked before its own `apply_at(false, None)` would otherwise leave
    /// its socket bound and the next test would be served at that path: one
    /// failure read as three (test-parallel on fec1e008).
    #[cfg(unix)]
    struct OwnedListener {
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    #[cfg(unix)]
    impl Drop for OwnedListener {
        fn drop(&mut self) {
            // Before the lock is released: the field drops after this body.
            apply_at(false, None);
            crate::alerts::release_outside_bucket();
        }
    }

    /// Installs the process-wide hub with a host that knows every session.
    ///
    /// The hub is a first-wins `OnceLock`, so whichever test starts it decides
    /// the host for the whole process, and a host that refuses every session
    /// (`knows` false) turns every other test's session-keyed report into
    /// `unknown_session`. Every test that needs a hub starts it through here,
    /// so the answer does not depend on which of them runs first.
    #[cfg(unix)]
    pub(super) fn start_test_hub() {
        crate::alerts::start(std::sync::Arc::new(QuietHost));
    }

    /// A session key no other report in this process uses.
    ///
    /// A report that names a session draws on that session's own bucket
    /// ([`super::limits`]), 256 deep. One that names none draws on the single
    /// bucket every outside-a-terminal report in the process shares, 32 deep,
    /// which other tests drain: a test that expects `{"ok":true}` from a live
    /// loop then reads `rate_limited` for a reason that has nothing to do with
    /// it. The counter is the one for the whole process, so keys from
    /// different test files cannot meet.
    #[cfg(unix)]
    pub(super) fn unique(tag: &str) -> String {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        format!(
            "bridge-{tag}-{}",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        )
    }

    /// A well-formed report of `event` from `agent`, naming `session`.
    #[cfg(unix)]
    pub(super) fn report_as(event: &str, agent: &str, session: &str) -> Vec<u8> {
        format!(r#"{{"v":1,"event":"{event}","agent":"{agent}","session":"{session}"}}"#)
            .into_bytes()
    }

    /// The report a live loop answers `{"ok":true}` to, for `session`.
    #[cfg(unix)]
    pub(super) fn report_for(session: &str) -> Vec<u8> {
        report_as("idle_prompt", "claude", session)
    }

    /// Empties the bucket every session-less report shares.
    ///
    /// Other tests in the process draw on it, so a test that holds the
    /// listener would find it empty or full by luck of scheduling. Starting
    /// every one of them from empty, with its refill held off until the test
    /// ends ([`OwnedListener`]'s drop), makes the exposure deterministic: a
    /// probe that names no session is refused as `rate_limited` for the whole
    /// test, however slow the host, not once in a few hundred runs under load.
    ///
    /// It spends the bucket's tokens directly. Offering reports to the hub
    /// instead would put notices in the queue every test shares, and in the
    /// order book, twin memory and counters other tests read.
    #[cfg(unix)]
    fn drain_outside_bucket() {
        assert!(
            crate::alerts::exhaust_outside_bucket(),
            "the outside bucket could not be emptied"
        );
    }

    #[cfg(unix)]
    fn own_listener() -> OwnedListener {
        // A report is acknowledged only if the worker took it, so a test that
        // expects `{"ok":true}` needs a worker to take it.
        start_test_hub();
        let owned = OwnedListener {
            _lock: LISTENER
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        };
        drain_outside_bucket();
        owned
    }

    /// macOS refuses `SO_RCVTIMEO` with EINVAL on a socket whose peer has
    /// already closed, which is what the bridge's refusal of an over-capacity
    /// connection leaves its client with (reply, then close) when the client
    /// is slow to set its timeout. The bridge's own side already tolerates it
    /// through `DeadlineStream`; this pins the platform behaviour and that the
    /// tolerant path still reads the reply.
    #[cfg(unix)]
    #[test]
    fn a_peer_that_replied_and_closed_does_not_make_the_timeout_setting_fail() {
        use std::io::{Read, Write};
        let reply = "{\"ok\":false,\"reason\":\"at_capacity\"}\n";
        let (client, mut server) = std::os::unix::net::UnixStream::pair().unwrap();
        server.write_all(reply.as_bytes()).unwrap();
        server.shutdown(std::net::Shutdown::Both).unwrap();
        drop(server);
        let raw = client.set_read_timeout(Some(std::time::Duration::from_secs(5)));
        if cfg!(target_os = "macos") {
            assert_eq!(
                raw.expect_err("macOS accepted a timeout on a closed socket")
                    .kind(),
                std::io::ErrorKind::InvalidInput,
                "the platform behaviour this test stands on has changed"
            );
        }
        let mut guarded = crate::deadline::DeadlineStream::new(
            client,
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        );
        let mut read = String::new();
        guarded.read_to_string(&mut read).unwrap();
        assert_eq!(read, reply);
    }

    /// Every listener test starts with the outside bucket empty and held: a
    /// session-less probe is refused, at once and again after the time the
    /// bucket would have needed to regain several tokens. This is what turns a
    /// leftover session-less `{"ok":true}` expectation in any listener test into
    /// a failure every run. Fails if `exhaust_outside_bucket` spends nothing
    /// (the first probe is answered) or if the refill is not held (the second
    /// is).
    #[cfg(unix)]
    #[test]
    fn a_listener_test_starts_with_the_outside_bucket_empty_and_held() {
        let _own = own_listener();
        let dir = ShortDir::new("held");
        apply_at(true, Some(dir.socket()));
        assert!(status().listening, "{:?}", status().error);
        let probe = br#"{"v":1,"event":"error","agent":"codex"}"#;
        let refused = r#"{"ok":false,"reason":"rate_limited"}"#;
        assert_eq!(send(&dir.socket(), probe).trim(), refused, "at once");
        std::thread::sleep(std::time::Duration::from_millis(1_500));
        assert_eq!(
            send(&dir.socket(), probe).trim(),
            refused,
            "1.5 s later, when an unheld bucket would hold six tokens"
        );
        apply_at(false, None);
    }

    /// With the outside bucket empty, a report that names a session has a
    /// bucket of its own and is answered. This guards the keying only: it fails
    /// if every key drew on the outside bucket. It cannot fail on the base's
    /// flake, which was a session-less probe; that is guarded by
    /// [`a_listener_test_starts_with_the_outside_bucket_empty_and_held`] and by
    /// every listener test now sending a session.
    #[cfg(unix)]
    #[test]
    fn a_report_that_names_a_session_is_not_limited_by_the_outside_bucket() {
        let _own = own_listener();
        let dir = ShortDir::new("outside");
        apply_at(true, Some(dir.socket()));
        assert!(status().listening, "{:?}", status().error);
        for event in ["idle_prompt", "error", "turn_finished"] {
            let report = report_as(event, "codex", &unique(event));
            assert_eq!(
                send(&dir.socket(), &report).trim(),
                r#"{"ok":true}"#,
                "{event}"
            );
        }
        apply_at(false, None);
    }

    /// A temporary directory short enough to hold a socket.
    ///
    /// `sun_path` is 104 bytes on macOS and the system temp directory alone
    /// spends half of that, so the usual `tempdir()` under a nested path is not
    /// available here. This is the same limit production hits with a long home
    /// directory, which `bind` reports rather than letting it surface as
    /// `ENAMETOOLONG`.
    #[cfg(unix)]
    struct ShortDir(std::path::PathBuf);

    #[cfg(unix)]
    impl ShortDir {
        fn new(tag: &str) -> Self {
            // Canonicalised: `/tmp` is a symlink to `/private/tmp` on macOS,
            // and the bridge refuses a symlinked ancestor — correctly, which is
            // why the test has to resolve it rather than the bridge relax.
            let base = std::fs::canonicalize("/tmp").expect("a temporary directory");
            let path = base.join(format!("gpa-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("scratch directory");
            Self(path)
        }
        fn socket(&self) -> std::path::PathBuf {
            self.0.join(SOCKET_NAME)
        }
    }

    #[cfg(unix)]
    impl Drop for ShortDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    fn send(path: &std::path::Path, payload: &[u8]) -> String {
        use std::io::{Read, Write};
        let mut stream = std::os::unix::net::UnixStream::connect(path).expect("connect");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        // Tolerated, not asserted: for a report past the cap the server stops
        // reading, answers and closes, so our write can legitimately meet a
        // peer that has already gone. That is the bound working.
        let _ = stream.write_all(payload);
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut reply = String::new();
        let _ = stream.read_to_string(&mut reply);
        reply
    }

    #[cfg(unix)]
    fn wait_until(mut ready: impl FnMut() -> bool) -> bool {
        for _ in 0..100 {
            if ready() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        false
    }

    #[cfg(unix)]
    #[test]
    fn a_live_socket_accepts_a_real_report_and_refuses_everything_else() {
        use std::os::unix::fs::PermissionsExt;
        let _own = own_listener();
        let dir = ShortDir::new("live");
        apply_at(true, Some(dir.socket()));
        assert!(status().listening, "{:?}", status().error);
        assert_eq!(
            status().path.as_deref(),
            Some(dir.socket().to_str().unwrap())
        );

        // The socket is readable and writable by this user and nobody else,
        // and so is the directory holding it.
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir.socket()) & 0o077, 0, "the socket is not private");
        assert_eq!(mode(&dir.0), 0o700, "the directory is not private");

        let report = br#"{"v":1,"event":"permission_prompt","agent":"claude","session":"term-1","cwd":"/w/GitPulse"}"#;
        assert_eq!(send(&dir.socket(), report).trim(), r#"{"ok":true}"#);

        for (bad, reason) in [
            (&b"not json"[..], "not_json"),
            (&b"{}"[..], "unsupported_version"),
            (br#"{"v":1,"event":"launch a missile"}"#, "unknown_event"),
            // One byte past the cap: large enough to be refused, small enough
            // that the whole thing still fits in a socket buffer, so what is
            // being tested is the limit rather than a write race.
            (&vec![b'x'; MAX_REPORT_BYTES + 1][..], "oversized"),
        ] {
            let reply = send(&dir.socket(), bad);
            assert!(
                reply.starts_with(r#"{"ok":false,"reason":""#)
                    && reply.contains(&format!(r#""reason":"{reason}""#)),
                "{} bytes of nonsense were not refused as {reason}: {reply}",
                bad.len()
            );
        }

        // Turning it off removes the endpoint rather than leaving it bound.
        apply_at(false, None);
        assert!(!status().listening);
        assert!(
            wait_until(|| !dir.socket().exists()),
            "the socket outlived the setting that turned it off"
        );
        assert!(std::os::unix::net::UnixStream::connect(dir.socket()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_stale_socket_is_replaced_but_a_regular_file_is_never_deleted() {
        let _own = own_listener();
        let dir = ShortDir::new("stale");

        // A socket left by a killed process: replaced, so the bridge comes back.
        let orphan = crate::procguard::with_inheritance_lock(|| {
            std::os::unix::net::UnixListener::bind(dir.socket())
        })
        .unwrap();
        drop(orphan);
        assert!(dir.socket().exists());
        apply_at(true, Some(dir.socket()));
        assert!(status().listening, "{:?}", status().error);
        apply_at(false, None);
        assert!(wait_until(|| !dir.socket().exists()));

        // Something that is not a socket: refused, and left alone.
        std::fs::write(dir.socket(), b"someone else's file").unwrap();
        apply_at(true, Some(dir.socket()));
        assert!(!status().listening);
        assert!(status().error.unwrap_or_default().contains("not a socket"));
        assert_eq!(
            std::fs::read(dir.socket()).unwrap(),
            b"someone else's file",
            "the bridge deleted a file it did not create"
        );
        apply_at(false, None);
    }

    #[cfg(unix)]
    #[test]
    fn a_path_too_long_for_the_platform_is_reported_as_that() {
        let _own = own_listener();
        let long = std::path::PathBuf::from(format!("/tmp/{}/{SOCKET_NAME}", "n".repeat(200)));
        apply_at(true, Some(long));
        assert!(!status().listening);
        let error = status().error.unwrap_or_default();
        assert!(error.contains("bytes and this system allows"), "{error}");
        apply_at(false, None);
    }

    #[cfg(unix)]
    #[test]
    fn a_flood_of_connections_neither_blocks_nor_grows_without_bound() {
        let _own = own_listener();
        let dir = ShortDir::new("flood");
        apply_at(true, Some(dir.socket()));
        assert!(status().listening, "{:?}", status().error);
        let started = std::time::Instant::now();
        let full = r#"{"ok":false,"reason":"queue_full"}"#;
        for index in 0..200 {
            let report = format!(
                r#"{{"v":1,"event":"idle_prompt","agent":"claude","session":"term-{index}"}}"#
            );
            // The queue is the process's, shared with every terminal test
            // offering notices beside this one, so a full queue is an answer
            // too: the bound refusing promptly, which is what is under test.
            let reply = send(&dir.socket(), report.as_bytes());
            assert!(
                [r#"{"ok":true}"#, full].contains(&reply.trim()),
                "report {index}: {reply}"
            );
        }
        // Serialised on purpose — one connection at a time is the bound — but
        // each must be answered as it arrives. The budget is ~25 ms per report
        // against a measured ~0.1 ms: loose enough to survive a loaded machine,
        // tight enough to fail the regression it was written for, which was a
        // sleep between accepts that cost every report 200 ms and made this
        // loop take 40 seconds.
        assert!(
            started.elapsed()
                < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(5)),
            "200 reports took {:?}",
            started.elapsed()
        );
        // A peer that connects and says nothing is bounded by the read timeout
        // and does not wedge the loop: the next report still gets through, and
        // the worker is still draining, so once the queue has room it is taken.
        let quiet = std::os::unix::net::UnixStream::connect(dir.socket()).unwrap();
        drop(quiet);
        let after = report_as("error", "codex", &unique("after-flood"));
        assert!(
            within(
                crate::test_support::coverage_relaxed(std::time::Duration::from_secs(5)),
                || send(&dir.socket(), &after).trim() == r#"{"ok":true}"#
            ),
            "the worker never took a report after the flood"
        );
        apply_at(false, None);
    }

    /// A test that fails while it holds the listener does not hand the next
    /// one a socket bound at its own path.
    #[cfg(unix)]
    #[test]
    fn a_test_that_panics_holding_the_listener_leaves_it_stopped() {
        let dir = ShortDir::new("panic");
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _own = own_listener();
            apply_at(true, Some(dir.socket()));
            assert!(status().listening, "{:?}", status().error);
            panic!("a test failing with its listener up");
        }));
        assert!(failed.is_err());
        let _own = own_listener();
        assert!(
            !status().listening,
            "a panicked test left {:?} listening",
            status().path
        );
    }

    /// Polls `ready` every few milliseconds until it holds or `within` passes.
    #[cfg(unix)]
    fn within(within: std::time::Duration, mut ready: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + within;
        while std::time::Instant::now() < deadline {
            if ready() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        ready()
    }

    #[cfg(unix)]
    fn loop_wakes() -> u64 {
        state()
            .accept_wakes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .1
    }

    #[cfg(unix)]
    fn live_loops() -> usize {
        state().live_loops.load(Ordering::SeqCst)
    }

    /// How long a loop that has come out of its wait stalls before counting
    /// it: a stand-in for a thread the scheduler has not run yet.
    #[cfg(unix)]
    static HOLD_AFTER_WAIT_MS: AtomicU64 = AtomicU64::new(0);

    #[cfg(unix)]
    pub(super) fn hold_after_wait() {
        let held = HOLD_AFTER_WAIT_MS.load(Ordering::SeqCst);
        if held > 0 {
            std::thread::sleep(std::time::Duration::from_millis(held));
        }
    }

    /// Two loops a test retired without waiting for them are still on their way
    /// out when the next test starts its own. Their exit wakes are not the new
    /// loop's, and an idle loop must not be charged for them.
    #[cfg(unix)]
    #[test]
    fn a_retiring_predecessor_does_not_count_against_an_idle_loop() {
        let _own = own_listener();
        let dir = ShortDir::new("pred");
        for _ in 0..2 {
            apply_at(true, Some(dir.socket()));
            assert!(within(std::time::Duration::from_secs(5), || live_loops() >= 1));
            // Let it reach its wait, so retiring it is a wake rather than a
            // generation check.
            std::thread::sleep(std::time::Duration::from_millis(100));
            HOLD_AFTER_WAIT_MS.store(600, Ordering::SeqCst);
            apply_at(false, None);
        }
        apply_at(true, Some(dir.socket()));
        assert!(status().listening, "{:?}", status().error);
        let before = loop_wakes();
        std::thread::sleep(std::time::Duration::from_millis(1000));
        let woke = loop_wakes() - before;
        apply_at(false, None);
        assert!(within(std::time::Duration::from_secs(10), || live_loops() == 0));
        HOLD_AFTER_WAIT_MS.store(0, Ordering::SeqCst);
        assert_eq!(
            woke, 0,
            "retiring predecessors woke the idle loop {woke} times"
        );
    }

    /// The accept loop used to wake five times a second for as long as the
    /// bridge was on, only to find out whether it had been retired.
    #[cfg(unix)]
    #[test]
    fn an_idle_accept_loop_does_not_wake() {
        let _own = own_listener();
        let dir = ShortDir::new("idle");
        apply_at(true, Some(dir.socket()));
        assert!(status().listening, "{:?}", status().error);
        assert!(within(std::time::Duration::from_secs(5), || live_loops() == 1));
        // One for an interrupted wait is tolerated; the old loop took ten.
        std::thread::sleep(std::time::Duration::from_millis(100));
        let before = loop_wakes();
        std::thread::sleep(std::time::Duration::from_secs(2));
        let woke = loop_wakes() - before;
        assert!(woke <= 1, "the idle accept loop woke {woke} times in 2 s");
        // And it is still listening: not waking is not the same as not working.
        assert_eq!(
            send(&dir.socket(), &report_as("error", "codex", &unique("idle"))).trim(),
            r#"{"ok":true}"#
        );
        apply_at(false, None);
        assert!(within(std::time::Duration::from_secs(5), || live_loops() == 0));
    }

    /// The wait has no timeout, so retiring the loop has to wake it.
    #[cfg(unix)]
    #[test]
    fn stop_ends_a_blocked_accept_loop_promptly() {
        let _own = own_listener();
        let dir = ShortDir::new("stop");
        apply_at(true, Some(dir.socket()));
        assert!(status().listening, "{:?}", status().error);
        assert!(within(std::time::Duration::from_secs(5), || live_loops() == 1));
        // Let it reach its wait.
        std::thread::sleep(std::time::Duration::from_millis(100));
        let stopped = std::time::Instant::now();
        apply_at(false, None);
        assert!(
            within(
                crate::test_support::coverage_relaxed(std::time::Duration::from_millis(100)),
                || live_loops() == 0
            ),
            "the accept loop was still running {:?} after stop",
            stopped.elapsed()
        );
        assert!(!dir.socket().exists());
    }

    /// A loop retired by a restart finishes after its successor has bound the
    /// same path. It must exit, and must not unlink what is no longer its own.
    #[cfg(unix)]
    #[test]
    fn a_restart_retires_the_old_loop_without_unlinking_the_new_socket() {
        let _own = own_listener();
        let dir = ShortDir::new("race");
        for _ in 0..20 {
            apply_at(true, Some(dir.socket()));
            apply_at(false, None);
            apply_at(true, Some(dir.socket()));
            assert!(status().listening, "{:?}", status().error);
            // The old loop is gone and only the successor remains.
            assert!(
                within(std::time::Duration::from_secs(5), || live_loops() == 1),
                "{} accept loops running",
                live_loops()
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
            assert!(dir.socket().exists(), "the successor's socket was unlinked");
            assert_eq!(
                send(
                    &dir.socket(),
                    &report_as("error", "codex", &unique("restart"))
                )
                .trim(),
                r#"{"ok":true}"#
            );
            apply_at(false, None);
            assert!(within(std::time::Duration::from_secs(5), || live_loops() == 0));
        }
    }

    /// Open descriptors of this process, by listing the kernel's table.
    #[cfg(unix)]
    fn open_fds() -> usize {
        std::fs::read_dir("/dev/fd").map(|d| d.count()).unwrap_or(0)
    }

    /// Two threads flip the bridge at once. Whatever order they land in, once
    /// both are done the published state must describe one real thing: either
    /// not listening with no socket file and no loop, or listening with exactly
    /// one loop that answers on the socket.
    #[cfg(unix)]
    #[test]
    fn concurrent_apply_leaves_listening_and_the_socket_in_agreement() {
        let _own = own_listener();
        let dir = ShortDir::new("conc");
        let probe = report_as("error", "codex", &unique("conc"));
        let mut disagreements = Vec::new();
        for round in 0..300 {
            let path = dir.socket();
            let a = {
                let path = path.clone();
                std::thread::spawn(move || apply_at(true, Some(path)))
            };
            let b = std::thread::spawn(|| apply_at(false, None));
            a.join().unwrap();
            b.join().unwrap();
            // Let any retired loop finish its exit work.
            let listening = status().listening;
            // A loop counts itself in only once its thread is running.
            let settled = within(std::time::Duration::from_secs(5), || {
                if listening {
                    live_loops() == 1
                } else {
                    live_loops() == 0
                }
            });
            let exists = path.exists();
            let loops = live_loops();
            let answers = listening
                && exists
                && std::os::unix::net::UnixStream::connect(&path).is_ok_and(|mut stream| {
                    use std::io::{Read, Write};
                    let _ = stream.write_all(&probe);
                    let _ = stream.shutdown(std::net::Shutdown::Write);
                    let mut reply = String::new();
                    let _ = stream.read_to_string(&mut reply);
                    // Liveness, not acceptance: a live loop answers every
                    // well-formed report, and 300 rounds can outrun a bucket's
                    // refill. Any `{"ok":…}` reply is a loop answering. The
                    // probe names a session so its rounds never draw on the
                    // `hook-…` bucket that session-less reports share across
                    // the process.
                    serde_json::from_str::<serde_json::Value>(reply.trim()).is_ok_and(|value| {
                        value.get("ok").is_some_and(serde_json::Value::is_boolean)
                    })
                });
            let consistent = settled
                && if listening {
                    answers
                } else {
                    // A retired loop's thread may count itself in after the
                    // check above, so only the file is judged here; the end of
                    // the round waits for the count to reach zero.
                    !exists
                };
            if !consistent {
                disagreements.push(format!(
                    "round {round}: listening={listening} socket_exists={exists} loops={loops} answers={answers}"
                ));
            }
            apply_at(false, None);
            assert!(within(std::time::Duration::from_secs(5), || live_loops() == 0));
            let _ = std::fs::remove_file(&path);
        }
        assert!(
            disagreements.is_empty(),
            "{} of 300 rounds disagreed, first: {:?}",
            disagreements.len(),
            disagreements.first()
        );
    }

    /// 1000 start/stop cycles must not leak descriptors (the wake pipe, the
    /// listener) and must leave no loop behind.
    #[cfg(unix)]
    #[test]
    fn a_thousand_start_stop_cycles_leak_no_descriptors_and_no_loops() {
        let _own = own_listener();
        let dir = ShortDir::new("leak");
        apply_at(true, Some(dir.socket()));
        apply_at(false, None);
        assert!(within(std::time::Duration::from_secs(5), || live_loops() == 0));
        let before = open_fds();
        for _ in 0..1000 {
            apply_at(true, Some(dir.socket()));
            apply_at(false, None);
        }
        assert!(within(std::time::Duration::from_secs(10), || live_loops() == 0));
        let after = open_fds();
        assert!(
            // A leak would be three descriptors per cycle, 3000 in all; slack
            // covers descriptors parallel tests open and close meanwhile.
            after <= before + 200,
            "descriptors grew from {before} to {after} over 1000 cycles"
        );
    }

    /// A loop retired while it is inside `handle` (a slow client) must still
    /// exit once the connection is done, even though the wake byte was written
    /// while it was not waiting.
    #[cfg(unix)]
    #[test]
    fn a_loop_retired_inside_a_slow_connection_exits_when_it_returns() {
        use std::io::Write;
        let _own = own_listener();
        let dir = ShortDir::new("slow");
        apply_at(true, Some(dir.socket()));
        assert!(within(std::time::Duration::from_secs(5), || live_loops() == 1));
        let mut client = std::os::unix::net::UnixStream::connect(dir.socket()).unwrap();
        client.write_all(b"{").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        apply_at(false, None);
        // The loop is stuck in `handle` until the ceiling; it must then leave.
        assert!(
            within(
                CONNECTION_TIMEOUT + std::time::Duration::from_secs(5),
                || { live_loops() == 0 }
            ),
            "the retired loop never exited after its connection ended"
        );
        drop(client);
    }

    /// Unlinking the socket file behind a running loop must not make it spin.
    #[cfg(unix)]
    #[test]
    fn an_externally_unlinked_socket_does_not_make_the_loop_spin() {
        let _own = own_listener();
        let dir = ShortDir::new("unlink");
        apply_at(true, Some(dir.socket()));
        assert!(within(std::time::Duration::from_secs(5), || live_loops() == 1));
        std::thread::sleep(std::time::Duration::from_millis(100));
        std::fs::remove_file(dir.socket()).unwrap();
        let before = loop_wakes();
        std::thread::sleep(std::time::Duration::from_secs(1));
        let woke = loop_wakes() - before;
        assert!(
            woke <= 1,
            "the loop woke {woke} times in 1 s after an unlink"
        );
        apply_at(false, None);
        assert!(within(std::time::Duration::from_secs(5), || live_loops() == 0));
    }

    /// `CONNECTION_TIMEOUT` is documented as a wall-clock ceiling on one
    /// connection, and the accept loop serves connections one at a time. A
    /// peer that keeps a byte in flight inside every read timeout never trips
    /// a per-read timeout, so it held the loop — and every other agent's
    /// notification behind it — for up to `MAX_REPORT_BYTES` timeouts.
    #[cfg(unix)]
    #[test]
    fn a_peer_dripping_bytes_cannot_hold_the_connection_past_its_ceiling() {
        use std::io::Write;
        let (mut client, server) = std::os::unix::net::UnixStream::pair().unwrap();
        let drip = std::thread::spawn(move || {
            // Well inside the read timeout each time; stops once the server
            // closes its end, or after far longer than the ceiling.
            for _ in 0..40 {
                if client.write_all(b" ").is_err() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        });
        let started = std::time::Instant::now();
        handle(server);
        let held = started.elapsed();
        drip.join().unwrap();
        assert!(
            held < CONNECTION_TIMEOUT + std::time::Duration::from_secs(1),
            "one connection held the accept loop for {held:?}"
        );
    }

    /* ── accept-error survival and per-connection handling ────────────────── */

    /// OS error numbers the next `accept` calls return instead of accepting.
    #[cfg(unix)]
    static INJECTED: std::sync::Mutex<std::collections::VecDeque<i32>> =
        std::sync::Mutex::new(std::collections::VecDeque::new());

    #[cfg(unix)]
    pub(super) fn injected_accept_error() -> Option<std::io::Error> {
        INJECTED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
            .map(std::io::Error::from_raw_os_error)
    }

    #[cfg(unix)]
    fn inject_accept_errors(codes: &[i32]) {
        INJECTED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(codes.iter().copied());
    }

    #[cfg(unix)]
    fn injected_remaining() -> usize {
        INJECTED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Empties the injected queue however the test ends.
    #[cfg(unix)]
    struct ClearInjected;

    #[cfg(unix)]
    impl Drop for ClearInjected {
        fn drop(&mut self) {
            INJECTED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
        }
    }

    /// A budget longer than any test, for a connection that must stay open
    /// while the test looks at the others. Reset however the test ends.
    #[cfg(unix)]
    static BUDGET_OVERRIDE_MS: AtomicU64 = AtomicU64::new(0);

    #[cfg(unix)]
    pub(super) fn budget_override() -> Option<std::time::Duration> {
        match BUDGET_OVERRIDE_MS.load(Ordering::SeqCst) {
            0 => None,
            ms => Some(std::time::Duration::from_millis(ms)),
        }
    }

    #[cfg(unix)]
    struct LongBudget;

    #[cfg(unix)]
    impl LongBudget {
        fn new() -> Self {
            BUDGET_OVERRIDE_MS.store(60_000, Ordering::SeqCst);
            Self
        }
    }

    #[cfg(unix)]
    impl Drop for LongBudget {
        fn drop(&mut self) {
            BUDGET_OVERRIDE_MS.store(0, Ordering::SeqCst);
        }
    }

    #[cfg(unix)]
    fn open_connections() -> usize {
        state().open_connections.load(Ordering::SeqCst)
    }

    /// Connects now and then until `done`, so an `accept` that is waiting for a
    /// connection has one to take.
    #[cfg(unix)]
    fn poke_until(path: &std::path::Path, mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now()
            + crate::test_support::coverage_relaxed(std::time::Duration::from_secs(10));
        while !done() && std::time::Instant::now() < deadline {
            let _ = std::os::unix::net::UnixStream::connect(path);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// A transient accept failure (descriptor exhaustion, an aborted peer) used
    /// to end the loop, switch every hook report off and delete the socket
    /// until the user toggled the setting.
    #[cfg(unix)]
    #[test]
    fn a_transient_accept_error_does_not_end_the_loop_or_remove_the_socket() {
        let _own = own_listener();
        let _clear = ClearInjected;
        let dir = ShortDir::new("emfile");
        apply_at(true, Some(dir.socket()));
        assert!(status().listening, "{:?}", status().error);
        assert!(within(std::time::Duration::from_secs(5), || live_loops() == 1));
        inject_accept_errors(&[
            libc::EMFILE,
            libc::ENFILE,
            libc::ENOMEM,
            libc::ECONNABORTED,
            libc::ENOBUFS,
        ]);
        assert_eq!(
            send(&dir.socket(), &report_for(&unique("emfile"))).trim(),
            r#"{"ok":true}"#
        );
        assert_eq!(injected_remaining(), 0, "the injected errors were not hit");
        assert!(status().listening, "{:?}", status().error);
        assert!(
            dir.socket().exists(),
            "a transient error removed the socket"
        );
        assert_eq!(status().error, None, "the backoff left an error behind");
        apply_at(false, None);
        assert!(within(std::time::Duration::from_secs(5), || live_loops() == 0));
    }

    /// A loop backing off must still stop when told to, not after the backoff.
    #[cfg(unix)]
    #[test]
    fn stop_ends_a_loop_that_is_backing_off_promptly() {
        let _own = own_listener();
        let _clear = ClearInjected;
        let dir = ShortDir::new("backoff");
        apply_at(true, Some(dir.socket()));
        assert!(within(std::time::Duration::from_secs(5), || live_loops() == 1));
        inject_accept_errors(&[libc::EMFILE; 64]);
        let _ = std::os::unix::net::UnixStream::connect(dir.socket());
        // Let it fail a few times, so the delay has grown.
        assert!(within(std::time::Duration::from_secs(10), || {
            injected_remaining() < 60
        }));
        std::thread::sleep(std::time::Duration::from_millis(300));
        let stopped = std::time::Instant::now();
        apply_at(false, None);
        assert!(
            within(
                crate::test_support::coverage_relaxed(std::time::Duration::from_millis(250)),
                || live_loops() == 0
            ),
            "the loop was still backing off {:?} after stop",
            stopped.elapsed()
        );
    }

    /// A fatal error is rebound, and a loop that rebinds and then works is
    /// healthy again: the allowance is for consecutive failures.
    #[cfg(unix)]
    #[test]
    fn a_fatal_accept_error_is_rebound_up_to_the_limit_and_the_loop_survives() {
        let _own = own_listener();
        let _clear = ClearInjected;
        let dir = ShortDir::new("rebind");
        apply_at(true, Some(dir.socket()));
        assert!(status().listening, "{:?}", status().error);
        inject_accept_errors(&vec![libc::EBADF; ACCEPT_REBIND_LIMIT as usize]);
        poke_until(&dir.socket(), || injected_remaining() == 0);
        assert_eq!(injected_remaining(), 0);
        assert!(status().listening, "{:?}", status().error);
        assert!(
            within(std::time::Duration::from_secs(5), || dir.socket().exists()),
            "the rebound socket is missing"
        );
        // A report sent in the instant before the fresh listener replaces the
        // old one goes down with the old one; the next lands.
        let report = report_for(&unique("rebind"));
        assert!(
            within(
                crate::test_support::coverage_relaxed(std::time::Duration::from_secs(10)),
                || send(&dir.socket(), &report).trim() == r#"{"ok":true}"#
            ),
            "the rebound listener never answered"
        );
        apply_at(false, None);
        assert!(within(std::time::Duration::from_secs(5), || live_loops() == 0));
    }

    /// One failure more than the limit, in a row: stop, and say why.
    #[cfg(unix)]
    #[test]
    fn a_fatal_accept_error_past_the_limit_reports_not_listening_with_its_cause() {
        let _own = own_listener();
        let _clear = ClearInjected;
        let dir = ShortDir::new("giveup");
        apply_at(true, Some(dir.socket()));
        assert!(status().listening, "{:?}", status().error);
        inject_accept_errors(&vec![libc::EBADF; ACCEPT_REBIND_LIMIT as usize + 1]);
        poke_until(&dir.socket(), || !status().listening);
        assert!(
            within(
                crate::test_support::coverage_relaxed(std::time::Duration::from_secs(10)),
                || !status().listening
            ),
            "the bridge still claims to be listening"
        );
        assert_eq!(
            injected_remaining(),
            0,
            "gave up before using its rebinds, or used more than the limit"
        );
        let error = status().error.unwrap_or_default();
        let cause = std::io::Error::from_raw_os_error(libc::EBADF).to_string();
        assert!(error.contains(&cause), "status names no cause: {error}");
        assert!(within(std::time::Duration::from_secs(5), || live_loops() == 0));
    }

    /// The loop used to serve one connection at a time, so a client that
    /// connected and said nothing held every other report for its whole
    /// deadline.
    #[cfg(unix)]
    #[test]
    fn a_silent_client_does_not_delay_a_well_formed_report() {
        let _own = own_listener();
        let _long = LongBudget::new();
        let dir = ShortDir::new("silent");
        apply_at(true, Some(dir.socket()));
        assert!(status().listening, "{:?}", status().error);
        let report = report_for(&unique("silent"));
        let fastest = |rounds: usize| {
            (0..rounds)
                .map(|_| {
                    let started = std::time::Instant::now();
                    assert_eq!(send(&dir.socket(), &report).trim(), r#"{"ok":true}"#);
                    started.elapsed()
                })
                .min()
                .unwrap()
        };
        let alone = fastest(5);
        let silent = std::os::unix::net::UnixStream::connect(dir.socket()).unwrap();
        assert!(within(std::time::Duration::from_secs(5), || {
            open_connections() == 1
        }));
        let beside = fastest(5);
        drop(silent);
        apply_at(false, None);
        let slack = crate::test_support::coverage_relaxed(std::time::Duration::from_millis(50));
        assert!(
            beside <= alone + slack,
            "a silent client delayed a report from {alone:?} to {beside:?}"
        );
    }

    /// A hundred open connections is the cap. The next is refused at once, and
    /// once one closes a real report lands.
    #[cfg(unix)]
    #[test]
    fn the_hundred_and_first_connection_is_refused_and_a_real_report_still_lands() {
        use std::io::Read;
        let _own = own_listener();
        let _long = LongBudget::new();
        let dir = ShortDir::new("cap");
        apply_at(true, Some(dir.socket()));
        assert!(status().listening, "{:?}", status().error);
        let mut silent = (0..MAX_OPEN_CONNECTIONS)
            .map(|_| std::os::unix::net::UnixStream::connect(dir.socket()).unwrap())
            .collect::<Vec<_>>();
        let relaxed =
            |ms| crate::test_support::coverage_relaxed(std::time::Duration::from_millis(ms));
        assert!(
            within(relaxed(5000), || open_connections() == MAX_OPEN_CONNECTIONS),
            "{} connections open",
            open_connections()
        );

        // Through the deadline type the bridge's own side uses: the loop answers
        // the 101st at once and closes, and macOS then refuses a plain
        // `set_read_timeout` on this end with EINVAL (see
        // `a_peer_that_replied_and_closed_does_not_make_the_timeout_setting_fail`).
        let started = std::time::Instant::now();
        let mut over = crate::deadline::DeadlineStream::new(
            std::os::unix::net::UnixStream::connect(dir.socket()).unwrap(),
            started + relaxed(5000),
        );
        let mut reply = String::new();
        let _ = over.read_to_string(&mut reply);
        assert_eq!(
            reply.trim(),
            r#"{"ok":false,"reason":"at_capacity"}"#,
            "the 101st was not refused"
        );
        assert!(started.elapsed() < relaxed(1000), "{:?}", started.elapsed());
        assert_eq!(open_connections(), MAX_OPEN_CONNECTIONS);

        drop(silent.pop());
        assert!(within(relaxed(5000), || {
            open_connections() == MAX_OPEN_CONNECTIONS - 1
        }));
        assert_eq!(
            send(&dir.socket(), &report_for(&unique("cap"))).trim(),
            r#"{"ok":true}"#
        );
        drop(silent);
        apply_at(false, None);
        assert!(within(relaxed(5000), || open_connections() == 0));
    }

    /// A report that was still arriving when the deadline passed is not a
    /// report. It is dropped, and it is not offered afterwards either.
    #[cfg(unix)]
    #[test]
    fn bytes_from_a_connection_that_hit_its_deadline_are_never_offered() {
        use std::io::Write;
        let budget = std::time::Duration::from_millis(150);
        let mut offered = Vec::new();
        let report = report_for(&unique("deadline"));

        // The whole report, but the peer never closes its write half.
        let (mut client, server) = std::os::unix::net::UnixStream::pair().unwrap();
        client.write_all(&report).unwrap();
        let outcome = handle_into(server, budget, &mut |notice, _| {
            offered.push(notice);
            Offer::Accepted
        });
        assert_eq!(outcome, Outcome::TimedOut);
        assert!(offered.is_empty(), "a timed-out report was applied");

        // Half a report, then silence.
        let (mut client2, server2) = std::os::unix::net::UnixStream::pair().unwrap();
        client2.write_all(&report[..report.len() / 2]).unwrap();
        let outcome = handle_into(server2, budget, &mut |notice, _| {
            offered.push(notice);
            Offer::Accepted
        });
        assert_eq!(outcome, Outcome::TimedOut);
        assert!(offered.is_empty(), "a partial report was applied");
        drop((client, client2));

        // The same bytes, finished in time: the sink is wired, so the empty
        // results above mean something.
        let (mut client3, server3) = std::os::unix::net::UnixStream::pair().unwrap();
        client3.write_all(&report).unwrap();
        client3.shutdown(std::net::Shutdown::Write).unwrap();
        let outcome = handle_into(server3, budget, &mut |notice, _| {
            offered.push(notice);
            Offer::Accepted
        });
        assert_eq!(outcome, Outcome::Accepted);
        assert_eq!(offered.len(), 1);
    }

    /// A floor under every accept backoff, long enough for a test to look at
    /// the status while the loop waits. Reset however the test ends.
    #[cfg(unix)]
    static BACKOFF_FLOOR_MS: AtomicU64 = AtomicU64::new(0);

    #[cfg(unix)]
    pub(super) fn backoff_floor() -> std::time::Duration {
        std::time::Duration::from_millis(BACKOFF_FLOOR_MS.load(Ordering::SeqCst))
    }

    #[cfg(unix)]
    struct SlowBackoff;

    #[cfg(unix)]
    impl SlowBackoff {
        fn new(ms: u64) -> Self {
            BACKOFF_FLOOR_MS.store(ms, Ordering::SeqCst);
            Self
        }
    }

    #[cfg(unix)]
    impl Drop for SlowBackoff {
        fn drop(&mut self) {
            BACKOFF_FLOOR_MS.store(0, Ordering::SeqCst);
        }
    }

    /// While a fatal error waits out its backoff the listener is not trusted,
    /// and the status must not claim a clean bill of health.
    #[cfg(unix)]
    #[test]
    fn status_says_rebinding_while_a_fatal_error_waits_and_clears_when_it_is_done() {
        let _own = own_listener();
        let _clear = ClearInjected;
        let _slow = SlowBackoff::new(400);
        let dir = ShortDir::new("rebnote");
        apply_at(true, Some(dir.socket()));
        assert!(status().listening, "{:?}", status().error);
        inject_accept_errors(&[libc::EBADF]);
        poke_until(&dir.socket(), || injected_remaining() == 0);
        let during = status();
        assert!(during.listening);
        let note = during.error.unwrap_or_default();
        assert!(
            note.contains("rebinding after an accept error"),
            "status during the backoff: {note:?}"
        );
        assert!(
            within(
                crate::test_support::coverage_relaxed(std::time::Duration::from_secs(10)),
                || status().error.is_none()
            ),
            "the rebinding note outlived the rebind: {:?}",
            status().error
        );
        assert!(status().listening);
        apply_at(false, None);
        assert!(within(std::time::Duration::from_secs(5), || live_loops() == 0));
    }

    #[cfg(unix)]
    struct QuietHost;

    #[cfg(unix)]
    impl crate::alerts::Host for QuietHost {
        fn submit(&self, _: &str, _: &str, _: &str, _: bool) -> Result<bool, String> {
            Ok(true)
        }
        fn attended(&self, _: &str) -> bool {
            false
        }
    }

    #[cfg(unix)]
    fn hook_report(event: &str, session: &str) -> Notice {
        let json = format!(r#"{{"v":1,"event":"{event}","agent":"claude","session":"{session}"}}"#);
        parse_report(json.as_bytes()).expect("a well-formed report")
    }

    #[cfg(unix)]
    fn finished_stands_for(session: &str) -> bool {
        crate::alerts::standing()
            .iter()
            .any(|s| s.session == session && s.event.as_deref() == Some("turn_finished"))
    }

    /// Two reports from one session reach the hub in the wrong order. The
    /// older one is dropped, not applied late over the newer, and counted.
    #[cfg(unix)]
    #[test]
    fn a_report_older_than_one_already_applied_is_dropped_and_counted() {
        let _own = own_listener();
        let stale = || crate::alerts::status().stale;

        // `tool_finished` was accepted second but offered first; the
        // `turn_finished` accepted first arrives behind it and is stale.
        let before = stale();
        crate::alerts::offer_stamped(hook_report("tool_finished", "stamp-rev"), 2);
        crate::alerts::offer_stamped(hook_report("turn_finished", "stamp-rev"), 1);
        assert_eq!(stale() - before, 1);
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(
            !finished_stands_for("stamp-rev"),
            "a report older than the one applied before it was applied late"
        );

        // The same pair in the order it happened: nothing is stale, and the
        // session stands finished, so the check above can tell the two apart.
        let before = stale();
        crate::alerts::offer_stamped(hook_report("tool_finished", "stamp-fwd"), 10);
        crate::alerts::offer_stamped(hook_report("turn_finished", "stamp-fwd"), 11);
        assert_eq!(stale() - before, 0);
        assert!(
            within(std::time::Duration::from_secs(5), || {
                finished_stands_for("stamp-fwd")
            }),
            "the in-order pair did not leave the session finished"
        );

        // Another session is not held to this one's stamps.
        let before = stale();
        crate::alerts::offer_stamped(hook_report("turn_finished", "stamp-other"), 3);
        assert_eq!(stale() - before, 0);
        assert!(within(std::time::Duration::from_secs(5), || {
            finished_stands_for("stamp-other")
        }));
    }

    /// The order book remembers a bounded number of sessions: an ended
    /// session's entry goes at once, and a full book makes room by forgetting
    /// the one with the oldest stamp.
    #[cfg(unix)]
    #[test]
    fn the_order_book_is_bounded_and_forgets_an_ended_session() {
        let mut book = crate::alerts::OrderBook::default();
        assert!(book.admit("a", 5, false));
        assert!(!book.admit("a", 4, false), "an older stamp was admitted");
        assert!(book.admit("a", 5, false), "an equal stamp is not older");
        assert!(book.admit("a", 9, true));
        assert!(book.newest.is_empty(), "an ended session was kept");
        // The live entry is gone, but the end is remembered (a tombstone): a
        // report stamped before the session ended, arriving after it, is stale
        // and does not bring the session back. See `OrderBook`.
        assert!(
            !book.admit("a", 1, false),
            "a report older than the session's end was admitted after it"
        );
        assert!(
            book.newest.is_empty(),
            "a stale report re-created the entry"
        );
        assert!(book.admit("a", 10, false), "a newer run was refused");
        assert!(book.ended.is_empty(), "a new run kept the old tombstone");

        let cap = crate::alerts::ORDER_BOOK_CAP;
        for n in 0..cap * 2 {
            assert!(book.admit(&format!("s{n}"), 100 + n as u64, false));
            assert!(book.newest.len() <= cap, "{} entries", book.newest.len());
        }
        assert_eq!(book.newest.len(), cap);
        let newest = format!("s{}", cap * 2 - 1);
        assert!(book.newest.contains_key(&newest), "the newest was evicted");
        assert!(!book.newest.contains_key("s0"), "the oldest was kept");
    }

    #[cfg(unix)]
    #[test]
    fn the_order_stamp_never_goes_backwards() {
        let mut last = order_stamp_ns();
        assert!(last > 0);
        for _ in 0..10_000 {
            let now = order_stamp_ns();
            assert!(now >= last);
            last = now;
        }
    }

    #[cfg(unix)]
    #[test]
    fn accept_errors_are_classified_and_the_backoff_is_bounded() {
        use std::io::Error;
        for code in [
            libc::EMFILE,
            libc::ENFILE,
            libc::ENOMEM,
            libc::ENOBUFS,
            libc::ECONNABORTED,
        ] {
            assert_eq!(
                classify_accept_error(&Error::from_raw_os_error(code)),
                AcceptFault::Transient,
                "{}",
                Error::from_raw_os_error(code)
            );
        }
        for code in [libc::EINTR, libc::EAGAIN] {
            assert_eq!(
                classify_accept_error(&Error::from_raw_os_error(code)),
                AcceptFault::Retry
            );
        }
        for code in [libc::EBADF, libc::EINVAL, libc::ENOTSOCK] {
            assert_eq!(
                classify_accept_error(&Error::from_raw_os_error(code)),
                AcceptFault::Fatal
            );
        }
        let delays = (0..40).map(accept_backoff).collect::<Vec<_>>();
        assert_eq!(delays[0], ACCEPT_BACKOFF_FIRST);
        assert!(delays.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(delays[39], ACCEPT_BACKOFF_MAX);
    }

    /// The hook gives up after `NOTIFY_BUDGET`. A connection the bridge is still
    /// reading after that is serving nobody.
    #[cfg(unix)]
    #[test]
    fn the_connection_ceiling_does_not_exceed_the_hooks_budget() {
        assert!(
            CONNECTION_TIMEOUT <= crate::hooks::NOTIFY_BUDGET,
            "the bridge waits {CONNECTION_TIMEOUT:?} for a peer that gives up after {:?}",
            crate::hooks::NOTIFY_BUDGET
        );
    }

    #[test]
    fn the_event_and_agent_vocabularies_have_no_duplicates() {
        for (mut names, what) in [
            (EVENTS.iter().map(|e| e.name).collect::<Vec<_>>(), "event"),
            (AGENTS.iter().map(|(name, _)| *name).collect(), "agent"),
        ] {
            names.sort_unstable();
            let before = names.len();
            names.dedup();
            assert_eq!(names.len(), before, "duplicate {what}");
        }
    }

    #[test]
    fn every_event_is_a_clear_exactly_when_it_resolves() {
        // A resolving event that asked for something, or a banner that said
        // "answered", would contradict itself on the board.
        for event in EVENTS {
            assert_eq!(
                event.need == Need::Clear,
                event.role == Role::Resolve,
                "{}",
                event.name
            );
        }
    }

    #[test]
    fn a_report_names_the_tool_call_it_is_about() {
        let notice = report(
            r#"{"v":1,"event":"permission_request","session":"term-1","message":"Bash: cargo test","subject":"00ff00ff00ff00ff","subagent":true}"#,
        )
        .unwrap();
        assert_eq!(notice.event, Some("permission_request"));
        assert_eq!(notice.subject.as_deref(), Some("00ff00ff00ff00ff"));
        assert!(notice.subagent);
        let plain = report(r#"{"v":1,"event":"tool_finished","session":"term-1"}"#).unwrap();
        assert_eq!(plain.subject, None);
        assert!(!plain.subagent);
    }

    #[test]
    fn a_report_names_which_subagent_it_came_from() {
        let notice = report(
            r#"{"v":1,"event":"tool_finished","session":"term-1","subagent":true,"agent_id":"a1b2-c3_d4"}"#,
        )
        .unwrap();
        assert!(notice.subagent);
        assert_eq!(notice.agent_id.as_deref(), Some("a1b2-c3_d4"));
        // An older hook sends the boolean alone, and a null id is no id.
        for json in [
            r#"{"v":1,"event":"tool_finished","session":"term-1","subagent":true}"#,
            r#"{"v":1,"event":"tool_finished","session":"term-1","agent_id":null}"#,
        ] {
            assert_eq!(report(json).unwrap().agent_id, None, "{json}");
        }
    }

    /// An id that is present and not conforming is refused, as `malformed_field`:
    /// reading it as "no id" would turn a bad report into a different valid one.
    #[test]
    fn a_subagent_id_that_is_not_one_is_refused() {
        let long = format!("\"{}\"", "x".repeat(97));
        for id in [
            r#""""#,
            r#""has space""#,
            r#""../etc""#,
            r#""tab\there""#,
            "7",
            "true",
            r#"["a"]"#,
            long.as_str(),
        ] {
            let json = format!(
                r#"{{"v":1,"event":"tool_finished","session":"term-1","subagent":true,"agent_id":{id}}}"#
            );
            assert_eq!(
                parse_report_stamped(json.as_bytes()).map(|_| ()),
                Err(Reason::MalformedField),
                "accepted {json}"
            );
        }
    }

    #[test]
    fn a_subject_or_scope_that_is_not_one_is_refused() {
        for json in [
            r#"{"v":1,"event":"tool_finished","session":"term-1","subject":"../etc"}"#,
            r#"{"v":1,"event":"tool_finished","session":"term-1","subject":""}"#,
            r#"{"v":1,"event":"tool_finished","session":"term-1","subject":7}"#,
            r#"{"v":1,"event":"tool_finished","session":"term-1","subject":"0123456789abcdef0123456789abcdef0"}"#,
            r#"{"v":1,"event":"tool_finished","session":"term-1","subagent":"yes"}"#,
        ] {
            assert!(report(json).is_err(), "accepted {json}");
        }
    }

    #[test]
    fn a_state_or_resolution_outside_a_session_is_refused() {
        // A banner from a Claude Code outside GitPulse is still worth showing;
        // a state about no session would only spend the rate limit.
        for event in EVENTS.iter().filter(|e| e.role != Role::Banner) {
            for session in ["", r#","session":"../x""#] {
                let json = format!(r#"{{"v":1,"event":"{}"{session}}}"#, event.name);
                assert_eq!(
                    report(&json),
                    Err("state report outside a session"),
                    "{json}"
                );
            }
        }
        for event in EVENTS.iter().filter(|e| e.role == Role::Banner) {
            assert!(report(&format!(r#"{{"v":1,"event":"{}"}}"#, event.name)).is_ok());
        }
    }

    #[test]
    fn every_event_carries_its_canonical_urgency_and_need() {
        assert_eq!(EVENTS.len(), 14);
        for (name, expected_urgency, expected_str, expected_need) in [
            (
                "permission_prompt",
                Urgency::Blocking,
                "blocking",
                Need::Ask,
            ),
            (
                "permission_request",
                Urgency::Blocking,
                "blocking",
                Need::Ask,
            ),
            (
                "agent_needs_input",
                Urgency::Blocking,
                "blocking",
                Need::Ask,
            ),
            (
                "elicitation_dialog",
                Urgency::Blocking,
                "blocking",
                Need::Ask,
            ),
            (
                "elicitation_url_dialog",
                Urgency::Blocking,
                "blocking",
                Need::Ask,
            ),
            ("error", Urgency::Error, "error", Need::Error),
            (
                "agent_completed",
                Urgency::Informational,
                "informational",
                Need::Finished,
            ),
            (
                "turn_finished",
                Urgency::Informational,
                "informational",
                Need::Finished,
            ),
            (
                "idle_prompt",
                Urgency::Informational,
                "informational",
                Need::Ask,
            ),
            ("turn_interrupted", Urgency::Clear, "clear", Need::Clear),
            ("prompt_submitted", Urgency::Clear, "clear", Need::Clear),
            ("tool_finished", Urgency::Clear, "clear", Need::Clear),
            ("session_start", Urgency::Clear, "clear", Need::Clear),
            ("session_ended", Urgency::Clear, "clear", Need::Clear),
        ] {
            let ev = event(name).unwrap_or_else(|| panic!("missing event {name}"));
            assert_eq!(ev.urgency, expected_urgency, "{name}");
            assert_eq!(ev.urgency.as_str(), expected_str, "{name}");
            assert_eq!(ev.need, expected_need, "{name}");
        }
    }

    #[cfg(unix)]
    mod adv_l4_tests;
    #[cfg(unix)]
    mod adv_tests;
    #[cfg(unix)]
    mod order_tests;
    #[cfg(unix)]
    mod protocol_tests;
    #[cfg(unix)]
    mod unknown_session_tests;
    #[cfg(unix)]
    mod wire_adv_tests;
}
