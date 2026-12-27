// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Children this process spawned must not outlive it.
//!
//! # The hole this fills
//!
//! [`std::process::Child`] has no killing `Drop`, and [`std::process::exit`]
//! runs no destructors at all. So a `git` we started survives us in two very
//! ordinary situations:
//!
//! * a supervisor (launchd, systemd, an agent host, a shell) sends SIGTERM,
//!   whose default action terminates us immediately, and
//! * `gitpulse-mcp` reaches its documented "close stdin and exit" shutdown and
//!   calls `process::exit` deliberately without waiting on in-flight workers.
//!
//! In both, the orphan keeps running: it holds `.git/index.lock`, it keeps
//! writing to a repository nobody is watching any more, and it is attributed
//! to a process that is gone.
//!
//! # How it is closed
//!
//! One seam, [`spawn`], does three things that only make sense together:
//!
//! 1. `setpgid(0, 0)` in the post-fork child, making it a process-group leader
//!    whose group id equals its pid. Killing that group reaches the child *and
//!    everything it forked* — which is also what retires the grandchild leak
//!    documented on `engine::git_cli::collect_drained`.
//! 2. registration in a process-wide table of live children, and
//! 3. a [`Registration`] that keeps the table honest as the child is reaped.
//!
//! [`install_signal_handlers`] then turns SIGHUP/SIGINT/SIGTERM into a run
//! through [`reap_all`] instead of an immediate death, and [`reap_all`] is
//! callable directly for the `process::exit` case.
//!
//! # Signalling a pid is only safe while we still own it
//!
//! After `wait` succeeds the kernel may hand that pid to anybody, so a late
//! `killpg` could take down an unrelated process group. Every reap therefore
//! goes through [`Registration::poll`] or [`Registration::reap`], which clear
//! the recorded pid *while holding that entry's lock*. The sweep takes the
//! same lock before it signals, so "reaped" and "signalled" cannot interleave:
//! the sweep either signals a pid we still own or sees `None`.
//!
//! # Only for children with no inherited terminal
//!
//! A process group of its own is a *background* group with respect to the
//! controlling terminal: a child in one that reads the tty gets SIGTTIN and
//! stops. Every child spawned through this module is given piped or null stdio
//! by its caller (`engine::process::run_bounded_capped`,
//! `harness::sidecar::spawn`), so none of them has a tty to touch. A future
//! caller that wants `Stdio::inherit()` on a terminal must not use [`spawn`].
//!
//! # Creating a child is serialized against creating a descriptor
//!
//! [`spawn`] also takes [`with_inheritance_lock`], because `std` cannot make a
//! pipe `FD_CLOEXEC` atomically on macOS: a process created inside another
//! spawn's window inherits that pipe for life, and a stolen *write* end is a
//! `git` whose output never reaches EOF. Every child this process starts must
//! be created under that lock — `tests/spawn_seam.rs` pins the set.
//!
//! # Windows
//!
//! There is no `setpgid`, and the OS delivers no SIGTERM. The registry and
//! [`reap_all`] work on top of the `taskkill /T /F` tree kill the timeout path
//! already used, and the two Windows equivalents of the Unix guarantees are:
//!
//! * [`install_signal_handlers`] arms a console control handler
//!   (`SetConsoleCtrlHandler`) for CTRL_C, CTRL_BREAK, CTRL_CLOSE, CTRL_LOGOFF
//!   and CTRL_SHUTDOWN. It only records the event and wakes the shutdown
//!   thread, which runs the same hook, sweep and exit the Unix signals run.
//!   Which of the five can reach this process is a property of the process,
//!   and the guard reports only those: one with no console attached (the
//!   release desktop app is a GUI-subsystem process) is delivered none, and
//!   its logoff and shutdown reach it as `WM_ENDSESSION`, which `tao` answers
//!   with `process::exit(0)`; one that has loaded `user32.dll` or `gdi32.dll`
//!   is not delivered CTRL_LOGOFF or CTRL_SHUTDOWN (Microsoft's
//!   `SetConsoleCtrlHandler` remarks, stated for Windows 7 through 10).
//! * [`spawn`] gives each [`Ownership::Owned`] child a Job Object of its own
//!   that kills its members when the last handle closes. The handle lives in
//!   the child's registry entry, as the process group does on Unix, so a
//!   crash, a force-kill or that `process::exit` closes it and takes the
//!   child's whole tree, whatever the sweep managed. A child reaped after a
//!   normal exit has kill-on-close cleared first, so what it left running
//!   stays running, as on Unix. No Waylode process is itself put in a job:
//!   what is not routed through [`spawn`] as `Owned` is uncontained by
//!   construction, which is what lets a program a person opened
//!   ([`Ownership::PersonLaunched`], the opener, a terminal) outlive the app.
//!
//! Either can fail (a console-less host, an outer job that forbids nesting),
//! and both say so in the log rather than being assumed: [`containment`]
//! counts the children that could not be put in a job.
//!
//! Not held by a job: PTY children. `portable-pty` builds its own process
//! attributes, so a terminal's tree relies on pseudoconsole teardown (the
//! owner's ConPTY handles close with it, and console-attached clients end). A
//! descendant that detached from that console survives a crash of the owner.
//!
//! Both seams, [`spawn`] and [`LockedSpawn`], also start a console child of a
//! process that has no console (the release app) with `CREATE_NO_WINDOW`, so
//! that each `git` does not open a console window of its own. A process that
//! has a console keeps its children on it, so they still get its Ctrl+C. An
//! owned child's flags are that word plus `CREATE_SUSPENDED` for the spawn
//! (see [`spawn`]), and a detached child's are that word plus
//! `CREATE_BREAKAWAY_FROM_JOB` (see [`spawn_detached`]).

pub mod pgroup_registry;
pub mod sandbox;
#[cfg(unix)]
pub mod signal;

use std::collections::BTreeMap;
use std::io;
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};
use std::time::{Duration, Instant};

/// How long the registered shutdown hook may run before the sweep goes ahead
/// without it. It stops what procguard does not own (terminal sessions); a
/// wedged hook must cost the exit this much and no more.
pub const HOOK_DEADLINE: Duration = Duration::from_secs(8);

/// Work an owner registered to run before the sweep on a signal exit.
type ShutdownHook = Arc<dyn Fn() + Send + Sync>;

static SHUTDOWN_HOOK: Mutex<Option<ShutdownHook>> = Mutex::new(None);

/// Registers what a signal exit must do before [`reap_all`]: stop the
/// children procguard does not own, such as a terminal's PTY sessions, which
/// the normal exit path stops itself. Replaces any earlier hook.
pub fn set_shutdown_hook(hook: impl Fn() + Send + Sync + 'static) {
    *lock(&SHUTDOWN_HOOK) = Some(Arc::new(hook));
}

/// Runs the registered hook, giving up on it after [`HOOK_DEADLINE`]. Returns
/// whether there was no hook or it finished; a hook that outlives its deadline
/// is abandoned, not waited for, so the sweep and the exit still happen.
fn run_shutdown_hook(deadline: Duration) -> bool {
    let Some(hook) = lock(&SHUTDOWN_HOOK).clone() else {
        return true;
    };
    let (done, finished) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("shutdown-hook".into())
        .spawn(move || {
            // A panicking hook must still release the waiter below.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook()));
            let _ = done.send(());
        });
    match spawned {
        Ok(_) => finished.recv_timeout(deadline).is_ok(),
        Err(_) => false,
    }
}

/// How long a child gets between "please stop" and "stop".
///
/// This is the window in which `git` runs its own cleanup and removes
/// `.git/index.lock`. Skipping it and going straight to SIGKILL leaves that
/// file behind, and the user's next command fails with "Unable to create
/// index.lock: File exists" — a shutdown that breaks the repository it was
/// protecting. Half a second is far more than git's cleanup needs and far less
/// than any supervisor's own patience before it escalates on us.
pub const CHILD_GRACE: Duration = Duration::from_millis(500);

/// How long the sweep waits for one entry's lock before moving on.
///
/// A locked entry means its owner is inside a reap right now, which is the
/// outcome the sweep wants anyway. The budget exists so a wedged owner cannot
/// stall the whole shutdown, and anything skipped is reported rather than
/// counted as handled.
const ENTRY_LOCK_BUDGET: Duration = Duration::from_millis(100);

/// Poll interval while waiting out [`CHILD_GRACE`].
const LIVENESS_POLL: Duration = Duration::from_millis(10);

/// How long a reap waits for a child whose kill the signal guard *refused*.
///
/// Applies only to a refused kill ([`Registration::kill_tree`] then
/// deliberately skips the direct `Child::kill` backstop, so nothing is coming
/// to end the child and an unbounded `wait` would hang every exit path that
/// reaps). A kill that was delivered always makes the child collectable, so
/// that reap blocks until it is. Four graces is generous and still well inside
/// [`HANDOVER`].
const REAP_BOUND: Duration = CHILD_GRACE.saturating_mul(4);

/// How long [`exit`] waits for the shutdown watcher to finish its sweep.
///
/// Comfortably more than [`CHILD_GRACE`] plus the syscalls around it, so the
/// bound only ever fires if the watcher is wedged — in which case exiting with
/// the signal's code is still a better answer than reporting success.
const HANDOVER: Duration = Duration::from_secs(2).saturating_add(HOOK_DEADLINE);

/// A registered child.
///
/// `label` lives outside the lock on purpose: it never changes after
/// registration, and the one moment the sweep most needs to name a child is
/// the moment it could not take that child's lock.
struct Entry {
    label: String,
    /// The child's pid, which on Unix is also its process-group id because
    /// [`spawn`] made it a group leader.
    ///
    /// `None` once its owner has reaped it. The distinction is the whole
    /// safety argument: a pid we have waited on is no longer ours to signal.
    pid: Mutex<Option<u32>>,
    /// Sweeps that tried to kill this child's group and got an error, so the
    /// pid was kept. Bounds the retries: see [`MAX_KILL_ATTEMPTS`].
    kill_failures: AtomicU32,
    /// Wall-clock readings (µs since the epoch) taken just before and just
    /// after [`spawn`] created the child; `(0, 0)` for an entry with none.
    ///
    /// The child's start time must fall inside this window, give or take
    /// [`START_SLACK_US`]. A kept pid is only retried while the process holding
    /// it proves that ([`confirm_same_process`]): the group guard alone checks
    /// that a pid leads a group of ours, not that it is the process we spawned.
    /// A pid reused later starts after the window, and is refused.
    ///
    /// Residual: a child that died inside the spawn call itself, whose pid was
    /// reused within [`START_SLACK_US`], reads as ours. Reuse that fast needs a
    /// full pid-space wrap in under the slack, and the retry is still only
    /// delivered through the group guard.
    born: (u64, u64),
    /// Windows: the kill-on-close Job Object holding this child's tree, when
    /// it is [`Ownership::Owned`] and could be put in one. Dropping the entry
    /// closes the handle, which kills the tree; a normal reap releases it
    /// first. A unit elsewhere, where the process group does this.
    job: sys::JobSlot,
}

/// Slack on each side of an [`Entry::born`] window.
///
/// macOS reports start times to the microsecond on the wall clock, so the slack
/// only has to cover the two clock reads and the kernel stamping the process
/// after the first read: 50 ms, against offsets measured in the tens of
/// microseconds to a few milliseconds under CPU load (see
/// `spawn_start_times_sit_inside_the_window_under_load`). It stays that small
/// because the children that matter here, `git` among them, can exit in
/// milliseconds, and a pid reused within the slack of our spawn would pass.
#[cfg(target_os = "macos")]
const START_SLACK_US: u64 = 50_000;

/// Linux derives a start time from the boot time, which `/proc/stat` gives in
/// whole seconds, so every start time carries a constant offset of up to a
/// second from the wall clock. 2 s covers that and the clock granularity.
#[cfg(all(unix, not(target_os = "macos")))]
const START_SLACK_US: u64 = 2_000_000;

/// Wall-clock microseconds since the Unix epoch: the clock the OS start times
/// are on. 0 if the clock reads before the epoch, which makes the window
/// unusable and the pid unconfirmable rather than wrongly confirmed.
fn wall_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|since| u64::try_from(since.as_micros()).ok())
        .unwrap_or(0)
}

/// How many sweeps may fail to kill one child before its pid is abandoned.
///
/// A failed kill keeps the pid so a later sweep, or the owner's drop, can try
/// again. A refusal by the signalling guard will refuse again, so the retries
/// are capped instead of repeated at sweep cadence for ever.
const MAX_KILL_ATTEMPTS: u32 = 3;

type Slot = Arc<Entry>;

fn registry() -> &'static Mutex<BTreeMap<u64, Slot>> {
    static REGISTRY: OnceLock<Mutex<BTreeMap<u64, Slot>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn next_key() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Set by [`reap_all`], never cleared.
///
/// A sweep is a snapshot, and a snapshot is not a guarantee on its own: a
/// worker whose child had just been killed goes on to run its *next* git
/// command, which is registered after the sweep has already passed it by and
/// is then orphaned by the `process::exit` that follows. That is not
/// hypothetical — it is what `closing_stdin_reaps_a_git_child_a_worker_left_
/// running` caught, with two of four recorded processes surviving.
///
/// So the seam closes before the sweep starts. Anything already running is in
/// the snapshot; anything that tries to start after it is refused.
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

fn shutting_down() -> bool {
    SHUTTING_DOWN.load(Ordering::SeqCst)
}

/// Whether [`reap_all`] has started, which is when this process signals every
/// child it has registered. A child that died after this was possibly signalled
/// by the sweep, not by anything it did itself.
pub(crate) fn shutdown_started() -> bool {
    shutting_down()
}

/// The repository trust refusal, carried inside the `io::Error` a refused
/// spawn returns. It reads as the refusal's own text, as the plain message it
/// replaced did, and [`trust_refusal`] gives the runner that words the spawn
/// failure the typed error back, so the kind survives the `io::Error`.
#[derive(Debug)]
struct TrustRefused(crate::ipc_error::CommandError);

impl std::fmt::Display for TrustRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.message())
    }
}

impl std::error::Error for TrustRefused {}

/// The trust refusal a failed [`spawn`] carries, when that is why it failed.
pub(crate) fn trust_refusal(error: &io::Error) -> Option<&crate::ipc_error::CommandError> {
    error
        .get_ref()?
        .downcast_ref::<TrustRefused>()
        .map(|refused| &refused.0)
}

fn refused(label: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Interrupted,
        format!("refusing to start {label}: this process is shutting down"),
    )
}

/// A live child's place in the registry. Dropping it removes the entry, and
/// kills the child's group first if nothing ever reaped it.
pub struct Registration {
    key: u64,
    slot: Slot,
}

impl Registration {
    /// Runs a *non-blocking* wait under this entry's lock, forgetting the pid
    /// if the child was reaped.
    ///
    /// `f` must be [`Child::try_wait`] or an equivalent: `Ok(Some(_))` has to
    /// mean "this pid has been waited on and is no longer ours".
    pub fn poll<T>(&self, f: impl FnOnce() -> io::Result<Option<T>>) -> io::Result<Option<T>> {
        let mut pid = lock(&self.slot.pid);
        let outcome = f();
        if matches!(outcome, Ok(Some(_))) {
            *pid = None;
            // It exited by itself: what it left running is not ours to end.
            self.slot.job.release();
        }
        outcome
    }

    /// Runs a reap that is expected to consume the child — [`Child::wait`]
    /// after a kill — under this entry's lock, and forgets the pid
    /// unconditionally.
    ///
    /// Unconditional because a `wait` that fails has still lost track of the
    /// child: continuing to hold its pid would leave the sweep signalling a
    /// number we can no longer reason about.
    pub fn reap<R>(&self, f: impl FnOnce() -> R) -> R {
        let mut pid = lock(&self.slot.pid);
        let out = f();
        *pid = None;
        // A no-op after a kill, which already closed the job with its
        // kill-on-close intact; after a plain wait this is the normal exit.
        self.slot.job.release();
        out
    }

    /// Kills the child *and every process it forked*, without reaping it.
    ///
    /// Unix takes the whole process group down at once, which is the part a
    /// bare [`Child::kill`] cannot do. `child` is still needed: the direct
    /// kill stays as a backstop for a group the leader has already left, and
    /// on Windows the tree kill is all there is.
    pub fn kill_tree(&self, child: &mut Child) {
        self.kill_tree_outcome(child);
    }

    /// [`Self::kill_tree`], reporting what it did so a reap can tell a kill
    /// that is coming from one that never will.
    fn kill_tree_outcome(&self, child: &mut Child) -> KillOutcome {
        self.kill_tree_outcome_via(child, sys::force_kill)
    }

    /// [`Self::kill_tree_outcome`] with the group kill as a parameter: the one
    /// path that needs a stand-in is a group kill that reaches the members but
    /// not the leader, a race no test can arrange on the real call.
    fn kill_tree_outcome_via(
        &self,
        child: &mut Child,
        force: impl FnOnce(u32, &str) -> io::Result<bool>,
    ) -> KillOutcome {
        let pid = lock(&self.slot.pid);
        // Every arm below is a kill: the job closes with kill-on-close intact,
        // after the tree kill, so what the tree walk missed dies too. That
        // includes a child `exited` already reaped, whose helpers the walk can
        // no longer find.
        let _closes_job = CloseJobOnDrop(&self.slot.job);
        match *pid {
            Some(pid) => {
                match force(pid, &self.slot.label) {
                    Ok(_) => {
                        // A group kill that reached members says nothing about the
                        // leader: it can have left the group between the vet and the
                        // kill, and the blocking wait that follows would then never
                        // return. The pid is still ours (the entry lock is held and
                        // the pid is `Some`), so the direct kill always backstops.
                        let _ = child.kill();
                        KillOutcome::Delivered
                    }
                    Err(error) => {
                        if is_refusal(&error) {
                            log::error!(
                                target: "procguard",
                                "kill_tree for {} (pid {pid}) REFUSED by signal guard: {error}; suppressing direct child.kill() backstop",
                                self.slot.label
                            );
                            KillOutcome::Refused
                        } else {
                            // System call failed unexpectedly; attempt direct kill as emergency fallback
                            let _ = child.kill();
                            KillOutcome::Delivered
                        }
                    }
                }
            }
            None => {
                // Pid already cleared/reaped! Absolutely DO NOT call child.kill(),
                // as the kernel may have recycled the PID.
                log::debug!(
                    target: "procguard",
                    "kill_tree skipped for {}: pid already reaped",
                    self.slot.label
                );
                KillOutcome::NothingToKill
            }
        }
    }

    /// Gives a child that has already been asked to stop `grace` to do it on
    /// its own, then takes its whole group down and reaps it.
    ///
    /// The *order* is why this lives here rather than being spelled out at each
    /// call site: the group is signalled while nothing has waited on the pid,
    /// which is exactly what makes that pid provably still ours. Reaping first
    /// — the shape [`Child::try_wait`] hands you for free — leaves nothing to
    /// signal, and anything the child forked and walked away from outlives it.
    /// That was a real leak on `harness::sidecar`'s clean shutdown path: a
    /// harness that forked a helper left it running with ppid 1, owned by
    /// nothing, for as long as the machine stayed up.
    ///
    /// `grace` is for a child whose owner has *already* asked it to stop over
    /// whatever channel it has — the sidecar closes stdin, [`reap_all`] sends
    /// SIGTERM. Pass [`Duration::ZERO`] when there was no ask, or when the
    /// answer has stopped mattering because the child is out of budget or its
    /// pipes have already faulted.
    pub fn stop_and_reap(&self, child: &mut Child, grace: Duration) -> io::Result<ExitStatus> {
        self.stop_and_reap_waiting(child, grace, &mut std::thread::sleep)
    }

    /// [`Self::stop_and_reap`] whose wait is the caller's: `wait(span)` is
    /// called in place of each sleep, with `span` at most [`LIVENESS_POLL`] and
    /// never past the end of the grace, and must return within `span`. It is
    /// also called, on the same terms, through the bounded reap of a refused
    /// kill (never past that bound), so an owner that drains keeps draining.
    ///
    /// For an owner that reads the child's pipes. A child asked to stop often
    /// writes while it cleans up, and one blocked on a full pipe cannot finish,
    /// so a grace spent sleeping hands it to SIGKILL half-cleaned. The owner
    /// drains inside `wait`; the grace stays bounded by `grace` regardless of
    /// how much arrives, because the clock here is not the owner's.
    pub fn stop_and_reap_waiting(
        &self,
        child: &mut Child,
        grace: Duration,
        wait: &mut dyn FnMut(Duration),
    ) -> io::Result<ExitStatus> {
        self.stop_and_reap_bounded(child, grace, wait, REAP_BOUND)
    }

    /// [`Self::stop_and_reap_waiting`] with the bound on a refused kill's reap
    /// as a parameter, so a test can shrink it.
    fn stop_and_reap_bounded(
        &self,
        child: &mut Child,
        grace: Duration,
        wait: &mut dyn FnMut(Duration),
        refused_bound: Duration,
    ) -> io::Result<ExitStatus> {
        let deadline = Instant::now() + grace;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || self.exited(child) {
                break;
            }
            wait(remaining.min(LIVENESS_POLL));
        }
        let outcome = self.kill_tree_outcome(child);
        if outcome.bounds_reap() {
            self.reap_within(child, refused_bound, wait)
        } else {
            self.reap(|| child.wait())
        }
    }

    /// Collects `child` without ever blocking past `bound`.
    ///
    /// Polls with `try_wait` so the entry's lock is held only for each poll;
    /// between polls it calls the caller's `wait` (outside the lock) and keeps
    /// its own `Instant` deadline, so the bound holds however `wait` behaves. A
    /// child that is not collectable by the deadline was **not reaped**: the
    /// result is a `TimedOut` error, never a made-up exit status, and the pid
    /// stays registered. That is what keeps [`Self::kill_tree`]'s rule — never
    /// signal a cleared pid, it may be recycled — true, and what lets the exit
    /// sweep report the child and the registration's drop retry it.
    fn reap_within(
        &self,
        child: &mut Child,
        bound: Duration,
        wait: &mut dyn FnMut(Duration),
    ) -> io::Result<ExitStatus> {
        let deadline = Instant::now() + bound;
        loop {
            match self.poll(|| child.try_wait()) {
                Ok(Some(status)) => return Ok(status),
                Ok(None) => {}
                Err(error) => {
                    // A wait that fails has lost track of the child, so the
                    // pid is forgotten, as [`Self::reap`] does.
                    *lock(&self.slot.pid) = None;
                    return Err(error);
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "{} was NOT reaped: still running {bound:?} after the kill (a refused or undelivered kill leaves the pid registered)",
                        self.slot.label
                    ),
                ));
            }
            wait(remaining.min(LIVENESS_POLL));
        }
    }

    /// [`Self::stop_and_reap`] for a child nobody has asked to stop yet: sends
    /// the ask (SIGTERM to its group) itself, gives it [`CHILD_GRACE`] to act
    /// on it, then kills and reaps.
    ///
    /// For a cancel or a deadline, where the child is out of budget but may be
    /// holding something it can clean up: `git` removes `.git/index.lock` when
    /// it is asked and cannot when it is killed, and a slow hook it spawned is
    /// in the same group and is asked too. Where the platform cannot ask
    /// (Windows) there is nothing to wait for, so the grace is skipped.
    pub fn ask_then_stop_and_reap(&self, child: &mut Child) -> io::Result<ExitStatus> {
        self.ask_then_stop_and_reap_waiting(child, &mut std::thread::sleep)
    }

    /// [`Self::ask_then_stop_and_reap`] with the grace spent in the caller's
    /// `wait` (see [`Self::stop_and_reap_waiting`]), so its owner can keep
    /// reading the child's pipes while the child is being asked to stop.
    pub fn ask_then_stop_and_reap_waiting(
        &self,
        child: &mut Child,
        wait: &mut dyn FnMut(Duration),
    ) -> io::Result<ExitStatus> {
        self.ask_then_stop_and_reap_with_grace(child, CHILD_GRACE, wait)
    }

    /// [`Self::ask_then_stop_and_reap_waiting`] with an explicit soft-stop
    /// grace period instead of the default [`CHILD_GRACE`].
    pub fn ask_then_stop_and_reap_with_grace(
        &self,
        child: &mut Child,
        grace: Duration,
        wait: &mut dyn FnMut(Duration),
    ) -> io::Result<ExitStatus> {
        let grace = if sys::CAN_ASK_TO_STOP {
            if let Some(pid) = *lock(&self.slot.pid) {
                let _ = sys::request_stop(pid, &self.slot.label);
            }
            grace
        } else {
            Duration::ZERO
        };
        self.stop_and_reap_waiting(child, grace, wait)
    }

    /// True once the child has exited, **without** reaping it.
    ///
    /// Reaping is what frees the pid for reuse, and on Unix the pid *is* the
    /// group id, so a graceful wait that reaps as it watches is one that has
    /// given up the right to clean up after the child it was being polite to.
    /// The zombie is left in place for [`Self::stop_and_reap`]'s own `wait`.
    ///
    /// A pid already forgotten means another reap path got there first, so
    /// there is nothing left to wait for.
    pub fn exited(&self, child: &mut Child) -> bool {
        #[cfg(unix)]
        {
            let _ = child;
            match *lock(&self.slot.pid) {
                Some(pid) => sys::exited_without_reaping(pid),
                None => true,
            }
        }
        #[cfg(windows)]
        {
            let mut pid = lock(&self.slot.pid);
            if pid.is_none() {
                return true;
            }
            // There is no zombie to preserve here: a pid stays valid while
            // this process holds the child's handle, so reaping it now does
            // not make the tree kill that follows unsafe the way it would on
            // Unix. The job is deliberately not released here: this reap is
            // a step of a stop, and a helper the child already abandoned is
            // out of `taskkill /T`'s reach (an exited parent has no children
            // left to walk to), so the job closing is what ends it.
            match child.try_wait() {
                Ok(Some(_)) => {
                    *pid = None;
                    true
                }
                _ => false,
            }
        }
    }

    /// The child's pid while it is still ours to signal.
    pub fn pid(&self) -> Option<u32> {
        *lock(&self.slot.pid)
    }

    // Reached only from the unix-gated tests, so `#[cfg(test)]` alone leaves it
    // dead on a Windows test build.
    #[cfg(all(test, unix))]
    fn slot(&self) -> Slot {
        Arc::clone(&self.slot)
    }
}

/// Closes an entry's job, kill-on-close intact, when the kill path that made
/// it returns.
struct CloseJobOnDrop<'a>(&'a sys::JobSlot);

impl Drop for CloseJobOnDrop<'_> {
    fn drop(&mut self) {
        self.0.kill();
    }
}

/// How many entries may stay registered after their [`Registration`] has gone,
/// holding a pid whose kill failed so the exit sweep can retry it. Past this a
/// failed kill is abandoned on the spot, so a long-lived app cannot grow the
/// registry without bound.
const LEFT_BEHIND_CAP: usize = 32;

impl Drop for Registration {
    fn drop(&mut self) {
        // Still holding a pid here means no reap path ran — the wait itself
        // failed, or an early return skipped it. Leaving the child running
        // would be exactly the orphan this module exists to prevent, and the
        // pid is provably un-recycled because nothing has waited on it.
        let kept = {
            let mut pid = lock(&self.slot.pid);
            match *pid {
                None => false,
                Some(held) => match attempt_kill(&self.slot, held) {
                    Attempt::Done(_) => {
                        *pid = None;
                        false
                    }
                    // Nothing was signalled: the entry stays registered, with
                    // its pid, for the exit sweep to retry.
                    Attempt::Kept(_) => true,
                    Attempt::Abandoned(_) => {
                        *pid = None;
                        false
                    }
                },
            }
        };
        let mut registry = lock(registry());
        if kept {
            // An entry nobody but the registry holds is one a dropped
            // registration left behind. Those whose pid was settled since are
            // dropped here; the rest are capped.
            registry.retain(|key, entry| {
                *key == self.key
                    || Arc::strong_count(entry) > 1
                    || entry.pid.try_lock().map_or(true, |pid| pid.is_some())
            });
            let left_behind = registry
                .iter()
                .filter(|(key, entry)| **key != self.key && Arc::strong_count(entry) == 1)
                .count();
            if left_behind >= LEFT_BEHIND_CAP {
                log::error!(
                    target: "procguard",
                    "abandoning pid for {}: {left_behind} entries already wait on the exit sweep",
                    self.slot.label
                );
                *lock(&self.slot.pid) = None;
                registry.remove(&self.key);
            }
        } else {
            registry.remove(&self.key);
        }
    }
}

/// Serializes process creation against descriptor creation that cannot set
/// `FD_CLOEXEC` atomically.
///
/// macOS and the BSDs have no `pipe2`, so `std`'s pipe constructor is `pipe()`
/// followed by two separate `fcntl(F_SETFD, FD_CLOEXEC)` calls
/// (`library/std/src/sys/pipe/unix.rs`). A process created on another thread
/// in between — `posix_spawn` here, the `fork` inside the terminal's
/// `spawn_command` — copies a descriptor table in which that pipe is still
/// inheritable, and keeps the copy for the whole of its life.
///
/// A stolen *write* end is the expensive one. The pipe it belongs to cannot
/// reach EOF while the thief holds it, so the owner drains until its grace
/// window expires and reports `pipe did not reach EOF after child exit` over a
/// prefix that reads exactly like a complete short answer. Measured on this
/// seam with eight threads spawning concurrently: 147 of 25,415 children
/// (0.58%) inherited a foreign descriptor, and every one of them was a
/// `p`-typed pipe end belonging to a sibling. Under this lock, 0 of 12,944
/// did. Most thefts cost nothing because the thief is the next millisecond's
/// `git`; the ones that reached the app's diagnostics as lost `diff`, `show`,
/// `rev-list` and `for-each-ref` output are the ones where it was something
/// long-lived — a terminal shell, the MANVI sidecar, or a `git` that ran for
/// minutes under load.
///
/// Go closes the identical hole with `syscall.ForkLock`. Exclusive rather than
/// shared because the two halves are inseparable here: `Command::spawn`
/// creates the pipes *and* the process, so there is no seam at which readers
/// could be admitted. What is serialized is one spawn syscall — 321µs median,
/// 614µs worst over 300 `git` spawns on this machine — behind a gate that
/// admits at most sixteen children, so the added wait is a few milliseconds on
/// calls that run for tens of milliseconds to minutes.
///
/// Deliberately not taken by the Windows tree kill: `force_kill` runs during
/// teardown, where queueing behind a spawn is the one thing it must not do,
/// and Windows inherits by explicit handle list rather than by table copy.
static CHILD_CREATION: CreationLock = CreationLock::new();

/// The lock behind [`CHILD_CREATION`]: a mutex whose hold a waiter may take
/// over once the holder's child exists.
///
/// `Command::spawn` returns only when the child has reached exec. A child of
/// the background band enters that band before it execs, so on a busy Mac it
/// can sit there for a long time with no processor, and a plain mutex would
/// keep every other process creation in the app waiting for it, a person's
/// click included. What the lock guards is over long before that: the parent's
/// pipes are close-on-exec before the fork, and the fork is the copy of the
/// descriptor table. So [`spawn_banded`] lets its child say "forked" and a
/// waiter that reads it goes ahead.
struct CreationLock {
    hold: Mutex<Hold>,
    released: std::sync::Condvar,
}

/// Who holds [`CreationLock`].
struct Hold {
    /// Counts holds, so a holder whose hold was taken over does not release
    /// its successor's.
    turn: u64,
    held: bool,
    /// The holder is creating a banded child, which reports its fork here.
    forked: Option<&'static AtomicBool>,
}

/// How often a waiter looks whether a banded holder's child has forked. A
/// forked child cannot signal a condition variable, only store a flag. Short
/// next to a fork, and waited out only while a banded child is being created.
const FORKED_POLL: Duration = Duration::from_micros(500);

/// One hold of [`CreationLock`]; dropping it releases, unless it was taken over.
struct CreationGuard<'a> {
    lock: &'a CreationLock,
    turn: u64,
}

impl CreationLock {
    const fn new() -> Self {
        Self {
            hold: Mutex::new(Hold {
                turn: 0,
                held: false,
                forked: None,
            }),
            released: std::sync::Condvar::new(),
        }
    }

    /// Waits for the lock. `forked` is the flag the holder's child will set
    /// once it exists, from which moment the hold can be taken over; `None`
    /// for a hold that lasts until it is dropped.
    fn acquire(&self, forked: Option<&'static AtomicBool>) -> CreationGuard<'_> {
        let mut hold = lock(&self.hold);
        while hold.held {
            hold = match hold.forked {
                Some(flag) if flag.load(Ordering::Acquire) => break,
                Some(_) => {
                    self.released
                        .wait_timeout(hold, FORKED_POLL)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => self
                    .released
                    .wait(hold)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
        hold.turn += 1;
        hold.held = true;
        hold.forked = forked;
        if let Some(flag) = forked {
            // Here and not earlier: the child of the hold before this one may
            // set it too (a reused command keeps its hook), but has reached
            // its exec by the time that hold ends.
            flag.store(false, Ordering::Release);
            // Those who began waiting under an ordinary hold sleep without a
            // limit; from now on they have a flag to watch.
            self.released.notify_all();
        }
        CreationGuard {
            lock: self,
            turn: hold.turn,
        }
    }
}

impl Drop for CreationGuard<'_> {
    fn drop(&mut self) {
        let mut hold = lock(&self.lock.hold);
        if hold.turn == self.turn {
            hold.held = false;
            hold.forked = None;
            drop(hold);
            self.lock.released.notify_one();
        }
    }
}

/// Creates a process, or a descriptor that is about to be made `FD_CLOEXEC`,
/// with no other such creation in flight — see [`CHILD_CREATION`] for what
/// overlapping the two costs.
///
/// Every production process creation must run inside this: [`spawn`] for
/// everything routed through `engine::git_cli`, and `terminal`'s `openpty` and
/// `spawn_command` for the PTY. `tests/spawn_seam.rs` pins the set.
///
/// Not reentrant. `body` is a single creation call and must not itself reach
/// back into this module.
///
/// Holding a lock across a `fork` is ordinarily a way to hand a child a mutex
/// it can never unlock, and both creators here can fork — `std` when it cannot
/// reach `posix_spawn`, `portable-pty` always, since it needs `pre_exec`. It is
/// safe because neither forked child ever touches this mutex: each runs only
/// async-signal-safe libc calls and then `exec`s, which replaces the copied
/// address space outright.
pub fn with_inheritance_lock<T>(body: impl FnOnce() -> T) -> T {
    // A panic under the guard leaves nothing inconsistent behind: what is
    // guarded is an instant in time, not state.
    let _guard = CHILD_CREATION.acquire(None);
    body()
}

/// Held for the whole of a banded child's creation, so that there is one at a
/// time, and for nothing else: admission reads the disk and can block. Two overlapping would cost what [`CHILD_CREATION`] prevents: the
/// second child, itself waiting for a processor before its exec, would hold a
/// copy of the first one's pipe ends until it got one. A child outside the
/// band execs at once, so one created meanwhile holds its copies only until
/// then. A banded child forked between a terminal's `openpty` and its
/// `spawn_command` keeps the slave until its exec, so that terminal's end can
/// be reported late, but no later than the terminal could have started had it
/// waited. Always taken before [`CHILD_CREATION`].
#[cfg(any(target_os = "macos", all(test, unix)))]
static BANDED_CREATION: Mutex<()> = Mutex::new(());

/// The flag a banded child sets once it exists, in memory shared across the
/// fork. One for the process, because [`BANDED_CREATION`] allows one banded
/// creation at a time. `None` if the page could not be mapped: the lock is then
/// held until the child has reached exec, as for any other child.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn forked_flag() -> Option<&'static AtomicBool> {
    static FLAG: std::sync::OnceLock<Option<&'static AtomicBool>> = std::sync::OnceLock::new();
    *FLAG.get_or_init(|| {
        // SAFETY: a fresh anonymous mapping; no memory of ours is involved.
        let page = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                std::mem::size_of::<AtomicBool>(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if page == libc::MAP_FAILED {
            log::warn!(
                target: "procguard",
                "no shared page for background children, so starting one can hold up other processes: {}",
                io::Error::last_os_error()
            );
            return None;
        }
        // SAFETY: the mapping is page-aligned, zeroed (a valid `false`), at
        // least one byte long and never unmapped.
        Some(unsafe { &*page.cast::<AtomicBool>() })
    })
}

/// [`spawn`] for a child that may wait long between its fork and its exec:
/// other processes can be created as soon as it exists. `before_exec` runs in
/// the child, after it has said so, and must be async-signal-safe.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn spawn_banded(
    cmd: &mut Command,
    label: &str,
    ownership: Ownership,
    before_exec: impl Fn() -> io::Result<()> + Send + Sync + 'static,
) -> io::Result<(Child, Registration)> {
    use std::os::unix::process::CommandExt;
    let forked = forked_flag();
    // SAFETY: the closure stores to a mapping that outlives the process image
    // and calls `before_exec`, async-signal-safe by contract. It allocates
    // nothing and takes no lock, the only things allowed between `fork` and
    // `exec`.
    unsafe {
        cmd.pre_exec(move || {
            if let Some(flag) = forked {
                flag.store(true, Ordering::Release);
            }
            before_exec()
        });
    }
    spawn_reporting_fork(cmd, label, ownership, Some(&BANDED_CREATION), forked)
}

/// `start`, asked again for a moment when it fails with "Text file busy".
///
/// Tests only: they write a program and run it at once. A child started
/// meanwhile holds a copy of every descriptor until just after its start is
/// reported here, so the file can still be open for writing in that child.
#[cfg(test)]
fn once_not_busy<T>(mut start: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    loop {
        match start() {
            Err(error)
                if error.kind() == io::ErrorKind::ExecutableFileBusy
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::yield_now();
            }
            answer => return answer,
        }
    }
}

#[cfg(not(test))]
fn once_not_busy<T>(start: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    start()
}

/// Creating a child from a [`Command`] without registering it: for tests,
/// benches and the build script's tools, which start children beside code
/// whose pipes are not yet close-on-exec.
///
/// `clippy.toml` forbids [`Command::spawn`], [`Command::output`] and
/// [`Command::status`] everywhere; production children go through [`spawn`],
/// and everything else through these, so every fork in the process takes the
/// same lock. A test that forked without it could keep another test's pipe end
/// for its lifetime — one did, and a pipe whose reader had been dropped stayed
/// writable.
pub trait LockedSpawn {
    /// [`Command::spawn`] under [`with_inheritance_lock`].
    fn spawn_locked(&mut self) -> io::Result<Child>;
    /// [`Command::output`] under [`with_inheritance_lock`], with its defaults:
    /// stdin closed, stdout and stderr captured. Unlike `output`, these replace
    /// any stdio the caller set; a caller that sets its own uses
    /// [`LockedSpawn::spawn_locked`] and waits itself.
    fn output_locked(&mut self) -> io::Result<std::process::Output>;
    /// [`Command::status`] under [`with_inheritance_lock`]: the child inherits
    /// stdio, as with `status`.
    fn status_locked(&mut self) -> io::Result<std::process::ExitStatus>;
}

/// `Command::spawn` under the lock, with the creation flags exactly as the
/// caller left them. `spawn_locked` is this after `sys::hide_console`; a
/// caller that builds its own Windows flags word spawns through
/// [`spawn_locked_with_flags`], because `hide_console` would replace it.
fn spawn_under_lock(cmd: &mut Command) -> io::Result<Child> {
    #[cfg(test)]
    let git = cmd.get_program() == "git";
    let mut spawn = || spawn_handing_over(cmd, &mut (), |_| Ok(()), |_| ());
    // The tests of what the app finds on `PATH` empty it for a moment, and it
    // belongs to the whole process: a fixture that starts `git` just then
    // finds none. The lock is free between two tries.
    #[cfg(test)]
    {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            match spawn() {
                Err(error)
                    if git
                        && error.kind() == io::ErrorKind::NotFound
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(2));
                }
                answer => return answer,
            }
        }
    }
    #[cfg(not(test))]
    spawn()
}

/// `Command::spawn` under the lock for a child that is given descriptors by
/// number. `offer` makes them inheritable and `withdraw` closes or restores our
/// side; both run under the same hold of the lock as the spawn, so no other
/// child can take them. `withdraw` always runs, also when `offer` or the spawn
/// failed.
#[allow(clippy::disallowed_methods)]
pub(crate) fn spawn_handing_over<T>(
    cmd: &mut Command,
    ends: &mut T,
    offer: impl FnOnce(&mut T) -> io::Result<()>,
    withdraw: impl FnOnce(&mut T),
) -> io::Result<Child> {
    with_inheritance_lock(|| {
        let spawned = offer(ends).and_then(|()| once_not_busy(|| cmd.spawn()));
        withdraw(ends);
        spawned
    })
}

/// [`LockedSpawn::spawn_locked`] for a caller with creation flags of its own
/// (`CREATE_BREAKAWAY_FROM_JOB`, `DETACHED_PROCESS`): spawns `cmd` under the
/// lock with `flags` plus the seam's console flag.
///
/// `spawn_locked` owns the whole flags word (`std` has no getter, so the seam
/// cannot read back what a caller set and `creation_flags` replaces it), and
/// a `creation_flags` call before it is silently discarded. This is the one
/// place a caller's flags and `sys::console_flags` are composed; the flags
/// stay on `cmd` afterwards, like any `creation_flags` call.
#[cfg(windows)]
pub fn spawn_locked_with_flags(cmd: &mut Command, flags: u32) -> io::Result<Child> {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(flags | sys::console_flags());
    spawn_under_lock(cmd)
}

impl LockedSpawn for Command {
    /// Owns the creation flags on Windows: they are reset to the console flag
    /// alone, so a caller with flags of its own uses
    /// [`spawn_locked_with_flags`] instead.
    fn spawn_locked(&mut self) -> io::Result<Child> {
        sys::hide_console(self);
        spawn_under_lock(self)
    }

    fn output_locked(&mut self) -> io::Result<std::process::Output> {
        self.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        self.spawn_locked()?.wait_with_output()
    }

    fn status_locked(&mut self) -> io::Result<std::process::ExitStatus> {
        self.spawn_locked()?.wait()
    }
}

/// Runs `program` with inherited stdio under the inheritance lock and returns
/// its exit status. Used by the unified `waylode worktree` CLI passthrough.
pub fn run_passthrough(
    program: &std::path::Path,
    args: &[std::ffi::OsString],
) -> io::Result<ExitStatus> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());
    cmd.status_locked()
}

/// Spawns `program` detached (null stdio, unregistered from the quit sweep)
/// under the inheritance lock and returns its PID. Used by `waylode open`.
///
/// Meant to outlive this process. Nothing here puts it in a job, but the
/// terminal `waylode open` was run from may itself be inside someone's job, so
/// on Windows the child asks to break away from it and, where that job forbids
/// breakaway (the spawn is refused with access denied), starts inside it
/// instead: starting contained beats not starting.
pub fn spawn_detached(program: &std::path::Path, args: &[std::ffi::OsString]) -> io::Result<u32> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let child = sys::spawn_outliving(&mut cmd)?;
    Ok(child.id())
}

/// Sends SIGTERM to a single external process `pid` through `procguard::signal`,
/// confirming its start time identity first so PID 0/1/self/reused PIDs are refused.
#[cfg(unix)]
pub fn terminate_process(pid: u32, who: &str) -> io::Result<()> {
    let pid_i32 = i32::try_from(pid).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("pid {pid} does not fit a pid_t"),
        )
    })?;
    let started_us = identity_of(pid_i32).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("pid {pid} is not running or its start time could not be read"),
        )
    })?;
    signal::signal_process(pid_i32, started_us, &identity_of, libc::SIGTERM, who)
}

#[cfg(not(unix))]
pub fn terminate_process(_pid: u32, _who: &str) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process SIGTERM termination is only supported on Unix",
    ))
}

/// The most a secret handed to a child through [`pipe_holding`] may be. The
/// payload is written before the child exists, so it must fit in the pipe's
/// buffer (16 KiB is the smallest either platform gives a new pipe).
#[cfg(unix)]
pub const PIPED_SECRET_MAX: usize = 16 * 1024;

/// A pipe already holding `payload`, its write end closed, returned as the read
/// end: a child that reads it gets exactly `payload` and then end-of-file.
///
/// This is how a secret reaches a child without entering its environment,
/// which other processes of the same user can read (`ps eww`, and a sandboxed
/// lane's `sysctl KERN_PROCARGS2` on macOS). The read end is close-on-exec, so
/// no child inherits it by accident; [`inherit_fd_at`] is the one way to hand
/// it to a chosen child. Both ends are made close-on-exec under
/// [`with_inheritance_lock`], so a process created on another thread cannot
/// keep the write end open and stop the reader seeing end-of-file. Fails
/// without writing anything when `payload` exceeds [`PIPED_SECRET_MAX`].
#[cfg(unix)]
pub fn pipe_holding(payload: &[u8]) -> io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::{FromRawFd, OwnedFd};
    if payload.len() > PIPED_SECRET_MAX {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the secret is larger than a pipe is guaranteed to hold",
        ));
    }
    let mut ends: [libc::c_int; 2] = [-1; 2];
    let mut written = Ok(());
    // Written and closed under the same hold: a background child forked in
    // between would keep the write end until its exec, and the reader would
    // see no end-of-file until then.
    let made = sys::cloexec_pipe(&mut ends, |ends| {
        // SAFETY: a fresh descriptor nothing else owns; closed on return.
        let write = unsafe { OwnedFd::from_raw_fd(ends[1]) };
        written = sys::write_all_nonblocking(&write, payload);
    });
    if !made {
        let why = io::Error::last_os_error();
        for fd in ends.into_iter().filter(|fd| *fd >= 0) {
            // SAFETY: a descriptor `pipe` just made, handed to no one.
            unsafe { libc::close(fd) };
        }
        return Err(why);
    }
    // SAFETY: `cloexec_pipe` succeeded, so this is a fresh descriptor that
    // nothing else owns.
    let read = unsafe { OwnedFd::from_raw_fd(ends[0]) };
    written?;
    // Out of the 0..=2 range a closed stdio would leave free, and so never the
    // number a child's own stdio or [`inherit_fd_at`] target is about to take.
    // `F_DUPFD_CLOEXEC` is atomic, so the copy has no unprotected window.
    // SAFETY: plain fcntl on a descriptor we own.
    let high = unsafe {
        libc::fcntl(
            std::os::fd::AsRawFd::as_raw_fd(&read),
            libc::F_DUPFD_CLOEXEC,
            10,
        )
    };
    if high < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `high` is a fresh descriptor from `F_DUPFD_CLOEXEC`.
    let read = unsafe { OwnedFd::from_raw_fd(high) };
    Ok(read)
}

/// Makes `fd` the child's descriptor number `target` (clearing close-on-exec
/// on that one number) and nothing else of the parent's. The `Command` owns
/// `fd`: dropping the command closes the parent's copy, which a caller should
/// do as soon as `spawn` has returned.
#[cfg(unix)]
pub fn inherit_fd_at(cmd: &mut Command, fd: std::os::fd::OwnedFd, target: std::os::fd::RawFd) {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    let source = fd.as_raw_fd();
    // SAFETY: the closure makes one async-signal-safe `dup2` and builds an
    // `io::Error` from an errno, allocating nothing and taking no lock. It
    // holds `fd` only so the descriptor outlives the command.
    unsafe {
        cmd.pre_exec(move || {
            let _owned = &fd;
            if libc::dup2(source, target) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Spawns `cmd` as a killable process group and registers the result.
///
/// This is the only supported way to start a child that must not outlive us;
/// preparing the command and registering it are one decision, and splitting
/// them into two calls is how half of them get forgotten.
///
/// Fails with [`io::ErrorKind::Interrupted`] once [`reap_all`] has run. The
/// check is made twice on purpose: once before the fork, which handles the
/// ordinary case cheaply, and once after registering, which is the only way to
/// catch a caller that passed the first check while the sweep was taking its
/// snapshot. A child caught by the second check is killed and reaped here
/// rather than handed back, because its caller is about to be told the spawn
/// did not happen.
///
/// Fails with [`io::ErrorKind::NotFound`] and the reason in words for a program
/// that was looked for and is not started, see
/// [`crate::engine::process::not_startable`].
///
/// `ownership` has no default, on purpose: whether a child dies with this
/// process is a decision each caller makes. On Windows an
/// [`Ownership::Owned`] child starts suspended, is assigned to a kill-on-close
/// Job Object of its own and is then resumed, so nothing it starts can be
/// outside the job; it is never handed back suspended. A child that cannot be
/// put in a job (an outer job that forbids nesting) still runs, and is counted
/// in [`containment`]. For that the seam owns the creation flags of an owned
/// child: it sets `CREATE_SUSPENDED` (plus `CREATE_NO_WINDOW` when this
/// process has no console) for the spawn, and takes `CREATE_SUSPENDED` off
/// again afterwards.
pub fn spawn(
    cmd: &mut Command,
    label: &str,
    ownership: Ownership,
) -> io::Result<(Child, Registration)> {
    spawn_reporting_fork(cmd, label, ownership, None, None)
}

/// [`spawn`], naming the lock that keeps creations of this kind apart and the
/// flag the child will set once it exists, if there are any (`spawn_banded`).
fn spawn_reporting_fork(
    cmd: &mut Command,
    label: &str,
    ownership: Ownership,
    one_at_a_time: Option<&'static Mutex<()>>,
    forked: Option<&'static AtomicBool>,
) -> io::Result<(Child, Registration)> {
    if shutting_down() {
        return Err(refused(label));
    }
    if let Some(why) = crate::engine::process::not_startable(cmd.get_program()) {
        return Err(io::Error::new(io::ErrorKind::NotFound, why));
    }
    // Held until after the spawn: admission pins the directory the child will
    // run in, and releasing that pin before `spawn` would hand the resolution
    // back to the path it was checked against.
    let _admitted = crate::repository_trust::check_command(cmd)
        .map_err(|error| io::Error::new(io::ErrorKind::PermissionDenied, TrustRefused(error)))?;
    sys::prepare(cmd, ownership);
    // The seam every production child passes through: the one call to
    // `Command::spawn` that `clippy.toml` permits outside `LockedSpawn`.
    #[allow(clippy::disallowed_methods)]
    let (born, spawned) = {
        // Taken after admission. Declared first, so it is released last.
        let _one_at_a_time = one_at_a_time.map(lock);
        let _guard = CHILD_CREATION.acquire(forked);
        let before = wall_us();
        let spawned = once_not_busy(|| cmd.spawn());
        ((before, wall_us()), spawned)
    };
    // Before the `?`: a spawn that failed must not leave a reused command
    // starting its next child suspended.
    sys::after_spawn(cmd, ownership);
    let mut child = spawned?;
    let job = sys::adopt(&mut child, label, ownership)?;
    let slot: Slot = Arc::new(Entry {
        label: label.to_string(),
        pid: Mutex::new(Some(child.id())),
        kill_failures: AtomicU32::new(0),
        born,
        job,
    });
    let key = next_key();
    lock(registry()).insert(key, Arc::clone(&slot));
    let registration = Registration { key, slot };
    if shutting_down() {
        let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
        return Err(refused(label));
    }
    Ok((child, registration))
}

/// [`spawn`] for a child that must run in the macOS background band: lowest CPU
/// scheduling priority, throttled disk I/O, and throttled network I/O for
/// sockets it opens afterwards. Elsewhere it is [`spawn`].
///
/// The caller decides *whether* — `engine::process` does, from the admission
/// class, which is the single source of truth for "this work may be starved".
/// This function never looks at who is asking, so a child it is not called for
/// is never touched.
///
/// The band is entered by the child itself, in a `pre_exec` hook, before it
/// execs. That is the only place it can be entered reliably. An exec creates a
/// new task that copies the band from the old one when it is created and swaps
/// in later, so a `setpriority` aimed at the child's pid from the parent after
/// the spawn returns 0 yet marks the task about to be discarded whenever it
/// lands between the two points — `sh -c` and the `git` shims exec at once, so
/// it did, and the child then ran at the normal priority for good.
/// `getpriority` answers only for the caller's own pid, so the parent cannot
/// read the band back to notice. Set in the child before exec, every later exec
/// and fork inherits it, and nothing is left for the parent to get to in time.
/// (A new image can read as a higher priority than the band for its first few
/// milliseconds, 46 and 31 seen on a loaded host, before `ps` shows the band;
/// the tests wait for that rather than treat it as the child being outside it.)
///
/// The hook is `setpriority(PRIO_DARWIN_PROCESS, 0, PRIO_DARWIN_BG)`, and what
/// it may do between `fork` and `exec` was read from the disassembly of this
/// host's `libsystem_kernel`: `__setpriority` is `mov x16, #0x60; svc #0x80`
/// plus `cerror_nocancel` on failure, and the `setpriority` wrapper only does
/// more when `which == PRIO_DARWIN_THREAD`. A bare syscall, so
/// async-signal-safe; the closure allocates nothing, takes no lock and reads
/// only what it captured.
///
/// A spawn whose child cannot enter the band **fails**, with "could not enter
/// the background band: <errno>" (`band_refusal` says so). A child silently
/// running in the normal band is exactly the defect this replaced, and a
/// refused demotion is not one a user can act on later. The hook's errno is the
/// only thing `std` carries out of a failed `pre_exec`, so it travels tagged
/// (`BAND_ERRNO_TAG`): a missing `git` (ENOENT from the exec) and a refused
/// band (any errno) are then told apart for every errno, and neither reads as
/// the other.
///
/// The price: a `pre_exec` hook disqualifies the command from `std`'s
/// `posix_spawn` fast path, so a background child is produced by `fork` +
/// `exec` (`benches/process_spawn.rs` measures it, in interleaved rows). A
/// command that already carries admission's `fchdir` hook for a directory
/// others can rename in pays nothing more for that. `fork` pays per VM-map
/// entry, not per byte, and a foreground spawn waits behind it (behind the
/// fork only, not the child's exec: see `CreationLock`): about 1 ms per background
/// spawn measured here, an estimated ~9 ms at a GUI process's ~8,000 entries
/// (`benches/adv_w4b_fork_aftermath.rs`). The owner accepted that cost on
/// 2026-10-29 (ft-b597add5).
///
/// A sandbox that denies `system-sched` (a seatbelt profile without it) makes
/// the hook fail with EPERM, so every background-class command fails there
/// with the reason above rather than running unbanded.
///
/// **The hook stays on `cmd`.** `std` keeps `pre_exec` closures on the
/// `Command`, so a later `spawn` of the same command starts banded, and a
/// second `spawn_background` stacks a second hook. Build a fresh `Command` for
/// each spawn; no production caller reuses one
/// (`adv_w4b_the_band_hook_stays_on_a_reused_command` pins the behaviour).
///
/// A `posix_spawn` attribute was checked first and does not substitute. On this
/// SDK `posix_spawnattr_set_qos_class_np` is public (`<pthread/spawn.h>`, macOS
/// 10.10, `QOS_CLASS_BACKGROUND` accepted) and a spawn with it reads `ps` pri 4
/// through exec and fork, but it is a QoS clamp, not the Darwin background
/// state: the child reads `getpriority(PRIO_DARWIN_PROCESS, 0) == 0`, where the
/// hook's child reads 1. `POSIX_SPAWN_DARWIN_BG` and the other background
/// attributes are absent from the public headers. And `std::process::Command`
/// cannot carry a `posix_spawnattr_t` at all, so using one would mean a second,
/// hand-written spawn seam beside this one.
#[cfg(target_os = "macos")]
pub fn spawn_background(
    cmd: &mut Command,
    label: &str,
    ownership: Ownership,
) -> io::Result<(Child, Registration)> {
    spawn_with_band_hook(cmd, label, ownership, band_hook())
}

/// [`spawn_background`] on a platform with no background band.
#[cfg(not(target_os = "macos"))]
pub fn spawn_background(
    cmd: &mut Command,
    label: &str,
    ownership: Ownership,
) -> io::Result<(Child, Registration)> {
    spawn(cmd, label, ownership)
}

/// What the child runs to enter the band, as the errno it failed with. A plain
/// `fn` so the closure that carries it owns nothing to free in the forked child.
#[cfg(target_os = "macos")]
type BandHook = fn() -> Result<(), libc::c_int>;

/// Added to the errno of a failed band hook on its way out of the child. The
/// forked child cannot tell the parent anything but an errno (`std` writes the
/// `pre_exec` error's raw OS code down a pipe, and the parent rebuilds an
/// `io::Error` from it), and a real errno is below this bit, so
/// [`explain_band_failure`] can read the tag as "this came from the band hook".
#[cfg(target_os = "macos")]
const BAND_ERRNO_TAG: libc::c_int = 0x1000;

/// `setpriority(PRIO_DARWIN_PROCESS, 0, PRIO_DARWIN_BG)`: the calling process,
/// which is the child between `fork` and `exec`. Async-signal-safe, see
/// [`spawn_background`].
#[cfg(target_os = "macos")]
fn enter_band() -> Result<(), libc::c_int> {
    // SAFETY: a plain syscall on integers; no pointers.
    let rc = unsafe { libc::setpriority(libc::PRIO_DARWIN_PROCESS, 0, libc::PRIO_DARWIN_BG) };
    if rc == 0 {
        return Ok(());
    }
    Err(io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EINVAL))
}

#[cfg(target_os = "macos")]
fn band_hook() -> BandHook {
    #[cfg(test)]
    if let Some(hook) = BAND_HOOK_OVERRIDE.get() {
        return hook;
    }
    enter_band
}

#[cfg(all(test, target_os = "macos"))]
thread_local! {
    static BAND_HOOK_OVERRIDE: std::cell::Cell<Option<BandHook>> =
        const { std::cell::Cell::new(None) };
}

/// The calling thread's [`with_band_hook`] override, for helpers that hop
/// threads and carry it across.
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn current_band_hook() -> Option<BandHook> {
    BAND_HOOK_OVERRIDE.get()
}

/// Runs `body` with every background spawn on this thread using `hook` in the
/// child instead of the real band, so a test can make the band fail without
/// depending on the OS refusing it.
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn with_band_hook<T>(hook: BandHook, body: impl FnOnce() -> T) -> T {
    let _restore = std::mem::DropGuard::new(BAND_HOOK_OVERRIDE.replace(Some(hook)), |prev| {
        BAND_HOOK_OVERRIDE.set(prev);
    });
    body()
}

#[cfg(target_os = "macos")]
fn spawn_with_band_hook(
    cmd: &mut Command,
    label: &str,
    ownership: Ownership,
    hook: BandHook,
) -> io::Result<(Child, Registration)> {
    // `hook` makes only async-signal-safe calls and allocates nothing, and an
    // `io::Error` built from an integer allocates nothing either.
    spawn_banded(cmd, label, ownership, move || {
        hook().map_err(|errno| io::Error::from_raw_os_error(BAND_ERRNO_TAG | errno))
    })
    .map_err(explain_band_failure)
}

/// The band refusal carried inside the `io::Error` of a spawn whose child could
/// not enter the background band. Its kind is `Other` whatever the errno was:
/// an `ENOENT` from `setpriority` must not read as a missing program.
#[derive(Debug)]
#[cfg(target_os = "macos")]
struct BandRefused(io::Error);

#[cfg(target_os = "macos")]
impl std::fmt::Display for BandRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "could not enter the background band: {}", self.0)
    }
}

#[cfg(target_os = "macos")]
impl std::error::Error for BandRefused {}

/// Reads the tag off a failed spawn's errno: the band refusal when the child's
/// hook failed, the error untouched for any other failure.
#[cfg(target_os = "macos")]
fn explain_band_failure(error: io::Error) -> io::Error {
    match error.raw_os_error() {
        Some(raw) if raw & BAND_ERRNO_TAG != 0 => io::Error::other(BandRefused(
            io::Error::from_raw_os_error(raw & !BAND_ERRNO_TAG),
        )),
        _ => error,
    }
}

/// Whether a failed spawn failed because its child could not enter the
/// background band ([`spawn_background`]). Production reads the refusal as the
/// spawn error's own text; the tests ask it as a fact.
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn band_refusal(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.downcast_ref::<BandRefused>().is_some())
}

/// The scheduler priority `ps -o pri` reports for `pid`. `getpriority(2)` only
/// answers background state for the caller's own pid, so a child is read with
/// `ps`; the background band shows as the lowest value (4), default as 31.
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn scheduler_priority_of(pid: u32) -> Option<i32> {
    let out = Command::new("/bin/ps")
        .args(["-o", "pri=", "-p", &pid.to_string()])
        .output_locked()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// What one [`reap_all`] did, in terms that separate what it verified from
/// what it could not.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Sweep {
    /// Children that exited within [`CHILD_GRACE`] of being asked to.
    pub stopped_when_asked: usize,
    /// Children still alive after the grace window, killed outright.
    pub force_killed: usize,
    /// Registered children that had already exited when the sweep reached them.
    pub already_gone: usize,
    /// Entries whose lock could not be taken inside [`ENTRY_LOCK_BUDGET`].
    /// **Not swept** — listed so an unswept child is never counted as a swept
    /// one.
    pub busy: Vec<String>,
    /// Entries whose kill syscall failed for a reason other than "no such
    /// process". Also not swept.
    pub failed: Vec<String>,
    /// Entries whose kill failed [`MAX_KILL_ATTEMPTS`] times, after which the
    /// pid was forgotten. The child may still be running; this is the record
    /// that it is no longer being retried. Each is also listed in `failed`.
    pub abandoned: Vec<String>,
    /// Owned children this process started, over its whole life, that could
    /// not be put in a Job Object (Windows). The sweep still reached the ones
    /// that were registered; this is how many trees a crash would have
    /// orphaned. Always 0 where process groups do the containing.
    pub never_contained: u64,
}

impl Sweep {
    /// True when every registered child was accounted for.
    pub fn is_complete(&self) -> bool {
        self.busy.is_empty() && self.failed.is_empty()
    }

    pub fn describe(&self) -> String {
        let mut parts = vec![format!(
            "children: {} stopped when asked, {} force-killed, {} already exited",
            self.stopped_when_asked, self.force_killed, self.already_gone
        )];
        if !self.busy.is_empty() {
            parts.push(format!("NOT swept (owner busy): {}", self.busy.join(", ")));
        }
        if !self.failed.is_empty() {
            parts.push(format!(
                "NOT swept (kill failed): {}",
                self.failed.join(", ")
            ));
        }
        if !self.abandoned.is_empty() {
            parts.push(format!(
                "ABANDONED after {MAX_KILL_ATTEMPTS} failed kills (may still be running): {}",
                self.abandoned.join(", ")
            ));
        }
        if self.never_contained > 0 {
            parts.push(format!(
                "{} children were never contained",
                self.never_contained
            ));
        }
        parts.join("; ")
    }
}

/// Takes down every registered child, and everything those children forked.
///
/// Ask-then-kill where the platform can ask (Unix: SIGTERM, then SIGKILL after
/// `grace`), a single tree kill where it cannot (Windows). Returns immediately
/// when nothing is registered, so calling it on a clean exit path costs
/// nothing.
///
/// **Terminal.** It closes [`spawn`] permanently before it looks at anything,
/// so every later spawn fails. Call it only from a path that is about to end
/// the process; there is deliberately no way to reopen the seam, because a
/// shutdown that can be cancelled is a shutdown that can be half-done.
pub fn reap_all(grace: Duration) -> Sweep {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    let slots: Vec<Slot> = lock(registry()).values().cloned().collect();
    let mut swept = sweep(&slots, grace);
    swept.never_contained = LEDGER.uncontained.load(Ordering::Relaxed);
    swept
}

/// One slot's outcome from the ask pass, carried into the kill pass so nothing
/// is counted twice.
enum Ask {
    /// Signal delivered; this pid still has to be checked.
    Pending(u32),
    /// Owner had already reaped it, or its group was gone.
    Gone,
    /// Could not take the lock, so nothing was asked of it.
    Busy,
    /// The platform has no graceful step; the kill pass decides everything.
    NotSupported,
}

/// What [`Registration::kill_tree`] did to a child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KillOutcome {
    /// A kill was sent (to the group or straight to the child), so the child
    /// becomes collectable and a blocking wait ends.
    Delivered,
    /// The signal guard refused the kill and the direct backstop was withheld:
    /// nothing is coming to end the child.
    Refused,
    /// The pid was already cleared, so nothing was signalled; the following
    /// wait is on a child that is already collected or collectable.
    NothingToKill,
}

impl KillOutcome {
    /// Whether the reap that follows must give up after a bound instead of
    /// blocking: only when the kill was refused.
    fn bounds_reap(self) -> bool {
        self == Self::Refused
    }
}

/// What one attempt to kill a registered child's group came to.
enum Attempt {
    /// The kill ran: `true` when it reached a live member, `false` when the
    /// group had nothing left to signal. Either way the pid is finished with.
    Done(bool),
    /// Nothing was signalled and the pid stays recorded for another attempt.
    Kept(String),
    /// Nothing was signalled and the pid must be forgotten: the retries ran
    /// out, or a retry could not prove the pid is still the same process.
    Abandoned(String),
}

/// The start time of `pid` as the OS reports it, in microseconds.
#[cfg(unix)]
fn identity_of(pid: i32) -> Option<u64> {
    crate::sysload::procscan::probe_one(pid).map(|facts| facts.start_us)
}

/// Whether the process now holding `pid` started inside `born` (see
/// [`Entry::born`]): the rule for signalling a pid whose earlier kill failed.
/// An empty window, a start time outside it and an unreadable one all refuse.
#[cfg(unix)]
fn confirm_same_process(pid: u32, born: (u64, u64)) -> io::Result<()> {
    let pid = i32::try_from(pid).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("pid {pid} does not fit a pid_t"),
        )
    })?;
    signal::vet_spawn_window(
        pid,
        born,
        START_SLACK_US,
        signal::Me::current(),
        &identity_of,
    )
}

/// Windows has no start-time read on this path (`probe_one` has no scan
/// there), so a pid cannot be confirmed; a failed kill is never kept for one.
#[cfg(not(unix))]
fn confirm_same_process(_pid: u32, _born: (u64, u64)) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "this platform cannot read a process start time",
    ))
}

/// Whether a failed kill was the guard declining the pid, as opposed to the
/// system call failing.
fn is_refusal(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        signal::is_refusal(error)
    }
    #[cfg(not(unix))]
    {
        error.kind() == io::ErrorKind::InvalidInput
    }
}

/// Kills `pid`'s group on behalf of `slot`, owning the retry policy that
/// [`sweep`] and [`Registration`]'s drop share. The caller holds the entry's
/// pid lock and applies the outcome to the pid.
///
/// The first attempt is the module's long-standing behaviour: the group guard
/// vets the pid and the signal goes out. After a failed kill the pid is kept,
/// so every later attempt must first prove the process holding it is still the
/// one this module spawned (its start time falls in the spawn window), and
/// signals nothing otherwise. Without a
/// start-time read (Windows) a failed kill is not kept at all.
fn attempt_kill(slot: &Entry, pid: u32) -> Attempt {
    let label = &slot.label;
    if slot.kill_failures.load(Ordering::Relaxed) > 0 {
        if let Err(why) = confirm_same_process(pid, slot.born) {
            let entry = format!("{label} ({pid}): not retried, identity not confirmed: {why}");
            log::error!(target: "procguard", "abandoning pid {pid} for {label}: {why}");
            return Attempt::Abandoned(entry);
        }
    }
    let killed = sys::force_kill(pid, label);
    // The job closes with kill-on-close intact whatever the tree kill said:
    // it is the one kill here that does not depend on finding the pid.
    slot.job.kill();
    let error = match killed {
        Ok(signalled) => return Attempt::Done(signalled),
        Err(error) => error,
    };
    let kind = if is_refusal(&error) {
        "refused"
    } else {
        "kill failed"
    };
    let entry = format!("{label} ({pid}): {kind}: {error}");
    if !sys::CAN_CONFIRM_IDENTITY {
        log::error!(target: "procguard", "abandoning pid {pid} for {label}: {kind}: {error}");
        return Attempt::Abandoned(format!(
            "{entry} (not retried: this platform cannot confirm the pid is still the same process)"
        ));
    }
    let attempts = slot.kill_failures.fetch_add(1, Ordering::Relaxed) + 1;
    if attempts >= MAX_KILL_ATTEMPTS {
        log::error!(
            target: "procguard",
            "abandoning pid {pid} for {label} after {attempts} failed kills: {kind}: {error}"
        );
        return Attempt::Abandoned(entry);
    }
    Attempt::Kept(entry)
}

fn sweep(slots: &[Slot], grace: Duration) -> Sweep {
    let mut sweep = Sweep::default();
    if slots.is_empty() {
        return sweep;
    }

    let mut asked: Vec<Ask> = Vec::with_capacity(slots.len());
    if sys::CAN_ASK_TO_STOP {
        for slot in slots {
            asked.push(match try_lock_for(&slot.pid, ENTRY_LOCK_BUDGET) {
                None => Ask::Busy,
                Some(pid) => match *pid {
                    None => Ask::Gone,
                    // A pid whose kill already failed is not asked anything:
                    // the ask is a signal too, and only the kill pass confirms
                    // the process is still the one we spawned.
                    Some(_) if slot.kill_failures.load(Ordering::Relaxed) > 0 => Ask::NotSupported,
                    Some(pid) => match sys::request_stop(pid, &slot.label) {
                        Ok(true) => Ask::Pending(pid),
                        Ok(false) => Ask::Gone,
                        Err(e) => {
                            sweep.failed.push(format!("{} ({pid}): {e}", slot.label));
                            Ask::Gone
                        }
                    },
                },
            });
        }
        let pending: Vec<(&Slot, u32)> = slots
            .iter()
            .zip(&asked)
            .filter_map(|(slot, a)| match a {
                Ask::Pending(pid) => Some((slot, *pid)),
                _ => None,
            })
            .collect();
        wait_out_grace(&pending, grace);
    } else {
        asked.resize_with(slots.len(), || Ask::NotSupported);
    }

    for (slot, asked) in slots.iter().zip(asked) {
        // An entry the ask pass could not reach is reported once, from here,
        // and only if the kill pass cannot reach it either.
        let Some(mut pid_slot) = try_lock_for(&slot.pid, ENTRY_LOCK_BUDGET) else {
            sweep.busy.push(slot.label.clone());
            continue;
        };
        let Some(pid) = *pid_slot else {
            match asked {
                // Reaped by its owner inside the grace window: it stopped
                // because we asked.
                Ask::Pending(_) => sweep.stopped_when_asked += 1,
                _ => sweep.already_gone += 1,
            }
            continue;
        };
        match attempt_kill(slot, pid) {
            Attempt::Done(true) => {
                match asked {
                    // Still there after being asked and given the grace window.
                    Ask::Pending(_) => sweep.force_killed += 1,
                    Ask::NotSupported => sweep.force_killed += 1,
                    // The ask pass could not lock it, so this is its first signal.
                    Ask::Busy => sweep.force_killed += 1,
                    Ask::Gone => sweep.already_gone += 1,
                }
                *pid_slot = None;
            }
            // Nothing left to signal (ESRCH/EPERM, or the Windows non-zero
            // status, which cannot tell "not found" from a failure): the group
            // is gone, so stop treating the pid as ours and a later sweep
            // cannot signal a recycled one.
            Attempt::Done(false) => {
                match asked {
                    Ask::Pending(_) => sweep.stopped_when_asked += 1,
                    _ => sweep.already_gone += 1,
                }
                *pid_slot = None;
            }
            Attempt::Kept(entry) => sweep.failed.push(entry),
            Attempt::Abandoned(entry) => {
                sweep.abandoned.push(entry.clone());
                sweep.failed.push(entry);
                *pid_slot = None;
            }
        }
    }

    sweep
}

/// Waits up to `grace` for everything we asked to stop to actually stop.
///
/// Settled means one of two things, and the owner's answer is the better one:
///
/// * its owner reaped it, which clears the recorded pid, or
/// * the OS says nothing in its group can be signalled any more.
///
/// The OS answer alone is not enough, because the two platforms disagree about
/// a child that has exited but not been reaped: macOS reports its group as
/// unsignalable, Linux happily reports it as still there. Watching the
/// registry instead makes the common case — the owning thread reaping a `git`
/// that stopped when asked — end the wait promptly on both.
fn wait_out_grace(pending: &[(&Slot, u32)], grace: Duration) {
    if pending.is_empty() {
        return;
    }
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        let settled = pending.iter().all(|(slot, pid)| match slot.pid.try_lock() {
            Ok(recorded) => recorded.is_none() || !sys::is_alive(*pid),
            // Its owner is mid-reap: not settled yet, and not ours to guess at.
            Err(TryLockError::WouldBlock) => false,
            Err(TryLockError::Poisoned(p)) => p.into_inner().is_none() || !sys::is_alive(*pid),
        });
        if settled {
            return;
        }
        std::thread::sleep(LIVENESS_POLL);
    }
}

fn try_lock_for(pid: &Mutex<Option<u32>>, budget: Duration) -> Option<MutexGuard<'_, Option<u32>>> {
    let deadline = Instant::now() + budget;
    loop {
        match pid.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(p)) => return Some(p.into_inner()),
            Err(TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

/// Whether this platform delivers termination events that
/// [`install_signal_handlers`] can arm: Unix signals, or Windows console
/// control events. A start that arms nothing here has lost a guarantee another
/// start could have had.
pub const SIGNALS_SUPPORTED: bool = cfg!(any(unix, windows));

/// Console control events, as the numbers `SetConsoleCtrlHandler` passes its
/// routine. Spelt out here so the mapping is testable on every host;
/// `sys::tests` on Windows pins them to `windows-sys`.
const CTRL_C_EVENT: u32 = 0;
const CTRL_BREAK_EVENT: u32 = 1;
const CTRL_CLOSE_EVENT: u32 = 2;
const CTRL_LOGOFF_EVENT: u32 = 5;
const CTRL_SHUTDOWN_EVENT: u32 = 6;

/// One console control event, as the shutdown path sees it.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ConsoleEvent {
    name: &'static str,
    /// The signal number the same event would be on Unix, so the exit status
    /// (`128 + signo`) means the same thing to a supervisor on both.
    signo: i32,
    /// Windows ends the process as soon as the routine returns for these (and
    /// after a few seconds regardless), so the routine must not return before
    /// the shutdown has run. CTRL_C and CTRL_BREAK carry no such deadline.
    must_finish: bool,
}

/// Every event [`install_signal_handlers`] arms on Windows, in the order it
/// reports them.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
const CONSOLE_EVENTS: [(u32, ConsoleEvent); 5] = [
    (
        CTRL_C_EVENT,
        ConsoleEvent {
            name: "CTRL_C",
            signo: 2,
            must_finish: false,
        },
    ),
    // SIGBREAK is 21 in the Windows C runtime.
    (
        CTRL_BREAK_EVENT,
        ConsoleEvent {
            name: "CTRL_BREAK",
            signo: 21,
            must_finish: false,
        },
    ),
    (
        CTRL_CLOSE_EVENT,
        ConsoleEvent {
            name: "CTRL_CLOSE",
            signo: 1,
            must_finish: true,
        },
    ),
    (
        CTRL_LOGOFF_EVENT,
        ConsoleEvent {
            name: "CTRL_LOGOFF",
            signo: 15,
            must_finish: true,
        },
    ),
    (
        CTRL_SHUTDOWN_EVENT,
        ConsoleEvent {
            name: "CTRL_SHUTDOWN",
            signo: 15,
            must_finish: true,
        },
    ),
];

/// The event `ctrl_type` names, or `None` for one this process does not
/// handle (which the routine must report as not handled).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn console_event(ctrl_type: u32) -> Option<ConsoleEvent> {
    CONSOLE_EVENTS
        .iter()
        .find(|(code, _)| *code == ctrl_type)
        .map(|(_, event)| *event)
}

/// What decides which console control events Windows delivers to a process,
/// read once when the handler is installed.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ConsoleHost {
    /// A console is attached. A process with none (a GUI-subsystem program, a
    /// `DETACHED_PROCESS` child) is delivered no console control event at all.
    attached: bool,
    /// `user32.dll` or `gdi32.dll` is loaded, which makes Windows treat the
    /// process as a windowed application and not deliver CTRL_LOGOFF or
    /// CTRL_SHUTDOWN to its routine. A library loaded after the install is not
    /// seen: this is what was true when the handler was armed.
    windowed: bool,
}

/// What a Windows install reports: the console events this process can be
/// delivered, or nothing, with the reason. A failed install must not describe
/// itself like a working one, and an event Windows will not deliver to this
/// process must not be listed as one that runs the sweep.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn console_guard(armed: Result<(), String>, host: ConsoleHost) -> SignalGuard {
    if let Err(why) = armed {
        return SignalGuard {
            installed: Vec::new(),
            skipped: vec![format!("console control handler: {why}")],
        };
    }
    if !host.attached {
        return SignalGuard {
            installed: Vec::new(),
            skipped: vec![
                "console control events (no console attached, so Windows delivers none; a \
                 windowed process is ended through WM_ENDSESSION instead)"
                    .to_string(),
            ],
        };
    }
    let undelivered = |event: &ConsoleEvent| {
        host.windowed && matches!(event.name, "CTRL_LOGOFF" | "CTRL_SHUTDOWN")
    };
    let installed: Vec<&'static str> = CONSOLE_EVENTS
        .iter()
        .filter(|(_, event)| !undelivered(event))
        .map(|(_, event)| event.name)
        .collect();
    let lost: Vec<&'static str> = CONSOLE_EVENTS
        .iter()
        .filter(|(_, event)| undelivered(event))
        .map(|(_, event)| event.name)
        .collect();
    let skipped = if lost.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "{} (user32.dll or gdi32.dll is loaded, and Windows does not deliver these to \
             such a process)",
            lost.join(", ")
        )]
    };
    SignalGuard { installed, skipped }
}

/// How long a shutdown's hook may run on Windows, where CTRL_CLOSE,
/// CTRL_LOGOFF and CTRL_SHUTDOWN allow the whole process about five seconds.
#[cfg_attr(not(windows), allow(dead_code))]
const CONSOLE_HOOK_DEADLINE: Duration = Duration::from_secs(2);

/// Whose child this is, which decides whether it may outlive this process.
///
/// Every [`spawn`] names one; there is no default. On Unix both get a process
/// group of their own and the difference is only what a reader is told; on
/// Windows it decides whether the child's tree is held in a kill-on-close Job
/// Object.
///
/// **What nothing checks.** `tests/spawn_seam.rs` pins the sites that say
/// `PersonLaunched`, but it reads tokens: it cannot tell that a new
/// `run_captured` call starts a GUI program. A launcher written that way is
/// `Owned`, and what it opens dies with Waylode (or sooner, if the launcher
/// itself is killed on a timeout). Review is the only catch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ownership {
    /// Ours: its tree dies with this process. `git`, the tools, the agent
    /// hosts. This includes what a long-lived owned agent starts, so a browser
    /// it opens for a login dies with Waylode unless its launcher asks to
    /// break away (the owner accepted that on 2026-12-02).
    Owned,
    /// A person opened it and expects it to stay: an editor launcher. Still
    /// registered and reaped as a launcher, never placed in a job. Carries the
    /// reason, which is logged.
    PersonLaunched(&'static str),
}

impl Ownership {
    /// Whether the child's tree is to be held so it cannot outlive this
    /// process. The one question the Windows seam asks of an ownership.
    pub fn is_contained(self) -> bool {
        matches!(self, Ownership::Owned)
    }
}

/// Whether this platform can hold a child's tree in a Job Object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobSupport {
    /// A job could be made (and was closed again).
    Available,
    /// The platform has no Job Object; process groups do this job.
    NotApplicable,
    /// A job could not be made, and why. No owned child can be contained.
    Unavailable(String),
}

/// The job this process itself was started in, which is somebody else's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OuterJob {
    /// This process is in no job.
    None,
    /// It is in one (an IDE terminal, a CI runner, a service host), with these
    /// two of its limits.
    Present {
        kill_on_close: bool,
        breakaway_ok: bool,
    },
    /// Whether it is in one, or that job's limits, could not be read.
    Unreadable(String),
}

/// What [`containment`] found: whether owned children can be contained, and
/// how many were and were not so far. A count, so that "could not be
/// contained" never reads like "was".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Containment {
    pub jobs: JobSupport,
    pub outer: OuterJob,
    /// Owned children placed in a job of their own.
    pub contained: u64,
    /// Owned children that run outside any job of ours: a crash or force-kill
    /// of this process orphans their trees.
    pub uncontained: u64,
    /// Children started [`Ownership::PersonLaunched`], left out on purpose.
    pub person_launched: u64,
    /// Why the most recent uncontained child could not be contained.
    pub last_error: Option<String>,
}

impl Containment {
    /// True when owned children are being contained: jobs can be made and no
    /// spawn so far went without one.
    pub fn is_active(&self) -> bool {
        self.jobs == JobSupport::Available && self.uncontained == 0
    }

    /// A warning only where the guarantee is absent, for all children or for
    /// some, or where an outer job will take what a person opened; the rest is
    /// information.
    pub fn log_level(&self) -> log::Level {
        let outer_kills = matches!(
            self.outer,
            OuterJob::Present {
                kill_on_close: true,
                breakaway_ok: false
            }
        );
        if matches!(self.jobs, JobSupport::Unavailable(_)) || self.uncontained > 0 || outer_kills {
            log::Level::Warn
        } else {
            log::Level::Info
        }
    }

    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        match &self.jobs {
            JobSupport::NotApplicable => {
                return "no job object on this platform; spawned children are process-group leaders"
                    .to_string();
            }
            JobSupport::Available => parts.push(format!(
                "each owned child gets a kill-on-close job object of its own, so its tree dies \
                 with this process ({} contained so far, {} opened for a person and left out)",
                self.contained, self.person_launched
            )),
            JobSupport::Unavailable(why) => parts.push(format!(
                "owned children are NOT contained, so a crash or force-kill of this process \
                 orphans them: {why}"
            )),
        }
        if self.uncontained > 0 {
            parts.push(format!(
                "{} owned children are NOT contained (last: {})",
                self.uncontained,
                self.last_error.as_deref().unwrap_or("no reason recorded")
            ));
        }
        match &self.outer {
            OuterJob::None => {}
            OuterJob::Present {
                kill_on_close: true,
                breakaway_ok: false,
            } => parts.push(
                "this process is itself in a job that kills its members on close and forbids \
                 breakaway: programs a person opens from here die with that outer job, and \
                 Waylode cannot prevent it"
                    .to_string(),
            ),
            OuterJob::Present {
                kill_on_close,
                breakaway_ok,
            } => parts.push(format!(
                "this process is itself in a job (kill on close: {kill_on_close}, breakaway \
                 allowed: {breakaway_ok})"
            )),
            OuterJob::Unreadable(why) => {
                parts.push(format!(
                    "whether this process is itself in a job is unknown: {why}"
                ));
            }
        }
        parts.join("; ")
    }

    /// Logs [`Self::describe`] under the `setup` target at [`Self::log_level`],
    /// except where there is nothing to contain with.
    pub fn log_setup(&self) {
        if self.jobs != JobSupport::NotApplicable {
            log::log!(target: "setup", self.log_level(), "{}", self.describe());
        }
    }
}

/// What the seam has done about containment since this process started.
struct ContainmentLedger {
    contained: AtomicU64,
    uncontained: AtomicU64,
    person_launched: AtomicU64,
    last_error: Mutex<Option<String>>,
}

static LEDGER: ContainmentLedger = ContainmentLedger::new();

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
impl ContainmentLedger {
    const fn new() -> Self {
        Self {
            contained: AtomicU64::new(0),
            uncontained: AtomicU64::new(0),
            person_launched: AtomicU64::new(0),
            last_error: Mutex::new(None),
        }
    }

    fn note_contained(&self, label: &str) {
        self.contained.fetch_add(1, Ordering::Relaxed);
        log::debug!(target: "procguard", "{label} is held in a kill-on-close job of its own");
    }

    fn note_person_launched(&self, label: &str, reason: &str) {
        self.person_launched.fetch_add(1, Ordering::Relaxed);
        log::info!(
            target: "procguard",
            "{label} was opened for a person ({reason}): in no job, so it outlives this process"
        );
    }

    /// Loud once: the first uncontained child is the news, and a host that
    /// forbids nesting refuses every one after it the same way.
    fn note_uncontained(&self, label: &str, why: &str) {
        let so_far = self.uncontained.fetch_add(1, Ordering::Relaxed) + 1;
        *lock(&self.last_error) = Some(format!("{label}: {why}"));
        if so_far == 1 {
            log::warn!(
                target: "procguard",
                "{label} is NOT contained, so a crash or force-kill of this process orphans its \
                 tree: {why}"
            );
        } else {
            log::debug!(
                target: "procguard",
                "{label} is not contained ({so_far} so far): {why}"
            );
        }
    }

    fn report(&self, jobs: JobSupport, outer: OuterJob) -> Containment {
        Containment {
            jobs,
            outer,
            contained: self.contained.load(Ordering::Relaxed),
            uncontained: self.uncontained.load(Ordering::Relaxed),
            person_launched: self.person_launched.load(Ordering::Relaxed),
            last_error: lock(&self.last_error).clone(),
        }
    }
}

/// Whether owned children can be held in Job Objects here, and how the spawns
/// so far have gone.
///
/// Makes and closes one job to find out, and reads the job this process was
/// itself started in. It puts this process in nothing, and [`spawn`] works
/// without it: call it from `main` to put the answer in the log.
pub fn containment() -> Containment {
    let (jobs, outer) = sys::probe_containment();
    LEDGER.report(jobs, outer)
}

/// What [`install_signal_handlers`] actually armed.
///
/// Modelled on `limits::raise_open_file_limit`: the caller logs
/// [`Self::describe`] either way, so a shutdown guarantee that could not be
/// installed is visible in the log instead of assumed.
#[derive(Debug)]
pub struct SignalGuard {
    installed: Vec<&'static str>,
    skipped: Vec<String>,
}

impl SignalGuard {
    /// True when at least one termination signal now runs the sweep.
    pub fn is_armed(&self) -> bool {
        !self.installed.is_empty()
    }

    /// The level [`Self::describe`] is logged at.
    ///
    /// A warning means this start lost a guarantee another start could have
    /// had. Where termination events cannot be handled at all
    /// ([`SIGNALS_SUPPORTED` false]) nothing is lost by this start in
    /// particular, and the gap is stated at information level instead.
    pub fn log_level(&self) -> log::Level {
        if self.is_armed() || !SIGNALS_SUPPORTED {
            log::Level::Info
        } else {
            log::Level::Warn
        }
    }

    /// Logs what was armed under the `setup` target, at [`Self::log_level`].
    pub fn log_setup(&self) {
        log::log!(target: "setup", self.log_level(), "{}", self.describe());
    }

    pub fn describe(&self) -> String {
        let armed = if self.installed.is_empty() {
            "no termination signal is handled".to_string()
        } else {
            format!("spawned children reaped on {}", self.installed.join(", "))
        };
        if self.skipped.is_empty() {
            armed
        } else {
            format!("{armed}; not handled: {}", self.skipped.join(", "))
        }
    }
}

/// What a caught signal does before the process ends, on every platform: the
/// registered hook, then the sweep, each reported under the `shutdown` target.
/// The caller ends the process with its own status.
fn run_signal_shutdown(name: &str, hook_deadline: Duration) {
    if !run_shutdown_hook(hook_deadline) {
        log::warn!(target: "shutdown", "{name}: the shutdown hook did not finish in time");
    }
    let sweep = reap_all(CHILD_GRACE);
    if sweep.is_complete() {
        log::info!(target: "shutdown", "{name}: {}", sweep.describe());
    } else {
        log::warn!(target: "shutdown", "{name}: {}", sweep.describe());
    }
}

/// Ends this process, deferring to a shutdown that is already running.
///
/// A plain `std::process::exit` on a normal return path races the shutdown
/// watcher, and loses in both directions: it can end the process mid-sweep,
/// leaving alive exactly the children the sweep was killing, and it reports
/// the caller's code — success — for a run that was terminated. Both were
/// observed: SIGTERM to `gitpulsed` freed its blocked `git`, whose worker then
/// finished the cycle and returned from `main` in 107 ms, while the sweep was
/// still inside its grace window.
///
/// So every `main` ends here. With no signal caught this is
/// `std::process::exit`; with one, it hands over to the watcher and falls back
/// to the signal's own code if the watcher does not finish inside
/// [`HANDOVER`].
pub fn exit(normal: i32) -> ! {
    let Some(signo) = sys::caught_signal() else {
        std::process::exit(normal);
    };
    let deadline = Instant::now() + HANDOVER;
    while Instant::now() < deadline {
        std::thread::sleep(LIVENESS_POLL);
    }
    std::process::exit(128 + signo);
}

/// Turns termination signals into a [`reap_all`] followed by an exit.
///
/// Idempotent: a second call reports the first call's result rather than
/// installing a second handler. Call it once, early, from `main` — signal
/// disposition is process-global, so a library path that installed it as a
/// side effect of running `git` would be changing its embedder's behaviour
/// without being asked.
pub fn install_signal_handlers() -> SignalGuard {
    sys::install_signal_handlers()
}

/// A pipe for waking a thread that would otherwise sleep until its timeout:
/// `(read end, write end)`, both non-blocking, both close-on-exec before any
/// child can be created (it is made under [`with_inheritance_lock`], like the
/// shutdown watcher's own). The waiter polls the read end; anyone writes one
/// byte to the write end to wake it, and a full pipe means a wake is already
/// pending.
#[cfg(unix)]
pub fn wake_pipe() -> io::Result<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> {
    use std::os::fd::{FromRawFd, OwnedFd};
    let mut fds: [libc::c_int; 2] = [-1; 2];
    if !sys::cloexec_pipe(&mut fds, |_| ()) {
        let why = io::Error::last_os_error();
        for fd in fds.into_iter().filter(|fd| *fd >= 0) {
            // SAFETY: a descriptor `pipe` created here and handed to no one.
            unsafe { libc::close(fd) };
        }
        return Err(why);
    }
    // SAFETY: two fresh descriptors this function owns and nothing else has.
    let ends = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    for fd in [&ends.0, &ends.1] {
        use std::os::fd::AsRawFd;
        // SAFETY: `F_GETFL` and `F_SETFL` on a descriptor `ends` keeps open.
        let set = unsafe {
            let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
            flags >= 0 && libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
        };
        if !set {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(ends)
}

#[cfg(unix)]
mod sys {
    use super::{JobSupport, LockedSpawn, OuterJob, Ownership, SignalGuard};
    use std::io;
    use std::os::unix::io::FromRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

    /// Unix can ask a child to stop before insisting.
    pub(super) const CAN_ASK_TO_STOP: bool = true;

    /// Unix can read a process's start time, so a kept pid can be confirmed
    /// to be the same process before it is retried.
    pub(super) const CAN_CONFIRM_IDENTITY: bool = true;

    /// Process groups do what a Job Object does on Windows, so there is
    /// nothing to hold: the entry's slot is a unit.
    pub(super) struct JobSlot;

    impl JobSlot {
        pub(super) const fn none() -> Self {
            JobSlot
        }

        pub(super) fn release(&self) {}

        pub(super) fn kill(&self) {}
    }

    pub(super) fn probe_containment() -> (JobSupport, OuterJob) {
        (JobSupport::NotApplicable, OuterJob::None)
    }

    /// Nothing to undo: [`prepare`] sets nothing a later spawn must not keep.
    pub(super) fn after_spawn(_cmd: &mut Command, _ownership: Ownership) {}

    /// The process group was made by the spawn itself.
    pub(super) fn adopt(
        _child: &mut Child,
        _label: &str,
        _ownership: Ownership,
    ) -> io::Result<JobSlot> {
        Ok(JobSlot::none())
    }

    /// A child no process group or session of ours holds on to.
    pub(super) fn spawn_outliving(cmd: &mut Command) -> io::Result<Child> {
        cmd.spawn_locked()
    }

    /// Signals whose default action ends the process and which a supervisor, a
    /// shell or a terminal actually sends.
    ///
    /// SIGQUIT is deliberately absent: its default action writes a core dump,
    /// and swallowing that would take away a debugging tool to gain nothing —
    /// a SIGQUIT'd process is one somebody is inspecting, not one shutting
    /// down cleanly.
    const HANDLED: &[(libc::c_int, &str)] = &[
        (libc::SIGHUP, "SIGHUP"),
        (libc::SIGINT, "SIGINT"),
        (libc::SIGTERM, "SIGTERM"),
    ];

    static INSTALLED: AtomicBool = AtomicBool::new(false);
    static WAKE_WRITE_FD: AtomicI32 = AtomicI32::new(-1);
    /// The signal that started the shutdown, 0 while none has. Read by
    /// [`super::exit`] so a normal return cannot overtake the watcher.
    static CAUGHT: AtomicI32 = AtomicI32::new(0);

    pub(super) fn caught_signal() -> Option<i32> {
        match CAUGHT.load(Ordering::SeqCst) {
            0 => None,
            signo => Some(signo),
        }
    }

    /// Makes the child a process-group leader.
    ///
    /// `process_group(0)` is `setpgid(0, 0)` asked for declaratively, and the
    /// distinction is not cosmetic: writing it as a `pre_exec` closure instead
    /// disqualifies the command from the standard library's `posix_spawn` fast
    /// path and forces a `fork` + `exec` of a process holding the parent's
    /// whole address space. `benches/process_spawn.rs` measures both spellings
    /// of the identical syscall: `process_group(0)` lands within noise of a
    /// plain spawn, and `pre_exec` cost between 35% and 95% more per spawn
    /// across runs — on the seam every `git` GitPulse runs goes through. It
    /// also needs no `unsafe`.
    pub(super) fn prepare(cmd: &mut Command, _ownership: Ownership) {
        cmd.process_group(0);
    }

    /// A child here shares our terminal or has none; there is no console
    /// window to keep from appearing. See the Windows arm.
    pub(super) fn hide_console(_cmd: &mut Command) {}

    /// `Ok(true)` when the signal reached a live member of the group,
    /// `Ok(false)` when there was nothing left in it to signal.
    ///
    /// Two errnos mean the second thing, and conflating them with a real
    /// failure is what made the first version of this report every ordinary
    /// shutdown as "kill failed":
    ///
    /// * `ESRCH` — no such process group.
    /// * `EPERM` — the group exists but nothing in it can be signalled. On
    ///   macOS that is exactly what a group whose only remaining member is an
    ///   unreaped zombie returns, which is the completely normal state between
    ///   a child exiting and its owner calling `wait`. (Linux answers 0 for
    ///   the same case, so this only ever *adds* accuracy there.)
    ///
    /// Reading `EPERM` as "someone else's group" would require the pid to have
    /// been recycled, and the registry's rule that a reaped pid is forgotten
    /// under the entry lock is what rules that out.
    fn signal_group(pid: u32, signo: libc::c_int, who: &str) -> io::Result<bool> {
        let pgid = i32::try_from(pid)
            .map_err(|_| super::signal::refusal(format!("pid {pid} does not fit a pid_t")))?;
        // The guarded primitive refuses 0, 1, negative ids, our own group and a
        // leader that is no longer one of ours; see `super::signal`.
        super::signal::signal_group(pgid, signo, super::signal::Basis::Spawned, who)
    }

    pub(super) fn request_stop(pid: u32, who: &str) -> io::Result<bool> {
        signal_group(pid, libc::SIGTERM, who)
    }

    pub(super) fn force_kill(pid: u32, who: &str) -> io::Result<bool> {
        signal_group(pid, libc::SIGKILL, who)
    }

    /// True once this pid has exited, with its zombie left in place.
    ///
    /// `WNOWAIT` is the entire reason this is not `Child::try_wait`: it reports
    /// the exit without consuming it, so the kernel cannot recycle the pid and
    /// the group stays ours to `killpg`. Reaping is the caller's job, once it
    /// has swept the group.
    ///
    /// [`is_alive`] cannot answer this question. It asks about the *group*, and
    /// the two platforms disagree about a group whose only member is an
    /// unreaped zombie — macOS calls it unsignalable, Linux calls it alive — so
    /// a grace window built on it would end instantly on one and run to the
    /// full deadline on the other.
    ///
    /// The `siginfo_t` is zeroed first because macOS does not clear it when
    /// `WNOHANG` finds nothing; a non-zero `si_signo` means "exited" only
    /// because we wrote that zero ourselves. A call that fails reports "not
    /// exited", which costs at most the rest of a grace window the caller was
    /// already prepared to wait out.
    pub(super) fn exited_without_reaping(pid: u32) -> bool {
        // SAFETY: `info` is a correctly sized, zeroed `siginfo_t`, and is the
        // only memory `waitid` is given to write.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let asked = unsafe {
            libc::waitid(
                libc::P_PID,
                libc::id_t::from(pid),
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        asked == 0 && info.si_signo != 0
    }

    /// Signal 0 checks for a signalable member without sending anything.
    ///
    /// An answer we could not obtain is reported as *alive*: the only thing
    /// that costs is waiting out the rest of the grace window before the kill
    /// pass, whereas guessing "gone" would end the sweep early on a child that
    /// is still running.
    pub(super) fn is_alive(pid: u32) -> bool {
        signal_group(pid, 0, "liveness probe").unwrap_or(true)
    }

    /// Runs in signal context: everything it touches must be
    /// async-signal-safe. An atomic load and `write(2)` are; taking the
    /// registry lock here would deadlock against whichever thread was already
    /// holding it, which is why the real work happens on the watcher thread
    /// this wakes.
    extern "C" fn on_signal(signo: libc::c_int) {
        // An atomic store is async-signal-safe, and this is what stops a
        // normal `main` return from exiting 0 out from under the sweep.
        CAUGHT.store(signo, Ordering::SeqCst);
        // Every signal in HANDLED is well under 128, so this byte round-trips
        // back to the same number on the other end of the pipe.
        let byte = [signo as u8];
        let fd = WAKE_WRITE_FD.load(Ordering::SeqCst);
        if fd >= 0 {
            unsafe { libc::write(fd, byte.as_ptr().cast(), 1) };
        }
    }

    /// # Safety
    /// `handler` must be `SIG_DFL`, `SIG_IGN`, or a function pointer that is
    /// safe to run in signal context.
    unsafe fn set_disposition(signo: libc::c_int, handler: libc::sighandler_t) -> bool {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handler;
        libc::sigemptyset(&mut action.sa_mask);
        // SA_RESTART so an interrupted read or write in a worker resumes
        // instead of surfacing EINTR to code with no reason to expect it.
        action.sa_flags = libc::SA_RESTART;
        libc::sigaction(signo, &action, std::ptr::null_mut()) == 0
    }

    fn restore_defaults() {
        for (signo, _) in HANDLED {
            // SAFETY: SIG_DFL is always a valid disposition.
            unsafe { set_disposition(*signo, libc::SIG_DFL) };
        }
    }

    /// A pipe whose ends are both close-on-exec before any process can be
    /// created: `pipe` and the two `fcntl` calls run under the inheritance
    /// lock, which every spawn takes. One line, because `tests/spawn_seam.rs`
    /// checks that a `pipe` names the lock where it is made. `then` runs under
    /// the same hold, only when both ends were made.
    #[rustfmt::skip]
    pub(super) fn cloexec_pipe(fds: &mut [libc::c_int; 2], then: impl FnOnce(&[libc::c_int; 2])) -> bool {
        // SAFETY: `pipe` fills `fds` on success, and `fcntl` on those is defined.
        super::with_inheritance_lock(|| { let made = unsafe { libc::pipe(fds.as_mut_ptr()) == 0 && fds.iter().all(|&fd| libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == 0) }; if made { then(fds) }; made })
    }

    /// Writes all of `bytes` to `fd` without ever blocking: a pipe that cannot
    /// take them (nobody reads yet, so a full buffer never drains) is an error,
    /// not a hang.
    pub(super) fn write_all_nonblocking(
        fd: &std::os::fd::OwnedFd,
        mut bytes: &[u8],
    ) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let raw = fd.as_raw_fd();
        // SAFETY: plain fcntl on a descriptor `fd` keeps open.
        let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        while !bytes.is_empty() {
            // SAFETY: `bytes` is a live slice and `raw` is open.
            let wrote = unsafe { libc::write(raw, bytes.as_ptr().cast(), bytes.len()) };
            if wrote < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            bytes = &bytes[wrote as usize..];
        }
        Ok(())
    }

    pub(super) fn install_signal_handlers() -> SignalGuard {
        if INSTALLED.swap(true, Ordering::SeqCst) {
            return SignalGuard {
                installed: HANDLED.iter().map(|(_, name)| *name).collect(),
                skipped: vec!["(handlers were already installed)".to_string()],
            };
        }

        // Children must not inherit the wake pipe: a long-lived one holding the
        // write end would keep it open past our own exit.
        let mut fds: [libc::c_int; 2] = [-1; 2];
        if !cloexec_pipe(&mut fds, |_| ()) {
            let why = io::Error::last_os_error();
            for fd in fds.into_iter().filter(|fd| *fd >= 0) {
                // SAFETY: a descriptor `pipe` created here and handed to no one.
                unsafe { libc::close(fd) };
            }
            INSTALLED.store(false, Ordering::SeqCst);
            return SignalGuard {
                installed: Vec::new(),
                skipped: vec![format!("wake pipe could not be created: {why}")],
            };
        }

        // SAFETY: `fds[0]` is a fresh pipe end this function owns and never
        // touches again.
        let reader = unsafe { std::fs::File::from_raw_fd(fds[0]) };
        if let Err(e) = std::thread::Builder::new()
            .name("procguard-shutdown".to_string())
            .spawn(move || watch(reader))
        {
            // Without the watcher a caught signal would be swallowed and the
            // process would become unkillable by SIGTERM. Never install the
            // handlers at all, and say why.
            unsafe { libc::close(fds[1]) };
            INSTALLED.store(false, Ordering::SeqCst);
            return SignalGuard {
                installed: Vec::new(),
                skipped: vec![format!("shutdown watcher could not start: {e}")],
            };
        }
        WAKE_WRITE_FD.store(fds[1], Ordering::SeqCst);

        let handler: extern "C" fn(libc::c_int) = on_signal;
        let mut installed = Vec::new();
        let mut skipped = Vec::new();
        for (signo, name) in HANDLED {
            // SAFETY: `on_signal` only stores to an atomic and calls `write`.
            if unsafe { set_disposition(*signo, handler as libc::sighandler_t) } {
                installed.push(*name);
            } else {
                skipped.push(format!("{name}: {}", io::Error::last_os_error()));
            }
        }
        SignalGuard { installed, skipped }
    }

    /// Blocks until [`on_signal`] writes, then sweeps and exits.
    ///
    /// This runs on an ordinary thread, so it may allocate, lock and log — the
    /// whole point of waking it through a pipe rather than doing the work in
    /// signal context.
    fn watch(mut reader: std::fs::File) {
        use std::io::Read;
        let mut byte = [0u8; 1];
        loop {
            match reader.read(&mut byte) {
                Ok(1) => break,
                // The write end is held by this process for its whole life, so
                // EOF is unreachable; treat it like any other broken wake.
                Ok(_) => return give_up("shutdown watcher saw an empty wake"),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return give_up(&format!("shutdown watcher read failed: {e}")),
            }
        }
        let signo = libc::c_int::from(byte[0]);
        let name = HANDLED
            .iter()
            .find(|(s, _)| *s == signo)
            .map(|(_, n)| *n)
            .unwrap_or("signal");

        super::run_signal_shutdown(name, super::HOOK_DEADLINE);
        // 128 + signo is what a shell reports for a signalled process, and what
        // a supervisor watching our exit status expects to see.
        std::process::exit(128 + signo);
    }

    /// Hands the signals back to the kernel so the process stays killable.
    fn give_up(why: &str) {
        log::error!(target: "shutdown", "{why}; default signal handling restored");
        restore_defaults();
        WAKE_WRITE_FD.store(-1, Ordering::SeqCst);
        CAUGHT.store(0, Ordering::SeqCst);
        INSTALLED.store(false, Ordering::SeqCst);
    }
}

#[cfg(any(windows, test))]
fn run_tree_killer(cmd: &mut Command, timeout: Duration) -> io::Result<bool> {
    let started = Instant::now();
    let mut child = cmd.spawn_locked()?;
    let failure = loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.success()),
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(
                    Duration::from_millis(5).min(timeout.saturating_sub(started.elapsed())),
                );
            }
            Ok(None) => {
                break io::Error::new(
                    io::ErrorKind::TimedOut,
                    "process-tree cleanup helper exceeded its deadline",
                )
            }
            Err(error) => break error,
        }
    };
    // The cleanup helper itself must not outlive a timed-out cleanup. As for
    // the ordinary child path, reaping follows the direct OS kill.
    child.kill().map_err(|error| {
        io::Error::new(
            failure.kind(),
            format!("{failure}; could not terminate cleanup helper: {error}"),
        )
    })?;
    child.wait().map_err(|error| {
        io::Error::new(
            failure.kind(),
            format!("{failure}; could not reap cleanup helper: {error}"),
        )
    })?;
    Err(failure)
}

#[cfg(windows)]
mod sys {
    use super::{ConsoleEvent, ConsoleHost, JobSupport, OuterJob, Ownership, SignalGuard, LEDGER};
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::{ChildExt, CommandExt};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::sync::{Condvar, Mutex, PoisonError};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, HANDLE, STILL_ACTIVE};
    use windows_sys::Win32::System::Console::{GetConsoleProcessList, SetConsoleCtrlHandler};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetExitCodeProcess, ResumeThread, CREATE_BREAKAWAY_FROM_JOB,
        CREATE_SUSPENDED,
    };

    /// `taskkill` without `/F` sends WM_CLOSE, which a console `git` never
    /// sees, so there is no graceful step to take.
    pub(super) const CAN_ASK_TO_STOP: bool = false;

    /// No start-time read exists here, so a pid whose kill failed cannot be
    /// told from a reused one and is not kept for a retry.
    pub(super) const CAN_CONFIRM_IDENTITY: bool = false;

    /// A Job Object that kills its members when its last handle closes, made
    /// for one child. Dropping it closes the handle, which is the kill.
    struct Job(HANDLE);

    // SAFETY: the handle names a kernel object, not memory of this process; the
    // job calls made on it are safe from any thread, and it is closed exactly
    // once, by `Drop`.
    unsafe impl Send for Job {}
    // SAFETY: as above; no call here takes the handle by exclusive reference.
    unsafe impl Sync for Job {}

    impl Job {
        /// An unnamed job nobody inherits, that kills on close and lets a
        /// member that asks for `CREATE_BREAKAWAY_FROM_JOB` leave: the
        /// analogue of `setsid` on Unix. Never `SILENT_BREAKAWAY_OK`, which
        /// would hold the direct child and nothing it starts.
        fn new() -> io::Result<Job> {
            // SAFETY: null attributes and name ask for an unnamed job with
            // default security and a handle children do not inherit.
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                let error = io::Error::last_os_error();
                return Err(io::Error::new(
                    error.kind(),
                    format!("CreateJobObjectW: {error}"),
                ));
            }
            let job = Job(handle);
            job.set_limits(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK)?;
            Ok(job)
        }

        fn set_limits(&self, flags: u32) -> io::Result<()> {
            // SAFETY: an all-zero `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` is the
            // documented "no limits" value; the flags are set next.
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            limits.BasicLimitInformation.LimitFlags = flags;
            // SAFETY: `limits` is live and its size is passed with it.
            let set = unsafe {
                SetInformationJobObject(
                    self.0,
                    JobObjectExtendedLimitInformation,
                    std::ptr::addr_of!(limits).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if set == 0 {
                let error = io::Error::last_os_error();
                return Err(io::Error::new(
                    error.kind(),
                    format!("SetInformationJobObject: {error}"),
                ));
            }
            Ok(())
        }

        /// Closes the job without killing what is still in it: the child
        /// exited by itself, and what it left running is not ours to end. If
        /// kill-on-close cannot be cleared the close kills, and says so.
        fn release(self) {
            if let Err(error) = self.set_limits(JOB_OBJECT_LIMIT_BREAKAWAY_OK) {
                log::warn!(
                    target: "procguard",
                    "could not clear kill-on-close on a finished child's job, so closing it \
                     ends what the child left running: {error}"
                );
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle was made by `CreateJobObjectW` and is closed
            // nowhere else.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// The job holding one registered child's tree, if it has one.
    pub(super) struct JobSlot(Mutex<Option<Job>>);

    impl JobSlot {
        pub(super) const fn none() -> Self {
            JobSlot(Mutex::new(None))
        }

        fn holding(job: Job) -> Self {
            JobSlot(Mutex::new(Some(job)))
        }

        /// The child exited by itself: its leftovers survive.
        pub(super) fn release(&self) {
            if let Some(job) = super::lock(&self.0).take() {
                job.release();
            }
        }

        /// A kill path: the close takes the whole tree.
        pub(super) fn kill(&self) {
            drop(super::lock(&self.0).take());
        }
    }

    /// Whether a job can be made here, and what job this process is itself in.
    pub(super) fn probe_containment() -> (JobSupport, OuterJob) {
        let jobs = match Job::new() {
            Ok(_made_and_closed) => JobSupport::Available,
            Err(error) => JobSupport::Unavailable(error.to_string()),
        };
        (jobs, outer_job())
    }

    fn outer_job() -> OuterJob {
        let mut inside = 0;
        // SAFETY: the pseudo-handle of this process needs no closing; a null
        // job asks "in any job", and `inside` is live.
        if unsafe { IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &mut inside) } == 0 {
            return OuterJob::Unreadable(format!("IsProcessInJob: {}", io::Error::last_os_error()));
        }
        if inside == 0 {
            return OuterJob::None;
        }
        // SAFETY: all-zero is a valid value of this plain-data struct.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a null job handle is documented to mean the immediate job of
        // the calling process; `limits` is live and its size is passed.
        let read = unsafe {
            QueryInformationJobObject(
                std::ptr::null_mut(),
                JobObjectExtendedLimitInformation,
                std::ptr::addr_of_mut!(limits).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        };
        if read == 0 {
            return OuterJob::Unreadable(format!(
                "QueryInformationJobObject: {}",
                io::Error::last_os_error()
            ));
        }
        let flags = limits.BasicLimitInformation.LimitFlags;
        OuterJob::Present {
            kill_on_close: flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE != 0,
            breakaway_ok: flags
                & (JOB_OBJECT_LIMIT_BREAKAWAY_OK | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK)
                != 0,
        }
    }

    /// The creation flags that keep a console child from opening a window:
    /// `CREATE_NO_WINDOW` for a process that has no console, nothing for one
    /// that has. See [`hide_console`].
    pub(super) fn console_flags() -> u32 {
        if has_console() {
            0
        } else {
            CREATE_NO_WINDOW
        }
    }

    /// No `setpgid` here. An owned child starts suspended, so it can be put
    /// in its job before it runs an instruction: `git.exe` is a shim that
    /// starts its real child at once, and a child started before the assign
    /// would be outside the job for good. `creation_flags` replaces the whole
    /// word, so the console flag is carried with `CREATE_SUSPENDED` in one call.
    pub(super) fn prepare(cmd: &mut Command, ownership: Ownership) {
        if ownership.is_contained() {
            cmd.creation_flags(console_flags() | CREATE_SUSPENDED);
        } else {
            hide_console(cmd);
        }
    }

    /// Takes `CREATE_SUSPENDED` off again, whether or not the spawn worked: a
    /// reused `Command` must never start a child nobody will resume.
    pub(super) fn after_spawn(cmd: &mut Command, ownership: Ownership) {
        if ownership.is_contained() {
            hide_console(cmd);
        }
    }

    /// `CREATE_NO_WINDOW` from `<winbase.h>`.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// Keeps a console child of a process without a console from opening a
    /// console window.
    ///
    /// The release app is a GUI-subsystem process (`windows_subsystem =
    /// "windows"` in `main.rs`), so it has no console. Windows then gives each
    /// console-subsystem child it starts (every `git`, `gh`, `devmap`) a new
    /// console, and shows it: a window opened and closed for every call, which
    /// on a repository's first load and on every status poll was a stream of
    /// them (issue #17). `CREATE_NO_WINDOW` gives the child its console
    /// without a window. Its standard handles are whatever the caller set, so
    /// piped output is captured and inherited output still reaches the
    /// caller's handles, as before.
    ///
    /// A process that has a console (a debug build, `waylode-mcp`,
    /// `wayloded`) is left alone. Its children share that console, which shows
    /// no new window, and they still get its Ctrl+C. Giving them a console of
    /// their own would keep Ctrl+C from reaching them, and a `git` interrupted
    /// with its CLI caller would be left running.
    ///
    /// Sets the whole creation-flags word, which `std` cannot read back, so
    /// it would replace flags a caller had set. The seam's own flags
    /// (`CREATE_SUSPENDED` in [`prepare`], `CREATE_BREAKAWAY_FROM_JOB` in
    /// [`spawn_outliving`]) are therefore built from [`console_flags`] in the
    /// same call, and a caller that needs flags of its own spawns through
    /// [`spawn_locked_with_flags`], which adds the console flag to them.
    pub(super) fn hide_console(cmd: &mut Command) {
        cmd.creation_flags(console_flags());
    }

    /// Why an owned child is in no job.
    enum NotContained {
        /// It had already ended when the assign was refused: nothing to hold.
        ChildGone(String),
        Failed(String),
    }

    /// Makes a job and puts the (suspended) child in it.
    fn contain(child: &Child) -> Result<Job, NotContained> {
        let job = Job::new().map_err(|error| NotContained::Failed(error.to_string()))?;
        let process: HANDLE = child.as_raw_handle();
        // SAFETY: both handles are live: the job was just made, and `child`
        // owns its process handle.
        if unsafe { AssignProcessToJobObject(job.0, process) } != 0 {
            return Ok(job);
        }
        let error = io::Error::last_os_error();
        // Access denied is what both a process that has ended and an outer
        // job that forbids nesting answer, so ask which.
        let mut code = 0u32;
        // SAFETY: `process` is live and `code` is a live out-parameter.
        let read = unsafe { GetExitCodeProcess(process, &mut code) } != 0;
        if read && code != STILL_ACTIVE as u32 {
            return Err(NotContained::ChildGone(format!(
                "AssignProcessToJobObject: {error} (the child had already exited with {code})"
            )));
        }
        Err(NotContained::Failed(format!(
            "AssignProcessToJobObject: {error} (this process is probably inside a job that \
             does not allow nesting)"
        )))
    }

    /// Puts an owned child in a job of its own and lets it run. Fails open on
    /// containment (a `git` that cannot be contained must still run, and is
    /// counted) and closed on the resume: a child that cannot be resumed is
    /// killed and reaped here, never handed back suspended.
    pub(super) fn adopt(
        child: &mut Child,
        label: &str,
        ownership: Ownership,
    ) -> io::Result<JobSlot> {
        if let Ownership::PersonLaunched(reason) = ownership {
            // Never suspended, never in a job.
            LEDGER.note_person_launched(label, reason);
            return Ok(JobSlot::none());
        }
        let slot = match contain(child) {
            Ok(job) => {
                LEDGER.note_contained(label);
                JobSlot::holding(job)
            }
            Err(NotContained::ChildGone(why)) => {
                log::debug!(target: "procguard", "{label} is in no job: {why}");
                JobSlot::none()
            }
            Err(NotContained::Failed(why)) => {
                LEDGER.note_uncontained(label, &why);
                JobSlot::none()
            }
        };
        let thread: HANDLE = child.main_thread_handle().as_raw_handle();
        // SAFETY: `child` owns its main thread's handle, which is live.
        if unsafe { ResumeThread(thread) } == u32::MAX {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                error.kind(),
                format!("{label} was started suspended and could not be resumed: {error}"),
            ));
        }
        Ok(slot)
    }

    /// Starts a child meant to outlive this process. It asks to leave whatever
    /// job this process is in; a job that forbids breakaway refuses the spawn
    /// with access denied, and the child is then started inside it.
    pub(super) fn spawn_outliving(cmd: &mut Command) -> io::Result<Child> {
        match super::spawn_locked_with_flags(cmd, CREATE_BREAKAWAY_FROM_JOB) {
            Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                log::warn!(
                    target: "procguard",
                    "this process is in a job that forbids breakaway ({error}); starting the \
                     detached child inside it, so it ends when that job does"
                );
                super::spawn_locked_with_flags(cmd, 0)
            }
            spawned => spawned,
        }
    }

    fn has_console() -> bool {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetConsoleWindow() -> *mut std::ffi::c_void;
        }
        // SAFETY: takes no arguments and only reads this process's console
        // attachment.
        !unsafe { GetConsoleWindow() }.is_null()
    }

    pub(super) fn request_stop(_pid: u32, _who: &str) -> io::Result<bool> {
        Ok(false)
    }

    pub(super) fn force_kill(pid: u32, who: &str) -> io::Result<bool> {
        // Pid 0 is the idle process and 4 is System; neither is ever a child of
        // ours, and this process is never its own victim.
        if pid <= 4 || pid == std::process::id() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing to terminate pid {pid}"),
            ));
        }
        log::info!(target: "procguard", "taskkill /T /F pid {pid} for {who}");
        // `/T` walks the pid tree, `/F` terminates. Spawned directly by argv,
        // never through a shell. A non-zero status is "no such process" as
        // often as it is a real failure, and the two are not distinguishable
        // from the exit code alone, so this reports "already gone" rather than
        // inventing an error.
        let mut command = Command::new("taskkill");
        command
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        super::run_tree_killer(&mut command, Duration::from_secs(2))
    }

    /// Never called: [`CAN_ASK_TO_STOP`] is false, so there is no grace window
    /// to wait out.
    pub(super) fn is_alive(_pid: u32) -> bool {
        false
    }

    /// The signal number of the console event that started the shutdown, 0
    /// while none has. Read by [`super::exit`] so a normal return cannot
    /// overtake the watcher.
    static CAUGHT: AtomicI32 = AtomicI32::new(0);
    static INSTALLED: AtomicBool = AtomicBool::new(false);

    /// What the control routine tells the shutdown thread.
    enum Wake {
        Event(ConsoleEvent),
        /// The routine could not be installed; the thread has nothing to wait for.
        Retire,
    }

    /// The one-slot channel between the routine and the watcher. A mutex and
    /// a condvar rather than a pipe: the routine runs on a thread Windows
    /// creates for it, not in signal context, so it may lock.
    static WAKE: (Mutex<Option<Wake>>, Condvar) = (Mutex::new(None), Condvar::new());

    pub(super) fn caught_signal() -> Option<i32> {
        match CAUGHT.load(Ordering::SeqCst) {
            0 => None,
            signo => Some(signo),
        }
    }

    /// What decides which events reach this process, as it is right now.
    pub(super) fn console_host() -> ConsoleHost {
        let mut one = [0u32; 1];
        // SAFETY: the buffer is live and its length is passed with it. The
        // call answers 0 when no console is attached.
        let attached = unsafe { GetConsoleProcessList(one.as_mut_ptr(), 1) } != 0;
        let loaded = |name: &str| {
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: `wide` is a live, NUL-terminated UTF-16 string. The
            // call only looks the module up; it takes no reference on it.
            !unsafe { GetModuleHandleW(wide.as_ptr()) }.is_null()
        };
        ConsoleHost {
            attached,
            windowed: loaded("user32.dll") || loaded("gdi32.dll"),
        }
    }

    /// Installs [`on_console_event`] and the thread that does the work it
    /// asks for. The thread exists before the routine does: a routine with
    /// nobody to wake would swallow Ctrl+C and leave the process unkillable.
    pub(super) fn install_signal_handlers() -> SignalGuard {
        if INSTALLED.swap(true, Ordering::SeqCst) {
            let mut guard = super::console_guard(Ok(()), console_host());
            guard
                .skipped
                .push("(handlers were already installed)".to_string());
            return guard;
        }
        if let Err(error) = std::thread::Builder::new()
            .name("procguard-shutdown".to_string())
            .spawn(watch)
        {
            INSTALLED.store(false, Ordering::SeqCst);
            return super::console_guard(
                Err(format!("shutdown watcher could not start: {error}")),
                console_host(),
            );
        }
        // SAFETY: `on_console_event` matches `PHANDLER_ROUTINE` and lives for
        // the whole process.
        if unsafe { SetConsoleCtrlHandler(Some(on_console_event), 1) } == 0 {
            let why = io::Error::last_os_error();
            *super::lock(&WAKE.0) = Some(Wake::Retire);
            WAKE.1.notify_one();
            INSTALLED.store(false, Ordering::SeqCst);
            return super::console_guard(Err(why.to_string()), console_host());
        }
        super::console_guard(Ok(()), console_host())
    }

    /// The control routine. It records the event and wakes [`watch`]; the work
    /// happens there, never here. For the events Windows ends the process
    /// after, it then holds the process open so the shutdown can finish: the
    /// watcher's `process::exit` is what ends it, and the OS's own deadline is
    /// the backstop if that is slow.
    unsafe extern "system" fn on_console_event(ctrl_type: u32) -> i32 {
        let Some(event) = super::console_event(ctrl_type) else {
            return 0;
        };
        if CAUGHT
            .compare_exchange(0, event.signo, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            *super::lock(&WAKE.0) = Some(Wake::Event(event));
            WAKE.1.notify_one();
        }
        if event.must_finish {
            std::thread::sleep(FINISH_WAIT);
        }
        1
    }

    /// Longer than the process is allowed to live after these events (5 s by
    /// default for CTRL_CLOSE, CTRL_LOGOFF and CTRL_SHUTDOWN, per the
    /// HandlerRoutine timeouts table), so the routine never returns before the
    /// OS ends the process on its own terms.
    const FINISH_WAIT: Duration = Duration::from_secs(10);

    /// Waits for [`on_console_event`], then runs the shutdown every platform
    /// runs and exits with the status the Unix signal would have given.
    fn watch() {
        let wake = {
            let mut slot = super::lock(&WAKE.0);
            loop {
                if let Some(wake) = slot.take() {
                    break wake;
                }
                slot = WAKE.1.wait(slot).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let Wake::Event(event) = wake else { return };
        super::run_signal_shutdown(event.name, super::CONSOLE_HOOK_DEADLINE);
        std::process::exit(128 + event.signo);
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT};
        use windows_sys::Win32::System::Console as console;

        #[test]
        fn the_event_numbers_are_the_ones_windows_passes() {
            assert_eq!(super::super::CTRL_C_EVENT, console::CTRL_C_EVENT);
            assert_eq!(super::super::CTRL_BREAK_EVENT, console::CTRL_BREAK_EVENT);
            assert_eq!(super::super::CTRL_CLOSE_EVENT, console::CTRL_CLOSE_EVENT);
            assert_eq!(super::super::CTRL_LOGOFF_EVENT, console::CTRL_LOGOFF_EVENT);
            assert_eq!(
                super::super::CTRL_SHUTDOWN_EVENT,
                console::CTRL_SHUTDOWN_EVENT
            );
        }

        #[test]
        fn the_no_window_flag_the_seam_carries_is_the_one_windows_defines() {
            assert_eq!(
                CREATE_NO_WINDOW,
                windows_sys::Win32::System::Threading::CREATE_NO_WINDOW
            );
        }

        #[test]
        fn an_event_nobody_armed_is_reported_as_not_handled() {
            // SAFETY: the routine only reads its argument for an unknown event.
            assert_eq!(unsafe { on_console_event(99) }, 0);
            assert_eq!(
                caught_signal(),
                None,
                "an unhandled event started a shutdown"
            );
        }

        /// What is armed depends on this process: a runner with no console is
        /// delivered nothing, and a test binary that has loaded user32 is not
        /// delivered logoff or shutdown. So the install is held to what the
        /// probe says this process can receive, not to all five.
        #[test]
        fn installing_reports_what_this_process_can_receive_and_a_second_call_agrees() {
            let first = install_signal_handlers();
            let expected = super::super::console_guard(Ok(()), console_host());
            assert_eq!(first.installed, expected.installed, "{}", first.describe());
            assert_eq!(first.is_armed(), console_host().attached);
            let second = install_signal_handlers();
            assert_eq!(second.installed, first.installed);
            assert!(
                second
                    .skipped
                    .iter()
                    .any(|why| why.contains("already installed")),
                "{}",
                second.describe()
            );
            assert!(
                second.skipped.len() > first.skipped.len(),
                "the second call dropped what the first could not arm: {}",
                second.describe()
            );
        }

        #[test]
        fn the_job_handle_is_not_inheritable() {
            let job = Job::new().expect("a job can be made on this host");
            let mut flags = 0u32;
            // SAFETY: the job's handle is live and `flags` is a live out-parameter.
            assert_ne!(unsafe { GetHandleInformation(job.0, &mut flags) }, 0);
            assert_eq!(
                flags & HANDLE_FLAG_INHERIT,
                0,
                "a child that inherited the job handle would keep the job open past its owner"
            );
        }

        #[test]
        fn a_job_can_be_made_here_and_the_probe_says_so() {
            let (jobs, outer) = probe_containment();
            assert_eq!(jobs, JobSupport::Available);
            assert!(
                !matches!(outer, OuterJob::Unreadable(_)),
                "the outer job could not be read: {outer:?}"
            );
        }

        #[test]
        fn a_released_slot_and_a_killed_slot_are_both_empty_afterwards() {
            for close in [JobSlot::release as fn(&JobSlot), JobSlot::kill] {
                let slot = JobSlot::holding(Job::new().expect("job"));
                close(&slot);
                assert!(super::super::lock(&slot.0).is_none());
                // A second close of either kind finds nothing to close.
                slot.release();
                slot.kill();
            }
        }
    }
}

/// A spawn window of just the child's own start time, for tests that register a
/// pid they did not spawn through [`spawn`]. Unreadable gives an empty window.
#[cfg(all(test, unix))]
fn window_around(pid: u32) -> (u64, u64) {
    i32::try_from(pid)
        .ok()
        .and_then(identity_of)
        .map_or((0, 0), |started| (started, started))
}

/// An entry holding `pid` whose spawn window is the single instant `at`.
#[cfg(all(test, unix))]
fn slot_spawned_at(label: &str, pid: u32, at: u64) -> Slot {
    Arc::new(Entry {
        label: label.to_string(),
        pid: Mutex::new(Some(pid)),
        kill_failures: AtomicU32::new(0),
        born: (at, at),
        job: sys::JobSlot::none(),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(unix)]
    fn tree_killer_cannot_hold_cleanup_past_its_deadline() {
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("2");
        let started = std::time::Instant::now();
        let result = super::run_tree_killer(&mut cmd, std::time::Duration::from_millis(100));
        assert!(
            started.elapsed()
                < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(1)),
            "tree killer waited {:?}",
            started.elapsed()
        );
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    }
    use super::*;
    // Only the `#[cfg(unix)]` cases below spawn and signal real children, so on
    // Windows these are unused imports and clippy's `-D warnings` rejects them.
    #[cfg(unix)]
    use std::process::{Child, Stdio};
    #[cfg(unix)]
    use std::sync::mpsc;

    // Shared with `harness::sidecar`'s shutdown tests, which ask the same
    // question about the same kind of abandoned helper.
    #[cfg(unix)]
    use crate::test_support::{announced_pid, process_alive, wait_gone};

    /// Reaps `child`, refusing to block forever if the kill did not land.
    #[cfg(unix)]
    fn reap_within(child: &mut Child, budget: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + budget;
        while Instant::now() < deadline {
            match child.try_wait().expect("try_wait") {
                Some(status) => return status,
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        panic!("the child was still running {budget:?} after it should have been killed");
    }

    /// A shell that ignores SIGTERM and then execs, so the group holds exactly
    /// one process and no zombie churn.
    ///
    /// `echo ready` is the synchronisation that matters: `trap` is installed
    /// by the shell at runtime, so a signal sent before the shell has read its
    /// script kills it by default and the test would be measuring its own race
    /// rather than the sweep.
    #[cfg(unix)]
    fn stubborn() -> Command {
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg("trap '' TERM; echo ready; exec sleep 30")
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        cmd
    }

    #[cfg(unix)]
    fn wait_for_ready(child: &mut Child) {
        use std::io::BufRead;
        let stdout = child.stdout.take().expect("piped stdout");
        let mut line = String::new();
        std::io::BufReader::new(stdout)
            .read_line(&mut line)
            .expect("read readiness");
        assert_eq!(line.trim(), "ready", "the fixture never armed its trap");
    }

    /// The property everything else rests on: killing the child's pid as a
    /// *group* only reaches its descendants if the child leads a group of its
    /// own.
    #[cfg(unix)]
    #[test]
    fn a_spawned_child_leads_a_process_group_of_its_own() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30").stdin(Stdio::null()).stdout(Stdio::null());
        let (mut child, guard) = spawn(&mut cmd, "sleep", Ownership::Owned).expect("spawn");
        let pid = child.id();
        let pgid = unsafe { libc::getpgid(pid as i32) };
        assert_eq!(
            pgid, pid as i32,
            "the child is still in our process group, so killpg would signal us"
        );
        assert_ne!(
            pgid,
            unsafe { libc::getpgid(0) },
            "the child must not share this process's group"
        );
        guard.kill_tree(&mut child);
        let _ = guard.reap(|| child.wait());
    }

    /// The band is what the OS reports, not what the call returned: `ps`
    /// shows the lowest scheduler priority for a background-band process and a
    /// default one far above it, and a child nobody asked about is not moved.
    /// The child is read until it shows the band, because the first reads of a
    /// new image can show a transient higher priority (46 and 31 were seen at
    /// load above 40); nothing in the parent applies the band, so the wait is
    /// only for `ps` to see it.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_background_band_child_is_demoted_and_a_sibling_is_not() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30").stdin(Stdio::null()).stdout(Stdio::null());
        let (mut demoted, demoted_guard) =
            spawn_background(&mut cmd, "sleep", Ownership::Owned).expect("spawn");
        let mut plain = Command::new("sleep");
        plain.arg("30").stdin(Stdio::null()).stdout(Stdio::null());
        let (mut ordinary, ordinary_guard) =
            spawn(&mut plain, "sleep", Ownership::Owned).expect("spawn");

        let mut demoted_priority = i32::MAX;
        for _ in 0..200 {
            demoted_priority = scheduler_priority_of(demoted.id()).expect("priority");
            if demoted_priority < 10 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let ordinary_priority = scheduler_priority_of(ordinary.id()).expect("priority");
        demoted_guard.kill_tree(&mut demoted);
        ordinary_guard.kill_tree(&mut ordinary);
        let _ = demoted_guard.reap(|| demoted.wait());
        let _ = ordinary_guard.reap(|| ordinary.wait());
        assert!(demoted_priority < 10, "demoted child at {demoted_priority}");
        assert!(
            ordinary_priority > demoted_priority + 10,
            "sibling at {ordinary_priority}, demoted at {demoted_priority}"
        );
    }

    #[cfg(target_os = "macos")]
    fn band_refused_with_eperm() -> Result<(), libc::c_int> {
        Err(libc::EPERM)
    }

    /// A band that cannot be applied fails the spawn instead of leaving a
    /// background child in the normal band, and the error says why. The failure
    /// is injected into the child's hook; nothing depends on the OS refusing.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_spawn_whose_band_cannot_be_applied_fails_and_says_why() {
        let mut cmd = Command::new("true");
        cmd.stdin(Stdio::null()).stdout(Stdio::null());
        let error = with_band_hook(band_refused_with_eperm, || {
            spawn_background(&mut cmd, "true", Ownership::Owned).err()
        })
        .expect("a child that could not enter the band must not be handed back");
        assert!(
            band_refusal(&error),
            "not recognised as a band refusal: {error:?}"
        );
        assert_eq!(
            error.to_string(),
            format!(
                "could not enter the background band: {}",
                io::Error::from_raw_os_error(libc::EPERM)
            )
        );
        assert!(
            error.to_string().contains("Operation not permitted"),
            "{error}"
        );
    }

    #[cfg(target_os = "macos")]
    fn band_refused_with_enoent() -> Result<(), libc::c_int> {
        Err(libc::ENOENT)
    }

    /// The two failures that arrive as an errno from the child stay apart: a
    /// refused band whose errno is `ENOENT` is not a missing program, and a
    /// missing program is not a refused band.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_band_failure_and_a_missing_program_are_not_mistaken_for_each_other() {
        let mut cmd = Command::new("true");
        cmd.stdin(Stdio::null()).stdout(Stdio::null());
        let refused = with_band_hook(band_refused_with_enoent, || {
            spawn_background(&mut cmd, "true", Ownership::Owned).err()
        })
        .expect("spawn must fail");
        assert!(band_refusal(&refused), "{refused:?}");
        assert_ne!(refused.kind(), io::ErrorKind::NotFound, "{refused}");

        let mut missing = Command::new("/nonexistent/gitpulse-w4b-no-such-program");
        missing.stdin(Stdio::null()).stdout(Stdio::null());
        let Err(absent) = spawn_background(&mut missing, "missing", Ownership::Owned) else {
            panic!("spawn must fail");
        };
        assert!(!band_refusal(&absent), "{absent:?}");
        assert_eq!(absent.kind(), io::ErrorKind::NotFound, "{absent}");
    }

    /// A band that is applied costs nothing visible: the hook returns, the exec
    /// goes through, and the child runs a real program to completion.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_background_child_runs_its_program_to_completion() {
        let mut cmd = Command::new("/bin/echo");
        cmd.arg("banded")
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        let (mut child, guard) =
            spawn_background(&mut cmd, "echo", Ownership::Owned).expect("spawn");
        let mut out = String::new();
        std::io::Read::read_to_string(&mut child.stdout.take().expect("stdout"), &mut out)
            .expect("read");
        let status = guard.reap(|| child.wait()).expect("reap");
        assert!(status.success());
        assert_eq!(out.trim(), "banded");
    }

    /// The capability a bare `Child::kill` does not have, and the reason the
    /// grandchild leak documented on `git_cli::collect_drained` shrank.
    #[cfg(unix)]
    #[test]
    fn kill_tree_takes_a_grandchild_with_it() {
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg("sleep 30 & echo $!; sleep 30")
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        let (mut child, guard) = spawn(&mut cmd, "sh", Ownership::Owned).expect("spawn");
        let grandchild = announced_pid(&mut child);
        assert!(process_alive(grandchild), "fixture never started");

        guard.kill_tree(&mut child);
        let _ = guard.reap(|| child.wait());

        assert!(
            wait_gone(grandchild, Duration::from_secs(5)),
            "the grandchild survived a kill aimed at its parent"
        );
    }

    /// The ordering `stop_and_reap` exists to enforce: a child that honours its
    /// ask and exits *still* leaves its group behind, so the sweep has to run
    /// while the pid is un-waited-on. Reap first — which is what polling
    /// `try_wait` does — and there is nothing left to signal.
    ///
    /// Also pins the two things that ordering must not cost: the child's own
    /// exit status survives the sweep, and noticing the exit ends the grace
    /// window instead of waiting it out.
    #[cfg(unix)]
    #[test]
    fn stop_and_reap_sweeps_a_helper_an_exited_child_left_behind() {
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg("sleep 30 & echo $!; exit 0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        let (mut child, guard) = spawn(&mut cmd, "sh", Ownership::Owned).expect("spawn");
        let helper = announced_pid(&mut child);
        assert!(process_alive(helper), "fixture never started its helper");

        // Only now: the fixture has forked, so the one thing left to time is
        // `sh` returning from `exit 0`.
        let asked = Instant::now();
        let grace = crate::test_support::coverage_relaxed(Duration::from_secs(5));
        let status = guard
            .stop_and_reap(&mut child, grace)
            .expect("reap a child that exited on its own");
        let waited = asked.elapsed();

        assert!(
            status.success(),
            "the group sweep overwrote an honourable exit status: {status:?}"
        );
        assert!(
            waited < grace / 2,
            "the grace window ran to its deadline instead of ending at the exit: {waited:?}"
        );
        assert!(
            wait_gone(helper, Duration::from_secs(5)),
            "the helper outlived the child that forked and abandoned it"
        );
    }

    /// A pid that has been waited on is no longer ours: continuing to hold it
    /// is what would let a later sweep signal a recycled one.
    #[cfg(unix)]
    #[test]
    fn a_reaped_child_is_forgotten() {
        let mut cmd = Command::new("true");
        cmd.stdin(Stdio::null()).stdout(Stdio::null());
        let (mut child, guard) = spawn(&mut cmd, "true", Ownership::Owned).expect("spawn");
        assert!(guard.pid().is_some(), "registered while running");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if guard.poll(|| child.try_wait()).expect("try_wait").is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            guard.pid(),
            None,
            "a reaped pid stayed in the registry, where a sweep could signal it"
        );
    }

    /// The path where nothing reaps: a `wait` that failed, or an early return
    /// past the timeout arm. Before this the child simply kept running.
    #[cfg(unix)]
    #[test]
    fn dropping_a_registration_kills_a_child_nothing_reaped() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30").stdin(Stdio::null()).stdout(Stdio::null());
        let (mut child, guard) = spawn(&mut cmd, "sleep", Ownership::Owned).expect("spawn");
        drop(guard);
        let status = reap_within(&mut child, Duration::from_secs(5));
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(libc::SIGKILL),
            "an unreaped child outlived its registration"
        );
    }

    #[cfg(unix)]
    #[test]
    fn dropping_a_registration_removes_its_registry_entry() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30").stdin(Stdio::null()).stdout(Stdio::null());
        let (mut child, guard) = spawn(&mut cmd, "sleep", Ownership::Owned).expect("spawn");
        // By key, not by count: other tests spawn concurrently, and a count
        // would be asserting on their timing rather than on this entry.
        let key = guard.key;
        assert!(
            lock(registry()).contains_key(&key),
            "spawning did not register the child"
        );
        drop(guard);
        assert!(
            !lock(registry()).contains_key(&key),
            "the entry outlived its registration"
        );
        let _ = child.wait();
    }

    /// SIGTERM first, so `git` gets to remove its own `.git/index.lock`
    /// instead of leaving it for the user's next command to trip over.
    ///
    /// A poller stands in for the owner thread that `run_bounded_capped` runs
    /// in production; without one the exited child would linger as a zombie
    /// and the sweep would report it as force-killed, which is the honest
    /// answer for a corpse nobody has claimed.
    #[cfg(unix)]
    #[test]
    fn the_sweep_asks_before_it_insists() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30").stdin(Stdio::null()).stdout(Stdio::null());
        let (mut child, guard) = spawn(&mut cmd, "polite", Ownership::Owned).expect("spawn");
        let guard = Arc::new(guard);
        let slot = guard.slot();

        let poller = {
            let guard = Arc::clone(&guard);
            std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(10);
                while Instant::now() < deadline {
                    if matches!(guard.poll(|| child.try_wait()), Ok(Some(_))) {
                        return true;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                false
            })
        };

        let result = sweep(&[slot], CHILD_GRACE);
        assert!(poller.join().expect("poller"), "the child never exited");
        assert_eq!(result.stopped_when_asked, 1, "{}", result.describe());
        assert_eq!(result.force_killed, 0, "{}", result.describe());
        assert!(result.is_complete(), "{}", result.describe());
    }

    /// A child that ignores the ask is killed at the deadline, and reported as
    /// force-killed rather than as one that cooperated.
    #[cfg(unix)]
    #[test]
    fn the_sweep_force_kills_a_child_that_ignores_the_ask() {
        let mut cmd = stubborn();
        let (mut child, guard) = spawn(&mut cmd, "stubborn", Ownership::Owned).expect("spawn");
        wait_for_ready(&mut child);

        let started = Instant::now();
        let result = sweep(&[guard.slot()], CHILD_GRACE);
        let elapsed = started.elapsed();

        assert_eq!(result.force_killed, 1, "{}", result.describe());
        assert_eq!(result.stopped_when_asked, 0, "{}", result.describe());
        assert!(result.is_complete(), "{}", result.describe());
        assert_eq!(guard.pid(), None, "Ok(true) left the pid recorded");
        assert!(
            elapsed >= CHILD_GRACE,
            "the grace window was skipped: {elapsed:?}"
        );
        let status = reap_within(&mut child, Duration::from_secs(5));
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(libc::SIGKILL),
            "a child that ignored SIGTERM was not force-killed"
        );
    }

    /// The honesty invariant: an entry the sweep could not reach must never be
    /// counted alongside the ones it did.
    #[cfg(unix)]
    #[test]
    fn an_entry_the_sweep_cannot_lock_is_reported_not_counted() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30").stdin(Stdio::null()).stdout(Stdio::null());
        let (mut child, guard) = spawn(&mut cmd, "held", Ownership::Owned).expect("spawn");
        let slot = guard.slot();

        let (ready, held) = mpsc::channel();
        let (release, wait_release) = mpsc::channel::<()>();
        let holder = {
            let slot = Arc::clone(&slot);
            std::thread::spawn(move || {
                let _guard = lock(&slot.pid);
                ready.send(()).expect("signal ready");
                let _ = wait_release.recv();
            })
        };
        held.recv().expect("holder took the lock");

        let result = sweep(&[Arc::clone(&slot)], Duration::from_millis(10));
        assert_eq!(
            result.busy,
            vec!["held".to_string()],
            "{}",
            result.describe()
        );
        assert_eq!(
            result.stopped_when_asked + result.force_killed + result.already_gone,
            0,
            "an unswept child was counted as swept: {}",
            result.describe()
        );
        assert!(
            !result.is_complete(),
            "a sweep that skipped an entry reported itself complete"
        );
        assert!(
            result.describe().contains("NOT swept"),
            "the summary hid the entry it could not reach: {}",
            result.describe()
        );

        drop(release);
        holder.join().expect("holder");
        guard.kill_tree(&mut child);
        let _ = guard.reap(|| child.wait());
    }

    /// The mapping the first version of this module got wrong, and the reason
    /// every ordinary shutdown reported "kill failed".
    ///
    /// Between a child exiting and its owner calling `wait` its process group
    /// holds nothing signalable. macOS answers `EPERM` for that group and
    /// Linux answers success, so the two platforms cannot be made to agree on
    /// *what* they report — but neither may report a **failure**, because a
    /// corpse nobody has claimed yet is the most ordinary state there is.
    #[cfg(unix)]
    #[test]
    fn a_kill_aimed_at_an_unreaped_corpse_is_not_a_failure() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30").stdin(Stdio::null()).stdout(Stdio::null());
        let (mut child, guard) = spawn(&mut cmd, "corpse", Ownership::Owned).expect("spawn");
        let pid = guard.pid().expect("registered");

        assert!(sys::force_kill(pid, "test").expect("first kill"));
        // Deliberately not reaped: this is the window under test.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = 0usize;
        while Instant::now() < deadline {
            sys::force_kill(pid, "test")
                .expect("a kill aimed at an unreaped corpse reported a failure");
            seen += 1;
            std::thread::sleep(Duration::from_millis(10));
            if seen > 10 {
                break;
            }
        }
        assert!(seen > 10, "the loop never ran");
        let status = reap_within(&mut child, Duration::from_secs(5));
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(libc::SIGKILL)
        );
    }

    #[cfg(unix)]
    fn slot_holding(label: &str, pid: u32) -> Slot {
        Arc::new(Entry {
            label: label.to_string(),
            pid: Mutex::new(Some(pid)),
            kill_failures: AtomicU32::new(0),
            born: window_around(pid),
            job: sys::JobSlot::none(),
        })
    }

    /// A process this test started outside procguard: it sits in the test's own
    /// process group, so it is exactly what a reused pid looks like.
    #[cfg(unix)]
    fn unrelated_process() -> Child {
        let mut cmd = Command::new("sleep");
        cmd.arg("30").stdin(Stdio::null()).stdout(Stdio::null());
        cmd.spawn_locked().expect("bystander")
    }

    /// A kill that errored signalled nothing, so the child may be running: its
    /// pid has to stay recorded for a later sweep. The guard refusing a pid that
    /// is not one of ours is the real error this produces, and the process it
    /// refused to touch must be untouched.
    #[cfg(unix)]
    #[test]
    fn a_failed_kill_keeps_the_pid_and_a_reused_pid_is_refused_not_killed() {
        let mut bystander = unrelated_process();
        let slot = slot_holding("reused", bystander.id());

        let first = sweep(&[Arc::clone(&slot)], Duration::ZERO);
        assert!(!first.is_complete(), "{}", first.describe());
        assert!(
            first.failed.iter().any(|f| f.contains("refused")),
            "a guard refusal was not told apart from a failed syscall: {}",
            first.describe()
        );
        assert_eq!(
            *lock(&slot.pid),
            Some(bystander.id()),
            "a kill that never happened cleared the pid"
        );
        assert!(
            bystander.try_wait().expect("try_wait").is_none(),
            "the sweep killed a process that is not procguard's child"
        );

        // The retry goes through the same guard and is refused again.
        let second = sweep(&[Arc::clone(&slot)], Duration::ZERO);
        assert!(!second.is_complete(), "{}", second.describe());
        assert!(
            bystander.try_wait().expect("try_wait").is_none(),
            "the retry killed a process that is not procguard's child"
        );
        let _ = bystander.kill();
        let _ = bystander.wait();
    }

    /// Retries are bounded: after [`MAX_KILL_ATTEMPTS`] failed sweeps the pid is
    /// forgotten and recorded as abandoned, and a sweep after that does nothing.
    #[cfg(unix)]
    #[test]
    fn a_kill_that_keeps_failing_is_abandoned_after_the_cap() {
        let mut bystander = unrelated_process();
        let slot = slot_holding("stuck", bystander.id());

        for attempt in 1..MAX_KILL_ATTEMPTS {
            let result = sweep(&[Arc::clone(&slot)], Duration::ZERO);
            assert!(result.abandoned.is_empty(), "attempt {attempt}");
            assert!(lock(&slot.pid).is_some(), "attempt {attempt}");
        }
        let last = sweep(&[Arc::clone(&slot)], Duration::ZERO);
        assert_eq!(last.abandoned.len(), 1, "{}", last.describe());
        assert!(last.describe().contains("ABANDONED"), "{}", last.describe());
        assert_eq!(*lock(&slot.pid), None, "an abandoned pid stayed recorded");

        let after = sweep(&[Arc::clone(&slot)], Duration::ZERO);
        assert!(after.is_complete(), "{}", after.describe());
        assert_eq!(after.already_gone, 1, "{}", after.describe());
        let _ = bystander.kill();
        let _ = bystander.wait();
    }

    /// `Ok(false)` (nothing left to signal) still clears the slot, so a pid the
    /// owner already reaped is never signalled by a later sweep.
    #[cfg(unix)]
    #[test]
    fn a_group_with_nothing_left_to_signal_clears_the_pid() {
        let mut cmd = Command::new("true");
        cmd.stdin(Stdio::null()).stdout(Stdio::null());
        let (mut child, guard) = spawn(&mut cmd, "gone", Ownership::Owned).expect("spawn");
        let pid = guard.pid().expect("registered");
        let _ = child.wait().expect("reap");
        // Reaped behind the registration's back: its group no longer exists.
        let slot = guard.slot();

        let result = sweep(&[Arc::clone(&slot)], Duration::ZERO);
        assert!(result.is_complete(), "{}", result.describe());
        assert_eq!(result.already_gone, 1, "{}", result.describe());
        assert_eq!(*lock(&slot.pid), None, "pid {pid} stayed recorded");
    }

    #[test]
    fn an_empty_sweep_reports_nothing_and_does_nothing() {
        let result = sweep(&[], CHILD_GRACE);
        assert_eq!(result, Sweep::default());
        assert!(result.is_complete());
    }

    #[test]
    fn a_failed_install_does_not_describe_itself_like_a_successful_one() {
        let armed = SignalGuard {
            installed: vec!["SIGTERM"],
            skipped: Vec::new(),
        };
        let unarmed = SignalGuard {
            installed: Vec::new(),
            skipped: vec!["no pipe".to_string()],
        };
        assert!(armed.is_armed());
        assert!(!unarmed.is_armed());
        assert_ne!(armed.describe(), unarmed.describe());
        assert!(
            unarmed
                .describe()
                .contains("no termination signal is handled"),
            "{}",
            unarmed.describe()
        );
        assert!(
            unarmed.describe().contains("no pipe"),
            "the reason was dropped: {}",
            unarmed.describe()
        );
        assert_eq!(armed.log_level(), log::Level::Info);
        // Handlers can be armed on every platform this ships on, so failing
        // to is a warning on every one.
        assert_eq!(unarmed.log_level(), log::Level::Warn);
    }

    #[test]
    fn each_console_event_maps_to_its_unix_equivalent_and_unknown_ones_to_nothing() {
        let names: Vec<_> = CONSOLE_EVENTS.iter().map(|(_, e)| e.name).collect();
        assert_eq!(
            names,
            [
                "CTRL_C",
                "CTRL_BREAK",
                "CTRL_CLOSE",
                "CTRL_LOGOFF",
                "CTRL_SHUTDOWN"
            ]
        );
        let c = console_event(CTRL_C_EVENT).expect("CTRL_C");
        assert_eq!((c.signo, c.must_finish), (2, false), "{c:?}");
        let close = console_event(CTRL_CLOSE_EVENT).expect("CTRL_CLOSE");
        assert_eq!((close.signo, close.must_finish), (1, true), "{close:?}");
        for logoff_or_shutdown in [CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT] {
            let event = console_event(logoff_or_shutdown).expect("armed");
            assert_eq!((event.signo, event.must_finish), (15, true), "{event:?}");
        }
        // The event Windows sends for none of these (and any number outside
        // the set) is not ours to answer.
        assert_eq!(console_event(3), None);
        assert_eq!(console_event(u32::MAX), None);
        // Only the events that carry a deadline make the routine wait.
        let waits: Vec<_> = CONSOLE_EVENTS
            .iter()
            .filter(|(_, e)| e.must_finish)
            .map(|(_, e)| e.name)
            .collect();
        assert_eq!(waits, ["CTRL_CLOSE", "CTRL_LOGOFF", "CTRL_SHUTDOWN"]);
    }

    const CONSOLE_PROCESS: ConsoleHost = ConsoleHost {
        attached: true,
        windowed: false,
    };

    #[test]
    fn the_guard_names_only_events_this_process_can_receive() {
        // A console program that has loaded neither windowing library: all five.
        let armed = console_guard(Ok(()), CONSOLE_PROCESS);
        assert!(armed.is_armed());
        assert_eq!(
            armed.describe(),
            "spawned children reaped on CTRL_C, CTRL_BREAK, CTRL_CLOSE, CTRL_LOGOFF, CTRL_SHUTDOWN"
        );
        assert_eq!(armed.log_level(), log::Level::Info);

        // user32 or gdi32 loaded: Windows keeps logoff and shutdown from the
        // routine, so they are not listed as armed.
        let windowed = console_guard(
            Ok(()),
            ConsoleHost {
                attached: true,
                windowed: true,
            },
        );
        assert_eq!(windowed.installed, ["CTRL_C", "CTRL_BREAK", "CTRL_CLOSE"]);
        assert_eq!(windowed.skipped.len(), 1, "{:?}", windowed.skipped);
        assert!(
            windowed.skipped[0].starts_with("CTRL_LOGOFF, CTRL_SHUTDOWN (")
                && windowed.skipped[0].contains("user32.dll"),
            "{}",
            windowed.describe()
        );
        assert!(windowed.is_armed());

        // No console: none of the five can arrive, whatever else is loaded,
        // and a handler that installed is not a handler that will be called.
        for windowed in [false, true] {
            let detached = console_guard(
                Ok(()),
                ConsoleHost {
                    attached: false,
                    windowed,
                },
            );
            assert!(!detached.is_armed(), "{}", detached.describe());
            assert!(
                detached.describe().contains("no console attached"),
                "{}",
                detached.describe()
            );
            for (_, event) in CONSOLE_EVENTS {
                assert!(
                    !detached.describe().contains(event.name),
                    "{} is claimed with no console: {}",
                    event.name,
                    detached.describe()
                );
            }
            assert_eq!(detached.log_level(), log::Level::Warn);
        }

        // A failed install says so, whatever the host could have received.
        let failed = console_guard(Err("access denied".to_string()), CONSOLE_PROCESS);
        assert!(!failed.is_armed());
        assert_eq!(
            failed.describe(),
            "no termination signal is handled; not handled: console control handler: access denied"
        );
        assert!(
            !failed.describe().contains("Windows delivers no SIGTERM"),
            "the old claim that nothing can be armed came back: {}",
            failed.describe()
        );
        assert_eq!(failed.log_level(), log::Level::Warn);
    }

    #[test]
    fn ownership_decides_containment_and_nothing_else_does() {
        assert!(Ownership::Owned.is_contained());
        assert!(!Ownership::PersonLaunched("an editor the person asked for").is_contained());
        // The reason is carried for the log; it never changes the answer.
        assert!(!Ownership::PersonLaunched("").is_contained());
        // Whatever the ownership, a child is registered, so the exit sweep and
        // a dropped registration still reach it: being left out of a job is
        // not being left out of the registry.
        #[cfg(unix)]
        for ownership in [Ownership::Owned, Ownership::PersonLaunched("test")] {
            let mut cmd = Command::new("sleep");
            cmd.arg("30");
            let (mut child, registration) =
                spawn(&mut cmd, "ownership-test", ownership).expect("spawn");
            assert_eq!(registration.pid(), Some(child.id()), "{ownership:?}");
            registration
                .stop_and_reap(&mut child, Duration::ZERO)
                .expect("reap");
            assert_eq!(registration.pid(), None, "{ownership:?}");
        }
    }

    #[test]
    fn containment_reports_uncontained_spawns_and_is_loud_only_then() {
        // A ledger of its own, so the process-wide one other tests spawn
        // through is neither read nor written here.
        let ledger = ContainmentLedger::new();
        let clean = ledger.report(JobSupport::Available, OuterJob::None);
        assert!(clean.is_active());
        assert_eq!(clean.log_level(), log::Level::Info);
        assert_eq!((clean.contained, clean.uncontained), (0, 0));

        ledger.note_contained("git status");
        ledger.note_person_launched("code", "test");
        let working = ledger.report(JobSupport::Available, OuterJob::None);
        assert!(working.is_active());
        assert_eq!(working.log_level(), log::Level::Info);
        assert_eq!(
            (
                working.contained,
                working.uncontained,
                working.person_launched
            ),
            (1, 0, 1)
        );
        assert!(
            !working.describe().contains("NOT contained"),
            "{}",
            working.describe()
        );

        ledger.note_uncontained("git fetch", "AssignProcessToJobObject: access denied");
        ledger.note_uncontained("git log", "AssignProcessToJobObject: still denied");
        let partial = ledger.report(JobSupport::Available, OuterJob::None);
        assert!(
            !partial.is_active(),
            "an uncontained child read as contained"
        );
        assert_eq!(partial.log_level(), log::Level::Warn);
        assert_eq!((partial.contained, partial.uncontained), (1, 2));
        assert_eq!(
            partial.last_error.as_deref(),
            Some("git log: AssignProcessToJobObject: still denied")
        );
        assert!(
            partial
                .describe()
                .contains("2 owned children are NOT contained")
                && partial.describe().contains("still denied"),
            "{}",
            partial.describe()
        );
        assert_ne!(partial.describe(), working.describe());

        // No job can be made at all: every owned child is uncontained, and
        // that is a warning before the first one is even spawned.
        let absent = ContainmentLedger::new().report(
            JobSupport::Unavailable("CreateJobObjectW: denied".to_string()),
            OuterJob::None,
        );
        assert!(!absent.is_active());
        assert_eq!(absent.log_level(), log::Level::Warn);
        assert!(
            absent.describe().contains("NOT contained") && absent.describe().contains("denied"),
            "{}",
            absent.describe()
        );

        // An outer job that kills on close and forbids breakaway takes what a
        // person opened, and nothing here can stop it: said, at warn.
        let trapped = ContainmentLedger::new().report(
            JobSupport::Available,
            OuterJob::Present {
                kill_on_close: true,
                breakaway_ok: false,
            },
        );
        assert_eq!(trapped.log_level(), log::Level::Warn);
        assert!(
            trapped.describe().contains("Waylode cannot prevent it"),
            "{}",
            trapped.describe()
        );
        let nested = ContainmentLedger::new().report(
            JobSupport::Available,
            OuterJob::Present {
                kill_on_close: true,
                breakaway_ok: true,
            },
        );
        assert_eq!(nested.log_level(), log::Level::Info);
        assert!(!nested.describe().contains("cannot prevent"));

        // Process groups are the Unix equivalent; this host's answer is one of
        // the two, never "unavailable".
        if cfg!(unix) {
            let here = containment();
            assert_eq!(here.jobs, JobSupport::NotApplicable);
            assert_eq!(here.outer, OuterJob::None);
            assert_eq!(here.uncontained, 0);
            assert!(!here.is_active());
            assert!(here.describe().contains("process-group leaders"));
        }
    }

    #[test]
    fn a_sweep_says_how_many_children_were_never_contained_and_only_then() {
        let clean = Sweep::default();
        assert!(!clean.describe().contains("never contained"));
        let leaky = Sweep {
            never_contained: 3,
            ..Sweep::default()
        };
        assert!(
            leaky
                .describe()
                .ends_with("3 children were never contained"),
            "{}",
            leaky.describe()
        );
    }

    /// The descriptors one child was handed, as it sees them.
    ///
    /// Listed by the shell itself rather than by `ls`, because the probe's
    /// sensitivity is the share of wall-clock each thread spends inside
    /// `Command::spawn`: dropping the second `exec` roughly doubled the theft
    /// rate this test can observe per second. Both output streams are piped,
    /// matching what `run_bounded_capped` gives every production child — two
    /// pipes per spawn is two windows per spawn.
    #[cfg(unix)]
    fn probe_descriptors() -> std::collections::BTreeSet<u32> {
        use std::io::Read;
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(r#"for f in /dev/fd/*; do echo "${f##*/}"; done"#)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, guard) =
            spawn(&mut cmd, "descriptor probe", Ownership::Owned).expect("spawn");
        // Read to end before reaping: a probe that stole a sibling's write end
        // blocks here until the thief exits, which is exactly the production
        // symptom and must not be short-circuited into a passing read.
        let mut listing = String::new();
        child
            .stdout
            .take()
            .expect("piped stdout")
            .read_to_string(&mut listing)
            .expect("read probe output");
        let status = guard.reap(|| child.wait()).expect("reap probe");
        assert!(status.success(), "descriptor probe did not run");
        listing
            .split_whitespace()
            .filter_map(|entry| entry.parse().ok())
            .collect()
    }

    /// A child must never be handed a descriptor belonging to a sibling.
    ///
    /// `std` builds pipes on macOS and the BSDs as `pipe()` followed by two
    /// `fcntl(F_SETFD, FD_CLOEXEC)` calls, so a process created on another
    /// thread in between inherits the new pipe for the rest of its life. When
    /// the stolen end is a write end the pipe never reaches EOF, and its owner
    /// hands up a prefix nothing downstream can tell from a complete short
    /// answer — which is how `git diff`, `show`, `rev-list` and `for-each-ref`
    /// output went missing in the field. [`with_inheritance_lock`] is what
    /// closes the window.
    ///
    /// Isolated into a libtest child of its own because the rest of the crate's
    /// tests fork concurrently and outside this seam: their spawns would both
    /// add thefts this test did not cause and mask the ones it did.
    ///
    /// The sample is a fixed count, not a duration, so a loaded machine loses
    /// time rather than evidence. 12,000 concurrent spawns of this shape saw
    /// 68 thefts in 4.6s against the unlocked seam, so an empty result there
    /// has probability e^-68; even at a quarter of that rate it is 4e-8. The
    /// count is asserted too: a run that spawned nothing must not read like a
    /// run that spawned everything cleanly.
    ///
    /// Opt-in, because the sample is the cost: 12,003 `sh` spawns in a
    /// 16-thread burst, on top of whatever else a developer's `cargo test` is
    /// running. On a machine that is also exec-checking every new process
    /// (macOS `syspolicyd`) that burst is what pushed the load average past
    /// 100. CI runs it in its own step (`ci.yml`, "Descriptor inheritance
    /// under concurrent spawns"), which checks the output for `1 passed` so a
    /// run that collected nothing cannot pass. Locally:
    /// `cargo test --manifest-path src-tauri/Cargo.toml --lib -- --ignored
    /// --exact procguard::tests::concurrent_spawns_never_inherit_a_siblings_descriptors`.
    #[cfg(unix)]
    #[test]
    #[ignore = "12,003 sh spawns in a 16-thread burst; run by its own CI step (ci.yml) with --ignored"]
    fn concurrent_spawns_never_inherit_a_siblings_descriptors() {
        const CHILD: &str = "GITPULSE_FD_INHERITANCE_CHILD";
        const THREADS: usize = 16;
        const PER_THREAD: usize = 750;

        if std::env::var_os(CHILD).is_none() {
            let (mut command, _harness) = crate::test_support::isolated_libtest_command(
                "procguard::tests::concurrent_spawns_never_inherit_a_siblings_descriptors",
            );
            // The child filters on `#[ignore]` too: without this it would
            // collect nothing and the `1 passed` check below would fail.
            command.arg("--ignored");
            command.arg("--test-threads=1");
            command.env(CHILD, "1");
            let run = crate::engine::process::run_bounded_capped(
                command,
                "descriptor inheritance fixture",
                Duration::from_secs(20 * 60),
                None,
                256 * 1024,
            )
            .expect("run fixture");
            assert!(
                run.success,
                "{}\n{}",
                String::from_utf8_lossy(&run.stdout),
                String::from_utf8_lossy(&run.stderr)
            );
            assert!(
                String::from_utf8_lossy(&run.stdout).contains("1 passed"),
                "fixture was not collected"
            );
            return;
        }

        // What a child is handed when nothing else is being created: its own
        // three standard descriptors plus whatever `ls` opens to read the
        // directory. Calibrated rather than written down, so the baseline is
        // the platform's and not this file's guess at it.
        let baseline = Arc::new(
            (0..3)
                .flat_map(|_| probe_descriptors())
                .collect::<std::collections::BTreeSet<u32>>(),
        );
        assert!(
            baseline.contains(&0) && baseline.contains(&1) && baseline.contains(&2),
            "the probe never reported its own standard descriptors: {baseline:?}"
        );

        let stolen = Arc::new(Mutex::new(Vec::<Vec<u32>>::new()));
        let probed = Arc::new(AtomicU64::new(0));
        let workers: Vec<_> = (0..THREADS)
            .map(|_| {
                let (baseline, stolen, probed) = (
                    Arc::clone(&baseline),
                    Arc::clone(&stolen),
                    Arc::clone(&probed),
                );
                std::thread::spawn(move || {
                    for _ in 0..PER_THREAD {
                        let extra: Vec<u32> = probe_descriptors()
                            .into_iter()
                            .filter(|fd| !baseline.contains(fd))
                            .collect();
                        probed.fetch_add(1, Ordering::Relaxed);
                        if !extra.is_empty() {
                            lock(&stolen).push(extra);
                        }
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().expect("probe thread");
        }

        let probed = probed.load(Ordering::Relaxed);
        assert_eq!(
            probed,
            (THREADS * PER_THREAD) as u64,
            "the sample never completed, so an empty result proves nothing"
        );
        let stolen = lock(&stolen);
        assert!(
            stolen.is_empty(),
            "{} of {probed} children inherited descriptors belonging to a \
             sibling: {:?}",
            stolen.len(),
            &stolen[..stolen.len().min(10)]
        );
    }

    /// A child's descriptors are taken back however its start ends: not
    /// offered, not started, or running.
    #[test]
    fn what_is_handed_over_is_always_withdrawn() {
        let run = |program: &str, offered: bool| {
            let mut steps = Vec::new();
            let started = spawn_handing_over(
                Command::new(program).arg("--version"),
                &mut steps,
                |steps| {
                    steps.push("offer");
                    if offered {
                        Ok(())
                    } else {
                        Err(io::Error::other("not offered"))
                    }
                },
                |steps| steps.push("withdraw"),
            );
            if let Ok(mut child) = started {
                child.wait().expect("wait");
                steps.push("ran");
            }
            steps
        };
        assert_eq!(run("git", true), ["offer", "withdraw", "ran"]);
        assert_eq!(run("git", false), ["offer", "withdraw"]);
        assert_eq!(run("no-such-program-here", true), ["offer", "withdraw"]);
    }

    #[test]
    fn a_program_still_open_for_writing_is_asked_for_again() {
        let busy = || io::Error::from(io::ErrorKind::ExecutableFileBusy);
        let mut asked = 0;
        let started = once_not_busy(|| {
            asked += 1;
            if asked < 3 {
                Err(busy())
            } else {
                Ok(asked)
            }
        });
        assert_eq!(started.expect("started"), 3);
        // One that stays busy is still an error, and no other error is retried.
        let stays: io::Result<()> = once_not_busy(|| Err(busy()));
        assert_eq!(stays.unwrap_err().kind(), io::ErrorKind::ExecutableFileBusy);
        let mut asked = 0;
        let missing: io::Result<()> = once_not_busy(|| {
            asked += 1;
            Err(io::ErrorKind::NotFound.into())
        });
        assert_eq!(
            (missing.unwrap_err().kind(), asked),
            (io::ErrorKind::NotFound, 1)
        );
    }

    /// [`spawn`] takes the inheritance lock, deterministically.
    ///
    /// The statistical sibling above proves the outcome but only on a machine
    /// where the window is wide enough to be hit; this one proves the
    /// mechanism on every machine, and is the case that fails loudly if the
    /// lock is ever lifted out of [`spawn`] again. It can only fail in one
    /// direction — a slow machine makes the observed wait longer, never
    /// shorter.
    #[cfg(unix)]
    #[test]
    fn spawning_waits_behind_the_inheritance_lock() {
        const HELD: Duration = Duration::from_millis(300);
        static TAKEN: AtomicBool = AtomicBool::new(false);

        TAKEN.store(false, Ordering::SeqCst);
        let holder = std::thread::spawn(|| {
            with_inheritance_lock(|| {
                TAKEN.store(true, Ordering::SeqCst);
                std::thread::sleep(HELD);
            })
        });
        // Measure the wait, not the thread start-up.
        let armed = Instant::now() + Duration::from_secs(10);
        while !TAKEN.load(Ordering::SeqCst) {
            assert!(Instant::now() < armed, "the holder never took the lock");
            std::thread::yield_now();
        }

        let mut cmd = Command::new("true");
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let started = Instant::now();
        let (mut child, guard) = spawn(&mut cmd, "gated", Ownership::Owned).expect("spawn");
        let waited = started.elapsed();
        let _ = guard.reap(|| child.wait());
        holder.join().expect("holder");

        assert!(
            waited >= HELD / 2,
            "spawning took {waited:?} while another thread held the \
             inheritance lock for {HELD:?}, so it created a process inside \
             someone else's pre-FD_CLOEXEC window"
        );
    }

    /// A child that has forked but gets no processor to reach its exec (the
    /// background band on a busy Mac) holds up no other process creation, and
    /// its own spawn still waits for it and for nobody else's.
    #[cfg(unix)]
    #[test]
    fn a_banded_child_stuck_before_its_exec_holds_up_no_other_spawn() {
        // Its own process: the stuck child holds a copy of every descriptor of
        // the process it was forked from, other tests' pipes included.
        const CHILD: &str = "GITPULSE_STUCK_BANDED_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let (mut command, _harness) = crate::test_support::isolated_libtest_command(
                "procguard::tests::a_banded_child_stuck_before_its_exec_holds_up_no_other_spawn",
            );
            command.env(CHILD, "1");
            let run = crate::engine::process::run_bounded_capped(
                command,
                "stuck banded child fixture",
                Duration::from_secs(180),
                None,
                256 * 1024,
            )
            .expect("run fixture");
            let out = String::from_utf8_lossy(&run.stdout);
            assert!(
                run.success && out.contains("1 passed"),
                "{out}\n{}",
                String::from_utf8_lossy(&run.stderr)
            );
            return;
        }

        const GIVE_UP_MS: libc::c_int = 60_000;
        let (mut go, gone) = std::os::unix::net::UnixStream::pair().expect("pair");
        let banded = std::thread::spawn(move || {
            let mut cmd = Command::new("true");
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let ready = std::os::fd::AsRawFd::as_raw_fd(&gone);
            let (mut child, guard) = spawn_banded(&mut cmd, "stuck", Ownership::Owned, move || {
                let mut release = libc::pollfd {
                    fd: ready,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: `write` and `poll` are async-signal-safe, on a
                // descriptor the parent keeps open past the spawn.
                let released = unsafe {
                    libc::write(ready, b"x".as_ptr().cast(), 1);
                    libc::poll(&mut release, 1, GIVE_UP_MS)
                };
                if released == 1 {
                    Ok(())
                } else {
                    Err(io::Error::from_raw_os_error(libc::ETIMEDOUT))
                }
            })
            .expect("the other spawns waited for the stuck child");
            let _ = guard.reap(|| child.wait());
            drop(gone);
        });
        io::Read::read_exact(&mut go, &mut [0]).expect("the child is before its exec");

        // Several, so that a hold that was taken over is also handed on.
        for _ in 0..3 {
            let mut cmd = Command::new("true");
            let (mut child, guard) =
                spawn(&mut cmd, "clicked", Ownership::Owned).expect("spawn beside it");
            let _ = guard.reap(|| child.wait());
        }
        assert!(
            !banded.is_finished(),
            "the banded spawn returned before its child's exec"
        );
        // A byte, not a close: the child holds a copy of this end too.
        io::Write::write_all(&mut go, b"x").expect("release the child");
        banded.join().expect("banded");
        // The hold that was taken over released nobody else's.
        with_inheritance_lock(|| ());
    }

    /// One who began waiting under an ordinary hold learns that a banded one
    /// followed it, and does not sleep until that child's exec.
    #[test]
    fn a_waiter_from_before_a_banded_hold_still_sees_its_child_fork() {
        static CREATION: CreationLock = CreationLock::new();
        static FORKED: AtomicBool = AtomicBool::new(false);
        let first = CREATION.acquire(None);
        let (got_tx, got_rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let _held = CREATION.acquire(None);
            got_tx.send(()).unwrap();
        });
        // Let it go to sleep under the ordinary hold. Too short a sleep can
        // only make this test pass.
        std::thread::sleep(Duration::from_millis(200));
        // A release whose one wake-up did not go to that waiter.
        lock(&CREATION.hold).held = false;
        let banded = CREATION.acquire(Some(&FORKED));
        FORKED.store(true, Ordering::Release);
        got_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("the waiter slept through the banded hold");
        waiter.join().unwrap();
        drop(banded);
        drop(first); // its turn is over, so this releases nothing
        assert!(!lock(&CREATION.hold).held);
    }

    /// A holder whose hold was taken over must not end its successor's.
    #[test]
    fn a_hold_that_was_taken_over_releases_nothing() {
        static CREATION: CreationLock = CreationLock::new();
        static FORKED: AtomicBool = AtomicBool::new(false);
        let first = CREATION.acquire(Some(&FORKED));
        FORKED.store(true, Ordering::Release);
        let second = CREATION.acquire(None);
        drop(first);
        assert!(lock(&CREATION.hold).held, "the second hold was released");
        drop(second);
        assert!(!lock(&CREATION.hold).held);
    }

    /// The same for children nothing registers: every way `LockedSpawn`
    /// creates one waits for the lock.
    #[test]
    fn locked_spawns_wait_behind_the_inheritance_lock() {
        const HELD: Duration = Duration::from_millis(300);
        type Create = fn(&mut Command) -> io::Result<()>;
        let creators: [(&str, Create); 3] = [
            ("spawn_locked", |cmd| cmd.spawn_locked()?.wait().map(drop)),
            ("output_locked", |cmd| cmd.output_locked().map(drop)),
            ("status_locked", |cmd| cmd.status_locked().map(drop)),
        ];
        for (name, create) in creators {
            let (taken_tx, taken_rx) = std::sync::mpsc::channel();
            let holder = std::thread::spawn(move || {
                with_inheritance_lock(|| {
                    taken_tx.send(()).unwrap();
                    std::thread::sleep(HELD);
                })
            });
            taken_rx.recv().unwrap();
            let mut cmd = Command::new("true");
            let started = Instant::now();
            create(&mut cmd).expect(name);
            let waited = started.elapsed();
            holder.join().expect("holder");
            assert!(
                waited >= HELD / 2,
                "{name} took {waited:?} while the lock was held for {HELD:?}"
            );
        }
    }

    /// `output_locked` has `output`'s defaults: stdin closed, both streams
    /// captured.
    #[cfg(unix)]
    #[test]
    fn output_locked_closes_stdin_and_captures_both_streams() {
        // A stdin the caller pointed at a file is replaced, as documented:
        // `cat` must read nothing.
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in");
        std::fs::write(&input, "in").unwrap();
        let out = Command::new("sh")
            .args(["-c", "cat; printf out; printf err >&2"])
            .stdin(std::fs::File::open(&input).unwrap())
            .output_locked()
            .expect("sh");
        assert!(out.status.success());
        assert_eq!(out.stdout, b"out");
        assert_eq!(out.stderr, b"err");
    }

    /// A process this test owns, in a group of its own that procguard never
    /// registered: the stand-in for "everyone else's processes". If a signal
    /// ever leaves the groups under test, this is what it reaches.
    #[cfg(unix)]
    struct Bystander(Child);

    #[cfg(unix)]
    impl Bystander {
        fn start() -> Bystander {
            use std::os::unix::process::CommandExt;
            let mut cmd = Command::new("sleep");
            cmd.arg("120")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .process_group(0);
            Bystander(cmd.spawn_locked().expect("bystander"))
        }

        fn alive(&mut self) -> bool {
            matches!(self.0.try_wait(), Ok(None))
        }
    }

    #[cfg(unix)]
    impl Drop for Bystander {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Two hundred process groups, half of them with a descendant that
    /// outlives its leader's direct kill, torn down by sixteen threads at once.
    /// Nothing outside them may be signalled: a bystander in a group of its own
    /// and this test process (which would not survive `killpg(0, ..)`) both
    /// outlive it, and every group under test is gone.
    #[cfg(unix)]
    #[test]
    fn two_hundred_concurrent_teardowns_signal_nothing_outside_their_groups() {
        let mut bystander = Bystander::start();
        let mut started = Vec::new();
        for index in 0..200 {
            let mut cmd = Command::new("sh");
            let script = if index % 2 == 0 {
                "sleep 60 & echo $!; exec sleep 60"
            } else {
                "exec sleep 60"
            };
            cmd.arg("-c")
                .arg(script)
                .stdin(Stdio::null())
                .stdout(Stdio::piped());
            let (mut child, guard) =
                spawn(&mut cmd, "teardown-stress", Ownership::Owned).expect("spawn");
            let helper = (index % 2 == 0).then(|| announced_pid(&mut child));
            started.push((child, guard, helper));
        }
        let pending = Mutex::new(started);
        let helpers = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..16 {
                scope.spawn(|| loop {
                    let Some((mut child, guard, helper)) = lock(&pending).pop() else {
                        return;
                    };
                    if let Some(helper) = helper {
                        lock(&helpers).push(helper);
                    }
                    guard.ask_then_stop_and_reap(&mut child).expect("reap");
                    // A second teardown of the same entry must find nothing to
                    // signal: the pid was forgotten when it was reaped.
                    guard.kill_tree(&mut child);
                    assert_eq!(guard.pid(), None);
                });
            }
        });
        for helper in lock(&helpers).iter() {
            assert!(
                wait_gone(*helper, Duration::from_secs(10)),
                "descendant {helper} survived its group's teardown"
            );
        }
        assert!(
            bystander.alive(),
            "a signal reached a group nobody asked for"
        );
    }

    /// Sixteen threads closing one registration at once: one of them signals,
    /// the rest find the pid forgotten, and none of them signals the group a
    /// recycled pid might now lead.
    #[cfg(unix)]
    #[test]
    fn sixteen_racing_closers_of_one_child_signal_it_once_and_only_it() {
        let mut bystander = Bystander::start();
        let mut cmd = Command::new("sleep");
        cmd.arg("60").stdin(Stdio::null()).stdout(Stdio::null());
        let (child, guard) = spawn(&mut cmd, "closers", Ownership::Owned).expect("spawn");
        let child = Mutex::new(child);
        std::thread::scope(|scope| {
            for _ in 0..16 {
                scope.spawn(|| {
                    let mut child = lock(&child);
                    guard
                        .stop_and_reap(&mut child, Duration::ZERO)
                        .expect("every closer sees the child reaped");
                });
            }
        });
        assert_eq!(guard.pid(), None);
        assert!(bystander.alive());
    }

    /// The case no public API can reach, run where it cannot hurt: a helper
    /// process in a group of its own aims the signal path at its own group and
    /// at group 0. Before the guard, the helper killed itself and this test saw
    /// a signal exit; now both are refused and it exits cleanly.
    #[cfg(unix)]
    #[test]
    fn the_signal_path_refuses_its_own_group_even_when_asked_to_kill_it() {
        use std::os::unix::process::{CommandExt, ExitStatusExt};
        if std::env::var_os("PROCGUARD_SELF_AIM").is_some() {
            let me = unsafe { libc::getpgrp() } as u32;
            let pid = unsafe { libc::getpid() } as u32;
            let ppid = unsafe { libc::getppid() } as u32;
            let sid = unsafe { libc::getsid(0) } as u32;
            for target in [me, pid, ppid, sid, 0, 1, u32::MAX] {
                assert!(sys::force_kill(target, "self-aim").is_err(), "{target}");
                assert!(sys::request_stop(target, "self-aim").is_err(), "{target}");
            }
            return;
        }
        let mut cmd = Command::new(std::env::current_exe().expect("test binary"));
        cmd.args([
            "--exact",
            "procguard::tests::the_signal_path_refuses_its_own_group_even_when_asked_to_kill_it",
            "--nocapture",
        ])
        .env("PROCGUARD_SELF_AIM", "1")
        .stdin(Stdio::null())
        .process_group(0);
        let status = cmd.status_locked().expect("helper");
        assert_eq!(
            status.signal(),
            None,
            "the helper was signalled: {status:?}"
        );
        assert!(status.success(), "{status:?}");
    }

    /// Windows installs a console control handler and reports what this
    /// process can be delivered. Which events those are depends on the runner
    /// (a console attached, user32 loaded), so the test holds the report to the
    /// probe and to never describing a failed install.
    #[cfg(windows)]
    #[test]
    fn windows_installs_the_console_control_handler_and_reports_what_it_can_receive() {
        let guard = install_signal_handlers();
        assert!(
            !guard.describe().contains("console control handler:"),
            "the install failed: {}",
            guard.describe()
        );
        let host = sys::console_host();
        assert_eq!(guard.is_armed(), host.attached, "{}", guard.describe());
        if host.attached {
            assert!(guard.describe().contains("CTRL_C"), "{}", guard.describe());
            assert_eq!(
                guard.describe().contains("CTRL_SHUTDOWN, ")
                    || guard.describe().ends_with("CTRL_SHUTDOWN"),
                !host.windowed,
                "{}",
                guard.describe()
            );
            assert_eq!(guard.log_level(), log::Level::Info);
        }
    }
}

/// Adversarial tests for the "keep the pid when the kill did not happen" fix.
#[cfg(all(test, unix))]
mod adv_keep_pid_tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    fn slot_holding(label: &str, pid: u32) -> Slot {
        Arc::new(Entry {
            label: label.to_string(),
            pid: Mutex::new(Some(pid)),
            kill_failures: AtomicU32::new(0),
            born: window_around(pid),
            job: sys::JobSlot::none(),
        })
    }

    fn bystander() -> Child {
        let mut cmd = Command::new("sleep");
        cmd.arg("30").stdin(Stdio::null()).stdout(Stdio::null());
        cmd.spawn_locked().expect("bystander")
    }

    fn reap(mut c: Child) {
        let _ = c.kill();
        let _ = c.wait();
    }

    /// ATTACK 1: `Registration::drop` takes the pid, force_kill is refused, and
    /// the registry entry is then removed, so the exit sweep can never retry it.
    #[test]
    fn adv_drop_after_a_failed_kill_leaves_the_entry_for_the_exit_sweep() {
        let b = bystander();
        let slot = slot_holding("adv-drop", b.id());
        let key = next_key();
        lock(registry()).insert(key, Arc::clone(&slot));
        let registration = Registration {
            key,
            slot: Arc::clone(&slot),
        };
        drop(registration);
        let still_registered = lock(registry()).remove(&key).is_some();
        let pid_after = *lock(&slot.pid);
        reap(b);
        assert!(
            still_registered && pid_after.is_some(),
            "drop forgot a pid whose kill was refused (registered={still_registered}, pid={pid_after:?}); \
             reap_all can no longer retry it"
        );
    }

    /// ATTACK 1b: `kill_tree` ignores the error but must not forget the pid, and
    /// suppresses direct child.kill() backstop when force_kill is refused.
    #[test]
    fn adv_kill_tree_after_a_failed_kill_keeps_the_pid() {
        let b = bystander();
        let key = next_key();
        let slot = slot_holding("adv-tree", b.id());
        let registration = Registration {
            key,
            slot: Arc::clone(&slot),
        };
        let mut backstop = bystander();
        registration.kill_tree(&mut backstop);
        let pid_after = *lock(&slot.pid);
        let alive = b_alive(&b);
        let backstop_alive = b_alive(&backstop);
        reap(backstop);
        // Not registered in the global registry: forget the Registration's drop.
        std::mem::forget(registration);
        reap(b);
        assert!(
            pid_after.is_some(),
            "kill_tree forgot a pid it failed to kill"
        );
        assert!(
            alive,
            "kill_tree killed a process outside procguard's groups"
        );
        assert!(
            backstop_alive,
            "kill_tree direct child.kill() backstop must be suppressed when force_kill is refused"
        );
    }

    /// A kill the signal guard refuses leaves the child running and unsignalled;
    /// the reap that follows must give up at its bound, say the child was not
    /// reaped, and leave the pid registered. Before, it was an unbounded
    /// `wait` on a child nothing had signalled.
    #[test]
    fn a_refused_kill_leaves_a_bounded_reap_that_reports_not_reaped() {
        let mut b = bystander();
        let slot = slot_holding("adv-bounded-reap", b.id());
        let registration = Registration {
            key: next_key(),
            slot: Arc::clone(&slot),
        };
        let started = Instant::now();
        let outcome = registration.stop_and_reap(&mut b, Duration::ZERO);
        let elapsed = started.elapsed();
        let pid_after = *lock(&slot.pid);
        let alive = b_alive(&b);
        // Not in the global registry: forget the Registration's drop, then
        // clean up the one pid this test started.
        std::mem::forget(registration);
        reap(b);
        let error = outcome.expect_err("a child that was never signalled cannot have been reaped");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{error}");
        assert!(error.to_string().contains("NOT reaped"), "{error}");
        assert!(
            elapsed < REAP_BOUND + CHILD_GRACE * 4,
            "the reap took {elapsed:?}, past its {REAP_BOUND:?} bound"
        );
        assert!(alive, "the refused kill still signalled the child");
        assert!(
            pid_after.is_some(),
            "a child that was not reaped had its pid forgotten"
        );
    }

    /// A refused kill leaves a bounded reap; that reap's waits belong to the
    /// caller, so a test clock sees them and an owner that drains pipes inside
    /// `wait` keeps draining. Before, the reap slept on the real clock.
    #[test]
    fn a_refused_kill_reap_waits_through_the_callers_wait() {
        let mut b = bystander();
        let slot = slot_holding("adv-reap-wait", b.id());
        let registration = Registration {
            key: next_key(),
            slot: Arc::clone(&slot),
        };
        let mut spans: Vec<Duration> = Vec::new();
        let outcome = registration.stop_and_reap_bounded(
            &mut b,
            Duration::ZERO,
            &mut |span| spans.push(span),
            LIVENESS_POLL * 3,
        );
        let pid_after = *lock(&slot.pid);
        std::mem::forget(registration);
        reap(b);
        let error = outcome.expect_err("a child that was never signalled cannot have been reaped");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{error}");
        assert!(error.to_string().contains("NOT reaped"), "{error}");
        assert!(
            !spans.is_empty(),
            "the bounded reap never called the caller's wait"
        );
        assert!(
            spans.iter().all(|s| !s.is_zero() && *s <= LIVENESS_POLL),
            "a wait span left (0, LIVENESS_POLL]: {spans:?}"
        );
        assert!(
            pid_after.is_some(),
            "an unreaped child had its pid forgotten"
        );
    }

    /// The public path at the production `REAP_BOUND` hands its wait to the
    /// reap: the first wait kills the (refused, so far unsignalled) child, and
    /// the reap must then collect it and unregister.
    #[test]
    fn stop_and_reap_waiting_routes_the_bounded_reap_through_the_callers_wait() {
        let mut b = bystander();
        let pid = b.id() as i32;
        let slot = slot_holding("adv-reap-route", b.id());
        let registration = Registration {
            key: next_key(),
            slot: Arc::clone(&slot),
        };
        let mut calls = 0u32;
        let outcome = registration.stop_and_reap_waiting(&mut b, Duration::ZERO, &mut |_| {
            calls += 1;
            if calls == 1 {
                // SAFETY: `pid` is this test's own unreaped child, so it
                // cannot have been recycled.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        });
        let pid_after = *lock(&slot.pid);
        std::mem::forget(registration);
        reap(b);
        let status = outcome.expect("the caller's wait killed the child; the reap must collect it");
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(libc::SIGKILL)
        );
        assert!(calls >= 1, "the reap never called the caller's wait");
        assert_eq!(pid_after, None, "a reaped child stayed registered");
    }

    /// A group kill that reached members but not the leader says nothing about
    /// the leader, so the direct kill must still follow; otherwise the blocking
    /// wait that comes next never returns.
    #[test]
    fn a_group_kill_that_missed_the_leader_still_kills_the_direct_child() {
        let (mut child, guard) = registered_sh("exec sleep 30", "missed-leader", false);
        let outcome = guard.kill_tree_outcome_via(&mut child, |_, _| Ok(true));
        let gone = crate::test_support::wait_until(Duration::from_secs(5), || {
            super::sys::exited_without_reaping(child.id())
        });
        if !gone {
            guard.kill_tree(&mut child);
        }
        let status = guard.reap(|| child.wait()).expect("reap");
        assert_eq!(outcome, KillOutcome::Delivered);
        assert!(
            gone,
            "the direct kill was skipped after a group kill that reached only members"
        );
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(libc::SIGKILL)
        );
    }

    /// ATTACK: a zero bound allows one poll and no wait; the child is not
    /// reaped, so the pid stays registered.
    #[test]
    fn adv_a_zero_reap_bound_never_calls_the_callers_wait() {
        let mut b = bystander();
        let slot = slot_holding("adv-zero-bound", b.id());
        let registration = Registration {
            key: next_key(),
            slot: Arc::clone(&slot),
        };
        let mut calls = 0u32;
        let outcome = registration.stop_and_reap_bounded(
            &mut b,
            Duration::ZERO,
            &mut |_| calls += 1,
            Duration::ZERO,
        );
        let pid_after = *lock(&slot.pid);
        std::mem::forget(registration);
        reap(b);
        let error = outcome.expect_err("an unsignalled child cannot be reaped");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{error}");
        assert_eq!(calls, 0, "a zero bound still waited");
        assert!(pid_after.is_some(), "an unreaped child was forgotten");
    }

    /// ATTACK: a wait that returns at once must not end the reap early or hang
    /// it: the Instant deadline decides, and the pid is kept.
    #[test]
    fn adv_a_wait_that_returns_at_once_still_ends_at_the_bound() {
        let mut b = bystander();
        let slot = slot_holding("adv-noop-wait", b.id());
        let registration = Registration {
            key: next_key(),
            slot: Arc::clone(&slot),
        };
        let bound = LIVENESS_POLL * 2;
        let mut spans: Vec<Duration> = Vec::new();
        let outcome = registration.stop_and_reap_bounded(
            &mut b,
            Duration::ZERO,
            &mut |span| spans.push(span),
            bound,
        );
        let pid_after = *lock(&slot.pid);
        std::mem::forget(registration);
        reap(b);
        let error = outcome.expect_err("an unsignalled child cannot be reaped");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{error}");
        assert!(!spans.is_empty());
        assert!(
            spans
                .iter()
                .all(|s| !s.is_zero() && *s <= LIVENESS_POLL.min(bound)),
            "{spans:?}"
        );
        assert!(pid_after.is_some());
    }

    /// ATTACK: the caller's wait runs outside the entry lock (an owner that
    /// drains may touch the registration), and a panic in it leaves the pid
    /// registered and the lock free so the drop's retry can still kill it.
    #[test]
    fn adv_a_panicking_wait_leaves_the_pid_registered_and_the_lock_free() {
        let mut b = bystander();
        let slot = slot_holding("adv-panic-wait", b.id());
        let registration = Registration {
            key: next_key(),
            slot: Arc::clone(&slot),
        };
        let mut lock_was_free = false;
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            registration.stop_and_reap_bounded(
                &mut b,
                Duration::ZERO,
                &mut |_| {
                    lock_was_free = slot.pid.try_lock().is_ok();
                    panic!("owner wait failed");
                },
                LIVENESS_POLL * 3,
            )
        }));
        let pid_after = *lock(&slot.pid);
        let alive = b_alive(&b);
        std::mem::forget(registration);
        reap(b);
        assert!(caught.is_err(), "the wait's panic was swallowed");
        assert!(lock_was_free, "wait ran under the entry lock");
        assert!(pid_after.is_some(), "a panic mid-reap forgot the pid");
        assert!(alive, "the refused kill signalled the child");
    }

    /// ATTACK: a second stop-and-reap after a successful one finds the pid
    /// cleared, signals nothing and returns the cached status.
    #[test]
    fn adv_a_second_stop_and_reap_returns_the_same_status_without_signalling() {
        let (mut child, guard) = registered_sh("exit 3", "double-reap", false);
        let first = guard.stop_and_reap(&mut child, CHILD_GRACE).expect("first");
        let mut calls = 0u32;
        let second = guard
            .stop_and_reap_waiting(&mut child, Duration::ZERO, &mut |_| calls += 1)
            .expect("second");
        assert_eq!(first.code(), Some(3));
        assert_eq!(second.code(), Some(3));
        assert_eq!(calls, 0);
        assert_eq!(*lock(&guard.slot.pid), None);
    }

    /// ATTACK: the pid is already cleared, so the group kill is never asked
    /// and the direct kill is withheld (the number may be recycled).
    #[test]
    fn adv_kill_tree_outcome_via_with_no_pid_never_calls_force() {
        let mut c = bystander();
        let slot = slot_holding("via-none", c.id());
        *lock(&slot.pid) = None;
        let registration = Registration {
            key: next_key(),
            slot,
        };
        let mut asked = false;
        let outcome = registration.kill_tree_outcome_via(&mut c, |_, _| {
            asked = true;
            Ok(true)
        });
        let alive = b_alive(&c);
        std::mem::forget(registration);
        reap(c);
        assert_eq!(outcome, KillOutcome::NothingToKill);
        assert!(!asked);
        assert!(alive, "a cleared pid was signalled");
    }

    /// ATTACK: an unexpected (non-refusal) failure of the group kill still
    /// backstops with the direct kill, and a refusal never does.
    #[test]
    fn adv_kill_tree_outcome_via_backstops_a_failed_kill_but_not_a_refusal() {
        let mut failed = bystander();
        let slot = slot_holding("via-err", failed.id());
        let registration = Registration {
            key: next_key(),
            slot,
        };
        let outcome = registration
            .kill_tree_outcome_via(&mut failed, |_, _| Err(io::Error::other("kill failed")));
        let status = failed.wait().expect("wait");
        std::mem::forget(registration);
        assert_eq!(outcome, KillOutcome::Delivered);
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(libc::SIGKILL)
        );

        let mut refused = bystander();
        let slot = slot_holding("via-refused", refused.id());
        let registration = Registration {
            key: next_key(),
            slot,
        };
        let outcome = registration
            .kill_tree_outcome_via(&mut refused, |_, _| Err(signal::refusal("test refusal")));
        let alive = b_alive(&refused);
        std::mem::forget(registration);
        reap(refused);
        assert_eq!(outcome, KillOutcome::Refused);
        assert!(alive, "a refusal still killed the child");
    }

    /// ATTACK: the child already exited (a zombie) when the group kill
    /// reports it reached members: the backstop must be harmless and the
    /// reap must still collect the real status.
    #[test]
    fn adv_a_group_kill_after_the_leader_exited_still_reaps_its_status() {
        let (mut child, guard) = registered_sh("exit 7", "via-zombie", false);
        assert!(crate::test_support::wait_until(
            Duration::from_secs(5),
            || { super::sys::exited_without_reaping(child.id()) }
        ));
        let outcome = guard.kill_tree_outcome_via(&mut child, |_, _| Ok(true));
        let status = guard.reap(|| child.wait()).expect("reap");
        assert_eq!(outcome, KillOutcome::Delivered);
        assert_eq!(status.code(), Some(7), "the backstop rewrote the status");
    }

    #[test]
    fn kill_tree_does_not_call_child_kill_when_pid_is_none() {
        let mut c = bystander();
        let slot = Arc::new(Entry {
            label: "test-none".to_string(),
            pid: Mutex::new(None),
            kill_failures: AtomicU32::new(0),
            born: (0, 0),
            job: sys::JobSlot::none(),
        });
        let registration = Registration {
            key: next_key(),
            slot,
        };
        registration.kill_tree(&mut c);
        let alive = b_alive(&c);
        reap(c);
        std::mem::forget(registration);
        assert!(alive, "kill_tree called child.kill() when pid was None");
    }

    fn b_alive(c: &Child) -> bool {
        unsafe { libc::kill(c.id() as i32, 0) == 0 }
    }

    // ---- Attacks on the bounded reap (REAP_BOUND) ----

    fn registered_sh(script: &str, label: &str, piped: bool) -> (Child, Registration) {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(script).stdin(Stdio::null());
        cmd.stdout(if piped { Stdio::piped() } else { Stdio::null() });
        spawn(&mut cmd, label, Ownership::Owned).expect("spawn")
    }

    /// Blocks (no polling, no sleep) until `pid` changes state in the way
    /// `flags` names, without reaping it.
    fn wait_for_state_unreaped(pid: u32, flags: libc::c_int) {
        // SAFETY: `info` is a zeroed siginfo_t that waitid alone writes; WNOWAIT
        // leaves the child collectable.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                libc::id_t::from(pid),
                &mut info,
                flags | libc::WNOWAIT,
            )
        };
        assert_eq!(rc, 0, "waitid: {}", io::Error::last_os_error());
    }

    fn exit_code(status: ExitStatus) -> Option<i32> {
        status.code()
    }

    #[test]
    fn only_a_refused_kill_bounds_the_reap() {
        assert!(KillOutcome::Refused.bounds_reap());
        assert!(!KillOutcome::Delivered.bounds_reap());
        assert!(!KillOutcome::NothingToKill.bounds_reap());
    }

    /// A delivered kill must be waited out however short the refused-kill
    /// bound is: the child is reaped with its signal status and unregistered,
    /// never reported NOT reaped and left a zombie.
    #[test]
    fn a_delivered_kill_is_reaped_by_a_blocking_wait_not_the_refused_bound() {
        for _ in 0..8 {
            let (mut child, guard) = registered_sh("exec sleep 30", "delivered-kill", false);
            let status = guard
                .stop_and_reap_bounded(&mut child, Duration::ZERO, &mut |_| {}, Duration::ZERO)
                .expect("a delivered kill is waited out");
            assert_eq!(
                std::os::unix::process::ExitStatusExt::signal(&status),
                Some(libc::SIGKILL)
            );
            assert_eq!(guard.pid(), None, "a reaped child stayed registered");
        }
    }

    /// ATTACK 2a: a child that already exited and was never waited on is a
    /// zombie; the reap must collect it at once with its own status, not fall
    /// into the bound.
    #[test]
    fn adv_reap_collects_an_already_exited_zombie_at_once() {
        let (mut child, guard) = registered_sh("exit 3", "adv-zombie", false);
        wait_for_state_unreaped(child.id(), libc::WEXITED);
        let started = Instant::now();
        let status = guard
            .stop_and_reap(&mut child, Duration::ZERO)
            .expect("a zombie is collectable");
        let elapsed = started.elapsed();
        assert_eq!(exit_code(status), Some(3), "the kill overwrote the status");
        assert_eq!(guard.pid(), None, "a reaped zombie stayed registered");
        assert!(
            elapsed < crate::test_support::coverage_relaxed(REAP_BOUND),
            "collecting a zombie took {elapsed:?}"
        );
    }

    /// ATTACK 2b: a SIGSTOPped child that is then SIGKILLed must still be
    /// collected inside the bound.
    #[test]
    fn adv_reap_collects_a_stopped_child() {
        let (mut child, guard) = registered_sh("exec sleep 30", "adv-stopped", false);
        // SAFETY: the pid is this test's own un-reaped child.
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGSTOP) }, 0);
        wait_for_state_unreaped(child.id(), libc::WSTOPPED);
        let status = guard
            .stop_and_reap(&mut child, Duration::ZERO)
            .expect("a stopped child dies to SIGKILL and is collected");
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(libc::SIGKILL)
        );
        assert_eq!(guard.pid(), None);
    }

    /// ATTACK 2c: the leader exits while a descendant keeps the stdout pipe
    /// open and nobody reads it. try_wait does not depend on the pipe, so the
    /// reap is Ok, the leader's own status survives, and the descendant dies
    /// with the group.
    #[test]
    fn adv_reap_does_not_depend_on_a_descendant_holding_the_pipe() {
        use std::io::BufRead;
        let (mut child, guard) = registered_sh("sleep 30 & echo $!; exit 0", "adv-pipe", true);
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.as_mut().expect("stdout"))
            .read_line(&mut line)
            .expect("helper pid");
        let helper: i32 = line.trim().parse().expect("pid");
        wait_for_state_unreaped(child.id(), libc::WEXITED);
        let started = Instant::now();
        let status = guard
            .stop_and_reap(&mut child, Duration::ZERO)
            .expect("reap with the pipe still held");
        let elapsed = started.elapsed();
        assert!(status.success(), "{status:?}");
        assert!(
            elapsed < crate::test_support::coverage_relaxed(REAP_BOUND),
            "{elapsed:?}"
        );
        let until = Instant::now() + crate::test_support::coverage_relaxed(Duration::from_secs(5));
        // SAFETY: signal 0 only probes.
        while unsafe { libc::kill(helper, 0) } == 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            unsafe { libc::kill(helper, 0) } != 0,
            "the descendant survived the group kill"
        );
    }

    /// ATTACK 2d: another path already reaped the child through `poll`; a later
    /// stop_and_reap must hand back the cached status, not wait or time out.
    #[test]
    fn adv_reap_after_a_poll_already_reaped_returns_the_cached_status() {
        let (mut child, guard) = registered_sh("exit 7", "adv-cached", false);
        wait_for_state_unreaped(child.id(), libc::WEXITED);
        let first = guard
            .poll(|| child.try_wait())
            .expect("try_wait")
            .expect("exited");
        assert_eq!(guard.pid(), None);
        let started = Instant::now();
        let second = guard
            .stop_and_reap(&mut child, Duration::ZERO)
            .expect("a reaped child reports its cached status");
        assert_eq!(first, second);
        assert_eq!(exit_code(second), Some(7));
        assert!(started.elapsed() < crate::test_support::coverage_relaxed(REAP_BOUND));
    }

    /// ATTACK 2e: someone outside the registration reaped the child (ECHILD).
    /// The wait that fails has lost the child: the error comes back at once
    /// (not TimedOut, not a hang) and the pid is forgotten.
    #[test]
    fn adv_reap_of_a_child_reaped_behind_its_back_fails_fast_and_forgets_the_pid() {
        let (mut child, guard) = registered_sh("exit 0", "adv-echild", false);
        wait_for_state_unreaped(child.id(), libc::WEXITED);
        let mut raw = 0;
        // SAFETY: reaps this test's own child; the Child is not waited again by std.
        assert_eq!(
            unsafe { libc::waitpid(child.id() as i32, &mut raw, 0) },
            child.id() as i32
        );
        let started = Instant::now();
        let outcome = guard.stop_and_reap(&mut child, Duration::ZERO);
        let error = outcome.expect_err("the child was reaped by someone else");
        assert_ne!(error.kind(), io::ErrorKind::TimedOut, "{error}");
        assert_eq!(guard.pid(), None, "a lost child stayed registered");
        assert!(started.elapsed() < crate::test_support::coverage_relaxed(REAP_BOUND));
    }

    /// ATTACK 3a: the exit sweep running over the same entry while it is being
    /// reaped. Whoever signals first, the reap is Ok, the pid ends forgotten,
    /// and the sweep reports nothing failed (no signal after the pid cleared).
    #[test]
    fn adv_a_sweep_racing_the_reap_of_one_entry_neither_double_reaps_nor_fails() {
        for round in 0..12 {
            let (mut child, guard) = registered_sh("exec sleep 30", "adv-race", false);
            let slot = lock(registry())
                .get(&guard.key)
                .cloned()
                .expect("a spawned child is registered");
            let stop = AtomicBool::new(false);
            let mut failures: Vec<String> = Vec::new();
            let outcome = std::thread::scope(|scope| {
                let sweeper = scope.spawn(|| {
                    let mut failed = Vec::new();
                    while !stop.load(Ordering::Acquire) {
                        let swept = sweep(&[Arc::clone(&slot)], Duration::ZERO);
                        failed.extend(swept.failed);
                        failed.extend(swept.abandoned);
                    }
                    failed
                });
                let outcome = guard.stop_and_reap(&mut child, Duration::ZERO);
                stop.store(true, Ordering::Release);
                failures = sweeper.join().expect("sweeper");
                outcome
            });
            let status = outcome.unwrap_or_else(|e| panic!("round {round}: {e}"));
            let signal = std::os::unix::process::ExitStatusExt::signal(&status);
            assert!(
                signal == Some(libc::SIGKILL) || signal == Some(libc::SIGTERM),
                "round {round}: {status:?}"
            );
            assert_eq!(guard.pid(), None, "round {round}");
            assert!(failures.is_empty(), "round {round}: {failures:?}");
        }
    }

    /// ATTACK 3b: a reap that timed out, then the registration drops. The entry
    /// must stay registered with its pid for the exit sweep, the sweep's retries
    /// must stay bounded (MAX_KILL_ATTEMPTS, then abandoned), and the refused
    /// child must never have been signalled.
    #[test]
    fn adv_drop_after_a_timed_out_reap_keeps_the_entry_and_retries_stay_bounded() {
        let b = bystander();
        let slot = slot_holding("adv-timeout-drop", b.id());
        let key = next_key();
        lock(registry()).insert(key, Arc::clone(&slot));
        let registration = Registration {
            key,
            slot: Arc::clone(&slot),
        };
        let mut b = b;
        let error = registration
            .stop_and_reap(&mut b, Duration::ZERO)
            .expect_err("a refused kill cannot be reaped");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{error}");
        drop(registration);
        let kept = lock(registry()).contains_key(&key);
        let held = *lock(&slot.pid);
        let failures_after_drop = slot.kill_failures.load(Ordering::Relaxed);
        let mut abandoned = Vec::new();
        for _ in 0..MAX_KILL_ATTEMPTS + 2 {
            abandoned.extend(sweep(&[Arc::clone(&slot)], Duration::ZERO).abandoned);
        }
        let pid_after = *lock(&slot.pid);
        let alive = b_alive(&b);
        lock(registry()).remove(&key);
        reap(b);
        assert!(
            kept && held.is_some(),
            "drop lost the entry after a timeout"
        );
        assert_eq!(failures_after_drop, 1, "drop did not retry exactly once");
        assert_eq!(abandoned.len(), 1, "{abandoned:?}");
        assert_eq!(pid_after, None, "the retries never gave up");
        assert!(alive, "a refused pid was signalled by the retry path");
    }

    /// ATTACK 3a: a reused pid that is a non-leader in a DIFFERENT group from
    /// the test's own (a grandchild of a registered-style group leader) is
    /// refused and survives every sweep.
    #[test]
    fn adv_reused_pid_in_a_different_group_is_refused() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & echo $!; wait"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .process_group(0);
        let mut parent = cmd.spawn_locked().expect("parent");
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(parent.stdout.take().expect("stdout")),
            &mut line,
        )
        .expect("grandchild pid");
        let gpid: u32 = line.trim().parse().expect("pid");
        let slot = slot_holding("adv-othergroup", gpid);
        for _ in 0..MAX_KILL_ATTEMPTS + 1 {
            let _ = sweep(&[Arc::clone(&slot)], Duration::ZERO);
        }
        let alive = unsafe { libc::kill(gpid as i32, 0) == 0 };
        unsafe { libc::killpg(parent.id() as i32, libc::SIGKILL) };
        let _ = parent.wait();
        assert!(alive, "a process in another group was killed");
    }

    /// ATTACK 3b: the vet is group-leader + same-session only; it never compares
    /// a start time. A pid first refused (so now KEPT by the fix) that later
    /// appears as a group leader in our session, which is what a reused pid
    /// belonging to any `setpgid` child of this app looks like, is killed by the
    /// retry. Before the fix the first refusal cleared the pid and this was safe.
    #[test]
    fn adv_a_kept_pid_that_later_becomes_a_leader_is_not_killed() {
        let mut cmd = Command::new("perl");
        cmd.args(["-e", "<STDIN>; setpgrp(0,0); sleep 30"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null());
        let mut p = cmd.spawn_locked().expect("perl");
        let pid = p.id();
        // The slot's spawn window is long past: this pid was reused.
        let slot = slot_spawned_at("adv-leader", pid, 1);
        let first = sweep(&[Arc::clone(&slot)], Duration::ZERO);
        assert!(!first.failed.is_empty(), "setup: first sweep must refuse");
        // The same pid becomes a group leader in our session.
        p.stdin.take().expect("stdin").write_all(b"\n").expect("go");
        let deadline = Instant::now() + Duration::from_secs(5);
        while unsafe { libc::getpgid(pid as i32) } != pid as i32 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(unsafe { libc::getpgid(pid as i32) }, pid as i32, "setup");
        let _ = sweep(&[Arc::clone(&slot)], Duration::ZERO);
        std::thread::sleep(Duration::from_millis(100));
        let alive = p.try_wait().expect("try_wait").is_none();
        unsafe { libc::killpg(pid as i32, libc::SIGKILL) };
        let _ = p.kill();
        let _ = p.wait();
        assert!(
            alive,
            "the retry killed a process that merely reused a kept pid: the guard has no start-time identity"
        );
    }

    /// ATTACK 4: two sweeps racing on one slot abandon it exactly once.
    #[test]
    fn adv_racing_sweeps_abandon_exactly_once() {
        let b = bystander();
        let slot = slot_holding("adv-race", b.id());
        let abandoned = Arc::new(AtomicU32::new(0));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let slot = Arc::clone(&slot);
                let abandoned = Arc::clone(&abandoned);
                std::thread::spawn(move || {
                    for _ in 0..20 {
                        let r = sweep(&[Arc::clone(&slot)], Duration::ZERO);
                        abandoned.fetch_add(r.abandoned.len() as u32, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("sweeper");
        }
        let attempts = slot.kill_failures.load(Ordering::SeqCst);
        reap(b);
        assert_eq!(abandoned.load(Ordering::SeqCst), 1);
        assert_eq!(attempts, MAX_KILL_ATTEMPTS);
        assert_eq!(*lock(&slot.pid), None);
    }

    /// A kept pid whose holder cannot be proven to be the recorded process is
    /// not signalled on retry, and is recorded as abandoned with the reason.
    #[test]
    fn a_retry_without_a_matching_identity_signals_nothing_and_abandons() {
        let mut b = bystander();
        // No usable spawn window: the first refusal keeps the pid, and the
        // retry cannot prove the holder is ours.
        let slot = slot_spawned_at("adv-identity", b.id(), 0);
        let _ = sweep(&[Arc::clone(&slot)], Duration::ZERO);
        assert!(
            lock(&slot.pid).is_some(),
            "setup: the first refusal keeps the pid"
        );
        let retry = sweep(&[Arc::clone(&slot)], Duration::ZERO);
        assert_eq!(retry.abandoned.len(), 1, "{}", retry.describe());
        assert!(
            retry.describe().contains("identity not confirmed"),
            "{}",
            retry.describe()
        );
        assert_eq!(*lock(&slot.pid), None);
        assert!(b.try_wait().expect("try_wait").is_none());
        reap(b);
    }

    /// Failing drops leave their entries for the exit sweep, but only up to a
    /// bound: the registry does not grow with every failure.
    #[test]
    fn adv_many_failing_drops_leave_a_bounded_number_of_entries() {
        let mut keep = Vec::new();
        let mut keys = Vec::new();
        for _ in 0..LEFT_BEHIND_CAP + 8 {
            let b = bystander();
            let key = next_key();
            let slot = slot_holding("adv-many", b.id());
            lock(registry()).insert(key, Arc::clone(&slot));
            drop(Registration { key, slot });
            keys.push(key);
            keep.push(b);
        }
        let left = {
            let registry = lock(registry());
            keys.iter().filter(|k| registry.contains_key(k)).count()
        };
        {
            let mut registry = lock(registry());
            for key in &keys {
                registry.remove(key);
            }
        }
        for b in keep {
            reap(b);
        }
        assert!(left > 0, "failing drops left nothing for the exit sweep");
        assert!(left <= LEFT_BEHIND_CAP, "{left} entries left behind");
    }

    /// An `EINVAL` from the system call is not this module's refusal.
    #[test]
    fn a_syscall_einval_is_not_labelled_a_refusal() {
        let einval = io::Error::from_raw_os_error(libc::EINVAL);
        assert_eq!(einval.kind(), io::ErrorKind::InvalidInput);
        assert!(!is_refusal(&einval));
        let refused = sys::force_kill(0, "zero").expect_err("pid 0 is refused");
        assert!(is_refusal(&refused));
    }

    /// The case a start time read at the first failure gets wrong: the pid was
    /// already reused before any kill was tried, so the first attempt is
    /// refused and the pid is kept. The retry must compare against the window
    /// the child was spawned in, find the holder started long after it, and
    /// not signal it.
    #[test]
    fn a_pid_reused_before_any_kill_is_refused_and_never_retried() {
        let mut b = bystander();
        let slot = slot_spawned_at("adv-reused-early", b.id(), wall_us() - 3_600_000_000);
        let first = sweep(&[Arc::clone(&slot)], Duration::ZERO);
        assert!(
            !first.failed.is_empty(),
            "setup: the first attempt is refused"
        );
        assert!(lock(&slot.pid).is_some(), "setup: the refused pid is kept");
        let retry = sweep(&[Arc::clone(&slot)], Duration::ZERO);
        assert_eq!(retry.abandoned.len(), 1, "{}", retry.describe());
        assert!(
            retry.describe().contains("identity not confirmed"),
            "{}",
            retry.describe()
        );
        assert_eq!(*lock(&slot.pid), None);
        assert!(b.try_wait().expect("try_wait").is_none());
        reap(b);
    }

    /// The slack's justification: spawn children under CPU load and record how
    /// far each start time sits inside its window. Both margins must be
    /// non-negative to within the slack, and the observed extremes are printed
    /// so the constant can be re-derived (`-- --nocapture`).
    #[cfg(unix)]
    #[test]
    fn spawn_start_times_sit_inside_the_window_under_load() {
        let stop = Arc::new(AtomicBool::new(false));
        let hogs: Vec<_> = (0..std::thread::available_parallelism().map_or(4, |n| n.get() * 2))
            .map(|_| {
                let stop = Arc::clone(&stop);
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        std::hint::black_box(0u64.wrapping_add(1));
                    }
                })
            })
            .collect();
        let (mut lowest_after_start, mut lowest_start_before) = (i64::MAX, i64::MAX);
        let mut children = Vec::new();
        for _ in 0..200 {
            let mut cmd = Command::new("sleep");
            cmd.arg("30").stdin(Stdio::null()).stdout(Stdio::null());
            let (child, guard) = spawn(&mut cmd, "window", Ownership::Owned).expect("spawn");
            let (before, after) = guard.slot().born;
            let start = identity_of(child.id() as i32).expect("start time");
            lowest_start_before = lowest_start_before.min(start as i64 - before as i64);
            lowest_after_start = lowest_after_start.min(after as i64 - start as i64);
            children.push((child, guard));
        }
        for (mut child, guard) in children {
            guard.kill_tree(&mut child);
            let _ = guard.reap(|| child.wait());
        }
        stop.store(true, Ordering::Relaxed);
        for hog in hogs {
            hog.join().expect("hog");
        }
        eprintln!(
            "start - before >= {lowest_start_before} us, after - start >= {lowest_after_start} us (slack {START_SLACK_US} us)"
        );
        let slack = START_SLACK_US as i64;
        assert!(lowest_start_before >= -slack, "{lowest_start_before} us");
        assert!(lowest_after_start >= -slack, "{lowest_after_start} us");
    }

    /// On macOS a start time one microsecond past the slack is refused.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_start_time_just_outside_the_macos_slack_is_refused() {
        let me = signal::Me::current();
        let (before, after) = (10_000_000_u64, 10_000_100_u64);
        let at = |t: u64| move |_: i32| Some(t);
        let vet =
            |t: u64| signal::vet_spawn_window(600, (before, after), START_SLACK_US, me, &at(t));
        assert!(vet(after + START_SLACK_US).is_ok());
        assert!(vet(before - START_SLACK_US).is_ok());
        assert!(vet(after + START_SLACK_US + 1).is_err());
        assert!(vet(before - START_SLACK_US - 1).is_err());
    }
}
