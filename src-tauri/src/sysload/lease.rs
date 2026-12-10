//! Build leases (load-governor card 1d): how many heavy builds run at once on
//! this Mac, who holds the slots, and who waits.
//!
//! # Why a lease and not a lock a shell script holds
//!
//! On 2026-10-17 four to seven release builds from separate agent worktrees
//! starved the window server, and on 2026-11-14 sixteen runs queued for two
//! slots of a shell shim while the host was healthy. The shim cannot see what
//! GitPulse sees: which session a build belongs to, the governor's verdict, or
//! who is waiting. This module is the one owner of that state, and
//! [`crate::hooks::lease_wrapper`] is the program a build goes through.
//!
//! # State, all under `<config>/GitPulse/leases/`
//!
//! * `slot-1` .. `slot-16` are lock files. A holder takes a POSIX record lock
//!   (`fcntl(F_SETLK)`) on its slot and then `exec`s the build, so the lock is
//!   owned by the build's own process: a record lock is **not inherited by a
//!   child**, so a daemon a build leaves behind (a compile server, a watcher)
//!   cannot keep the slot after the build has exited, and the kernel drops the
//!   lock when the process dies, crashes included. `F_GETLK` names the holder.
//! * `slot-N.json` is display only (written tmp + rename): who holds the slot,
//!   for which session, since when. **A record without a lock is never a
//!   holder**, and a lock without a record is a holder with no name.
//! * `queue/<mono_ns>-<pid>.json` is a waiter's ticket, locked by the waiter.
//!   A ticket nobody locks is dead and is deleted by any reader.
//!
//! # The one trap in POSIX record locks
//!
//! A process loses **every** lock it holds on a file when it closes **any**
//! descriptor for that file. So a process that holds a slot (or a ticket) must
//! never open that file again, and [`Own`] is how every reader here is told
//! which slot and ticket to leave alone. A second descriptor opened and closed
//! by the holder itself would silently free its own slot. For the same reason
//! a lock held by the calling process is invisible to its own `F_GETLK`, and a
//! test that needs a slot held starts another process to hold it.
//!
//! # Order
//!
//! A waiter's rank is `(priority, slots its session already holds, enqueue
//! time, pid)`: someone in a GitPulse terminal before a background task run
//! before an observed session, a session that holds none before one that holds
//! one, and then first come first served. A waiter takes a free slot only when
//! its rank is below the number of free slots, so the order is the order of
//! service even when two slots free at once.
//!
//! # How many slots
//!
//! The setting, lowered by the governor's published verdict ([`capacity`]):
//! half under an elevated tier (at least one), none under a severe tier or a
//! verdict that does not admit launches. With no readable verdict the setting
//! applies and [`LeaseCapacity::note`] says why it was not lowered: a reading that
//! could not be taken is never presented as a healthy one.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{PublishedVerdict, Tier};

/// The directory under the per-user config directory.
pub const DIR_NAME: &str = "leases";

/// The sub-directory of waiters' tickets.
pub const QUEUE_DIR: &str = "queue";

/// The sub-directory under `<config>/leases/` for the dedicated agent launch pool.
pub const LAUNCH_DIR: &str = "launch";

/// Cross-process human override signal file under `<config>/leases/`, written
/// only after native dialog confirmation in [`super::admit_anyway`].
pub const OVERRIDE_FILE: &str = "override.json";

/// Default concurrent agent launch slots on a healthy host.
pub const DEFAULT_LAUNCH_SLOTS: u32 = DEFAULT_SLOTS;

/// Which resource pool a lease slot or queue ticket belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pool {
    /// Heavy build commands (`cargo`, `go`, etc.) in `<config>/leases/`.
    #[default]
    Build,
    /// Agent launches (TaskHandoff, orchestrated children, CLI/MCP callers) in
    /// `<config>/leases/launch/`.
    Launch,
}

/// How many slot files exist. More than [`MAX_SLOTS`], so a build that waited
/// too long (an overflow) still has a file to hold.
pub const SLOT_FILES: usize = 16;
/// The one lock file a build that waited past `wait_max` may start under,
/// beside the numbered slots rather than among them.
pub const OVERFLOW_SLOT: &str = "overflow-1";

/// The most slots the setting may ask for.
pub const MAX_SLOTS: u32 = 8;

/// Slots when nothing is set: what the owner's shell shim allows on a healthy
/// machine.
pub const DEFAULT_SLOTS: u32 = 4;

/// Seconds a build waits before it starts without a slot, when the verdict
/// does not refuse.
pub const DEFAULT_WAIT_MAX_S: u64 = 1_800;

/// Seconds a build waits while the verdict refuses, before it gives up.
pub const DEFAULT_WAIT_HARD_S: u64 = 14_400;

/// The most tickets one read looks at; the rest are not counted as dead.
pub const MAX_QUEUE_SCAN: usize = 256;

/// The largest record a reader accepts.
pub const RECORD_MAX_BYTES: usize = 8 * 1024;

/// The longest working directory kept in a record.
const CWD_CHARS: usize = 400;

/// Who a build is for, most urgent first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    /// A session in a GitPulse terminal tab: a person is watching it.
    Terminal,
    /// A task run GitPulse launched.
    Run,
    /// A session GitPulse only observes.
    Observed,
}

/// What a slot or a ticket says about its build. Display only: nothing here
/// decides whether a slot is held.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseRecord {
    pub pid: i32,
    pub start_us: u64,
    /// The session the build belongs to: `terminal:<id>`, `run:<id>`,
    /// `agent:<pid>-<start>` or `process:<pid>-<start>`.
    pub session_key: String,
    pub priority: Priority,
    pub terminal_session: Option<String>,
    pub run_id: Option<String>,
    pub cwd: String,
    /// `cargo build`, never the whole command line.
    pub label: String,
    pub enqueued_mono_ns: u64,
    pub granted_mono_ns: Option<u64>,
    pub tier_at_grant: Option<Tier>,
    /// Why no verdict was read at grant, when none was.
    pub verdict_unavailable_reason: Option<String>,
    /// Started without a slot after waiting too long.
    pub overflow: bool,
    /// Which resource pool this record belongs to (`build` or `launch`).
    #[serde(default)]
    pub pool: Pool,
    /// Human-readable launch source (e.g. `Task handoff · Claude Code`), when set.
    #[serde(default)]
    pub source: Option<String>,
}

impl LeaseRecord {
    /// This record with its free text cut to what a reader will show.
    pub fn bounded(mut self) -> Self {
        self.cwd = self.cwd.chars().take(CWD_CHARS).collect();
        self.label = self.label.chars().take(64).collect();
        self.session_key = self.session_key.chars().take(160).collect();
        self.source = self
            .source
            .map(|s| s.chars().take(128).collect::<String>())
            .filter(|s| !s.is_empty());
        self
    }
}

/// A slot some process holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LeaseHolder {
    pub slot: usize,
    pub pid: i32,
    /// `None` is a lock with no record, or a record another process wrote.
    pub record: Option<LeaseRecord>,
}

/// A live ticket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LeaseWaiter {
    pub name: String,
    pub record: LeaseRecord,
}

/// The holders and the live queue at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Board {
    pub holders: Vec<LeaseHolder>,
    /// In service order.
    pub waiters: Vec<LeaseWaiter>,
    /// Slot files and tickets that could not be read: counted, never read as
    /// "free".
    pub unreadable: Vec<String>,
    /// The slot numbers among them. A slot nobody can read may be held, so it
    /// counts against the capacity and is never offered as free.
    pub unreadable_slots: Vec<usize>,
    /// The build holding the single overflow slot, when there is one. Not in
    /// `holders` and never counted by `occupied()`: it runs beyond the
    /// capacity, which is the point of showing it.
    pub overflow: Option<LeaseHolder>,
}

impl Board {
    /// Slots in use: the ones with a holder and the ones that could not be
    /// read.
    pub fn occupied(&self) -> usize {
        self.holders.len() + self.unreadable_slots.len()
    }
}

/// What the governor's verdict is, as far as this module is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Load {
    Verdict(PublishedVerdict),
    /// No verdict could be read, and why.
    Unknown(String),
}

/// How many builds may run now, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LeaseCapacity {
    pub configured: u32,
    pub slots: u32,
    /// The verdict forbids a new grant: a waiter must not start without a
    /// slot either.
    pub refuses: bool,
    pub tier: Option<Tier>,
    /// What lowered the count, or why it was not lowered when it could not be.
    pub note: Option<String>,
}

/// The slots the setting asks for, lowered by what the governor published.
pub fn capacity(configured: u32, load: &Load) -> LeaseCapacity {
    let configured = configured.clamp(1, MAX_SLOTS);
    match load {
        Load::Unknown(why) => LeaseCapacity {
            configured,
            slots: configured,
            refuses: false,
            tier: None,
            note: Some(format!("slots not lowered for load: {why}")),
        },
        Load::Verdict(verdict) if !verdict.admit || verdict.tier >= Tier::Severe => LeaseCapacity {
            configured,
            slots: 0,
            refuses: true,
            tier: Some(verdict.tier),
            note: Some(if verdict.admit {
                "no new builds while the host load is severe".to_string()
            } else {
                "no new builds while the governor is not admitting launches".to_string()
            }),
        },
        Load::Verdict(verdict) if verdict.tier >= Tier::Elevated => {
            let slots = (configured / 2).max(1);
            LeaseCapacity {
                configured,
                slots,
                refuses: false,
                tier: Some(verdict.tier),
                note: (slots < configured)
                    .then(|| format!("halved from {configured} while the host load is elevated")),
            }
        }
        Load::Verdict(verdict) => LeaseCapacity {
            configured,
            slots: configured,
            refuses: false,
            tier: Some(verdict.tier),
            note: None,
        },
    }
}

/// Launch slot capacity derived from the governor's [`PublishedVerdict`] and
/// [`crate::tool_config::HostLoadSessions`].
///
/// Unlike build slots, launch capacity also enforces the live session cap
/// (`refuse_at` under `Clear`, `elevated_refuse_above` under `Elevated`). A
/// human-confirmed `admit_anyway` override lifts refusal for the override window.
pub fn launch_capacity(
    configured: u32,
    sessions: &crate::tool_config::HostLoadSessions,
    active_sessions: Option<u32>,
    load: &Load,
    override_active: bool,
) -> LeaseCapacity {
    let configured = configured.clamp(1, MAX_SLOTS);
    if override_active {
        let tier = match load {
            Load::Verdict(v) => Some(v.tier),
            Load::Unknown(_) => None,
        };
        return LeaseCapacity {
            configured,
            slots: 1,
            refuses: false,
            tier,
            note: Some("admitted by human override".to_string()),
        };
    }
    match load {
        Load::Unknown(why) => LeaseCapacity {
            configured,
            slots: configured,
            refuses: false,
            tier: None,
            note: Some(format!("launch slots not lowered for load: {why}")),
        },
        Load::Verdict(verdict) if !verdict.admit || verdict.tier >= Tier::Severe => LeaseCapacity {
            configured,
            slots: 0,
            refuses: true,
            tier: Some(verdict.tier),
            note: Some(if verdict.admit {
                "no new agent launches while the host load is severe".to_string()
            } else {
                "no new agent launches while the governor is not admitting launches".to_string()
            }),
        },
        Load::Verdict(verdict) if verdict.tier >= Tier::Elevated => {
            if let Some(active) = active_sessions {
                if active > sessions.elevated_refuse_above {
                    return LeaseCapacity {
                        configured,
                        slots: 0,
                        refuses: true,
                        tier: Some(verdict.tier),
                        note: Some(format!(
                            "session cap reached under elevated load ({active} > {})",
                            sessions.elevated_refuse_above
                        )),
                    };
                }
            }
            let headroom = active_sessions.map_or(configured, |active| {
                sessions.elevated_refuse_above.saturating_sub(active).max(1)
            });
            let slots = (configured / 2).max(1).min(headroom);
            LeaseCapacity {
                configured,
                slots,
                refuses: false,
                tier: Some(verdict.tier),
                note: (slots < configured)
                    .then(|| format!("lowered from {configured} while the host load is elevated")),
            }
        }
        Load::Verdict(verdict) => {
            if let Some(active) = active_sessions {
                if active >= sessions.refuse_at {
                    return LeaseCapacity {
                        configured,
                        slots: 0,
                        refuses: true,
                        tier: Some(verdict.tier),
                        note: Some(format!(
                            "session cap reached ({active} of {})",
                            sessions.refuse_at
                        )),
                    };
                }
            }
            let headroom = active_sessions.map_or(configured, |active| {
                sessions.refuse_at.saturating_sub(active)
            });
            let slots = configured.min(headroom);
            LeaseCapacity {
                configured,
                slots,
                refuses: slots == 0,
                tier: Some(verdict.tier),
                note: (slots < configured).then(|| {
                    format!(
                        "capped by remaining session headroom ({headroom} before {})",
                        sessions.refuse_at
                    )
                }),
            }
        }
    }
}

/// Whether the waiter at `rank` (0 is next) may take a slot while `held` are
/// held: only a waiter ahead of the number of free slots may, so two slots
/// freeing at once serve the first two waiters and nobody else.
pub fn may_take(rank: usize, held: usize, capacity: &LeaseCapacity) -> bool {
    let free = (capacity.slots as usize).saturating_sub(held);
    rank < free
}

/// Sorts `waiters` into service order: priority, then how many slots the
/// waiter's session already holds (fewest first), then enqueue time, then pid.
pub fn order(waiters: &mut [LeaseWaiter], holders: &[LeaseHolder]) {
    let held_by = |session: &str| {
        holders
            .iter()
            .filter(|h| h.record.as_ref().is_some_and(|r| r.session_key == session))
            .count()
    };
    waiters.sort_by_cached_key(|w| {
        (
            w.record.priority,
            held_by(&w.record.session_key),
            w.record.enqueued_mono_ns,
            w.record.pid,
        )
    });
}

/// How a session is named and how urgent it is, from what a build's
/// environment says. `ancestor` is the nearest agent process above the build,
/// which the caller looked up only when the environment named nothing.
pub fn session_of(
    terminal_session: Option<&str>,
    run_id: Option<&str>,
    ancestor: Option<(i32, u64)>,
    parent: (i32, u64),
) -> (String, Priority) {
    let plain =
        |s: &&str| !s.is_empty() && s.len() <= 128 && s.chars().all(|c| c.is_ascii_graphic());
    // A task run is a run even when it runs in a PTY of its own: only a
    // person's terminal has a terminal session id and no run id.
    if let Some(id) = run_id.filter(plain) {
        return (format!("run:{id}"), Priority::Run);
    }
    if let Some(id) = terminal_session.filter(plain) {
        return (format!("terminal:{id}"), Priority::Terminal);
    }
    match ancestor {
        Some((pid, start)) => (format!("agent:{pid}-{start}"), Priority::Observed),
        None => (
            format!("process:{}-{}", parent.0, parent.1),
            Priority::Observed,
        ),
    }
}

/// Everything Health shows about build leases, in one read. A field that
/// could not be read carries why; none of them is ever a zero standing in for
/// "unknown".
#[derive(Debug, Clone, Serialize)]
pub struct LeaseStatus {
    /// Leases are switched on in Settings.
    pub on: bool,
    /// The setting, before the governor lowers it.
    pub configured: u32,
    /// How many may run now, and why that many.
    pub capacity: LeaseCapacity,
    pub holders: Vec<LeaseHolder>,
    /// The build running on the single overflow slot, beyond the capacity.
    pub overflow: Option<LeaseHolder>,
    /// In service order.
    pub queue: Vec<LeaseWaiter>,
    /// Slot files and tickets that could not be read.
    pub unreadable: Vec<String>,
    /// Why the lease directory could not be used at all.
    pub error: Option<String>,
    /// Why the `cargo` and `go` links an agent's PATH starts with are not in
    /// place, or `None` when they are.
    pub links_missing: Option<String>,
    /// Builds that ran unleased in the last 15 minutes, counted from markers.
    pub misses: Option<u32>,
    /// The marker directory held more entries than one read looks at, so
    /// `misses` is a floor.
    pub misses_truncated: bool,
    pub misses_error: Option<String>,
    /// Heavy builds running that hold no slot (and have no holder above them):
    /// something that never went through the wrapper.
    pub unleased_running: Option<u32>,
    pub unleased_error: Option<String>,
    /// The monotonic clock the records are dated on, to age them.
    pub now_mono_ns: u64,
    /// Configured agent launch slot count before load/session lowering.
    pub launch_configured: u32,
    /// How many agent launches may proceed now, and why.
    pub launch_capacity: LeaseCapacity,
    /// Active agent launch slot holders.
    pub launch_holders: Vec<LeaseHolder>,
    /// Queued agent launch waiters in service order (`Terminal` > `Run` > `Observed`).
    pub launch_queue: Vec<LeaseWaiter>,
    /// Launch slot files and tickets that could not be read.
    pub launch_unreadable: Vec<String>,
    /// Why the launch lease directory could not be used at all.
    pub launch_error: Option<String>,
}

/// Counts the leased builds among `rows` (`pid`, `ppid`, whether its argv is a
/// leased build) that hold no slot, are not a wrapper waiting for one, and are
/// not the child of another counted build. `covered` holds the pids of slot
/// holders and of waiting wrappers; a descendant of one is covered too. A
/// proxy that starts the real tool as a child (rustup's `cargo`) is one build.
pub fn count_unleased(rows: &[(i32, i32, bool)], covered: &std::collections::HashSet<i32>) -> u32 {
    let parent: std::collections::HashMap<i32, i32> =
        rows.iter().map(|&(pid, ppid, _)| (pid, ppid)).collect();
    let leased: std::collections::HashSet<i32> = rows
        .iter()
        .filter(|(_, _, leased)| *leased)
        .map(|&(pid, _, _)| pid)
        .collect();
    let mut count = 0;
    for &pid in &leased {
        let mut at = pid;
        let mut skip = false;
        for step in 0..32 {
            if covered.contains(&at) || (step > 0 && leased.contains(&at)) {
                skip = true;
                break;
            }
            match parent.get(&at) {
                Some(next) if *next > 1 && *next != at => at = *next,
                _ => break,
            }
        }
        if !skip {
            count += 1;
        }
    }
    count
}

/// Counts heavy builds in the process table that hold no slot. `Err` when the
/// table could not be read.
#[cfg(unix)]
pub fn unleased_running(holders: &[LeaseHolder], waiters: &[LeaseWaiter]) -> Result<u32, String> {
    let table = super::procscan::signal_table()?;
    let covered: std::collections::HashSet<i32> = holders
        .iter()
        .map(|h| h.pid)
        .chain(waiters.iter().map(|w| w.record.pid))
        .collect();
    let rows: Vec<(i32, i32, bool)> = table
        .rows
        .iter()
        .map(|row| {
            let leased = row.real_uid() == table.me_uid
                && row.argv.as_ref().is_some_and(|argv| {
                    argv.split_first()
                        .is_some_and(|(program, args)| crate::hooks::build_is_leased(program, args))
                });
            (row.pid, row.ppid, leased)
        })
        .collect();
    Ok(count_unleased(&rows, &covered))
}

#[cfg(not(unix))]
pub fn unleased_running(_holders: &[LeaseHolder], _waiters: &[LeaseWaiter]) -> Result<u32, String> {
    Err("build leases are not supported on this platform".into())
}

/// The lease state for Health: the setting, the governor's verdict, the board.
/// `scan_processes` false skips the process-table read behind
/// `unleased_running`.
pub fn status(
    config_dir: Option<&Path>,
    settings: &crate::tool_config::HostLoadLeases,
    load: &Load,
    misses: Result<(usize, bool), String>,
    scan_processes: bool,
) -> LeaseStatus {
    status_with_sessions(
        config_dir,
        settings,
        &crate::tool_config::HostLoadSessions::default(),
        None,
        false,
        load,
        misses,
        scan_processes,
    )
}

/// The unified lease state for Health across both the `build` and `launch` pools.
#[allow(clippy::too_many_arguments)]
pub fn status_with_sessions(
    config_dir: Option<&Path>,
    settings: &crate::tool_config::HostLoadLeases,
    sessions: &crate::tool_config::HostLoadSessions,
    active_sessions: Option<u32>,
    override_active: bool,
    load: &Load,
    misses: Result<(usize, bool), String>,
    scan_processes: bool,
) -> LeaseStatus {
    let now_clock = super::Clock::now();
    let effective_override = override_active
        || config_dir.is_some_and(|cfg| override_active_on_disk(cfg, now_clock.wall_ms));
    let capacity = capacity(settings.slots, load);
    let launch_cap = launch_capacity(
        DEFAULT_LAUNCH_SLOTS,
        sessions,
        active_sessions,
        load,
        effective_override,
    );
    let mut out = LeaseStatus {
        on: settings.mode == crate::tool_config::LeaseMode::On,
        configured: settings.slots,
        capacity,
        holders: Vec::new(),
        overflow: None,
        queue: Vec::new(),
        unreadable: Vec::new(),
        error: None,
        links_missing: None,
        misses: None,
        misses_truncated: false,
        misses_error: None,
        unleased_running: None,
        unleased_error: None,
        now_mono_ns: now_clock.mono_ns,
        launch_configured: DEFAULT_LAUNCH_SLOTS,
        launch_capacity: launch_cap,
        launch_holders: Vec::new(),
        launch_queue: Vec::new(),
        launch_unreadable: Vec::new(),
        launch_error: None,
    };
    match misses {
        Ok((n, truncated)) => {
            out.misses = Some(u32::try_from(n).unwrap_or(u32::MAX));
            out.misses_truncated = truncated;
        }
        Err(why) => out.misses_error = Some(why),
    }
    let Some(config) = config_dir else {
        out.error = Some("there is no per-user config directory (HOME unset)".into());
        out.launch_error = out.error.clone();
        return out;
    };
    let bin = bin_dir(config);
    let hook = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("gitpulse-hook")));
    out.links_missing = links_problem(&bin, hook.as_deref());
    #[cfg(unix)]
    {
        match Dir::open(&lease_dir(config)) {
            Ok(dir) => {
                let board = dir.board(&Own::default());
                out.holders = board.holders;
                out.overflow = board.overflow;
                out.queue = board.waiters;
                out.unreadable = board.unreadable;
            }
            Err(why) => out.error = Some(why),
        }
        match Dir::open_pool(&lease_dir(config), Pool::Launch) {
            Ok(dir) => {
                let board = dir.board(&Own::default());
                out.launch_holders = board.holders;
                out.launch_queue = board.waiters;
                out.launch_unreadable = board.unreadable;
            }
            Err(why) => out.launch_error = Some(why),
        }
    }
    #[cfg(not(unix))]
    {
        out.error = Some("build leases are not supported on this platform".into());
        out.launch_error = out.error.clone();
    }
    if scan_processes {
        match unleased_running(&out.holders, &out.queue) {
            Ok(n) => out.unleased_running = Some(n),
            Err(why) => out.unleased_error = Some(why),
        }
    } else {
        // The process table is the costly part of a read. A caller that asked
        // for the queue alone is told this was not read, not that it was zero.
        out.unleased_error = Some("not read: this was a queue-only read".into());
    }
    out
}

/// `<config>/leases`.
pub fn lease_dir(config_dir: &Path) -> PathBuf {
    config_dir.join(DIR_NAME)
}

/// Pool directory under `<config>/leases/`: the root for [`Pool::Build`] and
/// `<config>/leases/launch` for [`Pool::Launch`].
pub fn pool_dir(config_dir: &Path, pool: Pool) -> PathBuf {
    match pool {
        Pool::Build => lease_dir(config_dir),
        Pool::Launch => lease_dir(config_dir).join(LAUNCH_DIR),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OverrideSignal {
    expires_wall_ms: u64,
}

/// Publishes a cross-process override signal file under `<config>/leases/override.json`
/// and wakes any in-process launch waiters. Called only after human confirmation
/// in [`super::admit_anyway`].
pub fn publish_override_signal(config_dir: &Path, expires_wall_ms: u64) {
    let dir = lease_dir(config_dir);
    if std::fs::create_dir_all(&dir).is_ok() {
        let body = serde_json::to_vec(&OverrideSignal { expires_wall_ms });
        if let Ok(bytes) = body {
            let tmp = dir.join(format!("{OVERRIDE_FILE}.{}.tmp", std::process::id()));
            let target = dir.join(OVERRIDE_FILE);
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &target);
            }
        }
    }
    #[cfg(unix)]
    unix::wake_waiters();
}

/// Whether a human-confirmed override signal is still active on disk at `now_wall_ms`.
pub fn override_active_on_disk(config_dir: &Path, now_wall_ms: u64) -> bool {
    let path = lease_dir(config_dir).join(OVERRIDE_FILE);
    let Ok(bytes) = std::fs::read(&path) else {
        return false;
    };
    serde_json::from_slice::<OverrideSignal>(&bytes)
        .map(|sig| sig.expires_wall_ms > now_wall_ms)
        .unwrap_or(false)
}

/// `<config>/lease-bin`: the folder of `cargo` and `go` links an agent's PATH
/// starts with.
pub fn bin_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("lease-bin")
}

#[cfg(unix)]
fn slot_name(slot: usize) -> String {
    format!("slot-{slot}")
}

#[cfg(unix)]
fn parse_record(bytes: &[u8]) -> Option<LeaseRecord> {
    if bytes.len() > RECORD_MAX_BYTES {
        return None;
    }
    serde_json::from_slice::<LeaseRecord>(bytes)
        .ok()
        .map(LeaseRecord::bounded)
}

/// The programs the app links into [`bin_dir`].
pub const LINKED_PROGRAMS: [&str; 2] = ["cargo", "go"];

/// How long `gitpulse-hook --version` may take before the binary is taken as
/// unverified. It answers from a constant, so this is only ever spent on a
/// binary that is not the one it claims to be, or a machine too loaded to
/// start it, and it has to fit inside the session-start hook's budget.
const HOOK_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether `gitpulse-hook --version` output names `lease` among what the
/// binary serves (`hooks::identity`, `hooks::BINARY_MODES`). `Err` says what it
/// printed instead.
pub fn identity_serves_lease(stdout: &str) -> Result<(), String> {
    let mut lines = stdout.lines().map(str::trim);
    let first = lines.next().unwrap_or("");
    if !first.starts_with("waylode-hook ") && !first.starts_with("gitpulse-hook ") {
        let shown: String = first.chars().take(80).collect();
        return Err(if shown.is_empty() {
            "it printed no identity for --version (a waylode-hook older than its --version flag answers any argument it does not know by exiting 0 and doing nothing)".into()
        } else {
            format!("its --version answer is not a waylode-hook identity: {shown:?}")
        });
    }
    let served = lines
        .find_map(|line| line.strip_prefix("subcommands:"))
        .map(|list| list.split(',').map(str::trim).any(|name| name == "lease"));
    match served {
        Some(true) => Ok(()),
        Some(false) => Err(format!(
            "{first} does not serve lease mode: it predates build leases, and run as cargo or go it would do nothing and exit 0"
        )),
        None => Err(format!(
            "{first} lists no subcommands, so it predates build leases: run as cargo or go it would do nothing and exit 0"
        )),
    }
}

/// What asking a binary whether it is a lease wrapper found.
enum HookAnswer {
    /// It answered, and the answer is final for this file.
    Known(Result<(), String>),
    /// It could not be asked (no spawn, a timeout, a crash): ask again later.
    Unknown(String),
}

fn ask_hook(target: &Path) -> HookAnswer {
    let Some(program) = target.to_str() else {
        return HookAnswer::Known(Err(format!(
            "{} is not a UTF-8 path, so it cannot be run to ask what it is",
            target.display()
        )));
    };
    match crate::engine::process::capture_command(
        program,
        &["--version"],
        None,
        HOOK_PROBE_TIMEOUT,
        &[],
    ) {
        Err(error) => HookAnswer::Unknown(format!(
            "could not ask {} what it is: {}",
            target.display(),
            error.message()
        )),
        Ok(out) if !out.success => HookAnswer::Unknown(format!(
            "{} --version exited {}",
            target.display(),
            out.status_code
        )),
        Ok(out) => HookAnswer::Known(identity_serves_lease(&out.stdout_text())),
    }
}

/// What asking whether a binary is a build-lease wrapper found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookCheck {
    /// It answered `--version` as a lease wrapper.
    Serves,
    /// It is not one, for certain: it answered without `lease`, or it is not
    /// there to run.
    NotAWrapper(String),
    /// It could not be asked: a spawn refused or deferred under load, a
    /// timeout, a crash. Not a pass, and not grounds to take a link away.
    Unverified(String),
}

/// Whether the binary at `target` is a build-lease wrapper: it is run with
/// `--version`, and only an answer naming `lease` passes. A `cargo` link to
/// anything else is the worst outcome there is: an older `gitpulse-hook` takes
/// `cargo build` for a hook subcommand it does not know and exits 0, so the
/// build "passes" without having run.
///
/// A final answer is remembered per file (device, inode, size, mtime), so the
/// app's Health read and each terminal launch ask once per binary. A probe that
/// could not run is never remembered and never a pass.
pub fn hook_serves_lease(target: &Path) -> Result<(), String> {
    match check_hook(target) {
        HookCheck::Serves => Ok(()),
        HookCheck::NotAWrapper(why) | HookCheck::Unverified(why) => Err(why),
    }
}

/// [`hook_serves_lease`], keeping "is not one" apart from "could not be asked".
pub fn check_hook(target: &Path) -> HookCheck {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    type Key = (PathBuf, u64, u64, u64, i128);
    static KNOWN: OnceLock<Mutex<HashMap<Key, Result<(), String>>>> = OnceLock::new();
    let meta = match std::fs::metadata(target) {
        Ok(meta) => meta,
        Err(e) => return HookCheck::NotAWrapper(format!("cannot read {}: {e}", target.display())),
    };
    let key: Key = {
        #[cfg(unix)]
        let (dev, ino) = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        #[cfg(not(unix))]
        let (dev, ino) = (0, 0);
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(-1, |d| d.as_nanos() as i128);
        (target.to_path_buf(), dev, ino, meta.len(), mtime)
    };
    let known = KNOWN.get_or_init(|| Mutex::new(HashMap::new()));
    let as_check = |answer: &Result<(), String>| match answer {
        Ok(()) => HookCheck::Serves,
        Err(why) => HookCheck::NotAWrapper(why.clone()),
    };
    if let Some(answer) = known
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
    {
        return as_check(answer);
    }
    match ask_hook(target) {
        HookAnswer::Known(answer) => {
            let mut known = known
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Bounded: a binary replaced over and over is a new key each time.
            if known.len() >= 32 {
                known.clear();
            }
            let check = as_check(&answer);
            known.insert(key, answer);
            check
        }
        HookAnswer::Unknown(why) => HookCheck::Unverified(why),
    }
}

/// What one link reaches.
enum LinkState {
    Works,
    /// It does not reach a wrapper, for certain.
    Broken(String),
    /// Its target could not be asked.
    Unverified(String),
}

fn link_state(link: &Path, want: Option<&Path>) -> LinkState {
    if link.symlink_metadata().is_err() {
        return LinkState::Broken(format!("{} does not exist", link.display()));
    }
    let Ok(target) = std::fs::canonicalize(link) else {
        return LinkState::Broken(format!(
            "{} points at something that does not exist",
            link.display()
        ));
    };
    if !target.is_file() {
        return LinkState::Broken(format!("{} does not point at a file", link.display()));
    }
    if want.is_some_and(|want| want != target) {
        return LinkState::Broken(format!(
            "{} points at {}, not at this Waylode's waylode-hook",
            link.display(),
            target.display()
        ));
    }
    match check_hook(&target) {
        HookCheck::Serves => LinkState::Works,
        HookCheck::NotAWrapper(why) => LinkState::Broken(format!(
            "{} points at {}, which is not a build-lease wrapper: {why}",
            link.display(),
            target.display()
        )),
        HookCheck::Unverified(why) => LinkState::Unverified(format!(
            "{} points at {}, which is not verified as a build-lease wrapper (it could not be asked): {why}",
            link.display(),
            target.display()
        )),
    }
}

/// Why one link does not reach a build-lease wrapper, or `None` when it does.
fn link_problem(link: &Path, want: Option<&Path>) -> Option<String> {
    match link_state(link, want) {
        LinkState::Works => None,
        LinkState::Broken(why) | LinkState::Unverified(why) => Some(why),
    }
}

/// Why the links in `bin` do not work, or `None` when every one resolves to a
/// file (a dangling link is not a link) that answers `--version` as a
/// build-lease wrapper and, where `hook` is known, to that binary.
pub fn links_problem(bin: &Path, hook: Option<&Path>) -> Option<String> {
    let want = hook.map(|h| std::fs::canonicalize(h).unwrap_or_else(|_| h.to_path_buf()));
    LINKED_PROGRAMS
        .iter()
        .find_map(|name| link_problem(&bin.join(name), want.as_deref()))
}

/// `PATH` with `bin` first, once: an entry already there is moved to the
/// front, never duplicated.
pub fn path_with_bin_first(bin: &Path, existing: Option<&std::ffi::OsStr>) -> std::ffi::OsString {
    let mut entries: Vec<PathBuf> = vec![bin.to_path_buf()];
    if let Some(existing) = existing {
        entries.extend(std::env::split_paths(existing).filter(|entry| entry != bin));
    }
    std::env::join_paths(&entries).unwrap_or_else(|_| bin.as_os_str().to_os_string())
}

/// What a session GitPulse launches is given so its builds go through the
/// wrapper: `PATH` led by [`bin_dir`] and `GITPULSE_LEASE_BIN`. `None` for a
/// value means "remove it": a stale one inherited from a parent GitPulse must
/// not claim a gate this session does not have. Nothing is added unless the
/// links exist, so a session is never pointed at a folder with nothing in it.
pub fn launch_env(
    config_dir: Option<&Path>,
    existing_path: Option<&std::ffi::OsStr>,
    enabled: bool,
) -> Vec<(&'static str, Option<std::ffi::OsString>)> {
    let bin = config_dir.map(bin_dir);
    let usable = enabled
        && bin
            .as_deref()
            .is_some_and(|bin| links_problem(bin, None).is_none());
    match (usable, bin) {
        (true, Some(bin)) => vec![
            ("PATH", Some(path_with_bin_first(&bin, existing_path))),
            (
                crate::hooks::lease_env::BIN_ENV,
                Some(bin.clone().into_os_string()),
            ),
            (
                crate::hooks::lease_env::LEGACY_BIN_ENV,
                Some(bin.into_os_string()),
            ),
        ],
        _ => vec![
            (crate::hooks::lease_env::BIN_ENV, None),
            (crate::hooks::lease_env::LEGACY_BIN_ENV, None),
        ],
    }
}

/// Makes `<config>/lease-bin/{cargo,go}` symlinks to `hook`, replacing a
/// wrong or missing one by rename so a build never finds the folder half made.
/// `Err` says what could not be done; links already right are left alone.
///
/// `hook` must answer `--version` as a build-lease wrapper ([`check_hook`]).
/// When it does not, nothing is linked to it, and every link already in the
/// folder that certainly does not reach a wrapper is removed: a session whose
/// PATH already starts with the folder then finds the real `cargo` behind it
/// instead of a binary that answers `cargo test` with exit 0 and no build. A
/// link that reaches another install's working wrapper stays. A hook or a link
/// target that could not be asked (a spawn deferred under load) changes
/// nothing: a probe that did not run is not grounds to take a working link
/// away, nor to make one.
#[cfg(unix)]
pub fn ensure_links(config_dir: &Path, hook: &Path) -> Result<(), String> {
    let bin = bin_dir(config_dir);
    std::fs::create_dir_all(config_dir)
        .map_err(|e| format!("cannot create {}: {e}", config_dir.display()))?;
    crate::hooks::advisory_once::private_dir(&bin)
        .map_err(|why| format!("cannot use {}: {why}", bin.display()))?;
    let check = if hook.is_file() {
        check_hook(hook)
    } else {
        HookCheck::NotAWrapper(format!(
            "{} does not exist, so there is nothing for the cargo and go links to point at",
            hook.display()
        ))
    };
    let why = match check {
        HookCheck::Serves => None,
        HookCheck::NotAWrapper(why) => Some(why),
        HookCheck::Unverified(why) => Some(format!(
            "{} could not be verified as a build-lease wrapper, so no link was made or changed for it: {why}",
            hook.display()
        )),
    };
    if let Some(why) = why {
        let mut removed = Vec::new();
        let mut kept = Vec::new();
        for name in LINKED_PROGRAMS {
            let link = bin.join(name);
            if link.symlink_metadata().is_err()
                || !matches!(link_state(&link, None), LinkState::Broken(_))
            {
                continue;
            }
            match std::fs::remove_file(&link) {
                Ok(()) => removed.push(name),
                Err(error) => kept.push(format!("{}: {error}", link.display())),
            }
        }
        let mut message = why;
        if !removed.is_empty() {
            message.push_str(&format!(
                "; removed the {} link(s) that did not reach a lease wrapper, so those builds run unleased",
                removed.join(" and ")
            ));
        }
        if !kept.is_empty() {
            message.push_str(&format!(
                "; and could NOT remove {}, so a build through it may do nothing",
                kept.join(", ")
            ));
        }
        return Err(message);
    }
    for name in LINKED_PROGRAMS {
        let link = bin.join(name);
        if std::fs::read_link(&link).is_ok_and(|target| target == hook) {
            continue;
        }
        let tmp = bin.join(format!(".{name}.{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        std::os::unix::fs::symlink(hook, &tmp)
            .map_err(|e| format!("cannot link {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &link).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("cannot replace {}: {e}", link.display())
        })?;
    }
    Ok(())
}

#[cfg(unix)]
pub use unix::{
    acquire_launch, broker_admit_launch, cancel_launch_ticket, enqueue_launch_ticket,
    release_launch_ticket, wake_waiters, Dir, EnqueuedLaunch, Grant, LaunchAcquired, LaunchGuard,
    LaunchPolicy, LaunchPorts, LaunchRequest, Own, Ticket,
};

#[cfg(unix)]
mod unix {
    use std::collections::HashMap;
    use std::fs::{File, OpenOptions};
    use std::io::{self, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};
    use std::time::Duration;

    use crate::fs_entry;

    use super::{
        launch_capacity, lease_dir, may_take, order, override_active_on_disk, parse_record,
        slot_name, Board, LeaseCapacity, LeaseHolder, LeaseRecord, LeaseWaiter, Load, Pool,
        Priority, DEFAULT_LAUNCH_SLOTS, LAUNCH_DIR, MAX_QUEUE_SCAN, QUEUE_DIR, SLOT_FILES,
    };

    /// What a lock probe saw.
    #[derive(Debug, PartialEq, Eq)]
    enum Probe {
        Free,
        Held(i32),
    }

    /// Process-wide descriptor guard preventing the POSIX record-lock
    /// close-unlock trap (`lease.rs` module docs): any slot or ticket file
    /// currently locked by this process is registered here by path, so
    /// [`Dir::board`], [`Dir::take`], and [`Dir::take_overflow`] never open a
    /// second descriptor to a path this process already locks.
    #[derive(Default)]
    struct ProcessLocks {
        slots: HashMap<PathBuf, (usize, LeaseRecord)>,
        tickets: HashMap<PathBuf, HeldTicketMeta>,
    }

    #[derive(Clone)]
    struct HeldTicketMeta {
        name: String,
        record: LeaseRecord,
        cancelled: Arc<AtomicBool>,
    }

    fn process_locks() -> &'static Mutex<ProcessLocks> {
        static LOCKS: OnceLock<Mutex<ProcessLocks>> = OnceLock::new();
        LOCKS.get_or_init(|| Mutex::new(ProcessLocks::default()))
    }

    fn held_ui_tickets() -> &'static Mutex<HashMap<String, Ticket>> {
        static TICKETS: OnceLock<Mutex<HashMap<String, Ticket>>> = OnceLock::new();
        TICKETS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn waiter_signal() -> &'static (Mutex<u64>, Condvar) {
        static SIGNAL: OnceLock<(Mutex<u64>, Condvar)> = OnceLock::new();
        SIGNAL.get_or_init(|| (Mutex::new(0), Condvar::new()))
    }

    /// Wakes all in-process launch waiters (called on human `admit_anyway`
    /// override grant or ticket cancellation).
    pub fn wake_waiters() {
        let (lock, cvar) = waiter_signal();
        let mut gen = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *gen = gen.wrapping_add(1);
        cvar.notify_all();
    }

    fn wait_for_signal_or_timeout(timeout: Duration) {
        let (lock, cvar) = waiter_signal();
        let guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = cvar.wait_timeout(guard, timeout);
    }

    fn canonical_or_raw(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }

    fn register_slot(path: &Path, slot: usize, record: LeaseRecord) -> PathBuf {
        let key = canonical_or_raw(path);
        let mut locks = process_locks()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        locks.slots.insert(key.clone(), (slot, record));
        key
    }

    fn unregister_slot(key: &Path) {
        let mut locks = process_locks()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        locks.slots.remove(key);
    }

    fn is_slot_held_in_process(path: &Path) -> Option<(usize, LeaseRecord)> {
        let key = canonical_or_raw(path);
        let locks = process_locks()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        locks.slots.get(&key).cloned()
    }

    fn register_ticket(
        path: &Path,
        name: String,
        record: LeaseRecord,
        cancelled: Arc<AtomicBool>,
    ) -> PathBuf {
        let key = canonical_or_raw(path);
        let mut locks = process_locks()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        locks.tickets.insert(
            key.clone(),
            HeldTicketMeta {
                name,
                record,
                cancelled,
            },
        );
        key
    }

    fn unregister_ticket(key: &Path) {
        let mut locks = process_locks()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        locks.tickets.remove(key);
    }

    fn held_ticket_in_process(path: &Path) -> Option<HeldTicketMeta> {
        let key = canonical_or_raw(path);
        let locks = process_locks()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        locks.tickets.get(&key).cloned()
    }

    fn flock(kind: i32) -> libc::flock {
        // SAFETY: `flock` is plain data, valid when zeroed.
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = kind as libc::c_short;
        lock.l_whence = libc::SEEK_SET as libc::c_short;
        lock.l_start = 0;
        lock.l_len = 1;
        lock
    }

    /// Takes the write lock on byte 0. `Ok(false)` when another process holds it.
    fn try_lock(file: &File) -> io::Result<bool> {
        // F_WRLCK is a c_short on macOS and a c_int on Linux, so the cast is
        // needed on one and a no-op on the other.
        #[allow(clippy::unnecessary_cast)]
        let mut lock = flock(libc::F_WRLCK as i32);
        // SAFETY: the descriptor is open for the life of `file`, and `lock`
        // is a valid `flock` the kernel only reads.
        let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &mut lock) };
        if result == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EAGAIN) | Some(libc::EACCES) => Ok(false),
            _ => Err(error),
        }
    }

    /// Who holds a conflicting lock. A read lock is asked about, because the
    /// descriptor may be read-only and a holder holds the write lock, which
    /// conflicts with it. The calling process's own locks never conflict.
    fn probe(file: &File) -> io::Result<Probe> {
        // As in `try_lock`: c_short on macOS, c_int on Linux.
        #[allow(clippy::unnecessary_cast)]
        let mut lock = flock(libc::F_RDLCK as i32);
        // SAFETY: as in `try_lock`; the kernel writes the answer into `lock`.
        let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut lock) };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        if lock.l_type == libc::F_UNLCK as libc::c_short {
            Ok(Probe::Free)
        } else {
            Ok(Probe::Held(lock.l_pid))
        }
    }

    /// Keeps `file` open across `exec`, which is what keeps the lock: a lock
    /// is dropped when the descriptor it was taken on is closed, and `exec`
    /// closes every close-on-exec descriptor.
    fn keep_across_exec(file: &File) -> io::Result<()> {
        // SAFETY: F_SETFD on an open descriptor.
        let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// The slot and ticket the calling process holds, which no reader may open.
    #[derive(Debug, Default, Clone)]
    pub struct Own {
        pub slot: Option<usize>,
        pub ticket: Option<String>,
    }

    /// A waiter's place in the queue, held for as long as this value lives.
    #[derive(Debug)]
    pub struct Ticket {
        pub name: String,
        /// Why the ticket's record could not be written, when it could not
        /// (a full disk). The ticket still holds its place: its lock is what
        /// makes it a waiter. Other readers cannot order it until it is.
        pub record_error: Option<String>,
        path: PathBuf,
        registry_key: PathBuf,
        cancelled: Arc<AtomicBool>,
        file: Option<File>,
    }

    impl Ticket {
        /// Takes this waiter out of the queue.
        pub fn withdraw(self) {
            let _ = std::fs::remove_file(&self.path);
            let _ = std::fs::remove_file(cancel_marker_for(&self.path));
        }

        pub fn own(&self) -> Own {
            Own {
                slot: None,
                ticket: Some(self.name.clone()),
            }
        }

        /// Whether this ticket has been cancelled in-process or via a sibling
        /// `.cancel` marker file.
        pub fn is_cancelled(&self) -> bool {
            self.cancelled.load(Ordering::Acquire) || cancel_marker_for(&self.path).exists()
        }
    }

    impl Drop for Ticket {
        fn drop(&mut self) {
            // Close the owned fd BEFORE removing from the process lock registry
            // so no concurrent thread in this process can open it while locked.
            drop(self.file.take());
            unregister_ticket(&self.registry_key);
        }
    }

    /// A slot this process holds: the lock lives as long as `file` is open,
    /// which the wrapper arranges to be until the build it runs has exited.
    #[derive(Debug)]
    pub struct Grant {
        pub slot: usize,
        pub record: LeaseRecord,
        /// Why the slot's record could not be written, when it could not (a
        /// full disk). The slot is held all the same: the lock is the slot,
        /// and a reader counts a held slot with no record of its holder as
        /// held. Giving it back would run the build unleased beside every
        /// other one, on the machine least able to take it.
        pub record_error: Option<String>,
        registry_key: PathBuf,
        file: Option<File>,
    }

    impl Grant {
        /// Leaves the descriptor open through `exec` and returns its number.
        pub fn keep_for_exec(&self) -> io::Result<i32> {
            let file = self
                .file
                .as_ref()
                .ok_or_else(|| io::Error::other("grant descriptor already closed"))?;
            keep_across_exec(file)?;
            Ok(file.as_raw_fd())
        }
    }

    impl Drop for Grant {
        fn drop(&mut self) {
            drop(self.file.take());
            unregister_slot(&self.registry_key);
        }
    }

    fn cancel_marker_for(ticket_path: &Path) -> PathBuf {
        let mut s = ticket_path.as_os_str().to_os_string();
        s.push(".cancel");
        PathBuf::from(s)
    }

    /// The lease directory.
    #[derive(Debug, Clone)]
    pub struct Dir {
        root: PathBuf,
    }

    fn private_dir(dir: &Path) -> Result<(), String> {
        crate::hooks::advisory_once::private_dir(dir)
            .map_err(|why| format!("cannot use the lease directory {}: {why}", dir.display()))
    }

    impl Dir {
        /// Opens (making it when it is absent) the lease directory under
        /// `root`, which must be a real directory this user alone can write.
        pub fn open(root: &Path) -> Result<Self, String> {
            if let Some(parent) = root.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
            private_dir(root)?;
            private_dir(&root.join(QUEUE_DIR))?;
            Ok(Self {
                root: root.to_path_buf(),
            })
        }

        /// Opens the directory for a specific [`Pool`] under the lease `root`:
        /// `root` itself for [`Pool::Build`] (preserving on-disk compatibility
        /// for `slot-1..slot-16` and `overflow-1`) and `root/launch` for
        /// [`Pool::Launch`].
        pub fn open_pool(root: &Path, pool: Pool) -> Result<Self, String> {
            match pool {
                Pool::Build => Self::open(root),
                Pool::Launch => {
                    // Ensure parent lease directory is private too.
                    Self::open(root)?;
                    Self::open(&root.join(LAUNCH_DIR))
                }
            }
        }

        pub fn root(&self) -> &Path {
            &self.root
        }

        fn slot_path(&self, slot: usize) -> PathBuf {
            self.root.join(slot_name(slot))
        }

        fn queue(&self) -> PathBuf {
            self.root.join(QUEUE_DIR)
        }

        /// The holders and the live queue, in service order. A dead ticket is
        /// deleted here. The calling process's own slot and ticket are never
        /// opened (see the module docs); any other slot/ticket held by this
        /// process is synthesized from the process descriptor guard without
        /// opening a second descriptor.
        ///
        /// The queue is read before the slots, on purpose. A waiter that takes
        /// a slot locks it and only then removes its ticket, so a reader that
        /// sees the ticket gone sees the slot held; read the other way round
        /// it could see neither, and serve one waiter too many.
        pub fn board(&self, own: &Own) -> Board {
            let mut board = Board::default();
            self.read_queue(own, &mut board);
            self.read_slots(own, &mut board);
            order(&mut board.waiters, &board.holders);
            board
        }

        /// Who holds the lock file `name`: `Ok(None)` when nobody does (or it
        /// does not exist), `Err` when it could not be read or probed.
        fn read_holder(&self, name: &str) -> Result<Option<(i32, Option<LeaseRecord>)>, String> {
            let path = self.root.join(name);
            if let Some((_slot, record)) = is_slot_held_in_process(&path) {
                return Ok(Some((record.pid, Some(record))));
            }
            let Some(file) = fs_entry::open_private_record_readonly(&path)? else {
                return Ok(None);
            };
            match probe(&file) {
                Ok(Probe::Free) => Ok(None),
                Ok(Probe::Held(pid)) => {
                    let record = fs_entry::read_bounded_nofollow(
                        &self.root.join(format!("{name}.json")),
                        super::RECORD_MAX_BYTES,
                    )
                    .ok()
                    .and_then(|bytes| parse_record(&bytes))
                    // A record another holder wrote is not this holder's.
                    .filter(|record| record.pid == pid);
                    Ok(Some((pid, record)))
                }
                Err(error) => Err(format!("could not probe {}: {error}", path.display())),
            }
        }

        fn read_slots(&self, own: &Own, board: &mut Board) {
            for slot in 1..=SLOT_FILES {
                if own.slot == Some(slot) {
                    continue;
                }
                match self.read_holder(&slot_name(slot)) {
                    Ok(Some((pid, record))) => {
                        board.holders.push(LeaseHolder { slot, pid, record })
                    }
                    Ok(None) => {}
                    Err(why) => {
                        board.unreadable.push(why);
                        board.unreadable_slots.push(slot);
                    }
                }
            }
            // The overflow slot is read apart: a holder here is beyond the
            // capacity, and an unreadable file here blocks nobody (the next
            // overflow build finds out for itself).
            match self.read_holder(super::OVERFLOW_SLOT) {
                Ok(Some((pid, record))) => {
                    board.overflow = Some(LeaseHolder {
                        slot: 0,
                        pid,
                        record,
                    });
                }
                Ok(None) => {}
                Err(why) => board.unreadable.push(why),
            }
        }

        fn read_queue(&self, own: &Own, board: &mut Board) {
            let Ok(entries) = std::fs::read_dir(self.queue()) else {
                board
                    .unreadable
                    .push(format!("could not read {}", self.queue().display()));
                return;
            };
            for entry in entries.take(MAX_QUEUE_SCAN).flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if own.ticket.as_deref() == Some(name.as_str()) || !name.ends_with(".json") {
                    continue;
                }
                let path = entry.path();
                // Never open a launch-pool ticket file already locked by this
                // process: synthesize its record directly from the descriptor
                // guard. Build-pool callers run in child processes and pass
                // `ticket.own()` explicitly, preserving legacy probe semantics.
                if let Some(held) = held_ticket_in_process(&path) {
                    if held.record.pool == Pool::Launch {
                        board.waiters.push(LeaseWaiter {
                            name: held.name,
                            record: held.record,
                        });
                        continue;
                    }
                }
                let file = match fs_entry::open_private_record_readonly(&path) {
                    Ok(Some(file)) => file,
                    Ok(None) => continue,
                    Err(why) => {
                        board.unreadable.push(why);
                        continue;
                    }
                };
                match probe(&file) {
                    // Nobody holds the lock: the waiter died.
                    Ok(Probe::Free) => {
                        let _ = std::fs::remove_file(&path);
                        let _ = std::fs::remove_file(cancel_marker_for(&path));
                    }
                    Ok(Probe::Held(_)) => {
                        use std::io::Read;
                        let mut bytes = Vec::new();
                        let read = (&file)
                            .take(super::RECORD_MAX_BYTES as u64 + 1)
                            .read_to_end(&mut bytes);
                        // Locked, but its record is not written yet: it shows
                        // on the next read.
                        if let (Ok(_), Some(record)) = (read, parse_record(&bytes)) {
                            board.waiters.push(LeaseWaiter { name, record });
                        }
                    }
                    Err(error) => board
                        .unreadable
                        .push(format!("could not probe {}: {error}", path.display())),
                }
            }
        }

        /// Puts `record` in the queue. The ticket is locked by this process
        /// from the moment it exists.
        pub fn enqueue(&self, record: &LeaseRecord) -> Result<Ticket, String> {
            let bounded = record.clone().bounded();
            let body = serde_json::to_vec(&bounded).map_err(|e| e.to_string())?;
            for attempt in 0..8u64 {
                let name = format!(
                    "{:020}-{}.json",
                    bounded.enqueued_mono_ns.saturating_add(attempt),
                    bounded.pid
                );
                let path = self.queue().join(&name);
                let mut file = match OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&path)
                {
                    Ok(file) => file,
                    // The same instant, by a process with the same pid: a
                    // leftover of an earlier run or concurrent in-process enqueue.
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => {
                        return Err(format!(
                            "could not create a ticket in {}: {error}",
                            path.display()
                        ))
                    }
                };
                if !try_lock(&file).map_err(|e| format!("could not lock a ticket: {e}"))? {
                    return Err("another process holds this process's own ticket".into());
                }
                // A ticket whose record cannot be written (a full disk) keeps
                // its place: the lock makes it a waiter, and a waiter that gave
                // up here would run its build unleased. Emptied, so no reader
                // parses half a record; readers skip it until it has one.
                let record_error = file.write_all(&body).err().map(|e| {
                    let _ = file.set_len(0);
                    format!("could not write the queue entry {}: {e}", path.display())
                });
                // A reader that saw the file in the instant before the lock
                // took it for dead and deleted it: this ticket is then in no
                // queue, so make another.
                let same = std::fs::metadata(&path)
                    .map(|meta| {
                        file.metadata()
                            .map(|mine| mine.ino() == meta.ino() && mine.dev() == meta.dev())
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if same {
                    let cancelled = Arc::new(AtomicBool::new(false));
                    let registry_key = register_ticket(
                        &path,
                        name.clone(),
                        bounded.clone(),
                        Arc::clone(&cancelled),
                    );
                    return Ok(Ticket {
                        name,
                        record_error,
                        path,
                        registry_key,
                        cancelled,
                        file: Some(file),
                    });
                }
            }
            Err("a ticket was deleted repeatedly as it was made".into())
        }

        /// Whether `ticket`'s file is still in the queue. A waiter that finds
        /// it gone queues again rather than waiting in no line.
        pub fn still_queued(&self, ticket: &Ticket) -> bool {
            let Some(file) = ticket.file.as_ref() else {
                return false;
            };
            match (std::fs::metadata(&ticket.path), file.metadata()) {
                (Ok(path), Ok(file)) => path.ino() == file.ino() && path.dev() == file.dev(),
                _ => false,
            }
        }

        /// Tries to take `slot`. `Ok(None)` when another process (or another
        /// holder in this process) holds it, `Err` when the file cannot be used
        /// at all. Once the lock is taken the slot is this process's, whether
        /// or not its record could be written ([`Grant::record_error`]).
        pub fn take(&self, slot: usize, record: &LeaseRecord) -> Result<Option<Grant>, String> {
            let path = self.slot_path(slot);
            if is_slot_held_in_process(&path).is_some() {
                return Ok(None);
            }
            let file = fs_entry::open_private_record(&path)?;
            match try_lock(&file) {
                Ok(true) => {}
                Ok(false) => return Ok(None),
                Err(error) => return Err(format!("could not lock {}: {error}", path.display())),
            }
            let record_error = self.write_record(slot, record).err();
            let registry_key = register_slot(&path, slot, record.clone());
            Ok(Some(Grant {
                slot,
                record: record.clone(),
                record_error,
                registry_key,
                file: Some(file),
            }))
        }

        /// Takes the single overflow slot (`overflow-1`): the one place a build
        /// that waited past `wait_max` may start beyond the capacity. Its file is
        /// not one of the numbered slots, so no reader counts it as held against
        /// the capacity. `Ok(None)` when another process holds it, `Err` when the
        /// file cannot be used at all.
        pub fn take_overflow(&self, record: &LeaseRecord) -> Result<Option<Grant>, String> {
            let path = self.root.join(super::OVERFLOW_SLOT);
            if is_slot_held_in_process(&path).is_some() {
                return Ok(None);
            }
            let file = fs_entry::open_private_record(&path)?;
            match try_lock(&file) {
                Ok(true) => {}
                Ok(false) => return Ok(None),
                Err(error) => return Err(format!("could not lock {}: {error}", path.display())),
            }
            let record_error = self.write_record_as(super::OVERFLOW_SLOT, record).err();
            let registry_key = register_slot(&path, 0, record.clone());
            Ok(Some(Grant {
                slot: 0,
                record: record.clone(),
                record_error,
                registry_key,
                file: Some(file),
            }))
        }

        /// The lowest slot file nobody holds, among the ones `board` saw and
        /// the calling process's own.
        pub fn lowest_free(board: &Board, own: &Own) -> Option<usize> {
            Self::free_slots(board, own).next()
        }

        /// Every slot file nobody holds and that could be read, lowest first.
        pub fn free_slots<'a>(board: &'a Board, own: &'a Own) -> impl Iterator<Item = usize> + 'a {
            (1..=SLOT_FILES).filter(move |slot| {
                own.slot != Some(*slot)
                    && !board.holders.iter().any(|h| h.slot == *slot)
                    && !board.unreadable_slots.contains(slot)
            })
        }

        fn write_record(&self, slot: usize, record: &LeaseRecord) -> Result<(), String> {
            self.write_record_as(&slot_name(slot), record)
        }

        fn write_record_as(&self, name: &str, record: &LeaseRecord) -> Result<(), String> {
            let body = serde_json::to_vec(record).map_err(|e| e.to_string())?;
            let tmp = self.root.join(format!("{name}.json.{}.tmp", record.pid));
            let target = self.root.join(format!("{name}.json"));
            let _ = std::fs::remove_file(&tmp);
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&tmp)
                .map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
            let written = file
                .write_all(&body)
                .and_then(|()| file.flush())
                .map_err(|e| format!("could not write {}: {e}", tmp.display()))
                .and_then(|()| {
                    std::fs::rename(&tmp, &target)
                        .map_err(|e| format!("could not publish {}: {e}", target.display()))
                });
            if written.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            written
        }
    }

    /// Result of enqueuing a UI-held launch ticket in `<config>/leases/launch/queue/`.
    #[derive(Debug, Clone, serde::Serialize)]
    pub struct EnqueuedLaunch {
        pub ticket_name: String,
        pub position: usize,
        pub queued_total: usize,
    }

    fn valid_ticket_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= 128
            && name.ends_with(".json")
            && !name.contains('/')
            && !name.contains('\\')
            && !name.contains("..")
    }

    /// Enqueues a live POSIX-locked launch ticket held by the app process on
    /// behalf of a UI caller (e.g. `TaskHandoffForm.svelte`) until it is
    /// promoted or cancelled via [`cancel_launch_ticket`].
    pub fn enqueue_launch_ticket(
        config_dir: &Path,
        source: String,
        label: String,
        cwd: String,
        priority: Priority,
        terminal_session: Option<String>,
        run_id: Option<String>,
    ) -> Result<EnqueuedLaunch, String> {
        let dir = Dir::open_pool(&lease_dir(config_dir), Pool::Launch)?;
        let pid = i32::try_from(std::process::id()).unwrap_or(0);
        let now = crate::sysload::Clock::now().mono_ns;
        let session_key = if let Some(ref id) = run_id {
            format!("run:{id}")
        } else if let Some(ref id) = terminal_session {
            format!("terminal:{id}")
        } else {
            format!("process:{pid}-0")
        };
        let record = LeaseRecord {
            pid,
            start_us: 0,
            session_key,
            priority,
            terminal_session,
            run_id,
            cwd,
            label,
            enqueued_mono_ns: now,
            granted_mono_ns: None,
            tier_at_grant: None,
            verdict_unavailable_reason: None,
            overflow: false,
            pool: Pool::Launch,
            source: Some(source),
        };
        let ticket = dir.enqueue(&record)?;
        let ticket_name = ticket.name.clone();
        {
            let mut held = held_ui_tickets()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            held.insert(ticket_name.clone(), ticket);
        }
        let board = dir.board(&Own::default());
        let position = board
            .waiters
            .iter()
            .position(|w| w.name == ticket_name)
            .map_or(1, |idx| idx + 1);
        Ok(EnqueuedLaunch {
            ticket_name,
            position,
            queued_total: board.waiters.len(),
        })
    }

    /// Releases a UI-held launch ticket without leaving a cancel marker behind
    /// (used when a queued UI form is promoted and retries its launch).
    pub fn release_launch_ticket(ticket_name: &str) -> bool {
        let removed = held_ui_tickets()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(ticket_name);
        if let Some(ticket) = removed {
            ticket.withdraw();
            wake_waiters();
            true
        } else {
            false
        }
    }

    /// Cancels a queued launch ticket by `ticket_name` — works for UI-held
    /// tickets, in-process blocking launch waiters, and cross-process CLI/MCP
    /// waiters (via a sibling `.cancel` marker file).
    pub fn cancel_launch_ticket(config_dir: &Path, ticket_name: &str) -> Result<bool, String> {
        if !valid_ticket_name(ticket_name) {
            return Err("invalid launch ticket name".to_string());
        }
        if release_launch_ticket(ticket_name) {
            return Ok(true);
        }
        // Check in-process blocking waiters registered in PROCESS_LOCKS.
        {
            let locks = process_locks()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for meta in locks.tickets.values() {
                if meta.name == ticket_name {
                    meta.cancelled.store(true, Ordering::Release);
                    wake_waiters();
                    return Ok(true);
                }
            }
        }
        // External process waiter: drop a sibling `.cancel` marker if the
        // ticket file still exists in `<config>/leases/launch/queue/`.
        let dir = Dir::open_pool(&lease_dir(config_dir), Pool::Launch)?;
        let ticket_path = dir.queue().join(ticket_name);
        if !ticket_path.exists() {
            return Ok(false);
        }
        let marker = cancel_marker_for(&ticket_path);
        std::fs::write(&marker, b"cancel")
            .map_err(|e| format!("could not write cancel marker {}: {e}", marker.display()))?;
        Ok(true)
    }

    /// Policy for waiting in the agent launch queue.
    #[derive(Debug, Clone)]
    pub struct LaunchPolicy {
        pub slots: u32,
        pub wait_hard: Duration,
        pub poll: Duration,
    }

    impl Default for LaunchPolicy {
        fn default() -> Self {
            Self {
                slots: DEFAULT_LAUNCH_SLOTS,
                wait_hard: Duration::from_secs(300),
                poll: Duration::from_millis(250),
            }
        }
    }

    /// Ports injected into [`acquire_launch`] so tests can drive load verdicts,
    /// session counts, overrides, and clocks deterministically.
    pub trait LaunchPorts {
        fn load(&mut self) -> Load;
        fn sessions_config(&mut self) -> crate::tool_config::HostLoadSessions {
            crate::tool_config::HostLoadSessions::default()
        }
        fn active_sessions(&mut self) -> Option<u32> {
            None
        }
        fn override_active(&mut self) -> bool {
            false
        }
        fn now_ns(&self) -> u64;
        fn sleep(&mut self, how_long: Duration);
    }

    /// Outcome of waiting for a slot in the agent launch pool.
    #[derive(Debug)]
    pub enum LaunchAcquired {
        Granted {
            grant: Grant,
            waited: Duration,
            capacity: LeaseCapacity,
            overridden: bool,
        },
        Cancelled {
            waited: Duration,
        },
        GaveUp {
            waited: Duration,
            capacity: LeaseCapacity,
        },
    }

    /// Enqueues `template` in the `launch` pool and waits in deterministic
    /// priority order (`Terminal` < `Run` < `Observed`) until a launch slot
    /// opens, a human-confirmed `admit_anyway` override wakes it, the ticket is
    /// cancelled, or `policy.wait_hard` expires.
    ///
    /// Never grants an overflow launch while `PublishedVerdict.admit` is false.
    pub fn acquire_launch(
        dir: &Dir,
        template: &LeaseRecord,
        policy: &LaunchPolicy,
        ports: &mut dyn LaunchPorts,
    ) -> Result<LaunchAcquired, String> {
        let started = ports.now_ns();
        let mut launch_template = template.clone();
        launch_template.pool = Pool::Launch;
        let mut ticket = dir.enqueue(&launch_template)?;
        let mut rounds: u64 = 0;
        loop {
            rounds += 1;
            let now = ports.now_ns();
            let waited = Duration::from_nanos(now.saturating_sub(started));
            if ticket.is_cancelled() {
                ticket.withdraw();
                return Ok(LaunchAcquired::Cancelled { waited });
            }
            if !dir.still_queued(&ticket) {
                ticket = dir.enqueue(&launch_template)?;
            }
            let load = ports.load();
            let sessions_cfg = ports.sessions_config();
            let active = ports.active_sessions();
            let overridden = ports.override_active();
            let cap = launch_capacity(policy.slots, &sessions_cfg, active, &load, overridden);

            let own = ticket.own();
            let mut board = dir.board(&own);
            board.waiters.push(LeaseWaiter {
                name: ticket.name.clone(),
                record: launch_template.clone(),
            });
            order(&mut board.waiters, &board.holders);
            let rank = board
                .waiters
                .iter()
                .position(|w| w.name == ticket.name)
                .unwrap_or(0);
            let held = board.occupied();

            // Never allow any launch while capacity refuses (e.g. !verdict.admit
            // without a human-confirmed override).
            if !cap.refuses && may_take(rank, held, &cap) {
                let granted_record = LeaseRecord {
                    granted_mono_ns: Some(now),
                    tier_at_grant: cap.tier,
                    verdict_unavailable_reason: match &load {
                        Load::Unknown(why) => Some(why.clone()),
                        Load::Verdict(_) => None,
                    },
                    overflow: false,
                    pool: Pool::Launch,
                    ..launch_template.clone()
                };
                for slot in Dir::free_slots(&board, &own) {
                    if let Ok(Some(grant)) = dir.take(slot, &granted_record) {
                        let after = dir.board(&Own {
                            slot: Some(grant.slot),
                            ticket: Some(ticket.name.clone()),
                        });
                        if after.occupied() < cap.slots as usize {
                            ticket.withdraw();
                            return Ok(LaunchAcquired::Granted {
                                grant,
                                waited,
                                capacity: cap,
                                overridden,
                            });
                        }
                        drop(grant);
                    }
                }
            }

            if waited >= policy.wait_hard {
                ticket.withdraw();
                return Ok(LaunchAcquired::GaveUp {
                    waited,
                    capacity: cap,
                });
            }

            let spread = Duration::from_millis(
                (u64::try_from(launch_template.pid).unwrap_or(0) * 37 + rounds) % 60,
            );
            ports.sleep(policy.poll + spread);
        }
    }

    /// Launch admission request routed through the unified lease broker.
    #[derive(Debug, Clone)]
    pub struct LaunchRequest {
        pub site: crate::sysload::Site,
        pub repo_path: String,
        pub source: String,
        pub label: String,
        pub priority: Priority,
        pub terminal_session: Option<String>,
        pub run_id: Option<String>,
        /// Maximum time to wait in the launch queue when pressure or capacity
        /// blocks immediate admission. `Duration::ZERO` fails fast after
        /// checking admission (used by synchronous callers and tests).
        pub wait_budget: Duration,
    }

    /// Holds an admitted launch slot (when the lease directory is available)
    /// for the duration of the launch handshake.
    #[derive(Debug)]
    pub struct LaunchGuard {
        pub admitted: crate::sysload::Admitted,
        pub grant: Option<Grant>,
    }

    struct LiveLaunchPorts {
        config_dir: Option<PathBuf>,
    }

    impl LaunchPorts for LiveLaunchPorts {
        fn load(&mut self) -> Load {
            let report = crate::sysload::governor_report();
            let verdict = &report.verdict;
            if verdict.sensor.governs() {
                Load::Verdict(crate::sysload::PublishedVerdict::of(verdict))
            } else {
                Load::Unknown(verdict.message.clone())
            }
        }

        fn sessions_config(&mut self) -> crate::tool_config::HostLoadSessions {
            crate::tool_config::host_load_sessions()
        }

        fn override_active(&mut self) -> bool {
            let report = crate::sysload::governor_report();
            if report.override_remaining_s.is_some() {
                return true;
            }
            let now_ms = crate::sysload::Clock::now().wall_ms;
            self.config_dir
                .as_deref()
                .is_some_and(|cfg| override_active_on_disk(cfg, now_ms))
        }

        fn now_ns(&self) -> u64 {
            crate::sysload::Clock::now().mono_ns
        }

        fn sleep(&mut self, how_long: Duration) {
            wait_for_signal_or_timeout(how_long);
        }
    }

    /// Routes an agent launch through the unified lease broker (`Pool::Launch`)
    /// and the load governor ([`crate::sysload::admit`]).
    ///
    /// When `req.wait_budget` is zero (or a single-threaded test holds an
    /// injected governor), returns the governor's [`crate::sysload::Refused`]
    /// immediately without blocking. Otherwise enqueues a live POSIX-locked
    /// ticket under `<config>/leases/launch/queue/` until pressure clears, a
    /// human-confirmed `admit_anyway` override wakes it, or it is cancelled.
    pub fn broker_admit_launch(
        req: &LaunchRequest,
    ) -> Result<LaunchGuard, crate::sysload::Refused> {
        let config_dir = crate::tool_config::default_config_dir();
        let wait_budget = req.wait_budget;

        // Fast path: ask the governor first.
        match crate::sysload::admit(req.site, &req.repo_path) {
            Ok(admitted) => {
                let grant = try_take_immediate_launch_slot(config_dir.as_deref(), req);
                return Ok(LaunchGuard { admitted, grant });
            }
            Err(refused) => {
                if wait_budget.is_zero() {
                    return Err(refused);
                }
                let Some(cfg) = config_dir.as_deref() else {
                    return Err(refused);
                };
                let Ok(dir) = Dir::open_pool(&lease_dir(cfg), Pool::Launch) else {
                    return Err(refused);
                };
                let pid = i32::try_from(std::process::id()).unwrap_or(0);
                let session_key = if let Some(ref id) = req.run_id {
                    format!("run:{id}")
                } else if let Some(ref id) = req.terminal_session {
                    format!("terminal:{id}")
                } else {
                    format!("process:{pid}-0")
                };
                let record = LeaseRecord {
                    pid,
                    start_us: 0,
                    session_key,
                    priority: req.priority,
                    terminal_session: req.terminal_session.clone(),
                    run_id: req.run_id.clone(),
                    cwd: req.repo_path.clone(),
                    label: req.label.clone(),
                    enqueued_mono_ns: crate::sysload::Clock::now().mono_ns,
                    granted_mono_ns: None,
                    tier_at_grant: None,
                    verdict_unavailable_reason: None,
                    overflow: false,
                    pool: Pool::Launch,
                    source: Some(req.source.clone()),
                };
                let policy = LaunchPolicy {
                    slots: DEFAULT_LAUNCH_SLOTS,
                    wait_hard: wait_budget,
                    poll: Duration::from_millis(250),
                };
                let mut ports = LiveLaunchPorts {
                    config_dir: Some(cfg.to_path_buf()),
                };
                match acquire_launch(&dir, &record, &policy, &mut ports) {
                    Ok(LaunchAcquired::Granted {
                        grant, overridden, ..
                    }) => {
                        // Re-verify through governor (records ledger entry).
                        let admitted = match crate::sysload::admit(req.site, &req.repo_path) {
                            Ok(admitted) => admitted,
                            Err(_) if overridden => crate::sysload::Admitted {
                                warning: Some(
                                    "admitted by human override via launch lease broker"
                                        .to_string(),
                                ),
                                overridden: true,
                            },
                            Err(still_refused) => return Err(still_refused),
                        };
                        Ok(LaunchGuard {
                            admitted,
                            grant: Some(grant),
                        })
                    }
                    Ok(LaunchAcquired::Cancelled { .. }) => {
                        let mut cancelled = refused;
                        cancelled.verdict.message = "queued agent launch was cancelled".to_string();
                        Err(cancelled)
                    }
                    Ok(LaunchAcquired::GaveUp { .. }) | Err(_) => Err(refused),
                }
            }
        }
    }

    fn try_take_immediate_launch_slot(
        config_dir: Option<&Path>,
        req: &LaunchRequest,
    ) -> Option<Grant> {
        let cfg = config_dir?;
        let dir = Dir::open_pool(&lease_dir(cfg), Pool::Launch).ok()?;
        let board = dir.board(&Own::default());
        let slot = Dir::lowest_free(&board, &Own::default())?;
        let pid = i32::try_from(std::process::id()).unwrap_or(0);
        let now = crate::sysload::Clock::now().mono_ns;
        let session_key = if let Some(ref id) = req.run_id {
            format!("run:{id}")
        } else if let Some(ref id) = req.terminal_session {
            format!("terminal:{id}")
        } else {
            format!("process:{pid}-0")
        };
        let record = LeaseRecord {
            pid,
            start_us: 0,
            session_key,
            priority: req.priority,
            terminal_session: req.terminal_session.clone(),
            run_id: req.run_id.clone(),
            cwd: req.repo_path.clone(),
            label: req.label.clone(),
            enqueued_mono_ns: now,
            granted_mono_ns: Some(now),
            tier_at_grant: None,
            verdict_unavailable_reason: None,
            overflow: false,
            pool: Pool::Launch,
            source: Some(req.source.clone()),
        };
        dir.take(slot, &record).ok().flatten()
    }
}

#[cfg(test)]
#[path = "lease_tests.rs"]
mod tests;
