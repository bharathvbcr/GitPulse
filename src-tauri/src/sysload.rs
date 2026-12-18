//! Host load: what this machine is carrying right now, measured in one place
//! and published for every GitPulse process to read.
//!
//! # Why this exists
//!
//! The Mac this was written on went down three times in a week, each time
//! under one runaway process (a 120 GiB `go test`, a 74.8 GiB Python, a
//! 40.8 GiB `rg`), with a compressor at its segment limit and agents still
//! being launched into it. Nothing in GitPulse could see any of that: launches
//! were admitted on a session count alone, and the session count itself came
//! from one Claude Code registry directory, so it undercounted.
//!
//! # What this module owns, and what it does not
//!
//! The sensor **measures and publishes**. It never kills a process for its
//! footprint and never starts or restarts memguard. What to do about a
//! reading is decided in one place, `governor`: its verdict refuses agent
//! launches (card 1b, [`admit`]) and sheds GitPulse's own background and
//! reactive work through the spawn gate's existing classes (1c, [`shed`]).
//! Leases (1d), the hook (3) and the tree-sum supervisor (4) consume the same
//! verdict; `docs/LOAD_GOVERNOR.md` has the ownership table. The one action
//! reachable from here on a process is a user-clicked Terminate of a foreign
//! orphan, re-checked at click time ([`terminate_orphan`]).
//!
//! # Where it runs
//!
//! Only in the GitPulse app process ([`start`] is called from `lib.rs::run`
//! and nowhere else). The per-profile single-instance guard already makes the
//! login-item launch and the foreground app one process, so the two-writer
//! case is a dev build or a second profile beside the installed app: those
//! elect a writer with an exclusive lock on `host-load.v1.lock`, and the loser
//! reads the winner's snapshot.
//!
//! # Platforms
//!
//! macOS is governed. Linux is observe-and-advise through PSI, which has not
//! been verified on a real Linux host. Windows reports unavailable. See
//! [`Platform`].

pub mod activity;
mod disk;
mod diskrate;
mod exec_probe;
mod governor;
pub mod isolation;
pub mod lease;
mod probe;
pub(crate) mod procscan;
mod profile;
pub mod relief;
pub(crate) mod relief_status;
pub(crate) mod sampler;
mod sensor;
mod snapshot;
mod thresholds;
mod trace;
pub(crate) mod webcontent;
pub(crate) mod winproc;

pub use exec_probe::ExecLatency;
pub use isolation::container_lane_memory_budget;
#[cfg(target_os = "macos")]
pub(crate) use probe::boot_session_uuid;
pub(crate) use thresholds::format_latency;
pub use thresholds::{
    auto_disk_floors, DiskFill, DiskGuard, HeadroomRule, HorizonRule, InputMode, ModeRule,
    Readings, Rule, Thresholds,
};
pub use trace::{PreviousBoot, TracePeaks, TraceRecord};

pub use disk::{
    block_size, free_bytes, physical_memory, volume_bytes, FreeSpace, LowDisk, LowDiskCause,
    LOW_DISK_FLOOR,
};
pub use governor::{
    admit, admit_anyway, admit_on, decide, disk_remedy_due, exec_latency, grant_override,
    note_launch_advisory, report as governor_report, shed, shed_cause, shed_is_disk_only, Admitted,
    Advisory, Binding, Governor, GovernorPulse, GovernorReport, GovernorVerdict,
    Input as GovernorInput, Observation, Reason, Refused, SensorDegradationMode, Shed, Site, Tier,
    ENTER_SAMPLES, EXIT_SAMPLES, OVERRIDE_WINDOW, REFUSAL_CODE, REFUSAL_NOTICE_AFTER,
};
#[cfg(test)]
pub(crate) use governor::{
    inject as inject_governor, inject_with_history as inject_governor_with_history,
    injected_input as injected_governor_input,
};
pub use procscan::{
    observe_sessions, observe_sessions_with_caller, process_start_us, terminate_orphan, AgentKind,
    AgentSession, CallerIdentity, ForeignProcess, LaunchedTree, MemguardHealth, Orphan, ProcView,
    ScanContext, Scanner as ProcessScanner, SessionCount, SessionScan,
};
pub use profile::{
    current as current_profile, derive as derive_profile, ProfileBasis, ProfileChoice, ProfileTier,
    ResourceBudgets, ResourceProfile, COMPACT_MAX_BYTES, STANDARD_MAX_BYTES,
};
pub use sampler::{
    profile, pulse_of, set_app_hibernated, start, start_app, start_headless, status, HostLoadPulse,
    HostLoadStatus, PressureInput, Role, SamplerOptions, StopHandle,
};
pub use sensor::{
    Compressor, CompressorDelta, CompressorSegments, CompressorTrend, Cores, CpuUsage, GpuSample,
    HostSample, Level, MemorySample, OsSensor, Power, Reading, ReplaySensor, Sensor, Thermal, Why,
};
pub use snapshot::{
    read, report, PublishedVerdict, Snapshot, SnapshotError, TickStats, Writer as SnapshotWriter,
    WriterIdentity, EXTENDED_LEN, LOCK_FILE_NAME, RECORD_LEN, SNAPSHOT_FILE_NAME, VERSION,
};

use serde::{Deserialize, Serialize};

/// CPU time the calling thread has used, immune to how long it waited to run,
/// or `None` where the platform has no per-thread CPU clock (it has one on
/// macOS and Linux only). For tests whose budget is work, not wall time: a
/// loaded machine stretches the wall clock by tens of times and the thread's CPU
/// time by almost none. A test that bounds CPU starts with [`clock_or_skip`]
/// and reads the end of its measurement with [`cpu_since`].
#[cfg(test)]
pub(crate) fn try_thread_cpu() -> Option<std::time::Duration> {
    if no_clock::forced() {
        return None;
    }
    probe::thread_cpu_ns().map(std::time::Duration::from_nanos)
}

/// A way to be on a platform with no thread CPU clock, on any host: while a
/// [`no_clock::NoClock`] guard lives, [`try_thread_cpu`] reads `None` on that
/// thread, and every skip [`clock_or_skip`] takes is recorded by name. Per
/// thread, so tests running side by side do not see each other's.
#[cfg(test)]
pub(crate) mod no_clock {
    use std::cell::{Cell, RefCell};

    thread_local! {
        static FORCED: Cell<bool> = const { Cell::new(false) };
        static SKIPPED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn forced() -> bool {
        FORCED.with(Cell::get)
    }

    pub(super) fn record(test: &str) {
        SKIPPED.with(|skipped| skipped.borrow_mut().push(test.to_owned()));
    }

    /// Restores the real clock when dropped.
    pub(crate) struct NoClock;

    impl NoClock {
        pub(crate) fn new() -> Self {
            FORCED.with(|forced| forced.set(true));
            SKIPPED.with(|skipped| skipped.borrow_mut().clear());
            Self
        }

        /// The tests that skipped since this guard was made.
        pub(crate) fn skipped(&self) -> Vec<String> {
            SKIPPED.with(|skipped| skipped.borrow().clone())
        }
    }

    impl Drop for NoClock {
        fn drop(&mut self) {
            FORCED.with(|forced| forced.set(false));
        }
    }

    /// Runs `body`, a CPU-bounded test, as on a platform with no thread CPU
    /// clock, and requires that it took the skip named `name` and did not panic.
    /// Fails if the test stops returning at its skip point: it would then fall
    /// through to a measurement it cannot make.
    pub(crate) fn assert_skips(name: &str, body: impl FnOnce()) {
        let guard = NoClock::new();
        body();
        assert_eq!(guard.skipped(), [name], "{name} did not take its skip");
    }

    /// Runs `body`, a test that keeps all its assertions without a clock and
    /// only leaves its CPU reading out, as on a platform with no thread CPU
    /// clock, and requires that it did not panic and skipped nothing.
    #[cfg(unix)]
    pub(crate) fn assert_runs_unmeasured(name: &str, body: impl FnOnce()) {
        let guard = NoClock::new();
        body();
        assert_eq!(guard.skipped(), Vec::<String>::new(), "{name} skipped");
    }
}

/// The line a CPU-bounded test prints when it cannot measure anything, naming
/// the test so a skip is visible in the run rather than passing as a check.
#[cfg(test)]
fn skip_notice(test: &str) -> String {
    format!("{test}: skipped, no thread CPU clock on this platform")
}

/// `clock`, the reading [`try_thread_cpu`] gave, for a test that needs one: a
/// reading is passed through, and `None` prints [`skip_notice`] and stays
/// `None`, so the test returns instead of failing or passing unmeasured. Takes
/// the reading rather than calling the clock so the skip path is checked on any
/// host, not only one that lacks the clock.
#[cfg(test)]
pub(crate) fn clock_or_skip(
    test: &str,
    clock: Option<std::time::Duration>,
) -> Option<std::time::Duration> {
    if clock.is_none() {
        skip(test);
    }
    clock
}

/// What a CPU-bounded test checks once it has measured: runs `check` on
/// `measured` when there is one, and otherwise takes the skip. The skip and the
/// check are one call, so a caller cannot take the skip and then carry on to
/// assert on a reading it does not have, which is what an early `return` after
/// [`clock_or_skip`] left to each caller to remember.
#[cfg(test)]
pub(crate) fn if_clock<T>(test: &str, measured: Option<T>, check: impl FnOnce(T)) {
    match measured {
        Some(measured) => check(measured),
        None => skip(test),
    }
}

#[cfg(test)]
fn skip(test: &str) {
    eprintln!("{}", skip_notice(test));
    no_clock::record(test);
}

/// CPU the calling thread has spent since `started`, a reading [`clock_or_skip`]
/// returned. A platform's clock is there for the whole run or not at all, so
/// one that answered at the start and does not now is a fault, not a skip.
#[cfg(test)]
pub(crate) fn cpu_since(started: std::time::Duration) -> std::time::Duration {
    try_thread_cpu()
        .expect("the thread CPU clock answered at the start of the measurement and not now")
        - started
}

/// The environment variable a launched task attempt carries: its run id.
///
/// Set on the PTY spawn path from the launch table in
/// `workbench::terminal_command`, after the caller's own environment, so an
/// IPC caller cannot point it at another run. Every descendant inherits it,
/// which is what lets a child that was reparented to launchd still be
/// attributed to the run that started it (card 4 relies on that).
pub const RUN_ID_ENV: &str = "WAYLODE_RUN_ID";
/// Legacy environment variable for [`RUN_ID_ENV`].
pub const LEGACY_RUN_ID_ENV: &str = "GITPULSE_RUN_ID";

/// How GitPulse treats host load on this platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    /// macOS, Linux with PSI/cgroup v2 pressure sensors, and Windows with
    /// native memory/volume sensors: measured and governed.
    Governed,
    /// Linux hosts without readable PSI or cgroup v2 memory pressure:
    /// measured and advised on, never governed.
    Advise,
    /// Anything else: no sensor. Readers see [`SensorState::Dead`].
    Unavailable,
}

impl Platform {
    pub fn current() -> Self {
        static CURRENT: std::sync::OnceLock<Platform> = std::sync::OnceLock::new();
        *CURRENT.get_or_init(detect_platform)
    }

    fn code(self) -> u32 {
        match self {
            Self::Governed => 1,
            Self::Advise => 2,
            Self::Unavailable => 3,
        }
    }

    fn from_code(code: u32) -> Option<Self> {
        match code {
            1 => Some(Self::Governed),
            2 => Some(Self::Advise),
            3 => Some(Self::Unavailable),
            _ => None,
        }
    }
}

fn detect_platform() -> Platform {
    #[cfg(target_os = "macos")]
    {
        Platform::Governed
    }
    #[cfg(target_os = "linux")]
    {
        if probe::native_sensor_available() {
            Platform::Governed
        } else {
            Platform::Advise
        }
    }
    #[cfg(target_os = "windows")]
    {
        if probe::native_sensor_available() {
            Platform::Governed
        } else {
            Platform::Unavailable
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Platform::Unavailable
    }
}

/// The fixed sampling cadence. Hysteresis downstream counts samples, so the
/// interval never adapts; a tick that runs long is published as an overrun.
pub const CADENCE_MS: u64 = 2_000;

/// A snapshot at most this old is fresh.
pub const FRESH_MS: u64 = 10_000;
/// At most this old: stale-recent. Readers may still act on its level.
pub const STALE_RECENT_MS: u64 = 120_000;
/// At most this old: stale-old. Older is dead.
pub const STALE_OLD_MS: u64 = 600_000;

/// How much a reader can trust the snapshot it read, by its age.
///
/// This is the contract cards 1b, 1d and 3 consume: what each does in each
/// state is theirs to decide, and the table in `docs/LOAD_GOVERNOR.md`
/// records the ruling they follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensorState {
    /// Written within [`FRESH_MS`].
    Fresh,
    /// Within [`STALE_RECENT_MS`].
    StaleRecent,
    /// Within [`STALE_OLD_MS`].
    StaleOld,
    /// Older, never written, unreadable, from a previous boot, or an
    /// unsupported platform.
    Dead,
}

impl SensorState {
    pub fn from_age_ms(age_ms: u64) -> Self {
        if age_ms <= FRESH_MS {
            Self::Fresh
        } else if age_ms <= STALE_RECENT_MS {
            Self::StaleRecent
        } else if age_ms <= STALE_OLD_MS {
            Self::StaleOld
        } else {
            Self::Dead
        }
    }

    /// Whether a consumer may act on the last-known level: fresh and
    /// stale-recent govern (with a "stale Ns" warning for the latter);
    /// stale-old and dead do not.
    pub fn governs(self) -> bool {
        matches!(self, Self::Fresh | Self::StaleRecent)
    }
}

/// What a reader learns from the snapshot: the state, the last-known level
/// with its age, and why when there is nothing to go on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SensorReport {
    pub state: SensorState,
    /// Milliseconds since the snapshot was written. `None` when there is no
    /// readable snapshot or its age cannot be established.
    pub age_ms: Option<u64>,
    /// The last-known memory-pressure level, whatever the state. A consumer
    /// decides from [`SensorReport::state`] whether to act on it.
    pub level: Option<Level>,
    /// The kill switch as the writer last published it.
    pub enabled: Option<bool>,
    /// Why the state is what it is when that is not just the age.
    pub reason: Option<String>,
}

/// One point in time on the clocks a snapshot is dated with.
///
/// The age of a snapshot is computed on the system-wide monotonic clock when
/// both ends are in the same boot, so a wall clock stepped by NTP, a user or a
/// VM resume cannot make a dead sampler look fresh or a live one look dead.
/// The wall clock is kept for display and as the fallback across a boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clock {
    pub wall_ms: u64,
    /// Nanoseconds on a clock shared by every process and counting through
    /// sleep: `CLOCK_MONOTONIC` on macOS, `CLOCK_BOOTTIME` on Linux.
    pub mono_ns: u64,
    /// A hash of this boot's identity (`kern.bootsessionuuid`, Linux's
    /// `boot_id`); 0 when unknown. Not the boot *time*: macOS moves
    /// `kern.boottime` whenever the wall clock is stepped.
    pub boot_id: u64,
}

impl Clock {
    pub fn now() -> Self {
        let wall_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        Self {
            wall_ms,
            mono_ns: probe::shared_monotonic_ns(),
            boot_id: probe::boot_id(),
        }
    }
}

/// Snapshot age at `now`, and the reason when it cannot be trusted.
fn age_ms(written: Clock, now: Clock) -> Result<u64, String> {
    let same_boot = written.boot_id != 0 && written.boot_id == now.boot_id;
    if same_boot && written.mono_ns != 0 && now.mono_ns != 0 {
        return now
            .mono_ns
            .checked_sub(written.mono_ns)
            .map(|ns| ns / 1_000_000)
            .ok_or_else(|| "the snapshot is dated after now on the monotonic clock".to_string());
    }
    if written.boot_id != 0 && now.boot_id != 0 && !same_boot {
        return Err("the snapshot was written before this boot".to_string());
    }
    now.wall_ms
        .checked_sub(written.wall_ms)
        .ok_or_else(|| "the snapshot is dated in the future on the wall clock".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_missing_thread_cpu_clock_skips_naming_the_test_on_any_host() {
        assert_eq!(clock_or_skip("some_test", None), None);
        let notice = skip_notice("some_test");
        assert!(notice.starts_with("some_test: skipped"), "{notice}");
        assert!(notice.contains("no thread CPU clock"), "{notice}");
    }

    #[test]
    fn the_no_clock_override_reads_none_here_only_and_restores_the_clock() {
        let had_clock = try_thread_cpu().is_some();
        {
            let guard = no_clock::NoClock::new();
            assert_eq!(try_thread_cpu(), None);
            assert_eq!(clock_or_skip("some_test", try_thread_cpu()), None);
            assert_eq!(guard.skipped(), ["some_test"]);
            // Another thread is unaffected.
            let other = std::thread::spawn(|| try_thread_cpu().is_some())
                .join()
                .unwrap();
            assert_eq!(other, had_clock);
        }
        assert_eq!(try_thread_cpu().is_some(), had_clock);
    }

    #[test]
    fn if_clock_checks_a_reading_and_skips_without_one_on_any_host() {
        let guard = no_clock::NoClock::new();
        if_clock("some_test", None::<Duration>, |_| {
            panic!("a check ran without a reading")
        });
        assert_eq!(guard.skipped(), ["some_test"]);
        let checked = std::cell::Cell::new(None);
        if_clock("other_test", Some(Duration::from_secs(2)), |reading| {
            checked.set(Some(reading));
        });
        assert_eq!(checked.get(), Some(Duration::from_secs(2)));
        assert_eq!(guard.skipped(), ["some_test"], "a reading is not a skip");
    }

    #[test]
    #[should_panic(expected = "did not take its skip")]
    fn a_test_that_does_not_skip_fails_assert_skips() {
        no_clock::assert_skips("some_test", || {});
    }

    #[test]
    fn a_thread_cpu_reading_is_never_skipped() {
        for reading in [
            Duration::ZERO,
            Duration::from_nanos(1),
            Duration::from_secs(3),
        ] {
            assert_eq!(clock_or_skip("some_test", Some(reading)), Some(reading));
        }
    }

    #[test]
    fn cpu_since_measures_the_work_between_two_readings() {
        let Some(started) = clock_or_skip(
            "cpu_since_measures_the_work_between_two_readings",
            try_thread_cpu(),
        ) else {
            return;
        };
        let mut sum = 0u64;
        while cpu_since(started) < Duration::from_millis(20) {
            sum = std::hint::black_box(sum.wrapping_add(1));
        }
        assert!(cpu_since(started) >= Duration::from_millis(20), "{sum}");
    }

    #[test]
    fn the_four_states_split_exactly_at_their_bounds() {
        for (age, want) in [
            (0, SensorState::Fresh),
            (FRESH_MS, SensorState::Fresh),
            (FRESH_MS + 1, SensorState::StaleRecent),
            (STALE_RECENT_MS, SensorState::StaleRecent),
            (STALE_RECENT_MS + 1, SensorState::StaleOld),
            (STALE_OLD_MS, SensorState::StaleOld),
            (STALE_OLD_MS + 1, SensorState::Dead),
            (u64::MAX, SensorState::Dead),
        ] {
            assert_eq!(SensorState::from_age_ms(age), want, "age {age}");
        }
        assert!(SensorState::Fresh.governs() && SensorState::StaleRecent.governs());
        assert!(!SensorState::StaleOld.governs() && !SensorState::Dead.governs());
    }

    #[test]
    fn age_rides_the_monotonic_clock_through_a_wall_clock_jump() {
        let written = Clock {
            wall_ms: 10_000_000,
            mono_ns: 5_000_000_000,
            boot_id: 100,
        };
        // The wall clock stepped back an hour and then forward a day; the
        // monotonic clock says 3 s passed, and that is the answer both times.
        for wall_ms in [10_000_000 - 3_600_000, 10_000_000 + 86_400_000] {
            let now = Clock {
                wall_ms,
                mono_ns: 8_000_000_000,
                boot_id: 100,
            };
            assert_eq!(age_ms(written, now), Ok(3_000));
        }
    }

    #[test]
    fn a_snapshot_from_a_previous_boot_or_the_future_has_no_age() {
        let written = Clock {
            wall_ms: 10_000,
            mono_ns: 9_000_000_000,
            boot_id: 100,
        };
        let rebooted = Clock {
            wall_ms: 20_000,
            mono_ns: 1_000_000_000,
            boot_id: 500,
        };
        assert!(age_ms(written, rebooted)
            .unwrap_err()
            .contains("before this boot"));
        let earlier = Clock {
            wall_ms: 20_000,
            mono_ns: 1_000_000_000,
            boot_id: 100,
        };
        assert!(age_ms(written, earlier).unwrap_err().contains("after now"));
        // No boot identity at either end: the wall clock is all there is.
        let unknown = Clock {
            boot_id: 0,
            ..written
        };
        let later = Clock {
            wall_ms: 12_500,
            mono_ns: 0,
            boot_id: 0,
        };
        assert_eq!(age_ms(unknown, later), Ok(2_500));
        let before = Clock {
            wall_ms: 9_000,
            ..later
        };
        assert!(age_ms(unknown, before).unwrap_err().contains("future"));
    }

    #[test]
    fn the_platform_tier_round_trips_and_names_this_build() {
        for p in [Platform::Governed, Platform::Advise, Platform::Unavailable] {
            assert_eq!(Platform::from_code(p.code()), Some(p));
        }
        assert_eq!(Platform::from_code(0), None);
        #[cfg(target_os = "macos")]
        assert_eq!(Platform::current(), Platform::Governed);
        #[cfg(target_os = "linux")]
        assert_eq!(
            Platform::current(),
            if probe::native_sensor_available() {
                Platform::Governed
            } else {
                Platform::Advise
            }
        );
        #[cfg(windows)]
        assert_eq!(
            Platform::current(),
            if probe::native_sensor_available() {
                Platform::Governed
            } else {
                Platform::Unavailable
            }
        );
    }
}

#[cfg(test)]
mod adv_w3b_thread_cpu;
