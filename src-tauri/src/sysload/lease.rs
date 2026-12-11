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
}

impl LeaseRecord {
    /// This record with its free text cut to what a reader will show.
    pub fn bounded(mut self) -> Self {
        self.cwd = self.cwd.chars().take(CWD_CHARS).collect();
        self.label = self.label.chars().take(64).collect();
        self.session_key = self.session_key.chars().take(160).collect();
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
    let capacity = capacity(settings.slots, load);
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
        now_mono_ns: super::Clock::now().mono_ns,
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
        return out;
    };
    let bin = bin_dir(config);
    let hook = locate_hook_binary();
    out.links_missing = links_problem(&bin, hook.as_deref());
    #[cfg(any(unix, windows))]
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
    }
    #[cfg(not(any(unix, windows)))]
    {
        out.error = Some("build leases are not supported on this platform".into());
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

/// `<config>/lease-bin`: the folder of build tool wrapper links/shims an
/// agent's PATH starts with.
pub fn bin_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("lease-bin")
}

/// Resolves the hook binary beside `current_exe`, preferring `waylode-hook`
/// (or `waylode-hook.exe` on Windows) with fallback to `gitpulse-hook`.
/// Returns the primary path when neither exists yet so diagnostics name the
/// current binary.
pub fn resolve_hook_binary(current_exe: Option<&Path>) -> Option<PathBuf> {
    let dir = current_exe?.parent()?;
    let (primary_name, legacy_name) = if cfg!(windows) {
        ("waylode-hook.exe", "gitpulse-hook.exe")
    } else {
        ("waylode-hook", "gitpulse-hook")
    };
    let primary = dir.join(primary_name);
    if primary.exists() {
        Some(primary)
    } else {
        let legacy = dir.join(legacy_name);
        if legacy.exists() {
            Some(legacy)
        } else {
            Some(primary)
        }
    }
}

/// Locates the hook binary beside the running executable using
/// [`resolve_hook_binary`]. Shared by startup link installation and Health
/// status checks.
pub fn locate_hook_binary() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    resolve_hook_binary(exe.as_deref())
}

#[cfg(any(unix, windows))]
fn slot_name(slot: usize) -> String {
    format!("slot-{slot}")
}

#[cfg(any(unix, windows))]
fn parse_record(bytes: &[u8]) -> Option<LeaseRecord> {
    if bytes.len() > RECORD_MAX_BYTES {
        return None;
    }
    serde_json::from_slice::<LeaseRecord>(bytes)
        .ok()
        .map(LeaseRecord::bounded)
}

/// The programs the app links/shims into [`bin_dir`], unified with
/// [`crate::hooks::lease_wrapper::PROGRAMS`] (excluding `xcodebuild` on
/// non-macOS targets).
#[cfg(target_os = "macos")]
pub const LINKED_PROGRAMS: &[&str] = &crate::hooks::lease_wrapper::PROGRAMS;

/// The programs the app links/shims into [`bin_dir`], unified with
/// [`crate::hooks::lease_wrapper::PROGRAMS`] (excluding `xcodebuild` on
/// non-macOS targets).
#[cfg(not(target_os = "macos"))]
pub const LINKED_PROGRAMS: &[&str] = &[
    "cargo", "go", "bun", "npm", "pnpm", "vitest", "tsc", "pytest", "cmake",
];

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

/// Path to the wrapper entry for `name` inside `bin` (`<name>` on Unix,
/// `<name>.cmd` on Windows).
pub fn wrapper_entry_path(bin: &Path, name: &str) -> PathBuf {
    if cfg!(windows) {
        bin.join(format!("{name}.cmd"))
    } else {
        bin.join(name)
    }
}

/// Formats the deterministic Windows `.cmd` wrapper shim for `name` pointing at
/// `hook`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn format_windows_cmd_shim(hook: &Path, name: &str) -> Result<String, String> {
    let hook_str = hook.to_str().ok_or_else(|| {
        format!(
            "{} is not a UTF-8 path, so a Windows .cmd shim cannot invoke it",
            hook.display()
        )
    })?;
    if hook_str.contains(['"', '\r', '\n']) {
        return Err(format!(
            "{} contains a character that cannot be quoted in a Windows .cmd shim",
            hook.display()
        ));
    }
    Ok(format!(
        "@echo off\r\n\"{hook_str}\" lease -- {name} %*\r\n"
    ))
}

/// Parses the hook executable path from a Windows `.cmd` wrapper shim written
/// by [`format_windows_cmd_shim`].
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn parse_windows_cmd_shim(contents: &str, expected_name: &str) -> Option<PathBuf> {
    let suffix = format!("\" lease -- {expected_name} %*");
    for line in contents.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix('"') {
            if let Some(target) = rest.strip_suffix(&suffix) {
                if !target.is_empty() {
                    return Some(PathBuf::from(target));
                }
            }
        }
    }
    None
}

#[cfg(unix)]
fn link_state(link: &Path, _name: &str, want: Option<&Path>) -> LinkState {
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

#[cfg(windows)]
fn link_state(shim: &Path, name: &str, want: Option<&Path>) -> LinkState {
    let Ok(contents) = std::fs::read_to_string(shim) else {
        return LinkState::Broken(format!("{} does not exist", shim.display()));
    };
    let Some(raw_target) = parse_windows_cmd_shim(&contents, name) else {
        return LinkState::Broken(format!(
            "{} is not a valid Waylode build-lease shim",
            shim.display()
        ));
    };
    let Ok(target) = std::fs::canonicalize(&raw_target) else {
        return LinkState::Broken(format!(
            "{} points at something that does not exist",
            shim.display()
        ));
    };
    if !target.is_file() {
        return LinkState::Broken(format!("{} does not point at a file", shim.display()));
    }
    if want.is_some_and(|want| want != target) {
        return LinkState::Broken(format!(
            "{} points at {}, not at this Waylode's waylode-hook",
            shim.display(),
            target.display()
        ));
    }
    match check_hook(&target) {
        HookCheck::Serves => LinkState::Works,
        HookCheck::NotAWrapper(why) => LinkState::Broken(format!(
            "{} points at {}, which is not a build-lease wrapper: {why}",
            shim.display(),
            target.display()
        )),
        HookCheck::Unverified(why) => LinkState::Unverified(format!(
            "{} points at {}, which is not verified as a build-lease wrapper (it could not be asked): {why}",
            shim.display(),
            target.display()
        )),
    }
}

#[cfg(not(any(unix, windows)))]
fn link_state(link: &Path, _name: &str, _want: Option<&Path>) -> LinkState {
    LinkState::Broken(format!(
        "{}: build lease wrappers are not supported on this platform",
        link.display()
    ))
}

/// Why one link/shim does not reach a build-lease wrapper, or `None` when it does.
fn link_problem(link: &Path, name: &str, want: Option<&Path>) -> Option<String> {
    match link_state(link, name, want) {
        LinkState::Works => None,
        LinkState::Broken(why) | LinkState::Unverified(why) => Some(why),
    }
}

/// Why the links/shims in `bin` do not work, or `None` when every one resolves
/// to a file (a dangling link is not a link) that answers `--version` as a
/// build-lease wrapper and, where `hook` is known, to that binary.
pub fn links_problem(bin: &Path, hook: Option<&Path>) -> Option<String> {
    let want = hook.map(|h| std::fs::canonicalize(h).unwrap_or_else(|_| h.to_path_buf()));
    LINKED_PROGRAMS
        .iter()
        .find_map(|name| link_problem(&wrapper_entry_path(bin, name), name, want.as_deref()))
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

/// Removes `bin` from `existing` `PATH` if present, so remote transports such
/// as `ssh` never inherit a local `lease-bin` prefix.
pub fn path_without_bin(bin: &Path, existing: &std::ffi::OsStr) -> std::ffi::OsString {
    let entries: Vec<PathBuf> = std::env::split_paths(existing)
        .filter(|entry| entry != bin)
        .collect();
    std::env::join_paths(&entries).unwrap_or_else(|_| existing.to_os_string())
}

/// What a session GitPulse launches is given so its builds go through the
/// wrapper: `PATH` led by [`bin_dir`] and `WAYLODE_LEASE_BIN` /
/// `GITPULSE_LEASE_BIN`. `None` for a value means "remove it": a stale one
/// inherited from a parent Waylode must not claim a gate this session does not
/// have. Nothing is added unless the links/shims exist, so a session is never
/// pointed at a folder with nothing in it.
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

/// Computes launcher lease environment entries for explicit lease and Manvi
/// steward settings. Shared by all local agent launchers so terminal, Mavi,
/// Codex app-server, ACP, and Manvi sidecar use one consistent policy.
pub fn launcher_env_with(
    config_dir: Option<&Path>,
    existing_path: Option<&std::ffi::OsStr>,
    lease_mode: crate::tool_config::LeaseMode,
    steward_any_slow: bool,
) -> Vec<(&'static str, Option<std::ffi::OsString>)> {
    let enabled =
        crate::hooks::lease_wrapper::should_inject_lease_bin(lease_mode, steward_any_slow);
    launch_env(config_dir, existing_path, enabled)
}

/// Computes launcher lease environment entries using the live `HostLoadLeases`
/// and Manvi steward settings.
pub fn launcher_env(
    existing_path: Option<&std::ffi::OsStr>,
) -> Vec<(&'static str, Option<std::ffi::OsString>)> {
    let steward_settings = crate::tool_config::manvi_steward_settings();
    let (steward_forced, _) = crate::harness::steward::env_override_of(
        std::env::var(crate::harness::steward::STEWARD_ENV)
            .ok()
            .as_deref(),
    );
    let steward_any_slow =
        crate::harness::steward::any_slow_policy_enabled(&steward_settings, steward_forced)
            && crate::harness::steward::manvi_ready_cached();
    let config = crate::tool_config::default_config_dir();
    launcher_env_with(
        config.as_deref(),
        existing_path,
        crate::tool_config::host_load_leases().mode,
        steward_any_slow,
    )
}

/// Applies [`launcher_env`] to `cmd`, preserving any explicit `PATH` already
/// configured on `cmd` (or falling back to the process `PATH`).
pub fn apply_launcher_env(cmd: &mut std::process::Command) {
    let explicit_path = cmd
        .get_envs()
        .find_map(|(k, v)| {
            (k == std::ffi::OsStr::new("PATH")).then(|| v.map(std::ffi::OsStr::to_os_string))
        })
        .flatten();
    let existing_path = explicit_path.or_else(|| std::env::var_os("PATH"));
    for (name, value) in launcher_env(existing_path.as_deref()) {
        match value {
            Some(value) => cmd.env(name, value),
            None => cmd.env_remove(name),
        };
    }
}

/// Makes `<config>/lease-bin/<tool>` symlinks (Unix) or `<tool>.cmd` shims
/// (Windows) pointing at `hook`, replacing a wrong or missing one by rename so
/// a build never finds the folder half made. `Err` says what could not be done;
/// entries already right are left alone.
///
/// `hook` must answer `--version` as a build-lease wrapper ([`check_hook`]).
/// When it does not, nothing is linked to it, and every entry already in the
/// folder that certainly does not reach a wrapper is removed: a session whose
/// PATH already starts with the folder then finds the real build tool behind it
/// instead of a binary that answers `cargo test` with exit 0 and no build. An
/// entry that reaches another install's working wrapper stays. A hook or target
/// that could not be asked (a spawn deferred under load) changes nothing: a
/// probe that did not run is not grounds to take a working link away, nor to
/// make one.
#[cfg(any(unix, windows))]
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
            "{} does not exist, so there is nothing for the build tool wrappers to point at",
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
            let link = wrapper_entry_path(&bin, name);
            if link.symlink_metadata().is_err()
                || !matches!(link_state(&link, name, None), LinkState::Broken(_))
            {
                continue;
            }
            match std::fs::remove_file(&link) {
                Ok(()) => removed.push(*name),
                Err(error) => kept.push(format!("{}: {error}", link.display())),
            }
        }
        let mut message = why;
        if !removed.is_empty() {
            message.push_str(&format!(
                "; removed the {} link(s) that did not reach a lease wrapper, so those builds run unleased",
                removed.join(", ")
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
    #[cfg(unix)]
    {
        for name in LINKED_PROGRAMS {
            let link = wrapper_entry_path(&bin, name);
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
    }
    #[cfg(windows)]
    {
        for name in LINKED_PROGRAMS {
            let shim = wrapper_entry_path(&bin, name);
            let content = format_windows_cmd_shim(hook, name)?;
            if std::fs::read_to_string(&shim).is_ok_and(|existing| existing == content) {
                continue;
            }
            let tmp = bin.join(format!(".{name}.{}.tmp", std::process::id()));
            let _ = std::fs::remove_file(&tmp);
            std::fs::write(&tmp, content.as_bytes())
                .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
            std::fs::rename(&tmp, &shim).map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("cannot replace {}: {e}", shim.display())
            })?;
        }
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
pub fn ensure_links(_config_dir: &Path, _hook: &Path) -> Result<(), String> {
    Err("build leases are not supported on this platform".into())
}

#[cfg(unix)]
pub use unix::{Dir, Grant, Own, Ticket};
#[cfg(windows)]
pub use windows::{Dir, Grant, Own, Ticket};

#[cfg(unix)]
mod unix {
    use std::fs::{File, OpenOptions};
    use std::io::{self, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};

    use crate::fs_entry;

    use super::{
        order, parse_record, slot_name, Board, LeaseHolder, LeaseRecord, LeaseWaiter,
        MAX_QUEUE_SCAN, QUEUE_DIR, SLOT_FILES,
    };

    /// What a lock probe saw.
    #[derive(Debug, PartialEq, Eq)]
    enum Probe {
        Free,
        Held(i32),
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
        file: File,
    }

    impl Ticket {
        /// Takes this waiter out of the queue.
        pub fn withdraw(self) {
            let _ = std::fs::remove_file(&self.path);
        }

        pub fn own(&self) -> Own {
            Own {
                slot: None,
                ticket: Some(self.name.clone()),
            }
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
        file: File,
    }

    impl Grant {
        /// Leaves the descriptor open through `exec` and returns its number.
        pub fn keep_for_exec(&self) -> io::Result<i32> {
            keep_across_exec(&self.file)?;
            Ok(self.file.as_raw_fd())
        }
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
        /// opened (see the module docs); the caller accounts for them.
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
            let body = serde_json::to_vec(record).map_err(|e| e.to_string())?;
            for attempt in 0..3u64 {
                let name = format!(
                    "{:020}-{}.json",
                    record.enqueued_mono_ns.saturating_add(attempt),
                    record.pid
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
                    // leftover of an earlier run. Take the next name.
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
                    return Ok(Ticket {
                        name,
                        record_error,
                        path,
                        file,
                    });
                }
            }
            Err("a ticket was deleted three times as it was made".into())
        }

        /// Whether `ticket`'s file is still in the queue. A waiter that finds
        /// it gone queues again rather than waiting in no line.
        pub fn still_queued(&self, ticket: &Ticket) -> bool {
            match (std::fs::metadata(&ticket.path), ticket.file.metadata()) {
                (Ok(path), Ok(file)) => path.ino() == file.ino() && path.dev() == file.dev(),
                _ => false,
            }
        }

        /// Tries to take `slot`. `Ok(None)` when another process holds it (the
        /// race was lost: ask again after the next read), `Err` when the file
        /// cannot be used at all. Once the lock is taken the slot is this
        /// process's, whether or not its record could be written
        /// ([`Grant::record_error`]).
        pub fn take(&self, slot: usize, record: &LeaseRecord) -> Result<Option<Grant>, String> {
            let path = self.slot_path(slot);
            let file = fs_entry::open_private_record(&path)?;
            match try_lock(&file) {
                Ok(true) => {}
                Ok(false) => return Ok(None),
                Err(error) => return Err(format!("could not lock {}: {error}", path.display())),
            }
            let record_error = self.write_record(slot, record).err();
            Ok(Some(Grant {
                slot,
                record: record.clone(),
                record_error,
                file,
            }))
        }

        /// Takes the single overflow slot (`overflow-1`): the one place a build
        /// that waited past `wait_max` may start beyond the capacity. Its file is
        /// not one of the numbered slots, so no reader counts it as held against
        /// the capacity. `Ok(None)` when another process holds it, `Err` when the
        /// file cannot be used at all.
        pub fn take_overflow(&self, record: &LeaseRecord) -> Result<Option<Grant>, String> {
            let path = self.root.join(super::OVERFLOW_SLOT);
            let file = fs_entry::open_private_record(&path)?;
            match try_lock(&file) {
                Ok(true) => {}
                Ok(false) => return Ok(None),
                Err(error) => return Err(format!("could not lock {}: {error}", path.display())),
            }
            let record_error = self.write_record_as(super::OVERFLOW_SLOT, record).err();
            Ok(Some(Grant {
                slot: 0,
                record: record.clone(),
                record_error,
                file,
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
}

#[cfg(windows)]
mod windows {
    use std::fs::{File, OpenOptions};
    use std::io::{self, Read, Write};
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};

    use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{
        LockFileEx, UnlockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;

    use crate::fs_entry;

    use super::{
        order, parse_record, slot_name, Board, LeaseHolder, LeaseRecord, LeaseWaiter,
        MAX_QUEUE_SCAN, QUEUE_DIR, SLOT_FILES,
    };

    /// Fixed byte offset beyond `RECORD_MAX_BYTES` for mandatory Windows
    /// `LockFileEx` locks so other readers can read queue JSON bytes `0..8KiB`
    /// without hitting `ERROR_LOCK_VIOLATION`.
    const LOCK_OFFSET: u32 = 1 << 30;

    fn overlapped_at_lock_offset() -> OVERLAPPED {
        // SAFETY: `OVERLAPPED` is plain data and valid when zero-initialized.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.Anonymous.Anonymous.Offset = LOCK_OFFSET;
        overlapped
    }

    /// Takes a non-blocking exclusive lock at [`LOCK_OFFSET`]. `Ok(false)` when
    /// another handle holds the lock.
    fn try_lock(file: &File) -> io::Result<bool> {
        let mut overlapped = overlapped_at_lock_offset();
        // SAFETY: `file` owns a live HANDLE and `overlapped` is valid for the
        // duration of the synchronous non-blocking `LockFileEx` call.
        let ok = unsafe {
            LockFileEx(
                file.as_raw_handle() as HANDLE,
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut overlapped,
            )
        };
        if ok != 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) {
            Ok(false)
        } else {
            Err(error)
        }
    }

    fn unlock(file: &File) {
        let mut overlapped = overlapped_at_lock_offset();
        // SAFETY: `file` owns a live HANDLE and `overlapped` matches `try_lock`.
        unsafe {
            let _ = UnlockFileEx(file.as_raw_handle() as HANDLE, 0, 1, 0, &mut overlapped);
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Probe {
        Free,
        Held,
    }

    /// Probes whether another handle holds the exclusive lock by attempting a
    /// non-blocking exclusive lock and immediately unlocking on success.
    fn probe(file: &File) -> io::Result<Probe> {
        if try_lock(file)? {
            unlock(file);
            Ok(Probe::Free)
        } else {
            Ok(Probe::Held)
        }
    }

    /// The slot and ticket the calling process holds, which no reader probes.
    #[derive(Debug, Default, Clone)]
    pub struct Own {
        pub slot: Option<usize>,
        pub ticket: Option<String>,
    }

    /// A waiter's place in the queue, held for as long as this value lives.
    #[derive(Debug)]
    pub struct Ticket {
        pub name: String,
        pub record_error: Option<String>,
        path: PathBuf,
        file: File,
    }

    impl Ticket {
        /// Takes this waiter out of the queue.
        pub fn withdraw(self) {
            let path = self.path;
            unlock(&self.file);
            drop(self.file);
            let _ = std::fs::remove_file(&path);
        }

        pub fn own(&self) -> Own {
            Own {
                slot: None,
                ticket: Some(self.name.clone()),
            }
        }
    }

    /// A slot this process holds: the Windows file lock lives as long as
    /// `file` is open while `waylode-hook.exe` supervises the build child.
    #[derive(Debug)]
    pub struct Grant {
        pub slot: usize,
        pub record: LeaseRecord,
        pub record_error: Option<String>,
        file: File,
    }

    impl Drop for Grant {
        fn drop(&mut self) {
            unlock(&self.file);
        }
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

        pub fn root(&self) -> &Path {
            &self.root
        }

        fn slot_path(&self, slot: usize) -> PathBuf {
            self.root.join(slot_name(slot))
        }

        fn queue(&self) -> PathBuf {
            self.root.join(QUEUE_DIR)
        }

        pub fn board(&self, own: &Own) -> Board {
            let mut board = Board::default();
            self.read_queue(own, &mut board);
            self.read_slots(own, &mut board);
            order(&mut board.waiters, &board.holders);
            board
        }

        fn read_holder(&self, name: &str) -> Result<Option<(i32, Option<LeaseRecord>)>, String> {
            let path = self.root.join(name);
            let Some(file) = fs_entry::open_private_record_readonly(&path)? else {
                return Ok(None);
            };
            match probe(&file) {
                Ok(Probe::Free) => Ok(None),
                Ok(Probe::Held) => {
                    let record = fs_entry::read_bounded_nofollow(
                        &self.root.join(format!("{name}.json")),
                        super::RECORD_MAX_BYTES,
                    )
                    .ok()
                    .and_then(|bytes| parse_record(&bytes));
                    let pid = record.as_ref().map_or(0, |r| r.pid);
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
                let file = match fs_entry::open_private_record_readonly(&path) {
                    Ok(Some(file)) => file,
                    Ok(None) => continue,
                    Err(why) => {
                        board.unreadable.push(why);
                        continue;
                    }
                };
                match probe(&file) {
                    Ok(Probe::Free) => {
                        drop(file);
                        let _ = std::fs::remove_file(&path);
                    }
                    Ok(Probe::Held) => {
                        let mut bytes = Vec::new();
                        let read = (&file)
                            .take(super::RECORD_MAX_BYTES as u64 + 1)
                            .read_to_end(&mut bytes);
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

        pub fn enqueue(&self, record: &LeaseRecord) -> Result<Ticket, String> {
            let body = serde_json::to_vec(record).map_err(|e| e.to_string())?;
            for attempt in 0..3u64 {
                let name = format!(
                    "{:020}-{}.json",
                    record.enqueued_mono_ns.saturating_add(attempt),
                    record.pid
                );
                let path = self.queue().join(&name);
                let mut file = match OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(&path)
                {
                    Ok(file) => file,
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
                let record_error =
                    file.write_all(&body)
                        .and_then(|()| file.flush())
                        .err()
                        .map(|e| {
                            let _ = file.set_len(0);
                            format!("could not write the queue entry {}: {e}", path.display())
                        });
                if path.exists() {
                    return Ok(Ticket {
                        name,
                        record_error,
                        path,
                        file,
                    });
                }
            }
            Err("a ticket was deleted three times as it was made".into())
        }

        pub fn still_queued(&self, ticket: &Ticket) -> bool {
            ticket.path.exists()
        }

        pub fn take(&self, slot: usize, record: &LeaseRecord) -> Result<Option<Grant>, String> {
            let path = self.slot_path(slot);
            let file = fs_entry::open_private_record(&path)?;
            match try_lock(&file) {
                Ok(true) => {}
                Ok(false) => return Ok(None),
                Err(error) => return Err(format!("could not lock {}: {error}", path.display())),
            }
            let record_error = self.write_record(slot, record).err();
            Ok(Some(Grant {
                slot,
                record: record.clone(),
                record_error,
                file,
            }))
        }

        pub fn take_overflow(&self, record: &LeaseRecord) -> Result<Option<Grant>, String> {
            let path = self.root.join(super::OVERFLOW_SLOT);
            let file = fs_entry::open_private_record(&path)?;
            match try_lock(&file) {
                Ok(true) => {}
                Ok(false) => return Ok(None),
                Err(error) => return Err(format!("could not lock {}: {error}", path.display())),
            }
            let record_error = self.write_record_as(super::OVERFLOW_SLOT, record).err();
            Ok(Some(Grant {
                slot: 0,
                record: record.clone(),
                record_error,
                file,
            }))
        }

        pub fn lowest_free(board: &Board, own: &Own) -> Option<usize> {
            Self::free_slots(board, own).next()
        }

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
                .open(&tmp)
                .map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
            let written = file
                .write_all(&body)
                .and_then(|()| file.flush())
                .map_err(|e| format!("could not write {}: {e}", tmp.display()))
                .and_then(|()| {
                    drop(file);
                    std::fs::rename(&tmp, &target)
                        .map_err(|e| format!("could not publish {}: {e}", target.display()))
                });
            if written.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            written
        }
    }
}

#[cfg(test)]
#[path = "lease_tests.rs"]
mod tests;
