//! Durable per-tab ledger for hosted terminal & agent sessions (S2-03, S2-05).
//!
//! Records one bounded row per spawned interactive tab (`~/.config/gitpulse/terminal-sessions.v1.jsonl`
//! in production, in-memory for unit tests unless constructed with [`SessionLedger::open`])
//! with its launcher, native conversation id, checkout/start directory, permission mode,
//! timestamps, and lifecycle end state:
//! - `running`: tab currently has a live PTY
//! - `exited_clean`: an exit GitPulse *observed* (it reaped the process and has a code) or a
//!   user-requested Close (never offered). A clean row with neither an exit code nor a
//!   signal is impossible by construction and is repaired to `lost` when the ledger opens
//! - `exited_signal`: external signal killed the PTY while the app stayed up
//! - `app_quit`: written synchronously in teardown *before* `SIGHUP` so quit+reopen keeps them
//! - `lost`: the outcome was never observed: left `running` by a prior `SIGKILL`, crash, or
//!   reboot (reconciled at startup), the host ended while holding it (the synthetic exit
//!   with no code, no signal, not reaped), or GitPulse's own reader failed. Offered, and
//!   never overwritten by a later exit; a deliberate Close of such a session withdraws it
//! - `unreadable`: corrupt JSONL line on disk, preserved and surfaced as `"unreadable"`
//!
//! ## Asynchronous durability window
//!
//! Mutations on hot terminal lifecycle paths (`record_spawn`, `record_exit`,
//! `set_protected`, `set_closed_by`, `settle_reopens`, etc.) update in-memory
//! state under a brief lock and hand a bounded snapshot (`<= MAX_LEDGER_ROWS`)
//! to a single background writer thread instead of blocking the caller on
//! `file.sync_all()`. There is therefore a brief asynchronous durability window
//! between an in-memory mutation returning and the background writer finishing
//! `write_entries_atomically`. Bursts of mutations coalesce into fewer atomic
//! disk writes. Clean application shutdown (`teardown::run`) and
//! [`SessionLedger::mark_app_quit`] invoke [`SessionLedger::flush`] to wait
//! until the latest generation is synced to disk before process exit or
//! `SIGHUP`.

use super::lifecycle::{self, KillOrigin, RotatingJsonl};
use crate::workbench::{conversation, terminal_command};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// `reason` of a `running` row whose session an older-protocol terminal host holds.
pub const OLDER_HOST_REASON: &str =
    "Still running on an older terminal host; stop it there before reopening here.";
/// `reason` of a `running` row when an older terminal host could not be asked.
pub const UNVERIFIED_HOST_REASON: &str =
    "Could not check an older terminal host for this session; it may still be running there.";

/// Maximum rows kept on disk and in memory so the ledger stays strictly bounded.
/// Must be at least `super::MAX_PTY_SESSIONS` so live sessions are never squeezed.
pub const MAX_LEDGER_ROWS: usize = 256;
/// Maximum byte length accepted for one JSONL line before treating it as corrupt.
const MAX_LINE_BYTES: usize = 16 * 1024;
/// Maximum length retained when preserving a corrupt raw line across unrelated writes.
const MAX_CORRUPT_RAW_BYTES: usize = 4096;
/// Current schema version for JSONL rows.
const LEDGER_SCHEMA_VERSION: u32 = 1;
/// How long a reopened session must stay alive before the offer it replaced is
/// withdrawn, for launchers whose `SessionStart` hook never reports in.
pub const REOPEN_SURVIVAL_MS: u64 = 20_000;
/// How many times a host that connects later may re-run the startup reconcile
/// that its first attempt could not complete.
pub const MAX_RECONCILE_RETRIES: u32 = 6;

/// Durable JSONL filename inside GitPulse's config directory.
pub const SESSION_LEDGER_FILE: &str = "terminal-sessions.v1.jsonl";
/// Tauri event emitted whenever the visible recovery offers change.
pub const SESSION_LEDGER_EVENT: &str = "terminal-session-ledger";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Lifecycle end state of a recorded terminal tab row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionEndState {
    Running,
    ExitedClean,
    ExitedSignal,
    AppQuit,
    Lost,
    Unreadable,
}

/// Typed resume (or fork-resume) request accepted by `cmd_terminal_spawn` (S2-07, CARD 33).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalResume {
    pub session_id: String,
    #[serde(default)]
    pub fork: bool,
}

/// Recovery row projected to the frontend "Reopen N agents" banner and Health.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLedgerOffer {
    pub row_id: String,
    pub terminal_id: Option<String>,
    pub launcher: String,
    pub native_id: Option<String>,
    pub repo_path: String,
    pub start_dir: Option<String>,
    pub cwd: String,
    pub mode: Option<String>,
    pub started_at: u64,
    pub ended_at: Option<u64>,
    pub end_state: SessionEndState,
    pub signal: Option<String>,
    pub resumable: bool,
    pub reason: Option<String>,
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The ledger row of the session that spawned this one (an orchestrated
    /// child), when that session is a tab this ledger recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_row_id: Option<String>,
}

/// Current snapshot of durable recovery offers pushed via `SESSION_LEDGER_EVENT`
/// and returned by `cmd_terminal_session_ledger`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLedgerView {
    pub offers: Vec<SessionLedgerOffer>,
    pub reopenable_count: usize,
    pub unreadable_count: usize,
    /// The startup reconcile has not completed (the terminal host could not be
    /// asked which sessions live), so a row still `running` may be lost. An
    /// empty offer list is then "not known", not "nothing to recover".
    #[serde(default)]
    pub reconcile_pending: bool,
}

/// What hosts other than the current one hold, as startup reconcile needs it.
/// Their sessions are alive, so their rows are not `lost`; a host that could
/// not be asked leaves every unaccounted row unverified rather than lost.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForeignHolds {
    /// Session ids an older host listed.
    pub held: HashSet<String>,
    /// Set when an older host exists that could not be asked.
    pub unverified: bool,
}

/// Result of pre-checking whether one ledger row can be reopened right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionReopenCheck {
    pub offer: SessionLedgerOffer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredRow {
    v: u32,
    row_id: String,
    terminal_id: Option<String>,
    launcher: String,
    native_id: Option<String>,
    repo_path: String,
    start_dir: Option<String>,
    cwd: String,
    mode: Option<String>,
    started_at: u64,
    ended_at: Option<u64>,
    end_state: SessionEndState,
    signal: Option<String>,
    exit_code: Option<i32>,
    last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    title_pinned: bool,
    #[serde(default)]
    withdrawn: bool,
    /// The route the close came by (`KillOrigin`), set when a close is
    /// requested. Absent on rows written before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    closed_by: Option<KillOrigin>,
    /// Spared by batch closes, "Stop children", agent closes and the load
    /// governor. Kept on the row so it survives a page reload and a restart.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    protected: bool,
    /// Set on a row that reopened `resumes_row_id` and has not yet proved the
    /// resumed conversation is alive. Cleared by [`confirm_reopen`] (a
    /// `SessionStart` bind, [`REOPEN_SURVIVAL_MS`] alive, a deliberate close, a
    /// quit) or turned into a failed reopen by [`fail_reopen`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    resume_unconfirmed: bool,
    /// The row this one reopened. With `resume_unconfirmed` clear it marks a
    /// reopen that failed: the row is withdrawn and the old offer stands.
    /// Older builds ignore both fields (no `deny_unknown_fields` here), so a
    /// downgrade shows the old row and the new one as two offers, never none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resumes_row_id: Option<String>,
    /// The row of the session that spawned this one (an orchestrated child).
    /// Absent on rows written before it existed; older builds ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent_row_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Valid(Box<StoredRow>),
    UnsupportedVersion {
        row_id: String,
        version: u32,
        raw_line: String,
        detail: String,
    },
    Corrupt {
        row_id: String,
        raw_line: String,
        detail: String,
    },
}

/// Most exits held for sessions whose row is not written yet.
const MAX_EARLY_EXITS: usize = 64;

/// An exit that arrived before its session's row: the spawn owner writes the
/// row after the host has started the process, so a program that dies at once
/// (an account wrapper refusing, a bad flag) can report its end first. Held
/// until [`SessionLedger::record_spawn`] writes the row, then applied, so the
/// row is never left `running` to be offered as lost at the next launch.
#[derive(Debug, Clone)]
struct EarlyExit {
    terminal_id: String,
    ended_by_gitpulse: bool,
    exit_code: Option<i32>,
    signal: Option<String>,
    error: Option<String>,
    reaped: bool,
}

impl EarlyExit {
    fn facts(&self) -> ExitFacts<'_> {
        ExitFacts {
            ended_by_gitpulse: self.ended_by_gitpulse,
            exit_code: self.exit_code,
            signal: self.signal.as_deref(),
            error: self.error.as_deref(),
            reaped: self.reaped,
        }
    }
}

/// What was observed when a session ended, as [`SessionLedger::record_exit`]
/// needs it. A host's synthetic exit is `reaped: false`, no code, no signal.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExitFacts<'a> {
    /// GitPulse ended it (Close, shutdown, or its own reader failing).
    pub ended_by_gitpulse: bool,
    pub exit_code: Option<i32>,
    pub signal: Option<&'a str>,
    /// Why the exit is not a plain one (a failed reap, a failed reader, the
    /// host ending).
    pub error: Option<&'a str>,
    /// GitPulse reaped the process and so knows how it ended.
    pub reaped: bool,
}

impl<'a> ExitFacts<'a> {
    /// An exit GitPulse reaped, with no error: how it ended is known.
    pub fn reaped(
        ended_by_gitpulse: bool,
        exit_code: Option<i32>,
        signal: Option<&'a str>,
    ) -> Self {
        Self {
            ended_by_gitpulse,
            exit_code,
            signal,
            error: None,
            reaped: true,
        }
    }
}

/// `last_error` of a row [`SessionLedger::record_exit`] could not classify and
/// the exit carried no reason for.
const UNOBSERVED_EXIT: &str = "The session ended and Waylode never observed how.";
/// `last_error` of a row [`SessionLedger::repair_unobserved_exits`] rewrote.
const REPAIRED_UNOBSERVED_EXIT: &str =
    "The session's outcome was never observed (its host ended); repaired at startup.";

/// Whether a close from `origin` means the person is finished with the
/// session, so an exit nobody observed after it is withdrawn rather than
/// offered. The kill stamps `closed_by` before it asks the host, so when the
/// host is already dead the kill errors, `mark_user_closed` never runs, and
/// this is all that says the person closed it.
///
/// Every route is deliberate except [`KillOrigin::LoadGovernor`]: it parks an
/// idle session to give memory back and means it to come back (see
/// [`SessionLedger::mark_parked`]). `Unspecified` is a direct close by
/// definition, and `QuitStopAll` is a stop-everything the person chose.
fn is_deliberate_close(origin: KillOrigin) -> bool {
    !matches!(origin, KillOrigin::LoadGovernor)
}

/// Parameters captured when spawning a hosted terminal tab.
#[derive(Debug, Clone)]
pub struct NewSessionRow {
    pub terminal_id: String,
    pub launcher: String,
    pub native_id: Option<String>,
    pub repo_path: String,
    pub start_dir: Option<String>,
    pub cwd: String,
    pub mode: Option<String>,
    pub reopen_row_id: Option<String>,
    pub parent_row_id: Option<String>,
}

/// What a caller of the spawn owner knows about a session that its command
/// line does not carry: the conversation it resumes or starts, the permission
/// mode it asked for, and the offer it reopens. The owner adds the rest.
#[derive(Debug, Clone, Default)]
pub struct SpawnHints {
    pub native_id: Option<String>,
    pub mode: Option<String>,
    pub reopen_row_id: Option<String>,
    /// The logical launcher, named by the caller that chose it. It is never
    /// read back from the spawned program, whose name says nothing about what
    /// the caller meant it to be (an ssh tab for a remote agent is a Claude
    /// session, and a program called `claude` started as a shell is a shell).
    /// Absent means a shell, so a caller that starts an agent must say so.
    pub launcher: Option<super::session_identity::Launcher>,
    /// Where the session runs. Absent means this Mac.
    pub placement: Option<super::session_identity::Placement>,
}

struct LedgerState {
    entries: Vec<Entry>,
    load_error: Option<String>,
    /// Exits for sessions with no row yet, oldest first, at most
    /// [`MAX_EARLY_EXITS`]. In memory only: a restart reconciles instead.
    early_exits: std::collections::VecDeque<EarlyExit>,
}

struct PersistQueue {
    dirty_gen: u64,
    flushed_gen: u64,
    pending_entries: Option<Vec<Entry>>,
    shutdown: bool,
    writer_exited: bool,
}

struct PersistCoordinator {
    path: PathBuf,
    queue: Mutex<PersistQueue>,
    wake_writer: Condvar,
    wake_flush: Condvar,
    write_count: AtomicUsize,
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl PersistCoordinator {
    fn start(path: PathBuf) -> Arc<Self> {
        let coord = Arc::new(Self {
            path,
            queue: Mutex::new(PersistQueue {
                dirty_gen: 0,
                flushed_gen: 0,
                pending_entries: None,
                shutdown: false,
                writer_exited: false,
            }),
            wake_writer: Condvar::new(),
            wake_flush: Condvar::new(),
            write_count: AtomicUsize::new(0),
            handle: Mutex::new(None),
        });
        let worker = Arc::clone(&coord);
        match crate::supervisor::spawn_one_of_many(
            "session-ledger-writer",
            "session ledger writer",
            move || {
                worker.run_writer_loop();
            },
        ) {
            Ok(join) => {
                *coord
                    .handle
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(join);
            }
            Err(error) => {
                log::warn!(
                    target: "terminal",
                    "session ledger writer thread did not start (falling back to flush-on-demand): {error}"
                );
                let mut q = coord
                    .queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                q.writer_exited = true;
            }
        }
        coord
    }

    fn enqueue(&self, entries: &[Entry]) {
        let snapshot = entries.to_vec();
        let mut q = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        q.dirty_gen = q.dirty_gen.saturating_add(1);
        q.pending_entries = Some(snapshot);
        if q.writer_exited {
            // Fallback when the background writer could not start: write inline
            // after releasing the queue lock.
            let target = q.dirty_gen;
            let entries = q.pending_entries.take();
            drop(q);
            if let Some(entries) = entries {
                self.write_snapshot(&entries);
                let mut q = self
                    .queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                q.flushed_gen = q.flushed_gen.max(target);
                self.wake_flush.notify_all();
            }
            return;
        }
        self.wake_writer.notify_one();
    }

    fn flush(&self) {
        let mut q = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target = q.dirty_gen;
        while q.flushed_gen < target {
            if q.writer_exited {
                // Fail-safe: if the background writer exited unexpectedly, flush
                // the latest pending snapshot synchronously so shutdown never
                // hangs or drops the final generation.
                let pending = q.pending_entries.take();
                let gen = q.dirty_gen;
                drop(q);
                if let Some(entries) = pending {
                    self.write_snapshot(&entries);
                }
                let mut q = self
                    .queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                q.flushed_gen = q.flushed_gen.max(gen);
                self.wake_flush.notify_all();
                break;
            }
            q = self
                .wake_flush
                .wait(q)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn shutdown(&self) {
        {
            let mut q = self
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.shutdown = true;
            self.wake_writer.notify_all();
        }
        if let Some(handle) = self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = handle.join();
        }
    }

    fn write_snapshot(&self, entries: &[Entry]) {
        self.write_count.fetch_add(1, Ordering::AcqRel);
        if let Err(error) = write_entries_atomically(&self.path, entries) {
            log::warn!(
                target: "terminal",
                "could not persist session ledger to {}: {error}",
                self.path.display()
            );
        }
    }

    fn run_writer_loop(&self) {
        struct ExitGuard<'a>(&'a PersistCoordinator);
        impl Drop for ExitGuard<'_> {
            fn drop(&mut self) {
                let mut q = self
                    .0
                    .queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                q.writer_exited = true;
                self.0.wake_flush.notify_all();
            }
        }
        let _guard = ExitGuard(self);
        loop {
            let (target_gen, snapshot) = {
                let mut q = self
                    .queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                while q.pending_entries.is_none() && !q.shutdown {
                    q = self
                        .wake_writer
                        .wait(q)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                match q.pending_entries.take() {
                    Some(entries) => (q.dirty_gen, entries),
                    None => break,
                }
            };
            self.write_snapshot(&snapshot);
            let mut q = self
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.flushed_gen = q.flushed_gen.max(target_gen);
            self.wake_flush.notify_all();
        }
    }
}

/// Coalescing window for the background recovery-view dispatcher so bursts of
/// spawns, exits, or transcript filesystem events collapse into one emit.
const VIEW_DISPATCH_COALESCE: Duration = Duration::from_millis(25);

type ViewEmitter = Arc<dyn Fn(SessionLedgerView) + Send + Sync>;

struct ViewDispatchState {
    requested_gen: u64,
    dispatched_gen: u64,
    prebuilt: Option<(u64, SessionLedgerView)>,
    emitter: Option<ViewEmitter>,
    started: bool,
    subscribed_index: bool,
    shutdown: bool,
}

struct ViewDispatcher {
    state: Mutex<ViewDispatchState>,
    wake: Condvar,
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Default for ViewDispatcher {
    fn default() -> Self {
        Self {
            state: Mutex::new(ViewDispatchState {
                requested_gen: 0,
                dispatched_gen: 0,
                prebuilt: None,
                emitter: None,
                started: false,
                subscribed_index: false,
                shutdown: false,
            }),
            wake: Condvar::new(),
            handle: Mutex::new(None),
        }
    }
}

impl ViewDispatcher {
    fn shutdown(&self) {
        {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.shutdown = true;
            self.wake.notify_all();
        }
        if let Some(handle) = self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = handle.join();
        }
    }
}

/// Thread-safe, bounded durable store for hosted terminal tab recovery rows.
pub struct SessionLedger {
    path: Option<PathBuf>,
    state: Mutex<LedgerState>,
    /// Single background writer thread for durable ledgers; `None` for
    /// in-memory ledgers so isolated unit tests never spawn writer threads.
    writer: Option<Arc<PersistCoordinator>>,
    /// Optional injected transcript index (tests); `None` uses the global
    /// notify-driven [`conversation::global_transcript_index`].
    transcript_index: Option<Arc<conversation::TranscriptIndex>>,
    /// Coalesced background dispatcher for `SESSION_LEDGER_EVENT` projections.
    view_dispatcher: Arc<ViewDispatcher>,
    /// Append-only record of every spawn, attach, detach, close request and
    /// exit, beside the ledger. `None` for an in-memory ledger.
    lifecycle: Option<RotatingJsonl>,
    /// Rows the cap evicted, kept so a row is never silently lost.
    archive: Option<RotatingJsonl>,
    /// Rows [`Self::repair_unobserved_exits`] rewrote while opening, handed to
    /// the first [`Self::reconcile_startup`] so its caller emits the view.
    repaired_on_open: AtomicUsize,
    /// Set when a durable ledger opens, cleared when [`Self::reconcile_startup`]
    /// has run against a host that answered.
    reconcile_pending: AtomicBool,
    /// Retries spent since the ledger opened, capped at [`MAX_RECONCILE_RETRIES`].
    reconcile_attempts: AtomicU32,
    /// Serialises reconciles: startup and a later connect may race.
    reconcile_gate: Mutex<()>,
    /// `running` rows the last reconcile left alone because another host holds
    /// (or may hold) them: terminal id to the reason shown. Rebuilt on every
    /// reconcile, never persisted.
    elsewhere: Mutex<HashMap<String, &'static str>>,
}

impl Drop for SessionLedger {
    fn drop(&mut self) {
        self.view_dispatcher.shutdown();
        if let Some(writer) = &self.writer {
            writer.shutdown();
        }
    }
}

/// What a close needs to know about a session, from its ledger row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionBrief {
    pub launcher: String,
    pub repo_path: String,
    pub protected: bool,
}

impl SessionLedger {
    /// Creates an in-memory-only ledger (used by `TerminalSessions::default`
    /// in isolated unit tests so tests never touch `~/.config/gitpulse`).
    pub fn in_memory() -> Self {
        Self {
            path: None,
            state: Mutex::new(LedgerState {
                entries: Vec::new(),
                load_error: None,
                early_exits: std::collections::VecDeque::new(),
            }),
            writer: None,
            transcript_index: None,
            view_dispatcher: Arc::new(ViewDispatcher::default()),
            lifecycle: None,
            archive: None,
            repaired_on_open: AtomicUsize::new(0),
            reconcile_pending: AtomicBool::new(false),
            reconcile_attempts: AtomicU32::new(0),
            reconcile_gate: Mutex::new(()),
            elsewhere: Mutex::default(),
        }
    }

    /// Attaches an isolated [`conversation::TranscriptIndex`] to this ledger
    /// (used by tests to verify zero-scan projections and watcher degradation).
    #[cfg(test)]
    pub(crate) fn with_transcript_index(
        mut self,
        index: Arc<conversation::TranscriptIndex>,
    ) -> Self {
        self.transcript_index = Some(index);
        self
    }

    /// Opens the ledger at `crate::tool_config::default_config_dir()/terminal-sessions.v1.jsonl`,
    /// falling back to in-memory if no home/config directory exists.
    pub fn for_app() -> Self {
        match crate::tool_config::default_config_dir() {
            Some(dir) => Self::open(dir.join(SESSION_LEDGER_FILE)),
            None => Self::in_memory(),
        }
    }

    /// Opens (or initializes) a durable ledger backed by `path`.
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let lifecycle = path
            .parent()
            .map(|dir| RotatingJsonl::standard(dir.join(lifecycle::LIFECYCLE_FILE)));
        let archive = path
            .parent()
            .map(|dir| RotatingJsonl::standard(dir.join(lifecycle::ARCHIVE_FILE)));
        let mut trimmed_on_load = false;
        let (entries, load_error) = match load_entries(&path) {
            Ok((entries, evicted)) => {
                archive_evicted(archive.as_ref(), &evicted);
                trimmed_on_load = !evicted.is_empty();
                (entries, None)
            }
            Err(error) => {
                log::warn!(
                    target: "terminal",
                    "session ledger at {} could not be read: {error}",
                    path.display()
                );
                (Vec::new(), Some(error))
            }
        };
        let writer = Some(PersistCoordinator::start(path.clone()));
        let ledger = Self {
            path: Some(path),
            state: Mutex::new(LedgerState {
                entries,
                load_error,
                early_exits: std::collections::VecDeque::new(),
            }),
            writer,
            transcript_index: None,
            view_dispatcher: Arc::new(ViewDispatcher::default()),
            lifecycle,
            archive,
            repaired_on_open: AtomicUsize::new(0),
            reconcile_pending: AtomicBool::new(true),
            reconcile_attempts: AtomicU32::new(0),
            reconcile_gate: Mutex::new(()),
            elsewhere: Mutex::default(),
        };
        // Before anything can deliver an exit: rows an older build recorded
        // as clean for sessions whose outcome it never saw become offers.
        let repaired = ledger.repair_unobserved_exits();
        ledger.repaired_on_open.store(repaired, Ordering::Relaxed);
        if trimmed_on_load {
            // The evicted rows are archived now; rewriting the file keeps the
            // next open from archiving them a second time.
            let guard = ledger
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            ledger.persist_locked(&guard.entries);
        }
        ledger
    }

    /// Blocks until the latest queued ledger generation has been atomically
    /// written and synced to disk via `write_entries_atomically`.
    ///
    /// Called during application shutdown (`teardown`) and [`Self::mark_app_quit`]
    /// so no queued mutations are lost on clean exit. No-op for in-memory ledgers.
    pub fn flush(&self) {
        if let Some(writer) = &self.writer {
            writer.flush();
        }
    }

    /// Number of `write_entries_atomically` invocations completed by the
    /// background writer (tests).
    #[cfg(test)]
    pub(crate) fn persist_write_count(&self) -> usize {
        self.writer
            .as_ref()
            .map_or(0, |w| w.write_count.load(Ordering::Acquire))
    }

    fn transcript_index(&self) -> &Arc<conversation::TranscriptIndex> {
        self.transcript_index
            .as_ref()
            .unwrap_or_else(|| conversation::global_transcript_index())
    }

    /// Appends one record to the lifecycle log: `event` plus `fields` (a JSON
    /// object), stamped with the time and this app's pid (`app_pid`, never the
    /// session's process, which the host protocol does not report). Never
    /// fails or blocks the caller on an I/O error; an in-memory ledger records
    /// nothing.
    pub fn record_lifecycle(&self, event: &str, fields: serde_json::Value) {
        let Some(log) = &self.lifecycle else { return };
        let mut record = serde_json::Map::new();
        record.insert("ts_ms".into(), now_ms().into());
        record.insert("app_pid".into(), std::process::id().into());
        record.insert("event".into(), event.into());
        if let serde_json::Value::Object(extra) = fields {
            for (key, value) in extra {
                record.insert(key, clamp_field(value));
            }
        }
        match serde_json::to_string(&serde_json::Value::Object(record)) {
            Ok(line) => log.append(&line),
            Err(error) => {
                log::warn!(target: "terminal", "lifecycle record {event} not serialized: {error}");
            }
        }
    }

    /// Every retained lifecycle line, oldest first (tests and tooling).
    pub fn lifecycle_lines(&self) -> Vec<String> {
        self.lifecycle
            .as_ref()
            .map_or_else(Vec::new, RotatingJsonl::read_all)
    }

    /// Every retained archived row, oldest first (tests and tooling).
    pub fn archived_lines(&self) -> Vec<String> {
        self.archive
            .as_ref()
            .map_or_else(Vec::new, RotatingJsonl::read_all)
    }

    /// The launcher, repository and protection of the newest row for
    /// `terminal_id`, or `None` for a session this ledger never recorded.
    pub fn brief(&self, terminal_id: &str) -> Option<SessionBrief> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.entries.iter().rev().find_map(|entry| match entry {
            Entry::Valid(row) if row.terminal_id.as_deref() == Some(terminal_id) => {
                Some(SessionBrief {
                    launcher: row.launcher.clone(),
                    repo_path: row.repo_path.clone(),
                    // Only a live, unwithdrawn row protects: terminal ids
                    // repeat across restarts, and an old row that ended must
                    // never shield an unrelated session that reuses its id.
                    protected: row.protected
                        && !row.withdrawn
                        && row.end_state == SessionEndState::Running,
                })
            }
            _ => None,
        })
    }

    /// Whether `terminal_id` is protected from batch closes, agent closes and
    /// the load governor. A session the ledger does not know is not.
    pub fn is_protected(&self, terminal_id: &str) -> bool {
        self.brief(terminal_id).is_some_and(|brief| brief.protected)
    }

    /// Sets or clears the protected flag on the newest row for `terminal_id`.
    /// Returns whether the flag changed (false for an unknown session).
    pub fn set_protected(&self, terminal_id: &str, protected: bool) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut changed = false;
        for entry in guard.entries.iter_mut().rev() {
            let Entry::Valid(row) = entry else { continue };
            if row.terminal_id.as_deref() != Some(terminal_id) {
                continue;
            }
            if row.protected != protected {
                row.protected = protected;
                changed = true;
            }
            break;
        }
        if changed {
            self.persist_locked(&guard.entries);
        }
        changed
    }

    /// Notes which route asked for each of `terminal_ids` to be closed, in one
    /// write. Returns how many rows changed.
    pub fn set_closed_by_many(&self, terminal_ids: &[String], origin: KillOrigin) -> usize {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut changed = 0;
        for id in terminal_ids {
            let newest = guard
                .entries
                .iter_mut()
                .rev()
                .find_map(|entry| match entry {
                    Entry::Valid(row) if row.terminal_id.as_deref() == Some(id.as_str()) => {
                        Some(row)
                    }
                    _ => None,
                });
            if let Some(row) = newest {
                if row.closed_by != Some(origin) {
                    row.closed_by = Some(origin);
                    changed += 1;
                }
            }
        }
        if changed > 0 {
            self.persist_locked(&guard.entries);
        }
        changed
    }

    /// Notes which route asked for `terminal_id` to be closed. Returns whether
    /// a row changed; a session with no row has nowhere to carry it.
    pub fn set_closed_by(&self, terminal_id: &str, origin: KillOrigin) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut changed = false;
        for entry in guard.entries.iter_mut().rev() {
            let Entry::Valid(row) = entry else { continue };
            if row.terminal_id.as_deref() != Some(terminal_id) {
                continue;
            }
            if row.closed_by != Some(origin) {
                row.closed_by = Some(origin);
                changed = true;
            }
            break;
        }
        if changed {
            self.persist_locked(&guard.entries);
        }
        changed
    }

    /// The newest row recorded for the tab `terminal_id`.
    pub fn row_id_for_terminal(&self, terminal_id: &str) -> Option<String> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.entries.iter().rev().find_map(|entry| match entry {
            Entry::Valid(row) if row.terminal_id.as_deref() == Some(terminal_id) => {
                Some(row.row_id.clone())
            }
            _ => None,
        })
    }

    /// Path of the durable `.jsonl` file, or `None` when in-memory.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Records a newly spawned PTY tab (and withdraws `reopen_row_id` if this
    /// spawn is reopening a prior offer). Returns the new `row_id`.
    pub fn record_spawn(&self, spec: NewSessionRow) -> String {
        let row_id = mint_row_id();
        let launcher = normalize_launcher(&spec.launcher);
        let native_id = sanitize_native_id(&launcher, spec.native_id.as_deref());
        let mode = spec
            .mode
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_owned);
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut inherited_title: Option<String> = None;
        let mut inherited_pinned = false;
        let mut resumes_row_id: Option<String> = None;
        if let Some(reopen_id) = spec.reopen_row_id.as_deref() {
            // The old row (and its siblings) stay offered-in-waiting: the
            // newest-row rule hides them while this one runs, and they are
            // withdrawn only once the reopened session proves itself.
            for entry in &guard.entries {
                if let Entry::Valid(existing) = entry {
                    if existing.row_id == reopen_id {
                        inherited_title = existing.title.clone();
                        inherited_pinned = existing.title_pinned && inherited_title.is_some();
                    }
                }
            }
            resumes_row_id = Some(reopen_id.to_owned());
        }
        let row = StoredRow {
            v: LEDGER_SCHEMA_VERSION,
            row_id: row_id.clone(),
            terminal_id: Some(spec.terminal_id),
            launcher,
            native_id,
            repo_path: spec.repo_path,
            start_dir: spec.start_dir.filter(|s| !s.is_empty() && s != "."),
            cwd: spec.cwd,
            mode,
            started_at: now_ms(),
            ended_at: None,
            end_state: SessionEndState::Running,
            signal: None,
            exit_code: None,
            last_error: None,
            title: inherited_title,
            title_pinned: inherited_pinned,
            withdrawn: false,
            closed_by: None,
            protected: false,
            resume_unconfirmed: resumes_row_id.is_some(),
            resumes_row_id,
            parent_row_id: spec.parent_row_id,
        };
        let spawned_launcher = row.launcher.clone();
        let spawned_repo = row.repo_path.clone();
        let spawned_terminal = row.terminal_id.clone();
        guard.entries.push(Entry::Valid(Box::new(row)));
        let evicted = enforce_bound(&mut guard.entries);
        self.persist_locked(&guard.entries);
        let early = spawned_terminal.as_deref().and_then(|id| {
            let at = guard.early_exits.iter().position(|e| e.terminal_id == id)?;
            guard.early_exits.remove(at)
        });
        drop(guard);
        if let (Some(early), Some(id)) = (early, spawned_terminal.as_deref()) {
            // The session already ended: record it now, as if in order.
            self.record_exit(id, early.facts());
        }
        archive_evicted(self.archive.as_ref(), &evicted);
        self.record_lifecycle(
            "spawn",
            serde_json::json!({
                "session_id": spawned_terminal,
                "row_id": row_id,
                "launcher": spawned_launcher,
                "repo": spawned_repo,
            }),
        );
        row_id
    }

    /// Updates the stabilized live or user-renamed session title for `terminal_id`.
    /// Returns `(changed_on_disk, offer_view_changed)` so live running updates do
    /// not churn disk when unchanged or emit unnecessary recovery-banner events.
    pub fn set_title(
        &self,
        terminal_id: &str,
        title: Option<&str>,
        user_named: bool,
    ) -> (bool, bool) {
        let normalized = title
            .map(crate::alerts::scan::sanitize_osc_title)
            .filter(|t| !t.is_empty());
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut changed = false;
        let mut offer_changed = false;
        for entry in guard.entries.iter_mut().rev() {
            let Entry::Valid(row) = entry else { continue };
            if row.terminal_id.as_deref() != Some(terminal_id) {
                continue;
            }
            if !user_named && row.title_pinned && row.title.is_some() {
                return (false, false);
            }
            let next_pinned = user_named && normalized.is_some();
            if row.title != normalized || row.title_pinned != next_pinned {
                row.title = normalized;
                row.title_pinned = next_pinned;
                changed = true;
                offer_changed = !row.withdrawn && is_offer_end_state(row.end_state);
            }
            break;
        }
        if changed {
            self.persist_locked(&guard.entries);
        }
        (changed, offer_changed)
    }

    /// Resolves the best known session title for `terminal_id` by combining a
    /// live host `OSC 0`/`OSC 2` title with the durable ledger's stored (or
    /// user-pinned) title, syncing new host titles into the ledger row.
    pub fn resolved_title_for_terminal(
        &self,
        terminal_id: &str,
        live_title: Option<&str>,
    ) -> Option<String> {
        let live_clean = live_title
            .map(crate::alerts::scan::sanitize_osc_title)
            .filter(|t| !t.is_empty());
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut persist = false;
        let mut resolved: Option<String> = None;
        for entry in guard.entries.iter_mut().rev() {
            let Entry::Valid(row) = entry else { continue };
            if row.terminal_id.as_deref() != Some(terminal_id) {
                continue;
            }
            if row.title_pinned && row.title.is_some() {
                resolved = row.title.clone();
            } else if let Some(ref fresh) = live_clean {
                if row.title.as_deref() != Some(fresh.as_str()) {
                    row.title = Some(fresh.clone());
                    persist = true;
                }
                resolved = Some(fresh.clone());
            } else {
                resolved = row.title.clone();
            }
            break;
        }
        if persist {
            self.persist_locked(&guard.entries);
        }
        resolved.or(live_clean)
    }

    /// Associates a validated conversation UUID (from hook `SessionStart` /
    /// `AgentSessionMeta`) with a running or ended tab row.
    pub fn bind_native_id(&self, terminal_id: &str, agent: &str, conversation_id: &str) -> bool {
        if !terminal_command::is_canonical_uuid(conversation_id) {
            return false;
        }
        let normalized_id = conversation_id.trim().to_ascii_lowercase();
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut changed = false;
        let mut confirmed: Option<String> = None;
        for entry in guard.entries.iter_mut().rev() {
            let Entry::Valid(row) = entry else { continue };
            if row.terminal_id.as_deref() != Some(terminal_id) {
                continue;
            }
            if row.launcher == "shell" {
                row.launcher = normalize_launcher(agent);
            }
            if row.native_id.as_deref() != Some(normalized_id.as_str()) {
                row.native_id = Some(normalized_id);
                changed = true;
            }
            // SessionStart fired: the agent is alive, whether or not the id moved.
            if row.resume_unconfirmed {
                confirmed = Some(row.row_id.clone());
            }
            break;
        }
        if let Some(id) = confirmed {
            changed |= confirm_reopen(&mut guard.entries, &id);
        }
        if changed {
            self.persist_locked(&guard.entries);
        }
        changed
    }

    /// Marks a tab closed by explicit user action (`cmd_terminal_kill`) as
    /// cleanly withdrawn so it is never offered for reopen.
    pub fn mark_user_closed(&self, terminal_id: &str) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = now_ms();
        let mut changed = false;
        let mut confirmed: Option<String> = None;
        for entry in guard.entries.iter_mut().rev() {
            let Entry::Valid(row) = entry else { continue };
            if row.terminal_id.as_deref() != Some(terminal_id) {
                continue;
            }
            if !row.withdrawn || row.end_state != SessionEndState::ExitedClean {
                row.end_state = SessionEndState::ExitedClean;
                row.withdrawn = true;
                if row.ended_at.is_none() {
                    row.ended_at = Some(now);
                }
                changed = true;
            }
            if row.resume_unconfirmed {
                confirmed = Some(row.row_id.clone());
            }
            break;
        }
        if let Some(id) = confirmed {
            changed |= confirm_reopen(&mut guard.entries, &id);
        }
        if changed {
            self.persist_locked(&guard.entries);
        }
        changed
    }

    /// Marks a tab GitPulse closed on the person's click to give its memory back
    /// (`sysload::activity::park`) as [`SessionEndState::AppQuit`], so it is
    /// offered for reopening with its conversation resumed and the hangup
    /// that follows cannot overwrite it ([`Self::record_exit`] never does).
    /// Unlike [`Self::mark_user_closed`] it is never withdrawn: a parked
    /// session is meant to come back. Returns whether a row changed.
    pub fn mark_parked(&self, terminal_id: &str) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = now_ms();
        let mut changed = false;
        let mut confirmed: Option<String> = None;
        for entry in guard.entries.iter_mut().rev() {
            let Entry::Valid(row) = entry else { continue };
            if row.terminal_id.as_deref() != Some(terminal_id) {
                continue;
            }
            row.end_state = SessionEndState::AppQuit;
            row.withdrawn = false;
            row.ended_at = Some(now);
            ensure_agy_fallback(row);
            changed = true;
            if row.resume_unconfirmed {
                confirmed = Some(row.row_id.clone());
            }
            break;
        }
        if let Some(id) = confirmed {
            confirm_reopen(&mut guard.entries, &id);
        }
        if changed {
            self.persist_locked(&guard.entries);
        }
        changed
    }

    /// Marks every non-withdrawn `Running` row as [`SessionEndState::AppQuit`]
    /// synchronously and flushes to disk before teardown sends `SIGHUP`.
    pub fn mark_app_quit(&self) -> usize {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = now_ms();
        let mut count = 0;
        // A reopened session still running at quit is alive: it becomes the
        // one offer for its conversation and the row it reopened goes.
        let alive: Vec<String> = guard
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Valid(row)
                    if row.resume_unconfirmed
                        && !row.withdrawn
                        && row.end_state == SessionEndState::Running =>
                {
                    Some(row.row_id.clone())
                }
                _ => None,
            })
            .collect();
        let mut settled = false;
        for id in alive {
            settled |= confirm_reopen(&mut guard.entries, &id);
        }
        settled |= settle_reopens(&mut guard.entries, now);
        for entry in &mut guard.entries {
            let Entry::Valid(row) = entry else { continue };
            if row.withdrawn || row.end_state != SessionEndState::Running {
                continue;
            }
            row.end_state = SessionEndState::AppQuit;
            row.ended_at = Some(now);
            ensure_agy_fallback(row);
            count += 1;
        }
        if count > 0 || settled {
            self.persist_locked(&guard.entries);
        }
        drop(guard);
        // S2-03 contract: AppQuit rows must be durable on disk before teardown
        // sends SIGHUP to child PTYs.
        self.flush();
        count
    }

    /// Whether the startup reconcile still has to complete.
    pub fn reconcile_pending(&self) -> bool {
        self.reconcile_pending.load(Ordering::Acquire)
    }

    /// Held for the length of one reconcile so two cannot interleave.
    pub fn reconcile_gate(&self) -> MutexGuard<'_, ()> {
        self.reconcile_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether a reconcile retry may run now: one is still owed and fewer than
    /// [`MAX_RECONCILE_RETRIES`] were spent. Spends one when it says yes.
    pub fn begin_reconcile_retry(&self) -> bool {
        self.reconcile_pending()
            && self
                .reconcile_attempts
                .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                    (n < MAX_RECONCILE_RETRIES).then_some(n + 1)
                })
                .is_ok()
    }

    /// Settles unconfirmed reopens as of `now` and persists a change.
    #[cfg(test)]
    pub(crate) fn settle_reopens_at(&self, now: u64) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let changed = settle_reopens(&mut guard.entries, now);
        if changed {
            self.persist_locked(&guard.entries);
        }
        changed
    }

    /// Rewrites every row shaped like an exit nobody observed into
    /// [`SessionEndState::Lost`], and returns how many it changed.
    ///
    /// Before exits carried their facts, the synthetic exit a dead host's
    /// sessions get (no code, no signal, not reaped) was recorded as a clean
    /// exit, which is never offered. Such a row is `ExitedClean`, not
    /// withdrawn, with neither an exit code nor a signal: a user Close is
    /// withdrawn, and a reaped exit always has a code or a signal
    /// (`finalize_pty_session`). Idempotent: a repaired row is `Lost`.
    pub fn repair_unobserved_exits(&self) -> usize {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut repaired = 0;
        for entry in &mut guard.entries {
            let Entry::Valid(row) = entry else { continue };
            if row.end_state == SessionEndState::ExitedClean
                && !row.withdrawn
                && row.exit_code.is_none()
                && row.signal.is_none()
            {
                row.end_state = SessionEndState::Lost;
                row.last_error = Some(REPAIRED_UNOBSERVED_EXIT.to_owned());
                row.ended_at.get_or_insert_with(now_ms);
                ensure_agy_fallback(row);
                repaired += 1;
            }
        }
        if repaired > 0 {
            self.persist_locked(&guard.entries);
        }
        repaired
    }

    /// Records how the session `terminal_id` ended.
    ///
    /// Classification, in order:
    /// - A row already `AppQuit` or withdrawn is never overwritten: the
    ///   `SIGHUP` after [`Self::mark_app_quit`] or a Close must not undo it
    ///   (`S2-03`). A `Lost` row is never overwritten either; it only gains
    ///   `last_error` when it has none.
    /// - GitPulse never observed how it ended (`!reaped` and no signal, as for
    ///   the exit a dead host's sessions get): a row whose close was a
    ///   [`is_deliberate_close`] is withdrawn, anything else is `Lost` so it
    ///   is offered for reopening, with `error` as `last_error`.
    /// - GitPulse ended it and says why (`ended_by_gitpulse` with an `error`:
    ///   its own reader failed) and nobody deliberately closed it: `Lost` too.
    /// - Otherwise the outcome was observed: GitPulse ended it, withdrawn;
    ///   a signal, `ExitedSignal`; else `ExitedClean`.
    pub fn record_exit(&self, terminal_id: &str, facts: ExitFacts<'_>) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = now_ms();
        let signal = facts.signal.map(str::trim).filter(|s| !s.is_empty());
        let error = facts.error.map(str::trim).filter(|e| !e.is_empty());
        let mut changed = false;
        // A reopened session that lived long enough is confirmed before the
        // exit is classified, so only an early exit can fail the reopen.
        settle_reopens(&mut guard.entries, now);
        let mut reopen: Option<(String, bool, String)> = None;
        let mut matched = false;
        for entry in guard.entries.iter_mut().rev() {
            let Entry::Valid(row) = entry else { continue };
            if row.terminal_id.as_deref() != Some(terminal_id) {
                continue;
            }
            matched = true;
            if row.resume_unconfirmed {
                let detail = if let Some(e) = error {
                    e.to_owned()
                } else if let Some(sig) = signal {
                    format!("was killed by signal {sig}")
                } else if let Some(code) = facts.exit_code {
                    format!("exited with code {code}")
                } else {
                    "ended without a known outcome".to_owned()
                };
                let secs = now.saturating_sub(row.started_at) / 1000;
                let deliberate = row.closed_by.is_some_and(is_deliberate_close);
                reopen = Some((
                    row.row_id.clone(),
                    deliberate,
                    format!("Reopen failed: {} {detail} after {secs} s.", row.launcher),
                ));
            }
            if row.end_state == SessionEndState::Lost {
                if row.last_error.is_none() && !row.withdrawn {
                    row.last_error = error.map(str::to_owned);
                    changed = row.last_error.is_some();
                }
                break;
            }
            if row.end_state == SessionEndState::AppQuit || row.withdrawn {
                return false;
            }
            let deliberate = row.closed_by.is_some_and(is_deliberate_close);
            let observed = facts.reaped || signal.is_some();
            let unknown = (!observed && !deliberate)
                || (facts.ended_by_gitpulse && error.is_some() && !deliberate);
            if unknown {
                row.end_state = SessionEndState::Lost;
                row.last_error = Some(error.unwrap_or(UNOBSERVED_EXIT).to_owned());
                ensure_agy_fallback(row);
            } else if facts.ended_by_gitpulse || !observed {
                row.end_state = SessionEndState::ExitedClean;
                row.withdrawn = true;
            } else if let Some(sig) = signal {
                row.end_state = SessionEndState::ExitedSignal;
                row.signal = Some(sig.to_owned());
                ensure_agy_fallback(row);
            } else {
                row.end_state = SessionEndState::ExitedClean;
            }
            row.ended_at = Some(now);
            row.exit_code = facts.exit_code;
            changed = true;
            break;
        }
        if !matched {
            // Its row is not written yet: hold the exit for `record_spawn`.
            guard
                .early_exits
                .retain(|early| early.terminal_id != terminal_id);
            if guard.early_exits.len() >= MAX_EARLY_EXITS {
                guard.early_exits.pop_front();
            }
            guard.early_exits.push_back(EarlyExit {
                terminal_id: terminal_id.to_owned(),
                ended_by_gitpulse: facts.ended_by_gitpulse,
                exit_code: facts.exit_code,
                signal: signal.map(str::to_owned),
                error: error.map(str::to_owned),
                reaped: facts.reaped,
            });
        }
        if let Some((id, deliberate, why)) = reopen {
            changed |= if deliberate {
                confirm_reopen(&mut guard.entries, &id)
            } else {
                fail_reopen(&mut guard.entries, &id, &why)
            };
        }
        if changed {
            self.persist_locked(&guard.entries);
        }
        changed
    }

    /// Startup reconciliation: any non-withdrawn `Running` row whose
    /// `terminal_id` is absent from `live_terminal_ids` (left behind by
    /// `SIGKILL`, crash, or reboot) transitions to [`SessionEndState::Lost`].
    pub fn reconcile_startup(&self, live_terminal_ids: &HashSet<String>) -> usize {
        self.reconcile_startup_with(live_terminal_ids, &ForeignHolds::default())
    }

    /// [`Self::reconcile_startup`] that also knows what older hosts hold: a row
    /// one of them lists is alive, and with an older host that could not be
    /// asked every other `running` row is unverified, not lost. Both stay
    /// `running` and are shown non-resumable by the view.
    pub fn reconcile_startup_with(
        &self,
        live_terminal_ids: &HashSet<String>,
        foreign: &ForeignHolds,
    ) -> usize {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = now_ms();
        let mut count = 0;
        // A reopen that outlived the window before the crash is confirmed; one
        // that did not, and is no longer live, fails below and the old offer
        // stands, so exactly one row offers the conversation either way.
        if settle_reopens(&mut guard.entries, now) {
            count += 1;
        }
        let mut elsewhere: HashMap<String, &'static str> = HashMap::new();
        for entry in &mut guard.entries {
            let Entry::Valid(row) = entry else { continue };
            if row.withdrawn || row.end_state != SessionEndState::Running {
                continue;
            }
            let still_alive = row
                .terminal_id
                .as_deref()
                .is_some_and(|id| live_terminal_ids.contains(id));
            if still_alive {
                continue;
            }
            if let Some(id) = row.terminal_id.as_deref() {
                if foreign.held.contains(id) {
                    elsewhere.insert(id.to_owned(), OLDER_HOST_REASON);
                    continue;
                }
                if foreign.unverified {
                    elsewhere.insert(id.to_owned(), UNVERIFIED_HOST_REASON);
                    continue;
                }
            }
            row.end_state = SessionEndState::Lost;
            row.ended_at = Some(now);
            ensure_agy_fallback(row);
            count += 1;
        }
        if settle_reopens(&mut guard.entries, now) {
            count += 1;
        }
        if count > 0 {
            self.persist_locked(&guard.entries);
        }
        *self
            .elsewhere
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = elsewhere;
        self.reconcile_pending.store(false, Ordering::Release);
        self.reconcile_attempts.store(0, Ordering::Release);
        // Rows repaired while opening count as changed the first time, so the
        // caller emits the view for them too.
        count + self.repaired_on_open.swap(0, Ordering::Relaxed)
    }

    /// Withdraws a valid recovery offer or removes a corrupt `Unreadable` row.
    /// The only way a non-reopened recovery offer disappears from the UI (`S2-05`).
    pub fn dismiss(&self, row_id: &str) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.entries.len();
        let mut changed = false;
        guard.entries.retain(|entry| match entry {
            Entry::Corrupt { row_id: id, .. } | Entry::UnsupportedVersion { row_id: id, .. } => {
                if id == row_id {
                    changed = true;
                    false
                } else {
                    true
                }
            }
            Entry::Valid(_) => true,
        });
        if guard.entries.len() != before {
            changed = true;
        }
        for entry in &mut guard.entries {
            if let Entry::Valid(row) = entry {
                if row.row_id == row_id && !row.withdrawn {
                    row.withdrawn = true;
                    row.last_error = None;
                    changed = true;
                }
            }
        }
        if changed {
            self.persist_locked(&guard.entries);
        }
        changed
    }

    /// Attaches a per-row error when Reopen fails (e.g., gone `cwd`) without
    /// withdrawing the row so it stays listed (`S2-03`).
    pub fn record_reopen_failure(&self, row_id: &str, error: String) -> Option<SessionLedgerOffer> {
        let row = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut updated: Option<StoredRow> = None;
            for entry in &mut guard.entries {
                let Entry::Valid(row) = entry else { continue };
                if row.row_id == row_id && !row.withdrawn {
                    row.last_error = Some(error.clone());
                    updated = Some(row.as_ref().clone());
                    break;
                }
            }
            let row = updated?;
            self.persist_locked(&guard.entries);
            row
        };
        let index = self.transcript_index();
        let snap = index.snapshot();
        Some(project_valid_row(&row, |prov, sid| {
            conversation::check_session_resumability_with(
                prov,
                Some(sid),
                Path::new(&row.cwd),
                |p, s| {
                    if !snap.degraded {
                        snap.lookup_provider(p, s)
                    } else {
                        index.probe_on_demand(p, s)
                    }
                },
            )
        }))
    }

    /// Verifies right now whether `row_id` can be reopened (`check_reopen`
    /// with an injected transcript probe for deterministic testing).
    pub(crate) fn check_reopen_with<F>(
        &self,
        row_id: &str,
        mut probe: F,
    ) -> Result<SessionReopenCheck, String>
    where
        F: FnMut(&str, &str) -> conversation::Transcript,
    {
        enum Target {
            Corrupt(SessionLedgerOffer),
            Valid(StoredRow),
        }
        let target = {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut found = None;
            for entry in &guard.entries {
                match entry {
                    Entry::Corrupt {
                        row_id: id, detail, ..
                    }
                    | Entry::UnsupportedVersion {
                        row_id: id, detail, ..
                    } if id == row_id => {
                        found = Some(Target::Corrupt(project_corrupt_row(id, detail)));
                        break;
                    }
                    Entry::Valid(row) if row.row_id == row_id && !row.withdrawn => {
                        found = Some(Target::Valid(row.as_ref().clone()));
                        break;
                    }
                    _ => {}
                }
            }
            found
        };

        let Some(target) = target else {
            return Err(format!("Session ledger row {row_id:?} was not found."));
        };

        let mut row = match target {
            Target::Corrupt(offer) => return Ok(SessionReopenCheck { offer }),
            Target::Valid(row) => row,
        };

        // Run filesystem / index checks outside `self.state` so concurrent
        // spawns and exits never stall on reopen verification.
        let check = conversation::check_session_resumability_with(
            &row.launcher,
            row.native_id.as_deref(),
            Path::new(&row.cwd),
            |prov, sid| probe(prov, sid),
        );

        let next_error = if !check.resumable {
            check.reason.clone()
        } else {
            None
        };
        if row.last_error != next_error {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut dirty = false;
            for entry in &mut guard.entries {
                if let Entry::Valid(stored) = entry {
                    if stored.row_id == row_id && !stored.withdrawn {
                        if stored.last_error != next_error {
                            stored.last_error = next_error.clone();
                            dirty = true;
                        }
                        row = stored.as_ref().clone();
                        break;
                    }
                }
            }
            if dirty {
                self.persist_locked(&guard.entries);
            }
        }
        Ok(SessionReopenCheck {
            offer: project_valid_row_with_status(&row, check),
        })
    }

    /// Verifies right now whether `row_id` can be reopened. Uses the in-memory
    /// [`conversation::TranscriptIndex`] when healthy, and falls back to an
    /// explicit on-demand disk probe when the watcher reports degraded state.
    pub fn check_reopen(&self, row_id: &str) -> Result<SessionReopenCheck, String> {
        let index = self.transcript_index();
        let snap = index.snapshot();
        if !snap.degraded {
            self.check_reopen_with(row_id, |provider, sid| snap.lookup_provider(provider, sid))
        } else {
            self.check_reopen_with(row_id, |provider, sid| index.probe_on_demand(provider, sid))
        }
    }

    /// Projects the durable ledger with an injected transcript probe (for tests).
    ///
    /// Releases `self.state` before running transcript lookups or `cwd.is_dir()`
    /// checks so concurrent terminal spawns, exits, and protection updates never
    /// stall behind view projection.
    pub(crate) fn view_with<F>(&self, mut probe: F) -> SessionLedgerView
    where
        F: FnMut(&str, &str) -> conversation::Transcript,
    {
        let (entries, load_error) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if settle_reopens(&mut guard.entries, now_ms()) {
                self.persist_locked(&guard.entries);
            }
            (guard.entries.clone(), guard.load_error.clone())
        };
        // Rows an unconfirmed reopen is standing in for: hidden while it runs
        // even when they name no conversation (agy's continue sentinel).
        let reopening: HashSet<&str> = entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Valid(row) if row.resume_unconfirmed && !row.withdrawn => {
                    row.resumes_row_id.as_deref()
                }
                _ => None,
            })
            .collect();
        let elsewhere = self
            .elsewhere
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut offers = Vec::new();
        if let Some(err) = &load_error {
            offers.push(project_corrupt_row("corrupt-ledger-file", err));
        }
        // Cache repeated (provider, session_id) transcript lookups within one view build.
        let mut cache: HashMap<(String, String), conversation::Transcript> = HashMap::new();
        // One offer per conversation: the newest row of any state wins, and a
        // conversation that is running again offers nothing. A conversation
        // continued in a later tab that then ended cleanly, or was closed,
        // must not be offered again from an older row.
        let mut taken: HashSet<(String, String)> = entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Valid(row)
                    if !row.withdrawn && row.end_state == SessionEndState::Running =>
                {
                    conversation_key(row)
                }
                _ => None,
            })
            .collect();
        for entry in entries.iter().rev() {
            match entry {
                Entry::Corrupt { row_id, detail, .. }
                | Entry::UnsupportedVersion { row_id, detail, .. } => {
                    offers.push(project_corrupt_row(row_id, detail));
                }
                Entry::Valid(row) => {
                    // Claimed before the offer test, so a newer row that is
                    // not an offer still hides every older one.
                    if is_failed_reopen(row) {
                        continue;
                    }
                    // Alive on a host this one is not: shown, never reopenable
                    // (a second copy would resume the same conversation twice).
                    if !row.withdrawn && row.end_state == SessionEndState::Running {
                        if let Some(reason) =
                            row.terminal_id.as_deref().and_then(|id| elsewhere.get(id))
                        {
                            offers.push(project_valid_row_with_status(
                                row,
                                conversation::ProviderResumability {
                                    resumable: false,
                                    reason: Some((*reason).to_owned()),
                                },
                            ));
                            continue;
                        }
                    }
                    let newest = conversation_key(row).is_none_or(|key| taken.insert(key));
                    if !newest
                        || reopening.contains(row.row_id.as_str())
                        || row.withdrawn
                        || !is_offer_end_state(row.end_state)
                    {
                        continue;
                    }
                    let offer = project_valid_row(row, |prov, sid| {
                        conversation::check_session_resumability_with(
                            prov,
                            Some(sid),
                            Path::new(&row.cwd),
                            |p, s| {
                                let key = (p.to_owned(), s.to_owned());
                                if let Some(hit) = cache.get(&key) {
                                    return clone_transcript(hit);
                                }
                                let fresh = probe(p, s);
                                cache.insert(key, clone_transcript(&fresh));
                                fresh
                            },
                        )
                    });
                    offers.push(offer);
                }
            }
        }
        let reopenable_count = offers.iter().filter(|o| o.resumable).count();
        let unreadable_count = offers
            .iter()
            .filter(|o| o.end_state == SessionEndState::Unreadable)
            .count();
        SessionLedgerView {
            offers,
            reopenable_count,
            unreadable_count,
            reconcile_pending: self.reconcile_pending(),
        }
    }

    /// Projects the durable ledger against the in-memory
    /// [`conversation::TranscriptIndex`] snapshot without scanning disk when
    /// the watcher is healthy (falling back to on-demand probing when degraded).
    pub fn view(&self) -> SessionLedgerView {
        let index = self.transcript_index();
        let snap = index.snapshot();
        if !snap.degraded {
            self.view_with(|provider, sid| snap.lookup_provider(provider, sid))
        } else {
            self.view_with(|provider, sid| index.probe_on_demand(provider, sid))
        }
    }

    /// Binds a type-erased view emitter and starts the coalesced background
    /// view dispatcher, subscribing to [`conversation::TranscriptIndex`] updates
    /// so external transcript creations/deletions refresh the recovery view.
    pub(crate) fn bind_view_dispatcher(self: &Arc<Self>, emitter: ViewEmitter) {
        let (need_start, need_subscribe) = {
            let mut st = self
                .view_dispatcher
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.emitter = Some(emitter);
            let start = !st.started && !st.shutdown;
            if start {
                st.started = true;
            }
            let subscribe = !st.subscribed_index;
            if subscribe {
                st.subscribed_index = true;
            }
            (start, subscribe)
        };
        if need_start {
            let weak_ledger: Weak<SessionLedger> = Arc::downgrade(self);
            let dispatcher = Arc::clone(&self.view_dispatcher);
            match crate::supervisor::spawn_one_of_many(
                "session-ledger-view",
                "session ledger view dispatcher",
                move || {
                    run_view_dispatch_loop(&dispatcher, &weak_ledger);
                },
            ) {
                Ok(join) => {
                    *self
                        .view_dispatcher
                        .handle
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(join);
                }
                Err(error) => {
                    log::warn!(
                        target: "terminal",
                        "session ledger view dispatcher did not start: {error}"
                    );
                    let mut st = self
                        .view_dispatcher
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.started = false;
                }
            }
        }
        if need_subscribe {
            let weak_dispatcher = Arc::downgrade(&self.view_dispatcher);
            self.transcript_index().subscribe(Arc::new(move || {
                if let Some(dispatcher) = weak_dispatcher.upgrade() {
                    let mut st = dispatcher
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !st.shutdown && st.emitter.is_some() {
                        st.requested_gen = st.requested_gen.saturating_add(1);
                        st.prebuilt = None;
                        dispatcher.wake.notify_one();
                    }
                }
            }));
        }
    }

    /// Signals the background view dispatcher to coalesce and emit a fresh
    /// [`SessionLedgerView`]. Non-blocking.
    pub(crate) fn notify_view_changed(self: &Arc<Self>) {
        let mut st = self
            .view_dispatcher
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.requested_gen = st.requested_gen.saturating_add(1);
        st.prebuilt = None;
        self.view_dispatcher.wake.notify_one();
    }

    /// Signals the background view dispatcher with an already-built
    /// [`SessionLedgerView`] snapshot (avoiding a redundant `view()` rebuild
    /// unless a newer generation supersedes it). Non-blocking.
    pub(crate) fn notify_view_snapshot(self: &Arc<Self>, snapshot: SessionLedgerView) {
        let mut st = self
            .view_dispatcher
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let gen = st.requested_gen.saturating_add(1);
        st.requested_gen = gen;
        st.prebuilt = Some((gen, snapshot));
        self.view_dispatcher.wake.notify_one();
    }

    /// Binds `app` as the `SESSION_LEDGER_EVENT` emitter for this ledger's
    /// background view dispatcher and subscribes to transcript index updates.
    #[cfg(feature = "gui")]
    pub fn bind_view_emitter<R: tauri::Runtime>(self: &Arc<Self>, app: &tauri::AppHandle<R>) {
        let handle = app.clone();
        self.bind_view_dispatcher(Arc::new(move |snapshot| {
            use tauri::Emitter as _;
            if let Err(error) = handle.emit(SESSION_LEDGER_EVENT, snapshot) {
                log::warn!(target: "terminal", "failed to emit {SESSION_LEDGER_EVENT}: {error}");
            }
        }));
    }

    /// Schedules a coalesced background `SESSION_LEDGER_EVENT` emission on
    /// `app`. Never blocks the caller on view projection or disk I/O.
    #[cfg(feature = "gui")]
    pub fn schedule_view_emit<R: tauri::Runtime>(self: &Arc<Self>, app: &tauri::AppHandle<R>) {
        self.bind_view_emitter(app);
        self.notify_view_changed();
    }

    /// Schedules a coalesced background `SESSION_LEDGER_EVENT` emission using
    /// an already-built `snapshot` (avoiding a second `view()` call).
    #[cfg(feature = "gui")]
    pub fn schedule_view_emit_with_snapshot<R: tauri::Runtime>(
        self: &Arc<Self>,
        app: &tauri::AppHandle<R>,
        snapshot: SessionLedgerView,
    ) {
        self.bind_view_emitter(app);
        self.notify_view_snapshot(snapshot);
    }

    /// Emits `SESSION_LEDGER_EVENT` to all webview listeners via the coalesced
    /// background view dispatcher (non-blocking).
    #[cfg(feature = "gui")]
    pub fn emit_view<R: tauri::Runtime>(self: &Arc<Self>, app: &tauri::AppHandle<R>) {
        self.schedule_view_emit(app);
    }

    /// Raw snapshot helper for tests checking exact persisted `end_state`.
    #[cfg(test)]
    fn raw_states(&self) -> Vec<(String, SessionEndState, bool)> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entries
            .iter()
            .map(|entry| match entry {
                Entry::Valid(r) => (r.row_id.clone(), r.end_state, r.withdrawn),
                Entry::Corrupt { row_id, .. } | Entry::UnsupportedVersion { row_id, .. } => {
                    (row_id.clone(), SessionEndState::Unreadable, false)
                }
            })
            .collect()
    }

    /// Enqueues the latest entries snapshot for the background ledger writer.
    /// Returns immediately without waiting on `file.sync_all()`.
    fn persist_locked(&self, entries: &[Entry]) {
        let Some(writer) = &self.writer else {
            return;
        };
        writer.enqueue(entries);
    }
}

fn run_view_dispatch_loop(dispatcher: &Arc<ViewDispatcher>, weak_ledger: &Weak<SessionLedger>) {
    loop {
        let (target_gen, prebuilt, emitter) = {
            let mut st = dispatcher
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while st.requested_gen <= st.dispatched_gen && !st.shutdown {
                st = dispatcher
                    .wake
                    .wait(st)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            if st.shutdown {
                break;
            }
            // Brief coalescing wait so bursts of spawns, exits, or transcript
            // watcher events collapse into one view projection and emit.
            let deadline = std::time::Instant::now() + VIEW_DISPATCH_COALESCE;
            loop {
                if st.shutdown {
                    return;
                }
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let (next_st, timeout) = dispatcher
                    .wake
                    .wait_timeout(st, remaining)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st = next_st;
                if timeout.timed_out() {
                    break;
                }
            }
            if st.shutdown {
                break;
            }
            let gen = st.requested_gen;
            let prebuilt = st
                .prebuilt
                .take()
                .and_then(|(snap_gen, snap)| (snap_gen == gen).then_some(snap));
            let emitter = st.emitter.clone();
            (gen, prebuilt, emitter)
        };

        if let Some(emitter) = emitter {
            let view = match prebuilt {
                Some(snap) => Some(snap),
                None => weak_ledger.upgrade().map(|ledger| ledger.view()),
            };
            if let Some(view) = view {
                emitter(view);
            } else {
                break;
            }
        }

        let mut st = dispatcher
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.dispatched_gen = st.dispatched_gen.max(target_gen);
    }
}

fn clone_transcript(t: &conversation::Transcript) -> conversation::Transcript {
    match t {
        conversation::Transcript::Found => conversation::Transcript::Found,
        conversation::Transcript::Absent => conversation::Transcript::Absent,
        conversation::Transcript::Unknown(why) => conversation::Transcript::Unknown(why.clone()),
    }
}

/// The reopened session `new_row_id` is alive: clear its flag and withdraw
/// the row it reopened plus every other non-running row for the same
/// conversation, so nothing offers it a second time. Returns whether it
/// changed anything.
fn confirm_reopen(entries: &mut [Entry], new_row_id: &str) -> bool {
    let mut old_id = None;
    let mut key = None;
    for entry in entries.iter_mut() {
        let Entry::Valid(row) = entry else { continue };
        if row.row_id == new_row_id && row.resume_unconfirmed {
            row.resume_unconfirmed = false;
            old_id = row.resumes_row_id.take();
            key = conversation_key(row);
            break;
        }
    }
    let Some(old_id) = old_id else { return false };
    for entry in entries.iter_mut() {
        let Entry::Valid(other) = entry else { continue };
        let sibling = other.end_state != SessionEndState::Running
            && key.is_some()
            && conversation_key(other) == key;
        if !other.withdrawn && (other.row_id == old_id || sibling) && other.row_id != new_row_id {
            other.withdrawn = true;
            other.last_error = None;
        }
    }
    true
}

/// The reopened session `new_row_id` ended before proving itself: withdraw it
/// (it is not a second offer), keep it marked as a failed reopen so it does
/// not hide the conversation, and put `why` on the row that is still offered.
fn fail_reopen(entries: &mut [Entry], new_row_id: &str, why: &str) -> bool {
    let mut old_id = None;
    for entry in entries.iter_mut() {
        let Entry::Valid(row) = entry else { continue };
        if row.row_id == new_row_id && row.resume_unconfirmed {
            row.resume_unconfirmed = false;
            row.withdrawn = true;
            row.last_error = Some(why.to_owned());
            old_id = row.resumes_row_id.clone();
            break;
        }
    }
    let Some(old_id) = old_id else { return false };
    for entry in entries.iter_mut() {
        let Entry::Valid(old) = entry else { continue };
        if old.row_id == old_id && !old.withdrawn {
            old.last_error = Some(why.to_owned());
        }
    }
    true
}

/// A row that reopened another and was withdrawn without being confirmed.
fn is_failed_reopen(row: &StoredRow) -> bool {
    row.resumes_row_id.is_some() && !row.resume_unconfirmed
}

/// Settles every unconfirmed reopen as of `now`, lazily (there is no timer):
/// a running one alive for [`REOPEN_SURVIVAL_MS`] is confirmed, one someone
/// already withdrew is confirmed (a person finished with it), and one that is
/// no longer running (a reboot's `Lost`, a stray exit) failed.
fn settle_reopens(entries: &mut [Entry], now: u64) -> bool {
    let pending: Vec<(String, bool, bool, u64)> = entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Valid(row) if row.resume_unconfirmed => Some((
                row.row_id.clone(),
                row.withdrawn,
                row.end_state == SessionEndState::Running,
                row.started_at,
            )),
            _ => None,
        })
        .collect();
    let mut changed = false;
    for (id, withdrawn, running, started) in pending {
        if withdrawn || (running && now.saturating_sub(started) >= REOPEN_SURVIVAL_MS) {
            changed |= confirm_reopen(entries, &id);
        } else if !running {
            changed |= fail_reopen(
                entries,
                &id,
                "Reopen failed: the resumed session was no longer running when the app checked.",
            );
        }
    }
    changed
}

fn is_offer_end_state(state: SessionEndState) -> bool {
    matches!(
        state,
        SessionEndState::AppQuit
            | SessionEndState::Lost
            | SessionEndState::ExitedSignal
            | SessionEndState::Unreadable
    )
}

/// The conversation a row belongs to: its launcher and native id. The agy
/// "continue" sentinel names no conversation, so it has no key.
fn conversation_key(row: &StoredRow) -> Option<(String, String)> {
    let native = row.native_id.as_deref()?;
    if native == terminal_command::AGY_CONTINUE_SENTINEL {
        return None;
    }
    Some((row.launcher.clone(), native.to_owned()))
}

fn ensure_agy_fallback(row: &mut StoredRow) {
    if row.launcher == "agy" && row.native_id.is_none() {
        row.native_id = Some(terminal_command::AGY_CONTINUE_SENTINEL.to_owned());
    }
}

fn normalize_launcher(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "shell".to_owned();
    }
    if trimmed == "antigravity" {
        return "agy".to_owned();
    }
    super::launcher_kind(trimmed)
        .unwrap_or_else(|| if trimmed == "shell" { "shell" } else { trimmed })
        .to_owned()
}

fn sanitize_native_id(launcher: &str, native_id: Option<&str>) -> Option<String> {
    let sid = native_id.map(str::trim).filter(|s| !s.is_empty())?;
    if launcher == "agy" && sid == terminal_command::AGY_CONTINUE_SENTINEL {
        return Some(sid.to_owned());
    }
    if terminal_command::is_canonical_uuid(sid) {
        Some(sid.to_ascii_lowercase())
    } else {
        None
    }
}

fn project_corrupt_row(row_id: &str, detail: &str) -> SessionLedgerOffer {
    SessionLedgerOffer {
        row_id: row_id.to_owned(),
        terminal_id: None,
        launcher: "unknown".to_owned(),
        native_id: None,
        repo_path: String::new(),
        start_dir: None,
        cwd: String::new(),
        mode: None,
        started_at: 0,
        ended_at: None,
        end_state: SessionEndState::Unreadable,
        signal: None,
        resumable: false,
        reason: Some("unreadable".to_owned()),
        last_error: Some(detail.to_owned()),
        title: None,
        parent_row_id: None,
    }
}

fn project_valid_row<F>(row: &StoredRow, mut evaluate: F) -> SessionLedgerOffer
where
    F: FnMut(&str, &str) -> conversation::ProviderResumability,
{
    let status = match row.native_id.as_deref() {
        Some(sid) => evaluate(&row.launcher, sid),
        None => conversation::check_session_resumability_with(
            &row.launcher,
            None,
            Path::new(&row.cwd),
            |_, _| conversation::Transcript::Absent,
        ),
    };
    project_valid_row_with_status(row, status)
}

fn project_valid_row_with_status(
    row: &StoredRow,
    status: conversation::ProviderResumability,
) -> SessionLedgerOffer {
    let reason = if status.resumable {
        None
    } else {
        status.reason
    };
    SessionLedgerOffer {
        row_id: row.row_id.clone(),
        terminal_id: row.terminal_id.clone(),
        launcher: row.launcher.clone(),
        native_id: row.native_id.clone(),
        repo_path: row.repo_path.clone(),
        start_dir: row.start_dir.clone(),
        cwd: row.cwd.clone(),
        mode: row.mode.clone(),
        started_at: row.started_at,
        ended_at: row.ended_at,
        end_state: row.end_state,
        signal: row.signal.clone(),
        resumable: status.resumable,
        reason,
        last_error: row.last_error.clone(),
        title: row.title.clone(),
        parent_row_id: row.parent_row_id.clone(),
    }
}

/// Longest string a lifecycle field keeps: several fields are IPC arguments
/// (a session id the caller made up), and the log is bounded in size, not in
/// what one line may carry.
const MAX_LIFECYCLE_FIELD_BYTES: usize = 512;

fn clamp_field(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::String(mut text) if text.len() > MAX_LIFECYCLE_FIELD_BYTES => {
            let mut end = MAX_LIFECYCLE_FIELD_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            serde_json::Value::String(text)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(clamp_field).collect())
        }
        other => other,
    }
}

/// Appends evicted rows to the archive so the cap never silently loses one.
fn archive_evicted(archive: Option<&RotatingJsonl>, evicted: &[Entry]) {
    let Some(archive) = archive else { return };
    let archived_at = now_ms();
    for entry in evicted {
        let line = match entry {
            Entry::Valid(row) => serde_json::to_value(row).map(|mut value| {
                if let Some(object) = value.as_object_mut() {
                    object.insert("archived_at".into(), archived_at.into());
                }
                value
            }),
            Entry::Corrupt {
                row_id,
                raw_line,
                detail,
            } => Ok(serde_json::json!({
                "archived_at": archived_at,
                "row_id": row_id,
                "corrupt": raw_line,
                "detail": detail,
            })),
            Entry::UnsupportedVersion {
                row_id,
                version,
                raw_line,
                detail,
            } => Ok(serde_json::json!({
                "archived_at": archived_at,
                "row_id": row_id,
                "unsupported_version": version,
                "raw": raw_line,
                "detail": detail,
            })),
        };
        match line.and_then(|value| serde_json::to_string(&value)) {
            Ok(text) => archive.append(&text),
            Err(error) => {
                log::warn!(target: "terminal", "evicted ledger row not archived: {error}");
            }
        }
    }
}

/// Trims `entries` to [`MAX_LEDGER_ROWS`] and returns what it removed, oldest
/// first, for [`archive_evicted`].
fn enforce_bound(entries: &mut Vec<Entry>) -> Vec<Entry> {
    let mut evicted = Vec::new();
    while entries.len() > MAX_LEDGER_ROWS {
        if let Some(pos) = entries
            .iter()
            .position(|e| matches!(e, Entry::Valid(r) if r.withdrawn))
        {
            evicted.push(entries.remove(pos));
            continue;
        }
        if let Some(pos) = entries.iter().position(|e| {
            matches!(
                e,
                Entry::Valid(r) if r.end_state == SessionEndState::ExitedClean
            )
        }) {
            evicted.push(entries.remove(pos));
            continue;
        }
        // A corrupt line goes before any offer: it can only be dismissed,
        // while an offer is a conversation the person can still get back.
        if let Some(pos) = entries
            .iter()
            .position(|e| matches!(e, Entry::Corrupt { .. }))
        {
            evicted.push(entries.remove(pos));
            continue;
        }
        if let Some(pos) = entries.iter().position(|e| {
            matches!(
                e,
                Entry::Valid(r) if r.end_state != SessionEndState::Running
            )
        }) {
            evicted.push(entries.remove(pos));
            continue;
        }
        // Past this point only live `Running` rows and newer-version rows
        // (`Entry::UnsupportedVersion`) remain. A newer-version row is spared
        // while any current-schema row could still be evicted first (the passes
        // above), so it goes next, oldest first.
        if let Some(pos) = entries
            .iter()
            .position(|e| matches!(e, Entry::UnsupportedVersion { .. }))
        {
            evicted.push(entries.remove(pos));
            continue;
        }
        // Never evict live `Running` sessions even if active count exceeds MAX_LEDGER_ROWS.
        break;
    }
    evicted
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn mint_row_id() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        return format!("row-{:016x}-{:08x}", now_ms(), seq);
    }
    let mut out = String::with_capacity(4 + 32);
    out.push_str("row-");
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn corrupt_row_id(index: usize, raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(index.to_le_bytes());
    hasher.update(raw.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("corrupt-{hex}")
}

/// Strips control delimiters (`\n`, `\r`, `\0`) without truncating at
/// [`MAX_CORRUPT_RAW_BYTES`], used for valid newer-schema rows (`v > LEDGER_SCHEMA_VERSION`,
/// already bounded by [`MAX_LINE_BYTES`]) so 4–16 KiB future rows survive rewrites intact.
fn sanitize_preserved_line(line: &str) -> String {
    line.chars()
        .filter(|c| *c != '\n' && *c != '\r' && *c != '\0')
        .collect()
}

fn sanitize_raw_line(line: &str) -> String {
    let mut clean = sanitize_preserved_line(line);
    if clean.len() > MAX_CORRUPT_RAW_BYTES {
        let mut end = MAX_CORRUPT_RAW_BYTES;
        while !clean.is_char_boundary(end) {
            end -= 1;
        }
        clean.truncate(end);
    }
    clean
}

/// In-place migration hook for older ledger row versions (`1..LEDGER_SCHEMA_VERSION`).
/// Kept inside `terminal-sessions.v1.jsonl` so future schema bumps evolve in place
/// without creating a versioned side file.
fn migrate_row(value: serde_json::Value) -> Result<serde_json::Value, String> {
    let version = value
        .get("v")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| "missing or non-integer schema version `v`".to_string())?;
    match version {
        v if v == u64::from(LEDGER_SCHEMA_VERSION) => Ok(value),
        0 => Err("unsupported ledger row schema version 0".to_string()),
        other => Err(format!("no migration path from ledger row version {other}")),
    }
}

/// Reads the ledger; the second list is what the row cap evicted.
fn load_entries(path: &Path) -> Result<(Vec<Entry>, Vec<Entry>), String> {
    if let Some(parent) = path.parent() {
        check_not_symlink(parent)?;
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing symlinked session ledger file {}",
                    path.display()
                ));
            }
            if !meta.is_file() {
                return Err(format!(
                    "session ledger path {} is not a regular file",
                    path.display()
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), Vec::new()))
        }
        Err(error) => return Err(format!("could not stat {}: {error}", path.display())),
    }
    let contents = fs::read_to_string(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let mut entries = Vec::new();
    let mut seen_corrupt: HashSet<String> = HashSet::new();
    for (idx, line) in contents.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if line.len() > MAX_LINE_BYTES {
            let row_id = unique_corrupt_id(idx, trimmed, &mut seen_corrupt);
            entries.push(Entry::Corrupt {
                row_id,
                raw_line: sanitize_raw_line(trimmed),
                detail: format!("ledger row {} exceeds {MAX_LINE_BYTES} bytes", idx + 1),
            });
            continue;
        }
        let value: serde_json::Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(error) => {
                let row_id = unique_corrupt_id(idx, trimmed, &mut seen_corrupt);
                entries.push(Entry::Corrupt {
                    row_id,
                    raw_line: sanitize_raw_line(trimmed),
                    detail: format!("corrupt JSON on line {}: {error}", idx + 1),
                });
                continue;
            }
        };
        if let Some(raw_v) = value.get("v").and_then(serde_json::Value::as_u64) {
            if raw_v > u64::from(LEDGER_SCHEMA_VERSION) {
                let version = u32::try_from(raw_v).unwrap_or(u32::MAX);
                let row_id = unique_corrupt_id(idx, trimmed, &mut seen_corrupt);
                entries.push(Entry::UnsupportedVersion {
                    row_id,
                    version,
                    raw_line: sanitize_preserved_line(trimmed),
                    detail: format!(
                        "session row created by newer Waylode (schema v{version}; this build supports v{LEDGER_SCHEMA_VERSION}); update Waylode to recover it"
                    ),
                });
                continue;
            }
        }
        let migrated = match migrate_row(value) {
            Ok(v) => v,
            Err(detail) => {
                let row_id = unique_corrupt_id(idx, trimmed, &mut seen_corrupt);
                entries.push(Entry::Corrupt {
                    row_id,
                    raw_line: sanitize_raw_line(trimmed),
                    detail: format!(
                        "unsupported or malformed ledger row on line {}: {detail}",
                        idx + 1
                    ),
                });
                continue;
            }
        };
        match serde_json::from_value::<StoredRow>(migrated) {
            Ok(row) if row.v == LEDGER_SCHEMA_VERSION && !row.row_id.trim().is_empty() => {
                entries.push(Entry::Valid(Box::new(row)));
            }
            Ok(row) => {
                let row_id = unique_corrupt_id(idx, trimmed, &mut seen_corrupt);
                entries.push(Entry::Corrupt {
                    row_id,
                    raw_line: sanitize_raw_line(trimmed),
                    detail: format!(
                        "unsupported or malformed ledger row (v={}, row_id={:?})",
                        row.v, row.row_id
                    ),
                });
            }
            Err(error) => {
                let row_id = unique_corrupt_id(idx, trimmed, &mut seen_corrupt);
                entries.push(Entry::Corrupt {
                    row_id,
                    raw_line: sanitize_raw_line(trimmed),
                    detail: format!("corrupt JSON on line {}: {error}", idx + 1),
                });
            }
        }
    }
    let evicted = enforce_bound(&mut entries);
    Ok((entries, evicted))
}

fn unique_corrupt_id(idx: usize, trimmed: &str, seen: &mut HashSet<String>) -> String {
    let mut candidate = corrupt_row_id(idx, trimmed);
    let mut suffix = 1usize;
    while seen.contains(&candidate) {
        candidate = format!("{candidate}-{suffix}");
        suffix += 1;
    }
    seen.insert(candidate.clone());
    candidate
}

fn check_not_symlink(dir: &Path) -> Result<(), String> {
    let mut current = PathBuf::new();
    for component in dir.components() {
        current.push(component);
        if let Ok(meta) = fs::symlink_metadata(&current) {
            if meta.file_type().is_symlink() {
                // Allow OS-standard /tmp -> private/tmp or /var -> private/var symlinks on macOS
                // only when resolving system root prefixes; refuse symlinks inside config directories.
                #[cfg(target_os = "macos")]
                if matches!(current.to_str(), Some("/tmp" | "/var" | "/etc")) {
                    continue;
                }
                return Err(format!(
                    "refusing symlink ancestor {} in session ledger path",
                    current.display()
                ));
            }
        }
    }
    Ok(())
}

/// The ledger refuses a symlinked ancestor on top of what
/// [`crate::fs_entry::ensure_private_dir`] guarantees for the directory.
fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    check_not_symlink(dir)?;
    crate::fs_entry::ensure_private_dir(dir)
}

fn write_entries_atomically(path: &Path, entries: &[Entry]) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Err("session ledger path has no parent directory".into());
    };
    ensure_private_dir(parent)?;
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to write over symlinked session ledger {}",
                path.display()
            ));
        }
    }
    let mut payload = String::new();
    for entry in entries {
        match entry {
            Entry::Valid(row) => {
                let serialized =
                    serde_json::to_string(row).map_err(|e| format!("serialize error: {e}"))?;
                payload.push_str(&serialized);
                payload.push('\n');
            }
            Entry::Corrupt { raw_line, .. } | Entry::UnsupportedVersion { raw_line, .. } => {
                payload.push_str(raw_line);
                payload.push('\n');
            }
        }
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(SESSION_LEDGER_FILE);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    let write_res: Result<(), String> = (|| {
        #[cfg(unix)]
        let mut file = {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let f = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&tmp_path)
                .map_err(|e| format!("open temp ledger {}: {e}", tmp_path.display()))?;
            let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
            f
        };
        #[cfg(not(unix))]
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)
            .map_err(|e| format!("open temp ledger {}: {e}", tmp_path.display()))?;
        file.write_all(payload.as_bytes())
            .map_err(|e| format!("write temp ledger: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("sync temp ledger: {e}"))?;
        drop(file);
        fs::rename(&tmp_path, path)
            .map_err(|e| format!("rename ledger into {}: {e}", path.display()))
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::conversation::Transcript;

    const UUID_1: &str = "6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11";
    const UUID_2: &str = "7a2b3c4d-1111-4222-8333-444455556666";
    const UUID_3: &str = "8b3c4d5e-2222-4333-9444-555566667777";

    fn spawn_spec(
        term_id: &str,
        launcher: &str,
        native_id: Option<&str>,
        repo: &Path,
        reopen_row_id: Option<&str>,
    ) -> NewSessionRow {
        let repo_str = repo.to_string_lossy().into_owned();
        NewSessionRow {
            terminal_id: term_id.to_owned(),
            launcher: launcher.to_owned(),
            native_id: native_id.map(str::to_owned),
            repo_path: repo_str.clone(),
            start_dir: None,
            cwd: repo_str,
            mode: Some("edit".to_owned()),
            reopen_row_id: reopen_row_id.map(str::to_owned),
            parent_row_id: None,
        }
    }

    #[test]
    fn app_quit_writes_durable_rows_and_survives_subsequent_sighup_exit() {
        let dir = tempfile::tempdir().unwrap();
        let ledger_path = dir.path().join(SESSION_LEDGER_FILE);
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        let ledger = SessionLedger::open(&ledger_path);
        for (idx, sid) in [UUID_1, UUID_2, UUID_3].iter().enumerate() {
            ledger.record_spawn(spawn_spec(
                &format!("term-1-{idx}"),
                "claude",
                Some(sid),
                &repo,
                None,
            ));
        }
        assert_eq!(ledger.mark_app_quit(), 3);
        // Simulate reader thread reporting SIGHUP immediately after mark_app_quit.
        for idx in 0..3 {
            assert!(
                !ledger.record_exit(
                    &format!("term-1-{idx}"),
                    ExitFacts::reaped(true, None, Some("Hangup: 1"))
                ),
                "SIGHUP after AppQuit must not overwrite AppQuit"
            );
        }

        // Reopen from disk in a fresh ledger (simulates relaunch after Cmd-Q).
        let relaunched = SessionLedger::open(&ledger_path);
        assert_eq!(relaunched.reconcile_startup(&HashSet::new()), 0);
        let view = relaunched.view_with(|_, _| Transcript::Found);
        assert_eq!(view.offers.len(), 3);
        assert_eq!(view.reopenable_count, 3);
        for offer in &view.offers {
            assert_eq!(offer.end_state, SessionEndState::AppQuit);
            assert_eq!(offer.mode.as_deref(), Some("edit"));
            assert!(offer.resumable);
        }
    }

    #[test]
    fn a_parked_session_is_offered_for_reopening_and_the_hangup_cannot_withdraw_it() {
        let dir = tempfile::tempdir().unwrap();
        let ledger_path = dir.path().join(SESSION_LEDGER_FILE);
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let ledger = SessionLedger::open(&ledger_path);
        ledger.record_spawn(spawn_spec("term-1-0", "claude", Some(UUID_1), &repo, None));
        ledger.record_spawn(spawn_spec("term-1-1", "claude", Some(UUID_2), &repo, None));
        // The person closed the second tab with Close: it is withdrawn.
        assert!(ledger.mark_user_closed("term-1-1"));
        // The first was parked; GitPulse's own hangup arrives afterwards.
        assert!(ledger.mark_parked("term-1-0"));
        assert!(!ledger.record_exit("term-1-0", ExitFacts::reaped(true, None, Some("Hangup: 1"))));
        assert!(
            !ledger.mark_parked("term-nope"),
            "an unknown tab changes nothing"
        );
        let view = ledger.view_with(|_, _| Transcript::Found);
        assert_eq!(view.offers.len(), 1, "only the parked tab is offered");
        assert_eq!(view.offers[0].terminal_id.as_deref(), Some("term-1-0"));
        assert_eq!(view.offers[0].end_state, SessionEndState::AppQuit);
        assert!(view.offers[0].resumable);
        // It survives a relaunch, which reconciles only what was running.
        ledger.flush();
        let relaunched = SessionLedger::open(&ledger_path);
        assert_eq!(relaunched.reconcile_startup(&HashSet::new()), 0);
        assert_eq!(
            relaunched.view_with(|_, _| Transcript::Found).offers.len(),
            1
        );
    }

    #[test]
    fn sigkill_running_rows_become_lost_on_relaunch_and_clean_exit_is_never_offered() {
        let dir = tempfile::tempdir().unwrap();
        let ledger_path = dir.path().join(SESSION_LEDGER_FILE);
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        let first = SessionLedger::open(&ledger_path);
        first.record_spawn(spawn_spec("term-live", "claude", Some(UUID_1), &repo, None));
        let clean_row = first.record_spawn(spawn_spec(
            "term-clean",
            "claude",
            Some(UUID_2),
            &repo,
            None,
        ));
        assert!(first.record_exit("term-clean", ExitFacts::reaped(false, Some(0), None)));
        drop(first);

        // Relaunch after SIGKILL (no mark_app_quit ran).
        let relaunched = SessionLedger::open(&ledger_path);
        assert_eq!(relaunched.reconcile_startup(&HashSet::new()), 1);
        let states = relaunched.raw_states();
        assert!(states
            .iter()
            .any(|(id, state, _)| id == &clean_row && *state == SessionEndState::ExitedClean));

        let view = relaunched.view_with(|_, _| Transcript::Found);
        assert_eq!(view.offers.len(), 1);
        assert_eq!(view.offers[0].end_state, SessionEndState::Lost);
        assert_eq!(view.offers[0].native_id.as_deref(), Some(UUID_1));
    }

    #[test]
    fn shells_corrupt_lines_and_bounded_eviction_follow_s2_03() {
        let dir = tempfile::tempdir().unwrap();
        let ledger_path = dir.path().join(SESSION_LEDGER_FILE);
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        fs::write(&ledger_path, "{corrupt json line\n").unwrap();
        let ledger = SessionLedger::open(&ledger_path);
        ledger.record_spawn(spawn_spec("term-shell", "shell", None, &repo, None));
        assert_eq!(ledger.mark_app_quit(), 1);

        let view = ledger.view_with(|_, _| Transcript::Found);
        assert_eq!(view.unreadable_count, 1);
        assert_eq!(view.reopenable_count, 0);
        let corrupt = view
            .offers
            .iter()
            .find(|o| o.end_state == SessionEndState::Unreadable)
            .expect("corrupt row must be listed");
        assert_eq!(corrupt.reason.as_deref(), Some("unreadable"));
        let shell = view
            .offers
            .iter()
            .find(|o| o.launcher == "shell")
            .expect("interrupted shell must be listed");
        assert!(!shell.resumable);
        assert_eq!(shell.reason.as_deref(), Some("not restorable"));

        // Corrupt line survives unrelated writes until explicitly dismissed.
        ledger.record_spawn(spawn_spec("term-c1", "claude", Some(UUID_1), &repo, None));
        ledger.flush();
        let reloaded = SessionLedger::open(&ledger_path);
        assert_eq!(
            reloaded
                .view_with(|_, _| Transcript::Found)
                .unreadable_count,
            1
        );
        assert!(reloaded.dismiss(&corrupt.row_id));
        assert_eq!(
            reloaded
                .view_with(|_, _| Transcript::Found)
                .unreadable_count,
            0
        );

        // Exceeding MAX_LEDGER_ROWS evicts finished rows so stored line count stays at MAX_LEDGER_ROWS.
        for i in 0..(MAX_LEDGER_ROWS + 15) {
            let id = format!("term-bound-{i}");
            reloaded.record_spawn(spawn_spec(&id, "claude", Some(UUID_1), &repo, None));
            exit_facts(&reloaded, &id, false, Some(0), None, None, true);
        }
        reloaded.flush();
        let line_count = fs::read_to_string(&ledger_path).unwrap().lines().count();
        assert_eq!(line_count, MAX_LEDGER_ROWS);
    }

    #[test]
    fn gone_cwd_per_row_error_and_reopen_withdrawal_work() {
        let dir = tempfile::tempdir().unwrap();
        let ledger_path = dir.path().join(SESSION_LEDGER_FILE);
        let gone_repo = dir.path().join("deleted-repo");
        fs::create_dir_all(&gone_repo).unwrap();

        let ledger = SessionLedger::open(&ledger_path);
        let row_id = ledger.record_spawn(spawn_spec(
            "term-gone",
            "claude",
            Some(UUID_1),
            &gone_repo,
            None,
        ));
        ledger.mark_app_quit();
        fs::remove_dir_all(&gone_repo).unwrap();

        let check = ledger
            .check_reopen_with(&row_id, |_, _| Transcript::Found)
            .unwrap();
        assert!(!check.offer.resumable);
        assert!(check
            .offer
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("no longer exists")));
        // Still listed with error persisted.
        ledger.flush();
        let reloaded = SessionLedger::open(&ledger_path);
        let view = reloaded.view_with(|_, _| Transcript::Found);
        assert_eq!(view.offers.len(), 1);
        assert!(view.offers[0]
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("no longer exists")));

        // Successful reopen spawn withdraws the old row.
        let live_repo = dir.path().join("live-repo");
        fs::create_dir_all(&live_repo).unwrap();
        reloaded.record_spawn(spawn_spec(
            "term-reopened",
            "claude",
            Some(UUID_1),
            &live_repo,
            Some(&row_id),
        ));
        let after = reloaded.view_with(|_, _| Transcript::Found);
        assert!(after.offers.is_empty());
    }

    #[test]
    fn title_persists_across_quit_crash_user_pin_and_v1_rows_without_title() {
        let dir = tempfile::tempdir().unwrap();
        let ledger_path = dir.path().join(SESSION_LEDGER_FILE);
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        let ledger = SessionLedger::open(&ledger_path);
        ledger.record_spawn(spawn_spec("term-osc", "claude", Some(UUID_1), &repo, None));
        ledger.record_spawn(spawn_spec("term-pinned", "agy", Some(UUID_2), &repo, None));

        // Spinner frames normalize and repeated identical titles do not re-write disk.
        assert_eq!(
            ledger.set_title("term-osc", Some("⠋ Auditing split panes"), false),
            (true, false)
        );
        assert_eq!(
            ledger.set_title("term-osc", Some("⠙ Auditing split panes"), false),
            (false, false)
        );

        // User-pinned custom title resists subsequent non-user OSC title overwrites.
        assert_eq!(
            ledger.set_title("term-pinned", Some("Auth Reviewer"), true),
            (true, false)
        );
        assert_eq!(
            ledger.set_title("term-pinned", Some("claude ~"), false),
            (false, false)
        );
        assert_eq!(
            ledger.resolved_title_for_terminal("term-pinned", Some("claude ~")),
            Some("Auth Reviewer".into())
        );

        assert_eq!(ledger.mark_app_quit(), 2);
        drop(ledger);

        let reloaded = SessionLedger::open(&ledger_path);
        let view = reloaded.view_with(|_, _| Transcript::Found);
        let osc_offer = view
            .offers
            .iter()
            .find(|o| o.terminal_id.as_deref() == Some("term-osc"))
            .unwrap();
        assert_eq!(osc_offer.title.as_deref(), Some("Auditing split panes"));
        let pinned_offer = view
            .offers
            .iter()
            .find(|o| o.terminal_id.as_deref() == Some("term-pinned"))
            .unwrap();
        assert_eq!(pinned_offer.title.as_deref(), Some("Auth Reviewer"));

        // Reopening inherits the saved title onto the newly spawned row.
        reloaded.record_spawn(spawn_spec(
            "term-reopened-pinned",
            "agy",
            Some(UUID_2),
            &repo,
            Some(&pinned_offer.row_id),
        ));
        assert_eq!(
            reloaded.resolved_title_for_terminal("term-reopened-pinned", None),
            Some("Auth Reviewer".into())
        );
    }

    #[test]
    fn rows_past_the_cap_are_archived_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        let ledger_path = dir.path().join(SESSION_LEDGER_FILE);
        let ledger = SessionLedger::open(&ledger_path);
        let extra = 7;
        for i in 0..(MAX_LEDGER_ROWS + extra) {
            let id = format!("term-arch-{i}");
            ledger.record_spawn(spawn_spec(&id, "claude", Some(UUID_1), dir.path(), None));
            exit_facts(&ledger, &id, false, Some(0), None, None, true);
        }
        ledger.flush();
        assert_eq!(
            fs::read_to_string(&ledger_path).unwrap().lines().count(),
            MAX_LEDGER_ROWS
        );
        let archived = ledger.archived_lines();
        assert_eq!(archived.len(), extra, "{archived:?}");
        for i in 0..extra {
            assert!(
                archived
                    .iter()
                    .any(|l| l.contains(&format!("\"term-arch-{i}\""))),
                "row {i} was evicted without being archived"
            );
        }
        assert!(archived[0].contains("archived_at"));
    }

    #[test]
    fn an_old_shaped_ledger_loads_and_new_fields_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let ledger_path = dir.path().join(SESSION_LEDGER_FILE);
        // A row exactly as written before `closed_by` and `protected` existed.
        let old = format!(
            "{{\"v\":1,\"row_id\":\"row-old\",\"terminal_id\":\"term-old\",\"launcher\":\"claude\",\"native_id\":\"{UUID_1}\",\"repo_path\":\"/r\",\"start_dir\":null,\"cwd\":\"/r\",\"mode\":null,\"started_at\":1,\"ended_at\":null,\"end_state\":\"running\",\"signal\":null,\"exit_code\":null,\"last_error\":null,\"withdrawn\":false}}\n"
        );
        fs::write(&ledger_path, old).unwrap();
        let ledger = SessionLedger::open(&ledger_path);
        let brief = ledger
            .brief("term-old")
            .expect("old row loads as a valid row");
        assert!(!brief.protected);
        assert!(ledger.set_protected("term-old", true));
        assert!(ledger.set_closed_by("term-old", KillOrigin::BatchClose));
        ledger.flush();
        let reopened = SessionLedger::open(&ledger_path);
        assert!(
            reopened.is_protected("term-old"),
            "protection survives a reload"
        );
        let text = fs::read_to_string(&ledger_path).unwrap();
        assert!(text.contains("\"closed_by\":\"batch_close\""), "{text}");
        assert_eq!(reopened.view().unreadable_count, 0);
    }

    #[test]
    fn a_finished_protected_row_does_not_shield_a_session_that_reuses_its_id() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SessionLedger::open(dir.path().join(SESSION_LEDGER_FILE));
        ledger.record_spawn(spawn_spec("term-7-1", "claude", None, dir.path(), None));
        assert!(ledger.set_protected("term-7-1", true));
        assert!(ledger.is_protected("term-7-1"));
        // The session exits on its own, then the id is reused after a restart.
        assert!(ledger.record_exit("term-7-1", ExitFacts::reaped(false, Some(0), None)));
        assert!(
            !ledger.is_protected("term-7-1"),
            "an ended row protects nothing"
        );
        ledger.record_spawn(spawn_spec("term-7-1", "claude", None, dir.path(), None));
        assert!(
            !ledger.is_protected("term-7-1"),
            "the new session starts unprotected"
        );
    }

    #[test]
    fn lifecycle_records_spawn_and_an_unwritable_log_does_not_fail_the_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let ledger_path = dir.path().join(SESSION_LEDGER_FILE);
        let ledger = SessionLedger::open(&ledger_path);
        ledger.record_spawn(spawn_spec("term-life", "claude", None, dir.path(), None));
        let lines = ledger.lifecycle_lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("\"event\":\"spawn\""));
        assert!(lines[0].contains("\"session_id\":\"term-life\""));
        // The writer's pid goes under a name nobody reads as the session's
        // process: a bare `pid` beside `session_id` was read that way in the
        // first real-app reload test.
        let record: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(record["app_pid"], u64::from(std::process::id()), "{record}");
        assert!(
            record.get("pid").is_none(),
            "no ambiguous bare pid: {record}"
        );
        ledger.record_lifecycle(
            "protection",
            serde_json::json!({ "session_id": "x".repeat(100_000) }),
        );
        let last = ledger.lifecycle_lines().pop().unwrap();
        assert!(
            last.len() < 1024,
            "an IPC-sized id is clamped, got {} bytes",
            last.len()
        );

        // A directory where the lifecycle file belongs: every append fails.
        let blocked = tempfile::tempdir().unwrap();
        fs::create_dir(blocked.path().join(lifecycle::LIFECYCLE_FILE)).unwrap();
        let ledger = SessionLedger::open(blocked.path().join(SESSION_LEDGER_FILE));
        ledger.record_spawn(spawn_spec("term-blocked", "claude", None, dir.path(), None));
        assert!(
            ledger.brief("term-blocked").is_some(),
            "the spawn still recorded"
        );
    }

    // ---- exit classification, repair, eviction, dedupe (reboot-loss fix) ----

    /// The synthetic exit ptyd and the client give every session a dead host
    /// held: no code, no signal, not reaped, `HOST_ENDED`.
    fn host_ended(ledger: &SessionLedger, id: &str) -> bool {
        exit_facts(ledger, id, false, None, None, Some("host ended"), false)
    }

    fn exit_facts(
        ledger: &SessionLedger,
        id: &str,
        ended_by_gitpulse: bool,
        exit_code: Option<i32>,
        signal: Option<&str>,
        error: Option<&str>,
        reaped: bool,
    ) -> bool {
        ledger.record_exit(
            id,
            ExitFacts {
                ended_by_gitpulse,
                exit_code,
                signal,
                error,
                reaped,
            },
        )
    }

    fn state_of(ledger: &SessionLedger, row_id: &str) -> (SessionEndState, bool) {
        ledger
            .raw_states()
            .into_iter()
            .find(|(id, _, _)| id == row_id)
            .map(|(_, s, w)| (s, w))
            .expect("row exists")
    }

    #[test]
    fn a_host_ended_exit_makes_the_session_lost_and_offered_not_clean() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SessionLedger::open(dir.path().join(SESSION_LEDGER_FILE));
        let row = ledger.record_spawn(spawn_spec(
            "term-h",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        assert!(host_ended(&ledger, "term-h"));
        assert_eq!(state_of(&ledger, &row), (SessionEndState::Lost, false));
        let view = ledger.view_with(|_, _| Transcript::Found);
        assert_eq!(view.offers.len(), 1);
        assert!(view.offers[0].resumable);
        assert_eq!(view.offers[0].last_error.as_deref(), Some("host ended"));
        assert!(view.offers[0].ended_at.is_some());
    }

    #[test]
    fn an_unobserved_exit_after_a_deliberate_close_is_withdrawn_but_a_parked_origin_is_offered() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SessionLedger::open(dir.path().join(SESSION_LEDGER_FILE));
        let closed = ledger.record_spawn(spawn_spec(
            "term-c",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        let governed = ledger.record_spawn(spawn_spec(
            "term-g",
            "claude",
            Some(UUID_2),
            dir.path(),
            None,
        ));
        assert!(ledger.set_closed_by("term-c", KillOrigin::TabClose));
        assert!(ledger.set_closed_by("term-g", KillOrigin::LoadGovernor));
        assert!(host_ended(&ledger, "term-c"));
        assert!(host_ended(&ledger, "term-g"));
        assert_eq!(
            state_of(&ledger, &closed),
            (SessionEndState::ExitedClean, true)
        );
        assert_eq!(state_of(&ledger, &governed), (SessionEndState::Lost, false));
    }

    #[test]
    fn a_reader_failure_is_lost_with_its_error_but_a_plain_close_is_withdrawn() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SessionLedger::open(dir.path().join(SESSION_LEDGER_FILE));
        let failed = ledger.record_spawn(spawn_spec(
            "term-f",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        let closed = ledger.record_spawn(spawn_spec(
            "term-k",
            "claude",
            Some(UUID_2),
            dir.path(),
            None,
        ));
        ledger.set_closed_by("term-k", KillOrigin::TabClose);
        // reader_failure_payload: reaped, a code, GitPulse-ended, with an error.
        assert!(exit_facts(
            &ledger,
            "term-f",
            true,
            Some(0),
            None,
            Some("PTY reader failed: x"),
            true
        ));
        // A Close: reaped, signalled, GitPulse-ended, no error.
        assert!(exit_facts(
            &ledger,
            "term-k",
            true,
            None,
            Some("Hangup: 1"),
            None,
            true
        ));
        assert_eq!(state_of(&ledger, &failed), (SessionEndState::Lost, false));
        assert_eq!(
            state_of(&ledger, &closed),
            (SessionEndState::ExitedClean, true)
        );
        let view = ledger.view_with(|_, _| Transcript::Found);
        assert_eq!(view.offers.len(), 1);
        assert_eq!(
            view.offers[0].last_error.as_deref(),
            Some("PTY reader failed: x")
        );
    }

    #[test]
    fn a_lost_row_is_never_overwritten_by_a_later_exit() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SessionLedger::open(dir.path().join(SESSION_LEDGER_FILE));
        let row = ledger.record_spawn(spawn_spec(
            "term-l",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        assert_eq!(ledger.reconcile_startup(&HashSet::new()), 1);
        exit_facts(&ledger, "term-l", false, Some(0), None, None, true);
        exit_facts(
            &ledger,
            "term-l",
            false,
            None,
            Some("Killed: 9"),
            None,
            true,
        );
        assert_eq!(state_of(&ledger, &row), (SessionEndState::Lost, false));
    }

    #[test]
    fn reaped_exits_keep_their_classification() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SessionLedger::open(dir.path().join(SESSION_LEDGER_FILE));
        let sig = ledger.record_spawn(spawn_spec(
            "term-s",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        let ok = ledger.record_spawn(spawn_spec(
            "term-o",
            "claude",
            Some(UUID_2),
            dir.path(),
            None,
        ));
        exit_facts(
            &ledger,
            "term-s",
            false,
            None,
            Some("Killed: 9"),
            None,
            true,
        );
        exit_facts(&ledger, "term-o", false, Some(0), None, None, true);
        assert_eq!(
            state_of(&ledger, &sig),
            (SessionEndState::ExitedSignal, false)
        );
        assert_eq!(
            state_of(&ledger, &ok),
            (SessionEndState::ExitedClean, false)
        );
    }

    #[test]
    fn startup_repairs_clean_rows_that_carry_no_code_and_no_signal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_LEDGER_FILE);
        let row = |id: &str, state: &str, code: &str, wd: bool, sid: &str| {
            format!(
                "{{\"v\":1,\"row_id\":\"{id}\",\"terminal_id\":\"t-{id}\",\"launcher\":\"claude\",\"native_id\":\"{sid}\",\"repo_path\":\"/r\",\"start_dir\":null,\"cwd\":\"/r\",\"mode\":null,\"started_at\":1,\"ended_at\":2,\"end_state\":\"{state}\",\"signal\":null,\"exit_code\":{code},\"last_error\":null,\"withdrawn\":{wd}}}\n"
            )
        };
        let mut text = String::new();
        text += &row("bad", "exited_clean", "null", false, UUID_1);
        text += &row("user", "exited_clean", "null", true, UUID_2);
        text += &row("coded", "exited_clean", "0", false, UUID_3);
        fs::write(&path, text).unwrap();
        let ledger = SessionLedger::open(&path);
        assert_eq!(state_of(&ledger, "bad"), (SessionEndState::Lost, false));
        assert_eq!(
            state_of(&ledger, "user"),
            (SessionEndState::ExitedClean, true)
        );
        assert_eq!(
            state_of(&ledger, "coded"),
            (SessionEndState::ExitedClean, false)
        );
        let offer = &ledger.view_with(|_, _| Transcript::Found).offers[0];
        assert!(offer
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("repaired at startup")));
        // Persisted and idempotent.
        ledger.flush();
        let again = SessionLedger::open(&path);
        assert_eq!(state_of(&again, "bad"), (SessionEndState::Lost, false));
        assert_eq!(again.repair_unobserved_exits(), 0);
        assert_eq!(again.reconcile_startup(&HashSet::new()), 0);
    }

    #[test]
    fn eviction_spares_unactioned_offers_and_stays_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SessionLedger::open(dir.path().join(SESSION_LEDGER_FILE));
        let offer = ledger.record_spawn(spawn_spec(
            "term-keep",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        ledger.mark_app_quit();
        for i in 0..(MAX_LEDGER_ROWS + 20) {
            let id = format!("term-n-{i}");
            ledger.record_spawn(spawn_spec(&id, "claude", Some(UUID_2), dir.path(), None));
            exit_facts(&ledger, &id, false, Some(0), None, None, true);
        }
        assert_eq!(ledger.raw_states().len(), MAX_LEDGER_ROWS);
        assert_eq!(state_of(&ledger, &offer), (SessionEndState::AppQuit, false));
    }

    #[test]
    fn a_full_ledger_evicts_a_corrupt_line_before_any_unactioned_offer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_LEDGER_FILE);
        fs::write(&path, "{corrupt json line\n").unwrap();
        let ledger = SessionLedger::open(&path);
        let first = ledger.record_spawn(spawn_spec(
            "term-0",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        for i in 1..(MAX_LEDGER_ROWS - 1) {
            ledger.record_spawn(spawn_spec(
                &format!("term-{i}"),
                "claude",
                Some(UUID_2),
                dir.path(),
                None,
            ));
        }
        ledger.mark_app_quit();
        ledger.record_spawn(spawn_spec(
            "term-new",
            "claude",
            Some(UUID_3),
            dir.path(),
            None,
        ));
        let states = ledger.raw_states();
        assert_eq!(states.len(), MAX_LEDGER_ROWS);
        assert_eq!(state_of(&ledger, &first), (SessionEndState::AppQuit, false));
        assert!(
            states
                .iter()
                .all(|(_, s, _)| *s != SessionEndState::Unreadable),
            "the corrupt line went first"
        );
    }

    #[test]
    fn ledger_bound_exceeds_max_pty_sessions_and_never_evicts_running_rows() {
        const { assert!(MAX_LEDGER_ROWS >= crate::terminal::MAX_PTY_SESSIONS) };

        let dir = tempfile::tempdir().unwrap();
        let ledger = SessionLedger::open(dir.path().join(SESSION_LEDGER_FILE));
        let mut running_ids = Vec::new();
        for i in 0..(MAX_LEDGER_ROWS + 5) {
            let term_id = format!("running-{i}");
            let row_id = ledger.record_spawn(spawn_spec(
                &term_id,
                "claude",
                Some(UUID_1),
                dir.path(),
                None,
            ));
            running_ids.push(row_id);
        }
        for row_id in &running_ids {
            assert_eq!(
                state_of(&ledger, row_id),
                (SessionEndState::Running, false),
                "Running row {row_id} must never be evicted"
            );
        }
        assert_eq!(ledger.raw_states().len(), MAX_LEDGER_ROWS + 5);
    }

    #[test]
    fn offers_dedupe_by_launcher_and_native_id_and_yield_to_a_running_row() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SessionLedger::open(dir.path().join(SESSION_LEDGER_FILE));
        ledger.record_spawn(spawn_spec(
            "term-a",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        let new = ledger.record_spawn(spawn_spec(
            "term-b",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        let other = ledger.record_spawn(spawn_spec(
            "term-c",
            "claude",
            Some(UUID_2),
            dir.path(),
            None,
        ));
        ledger.mark_app_quit();
        let view = ledger.view_with(|_, _| Transcript::Found);
        let ids: Vec<&str> = view.offers.iter().map(|o| o.row_id.as_str()).collect();
        assert_eq!(ids, vec![other.as_str(), new.as_str()]);
        assert_eq!(view.reopenable_count, 2);
        // A running session with the same conversation hides its stale offers.
        ledger.record_spawn(spawn_spec(
            "term-d",
            "claude",
            Some(UUID_2),
            dir.path(),
            None,
        ));
        let view = ledger.view_with(|_, _| Transcript::Found);
        assert_eq!(view.offers.len(), 1);
        assert_eq!(view.offers[0].row_id, new);
    }

    /// A program that dies at once can report its exit before the spawn owner
    /// writes its row. The exit is held and applied when the row arrives, so
    /// the row is not left `running` and offered as lost at the next launch.
    #[test]
    fn an_exit_that_beats_its_row_is_applied_when_the_row_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_LEDGER_FILE);
        let ledger = SessionLedger::open(&path);
        assert!(!ledger.record_exit("term-fast", ExitFacts::reaped(false, Some(1), None)));
        let row = ledger.record_spawn(spawn_spec(
            "term-fast",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        assert_eq!(
            state_of(&ledger, &row),
            (SessionEndState::ExitedClean, false)
        );
        drop(ledger);
        let relaunched = SessionLedger::open(&path);
        assert_eq!(relaunched.reconcile_startup(&HashSet::new()), 0);
        assert_eq!(
            relaunched
                .view_with(|_, _| Transcript::Found)
                .reopenable_count,
            0,
            "a session that ended on its own is not offered after a relaunch"
        );
    }

    /// A conversation lost in one reboot and then continued in a later tab
    /// that ended on its own must not be offered again from the older row:
    /// the startup repair revives old rows, and the newest row decides.
    #[test]
    fn an_older_offer_yields_to_a_newer_row_of_any_state_for_the_same_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SessionLedger::open(dir.path().join(SESSION_LEDGER_FILE));
        let lost = ledger.record_spawn(spawn_spec(
            "term-old",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        assert!(ledger.record_exit(
            "term-old",
            ExitFacts {
                error: Some("host ended"),
                ..ExitFacts::default()
            },
        ));
        assert_eq!(state_of(&ledger, &lost).0, SessionEndState::Lost);
        // Continued by hand in a new tab (not a reopen), which then exits cleanly.
        ledger.record_spawn(spawn_spec(
            "term-new",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        assert!(ledger.record_exit("term-new", ExitFacts::reaped(false, Some(0), None)));
        let view = ledger.view_with(|_, _| Transcript::Found);
        assert!(
            view.offers.iter().all(|o| o.row_id != lost),
            "a conversation that was continued and ended cleanly is not offered again"
        );
        assert_eq!(view.reopenable_count, 0);
    }

    #[test]
    fn a_reopen_withdraws_every_other_non_running_row_for_the_same_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SessionLedger::open(dir.path().join(SESSION_LEDGER_FILE));
        let a = ledger.record_spawn(spawn_spec(
            "term-a",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        let b = ledger.record_spawn(spawn_spec(
            "term-b",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        let c = ledger.record_spawn(spawn_spec(
            "term-c",
            "claude",
            Some(UUID_2),
            dir.path(),
            None,
        ));
        ledger.mark_app_quit();
        ledger.record_spawn(spawn_spec(
            "term-r",
            "claude",
            Some(UUID_1),
            dir.path(),
            Some(&b),
        ));
        // Not withdrawn until the reopened session proves itself.
        assert!(!state_of(&ledger, &a).1);
        assert!(!state_of(&ledger, &b).1);
        assert!(ledger.bind_native_id("term-r", "claude", UUID_1));
        assert!(state_of(&ledger, &a).1);
        assert!(state_of(&ledger, &b).1);
        assert!(!state_of(&ledger, &c).1);
    }

    /// Quit, reopen `UUID_1` as `term-r`, and return (ledger, old row id, new row id).
    fn reopened(dir: &Path, native: &str, launcher: &str) -> (SessionLedger, String, String) {
        let ledger = SessionLedger::open(dir.join(SESSION_LEDGER_FILE));
        let old = ledger.record_spawn(spawn_spec("term-old", launcher, Some(native), dir, None));
        ledger.mark_app_quit();
        let new = ledger.record_spawn(spawn_spec(
            "term-r",
            launcher,
            Some(native),
            dir,
            Some(&old),
        ));
        (ledger, old, new)
    }

    fn offered(ledger: &SessionLedger) -> Vec<SessionLedgerOffer> {
        ledger.view_with(|_, _| Transcript::Found).offers
    }

    #[test]
    fn a_reopen_that_dies_at_once_leaves_the_old_offer_with_the_reason() {
        let dir = tempfile::tempdir().unwrap();
        let (ledger, old, new) = reopened(dir.path(), UUID_1, "claude");
        assert!(offered(&ledger).is_empty(), "hidden while the reopen runs");
        assert!(exit_facts(
            &ledger,
            "term-r",
            false,
            Some(1),
            None,
            None,
            true
        ));
        let offers = offered(&ledger);
        assert_eq!(offers.len(), 1, "{offers:?}");
        assert_eq!(offers[0].row_id, old);
        assert!(offers[0]
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("exited with code 1")));
        assert!(
            state_of(&ledger, &new).1,
            "the failed reopen is not a duplicate offer"
        );
        // It survives a restart as the same single offer.
        ledger.flush();
        let reloaded = SessionLedger::open(dir.path().join(SESSION_LEDGER_FILE));
        let offers = offered(&reloaded);
        assert_eq!(offers.len(), 1);
        assert_eq!(offers[0].row_id, old);
        // And can be reopened again.
        reloaded.record_spawn(spawn_spec(
            "term-r2",
            "claude",
            Some(UUID_1),
            dir.path(),
            Some(&old),
        ));
        assert!(offered(&reloaded).is_empty());
    }

    #[test]
    fn a_reopen_is_confirmed_by_session_start_even_without_an_id_change() {
        let dir = tempfile::tempdir().unwrap();
        let (ledger, old, _) = reopened(dir.path(), UUID_1, "claude");
        // The id is unchanged (the spawn already carried it); the bind still confirms.
        ledger.bind_native_id("term-r", "claude", UUID_1);
        assert!(state_of(&ledger, &old).1);
        // A later early-looking exit is now an ordinary exit, not a failed reopen.
        assert!(exit_facts(
            &ledger,
            "term-r",
            false,
            Some(1),
            None,
            None,
            true
        ));
        assert!(offered(&ledger).is_empty());
    }

    #[test]
    fn a_reopen_that_survives_the_window_is_confirmed_lazily() {
        let dir = tempfile::tempdir().unwrap();
        let (ledger, old, new) = reopened(dir.path(), UUID_1, "claude");
        assert!(!ledger.settle_reopens_at(now_ms() + REOPEN_SURVIVAL_MS - 5_000));
        assert!(!state_of(&ledger, &old).1);
        assert!(ledger.settle_reopens_at(now_ms() + REOPEN_SURVIVAL_MS + 1_000));
        assert!(state_of(&ledger, &old).1);
        assert!(!state_of(&ledger, &new).1);
        assert!(offered(&ledger).is_empty());
    }

    #[test]
    fn a_reopen_cut_short_by_quit_leaves_exactly_one_offer() {
        let dir = tempfile::tempdir().unwrap();
        let (ledger, _, new) = reopened(dir.path(), UUID_1, "claude");
        ledger.mark_app_quit();
        let reloaded = SessionLedger::open(dir.path().join(SESSION_LEDGER_FILE));
        let offers = offered(&reloaded);
        assert_eq!(offers.len(), 1, "{offers:?}");
        assert_eq!(offers[0].row_id, new);
    }

    #[test]
    fn a_reopen_lost_to_a_reboot_leaves_exactly_one_offer_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let (ledger, old, new) = reopened(dir.path(), UUID_1, "claude");
        drop(ledger);
        let reloaded = SessionLedger::open(dir.path().join(SESSION_LEDGER_FILE));
        assert!(reloaded.reconcile_startup(&HashSet::new()) > 0);
        let offers = offered(&reloaded);
        assert_eq!(offers.len(), 1, "{offers:?}");
        assert_eq!(offers[0].row_id, old);
        assert!(state_of(&reloaded, &new).1);
    }

    #[test]
    fn an_agy_reopen_without_a_conversation_key_hides_the_old_offer_while_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SessionLedger::open(dir.path().join(SESSION_LEDGER_FILE));
        let old = ledger.record_spawn(spawn_spec("term-old", "agy", None, dir.path(), None));
        ledger.mark_app_quit();
        assert_eq!(offered(&ledger).len(), 1);
        ledger.record_spawn(spawn_spec("term-r", "agy", None, dir.path(), Some(&old)));
        assert!(offered(&ledger).is_empty());
        assert!(exit_facts(
            &ledger,
            "term-r",
            false,
            Some(1),
            None,
            None,
            true
        ));
        assert_eq!(offered(&ledger)[0].row_id, old);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreachable_host_leaves_the_ledger_marked_unreconciled_until_it_answers() {
        use crate::terminal::TerminalSessions;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_LEDGER_FILE);
        let first = SessionLedger::open(&path);
        first.record_spawn(spawn_spec(
            "term-run",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        drop(first);
        let ledger = std::sync::Arc::new(SessionLedger::open(&path));
        let sessions = TerminalSessions::with_unavailable_host("host down".into());
        let sessions = TerminalSessions {
            session_ledger: ledger.clone(),
            ..sessions
        };
        assert_eq!(sessions.reconcile_session_ledger(), 0);
        let view = ledger.view_with(|_, _| Transcript::Found);
        assert!(view.offers.is_empty());
        assert!(
            view.reconcile_pending,
            "an empty view must not read as nothing to recover"
        );
        // Retries are bounded.
        for _ in 0..MAX_RECONCILE_RETRIES {
            assert!(ledger.begin_reconcile_retry());
        }
        assert!(!ledger.begin_reconcile_retry());
        // A reconcile against an answering host completes it.
        ledger.reconcile_startup(&HashSet::new());
        let view = ledger.view_with(|_, _| Transcript::Found);
        assert!(!view.reconcile_pending);
        assert_eq!(view.offers.len(), 1);
        assert!(!ledger.begin_reconcile_retry());
    }

    #[test]
    fn a_session_only_an_older_host_lists_is_not_lost_and_not_reopenable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_LEDGER_FILE);
        let first = SessionLedger::open(&path);
        first.record_spawn(spawn_spec(
            "term-old-host",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        first.record_spawn(spawn_spec(
            "term-gone",
            "claude",
            Some(UUID_2),
            dir.path(),
            None,
        ));
        drop(first);
        let ledger = SessionLedger::open(&path);
        let foreign = ForeignHolds {
            held: HashSet::from(["term-old-host".to_owned()]),
            unverified: false,
        };
        ledger.reconcile_startup_with(&HashSet::new(), &foreign);
        let view = ledger.view_with(|_, _| Transcript::Found);
        let held = view
            .offers
            .iter()
            .find(|o| o.terminal_id.as_deref() == Some("term-old-host"))
            .expect("shown");
        assert!(!held.resumable);
        assert_eq!(held.reason.as_deref(), Some(OLDER_HOST_REASON));
        assert_eq!(view.reopenable_count, 1, "only the genuinely lost row");
        // Reopen all offers only resumable rows.
        assert!(view
            .offers
            .iter()
            .filter(|o| o.resumable)
            .all(|o| o.terminal_id.as_deref() == Some("term-gone")));
        // Once the older host lets go, the next reconcile loses it.
        ledger.reconcile_startup_with(&HashSet::new(), &ForeignHolds::default());
        assert_eq!(
            ledger.view_with(|_, _| Transcript::Found).reopenable_count,
            2
        );
    }

    #[test]
    fn an_older_host_that_could_not_be_asked_makes_rows_unverified_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SessionLedger::open(dir.path().join(SESSION_LEDGER_FILE));
        ledger.record_spawn(spawn_spec(
            "term-x",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        let foreign = ForeignHolds {
            held: HashSet::new(),
            unverified: true,
        };
        ledger.reconcile_startup_with(&HashSet::new(), &foreign);
        let view = ledger.view_with(|_, _| Transcript::Found);
        assert_eq!(view.reopenable_count, 0);
        assert_eq!(
            view.offers[0].reason.as_deref(),
            Some(UNVERIFIED_HOST_REASON)
        );
        assert!(!view.offers[0].resumable);
    }

    #[cfg(unix)]
    #[test]
    fn older_host_reports_map_to_held_ids_and_unverified() {
        use crate::terminal::host::legacy::{LegacyHostInfo, LegacySession, LegacyStatus};
        let report = |status| crate::terminal::LegacyHostReport {
            protocol: 4,
            socket: std::path::PathBuf::from("/x"),
            status,
        };
        let session = LegacySession {
            id: "term-4-1".into(),
            program: "claude".into(),
            cwd: String::new(),
            repo: String::new(),
            launcher: None,
            run_id: None,
            title: None,
            parent_session_id: None,
            detached: true,
            ending: false,
            quiet_ms: None,
        };
        let listed = report(LegacyStatus::Listed {
            info: LegacyHostInfo {
                protocol: 4,
                build: "b".into(),
                pid: 1,
                sessions: 1,
            },
            sessions: vec![session],
        });
        let holds = crate::terminal::foreign_holds(&[
            listed,
            report(LegacyStatus::Unreachable {
                reason: "stale".into(),
            }),
        ]);
        assert!(holds.held.contains("term-4-1"));
        assert!(
            !holds.unverified,
            "a socket with no host is gone, not unverified"
        );
        let holds = crate::terminal::foreign_holds(&[report(LegacyStatus::Failed {
            reason: "slow".into(),
        })]);
        assert!(holds.unverified);
    }

    /// A protocol this build cannot speak is never connected to, so a stale
    /// socket left by a host that died in a crash must be judged by its lock:
    /// free means gone (the agents are lost and offered), held means a live
    /// host GitPulse cannot ask (unverified).
    #[cfg(unix)]
    #[test]
    fn a_protocol_without_a_dialect_is_unverified_only_while_its_lock_is_held() {
        use crate::terminal::host::legacy::LegacyStatus;
        let dir = tempfile::tempdir().unwrap();
        let report = crate::terminal::LegacyHostReport {
            protocol: 3,
            socket: dir.path().join(crate::terminal::host::socket_name(3)),
            status: LegacyStatus::NoCompat,
        };
        let stale = crate::terminal::foreign_holds(std::slice::from_ref(&report));
        assert!(
            !stale.unverified,
            "a stale socket with a free lock is a dead host, not one that could not be asked"
        );
        let held = crate::daemon_lock::acquire_named(
            dir.path(),
            &crate::terminal::host::lock_name(3),
            "test",
        );
        assert!(matches!(held, crate::daemon_lock::Acquire::Held(_)));
        let live = crate::terminal::foreign_holds(std::slice::from_ref(&report));
        assert!(
            live.unverified,
            "a live host with no dialect could not be asked"
        );
        drop(held);
    }

    #[test]
    fn a_deliberate_close_of_a_reopen_does_not_restore_the_old_offer() {
        let dir = tempfile::tempdir().unwrap();
        let (ledger, _, _) = reopened(dir.path(), UUID_1, "claude");
        assert!(ledger.mark_user_closed("term-r"));
        assert!(offered(&ledger).is_empty());
    }

    #[test]
    fn newer_schema_v2_rows_are_preserved_verbatim_and_spared_from_bound_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_LEDGER_FILE);
        let future_line = r#"{"v":2,"row_id":"row-future-1","launcher":"claude","repo_path":"/repo","cwd":"/repo","started_at":1,"end_state":"app_quit","future_field":"keep-me"}"#;
        // Seed 1 newer v2 row + MAX_LEDGER_ROWS valid v1 rows so enforce_bound must evict.
        let mut lines = vec![future_line.to_string()];
        for i in 0..MAX_LEDGER_ROWS {
            let row = StoredRow {
                v: LEDGER_SCHEMA_VERSION,
                row_id: format!("row-v1-{i}"),
                terminal_id: Some(format!("term-{i}")),
                launcher: "claude".into(),
                native_id: None,
                repo_path: "/repo".into(),
                start_dir: None,
                cwd: "/repo".into(),
                mode: None,
                started_at: 100 + i as u64,
                ended_at: Some(200 + i as u64),
                end_state: SessionEndState::Lost,
                signal: None,
                exit_code: None,
                last_error: None,
                title: None,
                title_pinned: false,
                withdrawn: false,
                closed_by: None,
                protected: false,
                resume_unconfirmed: false,
                resumes_row_id: None,
                parent_row_id: None,
            };
            lines.push(serde_json::to_string(&row).unwrap());
        }
        fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();

        let (entries, evicted) = load_entries(&path).unwrap();
        assert_eq!(evicted.len(), 1);
        assert!(
            matches!(evicted[0], Entry::Valid(_)),
            "enforce_bound must evict v1 row before newer v2 row"
        );
        assert!(
            entries.iter().any(|e| matches!(
                e,
                Entry::UnsupportedVersion { version: 2, raw_line, detail, .. }
                    if raw_line == future_line && detail.contains("newer Waylode")
            )),
            "newer v2 row must be preserved as UnsupportedVersion"
        );

        // Rewriting through write_entries_atomically preserves the v2 line verbatim.
        write_entries_atomically(&path, &entries).unwrap();
        let persisted = fs::read_to_string(&path).unwrap();
        assert!(persisted.lines().any(|l| l == future_line));
    }

    /// With only live `Running` rows and newer-schema rows left, the bound
    /// evicts the newer-schema rows, oldest first, and never a `Running` row,
    /// even when the `Running` rows alone are over the bound.
    #[test]
    fn only_running_and_newer_schema_rows_left_evicts_newer_oldest_first_never_running() {
        let running = |i: usize| StoredRow {
            v: LEDGER_SCHEMA_VERSION,
            row_id: format!("row-run-{i}"),
            terminal_id: Some(format!("term-{i}")),
            launcher: "claude".into(),
            native_id: None,
            repo_path: "/repo".into(),
            start_dir: None,
            cwd: "/repo".into(),
            mode: None,
            started_at: 100 + i as u64,
            ended_at: None,
            end_state: SessionEndState::Running,
            signal: None,
            exit_code: None,
            last_error: None,
            title: None,
            title_pinned: false,
            withdrawn: false,
            closed_by: None,
            protected: false,
            resume_unconfirmed: false,
            resumes_row_id: None,
            parent_row_id: None,
        };
        let future = |n: usize| {
            format!(
                r#"{{"v":2,"row_id":"row-future-{n}","launcher":"claude","repo_path":"/repo","cwd":"/repo","started_at":1,"end_state":"app_quit"}}"#
            )
        };
        let future_ids = |entries: &[Entry]| -> Vec<String> {
            entries
                .iter()
                .filter_map(|e| match e {
                    Entry::UnsupportedVersion { raw_line, .. } => Some(raw_line.clone()),
                    _ => None,
                })
                .collect()
        };
        let running_count = |entries: &[Entry]| {
            entries
                .iter()
                .filter(|e| matches!(e, Entry::Valid(r) if r.end_state == SessionEndState::Running))
                .count()
        };

        // Three newer-schema rows spread among MAX_LEDGER_ROWS - 1 running
        // rows: two over the bound, so the two oldest newer rows go.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_LEDGER_FILE);
        let mut lines = vec![future(0)];
        for i in 0..MAX_LEDGER_ROWS - 1 {
            lines.push(serde_json::to_string(&running(i)).unwrap());
            if i == 10 {
                lines.push(future(1));
            }
            if i == 20 {
                lines.push(future(2));
            }
        }
        fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();
        let (entries, evicted) = load_entries(&path).unwrap();
        assert_eq!(future_ids(&evicted), vec![future(0), future(1)]);
        assert_eq!(evicted.len(), 2, "only newer-schema rows are evicted");
        assert_eq!(future_ids(&entries), vec![future(2)]);
        assert_eq!(running_count(&entries), MAX_LEDGER_ROWS - 1);
        assert_eq!(entries.len(), MAX_LEDGER_ROWS);

        // Running rows alone over the bound: every newer row goes, no running
        // row does, and the ledger stays over the bound rather than drop one.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_LEDGER_FILE);
        let mut lines = vec![future(3)];
        for i in 0..MAX_LEDGER_ROWS + 1 {
            lines.push(serde_json::to_string(&running(i)).unwrap());
        }
        fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();
        let (entries, evicted) = load_entries(&path).unwrap();
        assert_eq!(future_ids(&evicted), vec![future(3)]);
        assert_eq!(evicted.len(), 1);
        assert_eq!(running_count(&entries), MAX_LEDGER_ROWS + 1);
        assert!(future_ids(&entries).is_empty());
    }

    #[test]
    fn large_newer_schema_v2_row_between_4kib_and_16kib_is_not_truncated_on_rewrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_LEDGER_FILE);
        let padding = "x".repeat(6 * 1024);
        let future_line = format!(
            r#"{{"v":2,"row_id":"row-future-big","launcher":"claude","repo_path":"/repo","cwd":"/repo","started_at":1,"end_state":"app_quit","payload":"{padding}"}}"#
        );
        assert!(future_line.len() > MAX_CORRUPT_RAW_BYTES);
        assert!(future_line.len() < MAX_LINE_BYTES);
        fs::write(&path, format!("{future_line}\n")).unwrap();

        let (entries, evicted) = load_entries(&path).unwrap();
        assert!(evicted.is_empty());
        assert_eq!(entries.len(), 1);
        write_entries_atomically(&path, &entries).unwrap();
        let persisted = fs::read_to_string(&path).unwrap();
        let line = persisted.lines().next().expect("preserved line");
        assert_eq!(line, future_line);
        let reparsed: serde_json::Value =
            serde_json::from_str(line).expect("preserved v2 row must remain valid JSON");
        assert_eq!(reparsed["v"], 2);
        assert_eq!(reparsed["payload"], padding);
    }

    fn test_transcript_index(
        home: PathBuf,
        enable_watcher: bool,
    ) -> Arc<conversation::TranscriptIndex> {
        let h1 = home.clone();
        let h2 = home.clone();
        let h3 = home;
        Arc::new(conversation::TranscriptIndex::start_with(
            conversation::TranscriptIndexRoots {
                claude_dirs: Arc::new(move || {
                    conversation::config_dirs_in(None, None, None, Some(&h1))
                }),
                antigravity_homes: Arc::new(move || {
                    conversation::antigravity_homes_in(None, Some(&h2))
                }),
                home_dir: Arc::new(move || Some(h3.clone())),
            },
            enable_watcher,
            Duration::from_millis(25),
        ))
    }

    #[test]
    fn view_performs_zero_read_dir_calls_after_transcript_index_warmup() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let repo = tmp.path().join("repo");
        let proj = home.join(".claude").join("projects").join("-repo");
        let agy_conv = home
            .join(".gemini")
            .join("antigravity")
            .join("conversations");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(&agy_conv).unwrap();

        fs::write(proj.join(format!("{UUID_1}.jsonl")), "{}\n").unwrap();
        fs::write(agy_conv.join(format!("{UUID_2}.db")), b"agy-data").unwrap();

        let index = test_transcript_index(home, true);
        assert!(!index.is_degraded());
        let warm_reads = index.read_dir_count();
        assert!(warm_reads > 0);

        let ledger = SessionLedger::in_memory().with_transcript_index(Arc::clone(&index));
        ledger.record_spawn(spawn_spec("t-1", "claude", Some(UUID_1), &repo, None));
        ledger.record_spawn(spawn_spec("t-2", "agy", Some(UUID_2), &repo, None));
        ledger.record_spawn(spawn_spec("t-3", "claude", Some(UUID_3), &repo, None));
        assert_eq!(ledger.mark_app_quit(), 3);

        for _ in 0..8 {
            let view = ledger.view();
            assert_eq!(view.offers.len(), 3);
            assert_eq!(view.reopenable_count, 2);
        }
        assert_eq!(
            index.read_dir_count(),
            warm_reads,
            "SessionLedger::view must perform zero read_dir calls while watcher is healthy"
        );
    }

    #[test]
    fn concurrent_mutation_burst_coalesces_writes_and_never_blocks_on_slow_view_probe() {
        let dir = tempfile::tempdir().unwrap();
        let ledger_path = dir.path().join(SESSION_LEDGER_FILE);
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        let ledger = Arc::new(SessionLedger::open(&ledger_path));
        // Seed one ended row so `view_with` invokes the probe closure.
        ledger.record_spawn(spawn_spec("term-seed", "claude", Some(UUID_1), &repo, None));
        assert_eq!(ledger.mark_app_quit(), 1);
        let baseline_writes = ledger.persist_write_count();

        let probe_entered = Arc::new(std::sync::Barrier::new(2));
        let probe_release = Arc::new(std::sync::Barrier::new(2));
        let entered_bg = Arc::clone(&probe_entered);
        let release_bg = Arc::clone(&probe_release);
        let view_ledger = Arc::clone(&ledger);

        let view_thread = std::thread::spawn(move || {
            view_ledger.view_with(move |_, _| {
                entered_bg.wait();
                release_bg.wait();
                Transcript::Found
            })
        });

        // Wait until `view_with` is actively blocked inside the transcript probe.
        probe_entered.wait();

        // While `view_with` is parked in its probe, fire a burst of mutations.
        // Because `view_with` released `self.state` and `persist_locked` is
        // asynchronous, all 60 mutations must finish immediately without deadlock.
        let mut mutation_count = 0usize;
        for i in 0..20 {
            let tid = format!("term-burst-{i}");
            ledger.record_spawn(spawn_spec(&tid, "claude", Some(UUID_2), &repo, None));
            mutation_count += 1;
            assert!(ledger.set_protected(&tid, true));
            mutation_count += 1;
            assert!(ledger.record_exit(&tid, ExitFacts::reaped(false, None, Some("SIGTERM"))));
            mutation_count += 1;
        }
        assert_eq!(mutation_count, 60);

        // Release `view_with` now that the entire mutation burst finished.
        probe_release.wait();
        let view = view_thread.join().unwrap();
        assert_eq!(view.offers.len(), 1);

        ledger.flush();
        let burst_writes = ledger.persist_write_count() - baseline_writes;
        assert!(
            burst_writes >= 1 && burst_writes < mutation_count,
            "expected 60 queued mutations to coalesce into fewer than 60 atomic writes, got {burst_writes}"
        );

        // Reopen from disk and confirm the final generation was durably persisted.
        let reloaded = SessionLedger::open(&ledger_path);
        assert_eq!(reloaded.raw_states().len(), 21);
    }

    #[test]
    fn flush_persists_final_generation_before_returning() {
        let dir = tempfile::tempdir().unwrap();
        let ledger_path = dir.path().join(SESSION_LEDGER_FILE);
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        let ledger = SessionLedger::open(&ledger_path);
        ledger.record_spawn(spawn_spec(
            "term-flush",
            "claude",
            Some(UUID_1),
            &repo,
            None,
        ));
        assert!(ledger.set_protected("term-flush", true));
        assert!(ledger.set_closed_by("term-flush", KillOrigin::BatchClose));
        ledger.flush();

        // Reopen while `ledger` is still alive: `flush()` must have synced the
        // latest generation before returning.
        let reloaded = SessionLedger::open(&ledger_path);
        assert!(reloaded.is_protected("term-flush"));
        let text = fs::read_to_string(&ledger_path).unwrap();
        assert!(text.contains("\"protected\":true"));
        assert!(text.contains("\"closed_by\":\"batch_close\""));
    }

    #[test]
    fn view_dispatcher_coalesces_updates_and_reacts_to_transcript_index_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let repo = tmp.path().join("repo");
        let proj = home.join(".claude").join("projects").join("-repo");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&proj).unwrap();

        let index = test_transcript_index(home, true);
        let ledger = Arc::new(SessionLedger::in_memory().with_transcript_index(index));
        ledger.record_spawn(spawn_spec(
            "term-watch",
            "claude",
            Some(UUID_1),
            &repo,
            None,
        ));
        assert_eq!(ledger.mark_app_quit(), 1);

        let emitted: Arc<Mutex<Vec<SessionLedgerView>>> = Arc::new(Mutex::new(Vec::new()));
        let emitted_cb = Arc::clone(&emitted);
        ledger.bind_view_dispatcher(Arc::new(move |snap| {
            emitted_cb.lock().unwrap().push(snap);
        }));

        // Rapid burst of 15 change notifications should coalesce into far fewer emits.
        for _ in 0..15 {
            ledger.notify_view_changed();
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if !emitted.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let after_burst = emitted.lock().unwrap().len();
        assert!(
            after_burst >= 1 && after_burst < 15,
            "15 rapid notifications should coalesce, got {after_burst}"
        );
        assert_eq!(emitted.lock().unwrap().last().unwrap().reopenable_count, 0);

        // Creating the transcript externally should notify the dispatcher and
        // emit an updated view with `reopenable_count == 1`.
        fs::write(proj.join(format!("{UUID_1}.jsonl")), "{}\n").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut saw_resumable = false;
        while std::time::Instant::now() < deadline {
            if emitted
                .lock()
                .unwrap()
                .last()
                .is_some_and(|v| v.reopenable_count == 1)
            {
                saw_resumable = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            saw_resumable,
            "external transcript creation should trigger a coalesced view update"
        );

        // Prebuilt snapshot dispatch emits the provided snapshot directly.
        let custom = SessionLedgerView {
            offers: Vec::new(),
            reopenable_count: 99,
            unreadable_count: 0,
            reconcile_pending: false,
        };
        ledger.notify_view_snapshot(custom.clone());
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut saw_custom = false;
        while std::time::Instant::now() < deadline {
            if emitted
                .lock()
                .unwrap()
                .last()
                .is_some_and(|v| v.reopenable_count == 99)
            {
                saw_custom = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_custom, "prebuilt snapshot should be emitted as-is");
    }
}
