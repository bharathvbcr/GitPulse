// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! OS-observed process creation identity, captured while the PTY still owns the
//! unreaped child. A saved PID alone is never termination or ownership proof.
//!
//! Two questions are answered here, and each has three answers rather than
//! two. "Is the process I recorded still running?" and "was this PID's current
//! process already running at that instant?" can both come back *could not
//! check* — a permission error is not an absence — and run reconciliation
//! releases a slot only on a definite `Gone`. Folding `Unknown` into `Gone`
//! would hand a live agent's checkout to a second agent; folding it into
//! `Alive` would strand the slot, which is the defect this exists to end.

/// What the operating system reports about one PID right now.
pub(super) struct Birth {
    /// The creation identity recorded with a run (`process_start`).
    pub identity: String,
    /// When that process started, in nanoseconds since the Unix epoch.
    pub started_unix_nanos: u128,
    /// Exited but not yet reaped by its parent. It still holds its PID and its
    /// start time, but it runs nothing and holds nothing: for "is it still
    /// running" it is gone, for "what was its identity at launch" it is not.
    pub zombie: bool,
}

/// Whether a recorded process still exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Liveness {
    Alive,
    /// No process holds the PID, or a different (later) process does.
    Gone,
    /// The question could not be answered; never evidence of either.
    Unknown(String),
}

/// The creation identity of `pid`, for recording at launch.
pub(crate) fn read(pid: u32) -> Result<String, String> {
    match observe(pid)? {
        Some(birth) => Ok(birth.identity),
        None => Err(format!(
            "Cannot read process creation identity: process {pid} does not exist"
        )),
    }
}

/// Is the process recorded as `pid` with creation identity `expected` still
/// running? A PID now held by a different process means ours is gone.
pub(crate) fn probe(pid: u32, expected: &str) -> Liveness {
    judge_identity(observe(pid), expected)
}

/// [`probe`]'s decision, apart from reading the OS so a zombie can be tested
/// on a platform whose kernel hides them.
fn judge_identity(observed: Result<Option<Birth>, String>, expected: &str) -> Liveness {
    match observed {
        Ok(Some(birth)) if birth.identity == expected && !birth.zombie => Liveness::Alive,
        Ok(_) => Liveness::Gone,
        Err(reason) => Liveness::Unknown(reason),
    }
}

/// Is `pid` held by a process that was already running at `instant`
/// (nanoseconds since the Unix epoch)?
///
/// This is how a host that only recorded a PID and a moment can be judged
/// later: a process that started *after* that moment is a reuse of the PID,
/// so the one that was there is gone.
pub(crate) fn running_since(pid: u32, instant: u128) -> Liveness {
    judge_since(observe(pid), instant, START_SKEW_WINDOW_NS)
}

/// [`running_since`]'s decision, apart from reading the OS, with the clock-step window as an
/// argument so the Linux rule is testable on every platform.
fn judge_since(
    observed: Result<Option<Birth>, String>,
    instant: u128,
    window_ns: u128,
) -> Liveness {
    match observed {
        Ok(Some(birth)) if birth.zombie => Liveness::Gone,
        Ok(Some(birth)) if birth.started_unix_nanos <= instant => Liveness::Alive,
        Ok(Some(birth)) if birth.started_unix_nanos - instant < window_ns => Liveness::Unknown(
            "the process started later than recorded, within the clock-step window".to_string(),
        ),
        Ok(_) => Liveness::Gone,
        Err(reason) => Liveness::Unknown(reason),
    }
}

/// How much later than a recorded instant a process may appear to have started before
/// [`running_since`] calls the recorded one gone, instead of "could not tell".
///
/// Linux only. There the start is `btime` (whole seconds of boot time, from the wall clock
/// minus uptime) plus the process's ticks since boot, and `btime` moves forward when the
/// clock is stepped (an NTP step, a VM resume or snapshot restore, WSL2 host sleep): a process
/// recorded earlier then reads as starting after its own recorded start. macOS and Windows
/// read an absolute creation stamp that never moves, so their window is zero and a later
/// start is always a PID reuse.
///
/// This is a trade the owner owns. A larger window forgives bigger steps but leaves a slot or
/// brief whose agent really exited and whose PID was reused within the window held (never
/// handed to a second agent) until the window passes; a smaller one releases sooner and
/// risks dropping a live agent after a big step. Records that carry a creation identity
/// ([`stamp`]) do not depend on it.
#[cfg(target_os = "linux")]
pub(crate) const START_SKEW_WINDOW_NS: u128 = 120 * 1_000_000_000;
#[cfg(not(target_os = "linux"))]
pub(crate) const START_SKEW_WINDOW_NS: u128 = 0;

/// A process's start as one observation: the wall-clock stamp recorded as `proc_start_ns` and
/// the creation identity, read together so they describe the same process. Record both or
/// neither, and never pair an identity with a start (or a pid) that came from elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub start_ns: u64,
    pub identity: String,
}

/// The [`Stamp`] of a live, non-zombie `pid`, or `None` when it cannot be read.
pub(crate) fn stamp(pid: u32) -> Option<Stamp> {
    observe(pid)
        .ok()
        .flatten()
        .filter(|birth| !birth.zombie)
        .and_then(|birth| {
            Some(Stamp {
                start_ns: u64::try_from(birth.started_unix_nanos).ok()?,
                identity: birth.identity,
            })
        })
}

/// Is the process a record names still running? The creation identity answers when the
/// record has one: it is the kernel's own name for the process and does not move with the
/// wall clock. A legacy record without one falls back to `fallback(pid, start_ns)`, which is
/// [`running_since`] in production and an injected probe in tests.
pub(crate) fn recorded_liveness(
    pid: u32,
    start_ns: u64,
    identity: Option<&str>,
    fallback: &dyn Fn(u32, u128) -> Liveness,
) -> Liveness {
    match identity.filter(|id| !id.is_empty()) {
        Some(identity) => probe(pid, identity),
        None => fallback(pid, u128::from(start_ns)),
    }
}

/// Returns the non-zombie creation timestamp of `pid` in nanoseconds since the
/// Unix epoch, for recording `proc_start_ns` on peer registration.
pub(crate) fn started_unix_nanos(pid: u32) -> Option<u64> {
    observe(pid)
        .ok()
        .flatten()
        .filter(|birth| !birth.zombie)
        .and_then(|birth| u64::try_from(birth.started_unix_nanos).ok())
}

/// `Ok(None)` only when the OS says no such process exists.
#[cfg(target_os = "macos")]
fn observe(pid: u32) -> Result<Option<Birth>, String> {
    let native_pid = i32::try_from(pid).map_err(|_| "Invalid process ID")?;
    if native_pid <= 0 {
        return Err("Invalid process ID".into());
    }
    let size = std::mem::size_of::<libc::proc_bsdinfo>();
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    // SAFETY: the output allocation matches the requested BSDINFO layout. It
    // is read only after proc_pidinfo reports that it filled the entire struct.
    let written = unsafe {
        libc::proc_pidinfo(
            native_pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            i32::try_from(size).map_err(|_| "Invalid process info size")?,
        )
    };
    if usize::try_from(written).ok() != Some(size) {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        return Err(format!("Cannot read process creation identity: {error}"));
    }
    // SAFETY: the full initialization was established above.
    let info = unsafe { info.assume_init() };
    if info.pbi_pid != pid || info.pbi_start_tvsec == 0 {
        return Err("Invalid process creation identity".into());
    }
    Ok(Some(Birth {
        identity: format!(
            "macos:{}:{}:{}",
            pid, info.pbi_start_tvsec, info.pbi_start_tvusec
        ),
        started_unix_nanos: u128::from(info.pbi_start_tvsec) * 1_000_000_000
            + u128::from(info.pbi_start_tvusec) * 1_000,
        zombie: info.pbi_status == libc::SZOMB,
    }))
}

/// Whether a `/proc/<pid>/stat` line says the process is a zombie (`Z`) or
/// already dead (`X`). The state is the first field after the parenthesised
/// command name, which may itself contain parentheses and spaces.
#[cfg(any(target_os = "linux", test))]
fn stat_is_zombie(stat: &str) -> bool {
    stat.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .is_some_and(|state| matches!(state, "Z" | "X"))
}

#[cfg(target_os = "linux")]
fn observe(pid: u32) -> Result<Option<Birth>, String> {
    use std::io::Read;
    // Not `pid == 0` alone: a PID past `pid_t` can never have been issued, and
    // `/proc` answering "no such file" for it would read as "exited" (the macOS
    // arm refuses it the same way).
    if pid == 0 || i32::try_from(pid).is_err() {
        return Err("Invalid process ID".into());
    }
    let bounded = |path: &str, limit| -> Result<Option<String>, String> {
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        let mut text = String::new();
        match file.take(limit + 1).read_to_string(&mut text) {
            Ok(_) => {}
            // The process exited between open and read.
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => return Ok(None),
            Err(error) => return Err(error.to_string()),
        }
        if u64::try_from(text.len()).map_err(|e| e.to_string())? > limit {
            return Err("Process identity exceeds its limit".into());
        }
        Ok(Some(text))
    };
    let Some(stat) = bounded(&format!("/proc/{pid}/stat"), 8192)? else {
        return Ok(None);
    };
    let fields = stat.rsplit_once(')').ok_or("Malformed process identity")?.1;
    let start = fields
        .split_whitespace()
        .nth(19)
        .ok_or("Missing process start time")?;
    let ticks = start
        .parse::<u64>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or("Invalid process start time")?;
    let boot = bounded("/proc/sys/kernel/random/boot_id", 128)?.ok_or("Missing boot identity")?;
    let boot = boot.trim();
    if boot.len() != 36 || !boot.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return Err("Invalid boot identity".into());
    }
    let system = bounded("/proc/stat", 1 << 20)?.ok_or("Missing system statistics")?;
    let booted = system
        .lines()
        .find_map(|line| line.strip_prefix("btime "))
        .and_then(|value| value.trim().parse::<u64>().ok())
        .ok_or("Missing boot time")?;
    // SAFETY: sysconf reads a constant; it has no preconditions.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let hz = u128::try_from(hz)
        .ok()
        .filter(|hz| *hz > 0)
        .ok_or("Invalid clock tick rate")?;
    Ok(Some(Birth {
        identity: format!("linux:{boot}:{pid}:{start}"),
        started_unix_nanos: u128::from(booted) * 1_000_000_000
            + u128::from(ticks) * 1_000_000_000 / hz,
        zombie: stat_is_zombie(&stat),
    }))
}

#[cfg(target_os = "windows")]
fn observe(pid: u32) -> Result<Option<Birth>, String> {
    use crate::sysload::winproc::{self, sys};
    if pid == 0 {
        return Err("Invalid process ID".into());
    }
    // Query-only handle; no inherited access or mutation of the child.
    let handle = match sys::open(pid, sys::QUERY_LIMITED) {
        Ok(handle) => handle,
        Err(sys::OpenFail::Gone) => return Ok(None),
        Err(other) => return Err(other.message()),
    };
    let times = sys::times(&handle)?;
    // A process another handle keeps open still answers, with an exit time.
    if times.exited {
        return Ok(None);
    }
    if times.creation_ticks == 0 {
        return Err("Invalid process creation identity".into());
    }
    Ok(Some(Birth {
        identity: format!("windows:{pid}:{}", times.creation_ticks),
        started_unix_nanos: winproc::unix_nanos(times.creation_ticks),
        zombie: false,
    }))
}

/// The process that started this one, on Windows, where `getppid` has no
/// counterpart in `std`. The Toolhelp snapshot records each process's parent
/// pid as of its creation, and Windows reuses pids, so the answer stands only
/// when the parent was created no later than this process: a "parent" that
/// started after its child is a different process that took the pid.
#[cfg(target_os = "windows")]
pub(crate) fn parent_pid() -> Option<u32> {
    use crate::sysload::winproc::sys;
    let me = std::process::id();
    let entries = sys::snapshot(crate::sysload::procscan::MAX_SCANNED_PROCESSES).ok()?;
    let parent = entries
        .iter()
        .find(|entry| entry.pid == me)
        .map(|entry| entry.parent)
        .filter(|pid| *pid != 0)?;
    let mine = observe(me).ok().flatten()?;
    let theirs = observe(parent).ok().flatten()?;
    (theirs.started_unix_nanos <= mine.started_unix_nanos).then_some(parent)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
compile_error!("Task terminal process identity requires a platform adapter");

#[cfg(test)]
mod tests {
    use super::{
        judge_identity, judge_since, probe, read, recorded_liveness, running_since, stamp,
        stat_is_zombie, Birth, Liveness, START_SKEW_WINDOW_NS,
    };
    use crate::procguard::LockedSpawn;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn now() -> u128 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    }

    /// Windows only (CI): the parent of a test process is a live process that
    /// started before it, and `running_since` agrees under the recorded start.
    #[cfg(target_os = "windows")]
    #[test]
    fn a_windows_parent_is_found_and_alive_at_its_recorded_start() {
        let parent = super::parent_pid().expect("a test process has a live parent");
        assert_ne!(parent, std::process::id());
        let start = super::started_unix_nanos(parent).expect("the parent's start");
        assert_eq!(running_since(parent, u128::from(start)), Liveness::Alive);
    }

    #[test]
    fn own_process_creation_identity_is_stable_and_not_just_a_pid() {
        let id = read(std::process::id()).unwrap();
        assert_eq!(read(std::process::id()).unwrap(), id);
        assert!(id.split(':').count() >= 3);
        assert!(read(u32::MAX).is_err());
    }

    #[test]
    fn a_running_process_is_alive_only_under_its_own_identity() {
        let me = std::process::id();
        let id = read(me).unwrap();
        assert_eq!(probe(me, &id), Liveness::Alive);
        // Same PID, another birth: the recorded process is not this one.
        assert_eq!(probe(me, &format!("{id}0")), Liveness::Gone);
    }

    #[test]
    fn a_reaped_child_is_gone_not_unknown() {
        let mut child = std::process::Command::new(if cfg!(windows) { "cmd" } else { "true" })
            .args(if cfg!(windows) {
                &["/C", "exit"][..]
            } else {
                &[][..]
            })
            .spawn_locked()
            .unwrap();
        let pid = child.id();
        let id = read(pid).unwrap_or_default();
        child.wait().unwrap();
        // Reaped: the PID names nothing, or something that started later.
        assert_eq!(probe(pid, &id), Liveness::Gone);
    }

    /// The defect: Linux never read the state field, so an exited child its
    /// parent had not reaped still counted as running and held its slot.
    #[test]
    fn the_state_field_of_a_stat_line_names_a_zombie_whatever_the_command_is_called() {
        assert!(stat_is_zombie("123 (sleep) Z 1 123 123 0 -1 4194560"));
        assert!(stat_is_zombie("123 (sleep) X 1 123 123 0 -1 4194560"));
        assert!(!stat_is_zombie("123 (sleep) S 1 123 123 0 -1 4194560"));
        assert!(!stat_is_zombie("123 (sleep) R 1 123 123 0 -1 4194560"));
        // A command named to look like a zombie, with parentheses of its own.
        assert!(!stat_is_zombie("123 (a) Z (b) S 1 123 123 0"));
        assert!(stat_is_zombie("123 (a) S (b) Z 1 123 123 0"));
        assert!(!stat_is_zombie(""));
    }

    #[test]
    fn a_zombie_with_the_recorded_identity_is_gone_not_alive() {
        let birth = |zombie| {
            Ok(Some(Birth {
                identity: "id".into(),
                started_unix_nanos: 1,
                zombie,
            }))
        };
        assert_eq!(judge_identity(birth(false), "id"), Liveness::Alive);
        assert_eq!(judge_identity(birth(true), "id"), Liveness::Gone);
        assert_eq!(
            judge_identity(Err("x".into()), "id"),
            Liveness::Unknown("x".into())
        );
    }

    /// An exited child its parent has not reaped is gone for the question "is
    /// it still running", while its identity can still be read.
    #[cfg(unix)]
    #[test]
    fn an_exited_but_unreaped_child_is_gone() {
        let mut child = std::process::Command::new("true").spawn_locked().unwrap();
        let pid = child.id();
        let id = read(pid).unwrap();
        // Exited, deliberately not waited for.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while probe(pid, &id) == Liveness::Alive && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(
            probe(pid, &id),
            Liveness::Gone,
            "a zombie counted as running"
        );
        assert_eq!(running_since(pid, now()), Liveness::Gone);
        child.wait().unwrap();
    }

    #[test]
    fn a_pid_the_platform_cannot_express_proves_nothing() {
        // Out of range for pid_t / never issued: not evidence of an exit.
        assert!(matches!(probe(0, "x"), Liveness::Unknown(_)));
        if cfg!(unix) {
            assert!(matches!(probe(u32::MAX - 7, "x"), Liveness::Unknown(_)));
        }
    }

    #[test]
    fn a_pid_is_running_since_an_instant_only_if_it_started_before_it() {
        let me = std::process::id();
        assert_eq!(running_since(me, now()), Liveness::Alive);
        // A moment before this process existed: whatever holds the PID now is
        // not what held it then.
        assert_eq!(running_since(me, 1), Liveness::Gone);
    }

    fn birth_at(started_unix_nanos: u128, zombie: bool) -> Result<Option<Birth>, String> {
        Ok(Some(Birth {
            identity: "id".into(),
            started_unix_nanos,
            zombie,
        }))
    }

    const SECOND: u128 = 1_000_000_000;

    /// The defect: on Linux `btime` moves forward when the clock is stepped, so a live
    /// process read as starting a second after its own recorded start and was called gone.
    /// With the Linux window that is "could not tell"; past the window it is a PID reuse.
    #[test]
    fn a_start_slightly_after_the_instant_is_not_gone_within_the_clock_step_window() {
        let window = 120 * SECOND;
        let instant = 1_000 * SECOND;
        assert_eq!(
            judge_since(birth_at(instant + SECOND, false), instant, window),
            Liveness::Unknown(
                "the process started later than recorded, within the clock-step window".into()
            )
        );
        assert!(matches!(
            judge_since(birth_at(instant + window - 1, false), instant, window),
            Liveness::Unknown(_)
        ));
        // At and past the window the recorded process is gone: PID reuse is still caught.
        assert_eq!(
            judge_since(birth_at(instant + window, false), instant, window),
            Liveness::Gone
        );
        assert_eq!(
            judge_since(birth_at(instant + 10 * window, false), instant, window),
            Liveness::Gone
        );
        // Earlier or equal is alive; a zombie is gone whatever its start; no process is gone.
        assert_eq!(
            judge_since(birth_at(instant, false), instant, window),
            Liveness::Alive
        );
        assert_eq!(
            judge_since(birth_at(instant - SECOND, true), instant, window),
            Liveness::Gone
        );
        assert_eq!(judge_since(Ok(None), instant, window), Liveness::Gone);
        assert_eq!(
            judge_since(Err("denied".into()), instant, window),
            Liveness::Unknown("denied".into())
        );
        // Without a window (macOS, Windows) any later start is a reuse.
        assert_eq!(
            judge_since(birth_at(instant + 1, false), instant, 0),
            Liveness::Gone
        );
    }

    #[test]
    fn the_clock_step_window_is_linux_only() {
        assert_eq!(
            START_SKEW_WINDOW_NS,
            if cfg!(target_os = "linux") {
                120 * SECOND
            } else {
                0
            }
        );
    }

    /// A record with a creation identity is judged by the kernel's name for the process, so a
    /// recorded start that no longer agrees with the wall clock (here five seconds early,
    /// which `running_since` alone reads as a PID reuse) does not matter. A different
    /// identity on the same PID is still a reuse; a legacy record uses the fallback probe.
    #[test]
    fn a_recorded_identity_outranks_a_start_the_clock_has_moved_away_from() {
        let me = std::process::id();
        let Some(here) = stamp(me) else {
            panic!("this process has a readable stamp");
        };
        let early = here.start_ns - 5_000_000_000;
        let reuse = |_: u32, _: u128| Liveness::Gone;
        assert_eq!(
            running_since(me, u128::from(early)),
            if START_SKEW_WINDOW_NS == 0 {
                Liveness::Gone
            } else {
                Liveness::Unknown(
                    "the process started later than recorded, within the clock-step window".into(),
                )
            },
            "the start alone is not enough"
        );
        assert_eq!(
            recorded_liveness(me, early, Some(&here.identity), &reuse),
            Liveness::Alive
        );
        assert_eq!(
            recorded_liveness(me, early, Some(&format!("{}0", here.identity)), &|_, _| {
                Liveness::Alive
            }),
            Liveness::Gone,
            "another process's identity on this PID is a reuse"
        );
        assert_eq!(
            recorded_liveness(me, early, None, &reuse),
            Liveness::Gone,
            "a legacy record goes through the fallback probe"
        );
        assert_eq!(
            recorded_liveness(me, early, Some(""), &reuse),
            Liveness::Gone,
            "an empty identity is no identity"
        );
    }

    #[test]
    fn a_stamp_pairs_the_start_and_identity_of_one_observation() {
        let me = std::process::id();
        let stamp = stamp(me).expect("own stamp");
        assert_eq!(stamp.identity, read(me).unwrap());
        assert_eq!(probe(me, &stamp.identity), Liveness::Alive);
        assert_eq!(
            running_since(me, u128::from(stamp.start_ns)),
            Liveness::Alive
        );
        assert_eq!(super::stamp(u32::MAX), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_process_that_may_not_be_inspected_is_never_reported_gone() {
        // PID 1 started before now and always exists. Unprivileged, it may or
        // may not be readable: Alive or Unknown are both honest, Gone is not.
        match running_since(1, now()) {
            Liveness::Alive => {}
            Liveness::Unknown(reason) => assert!(!reason.is_empty()),
            Liveness::Gone => panic!("an existing process was reported gone"),
        }
    }
}
