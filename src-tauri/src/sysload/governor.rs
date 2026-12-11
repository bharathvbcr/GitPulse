//! The load governor's one verdict, and the two thin callers built on it.
//!
//! The sensor ([`super::sampler`]) measures and publishes. This module is the
//! only place that turns what it published into a decision, and every consumer
//! asks it rather than reading pressure itself:
//!
//! * **Admission (card 1b):** [`admit`] is called before an agent launch's
//!   checkout probes, its capacity check and its PTY spawn. It refuses only on
//!   memory pressure, and fails open on everything else.
//! * **Shedding (card 1c):** the spawn gate (`engine::process`) asks
//!   [`shed`] which of its own admission classes to refuse, and refuses them
//!   with the deferral marker the frontend already retries on. Nothing here
//!   schedules anything.
//! * Cards 3 and 4 consume [`decide`] and [`Input::from_report`] the same way:
//!   a pure function over a sensor report, testable with the replay sensor.
//!
//! # What binds
//!
//! Two inputs, each named in the reason and in the ledger so the person
//! reading a refusal learns which resource and what value:
//!
//! * [`Binding::MemoryPressure`]: the kernel's pressure level.
//! * [`Binding::CompressorThrash`]: the sensor's `compressor_thrash` flag. The
//!   2026-10-07 panic was compressor-segment exhaustion while the pressure
//!   level lagged, so the level alone would have admitted into it.
//!
//! `warn` sheds background work and still admits a launch. `critical`, or a
//! thrashing compressor, also sheds reactive work and refuses launches.
//! Interactive work (a click: commit, save, stop, kill, cancel, release,
//! reconcile) is never shed and never refused: [`Site`] lists the only places
//! [`admit`] is called, and none of those verbs is in it.
//!
//! # Hysteresis
//!
//! A decision counts sensor ticks, as the sensor's contract says downstream
//! hysteresis must: a tier is entered after [`ENTER_SAMPLES`] consecutive
//! samples at or above it and left after [`EXIT_SAMPLES`] consecutive samples
//! below it. A level flapping at a threshold therefore neither flaps the
//! verdict nor escalates it.
//!
//! # Sensor states
//!
//! Fresh and stale-recent (at most 120 s) govern on the last-known level, with
//! a "stale Ns" warning. Stale-old and dead admit with a warning and no extra
//! shedding: fail open, and the ledger records `host_load.sensor_unavailable`.
//!
//! # A refusal never quietly becomes an allow
//!
//! After [`REFUSAL_NOTICE_AFTER`] of continuous pressure refusal the governor
//! raises a notice (the pulse carries it) with a one-click setting flip. The
//! verdict itself does not change: only a person flipping
//! `host_load.govern_launches`, or answering Yes to "Admit anyway" for
//! [`OVERRIDE_WINDOW`], admits what pressure refuses. There is no agent
//! override.

use super::disk::LowDisk;
use super::thresholds::{DiskFill, Readings, Thresholds};
use super::{Level, Platform, SensorReport, SensorState, Snapshot};
use crate::tool_config::LaunchPolicy;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Consecutive samples at or above a tier before it is entered.
pub const ENTER_SAMPLES: u32 = 3;
/// Consecutive samples below the held tier before it is left.
pub const EXIT_SAMPLES: u32 = 5;
/// How long a Severe that the disk fill rule caused is held after the fill
/// rule last read Severe, as continuous time below it. A build that writes in
/// lumps loses space in bursts with pauses between them, and the ordinary
/// exit of [`EXIT_SAMPLES`] (10 s) lapsed to admitting launches in the middle
/// of the fill, three times in 150 s for 5 GiB every 80 s. Three minutes is
/// the shortest hold that left none of the intermittent patterns in the review
/// sweep (60 s: 242 s of lapses, 120 s: 34 s, 180 s: none). A Severe that the
/// level, memory, swap or CPU caused keeps [`EXIT_SAMPLES`].
pub const FILL_SEVERE_RELEASE: Duration = Duration::from_secs(180);
/// [`FILL_SEVERE_RELEASE`] in sampler ticks.
pub const FILL_SEVERE_RELEASE_SAMPLES: u32 =
    (FILL_SEVERE_RELEASE.as_millis() / super::CADENCE_MS as u128) as u32;
/// Continuous pressure refusal after which the person is told.
pub const REFUSAL_NOTICE_AFTER: Duration = Duration::from_secs(30 * 60);
/// How long a person's "Admit anyway" lasts.
pub const OVERRIDE_WINDOW: Duration = Duration::from_secs(120);
/// Maximum number of pending agent launches held in the FIFO launch queue.
pub const LAUNCH_QUEUE_MAX: usize = 16;
/// Abandoned queued launches expire after 30 minutes to prevent unbounded memory growth.
pub const LAUNCH_QUEUE_EXPIRY: Duration = Duration::from_secs(30 * 60);
/// Minimum stagger interval between draining consecutive queued launches so
/// newly spawned agents do not cause a thundering herd under marginal memory.
pub const LAUNCH_QUEUE_STAGGER: Duration = Duration::from_secs(5);
/// The structured error/status code a queued launch carries across IPC.
pub const QUEUED_CODE: &str = "host_pressure_queued";

/// The resource whose value is the reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Binding {
    /// The kernel's memory-pressure level.
    MemoryPressure,
    /// `compressor_thrash`: thrashing or pressure swapouts rising over three
    /// samples.
    CompressorThrash,
    /// The compressor's segments in use against its segment limit.
    CompressorSegments,
    /// Swap used over physical memory.
    Swap,
    /// Free disk space on the volume holding GitPulse's state.
    LowDisk,
    /// Free disk space is falling fast enough to reach the severe floor within
    /// the horizon (`diskrate`, the `disk_fill` rule). Published to older
    /// readers as [`Binding::LowDisk`]; see [`Binding::wire`].
    DiskFilling,
    /// `NSProcessInfo.thermalState`.
    Thermal,
    /// The 1-minute load average per logical CPU.
    CpuLoad,
    /// Running on battery.
    Battery,
    /// A trivial child takes a median of [`super::exec_probe::ENTER_MS`] or
    /// more to start (`exec_probe`). Published to older readers as
    /// [`Binding::CpuLoad`], the nearest binding they know that also only
    /// sheds; see [`Binding::wire`].
    ExecLatency,
}

impl Binding {
    /// The byte a binding is stored as in `host-load.v1` and the trace; 0 is
    /// "no binding". Never reused for another binding.
    pub(super) fn code_of(binding: Option<Self>) -> u8 {
        match binding {
            None => 0,
            Some(Self::MemoryPressure) => 1,
            Some(Self::CompressorThrash) => 2,
            Some(Self::CompressorSegments) => 3,
            Some(Self::Swap) => 4,
            Some(Self::LowDisk) => 5,
            Some(Self::Thermal) => 6,
            Some(Self::CpuLoad) => 7,
            Some(Self::Battery) => 8,
            Some(Self::DiskFilling) => 9,
            Some(Self::ExecLatency) => 10,
        }
    }

    /// The binding a stored byte names. `None` for a code this build does not
    /// know: refused rather than read as "no binding".
    pub(super) fn of_code(code: u8) -> Option<Option<Self>> {
        Some(match code {
            0 => None,
            1 => Some(Self::MemoryPressure),
            2 => Some(Self::CompressorThrash),
            3 => Some(Self::CompressorSegments),
            4 => Some(Self::Swap),
            5 => Some(Self::LowDisk),
            6 => Some(Self::Thermal),
            7 => Some(Self::CpuLoad),
            8 => Some(Self::Battery),
            9 => Some(Self::DiskFilling),
            10 => Some(Self::ExecLatency),
            _ => return None,
        })
    }

    /// The binding a build that predates this one understands this as. Such a
    /// reader refuses a code it does not know by treating the whole published
    /// verdict as unreadable, which for the command gate means "not
    /// load-checked" and no refusal: the very moment the disk is filling would
    /// be the one the installed hook stopped protecting. So the byte every
    /// version reads carries this, and the exact binding rides beside it
    /// ([`Binding::of_wire`]).
    pub(super) fn wire(self) -> Self {
        match self {
            Self::DiskFilling => Self::LowDisk,
            Self::ExecLatency => Self::CpuLoad,
            other => other,
        }
    }

    /// The pair stored for `binding`: the byte every version reads, and a byte
    /// that is 0 unless that one is not the whole truth.
    pub(super) fn wire_codes(binding: Option<Self>) -> (u8, u8) {
        let base = Self::code_of(binding.map(Self::wire));
        match binding {
            Some(exact) if exact.wire() != exact => (base, Self::code_of(Some(exact))),
            _ => (base, 0),
        }
    }

    /// The binding a stored pair names: the detail byte when this build knows
    /// it, otherwise what the base byte says. `None` only when the base byte is
    /// one this build does not know.
    pub(super) fn of_wire(base: u8, detail: u8) -> Option<Option<Self>> {
        let general = Self::of_code(base)?;
        if detail == 0 {
            return Some(general);
        }
        Some(match Self::of_code(detail) {
            Some(exact @ Some(_)) => exact,
            _ => general,
        })
    }

    /// What is wrong, as the end of a sentence about work that is shed or
    /// refused: "background work is shed while {this}". Names the cause the
    /// verdict names, never memory pressure for a disk or a swap.
    pub fn cause_phrase(self) -> &'static str {
        match self {
            Self::MemoryPressure => "the kernel reports memory pressure",
            Self::CompressorThrash => "the memory compressor is thrashing",
            Self::CompressorSegments => "the memory compressor is nearly out of segments",
            Self::Swap => "swap in use is above Waylode's limit for it",
            Self::LowDisk => "free disk space is below Waylode's floor",
            Self::DiskFilling => "free disk space is falling fast toward Waylode's floor",
            Self::Thermal => "the Mac is thermally throttled",
            Self::CpuLoad => "the CPU load average is above Waylode's limit for it",
            Self::Battery => "the Mac is running on battery",
            Self::ExecLatency => "process start-up is slow",
        }
    }
}

impl Tier {
    pub(super) fn code(self) -> u8 {
        match self {
            Self::Clear => 0,
            Self::Elevated => 1,
            Self::Severe => 2,
        }
    }

    pub(super) fn of_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Clear),
            1 => Some(Self::Elevated),
            2 => Some(Self::Severe),
            _ => None,
        }
    }
}

/// How hard the machine is pressed, as the verdict sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Clear,
    /// Pressure `warn`: shed background work.
    Elevated,
    /// Pressure `critical` or a thrashing compressor: shed reactive work too
    /// and refuse launches.
    Severe,
}

/// Why the verdict is what it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Healthy,
    /// Pressure `warn`: background work is shed, launches are admitted.
    Elevated,
    /// Severe pressure: launches are refused and reactive work is shed.
    Pressure,
    /// Severe pressure, but the person switched launch refusal off.
    LaunchGateOff,
    /// Stale-old, dead, or an unreadable level: admitted with a warning.
    SensorUnavailable,
    /// `host_load.enabled` is off.
    SwitchedOff,
    /// A platform (or process) the governor does not govern.
    NotGoverned,
    /// Too many live agent sessions for a new launch
    /// (`host_load_sessions`), whatever the memory pressure reads.
    SessionCap,
}

impl Reason {
    /// Whether an admission under this reason leaves a ledger record.
    /// Switched off and ungoverned are states, not decisions.
    fn recorded(self) -> bool {
        !matches!(self, Self::SwitchedOff | Self::NotGoverned)
    }
}

/// Which of the spawn gate's classes are refused. Interactive is never in it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Shed {
    pub background: bool,
    pub reactive: bool,
    /// What put the host in the tier that sheds: the binding of the verdict.
    /// `None` when nothing is shed. A caller that says why it refused reads
    /// this rather than assuming memory.
    pub cause: Option<Binding>,
}

impl Shed {
    /// [`Binding::cause_phrase`] of the cause, for the sentence a refusal
    /// says. Memory pressure when no cause was recorded: the only cause a
    /// verdict published before causes were carried could have had.
    pub fn cause_phrase(&self) -> &'static str {
        self.cause.unwrap_or(Binding::MemoryPressure).cause_phrase()
    }
}

/// What the governor decides from, copied out of a sensor report so the
/// decision is a pure function of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Input {
    pub platform: Platform,
    pub state: SensorState,
    pub age_ms: Option<u64>,
    /// The last-known pressure level, whatever the state.
    pub level: Option<Level>,
    /// `host_load.enabled`, as the writer published it.
    pub enabled: bool,
    pub compressor_thrash: bool,
    /// Last sample's rise in thrashing wakeups and pressure swapouts.
    pub thrash_wakeups: Option<u64>,
    pub swapouts: Option<u64>,
    /// The heaviest process GitPulse did not start, for the refusal notice.
    pub largest_foreign: Option<u64>,
    /// `host_load.govern_launches`: whether severe pressure refuses launches.
    pub govern_launches: bool,
    /// The host readings the thresholds decide on (swap, load, disk, ...).
    pub readings: Readings,
    /// Each of those inputs' mode and thresholds, as this process reads them.
    pub thresholds: Thresholds,
}

impl Input {
    /// From what a reader learns from the snapshot.
    pub fn from_report(
        report: &SensorReport,
        snapshot: Option<&Snapshot>,
        govern_launches: bool,
        thresholds: Thresholds,
    ) -> Self {
        Self {
            platform: snapshot.map_or_else(Platform::current, |s| s.platform),
            state: report.state,
            age_ms: report.age_ms,
            level: report.level,
            enabled: report.enabled.unwrap_or(false),
            compressor_thrash: snapshot.is_some_and(|s| s.compressor_thrash),
            thrash_wakeups: snapshot
                .and_then(|s| s.compressor_delta.value())
                .map(|d| d.thrashing_detected),
            swapouts: snapshot
                .and_then(|s| s.compressor_delta.value())
                .map(|d| d.swapouts_pressure),
            largest_foreign: snapshot.and_then(|s| s.largest_foreign.value()),
            govern_launches,
            readings: snapshot.map_or_else(Readings::default, |s| Readings {
                disk_fill: s.disk_fill_rate,
                disk_fill_sustained: s.disk_fill_sustained,
                ..Readings::of(&s.host)
            }),
            thresholds,
        }
    }

    /// This input `extra` later: the age grows, the state follows it.
    fn aged(&self, extra: Duration) -> Self {
        let mut aged = self.clone();
        if let Some(age) = self.age_ms {
            let age = age.saturating_add(u64::try_from(extra.as_millis()).unwrap_or(u64::MAX));
            aged.age_ms = Some(age);
            aged.state = staler(SensorState::from_age_ms(age), self.state);
        }
        aged
    }
}

/// The staler of two states, so ageing never makes a reading look fresher.
fn staler(a: SensorState, b: SensorState) -> SensorState {
    fn rank(state: SensorState) -> u8 {
        match state {
            SensorState::Fresh => 0,
            SensorState::StaleRecent => 1,
            SensorState::StaleOld => 2,
            SensorState::Dead => 3,
        }
    }
    if rank(b) > rank(a) {
        b
    } else {
        a
    }
}

/// Whether the input can be governed on at all, and if not, why.
enum Availability {
    Governing,
    Off(Reason, &'static str),
    Unavailable(String),
}

fn availability(input: &Input) -> Availability {
    if !input.enabled && input.state.governs() {
        return Availability::Off(Reason::SwitchedOff, "host-load measurement is switched off");
    }
    if input.platform != Platform::Governed {
        return Availability::Off(
            Reason::NotGoverned,
            "this platform is advised on, never governed",
        );
    }
    match (input.state, input.level) {
        (SensorState::StaleOld | SensorState::Dead, _) => Availability::Unavailable(format!(
            "the load sensor is {}: memory pressure is unknown, so nothing is shed or refused",
            match input.state {
                SensorState::Dead => "not running".to_string(),
                _ => input
                    .age_ms
                    .map_or("stale".to_string(), |ms| format!("stale {}s", ms / 1000)),
            }
        )),
        (_, None) => Availability::Unavailable(
            "memory pressure is unreadable, so nothing is shed or refused".to_string(),
        ),
        _ => Availability::Governing,
    }
}

/// One sample's tier and the resource that put it there: the highest tier any
/// input reaches, and on equal tiers the first of memory pressure, compressor
/// thrash, compressor segments, swap, low disk, thermal, CPU load, battery.
fn sample(input: &Input) -> Option<Sample> {
    if !matches!(availability(input), Availability::Governing) {
        return None;
    }
    let mut best = (Tier::Clear, None);
    let mut fill = Tier::Clear;
    let mut disk = Tier::Clear;
    let mut low_disk = Tier::Clear;
    let mut others_clear = input.level == Some(Level::Normal) && !input.compressor_thrash;
    let mut consider = |tier: Tier, binding: Binding| {
        if tier > best.0 {
            best = (tier, Some(binding));
        }
    };
    if input.level == Some(Level::Critical) {
        consider(Tier::Severe, Binding::MemoryPressure);
    }
    if input.compressor_thrash {
        consider(Tier::Severe, Binding::CompressorThrash);
    }
    if input.level == Some(Level::Warn) {
        consider(Tier::Elevated, Binding::MemoryPressure);
    }
    let assessed = input.thresholds.assess(&input.readings);
    // An input that could not be read is doubt, not quiet. The disk inputs
    // are the ones asked about, and the power source is exempt: it exists to
    // save power, not to protect the machine, and what it feeds is only the
    // battery input, so an unreadable one is no more a doubt than a reading of
    // "on battery" (spending battery to free a nearly full disk is the right
    // trade).
    if assessed.unreadable.iter().any(|b| {
        !matches!(
            b,
            Binding::DiskFilling | Binding::LowDisk | Binding::Battery
        )
    }) {
        others_clear = false;
    }
    for c in assessed.contributions {
        if c.binding == Binding::DiskFilling {
            fill = fill.max(c.tier);
        }
        if matches!(c.binding, Binding::DiskFilling | Binding::LowDisk) {
            disk = disk.max(c.tier);
            if c.binding == Binding::LowDisk {
                low_disk = low_disk.max(c.tier);
            }
        } else if c.tier != Tier::Clear && c.binding != Binding::Battery {
            others_clear = false;
        }
        consider(c.tier, c.binding);
    }
    Some(Sample {
        tier: best.0,
        binding: best.1,
        fill,
        disk,
        low_disk,
        others_clear,
    })
}

/// The memory inputs alone, as [`sample`] reads them: the highest tier any of
/// memory pressure, compressor thrash, compressor segments and swap reaches,
/// and the one that put it there. `None` when the host cannot be governed on
/// (the same availability test as [`sample`]).
///
/// The pressure-relief supervisor (`sysload::relief`) acts only on these. The
/// governor's held binding names whichever input entered the tier, so a Severe
/// that a full disk entered keeps naming the disk when memory later joins it;
/// reading memory directly cannot miss the compound crisis, and a Severe that
/// only the disk, the CPU or the battery holds never reaches the relief.
pub(super) fn memory_sample(input: &Input) -> Option<MemoryReading> {
    if !matches!(availability(input), Availability::Governing) {
        return None;
    }
    let mut best = (Tier::Clear, None);
    let mut consider = |tier: Tier, binding: Binding| {
        if tier > best.0 {
            best = (tier, Some(binding));
        }
    };
    if input.level == Some(Level::Critical) {
        consider(Tier::Severe, Binding::MemoryPressure);
    }
    if input.compressor_thrash {
        consider(Tier::Severe, Binding::CompressorThrash);
    }
    if input.level == Some(Level::Warn) {
        consider(Tier::Elevated, Binding::MemoryPressure);
    }
    let mut segments_elevated = false;
    for c in input.thresholds.assess(&input.readings).contributions {
        if matches!(c.binding, Binding::CompressorSegments | Binding::Swap) {
            consider(c.tier, c.binding);
        }
        if c.binding == Binding::CompressorSegments && c.tier >= Tier::Elevated {
            segments_elevated = true;
        }
    }
    Some(MemoryReading {
        tier: best.0,
        binding: best.1,
        kernel_warn: matches!(input.level, Some(Level::Warn | Level::Critical)),
        kernel_critical: input.level == Some(Level::Critical),
        thrash: input.compressor_thrash,
        segments_elevated,
    })
}

/// What [`memory_sample`] read: the tier, and which inputs stand behind it. The
/// relief needs the causes apart because swap *level* is a bad reason to act: it
/// stays high long after a recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MemoryReading {
    pub tier: Tier,
    pub binding: Option<Binding>,
    /// The kernel's memory-pressure level is Warn or worse.
    pub kernel_warn: bool,
    pub kernel_critical: bool,
    pub thrash: bool,
    /// Compressor segments are at or above their Elevated threshold.
    pub segments_elevated: bool,
}

/// What one sample read: the tier and the resource that put it there, and what
/// the winner hides. `fill` is the tier the fill rule itself read: its release
/// hold follows that reading, not whichever cause the binding happens to name.
/// `disk` is the higher of the two disk inputs, and `others_clear` whether
/// every other input (memory level, compressor thrash, every other
/// contribution) read Clear: together, whether the disk is the only thing
/// wrong.
struct Sample {
    tier: Tier,
    binding: Option<Binding>,
    fill: Tier,
    disk: Tier,
    /// The low-disk level input alone (free space against the Severe floor,
    /// after the input's mode cap), not the fill-rate projection.
    low_disk: Tier,
    others_clear: bool,
}

fn level_words(level: Option<Level>) -> String {
    match level {
        Some(Level::Critical) => "critical (kernel level 4)".to_string(),
        Some(Level::Warn) => "warn (kernel level 2)".to_string(),
        Some(Level::Normal) => "normal (kernel level 1)".to_string(),
        None => "unreadable".to_string(),
    }
}

/// The binding resource and its value, in words.
fn describe(binding: Binding, input: &Input, held: Tier) -> String {
    if let Some(words) = input.thresholds.describe(binding, &input.readings, held) {
        return words;
    }
    match binding {
        Binding::MemoryPressure => format!("memory pressure {}", level_words(input.level)),
        Binding::CompressorThrash => {
            let wakeups = input
                .thrash_wakeups
                .map_or("unknown".to_string(), |n| format!("+{n}"));
            let swapouts = input
                .swapouts
                .map_or("unknown".to_string(), |n| format!("+{n}"));
            format!(
                "the memory compressor is thrashing ({wakeups} thrash wakeups, {swapouts} pressure swapouts in the last sample; memory pressure {})",
                level_words(input.level)
            )
        }
        // The readings behind it are gone (a stale held tier): say so.
        _ => "a host reading crossed its threshold (it can no longer be read)".to_string(),
    }
}

/// What the governor says.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GovernorVerdict {
    /// Whether an agent launch is admitted.
    pub admit: bool,
    pub shed: Shed,
    pub reason: Reason,
    pub tier: Tier,
    pub binding: Option<Binding>,
    pub sensor: SensorState,
    pub age_ms: Option<u64>,
    /// One sentence naming the binding resource and its value, or what is
    /// unknown.
    pub message: String,
    /// Admitted-with-a-caveat notes: stale age, unreadable sensor.
    pub warnings: Vec<String>,
}

/// The decision for one input, given the tier the hysteresis holds.
///
/// Pure: the same input and held tier always give the same verdict. A reader
/// with no sample history (a hook, a CLI) holds the tier the single sample
/// gives, see [`Governor::instant`].
pub fn decide(input: &Input, held: Tier, held_binding: Option<Binding>) -> GovernorVerdict {
    let base =
        |reason, admit, tier, binding, message: String, warnings: Vec<String>| GovernorVerdict {
            admit,
            shed: Shed::default(),
            reason,
            tier,
            binding,
            sensor: input.state,
            age_ms: input.age_ms,
            message,
            warnings,
        };
    match availability(input) {
        Availability::Off(reason, why) => {
            return base(reason, true, Tier::Clear, None, why.to_string(), Vec::new())
        }
        Availability::Unavailable(why) => {
            return base(
                Reason::SensorUnavailable,
                true,
                Tier::Clear,
                None,
                why.clone(),
                vec![why],
            )
        }
        Availability::Governing => {}
    }
    let mut warnings = Vec::new();
    if input.state == SensorState::StaleRecent {
        let seconds = input.age_ms.map_or(0, |ms| ms / 1000);
        warnings.push(format!(
            "stale {seconds}s: governing on the last-known level"
        ));
    }
    // A governed input that could not be read is said so: a check that could
    // not run must never read like one that passed.
    warnings.extend(input.thresholds.assess(&input.readings).warnings);
    let binding = held_binding.unwrap_or(Binding::MemoryPressure);
    match held {
        Tier::Clear => base(
            Reason::Healthy,
            true,
            Tier::Clear,
            None,
            format!("memory pressure {}", level_words(input.level)),
            warnings,
        ),
        Tier::Elevated => {
            let mut verdict = base(
                Reason::Elevated,
                true,
                Tier::Elevated,
                Some(binding),
                format!(
                    "{}: background work is shed, launches are admitted",
                    describe(binding, input, Tier::Elevated)
                ),
                warnings,
            );
            verdict.shed = Shed {
                background: true,
                reactive: false,
                cause: Some(binding),
            };
            verdict
        }
        Tier::Severe => {
            let what = describe(binding, input, Tier::Severe);
            let mut verdict = if input.govern_launches {
                base(
                    Reason::Pressure,
                    false,
                    Tier::Severe,
                    Some(binding),
                    format!("{what}: agent launches are refused until it clears"),
                    warnings,
                )
            } else {
                warnings.push("launch refusal is switched off in Settings".to_string());
                base(
                    Reason::LaunchGateOff,
                    true,
                    Tier::Severe,
                    Some(binding),
                    format!("{what}: background and reactive work is shed, launches are admitted"),
                    warnings,
                )
            };
            verdict.shed = Shed {
                background: true,
                reactive: true,
                cause: Some(binding),
            };
            verdict
        }
    }
}

/// The hysteresis, the last sample, and the refusal clock: one per sampler.
#[derive(Debug)]
pub struct Governor {
    held: Tier,
    binding: Option<Binding>,
    up_streak: u32,
    /// The lowest tier, and its binding, of the current run above the held
    /// one: what the run enters.
    up: (Tier, Option<Binding>),
    down_streak: u32,
    /// The highest tier, and its binding, of the current run below the held
    /// one: what the run leaves to.
    down: (Tier, Option<Binding>),
    /// Consecutive counted ticks the fill rule has read Severe.
    fill_run: u32,
    /// Counted ticks since the fill rule last read Severe, once it read it for
    /// [`ENTER_SAMPLES`] in a row (so a blip under another cause's Severe arms
    /// nothing): the fill hold, `None` when not armed or once it has lapsed.
    /// Leaving Severe waits for it to lapse, whichever cause the held tier
    /// names.
    fill_since: Option<u32>,
    /// Consecutive counted ticks in which every input other than low disk and
    /// disk filling read Clear: what [`Governor::disk_only`] rests on.
    others_clear_run: u32,
    last: Option<(Instant, Input)>,
    refusing_since: Option<Instant>,
    noticed: bool,
    override_until: Option<Instant>,
    session_override: SessionOverride,
    launch_policy: LaunchPolicy,
    launch_queue: LaunchQueue,
}

impl Default for Governor {
    fn default() -> Self {
        Self {
            held: Tier::Clear,
            binding: None,
            up_streak: 0,
            up: (Tier::Severe, None),
            down_streak: 0,
            down: (Tier::Clear, None),
            fill_run: 0,
            fill_since: None,
            others_clear_run: 0,
            last: None,
            refusing_since: None,
            noticed: false,
            override_until: None,
            session_override: SessionOverride::default(),
            launch_policy: LaunchPolicy::default(),
            launch_queue: LaunchQueue::default(),
        }
    }
}

/// What one observation produced.
#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    pub verdict: GovernorVerdict,
    /// True exactly once per continuous refusal, on the observation that
    /// crosses [`REFUSAL_NOTICE_AFTER`].
    pub notice_raised: bool,
}

impl Governor {
    /// A governor holding the tier one sample gives, for a reader with no
    /// history. `now` is when the sample was taken.
    pub fn instant(now: Instant, input: Input) -> Self {
        let mut governor = Self::default();
        if let Some(read) = sample(&input) {
            governor.held = read.tier;
            governor.binding = read.binding;
        }
        governor.last = Some((now, input));
        governor
    }

    /// Counts one sensor tick. `now` is monotonic; one that is earlier than
    /// the previous observation is treated as equal to it, so a clock that
    /// steps back can neither shorten nor lengthen a run.
    pub fn observe(&mut self, now: Instant, input: Input) -> Observation {
        self.observe_counting(now, input, true)
    }

    /// A tick that read the same snapshot as the last one: a reader whose
    /// writer has not published since. The reading ages and the refusal clock
    /// runs, but nothing is counted, so one sample read three times can never
    /// enter a tier that needs three samples.
    pub fn observe_repeat(&mut self, now: Instant, input: Input) -> Observation {
        self.observe_counting(now, input, false)
    }

    fn observe_counting(&mut self, now: Instant, input: Input, counts: bool) -> Observation {
        let now = self.last.as_ref().map_or(now, |(at, _)| now.max(*at));
        match sample(&input) {
            // Nothing to govern on: forget the run rather than carry a trip
            // from before the sensor went quiet into whenever it returns.
            None => {
                self.held = Tier::Clear;
                self.binding = None;
                self.up_streak = 0;
                self.down_streak = 0;
                self.fill_run = 0;
                self.fill_since = None;
                self.others_clear_run = 0;
            }
            Some(read) if counts => {
                self.others_clear_run = if read.others_clear {
                    self.others_clear_run.saturating_add(1)
                } else {
                    0
                };
                self.count_fill(read.fill);
                self.count(read.tier, read.binding);
            }
            Some(_) => {}
        }
        self.last = Some((now, input));
        let verdict = self.verdict(now);
        let mut notice_raised = false;
        if verdict.reason == Reason::Pressure {
            let since = *self.refusing_since.get_or_insert(now);
            if !self.noticed && now.saturating_duration_since(since) >= REFUSAL_NOTICE_AFTER {
                self.noticed = true;
                notice_raised = true;
            }
        } else {
            self.refusing_since = None;
            self.noticed = false;
        }
        Observation {
            verdict,
            notice_raised,
        }
    }

    /// The fill hold's clock: armed by [`ENTER_SAMPLES`] consecutive Severe
    /// readings of the fill rule, restarted by each one while it lasts,
    /// advanced by every counted tick the fill rule reads lower, and disarmed
    /// when it reaches [`FILL_SEVERE_RELEASE_SAMPLES`]. A lapsed hold is gone:
    /// arming it again takes [`ENTER_SAMPLES`] in a row again, and nothing
    /// names the fill rule for a Severe another cause keeps.
    fn count_fill(&mut self, fill: Tier) {
        if fill == Tier::Severe {
            self.fill_run += 1;
            if self.fill_run >= ENTER_SAMPLES || self.fill_since.is_some() {
                self.fill_since = Some(0);
            }
        } else {
            self.fill_run = 0;
            self.fill_since = self
                .fill_since
                .map(|ticks| ticks.saturating_add(1))
                .filter(|ticks| *ticks < FILL_SEVERE_RELEASE_SAMPLES);
        }
    }

    /// Whether the fill hold lets Severe go: it was never armed, or it ran
    /// out ([`FILL_SEVERE_RELEASE_SAMPLES`] counted ticks without the fill
    /// rule reading Severe).
    fn fill_hold_released(&self) -> bool {
        self.fill_since.is_none()
    }

    fn count(&mut self, tier: Tier, binding: Option<Binding>) {
        use std::cmp::Ordering;
        match tier.cmp(&self.held) {
            Ordering::Greater => {
                self.down_streak = 0;
                if self.up_streak == 0 || tier < self.up.0 {
                    self.up = (tier, binding);
                }
                self.up_streak += 1;
                if self.up_streak >= ENTER_SAMPLES {
                    (self.held, self.binding) = self.up;
                    self.up_streak = 0;
                }
            }
            Ordering::Less => {
                self.up_streak = 0;
                // The run leaves to the highest tier it held throughout, as
                // it enters the lowest: four warn samples and one clear leave
                // severe for elevated, not for clear.
                if self.down_streak == 0 || tier > self.down.0 {
                    self.down = (tier, binding);
                }
                self.down_streak += 1;
                // Severe is left on both clocks: the ordinary down streak, and,
                // when the fill rule armed its hold, the hold's own. The hold
                // follows the fill rule's reading, not the held binding.
                let released = self.held != Tier::Severe || self.fill_hold_released();
                if self.down_streak >= EXIT_SAMPLES && released {
                    if self.held == Tier::Severe {
                        self.fill_since = None;
                    }
                    (self.held, self.binding) = self.down;
                    self.down_streak = 0;
                }
            }
            Ordering::Equal => {
                self.up_streak = 0;
                self.down_streak = 0;
                if tier != Tier::Clear {
                    self.binding = binding;
                }
            }
        }
    }

    /// The verdict at `now`, the last input aged to it: a sampler that stops
    /// ticking walks the sensor through stale-recent, stale-old and dead
    /// while this is asked.
    pub fn verdict(&self, now: Instant) -> GovernorVerdict {
        match &self.last {
            None => decide(
                &Input {
                    platform: Platform::current(),
                    state: SensorState::Dead,
                    age_ms: None,
                    level: None,
                    enabled: true,
                    compressor_thrash: false,
                    thrash_wakeups: None,
                    swapouts: None,
                    largest_foreign: None,
                    govern_launches: true,
                    readings: Readings::default(),
                    thresholds: Thresholds::default(),
                },
                Tier::Clear,
                None,
            ),
            Some((at, input)) => {
                let aged = input.aged(now.saturating_duration_since(*at));
                // An input the ageing made ungovernable holds no tier.
                let read = sample(&aged);
                let held = if read.is_some() {
                    self.held
                } else {
                    Tier::Clear
                };
                // A Severe kept only by the fill hold (every current reading
                // is lower) names the fill rule, whatever cause entered it.
                let binding = match &read {
                    Some(read)
                        if held == Tier::Severe
                            && read.tier < Tier::Severe
                            && !self.fill_hold_released() =>
                    {
                        Some(Binding::DiskFilling)
                    }
                    _ => self.binding,
                };
                let mut verdict = decide(&aged, held, binding);
                if self.launch_policy == LaunchPolicy::Queue && verdict.reason == Reason::Pressure {
                    verdict.message = verdict
                        .message
                        .replace("agent launches are refused", "agent launches are queued");
                }
                verdict
            }
        }
    }

    /// The exec-latency reading of the last input, when it is a value: what a
    /// refusal that names slow start-up quotes.
    fn exec_latency(&self) -> Option<super::exec_probe::ExecLatency> {
        self.last
            .as_ref()
            .and_then(|(_, input)| input.readings.exec_latency.value())
    }

    /// Whether the disk is the only reason the host is shedding at `now`.
    /// True only when all of these hold, and false on any doubt:
    /// the host is shedding (`shed` has a class); at least
    /// [`EXIT_SAMPLES`] consecutive counted ticks have read every input other
    /// than low disk and disk filling Clear (memory level normal, no
    /// compressor thrash, no other contribution above Clear, none unreadable;
    /// running on battery is not a reason, see `sample`);
    /// the last reading still has every one of those inputs Clear; and the
    /// disk is what is shedding: a disk input reads at least Elevated now, or
    /// the fill hold is armed and not lapsed, or the held binding is low disk
    /// or disk filling (a tier the hysteresis still holds after the reading
    /// recovered). In those last two the disk is the only thing wrong, so
    /// there is no doubt to resolve conservatively. A governor with no history
    /// (one from [`Governor::instant`]) has counted nothing and answers
    /// false, as does one whose sensor is unavailable, and one that sheds
    /// nothing (a hold lapsed and Severe left).
    pub fn disk_only(&self, now: Instant) -> bool {
        let Some((at, input)) = &self.last else {
            return false;
        };
        let shed = self.verdict(now).shed;
        if !(shed.background || shed.reactive) || self.others_clear_run < EXIT_SAMPLES {
            return false;
        }
        let held_for_disk = !self.fill_hold_released()
            || matches!(self.binding, Some(Binding::LowDisk | Binding::DiskFilling));
        sample(&input.aged(now.saturating_duration_since(*at)))
            .is_some_and(|read| read.others_clear && (read.disk >= Tier::Elevated || held_for_disk))
    }

    /// Whether the disk remedy (the cleaner's own work) is due at `now`: the
    /// disk is the only reason the host is shedding ([`Governor::disk_only`]),
    /// or the low-disk level input itself reads Severe (free space under the
    /// Severe floor, after the floors and the input's mode) in a fresh
    /// reading, whatever else is pressed. A nearly full disk brings memory
    /// pressure with it on macOS (swap cannot grow), so waiting for the others
    /// to be quiet would wait on a symptom of what the remedy fixes. The
    /// fill-rate projection alone does not qualify (a burst can project Severe
    /// with plenty of space left), nor does low disk at Elevated. False on any
    /// doubt: no reading, a sensor that is off, unavailable or stale, free
    /// space unreadable, the low-disk input turned off.
    pub fn disk_remedy_due(&self, now: Instant) -> bool {
        if self.disk_only(now) {
            return true;
        }
        let Some((at, input)) = &self.last else {
            return false;
        };
        let aged = input.aged(now.saturating_duration_since(*at));
        aged.state == SensorState::Fresh
            && sample(&aged).is_some_and(|read| read.low_disk == Tier::Severe)
    }

    /// A person said "Admit anyway": launches pass for [`OVERRIDE_WINDOW`].
    pub fn grant_override(&mut self, now: Instant) {
        self.override_until = Some(now + OVERRIDE_WINDOW);
    }

    /// A person said "Admit anyway" to a launch the session cap refuses: the
    /// next launch passes. Not the pressure override: that admits what
    /// pressure refuses, this admits what the session count refuses. A click
    /// that no launch uses expires after [`SESSION_OVERRIDE_EXPIRY`].
    pub fn grant_session_override(&mut self, now: Instant) {
        self.session_override = SessionOverride::Granted {
            until: now + SESSION_OVERRIDE_EXPIRY,
        };
    }

    /// Whether the launch step at `site` in `repo` passes the session cap on a
    /// person's override. One launch asks each site once (checkout probe, room,
    /// PTY), so the first ask takes the override and every site then passes once
    /// more in the same repository, for at most [`SESSION_LAUNCH_GRACE`]. A
    /// second ask at a site, another repository, or a later time finds it spent.
    /// Repositories are compared by their real path.
    pub fn take_session_override(&mut self, site: Site, repo: &str, now: Instant) -> bool {
        let repo = repo_key(repo);
        match &mut self.session_override {
            SessionOverride::None => false,
            SessionOverride::Granted { until } => {
                if now >= *until {
                    self.session_override = SessionOverride::None;
                    return false;
                }
                self.session_override = SessionOverride::Taken {
                    repo,
                    until: now + SESSION_LAUNCH_GRACE,
                    passed: vec![site],
                };
                true
            }
            SessionOverride::Taken {
                repo: taken,
                until,
                passed,
            } => {
                if *taken != repo || now >= *until || passed.contains(&site) {
                    return false;
                }
                passed.push(site);
                true
            }
        }
    }

    fn override_remaining(&self, now: Instant) -> Option<Duration> {
        self.override_until
            .map(|until| until.saturating_duration_since(now))
            .filter(|left| !left.is_zero())
    }

    /// Updates the active three-mode launch policy (`queue`, `refuse`, `off`).
    pub fn set_launch_policy(&mut self, policy: LaunchPolicy) {
        self.launch_policy = policy;
    }

    pub fn launch_policy(&self) -> LaunchPolicy {
        self.launch_policy
    }

    /// Enqueues a launch ticket into the bounded FIFO launch queue.
    pub fn enqueue_launch(
        &mut self,
        now: Instant,
        site: Site,
        repo_path: String,
        label: String,
        task_id: Option<String>,
        waiter: Option<mpsc::Sender<LaunchRelease>>,
    ) -> Result<QueuedLaunchTicket, String> {
        self.launch_queue
            .enqueue(now, site, repo_path, label, task_id, waiter)
    }

    /// Cancels a queued ticket by ID, removing it immediately so it never spawns.
    pub fn cancel_queued_launch(&mut self, ticket_id: &str) -> Option<QueuedLaunchTicket> {
        self.launch_queue.cancel_ticket(Instant::now(), ticket_id)
    }

    /// Expires abandoned queued tickets older than [`LAUNCH_QUEUE_EXPIRY`].
    pub fn expire_launch_queue(&mut self, now: Instant) {
        self.launch_queue.expire(now);
    }

    /// Drains at most one queued ticket when admission is open (`verdict.admit`
    /// or an active human override) and [`LAUNCH_QUEUE_STAGGER`] has elapsed
    /// since the previous release.
    pub fn drain_launch_queue(&mut self, now: Instant) -> Option<QueuedLaunchTicket> {
        let verdict = self.verdict(now);
        let admit_open = verdict.admit || self.override_remaining(now).is_some();
        self.launch_queue.drain_next(now, admit_open)
    }

    /// Releases the next queued ticket immediately after a human-confirmed
    /// "Admit anyway" override.
    pub fn admit_next_queued(&mut self, now: Instant) -> Option<QueuedLaunchTicket> {
        self.launch_queue.admit_next_now(now)
    }

    /// Releases a specific queued ticket immediately after a human-confirmed
    /// "Admit anyway" override.
    pub fn admit_queued_ticket(
        &mut self,
        ticket_id: &str,
        now: Instant,
    ) -> Option<QueuedLaunchTicket> {
        self.launch_queue.admit_ticket_now(ticket_id, now)
    }

    pub fn queued_launch_count(&self) -> usize {
        self.launch_queue.len()
    }

    /// Everything a surface shows: the verdict, how long refusal has run,
    /// whether the person has been told, and a live override.
    pub fn report(&self, now: Instant) -> GovernorReport {
        let verdict = self.verdict(now);
        // The refusal clock is advanced by ticks; a sampler that stopped
        // ticking ages the verdict out of refusing, and the run ends with it
        // rather than reading "refusing for an hour" beside an admit.
        let refusing = verdict.reason == Reason::Pressure;
        let refusing_for = self
            .refusing_since
            .filter(|_| refusing)
            .map(|since| now.saturating_duration_since(since));
        let disk_fill = self.last.as_ref().and_then(|(_, input)| {
            input
                .thresholds
                .disk_fill(&input.readings)
                .filter(|_| input.state.governs())
        });
        GovernorReport {
            verdict,
            exec_latency: self
                .last
                .as_ref()
                .filter(|(_, input)| input.state.governs())
                .and_then(|(_, input)| input.readings.exec_latency.value()),
            disk_fill,
            refusing_for_s: refusing_for.map(|d| d.as_secs()),
            notice: self.noticed && refusing,
            largest_foreign: self
                .last
                .as_ref()
                .and_then(|(_, input)| input.largest_foreign),
            override_remaining_s: self.override_remaining(now).map(|d| d.as_secs().max(1)),
            advisory: None,
            launch_policy: self.launch_policy,
            launch_queue: self.launch_queue.snapshot(now),
        }
    }
}

/// What Health and the pulse show about the governor.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GovernorReport {
    pub verdict: GovernorVerdict,
    /// How long a trivial child last took to start, beside the memory
    /// pressure the verdict reports. `None` when this process runs no probe or
    /// the probe has no reading: unknown, never fast.
    pub exec_latency: Option<super::exec_probe::ExecLatency>,
    /// Where the disk is heading, while the fill-rate rule is on and the
    /// projection is at least elevated: its rate and the minutes it leaves
    /// before the severe floor. Shown even when the rule's mode keeps it from
    /// binding, so a person sees the fall that is not being acted on.
    pub disk_fill: Option<DiskFill>,
    /// Seconds of continuous pressure refusal, `None` when not refusing.
    pub refusing_for_s: Option<u64>,
    /// Refusal has run past [`REFUSAL_NOTICE_AFTER`]: tell the person.
    pub notice: bool,
    /// The heaviest process GitPulse did not start, named in the notice.
    pub largest_foreign: Option<u64>,
    /// Seconds left of a person's "Admit anyway", when one is live.
    pub override_remaining_s: Option<u64>,
    /// What the latest worktree build advised: advice only, it never changes
    /// the verdict or refuses anything.
    pub advisory: Option<Advisory>,
    /// Active three-mode launch policy (`queue`, `refuse`, `off`).
    pub launch_policy: LaunchPolicy,
    /// Pending FIFO launch tickets waiting for admission.
    pub launch_queue: Vec<QueuedLaunchTicket>,
}

impl GovernorReport {
    /// The report of a process that does not govern.
    fn ungoverned() -> Self {
        Self {
            disk_fill: None,
            exec_latency: None,
            verdict: GovernorVerdict {
                admit: true,
                shed: Shed::default(),
                reason: Reason::NotGoverned,
                tier: Tier::Clear,
                binding: None,
                sensor: SensorState::Dead,
                age_ms: None,
                message: "this process does not run the load governor".to_string(),
                warnings: Vec::new(),
            },
            refusing_for_s: None,
            notice: false,
            largest_foreign: None,
            override_remaining_s: None,
            advisory: None,
            launch_policy: LaunchPolicy::default(),
            launch_queue: Vec::new(),
        }
    }
}

/// The small, copyable part of a [`GovernorReport`] the per-tick pulse carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct GovernorPulse {
    pub admit: bool,
    pub shed_background: bool,
    pub shed_reactive: bool,
    pub binding: Option<Binding>,
    pub refusing_for_s: Option<u64>,
    pub notice: bool,
    pub overridden: bool,
    /// The heaviest process GitPulse did not start, bytes, for the notice.
    pub largest_foreign: Option<u64>,
    /// Active three-mode launch policy (`queue`, `refuse`, `off`).
    pub launch_policy: LaunchPolicy,
    /// Number of launches currently waiting in the FIFO admission queue.
    pub queued_launches: usize,
}

impl GovernorPulse {
    pub fn of(report: &GovernorReport) -> Self {
        Self {
            admit: report.verdict.admit,
            shed_background: report.verdict.shed.background,
            shed_reactive: report.verdict.shed.reactive,
            binding: report.verdict.binding,
            refusing_for_s: report.refusing_for_s,
            notice: report.notice,
            overridden: report.override_remaining_s.is_some(),
            largest_foreign: report.largest_foreign,
            launch_policy: report.launch_policy,
            queued_launches: report.launch_queue.len(),
        }
    }
}

/// Advice a worktree build leaves for the launch surfaces. It is not a verdict:
/// nothing here refuses a launch, a checkout or a worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Advisory {
    /// Build caches were not copied for want of disk.
    LowDisk(LowDisk),
    /// Build caches failed to copy (or could not be checked). The worktree
    /// was made without them.
    CacheError { message: String },
    /// The volume's free space could not be read, so nothing was skipped on
    /// its account and nothing is known to be plentiful.
    DiskUnknown,
    /// More than one of the above in one launch; none hides another.
    Several { items: Vec<Advisory> },
}

impl Advisory {
    /// One advisory from what a launch produced: none, itself, or all.
    pub fn of(mut items: Vec<Advisory>) -> Option<Advisory> {
        match items.len() {
            0 => None,
            1 => items.pop(),
            _ => Some(Self::Several { items }),
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::LowDisk(low) => low.message(),
            Self::CacheError { message } => format!("build caches were not copied: {message}"),
            Self::DiskUnknown => "free space could not be read".to_string(),
            Self::Several { items } => items
                .iter()
                .map(Self::message)
                .collect::<Vec<_>>()
                .join("; "),
        }
    }

    fn name(&self) -> String {
        match self {
            Self::LowDisk(_) => "low_disk".to_string(),
            Self::CacheError { .. } => "cache_error".to_string(),
            Self::DiskUnknown => "disk_unknown".to_string(),
            Self::Several { items } => items.iter().map(Self::name).collect::<Vec<_>>().join("+"),
        }
    }
}

/// An identical advisory in one repository is one ledger event per this
/// interval, carrying how many repeats it stood in for.
pub const ADVISORY_EVENT_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// Repositories whose advice is held at once; past it the oldest goes.
const MAX_ADVICE_REPOS: usize = 64;

/// What one repository's launches last advised.
struct RepoAdvice {
    repo: String,
    /// When this repository's launches last noted advice (or none): the
    /// eviction order.
    used: Instant,
    /// The advice now standing, and when it was set.
    live: Option<(Instant, Advisory)>,
    /// The last advisory written to the ledger, and when.
    last_event: Option<(Instant, Advisory)>,
    /// Identical advisories since then that wrote no event.
    suppressed: u64,
}

#[cfg(test)]
thread_local! {
    static ADVICE: std::cell::RefCell<Vec<RepoAdvice>> = const { std::cell::RefCell::new(Vec::new()) };
}
#[cfg(not(test))]
static ADVICE: Mutex<Vec<RepoAdvice>> = Mutex::new(Vec::new());

fn with_advice<T>(body: impl FnOnce(&mut Vec<RepoAdvice>) -> T) -> T {
    #[cfg(test)]
    return ADVICE.with(|slot| body(&mut slot.borrow_mut()));
    #[cfg(not(test))]
    body(
        &mut ADVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

/// Whether two advisories are the same advice. The measured numbers (free
/// bytes) move with every launch and are not part of it: they ride in the
/// event that is written, not in what makes one event a repeat of another.
fn same_advice(a: &Advisory, b: &Advisory) -> bool {
    match (a, b) {
        (Advisory::LowDisk(x), Advisory::LowDisk(y)) => {
            x.cause == y.cause && x.skipped == y.skipped
        }
        (Advisory::Several { items: x }, Advisory::Several { items: y }) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same_advice(p, q))
        }
        _ => a == b,
    }
}

/// The most recently set advice across repositories: one repository's clean
/// launch clears only its own.
fn latest_advisory() -> Option<Advisory> {
    with_advice(|all| {
        all.iter()
            .filter_map(|advice| advice.live.as_ref())
            .max_by_key(|(set, _)| *set)
            .map(|(_, advisory)| advisory.clone())
    })
}

/// Records what the worktree build just advised in `repo_path`, or clears
/// that repository's advice when it advised nothing. Advice only: it is shown
/// in the report and, deduplicated, in the ledger (`host_load.advisory`), and
/// never refuses anything.
pub fn note_launch_advisory(repo_path: &str, advisory: Option<Advisory>) {
    let now = Instant::now();
    // One key per repository however its path is spelled (the ledger's own
    // normalisation).
    let key = crate::ledger::canonical_repo(repo_path);
    let write = with_advice(|all| {
        let at = match all.iter().position(|a| a.repo == key) {
            Some(at) => at,
            None => {
                if all.len() >= MAX_ADVICE_REPOS {
                    // The least recently used goes, never an active one.
                    if let Some(oldest) = all
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, a)| a.used)
                        .map(|(at, _)| at)
                    {
                        all.remove(oldest);
                    }
                }
                all.push(RepoAdvice {
                    repo: key.clone(),
                    used: now,
                    live: None,
                    last_event: None,
                    suppressed: 0,
                });
                all.len() - 1
            }
        };
        let entry = &mut all[at];
        entry.used = now;
        entry.live = advisory.clone().map(|a| (now, a));
        let advisory = advisory?;
        if let Some((at, previous)) = &entry.last_event {
            if same_advice(previous, &advisory)
                && now.saturating_duration_since(*at) < ADVISORY_EVENT_INTERVAL
            {
                entry.suppressed += 1;
                return None;
            }
        }
        let repeats = std::mem::take(&mut entry.suppressed);
        entry.last_event = Some((now, advisory.clone()));
        Some((advisory, repeats))
    });
    let Some((advisory, repeats)) = write else {
        return;
    };
    log::warn!(target: "host_load", "launch advisory ({}): {}", advisory.name(), advisory.message());
    let detail = serde_json::json!({
        "advisory": advisory,
        "message": advisory.message(),
        "repeats": repeats,
    });
    write_ledger(
        repo_path,
        "host_load.advisory",
        &advisory.name(),
        crate::ledger::Outcome::Ok,
        detail,
    );
}

/// The places [`admit`] is called: the only gated operations there are.
///
/// Stop, kill, cancel, save, commit, release and reconcile are deliberately
/// not here, so no pressure can refuse them; `tests::the_never_gated_verbs_have_no_site`
/// holds that, and `tests/governor_sites.rs` holds the call sites to this list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Site {
    /// Before a launch's checkout probes (`git rev-parse` and friends).
    CheckoutProbe,
    /// Before a launch's capacity check and worktree build.
    EnsureRoom,
    /// Before an agent's PTY is opened.
    PtySpawn,
}

impl Site {
    /// Every gated site, for the contract test.
    pub const ALL: [Site; 3] = [Site::CheckoutProbe, Site::EnsureRoom, Site::PtySpawn];

    pub fn name(self) -> &'static str {
        match self {
            Self::CheckoutProbe => "checkout_probe",
            Self::EnsureRoom => "ensure_room",
            Self::PtySpawn => "pty_spawn",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "checkout_probe" => Some(Self::CheckoutProbe),
            "ensure_room" => Some(Self::EnsureRoom),
            "pty_spawn" => Some(Self::PtySpawn),
            _ => None,
        }
    }
}

/// Lifecycle state of a queued launch ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketStatus {
    Queued,
    Admitted,
    Cancelled,
    Expired,
}

/// Outcome delivered to a Rust waiter blocked on a queued launch ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchRelease {
    Admitted,
    Cancelled,
    Expired,
}

/// Typed launch ticket exposed in [`GovernorReport`], IPC responses, and
/// `host-load-launch-admitted` events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedLaunchTicket {
    pub ticket_id: String,
    pub repo_path: String,
    pub site: Site,
    pub label: String,
    pub task_id: Option<String>,
    pub position: usize,
    pub queue_len: usize,
    pub enqueued_wall_ms: u64,
    pub waiting_s: u64,
    pub status: TicketStatus,
}

struct LaunchQueueEntry {
    ticket_id: String,
    repo_path: String,
    site: Site,
    label: String,
    task_id: Option<String>,
    enqueued_at: Instant,
    enqueued_wall_ms: u64,
    cancelled: bool,
    waiter: Option<mpsc::Sender<LaunchRelease>>,
}

impl std::fmt::Debug for LaunchQueueEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchQueueEntry")
            .field("ticket_id", &self.ticket_id)
            .field("repo_path", &self.repo_path)
            .field("site", &self.site)
            .field("label", &self.label)
            .field("task_id", &self.task_id)
            .field("cancelled", &self.cancelled)
            .finish()
    }
}

impl LaunchQueueEntry {
    fn to_ticket(
        &self,
        now: Instant,
        position: usize,
        queue_len: usize,
        status: TicketStatus,
    ) -> QueuedLaunchTicket {
        QueuedLaunchTicket {
            ticket_id: self.ticket_id.clone(),
            repo_path: self.repo_path.clone(),
            site: self.site,
            label: self.label.clone(),
            task_id: self.task_id.clone(),
            position,
            queue_len,
            enqueued_wall_ms: self.enqueued_wall_ms,
            waiting_s: now.saturating_duration_since(self.enqueued_at).as_secs(),
            status,
        }
    }
}

/// Bounded in-memory FIFO queue of agent launches waiting for host-load
/// admission. Not persisted across full desktop app restarts.
#[derive(Debug, Default)]
pub struct LaunchQueue {
    entries: VecDeque<LaunchQueueEntry>,
    next_seq: u64,
    last_released_at: Option<Instant>,
}

fn now_wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

impl LaunchQueue {
    pub fn len(&self) -> usize {
        self.entries.iter().filter(|e| !e.cancelled).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn expire(&mut self, now: Instant) -> usize {
        let mut expired = 0;
        let mut kept = VecDeque::with_capacity(self.entries.len());
        while let Some(entry) = self.entries.pop_front() {
            if entry.cancelled {
                continue;
            }
            if now.saturating_duration_since(entry.enqueued_at) >= LAUNCH_QUEUE_EXPIRY {
                if let Some(waiter) = entry.waiter {
                    let _ = waiter.send(LaunchRelease::Expired);
                }
                expired += 1;
            } else {
                kept.push_back(entry);
            }
        }
        self.entries = kept;
        expired
    }

    pub fn enqueue(
        &mut self,
        now: Instant,
        site: Site,
        repo_path: String,
        label: String,
        task_id: Option<String>,
        waiter: Option<mpsc::Sender<LaunchRelease>>,
    ) -> Result<QueuedLaunchTicket, String> {
        self.expire(now);
        if self.len() >= LAUNCH_QUEUE_MAX {
            return Err(format!(
                "The launch queue is full ({LAUNCH_QUEUE_MAX} waiting). Cancel a queued launch or wait for host pressure to clear."
            ));
        }
        self.next_seq = self.next_seq.saturating_add(1);
        let ticket_id = format!("lq-{}", self.next_seq);
        let entry = LaunchQueueEntry {
            ticket_id,
            repo_path,
            site,
            label,
            task_id,
            enqueued_at: now,
            enqueued_wall_ms: now_wall_ms(),
            cancelled: false,
            waiter,
        };
        let queue_len = self.len() + 1;
        let ticket = entry.to_ticket(now, queue_len, queue_len, TicketStatus::Queued);
        self.entries.push_back(entry);
        Ok(ticket)
    }

    pub fn cancel(&mut self, ticket_id: &str) -> bool {
        self.cancel_ticket(Instant::now(), ticket_id).is_some()
    }

    pub fn cancel_ticket(&mut self, now: Instant, ticket_id: &str) -> Option<QueuedLaunchTicket> {
        let mut cancelled_entry = None;
        let mut kept = VecDeque::with_capacity(self.entries.len());
        while let Some(mut entry) = self.entries.pop_front() {
            if entry.ticket_id == ticket_id && !entry.cancelled {
                entry.cancelled = true;
                if let Some(waiter) = entry.waiter.take() {
                    let _ = waiter.send(LaunchRelease::Cancelled);
                }
                cancelled_entry = Some(entry);
            } else if !entry.cancelled {
                kept.push_back(entry);
            }
        }
        self.entries = kept;
        let remaining = self.len();
        cancelled_entry.map(|entry| entry.to_ticket(now, 0, remaining, TicketStatus::Cancelled))
    }

    pub fn drain_next(&mut self, now: Instant, admit_open: bool) -> Option<QueuedLaunchTicket> {
        self.expire(now);
        if !admit_open {
            return None;
        }
        if let Some(last) = self.last_released_at {
            if now.saturating_duration_since(last) < LAUNCH_QUEUE_STAGGER {
                return None;
            }
        }
        self.pop_front_admitted(now)
    }

    pub fn admit_next_now(&mut self, now: Instant) -> Option<QueuedLaunchTicket> {
        self.expire(now);
        self.pop_front_admitted(now)
    }

    pub fn admit_ticket_now(
        &mut self,
        ticket_id: &str,
        now: Instant,
    ) -> Option<QueuedLaunchTicket> {
        self.expire(now);
        let idx = self
            .entries
            .iter()
            .position(|entry| !entry.cancelled && entry.ticket_id == ticket_id)?;
        let entry = self.entries.remove(idx)?;
        self.last_released_at = Some(now);
        let remaining = self.len();
        let ticket = entry.to_ticket(now, idx + 1, remaining + 1, TicketStatus::Admitted);
        if let Some(waiter) = entry.waiter {
            let _ = waiter.send(LaunchRelease::Admitted);
        }
        Some(ticket)
    }

    fn pop_front_admitted(&mut self, now: Instant) -> Option<QueuedLaunchTicket> {
        while let Some(entry) = self.entries.pop_front() {
            if entry.cancelled {
                continue;
            }
            self.last_released_at = Some(now);
            let remaining = self.len();
            let ticket = entry.to_ticket(now, 1, remaining + 1, TicketStatus::Admitted);
            if let Some(waiter) = entry.waiter {
                let _ = waiter.send(LaunchRelease::Admitted);
            }
            return Some(ticket);
        }
        None
    }

    pub fn snapshot(&self, now: Instant) -> Vec<QueuedLaunchTicket> {
        let active: Vec<&LaunchQueueEntry> = self
            .entries
            .iter()
            .filter(|e| {
                !e.cancelled && now.saturating_duration_since(e.enqueued_at) < LAUNCH_QUEUE_EXPIRY
            })
            .collect();
        let total = active.len();
        active
            .into_iter()
            .enumerate()
            .map(|(i, entry)| entry.to_ticket(now, i + 1, total, TicketStatus::Queued))
            .collect()
    }
}

/// An admitted launch step.
#[derive(Debug, Clone, PartialEq)]
pub struct Admitted {
    /// Why it was admitted with a caveat, when it was.
    pub warning: Option<String>,
    /// A person's "Admit anyway" admitted what pressure refuses.
    pub overridden: bool,
}

/// A refused launch step: typed, so a surface can offer Retry and
/// "Admit anyway" without parsing prose.
#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    pub site: Site,
    pub verdict: GovernorVerdict,
}

/// The error code a refused launch carries across IPC.
pub const REFUSAL_CODE: &str = "host_pressure";

impl Refused {
    pub fn message(&self) -> String {
        format!(
            "Agent launch refused ({}): {}. Retry when it clears, or choose Admit anyway in Health, Host load.",
            self.site.name(),
            self.verdict.message
        )
    }

    /// Whether this refusal should enter the FIFO launch queue under `policy`.
    /// Only pressure refusals queue; session-cap refusals stay immediate.
    pub fn can_queue(&self, policy: LaunchPolicy) -> bool {
        policy == LaunchPolicy::Queue && self.verdict.reason == Reason::Pressure
    }
}

/// The ceiling on how long after a person's one-launch session override the
/// later steps of that launch still pass.
pub const SESSION_LAUNCH_GRACE: Duration = Duration::from_secs(60);

/// How long a person's session override waits for a launch to use it.
pub const SESSION_OVERRIDE_EXPIRY: Duration = Duration::from_secs(600);

/// How long a live session count is reused: the three admit calls of one
/// launch share one process scan.
pub const SESSION_COUNT_TTL: Duration = Duration::from_secs(5);

/// A person's one-launch override of the session cap.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum SessionOverride {
    #[default]
    None,
    /// Granted by a click, not yet used.
    Granted { until: Instant },
    /// Taken by a launch: the sites of it that have passed.
    Taken {
        repo: String,
        until: Instant,
        passed: Vec<Site>,
    },
}

/// A repository named by its real path, so a symlink, a trailing slash and
/// `/private/…` spellings are one repository. A path that cannot be resolved is
/// its trimmed spelling.
fn repo_key(repo: &str) -> String {
    std::fs::canonicalize(repo)
        .map(|real| real.to_string_lossy().into_owned())
        .unwrap_or_else(|_| {
            let trimmed = repo.trim().trim_end_matches('/');
            if trimmed.is_empty() { "/" } else { trimmed }.to_string()
        })
}

/// How many agent sessions are running, or why that could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionReading {
    Count(u32),
    Unreadable(String),
}

/// The count of a process scan: every session, or why the scan failed. Never a
/// zero for a scan that did not run.
fn count_sessions<T>(scan: Result<Vec<T>, String>) -> SessionReading {
    match scan {
        Ok(sessions) => SessionReading::Count(u32::try_from(sessions.len()).unwrap_or(u32::MAX)),
        Err(why) => SessionReading::Unreadable(why),
    }
}

/// [`SESSION_COUNT_TTL`]'s cache around a scan: a count read less than the TTL
/// ago is reused, so one launch's admit calls scan once. A scan that failed is
/// not kept: the next call tries again.
fn read_sessions_cached(
    cache: &mut Option<(Instant, SessionReading)>,
    now: Instant,
    scan: &mut dyn FnMut() -> SessionReading,
) -> SessionReading {
    if let Some((at, reading)) = cache.as_ref() {
        if now.saturating_duration_since(*at) < SESSION_COUNT_TTL {
            return reading.clone();
        }
    }
    let reading = scan();
    *cache = matches!(reading, SessionReading::Count(_)).then(|| (now, reading.clone()));
    reading
}

/// Every live agent session of every kind, from the process scan the insights
/// sessions facet uses, reused for [`SESSION_COUNT_TTL`].
pub fn read_sessions() -> SessionReading {
    static CACHE: Mutex<Option<(Instant, SessionReading)>> = Mutex::new(None);
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    read_sessions_cached(&mut cache, Instant::now(), &mut scan_sessions)
}

#[cfg(not(test))]
fn scan_sessions() -> SessionReading {
    count_sessions(super::procscan::observe_sessions())
}

/// Under test the count is not the host's: a developer machine running fifty
/// agents would refuse every test that asks [`admit`]. The counting
/// ([`count_sessions`]) and the cache are tested on their own.
#[cfg(test)]
fn scan_sessions() -> SessionReading {
    SessionReading::Count(0)
}

/// What the session count says about a launch.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SessionStance {
    Fine,
    Warn(String),
    /// The count could not be read: not refused on count, and said so.
    Unknown(String),
    Refuse(String),
}

fn session_stance(
    reading: &SessionReading,
    caps: &crate::tool_config::HostLoadSessions,
    verdict: &GovernorVerdict,
) -> SessionStance {
    let count = match reading {
        SessionReading::Unreadable(why) => {
            return SessionStance::Unknown(format!(
                "the live agent session count could not be read ({why}): not refused on count"
            ));
        }
        SessionReading::Count(count) => *count,
    };
    let override_how = "a person can admit one launch with Admit anyway in Health, Host load";
    let memory_elevated = verdict.tier >= Tier::Elevated
        && matches!(
            verdict.binding,
            Some(
                Binding::MemoryPressure
                    | Binding::CompressorThrash
                    | Binding::CompressorSegments
                    | Binding::Swap
            )
        );
    if count >= caps.refuse_at {
        SessionStance::Refuse(format!(
            "{count} live agent sessions, at the limit of {} for a new launch (host_load_sessions.refuse_at); {override_how}",
            caps.refuse_at
        ))
    } else if count > caps.elevated_refuse_above && memory_elevated {
        SessionStance::Refuse(format!(
            "{count} live agent sessions, above {} while memory is under pressure (host_load_sessions.elevated_refuse_above); {override_how}",
            caps.elevated_refuse_above
        ))
    } else if count >= caps.warn_at {
        SessionStance::Warn(format!(
            "{count} live agent sessions (warning at {}, new launches refused at {})",
            caps.warn_at, caps.refuse_at
        ))
    } else {
        SessionStance::Fine
    }
}

fn join_warning(first: Option<String>, second: String) -> Option<String> {
    Some(match first {
        Some(first) => format!("{first}; {second}"),
        None => second,
    })
}

/// The governor the app's sampler feeds, registered once by `start_app`.
static APP_GOVERNOR: OnceLock<Arc<Mutex<Governor>>> = OnceLock::new();

pub(super) fn register_app(governor: Arc<Mutex<Governor>>) -> bool {
    APP_GOVERNOR.set(governor).is_ok()
}

#[cfg(test)]
thread_local! {
    static INJECTED: std::cell::RefCell<Option<(Input, Governor)>> = const { std::cell::RefCell::new(None) };
}

/// Test seam: makes this thread's governor hold `input`, as one sample would,
/// until the guard drops. Thread-local so a parallel test that asks the
/// governor is never pressed by this one.
#[cfg(test)]
pub(crate) fn inject(input: Input) -> Injected {
    let governor = Governor::instant(Instant::now(), input.clone());
    INJECTED.with(|slot| *slot.borrow_mut() = Some((input, governor)));
    Injected
}

/// Test seam: like [`inject`], but the governor has lived through `inputs`,
/// one counted sensor tick each, 2 s apart, through the same [`Governor::observe`]
/// path the sampler uses (hysteresis, the fill hold, the disk-only count). The
/// last input is what the thread's governor then holds. `inject` builds a
/// governor from one sample, which has counted nothing, so it can never answer
/// [`shed_is_disk_only`] true; this one can. Panics on no inputs.
#[cfg(test)]
pub(crate) fn inject_with_history(inputs: impl IntoIterator<Item = Input>) -> Injected {
    let mut governor = Governor::default();
    let mut now = Instant::now();
    let mut last = None;
    for input in inputs {
        governor.observe(now, input.clone());
        now += Duration::from_millis(super::CADENCE_MS);
        last = Some(input);
    }
    let last = last.expect("a history needs at least one tick");
    INJECTED.with(|slot| *slot.borrow_mut() = Some((last, governor)));
    Injected
}

/// The input this thread's injection holds, for a test that must hand it to
/// the pool thread a command hops to (the slot is thread-local).
#[cfg(test)]
pub(crate) fn injected_input() -> Option<Input> {
    INJECTED.with(|slot| slot.borrow().as_ref().map(|(input, _)| input.clone()))
}

#[cfg(test)]
pub(crate) struct Injected;

#[cfg(test)]
impl Drop for Injected {
    fn drop(&mut self) {
        INJECTED.with(|slot| *slot.borrow_mut() = None);
    }
}

#[cfg(test)]
impl Input {
    /// A governed machine under `level`, sensor fresh, launches governed.
    pub(crate) fn test_pressure(level: Level) -> Self {
        Self {
            platform: Platform::Governed,
            state: SensorState::Fresh,
            age_ms: Some(0),
            level: Some(level),
            enabled: true,
            compressor_thrash: false,
            thrash_wakeups: None,
            swapouts: None,
            largest_foreign: None,
            govern_launches: true,
            readings: Readings::calm(),
            thresholds: Thresholds::default(),
        }
    }
}

/// The current report in this process: the app's sampler's governor; in a
/// process that does not sample (a CLI, the MCP server, a hook) nothing is
/// governed here.
pub fn report() -> GovernorReport {
    GovernorReport {
        advisory: latest_advisory(),
        ..governed_report()
    }
}

fn governed_report() -> GovernorReport {
    let now = Instant::now();
    #[cfg(test)]
    if let Some(report) = INJECTED.with(|slot| slot.borrow().as_ref().map(|(_, g)| g.report(now))) {
        return report;
    }
    match APP_GOVERNOR.get() {
        Some(governor) => governor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .report(now),
        None => GovernorReport::ungoverned(),
    }
}

/// Which of the spawn gate's classes to refuse right now. The gate asks this
/// per spawn, so it takes one short lock and does no IO.
pub fn shed() -> Shed {
    shed_now()
}

fn shed_now() -> Shed {
    let now = Instant::now();
    #[cfg(test)]
    if let Some(shed) =
        INJECTED.with(|slot| slot.borrow().as_ref().map(|(_, g)| g.verdict(now).shed))
    {
        return shed;
    }
    // A process with no governor (the MCP server, the daemon, a hook) sheds
    // nothing, and says so without building a report for every spawn.
    APP_GOVERNOR.get().map_or_else(Shed::default, |governor| {
        governor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .verdict(now)
            .shed
    })
}

/// The median start-up time and sample count behind a slow-start shed, as this
/// process's governor last read them, or `None` when this process has no
/// governor or no reading. For the sentence a refusal says; it decides nothing.
pub fn exec_latency() -> Option<super::exec_probe::ExecLatency> {
    #[cfg(test)]
    if let Some(latency) =
        INJECTED.with(|slot| slot.borrow().as_ref().map(|(_, g)| g.exec_latency()))
    {
        return latency;
    }
    APP_GOVERNOR.get().and_then(|governor| {
        governor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .exec_latency()
    })
}

/// What put the host in the tier that sheds, or `None` when nothing is shed.
/// The same verdict [`shed`] answers from, for a caller that says why it
/// refused and has no business scheduling by it (`tests/governor_sites.rs`
/// pins [`shed`] to the spawn gate).
pub fn shed_cause() -> Option<Binding> {
    shed_now().cause
}

/// Whether the disk is the ONLY reason the host is shedding: the answer for a
/// caller that may do its (disk-freeing) work while the disk is the whole
/// problem and must keep shedding when anything else is also pressed.
/// [`shed_cause`] is one binding picked by priority, so it says "disk" for a
/// disk Severe that has CPU Severe or thermal Critical beside it; this does
/// not. Running on battery does not count against it. True only when the host
/// is shedding, every other input has read Clear
/// for [`EXIT_SAMPLES`] counted ticks (and reads Clear now), and the disk is
/// what is shedding: a disk input reads Elevated or above now, or the fill
/// hold keeps Severe after the fill reading recovered, or the held binding is
/// still low disk or disk filling. False on any doubt: no governor in this process (the headless
/// run, the MCP server, a hook), a governor with no history, an unavailable
/// or stale sensor, an unreadable input. One short lock, no IO.
pub fn shed_is_disk_only() -> bool {
    in_process_governor(Governor::disk_only)
}

/// Whether the disk remedy, the cleaner's own work, may proceed: the disk is
/// the only reason the host is shedding ([`shed_is_disk_only`]), or free disk
/// is below the Severe floor (the low-disk level input reads Severe in a
/// fresh reading) whatever else is pressed. Memory pressure comes with a
/// nearly full disk because swap cannot grow, so the remedy must not wait on
/// it. Admits the cleaner's work only: agent launches are still refused at
/// Severe as before. The fill-rate projection alone and low disk at Elevated
/// do not qualify. False on any doubt: no governor in this process, an
/// unavailable or stale sensor, unreadable free space, the low-disk input off.
/// One short lock, no IO.
pub fn disk_remedy_due() -> bool {
    in_process_governor(Governor::disk_remedy_due)
}

/// Asks this process's governor (the injected one under test) a question that
/// takes the current time; false when there is none.
fn in_process_governor(ask: fn(&Governor, Instant) -> bool) -> bool {
    let now = Instant::now();
    #[cfg(test)]
    if let Some(answer) = INJECTED.with(|slot| slot.borrow().as_ref().map(|(_, g)| ask(g, now))) {
        return answer;
    }
    APP_GOVERNOR.get().is_some_and(|governor| {
        ask(
            &governor
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            now,
        )
    })
}

type LaunchAdmittedHook = Box<dyn Fn(QueuedLaunchTicket) + Send + Sync>;

static ON_LAUNCH_ADMITTED: OnceLock<Mutex<Option<LaunchAdmittedHook>>> = OnceLock::new();

/// Registers the process-wide listener notified whenever a queued launch ticket
/// is released (by a sampler tick drain or by a human-confirmed Admit anyway).
pub fn set_on_launch_admitted(hook: impl Fn(QueuedLaunchTicket) + Send + Sync + 'static) {
    let slot = ON_LAUNCH_ADMITTED.get_or_init(|| Mutex::new(None));
    *slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(hook));
}

pub(super) fn notify_launch_admitted(ticket: QueuedLaunchTicket) {
    if let Some(slot) = ON_LAUNCH_ADMITTED.get() {
        let guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(hook) = guard.as_ref() {
            hook(ticket);
        }
    }
}

/// Enqueues a launch into the app governor's bounded FIFO launch queue.
pub fn enqueue_launch(
    site: Site,
    repo_path: &str,
    label: &str,
    task_id: Option<String>,
) -> Result<QueuedLaunchTicket, String> {
    let (ticket, _rx) = enqueue_launch_with_waiter(site, repo_path, label, task_id, false)?;
    Ok(ticket)
}

/// Enqueues a launch into the app governor's bounded FIFO launch queue and
/// optionally returns a oneshot receiver that fires when the ticket is
/// admitted, cancelled, or expired.
pub fn enqueue_launch_with_waiter(
    site: Site,
    repo_path: &str,
    label: &str,
    task_id: Option<String>,
    with_waiter: bool,
) -> Result<(QueuedLaunchTicket, Option<mpsc::Receiver<LaunchRelease>>), String> {
    let Some(governor) = APP_GOVERNOR.get() else {
        return Err("the load governor is not running in this process".to_string());
    };
    let (tx, rx) = if with_waiter {
        let (tx, rx) = mpsc::channel();
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };
    let ticket = governor
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .enqueue_launch(
            Instant::now(),
            site,
            repo_path.to_string(),
            label.to_string(),
            task_id,
            tx,
        )?;
    Ok((ticket, rx))
}

/// Cancels a queued launch ticket by ID so it is removed immediately and never
/// spawns its worktree or PTY.
pub fn cancel_queued_launch(ticket_id: &str) -> Result<QueuedLaunchTicket, String> {
    let Some(governor) = APP_GOVERNOR.get() else {
        return Err("the load governor is not running in this process".to_string());
    };
    governor
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .cancel_queued_launch(ticket_id)
        .ok_or_else(|| "That queued launch is no longer waiting.".to_string())
}

/// A person's "Admit anyway" for one queued launch ticket: asks in a native
/// Yes/No dialog that webview script cannot click, grants the pressure
/// override, and immediately releases the chosen ticket.
pub fn admit_queued_launch(
    ticket_id: &str,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<QueuedLaunchTicket, String> {
    let Some(governor) = APP_GOVERNOR.get() else {
        return Err("the load governor is not running in this process".to_string());
    };
    let report = report();
    let Some(target) = report
        .launch_queue
        .iter()
        .find(|ticket| ticket.ticket_id == ticket_id)
        .cloned()
    else {
        return Err("That queued launch is no longer waiting.".to_string());
    };
    let question = format!(
        "Waylode queued \"{}\" because {}.\n\nAdmit anyway? An agent started now adds to the load the machine is already struggling with.",
        target.label, report.verdict.message
    );
    if !confirm(
        "Admit queued agent launch while the machine is overloaded?",
        &question,
    ) {
        return Err("Not admitted: the launch stays queued while the pressure lasts.".to_string());
    }
    let released = {
        let mut guard = governor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        let ticket = guard.admit_queued_ticket(ticket_id, now);
        if ticket.is_some() {
            guard.grant_override(now);
        }
        ticket
    };
    match released {
        Some(ticket) => {
            notify_launch_admitted(ticket.clone());
            Ok(ticket)
        }
        None => Err("That queued launch was already admitted or cancelled.".to_string()),
    }
}

/// A person's "Admit anyway": launches pass for [`OVERRIDE_WINDOW`]. Only the
/// Tauri command behind a native confirmation calls this; there is no agent
/// path to it.
pub fn grant_override() -> Result<(), String> {
    let Some(governor) = APP_GOVERNOR.get() else {
        return Err("the load governor is not running in this process".to_string());
    };
    governor
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .grant_override(Instant::now());
    Ok(())
}

/// A person's "Admit anyway": after a native Yes/No naming what is binding
/// (`confirm` is `desktop::confirm::native` in production, which webview
/// script cannot click), launches pass for [`OVERRIDE_WINDOW`]. Nothing
/// refusing means nothing to override; a No, or a host that cannot draw the
/// dialog, changes nothing.
pub fn admit_anyway(confirm: &dyn Fn(&str, &str) -> bool) -> Result<String, String> {
    let verdict = report().verdict;
    let sessions = if verdict.reason.recorded() {
        read_sessions()
    } else {
        SessionReading::Count(0)
    };
    let session_refusal = match session_stance(
        &sessions,
        &crate::tool_config::host_load_sessions(),
        &verdict,
    ) {
        SessionStance::Refuse(message) => Some(message),
        _ => None,
    };
    if verdict.admit && session_refusal.is_none() {
        return Ok("Nothing is refusing agent launches right now.".to_string());
    }
    let mut because = Vec::new();
    if !verdict.admit {
        because.push(format!(
            "{} (launches are admitted for the next {} seconds)",
            verdict.message,
            OVERRIDE_WINDOW.as_secs()
        ));
    }
    if let Some(message) = &session_refusal {
        because.push(format!("{message} (one launch is admitted)"));
    }
    let question = format!(
        "Waylode is refusing agent launches because {}.\n\nAdmit anyway? An agent started now adds to the load the machine is already struggling with.",
        because.join(", and because ")
    );
    if !confirm(
        "Admit agent launches while the machine is overloaded?",
        &question,
    ) {
        return Err("Not admitted: launches stay refused while the pressure lasts.".to_string());
    }
    let mut admitted = Vec::new();
    let mut released_ticket = None;
    if !verdict.admit {
        grant_override()?;
        if let Some(governor) = APP_GOVERNOR.get() {
            released_ticket = governor
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .admit_next_queued(Instant::now());
        }
        admitted.push(format!(
            "Agent launches are admitted for the next {} seconds.",
            OVERRIDE_WINDOW.as_secs()
        ));
    }
    if session_refusal.is_some() {
        grant_session_override()?;
        admitted.push("The next agent launch is admitted over the session cap.".to_string());
    }
    if let Some(ticket) = released_ticket {
        let label = ticket.label.clone();
        notify_launch_admitted(ticket);
        admitted.push(format!("Admitted queued launch \"{label}\"."));
    }
    Ok(admitted.join(" "))
}

/// Admits or refuses one step of an agent launch in `repo_path`.
///
/// Fails open: a sensor that cannot be read, a platform that is not governed
/// and a switched-off governor all admit. It refuses only when severe
/// pressure binds and a person has not said otherwise. Every decision that
/// is not "ungoverned" is recorded in the ledger.
pub fn admit(site: Site, repo_path: &str) -> Result<Admitted, Refused> {
    let report = report();
    // A process the governor does not govern, or a switched-off governor, does
    // not count sessions either.
    let reading = if report.verdict.reason.recorded() {
        read_sessions()
    } else {
        SessionReading::Count(0)
    };
    let decision = admit_with_sessions(
        site,
        repo_path,
        &report,
        &reading,
        &crate::tool_config::host_load_sessions(),
        &mut take_session_override,
    );
    record(site, repo_path, &report, &decision, &reading);
    if let Ok(Admitted {
        warning: Some(warning),
        ..
    }) = &decision
    {
        log::warn!(target: "host_load", "launch step {} admitted with a warning: {warning}", site.name());
    }
    decision
}

/// [`admit`]'s decision, over a report: pure, so it is tested without a
/// sampler or a ledger.
pub fn admit_on(site: Site, report: &GovernorReport) -> Result<Admitted, Refused> {
    let verdict = &report.verdict;
    if verdict.admit {
        return Ok(Admitted {
            warning: (!verdict.warnings.is_empty()).then(|| verdict.warnings.join("; ")),
            overridden: false,
        });
    }
    if report.override_remaining_s.is_some() {
        return Ok(Admitted {
            warning: Some(format!("admitted over {}", verdict.message)),
            overridden: true,
        });
    }
    Err(Refused {
        site,
        verdict: verdict.clone(),
    })
}

/// [`admit_on`] plus the session cap: pressure decides first (an override of
/// pressure does not lift the cap, and a person's session override is not spent
/// on a launch pressure refuses), then the live session count. A count that
/// could not be read admits and says so. Pure over its inputs; `take_override`
/// is the person's one-launch override for `repo_path`.
pub fn admit_with_sessions(
    site: Site,
    repo_path: &str,
    report: &GovernorReport,
    reading: &SessionReading,
    caps: &crate::tool_config::HostLoadSessions,
    take_override: &mut dyn FnMut(Site, &str) -> bool,
) -> Result<Admitted, Refused> {
    let admitted = admit_on(site, report)?;
    if !report.verdict.reason.recorded() {
        return Ok(admitted);
    }
    match session_stance(reading, caps, &report.verdict) {
        SessionStance::Fine => Ok(admitted),
        SessionStance::Warn(note) | SessionStance::Unknown(note) => Ok(Admitted {
            warning: join_warning(admitted.warning, note),
            overridden: admitted.overridden,
        }),
        SessionStance::Refuse(message) => {
            if take_override(site, repo_path) {
                Ok(Admitted {
                    warning: join_warning(
                        admitted.warning,
                        format!("admitted over the session cap by a person's one-launch override: {message}"),
                    ),
                    overridden: true,
                })
            } else {
                let mut verdict = report.verdict.clone();
                verdict.admit = false;
                verdict.reason = Reason::SessionCap;
                verdict.message = message;
                Err(Refused { site, verdict })
            }
        }
    }
}

/// The app governor's [`Governor::take_session_override`]. No governor in this
/// process means no override.
fn take_session_override(site: Site, repo: &str) -> bool {
    APP_GOVERNOR.get().is_some_and(|governor| {
        governor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_session_override(site, repo, Instant::now())
    })
}

/// A person's "Admit anyway" for the session cap: the next launch passes. Only
/// [`admit_anyway`], behind a native confirmation, calls this.
pub fn grant_session_override() -> Result<(), String> {
    let Some(governor) = APP_GOVERNOR.get() else {
        return Err("the load governor is not running in this process".to_string());
    };
    governor
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .grant_session_override(Instant::now());
    Ok(())
}

fn record(
    site: Site,
    repo_path: &str,
    report: &GovernorReport,
    decision: &Result<Admitted, Refused>,
    sessions: &SessionReading,
) {
    let verdict = match decision {
        Err(refused) => &refused.verdict,
        Ok(_) => &report.verdict,
    };
    if !report.verdict.reason.recorded() {
        return;
    }
    let (action, outcome) = match decision {
        Err(_) => ("host_load.refuse", crate::ledger::Outcome::Blocked),
        Ok(admitted) if admitted.overridden => {
            ("host_load.override_admit", crate::ledger::Outcome::Ok)
        }
        Ok(_) if verdict.reason == Reason::SensorUnavailable => {
            ("host_load.sensor_unavailable", crate::ledger::Outcome::Ok)
        }
        Ok(_) => ("host_load.admit", crate::ledger::Outcome::Ok),
    };
    let detail = serde_json::json!({
        "site": site.name(),
        "reason": verdict.reason,
        "binding": verdict.binding,
        "sensor": verdict.sensor,
        "age_ms": verdict.age_ms,
        "message": verdict.message,
        "warnings": verdict.warnings,
        "sessions": match sessions {
            SessionReading::Count(count) => serde_json::json!(count),
            SessionReading::Unreadable(why) => serde_json::json!({ "unreadable": why }),
        },
    });
    write_ledger(repo_path, action, site.name(), outcome, detail);
}

fn write_ledger(
    repo_path: &str,
    action: &'static str,
    object: &str,
    outcome: crate::ledger::Outcome,
    detail: serde_json::Value,
) {
    let draft = crate::ledger::Draft {
        repo_path: repo_path.to_string(),
        actor_kind: Some(crate::ledger::ActorKind::System),
        action: action.to_string(),
        object: Some(object.to_string()),
        outcome: Some(outcome),
        detail_json: Some(detail.to_string()),
        ..crate::ledger::Draft::default()
    };
    // On the launch path, so never waited on: the ledger has a busy timeout
    // and a launch must not queue behind it.
    #[cfg(test)]
    {
        let _ = crate::ledger::record(draft);
    }
    #[cfg(not(test))]
    if let Err(error) =
        crate::supervisor::spawn_once("host-load-ledger", "host-load ledger record", move || {
            let _ = crate::ledger::record(draft);
        })
    {
        log::warn!(target: "host_load", "{action} was not recorded: {error}");
    }
}

#[cfg(test)]
mod adv2;
#[cfg(test)]
mod exec_latency_tests;
#[cfg(test)]
mod fill_tests;
#[cfg(test)]
mod launch_queue_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod threshold_tests;
