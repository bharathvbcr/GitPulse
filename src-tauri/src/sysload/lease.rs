//! Build leases (load-governor card 1d): how many heavy builds run at once,
//! who holds the slots, and who waits.
//!
//! # Architecture: local IPC coordinator
//!
//! Slot ownership lives in memory inside the local Waylode control plane
//! ([`super::lease_broker`], hosted by `waylode` and `wayloded`) over a
//! per-user Unix domain socket on macOS/Linux and a per-user Windows Named
//! Pipe on Windows. Each active slot grant is bound to its open IPC
//! connection so the operating system releases the slot immediately when the
//! build exits or crashes, waking the next queued waiter without polling.
//!
//! # Order
//!
//! A waiter's rank is `(priority, slots its session already holds, enqueue
//! time, pid)`: someone in a Waylode terminal before a background task run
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseHolder {
    pub slot: usize,
    pub pid: i32,
    /// `None` is a slot with no metadata record.
    pub record: Option<LeaseRecord>,
}

/// A live queued waiter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    let hook = resolve_hook_binary();
    out.links_missing = links_problem(&bin, hook.as_deref());
    match super::lease_broker::query_status(config, super::lease_broker::DEFAULT_STATUS_TIMEOUT) {
        Ok(snap) => {
            out.holders = snap.holders;
            out.overflow = snap.overflow;
            out.queue = snap.waiters;
            out.now_mono_ns = snap.now_mono_ns;
        }
        Err(why) => {
            out.error = Some(why);
        }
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

/// `<config>/lease-bin`: the folder of build-tool links/shims an agent's PATH
/// starts with.
pub fn bin_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("lease-bin")
}

/// Resolves the `waylode-hook` binary sitting beside the current executable,
/// falling back to the legacy `gitpulse-hook` name when present.
pub fn resolve_hook_binary() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    resolve_hook_binary_in(dir)
}

/// [`resolve_hook_binary`] rooted at an explicit directory (for tests).
pub fn resolve_hook_binary_in(dir: &Path) -> Option<PathBuf> {
    let ext = std::env::consts::EXE_SUFFIX;
    let primary = dir.join(format!("waylode-hook{ext}"));
    if primary.exists() {
        return Some(primary);
    }
    let legacy = dir.join(format!("gitpulse-hook{ext}"));
    if legacy.exists() {
        return Some(legacy);
    }
    Some(primary)
}

/// The programs the app links into [`bin_dir`]: all 10 classified build tools
/// on macOS, and the 9 cross-platform tools (excluding `xcodebuild`) on Linux
/// and Windows.
#[cfg(target_os = "macos")]
pub const LINKED_PROGRAMS: [&str; 10] = [
    "cargo",
    "go",
    "bun",
    "npm",
    "pnpm",
    "vitest",
    "tsc",
    "pytest",
    "cmake",
    "xcodebuild",
];

/// The programs the app links into [`bin_dir`]: all 9 non-macOS classified
/// build tools.
#[cfg(not(target_os = "macos"))]
pub const LINKED_PROGRAMS: [&str; 9] = [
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

/// File name for a tool's wrapper link/shim inside [`bin_dir`].
pub fn shim_filename(name: &str) -> String {
    #[cfg(windows)]
    {
        format!("{name}.cmd")
    }
    #[cfg(not(windows))]
    {
        name.to_string()
    }
}

#[cfg(windows)]
fn render_windows_shim(hook: &Path, name: &str) -> String {
    format!("@echo off\r\n\"{}\" lease -- {name} %*\r\n", hook.display())
}

#[cfg(windows)]
fn parse_windows_shim_target(shim: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(shim).ok()?;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('"') {
            if let Some(end) = rest.find('"') {
                return Some(PathBuf::from(&rest[..end]));
            }
        }
    }
    None
}

fn link_state(link: &Path, want: Option<&Path>) -> LinkState {
    if link.symlink_metadata().is_err() {
        return LinkState::Broken(format!("{} does not exist", link.display()));
    }
    #[cfg(windows)]
    let target_raw = match parse_windows_shim_target(link) {
        Some(path) => path,
        None => {
            return LinkState::Broken(format!(
                "{} is not a valid Waylode lease shim",
                link.display()
            ));
        }
    };
    #[cfg(not(windows))]
    let target_raw = link.to_path_buf();

    let Ok(target) = std::fs::canonicalize(&target_raw) else {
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
        .find_map(|name| link_problem(&bin.join(shim_filename(name)), want.as_deref()))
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

/// What a session Waylode launches is given so its builds go through the
/// wrapper: `PATH` led by [`bin_dir`] and `WAYLODE_LEASE_BIN` /
/// `GITPULSE_LEASE_BIN`. `None` for a value means "remove it": a stale one
/// inherited from a parent Waylode must not claim a gate this session does not
/// have. Nothing is added unless the links exist, so a session is never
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

/// Whether agent sessions launched by Waylode should currently inject
/// `lease-bin` onto their `PATH` (either build leases are `On`, or Manvi
/// steward critical slowdown is active with Manvi ready).
pub fn agent_leases_enabled() -> bool {
    let steward_settings = crate::tool_config::manvi_steward_settings();
    let (steward_forced, _) = crate::harness::steward::env_override_of(
        std::env::var(crate::harness::steward::STEWARD_ENV)
            .ok()
            .as_deref(),
    );
    crate::hooks::lease_wrapper::should_inject_lease_bin(
        crate::tool_config::host_load_leases().mode,
        crate::harness::steward::any_slow_policy_enabled(&steward_settings, steward_forced)
            && crate::harness::steward::manvi_ready_cached(),
    )
}

/// Shared lease environment computation for all agent launchers (terminal,
/// local Mavi, Codex app-server, ACP, and Manvi sidecar).
pub fn agent_launch_env(
    existing_path: Option<&std::ffi::OsStr>,
) -> Vec<(&'static str, Option<std::ffi::OsString>)> {
    let config = crate::tool_config::default_config_dir();
    launch_env(config.as_deref(), existing_path, agent_leases_enabled())
}

/// Applies [`agent_launch_env`] to a `std::process::Command`, preserving any
/// `PATH` already configured on `cmd` (such as `extended_child_path`).
pub fn apply_agent_lease_env(cmd: &mut std::process::Command) {
    let configured_path = cmd
        .get_envs()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .and_then(|(_, v)| v.map(std::ffi::OsStr::to_os_string));
    let existing = configured_path.or_else(|| std::env::var_os("PATH"));
    for (name, value) in agent_launch_env(existing.as_deref()) {
        match value {
            Some(value) => {
                cmd.env(name, value);
            }
            None => {
                cmd.env_remove(name);
            }
        }
    }
}

/// Makes `<config>/lease-bin/<tool>` symlinks (Unix) or `<tool>.cmd` shims
/// (Windows) pointing at `hook`, replacing wrong or missing ones atomically.
/// `Err` says what could not be done; entries already right are left alone.
///
/// `hook` must answer `--version` as a build-lease wrapper ([`check_hook`]).
/// When it does not, nothing is linked to it, and every entry already in the
/// folder that certainly does not reach a wrapper is removed.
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
            "{} does not exist, so there is nothing for the build-lease links to point at",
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
            let link = bin.join(shim_filename(name));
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
    for name in LINKED_PROGRAMS {
        let link = bin.join(shim_filename(name));
        #[cfg(unix)]
        {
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
        #[cfg(windows)]
        {
            let content = render_windows_shim(hook, name);
            if std::fs::read_to_string(&link).is_ok_and(|existing| existing == content) {
                continue;
            }
            let tmp = bin.join(format!(".{name}.{}.tmp", std::process::id()));
            let _ = std::fs::remove_file(&tmp);
            std::fs::write(&tmp, content.as_bytes())
                .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
            std::fs::rename(&tmp, &link).map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("cannot replace {}: {e}", link.display())
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "lease_tests.rs"]
mod tests;
