// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

use super::lifecycle::{self, KillOrigin, RotatingJsonl};
use crate::workbench::{conversation, terminal_command};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::thread::JoinHandle;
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

/// Legacy durable JSONL filename inside GitPulse's config directory (imported
/// once into [`SESSION_LEDGER_DB_FILE`] on open).
pub const SESSION_LEDGER_FILE: &str = "terminal-sessions.v1.jsonl";
/// Durable WAL-mode SQLite filename inside GitPulse's state/config directory.
pub const SESSION_LEDGER_DB_FILE: &str = "terminal-sessions.v1.sqlite";
/// Tauri event emitted whenever the visible recovery offers change.
pub const SESSION_LEDGER_EVENT: &str = "terminal-session-ledger";

/// SQLite `PRAGMA user_version` for [`SESSION_LEDGER_DB_FILE`].
pub(crate) const SESSION_LEDGER_SQLITE_VERSION: i64 = 1;
/// Meta key recording that a legacy JSONL file beside the SQLite database has
/// been imported.
const META_LEGACY_JSONL_IMPORTED: &str = "imported_legacy_jsonl";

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
    /// The person was told that an older terminal host could not be asked whether
    /// it still runs this conversation, and reopens it regardless.
    #[serde(default)]
    pub acknowledge_uncertain: bool,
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
    /// Not `resumable` only because an older terminal host could not be asked
    /// whether it still runs this: a person may reopen it once told so.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unverified: bool,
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
    /// Why nothing of this run is saved: the list could not be opened. Absent
    /// while saving works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_saved: Option<String>,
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
    /// Portable repository ID (`repo:<uuid>`) anchored in `<common_git_dir>/waylode-repo-id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repo_id: Option<String>,
    /// `start_dir` relative to the repository checkout root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start_dir_rel: Option<String>,
    /// `cwd` relative to the repository checkout root (`.` for repo root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cwd_rel: Option<String>,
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
    /// The mode it starts in when that is not one to reopen it in: an agent's
    /// child terminal, whose row never recorded one.
    pub launch_mode: Option<String>,
    pub reopen_row_id: Option<String>,
    /// The earlier conversation it continues, unless as a fork.
    pub resumes: Option<Resumes>,
    /// The logical launcher, named by the caller that chose it. It is never
    /// read back from the spawned program, whose name says nothing about what
    /// the caller meant it to be (an ssh tab for a remote agent is a Claude
    /// session, and a program called `claude` started as a shell is a shell).
    /// Absent means a shell, so a caller that starts an agent must say so.
    pub launcher: Option<super::session_identity::Launcher>,
    /// Where the session runs. Absent means this Mac.
    pub placement: Option<super::session_identity::Placement>,
    /// Environment variable names removed from the spawned PTY child just before
    /// launch (replaces `/usr/bin/env -u` on Windows for interactive SSH tabs).
    pub scrub_env: Vec<String>,
}

/// A conversation a new session continues, by its id and the row it was found in.
#[derive(Debug, Clone, Default)]
pub struct Resumes {
    pub conversation: String,
    pub row_id: Option<String>,
    /// See [`TerminalResume::acknowledge_uncertain`]. Never set for an agent.
    pub acknowledged: bool,
}

struct LedgerState {
    entries: Vec<Entry>,
    load_error: Option<String>,
    /// Exits for sessions with no row yet, oldest first, at most
    /// [`MAX_EARLY_EXITS`]. In memory only: a restart reconciles instead.
    early_exits: std::collections::VecDeque<EarlyExit>,
}

#[derive(Default)]
struct PendingFlush {
    upsert_ids: HashSet<String>,
    delete_ids: HashSet<String>,
    shutdown: bool,
}

impl PendingFlush {
    fn is_empty(&self) -> bool {
        self.upsert_ids.is_empty() && self.delete_ids.is_empty()
    }

    fn enqueue(
        &mut self,
        upsert_ids: impl IntoIterator<Item = String>,
        delete_ids: impl IntoIterator<Item = String>,
    ) {
        for id in upsert_ids {
            self.delete_ids.remove(&id);
            self.upsert_ids.insert(id);
        }
        for id in delete_ids {
            self.upsert_ids.remove(&id);
            self.delete_ids.insert(id);
        }
    }

    fn take(&mut self) -> (HashSet<String>, HashSet<String>) {
        (
            std::mem::take(&mut self.upsert_ids),
            std::mem::take(&mut self.delete_ids),
        )
    }

    /// Puts back what a failed write took. A change queued for the same row in
    /// the meantime is newer and wins.
    fn requeue(&mut self, upsert_ids: HashSet<String>, delete_ids: HashSet<String>) {
        for id in upsert_ids {
            if !self.delete_ids.contains(&id) {
                self.upsert_ids.insert(id);
            }
        }
        for id in delete_ids {
            if !self.upsert_ids.contains(&id) {
                self.delete_ids.insert(id);
            }
        }
    }
}

/// How long the flusher waits after a write that failed, so a database that
/// stays unwritable is retried without a busy loop.
const FLUSH_RETRY_DELAY: Duration = Duration::from_secs(5);

/// Thread-safe, bounded durable store for hosted terminal tab recovery rows.
///
/// Backed by a WAL-mode SQLite database ([`SESSION_LEDGER_DB_FILE`]) with
/// row-level `INSERT ... ON CONFLICT(row_id) DO UPDATE` transactions. Reads
/// acquire `state.read()` and never stall behind SQLite disk writes.
pub struct SessionLedger {
    path: Option<PathBuf>,
    state: Arc<RwLock<LedgerState>>,
    /// Dedicated SQLite writer connection, never locked while holding `state`.
    db: Option<Arc<Mutex<Connection>>>,
    /// Row ids queued for asynchronous/deferred SQLite persistence (e.g., live
    /// title updates discovered during `list_sessions` or startup maintenance).
    pending_flush: Arc<(Mutex<PendingFlush>, Condvar)>,
    /// Background flusher thread, spawned lazily on the first deferred write
    /// and joined on [`Drop`].
    flusher: Mutex<Option<JoinHandle<()>>>,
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
    /// Sessions that were `running` when the ledger opened: an earlier app's.
    carried: HashSet<String>,
}

impl Drop for SessionLedger {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.pending_flush;
            let mut pending = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pending.shutdown = true;
            cvar.notify_all();
        }
        let handle = self
            .flusher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
        // Drain anything queued before shutdown if no background thread ran.
        self.flush_deferred();
    }
}

/// What a close needs to know about a session, from its ledger row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionBrief {
    pub launcher: String,
    pub repo_path: String,
    pub protected: bool,
    /// The permission mode a session still running was started in.
    pub mode: Option<String>,
}

impl SessionLedger {
    /// Creates an in-memory-only ledger (used by `TerminalSessions::default`
    /// in isolated unit tests so tests never touch `~/.config/gitpulse`).
    pub fn in_memory() -> Self {
        Self {
            path: None,
            state: Arc::new(RwLock::new(LedgerState {
                entries: Vec::new(),
                load_error: None,
                early_exits: std::collections::VecDeque::new(),
            })),
            db: None,
            pending_flush: Arc::new((Mutex::new(PendingFlush::default()), Condvar::new())),
            flusher: Mutex::new(None),
            lifecycle: None,
            archive: None,
            repaired_on_open: AtomicUsize::new(0),
            reconcile_pending: AtomicBool::new(false),
            reconcile_attempts: AtomicU32::new(0),
            reconcile_gate: Mutex::new(()),
            elsewhere: Mutex::default(),
            carried: HashSet::new(),
        }
    }

    /// Opens the ledger at `path_layout::resolve_state_entry(SESSION_LEDGER_DB_FILE)`,
    /// importing any legacy `terminal-sessions.v1.jsonl` once, and falling back
    /// to in-memory if no home/state directory exists.
    pub fn for_app() -> Self {
        // Trigger legacy config->state discovery for `terminal-sessions.v1.jsonl`
        // on Linux before opening the SQLite store beside it.
        let _ = crate::path_layout::resolve_state_entry(SESSION_LEDGER_FILE);
        match crate::path_layout::resolve_state_entry(SESSION_LEDGER_DB_FILE) {
            Some(path) => Self::open(path),
            None => {
                let error = "there is no folder to keep it in; set HOME".to_string();
                log::warn!(target: "terminal", "the session ledger is not saved: {error}");
                let ledger = Self::in_memory();
                ledger
                    .state
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .load_error = Some(error);
                ledger
            }
        }
    }

    /// Opens (or initializes) a durable WAL-mode SQLite ledger backed by `path`.
    ///
    /// If `path` ends with `.jsonl` (legacy callers/tests), the SQLite database
    /// is opened at the sibling `.sqlite` path and any existing `.jsonl` file is
    /// imported once into SQLite. Startup repair and trim persistence on an
    /// already-initialized SQLite database are deferred off the caller thread so
    /// cold startup never blocks window creation on disk flushes.
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let requested = path.into();
        let (db_path, legacy_jsonl_path) = resolve_db_and_legacy_paths(&requested);
        let lifecycle = db_path
            .parent()
            .map(|dir| RotatingJsonl::standard(dir.join(lifecycle::LIFECYCLE_FILE)));
        let archive = db_path
            .parent()
            .map(|dir| RotatingJsonl::standard(dir.join(lifecycle::ARCHIVE_FILE)));

        let mut deferred_upserts: Vec<String> = Vec::new();
        let mut deferred_deletes: Vec<String> = Vec::new();
        let mut repaired_count = 0usize;

        let (db, entries, load_error) = match open_or_init_sqlite_store(
            &db_path,
            legacy_jsonl_path.as_deref(),
            archive.as_ref(),
        ) {
            Ok(loaded) => {
                let mut entries = loaded.entries;
                repaired_count = loaded.repaired_during_import;
                if !loaded.imported_legacy {
                    // Existing SQLite store: apply repair and cap trim in
                    // memory now, and defer SQLite persistence off the
                    // pre-window startup path.
                    let repaired_ids = repair_unobserved_entries(&mut entries);
                    repaired_count += repaired_ids.len();
                    deferred_upserts.extend(repaired_ids);
                    let evicted = enforce_bound(&mut entries);
                    if !evicted.is_empty() {
                        archive_evicted(archive.as_ref(), &evicted);
                        deferred_deletes.extend(evicted.iter().map(|e| entry_row_id(e).to_owned()));
                    }
                }
                (
                    Some(Arc::new(Mutex::new(loaded.conn))),
                    entries,
                    loaded.import_error,
                )
            }
            Err(error) => {
                log::warn!(
                    target: "terminal",
                    "session ledger at {} could not be opened: {error}",
                    db_path.display()
                );
                (None, Vec::new(), Some(error))
            }
        };
        let carried = running_ids(&entries);
        let ledger = Self {
            path: Some(db_path),
            state: Arc::new(RwLock::new(LedgerState {
                entries,
                load_error,
                early_exits: std::collections::VecDeque::new(),
            })),
            db,
            pending_flush: Arc::new((Mutex::new(PendingFlush::default()), Condvar::new())),
            flusher: Mutex::new(None),
            lifecycle,
            archive,
            repaired_on_open: AtomicUsize::new(repaired_count),
            reconcile_pending: AtomicBool::new(true),
            reconcile_attempts: AtomicU32::new(0),
            reconcile_gate: Mutex::new(()),
            elsewhere: Mutex::default(),
            carried,
        };

        if !deferred_upserts.is_empty() || !deferred_deletes.is_empty() {
            ledger.queue_deferred_without_spawning(deferred_upserts, deferred_deletes);
        }
        ledger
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
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.entries.iter().rev().find_map(|entry| match entry {
            Entry::Valid(row) if row.terminal_id.as_deref() == Some(terminal_id) => {
                let running = !row.withdrawn && row.end_state == SessionEndState::Running;
                Some(SessionBrief {
                    launcher: row.launcher.clone(),
                    repo_path: row.repo_path.clone(),
                    // Only a live, unwithdrawn row protects: terminal ids
                    // repeat across restarts, and an old row that ended must
                    // never shield an unrelated session that reuses its id.
                    protected: row.protected && running,
                    mode: row.mode.clone().filter(|_| running),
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
        let dirty_id = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut dirty_id = None;
            for entry in guard.entries.iter_mut().rev() {
                let Entry::Valid(row) = entry else { continue };
                if row.terminal_id.as_deref() != Some(terminal_id) {
                    continue;
                }
                if row.protected != protected {
                    row.protected = protected;
                    dirty_id = Some(row.row_id.clone());
                }
                break;
            }
            dirty_id
        };
        if let Some(id) = dirty_id {
            self.persist_changes([id], std::iter::empty());
            true
        } else {
            false
        }
    }

    /// Notes which route asked for each of `terminal_ids` to be closed, in one
    /// write. Returns how many rows changed.
    pub fn set_closed_by_many(&self, terminal_ids: &[String], origin: KillOrigin) -> usize {
        let dirty_ids = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut dirty_ids = Vec::new();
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
                        dirty_ids.push(row.row_id.clone());
                    }
                }
            }
            dirty_ids
        };
        let changed = dirty_ids.len();
        if changed > 0 {
            self.persist_changes(dirty_ids, std::iter::empty());
        }
        changed
    }

    /// Notes which route asked for `terminal_id` to be closed. Returns whether
    /// a row changed; a session with no row has nowhere to carry it.
    pub fn set_closed_by(&self, terminal_id: &str, origin: KillOrigin) -> bool {
        let dirty_id = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut dirty_id = None;
            for entry in guard.entries.iter_mut().rev() {
                let Entry::Valid(row) = entry else { continue };
                if row.terminal_id.as_deref() != Some(terminal_id) {
                    continue;
                }
                if row.closed_by != Some(origin) {
                    row.closed_by = Some(origin);
                    dirty_id = Some(row.row_id.clone());
                }
                break;
            }
            dirty_id
        };
        if let Some(id) = dirty_id {
            self.persist_changes([id], std::iter::empty());
            true
        } else {
            false
        }
    }

    /// The newest row recorded for the tab `terminal_id`.
    pub fn row_id_for_terminal(&self, terminal_id: &str) -> Option<String> {
        let guard = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.entries.iter().rev().find_map(|entry| match entry {
            Entry::Valid(row) if row.terminal_id.as_deref() == Some(terminal_id) => {
                Some(row.row_id.clone())
            }
            _ => None,
        })
    }

    /// Path of the durable SQLite database file, or `None` when in-memory.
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
        let start_dir_clean = spec.start_dir.filter(|s| !s.is_empty() && s != ".");
        let repo_root_path = Path::new(&spec.repo_path);
        let repo_id = crate::portable_repo_id::read_for_checkout(repo_root_path);
        let cwd_rel =
            crate::portable_repo_id::repo_relative_path(repo_root_path, Path::new(&spec.cwd));
        let start_dir_rel = start_dir_clean.as_deref().and_then(|s| {
            let p = Path::new(s);
            if p.is_absolute() {
                crate::portable_repo_id::repo_relative_path(repo_root_path, p)
            } else {
                Some(s.to_owned())
            }
        });
        let (spawned_launcher, spawned_repo, spawned_terminal, evicted, evicted_ids, early) = {
            let mut guard = self
                .state
                .write()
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
                start_dir: start_dir_clean,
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
                repo_id,
                start_dir_rel,
                cwd_rel,
            };
            let spawned_launcher = row.launcher.clone();
            let spawned_repo = row.repo_path.clone();
            let spawned_terminal = row.terminal_id.clone();
            guard.entries.push(Entry::Valid(Box::new(row)));
            let evicted = enforce_bound(&mut guard.entries);
            let evicted_ids: Vec<String> =
                evicted.iter().map(|e| entry_row_id(e).to_owned()).collect();
            let early = spawned_terminal.as_deref().and_then(|id| {
                let at = guard.early_exits.iter().position(|e| e.terminal_id == id)?;
                guard.early_exits.remove(at)
            });
            (
                spawned_launcher,
                spawned_repo,
                spawned_terminal,
                evicted,
                evicted_ids,
                early,
            )
        };
        self.persist_changes([row_id.clone()], evicted_ids);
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
        let (dirty_id, offer_changed) = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut dirty_id = None;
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
                    dirty_id = Some(row.row_id.clone());
                    offer_changed = !row.withdrawn && is_offer_end_state(row.end_state);
                }
                break;
            }
            (dirty_id, offer_changed)
        };
        if let Some(id) = dirty_id {
            self.persist_changes([id], std::iter::empty());
            (true, offer_changed)
        } else {
            (false, false)
        }
    }

    /// Resolves the best known session title for `terminal_id` by combining a
    /// live host `OSC 0`/`OSC 2` title with the durable ledger's stored (or
    /// user-pinned) title, queuing any updated title for deferred SQLite
    /// persistence off the caller thread.
    pub fn resolved_title_for_terminal(
        &self,
        terminal_id: &str,
        live_title: Option<&str>,
    ) -> Option<String> {
        let live_clean = live_title
            .map(crate::alerts::scan::sanitize_osc_title)
            .filter(|t| !t.is_empty());
        // Fast read path: avoid write lock when the title is unchanged or pinned.
        {
            let guard = self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut needs_update = false;
            let mut resolved: Option<String> = None;
            for entry in guard.entries.iter().rev() {
                let Entry::Valid(row) = entry else { continue };
                if row.terminal_id.as_deref() != Some(terminal_id) {
                    continue;
                }
                if row.title_pinned && row.title.is_some() {
                    resolved = row.title.clone();
                } else if let Some(ref fresh) = live_clean {
                    if row.title.as_deref() != Some(fresh.as_str()) {
                        needs_update = true;
                    }
                    resolved = Some(fresh.clone());
                } else {
                    resolved = row.title.clone();
                }
                break;
            }
            if !needs_update {
                return resolved.or(live_clean);
            }
        }
        let (resolved, dirty_id) = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut dirty_id = None;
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
                        dirty_id = Some(row.row_id.clone());
                    }
                    resolved = Some(fresh.clone());
                } else {
                    resolved = row.title.clone();
                }
                break;
            }
            (resolved, dirty_id)
        };
        if let Some(id) = dirty_id {
            self.enqueue_deferred([id], std::iter::empty());
        }
        resolved.or(live_clean)
    }

    /// Resolves titles and `protected` flags for a batch of live sessions (used
    /// by `list_sessions`) under a single `RwLock::read` fast-path. Any live
    /// title changes are applied in one brief `RwLock::write` and queued for a
    /// single asynchronous SQLite WAL transaction off the caller thread.
    pub fn resolve_listing_metadata(&self, items: &mut [super::TerminalListing]) {
        if items.is_empty() {
            return;
        }
        let live_clean: Vec<Option<String>> = items
            .iter()
            .map(|item| {
                item.title
                    .as_deref()
                    .map(crate::alerts::scan::sanitize_osc_title)
                    .filter(|t| !t.is_empty())
            })
            .collect();

        // Phase 1: resolve all items under a single shared read lock.
        let mut pending_updates: Vec<(usize, String)> = Vec::new();
        {
            let guard = self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Index newest valid row per terminal_id present in `items`.
            let wanted: HashSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
            let mut newest_by_tid: HashMap<&str, &StoredRow> = HashMap::with_capacity(wanted.len());
            for entry in guard.entries.iter().rev() {
                let Entry::Valid(row) = entry else { continue };
                let Some(tid) = row.terminal_id.as_deref() else {
                    continue;
                };
                if wanted.contains(tid) {
                    newest_by_tid.entry(tid).or_insert(row);
                    if newest_by_tid.len() == wanted.len() {
                        break;
                    }
                }
            }
            for (idx, item) in items.iter_mut().enumerate() {
                let clean = &live_clean[idx];
                if let Some(row) = newest_by_tid.get(item.id.as_str()) {
                    item.protected = row.protected
                        && !row.withdrawn
                        && row.end_state == SessionEndState::Running;
                    if row.title_pinned && row.title.is_some() {
                        item.title = row.title.clone();
                    } else if let Some(fresh) = clean {
                        if row.title.as_deref() != Some(fresh.as_str()) {
                            pending_updates.push((idx, fresh.clone()));
                        }
                        item.title = Some(fresh.clone());
                    } else {
                        item.title = row.title.clone();
                    }
                } else {
                    item.protected = false;
                    item.title = clean.clone();
                }
            }
        }

        if pending_updates.is_empty() {
            return;
        }

        // Phase 2: apply changed titles in memory under one write lock and
        // enqueue them for a single deferred SQLite transaction off-thread.
        let dirty_ids = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut dirty_ids = Vec::with_capacity(pending_updates.len());
            for (idx, fresh) in pending_updates {
                let tid = items[idx].id.as_str();
                for entry in guard.entries.iter_mut().rev() {
                    let Entry::Valid(row) = entry else { continue };
                    if row.terminal_id.as_deref() != Some(tid) {
                        continue;
                    }
                    if row.title_pinned && row.title.is_some() {
                        items[idx].title = row.title.clone();
                    } else if row.title.as_deref() != Some(fresh.as_str()) {
                        row.title = Some(fresh);
                        dirty_ids.push(row.row_id.clone());
                    }
                    break;
                }
            }
            dirty_ids
        };

        if !dirty_ids.is_empty() {
            self.enqueue_deferred(dirty_ids, std::iter::empty());
        }
    }

    /// Associates a validated conversation UUID (from hook `SessionStart` /
    /// `AgentSessionMeta`) with a running or ended tab row.
    pub fn bind_native_id(&self, terminal_id: &str, agent: &str, conversation_id: &str) -> bool {
        if !terminal_command::is_canonical_uuid(conversation_id) {
            return false;
        }
        let normalized_id = conversation_id.trim().to_ascii_lowercase();
        let dirty_ids = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut dirty_ids = Vec::new();
            let mut confirmed: Option<String> = None;
            for entry in guard.entries.iter_mut().rev() {
                let Entry::Valid(row) = entry else { continue };
                if row.terminal_id.as_deref() != Some(terminal_id) {
                    continue;
                }
                let mut row_changed = false;
                if row.launcher == "shell" {
                    row.launcher = normalize_launcher(agent);
                    row_changed = true;
                }
                if row.native_id.as_deref() != Some(normalized_id.as_str()) {
                    row.native_id = Some(normalized_id);
                    row_changed = true;
                }
                if row_changed {
                    dirty_ids.push(row.row_id.clone());
                }
                // SessionStart fired: the agent is alive, whether or not the id moved.
                if row.resume_unconfirmed {
                    confirmed = Some(row.row_id.clone());
                }
                break;
            }
            if let Some(id) = confirmed {
                dirty_ids.extend(confirm_reopen(&mut guard.entries, &id));
            }
            dirty_ids
        };
        if !dirty_ids.is_empty() {
            self.persist_changes(dirty_ids, std::iter::empty());
            true
        } else {
            false
        }
    }

    /// Marks a tab closed by explicit user action (`cmd_terminal_kill`) as
    /// cleanly withdrawn so it is never offered for reopen.
    pub fn mark_user_closed(&self, terminal_id: &str) -> bool {
        let dirty_ids = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = now_ms();
            let mut dirty_ids = Vec::new();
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
                    dirty_ids.push(row.row_id.clone());
                }
                if row.resume_unconfirmed {
                    confirmed = Some(row.row_id.clone());
                }
                break;
            }
            if let Some(id) = confirmed {
                dirty_ids.extend(confirm_reopen(&mut guard.entries, &id));
            }
            dirty_ids
        };
        if !dirty_ids.is_empty() {
            self.persist_changes(dirty_ids, std::iter::empty());
            true
        } else {
            false
        }
    }

    /// Marks a tab GitPulse closed on the person's click to give its memory back
    /// (`sysload::activity::park`) as [`SessionEndState::AppQuit`], so it is
    /// offered for reopening with its conversation resumed and the hangup
    /// that follows cannot overwrite it ([`Self::record_exit`] never does).
    /// Unlike [`Self::mark_user_closed`] it is never withdrawn: a parked
    /// session is meant to come back. Returns whether a row changed.
    pub fn mark_parked(&self, terminal_id: &str) -> bool {
        let dirty_ids = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = now_ms();
            let mut dirty_ids = Vec::new();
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
                dirty_ids.push(row.row_id.clone());
                if row.resume_unconfirmed {
                    confirmed = Some(row.row_id.clone());
                }
                break;
            }
            if let Some(id) = confirmed {
                dirty_ids.extend(confirm_reopen(&mut guard.entries, &id));
            }
            dirty_ids
        };
        if !dirty_ids.is_empty() {
            self.persist_changes(dirty_ids, std::iter::empty());
            true
        } else {
            false
        }
    }

    /// Marks every non-withdrawn `Running` row as [`SessionEndState::AppQuit`]
    /// synchronously and commits them in a single SQLite transaction before
    /// teardown sends `SIGHUP`. A session that runs on another host, or may, does
    /// not end with this app: its row stays `running`, and the next launch asks
    /// that host again.
    pub fn mark_app_quit(&self) -> usize {
        self.mark_app_quit_with(&HashSet::new())
    }

    /// [`Self::mark_app_quit`], given the sessions this app's own host lists:
    /// they end with it, also when the ledger was never reconciled.
    pub fn mark_app_quit_with(&self, own: &HashSet<String>) -> usize {
        let (count, dirty_ids) = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = now_ms();
            let mut count = 0;
            let mut dirty_ids = Vec::new();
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
            for id in alive {
                dirty_ids.extend(confirm_reopen(&mut guard.entries, &id));
            }
            dirty_ids.extend(settle_reopens(&mut guard.entries, now));
            let elsewhere = self.elsewhere_ids();
            let unsettled = self.reconcile_pending();
            for entry in &mut guard.entries {
                let Entry::Valid(row) = entry else { continue };
                if row.withdrawn || row.end_state != SessionEndState::Running {
                    continue;
                }
                if row.terminal_id.as_deref().is_some_and(|id| {
                    elsewhere.contains(id)
                        || (unsettled && self.carried.contains(id) && !own.contains(id))
                }) {
                    continue;
                }
                row.end_state = SessionEndState::AppQuit;
                row.ended_at = Some(now);
                ensure_agy_fallback(row);
                dirty_ids.push(row.row_id.clone());
                count += 1;
            }
            (count, dirty_ids)
        };
        // Always drain any deferred title/maintenance writes synchronously in
        // the same transaction so teardown commits everything before SIGHUP.
        if !dirty_ids.is_empty() {
            self.persist_changes(dirty_ids, std::iter::empty());
        } else {
            self.flush_deferred();
        }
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
        let dirty_ids = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            settle_reopens(&mut guard.entries, now)
        };
        if !dirty_ids.is_empty() {
            self.persist_changes(dirty_ids, std::iter::empty());
            true
        } else {
            false
        }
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
        let dirty_ids = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            repair_unobserved_entries(&mut guard.entries)
        };
        let repaired = dirty_ids.len();
        if repaired > 0 {
            self.persist_changes(dirty_ids, std::iter::empty());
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
        let (changed, dirty_ids) = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = now_ms();
            let signal = facts.signal.map(str::trim).filter(|s| !s.is_empty());
            let error = facts.error.map(str::trim).filter(|e| !e.is_empty());
            let mut changed = false;
            // A reopened session that lived long enough is confirmed before the
            // exit is classified, so only an early exit can fail the reopen.
            let mut dirty_ids = settle_reopens(&mut guard.entries, now);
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
                        if row.last_error.is_some() {
                            dirty_ids.push(row.row_id.clone());
                            changed = true;
                        }
                    }
                    break;
                }
                if row.end_state == SessionEndState::AppQuit || row.withdrawn {
                    break;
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
                dirty_ids.push(row.row_id.clone());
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
                let reopen_dirty = if deliberate {
                    confirm_reopen(&mut guard.entries, &id)
                } else {
                    fail_reopen(&mut guard.entries, &id, &why)
                };
                if !reopen_dirty.is_empty() {
                    dirty_ids.extend(reopen_dirty);
                    changed = true;
                }
            }
            (changed, dirty_ids)
        };
        if !dirty_ids.is_empty() {
            self.persist_changes(dirty_ids, std::iter::empty());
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
        self.settle(live_terminal_ids, foreign, None)
    }

    /// The sessions of rows that are `running` now.
    pub fn running_terminal_ids(&self) -> HashSet<String> {
        let guard = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        running_ids(&guard.entries)
    }

    /// The sessions the last reconcile left to another host.
    pub fn elsewhere_ids(&self) -> HashSet<String> {
        self.elsewhere
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect()
    }

    /// Why the row is not this app's to reopen, when the last reconcile left its
    /// session to another host.
    fn elsewhere_reason(&self, row: &StoredRow) -> Option<&'static str> {
        if row.withdrawn || row.end_state != SessionEndState::Running {
            return None;
        }
        self.elsewhere
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(row.terminal_id.as_deref()?)
            .copied()
    }

    /// The terminals of the conversation `resumes` that the last reconcile left to
    /// another host.
    pub(crate) fn left_elsewhere(&self, resumes: &Resumes) -> HashSet<String> {
        let named = |row: &StoredRow| {
            resumes.row_id.as_deref() == Some(row.row_id.as_str())
                || conversation_key(row)
                    .is_some_and(|(_, id)| id.eq_ignore_ascii_case(&resumes.conversation))
        };
        let guard = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Valid(row) if named(row) && self.elsewhere_reason(row).is_some() => {
                    row.terminal_id.clone()
                }
                _ => None,
            })
            .collect()
    }

    /// [`Self::reconcile_startup_with`] for the sessions in `only`, when given:
    /// a caller names those it knew before it asked for `live_terminal_ids`, so
    /// one started since is not taken for lost.
    pub fn settle(
        &self,
        live_terminal_ids: &HashSet<String>,
        foreign: &ForeignHolds,
        only: Option<&HashSet<String>>,
    ) -> usize {
        let (count, dirty_ids, elsewhere) = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = now_ms();
            let mut count = 0;
            let mut dirty_ids = Vec::new();
            // A reopen that outlived the window before the crash is confirmed; one
            // that did not, and is no longer live, fails below and the old offer
            // stands, so exactly one row offers the conversation either way.
            let settled_before = settle_reopens(&mut guard.entries, now);
            if !settled_before.is_empty() {
                dirty_ids.extend(settled_before);
                count += 1;
            }
            let mut elsewhere: HashMap<String, &'static str> = HashMap::new();
            for entry in &mut guard.entries {
                let Entry::Valid(row) = entry else { continue };
                if row.withdrawn || row.end_state != SessionEndState::Running {
                    continue;
                }
                let named = |ids: &HashSet<String>| {
                    row.terminal_id.as_deref().is_none_or(|id| ids.contains(id))
                };
                if !only.is_none_or(named) {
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
                dirty_ids.push(row.row_id.clone());
                count += 1;
            }
            let settled_after = settle_reopens(&mut guard.entries, now);
            if !settled_after.is_empty() {
                dirty_ids.extend(settled_after);
                count += 1;
            }
            (count, dirty_ids, elsewhere)
        };
        if !dirty_ids.is_empty() {
            self.persist_changes(dirty_ids, std::iter::empty());
        } else {
            // Drain any deferred startup repair/trim writes off the main thread.
            self.flush_deferred();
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
        let (changed, upsert_ids, delete_ids) = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = guard.entries.len();
            let mut upsert_ids = Vec::new();
            let mut delete_ids = Vec::new();
            let mut changed = false;
            guard.entries.retain(|entry| match entry {
                Entry::Corrupt { row_id: id, .. }
                | Entry::UnsupportedVersion { row_id: id, .. } => {
                    if id == row_id {
                        changed = true;
                        delete_ids.push(id.clone());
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
                        upsert_ids.push(row.row_id.clone());
                        changed = true;
                    }
                }
            }
            (changed, upsert_ids, delete_ids)
        };
        if changed {
            self.persist_changes(upsert_ids, delete_ids);
        }
        changed
    }

    /// Attaches a per-row error when Reopen fails (e.g., gone `cwd`) without
    /// withdrawing the row so it stays listed (`S2-03`).
    pub fn record_reopen_failure(&self, row_id: &str, error: String) -> Option<SessionLedgerOffer> {
        let updated = {
            let mut guard = self
                .state
                .write()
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
            updated
        };
        let row = updated?;
        self.persist_changes([row.row_id.clone()], std::iter::empty());
        Some(project_valid_row(&row, |prov, sid| {
            conversation::check_session_resumability(prov, Some(sid), Path::new(&row.cwd))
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
        let (found, dirty_id) = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut found: Option<SessionLedgerOffer> = None;
            let mut dirty_id = None;
            for entry in &mut guard.entries {
                match entry {
                    Entry::Corrupt {
                        row_id: id, detail, ..
                    }
                    | Entry::UnsupportedVersion {
                        row_id: id, detail, ..
                    } if id == row_id => {
                        found = Some(project_corrupt_row(id, detail));
                        break;
                    }
                    Entry::Valid(row) if row.row_id == row_id && !row.withdrawn => {
                        let effective_cwd = resolve_effective_cwd(row);
                        let check = conversation::check_session_resumability_with(
                            &row.launcher,
                            row.native_id.as_deref(),
                            Path::new(&effective_cwd),
                            |prov, sid| probe(prov, sid),
                        );
                        if !check.resumable {
                            if row.last_error != check.reason {
                                row.last_error = check.reason.clone();
                                dirty_id = Some(row.row_id.clone());
                            }
                        } else if row.last_error.take().is_some() {
                            dirty_id = Some(row.row_id.clone());
                        }
                        let offer = project_valid_row_with_status(row, check);
                        found = Some(match self.elsewhere_reason(row) {
                            Some(reason) => offer_elsewhere(offer, reason),
                            None => offer,
                        });
                        break;
                    }
                    _ => {}
                }
            }
            (found, dirty_id)
        };
        if let Some(id) = dirty_id {
            self.persist_changes([id], std::iter::empty());
        }
        found
            .map(|offer| SessionReopenCheck { offer })
            .ok_or_else(|| format!("Session ledger row {row_id:?} was not found."))
    }

    /// Verifies right now whether `row_id` can be reopened against real disk
    /// transcripts and checkout paths.
    pub fn check_reopen(&self, row_id: &str) -> Result<SessionReopenCheck, String> {
        let configs = conversation::claude_config_dirs();
        let agy_homes = conversation::antigravity_homes();
        let codex_root = crate::ingest::codex_sessions_root();
        self.check_reopen_with(row_id, |provider, sid| {
            probe_with_dirs(&configs, &agy_homes, codex_root.as_deref(), provider, sid)
        })
    }

    /// Projects the durable ledger with an injected transcript probe (for tests).
    ///
    /// Uses a shared `RwLock::read` fast-path so `view` never stalls behind
    /// SQLite disk writes; only acquires a brief write lock if an unconfirmed
    /// reopen has crossed its settlement threshold.
    pub(crate) fn view_with<F>(&self, mut probe: F) -> SessionLedgerView
    where
        F: FnMut(&str, &str) -> conversation::Transcript,
    {
        let now = now_ms();
        let needs_settle = {
            let guard = self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            needs_reopen_settlement(&guard.entries, now)
        };
        if needs_settle {
            let dirty_ids = {
                let mut guard = self
                    .state
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                settle_reopens(&mut guard.entries, now)
            };
            if !dirty_ids.is_empty() {
                self.enqueue_deferred(dirty_ids, std::iter::empty());
            }
        }
        let guard = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Rows an unconfirmed reopen is standing in for: hidden while it runs
        // even when they name no conversation (agy's continue sentinel).
        let reopening: HashSet<&str> = guard
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Valid(row) if row.resume_unconfirmed && !row.withdrawn => {
                    row.resumes_row_id.as_deref()
                }
                _ => None,
            })
            .collect();
        let mut offers = Vec::new();
        if let Some(err) = &guard.load_error {
            offers.push(project_corrupt_row("corrupt-ledger-file", err));
        }
        // Cache repeated (provider, session_id) transcript filesystem probes within one view build.
        let mut cache: HashMap<(String, String), conversation::Transcript> = HashMap::new();
        let mut offer_of = |row: &StoredRow| {
            project_valid_row(row, |prov, sid| {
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
            })
        };
        // One offer per conversation: the newest row of any state wins, and a
        // conversation that is running again offers nothing. A conversation
        // continued in a later tab that then ended cleanly, or was closed,
        // must not be offered again from an older row.
        let mut taken: HashSet<(String, String)> = guard
            .entries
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
        for entry in guard.entries.iter().rev() {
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
                    // Alive on a host this one is not, or perhaps: shown.
                    if let Some(reason) = self.elsewhere_reason(row) {
                        if !reopening.contains(row.row_id.as_str()) {
                            offers.push(offer_elsewhere(offer_of(row), reason));
                        }
                        continue;
                    }
                    let newest = conversation_key(row).is_none_or(|key| taken.insert(key));
                    if !newest
                        || reopening.contains(row.row_id.as_str())
                        || row.withdrawn
                        || !is_offer_end_state(row.end_state)
                    {
                        continue;
                    }
                    offers.push(offer_of(row));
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
            not_saved: guard.load_error.clone().filter(|_| self.db.is_none()),
        }
    }

    /// Projects the durable ledger against live transcript directories on disk.
    pub fn view(&self) -> SessionLedgerView {
        let configs = conversation::claude_config_dirs();
        let agy_homes = conversation::antigravity_homes();
        let codex_root = crate::ingest::codex_sessions_root();
        self.view_with(|provider, sid| {
            probe_with_dirs(&configs, &agy_homes, codex_root.as_deref(), provider, sid)
        })
    }

    /// Emits `SESSION_LEDGER_EVENT` to all webview listeners with the current view.
    #[cfg(feature = "gui")]
    pub fn emit_view<R: tauri::Runtime>(&self, app: &tauri::AppHandle<R>) {
        use tauri::Emitter as _;
        let snapshot = self.view();
        if let Err(error) = app.emit(SESSION_LEDGER_EVENT, snapshot) {
            log::warn!(target: "terminal", "failed to emit {SESSION_LEDGER_EVENT}: {error}");
        }
    }

    /// Raw snapshot helper for tests checking exact persisted `end_state`.
    #[cfg(test)]
    fn raw_states(&self) -> Vec<(String, SessionEndState, bool)> {
        let guard = self
            .state
            .read()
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

    /// Gives the tabs of a moved worktree its new place, so that a closed one
    /// opens there again. Nothing runs in it: a move waits for that.
    pub fn follow_moved_worktree(&self, moved: &crate::engine::worktree_move::Relocated) {
        let changed: Vec<String> = {
            let mut state = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .entries
                .iter_mut()
                .filter_map(|entry| match entry {
                    Entry::Valid(row) => carry_row(row, moved).then(|| row.row_id.clone()),
                    Entry::Corrupt { .. } | Entry::UnsupportedVersion { .. } => None,
                })
                .collect()
        };
        if !changed.is_empty() {
            self.persist_changes(changed, []);
        }
    }

    /// Synchronously drains any queued deferred writes (e.g., startup repair,
    /// trim, or live title updates) in a single SQLite WAL transaction.
    pub fn flush_deferred(&self) {
        let Some(db) = self.db.as_ref() else { return };
        flush_dirty_to_sqlite(
            db,
            &self.state,
            &self.pending_flush,
            [],
            [],
            self.path.as_deref(),
        );
    }

    fn persist_changes(
        &self,
        upsert_ids: impl IntoIterator<Item = String>,
        delete_ids: impl IntoIterator<Item = String>,
    ) {
        let Some(db) = self.db.as_ref() else { return };
        flush_dirty_to_sqlite(
            db,
            &self.state,
            &self.pending_flush,
            upsert_ids,
            delete_ids,
            self.path.as_deref(),
        );
    }

    fn queue_deferred_without_spawning(
        &self,
        upsert_ids: impl IntoIterator<Item = String>,
        delete_ids: impl IntoIterator<Item = String>,
    ) {
        if self.db.is_none() {
            return;
        }
        let (lock, cvar) = &*self.pending_flush;
        let mut pending = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.enqueue(upsert_ids, delete_ids);
        cvar.notify_one();
    }

    fn enqueue_deferred(
        &self,
        upsert_ids: impl IntoIterator<Item = String>,
        delete_ids: impl IntoIterator<Item = String>,
    ) {
        if self.db.is_none() {
            return;
        }
        self.queue_deferred_without_spawning(upsert_ids, delete_ids);
        self.ensure_flusher_started();
    }

    fn ensure_flusher_started(&self) {
        let Some(db) = self.db.as_ref().cloned() else {
            return;
        };
        let mut slot = self
            .flusher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_some() {
            return;
        }
        let state = self.state.clone();
        let pending_flush = self.pending_flush.clone();
        let path_for_log = self.path.clone();
        match crate::supervisor::spawn_one_of_many(
            "session-ledger-flusher",
            "session-ledger-flusher",
            move || loop {
                {
                    let (lock, cvar) = &*pending_flush;
                    let mut pending = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    while pending.is_empty() && !pending.shutdown {
                        pending = cvar
                            .wait(pending)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                    if pending.is_empty() && pending.shutdown {
                        break;
                    }
                }
                if !flush_dirty_to_sqlite(
                    &db,
                    &state,
                    &pending_flush,
                    [],
                    [],
                    path_for_log.as_deref(),
                ) {
                    // Closing makes its own last attempt after this thread ends.
                    let (lock, cvar) = &*pending_flush;
                    let pending = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let (pending, _) = cvar
                        .wait_timeout_while(pending, FLUSH_RETRY_DELAY, |p| !p.shutdown)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if pending.shutdown {
                        break;
                    }
                }
            },
        ) {
            Ok(handle) => {
                *slot = Some(handle);
            }
            Err(error) => {
                log::warn!(
                    target: "terminal",
                    "could not spawn session-ledger flusher thread, flushing inline: {error}"
                );
                drop(slot);
                self.flush_deferred();
            }
        }
    }
}

fn clone_transcript(t: &conversation::Transcript) -> conversation::Transcript {
    match t {
        conversation::Transcript::Found => conversation::Transcript::Found,
        conversation::Transcript::Absent => conversation::Transcript::Absent,
        conversation::Transcript::Unknown(why) => conversation::Transcript::Unknown(why.clone()),
    }
}

fn probe_with_dirs(
    configs: &conversation::ClaudeConfigDirs,
    agy_homes: &[PathBuf],
    codex_root: Option<&Path>,
    provider: &str,
    sid: &str,
) -> conversation::Transcript {
    if provider == "agy" || provider == "antigravity" {
        conversation::search_antigravity_homes(agy_homes, sid)
    } else if provider == "codex" {
        conversation::search_codex_sessions(codex_root, sid)
    } else {
        conversation::search_claude_configs(configs, sid)
    }
}

fn entry_row_id(entry: &Entry) -> &str {
    match entry {
        Entry::Valid(row) => &row.row_id,
        Entry::UnsupportedVersion { row_id, .. } | Entry::Corrupt { row_id, .. } => row_id,
    }
}

fn repair_unobserved_entries(entries: &mut [Entry]) -> Vec<String> {
    let mut repaired_ids = Vec::new();
    for entry in entries {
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
            repaired_ids.push(row.row_id.clone());
        }
    }
    repaired_ids
}

/// The reopened session `new_row_id` is alive: clear its flag and withdraw
/// the row it reopened plus every other non-running row for the same
/// conversation, so nothing offers it a second time. Returns the `row_id`s
/// that changed.
fn confirm_reopen(entries: &mut [Entry], new_row_id: &str) -> Vec<String> {
    let mut old_id = None;
    let mut key = None;
    let mut dirty = Vec::new();
    for entry in entries.iter_mut() {
        let Entry::Valid(row) = entry else { continue };
        if row.row_id == new_row_id && row.resume_unconfirmed {
            row.resume_unconfirmed = false;
            old_id = row.resumes_row_id.take();
            key = conversation_key(row);
            dirty.push(row.row_id.clone());
            break;
        }
    }
    let Some(old_id) = old_id else { return dirty };
    for entry in entries.iter_mut() {
        let Entry::Valid(other) = entry else { continue };
        let sibling = other.end_state != SessionEndState::Running
            && key.is_some()
            && conversation_key(other) == key;
        if !other.withdrawn && (other.row_id == old_id || sibling) && other.row_id != new_row_id {
            other.withdrawn = true;
            other.last_error = None;
            dirty.push(other.row_id.clone());
        }
    }
    dirty
}

/// The reopened session `new_row_id` ended before proving itself: withdraw it
/// (it is not a second offer), keep it marked as a failed reopen so it does
/// not hide the conversation, and put `why` on the row that is still offered.
/// Returns the `row_id`s that changed.
fn fail_reopen(entries: &mut [Entry], new_row_id: &str, why: &str) -> Vec<String> {
    let mut old_id = None;
    let mut dirty = Vec::new();
    for entry in entries.iter_mut() {
        let Entry::Valid(row) = entry else { continue };
        if row.row_id == new_row_id && row.resume_unconfirmed {
            row.resume_unconfirmed = false;
            row.withdrawn = true;
            row.last_error = Some(why.to_owned());
            old_id = row.resumes_row_id.clone();
            dirty.push(row.row_id.clone());
            break;
        }
    }
    let Some(old_id) = old_id else { return dirty };
    for entry in entries.iter_mut() {
        let Entry::Valid(old) = entry else { continue };
        if old.row_id == old_id && !old.withdrawn {
            old.last_error = Some(why.to_owned());
            dirty.push(old.row_id.clone());
        }
    }
    dirty
}

/// A row that reopened another and was withdrawn without being confirmed.
fn is_failed_reopen(row: &StoredRow) -> bool {
    row.resumes_row_id.is_some() && !row.resume_unconfirmed
}

fn needs_reopen_settlement(entries: &[Entry], now: u64) -> bool {
    entries.iter().any(|entry| match entry {
        Entry::Valid(row) if row.resume_unconfirmed => {
            row.withdrawn
                || row.end_state != SessionEndState::Running
                || now.saturating_sub(row.started_at) >= REOPEN_SURVIVAL_MS
        }
        _ => false,
    })
}

/// Settles every unconfirmed reopen as of `now`, lazily (there is no timer):
/// a running one alive for [`REOPEN_SURVIVAL_MS`] is confirmed, one someone
/// already withdrew is confirmed (a person finished with it), and one that is
/// no longer running (a reboot's `Lost`, a stray exit) failed. Returns the
/// `row_id`s that changed.
fn settle_reopens(entries: &mut [Entry], now: u64) -> Vec<String> {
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
    let mut dirty = Vec::new();
    for (id, withdrawn, running, started) in pending {
        if withdrawn || (running && now.saturating_sub(started) >= REOPEN_SURVIVAL_MS) {
            dirty.extend(confirm_reopen(entries, &id));
        } else if !running {
            dirty.extend(fail_reopen(
                entries,
                &id,
                "Reopen failed: the resumed session was no longer running when the app checked.",
            ));
        }
    }
    dirty
}

fn running_ids(entries: &[Entry]) -> HashSet<String> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Valid(row) if !row.withdrawn && row.end_state == SessionEndState::Running => {
                row.terminal_id.clone()
            }
            _ => None,
        })
        .collect()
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
        unverified: false,
        reason: Some("unreadable".to_owned()),
        last_error: Some(detail.to_owned()),
        title: None,
        parent_row_id: None,
    }
}

/// Resolve a row's effective working directory against the active checkout root
/// for its portable `repo_id` when the stored `cwd` no longer exists (e.g. after
/// a VM rebuild or checkout move), falling back to `row.cwd`.
fn resolve_effective_cwd(row: &StoredRow) -> String {
    if Path::new(&row.cwd).is_dir() {
        return row.cwd.clone();
    }
    if let Some(repo_id) = row.repo_id.as_deref() {
        for checkout in crate::repository_trust::approved_checkouts() {
            if crate::portable_repo_id::read_for_checkout(&checkout).as_deref() == Some(repo_id) {
                let rel = row.cwd_rel.as_deref().unwrap_or(".");
                if let Some(resolved) =
                    crate::portable_repo_id::resolve_relative_path(&checkout, rel, false)
                {
                    if let Some(text) = resolved.to_str() {
                        return text.to_owned();
                    }
                }
            }
        }
    }
    row.cwd.clone()
}

/// Rebind all persisted rows in a `terminal-sessions.v1.jsonl` file that match
/// `repo_id` (or `legacy_repo_root`) to `new_repo_root`, resolving repo-relative
/// `cwd_rel` and `start_dir_rel` against `new_repo_root`. Also backfills
/// `repo_id`, `cwd_rel`, and `start_dir_rel` for legacy rows.
pub(crate) fn rebind_jsonl_file_for_repo(
    jsonl_path: &Path,
    repo_id: &str,
    legacy_repo_root: Option<&str>,
    new_repo_root: &Path,
) -> Result<usize, String> {
    if !jsonl_path.is_file() {
        return Ok(0);
    }
    let raw = std::fs::read_to_string(jsonl_path)
        .map_err(|e| format!("cannot read {}: {e}", jsonl_path.display()))?;
    let new_root_str = new_repo_root
        .to_str()
        .ok_or_else(|| "destination repository path is not valid UTF-8".to_owned())?;
    let mut rebound = 0usize;
    let mut out_lines = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<StoredRow>(trimmed) {
            Ok(mut row) => {
                let matches_id = row.repo_id.as_deref() == Some(repo_id);
                let matches_legacy = legacy_repo_root
                    .is_some_and(|old| row.repo_path == old || row.cwd.starts_with(old));
                if matches_id || matches_legacy {
                    let cwd_rel = row.cwd_rel.clone().or_else(|| {
                        crate::portable_repo_id::repo_relative_path(
                            Path::new(&row.repo_path),
                            Path::new(&row.cwd),
                        )
                    });
                    let start_dir_rel = row.start_dir_rel.clone().or_else(|| {
                        row.start_dir.as_deref().and_then(|s| {
                            let p = Path::new(s);
                            if p.is_absolute() {
                                crate::portable_repo_id::repo_relative_path(
                                    Path::new(&row.repo_path),
                                    p,
                                )
                            } else {
                                Some(s.to_owned())
                            }
                        })
                    });
                    row.repo_id = Some(repo_id.to_owned());
                    row.repo_path = new_root_str.to_owned();
                    if let Some(ref rel) = cwd_rel {
                        if let Some(resolved) = crate::portable_repo_id::resolve_relative_path(
                            new_repo_root,
                            rel,
                            false,
                        ) {
                            if let Some(s) = resolved.to_str() {
                                row.cwd = s.to_owned();
                            }
                        }
                    } else {
                        row.cwd = new_root_str.to_owned();
                    }
                    row.cwd_rel = cwd_rel.or_else(|| Some(".".to_owned()));
                    if let Some(ref rel) = start_dir_rel {
                        if rel == "." {
                            row.start_dir = None;
                        } else {
                            row.start_dir = Some(rel.clone());
                        }
                    }
                    row.start_dir_rel = start_dir_rel;
                    rebound += 1;
                }
                let encoded = serde_json::to_string(&row)
                    .map_err(|e| format!("cannot encode rebound session row: {e}"))?;
                out_lines.push(encoded);
            }
            Err(_) => {
                out_lines.push(line.to_owned());
            }
        }
    }
    let mut payload = out_lines.join("\n");
    if !payload.is_empty() {
        payload.push('\n');
    }
    std::fs::write(jsonl_path, payload)
        .map_err(|e| format!("cannot write {}: {e}", jsonl_path.display()))?;
    Ok(rebound)
}

fn project_valid_row<F>(row: &StoredRow, mut evaluate: F) -> SessionLedgerOffer
where
    F: FnMut(&str, &str) -> conversation::ProviderResumability,
{
    let effective_cwd = resolve_effective_cwd(row);
    let status = match row.native_id.as_deref() {
        Some(sid) => evaluate(&row.launcher, sid),
        None => conversation::check_session_resumability_with(
            &row.launcher,
            None,
            Path::new(&effective_cwd),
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
        unverified: false,
        reason,
        last_error: row.last_error.clone(),
        title: row.title.clone(),
        parent_row_id: row.parent_row_id.clone(),
    }
}

/// The offer of a session left to another host for `reason`: a second copy would
/// resume the same conversation twice.
fn offer_elsewhere(offer: SessionLedgerOffer, reason: &str) -> SessionLedgerOffer {
    SessionLedgerOffer {
        unverified: offer.resumable && reason == UNVERIFIED_HOST_REASON,
        resumable: false,
        reason: Some(reason.to_owned()),
        ..offer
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
    let contents =
        fs::read(path).map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let mut entries = Vec::new();
    let mut seen_corrupt: HashSet<String> = HashSet::new();
    for (idx, raw) in contents.split(|byte| *byte == b'\n').enumerate() {
        let line = match std::str::from_utf8(raw) {
            Ok(line) => line,
            Err(error) => {
                let lossy = String::from_utf8_lossy(raw);
                let trimmed = lossy.trim();
                let row_id = unique_corrupt_id(idx, trimmed, &mut seen_corrupt);
                entries.push(Entry::Corrupt {
                    row_id,
                    raw_line: sanitize_raw_line(trimmed),
                    detail: format!("line {} is not valid UTF-8: {error}", idx + 1),
                });
                continue;
            }
        };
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
///
/// The inner error from `fs_entry::ensure_private_dir` is replaced with a
/// static-format diagnostic so numeric OS UIDs (`meta.uid()`) are never
/// propagated into `SessionLedger::open`'s warning log.
fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    check_not_symlink(dir)?;
    crate::fs_entry::ensure_private_dir(dir).map_err(|_| {
        format!(
            "session ledger directory {} is not a private directory owned by this user",
            dir.display()
        )
    })
}

const SESSION_LEDGER_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS session_ledger_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS session_ledger_rows (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    row_id TEXT NOT NULL UNIQUE,
    entry_kind TEXT NOT NULL,
    schema_v INTEGER NOT NULL DEFAULT 1,
    terminal_id TEXT,
    launcher TEXT,
    native_id TEXT,
    repo_path TEXT,
    start_dir TEXT,
    cwd TEXT,
    mode TEXT,
    started_at INTEGER,
    ended_at INTEGER,
    end_state TEXT,
    signal TEXT,
    exit_code INTEGER,
    last_error TEXT,
    title TEXT,
    title_pinned INTEGER NOT NULL DEFAULT 0,
    withdrawn INTEGER NOT NULL DEFAULT 0,
    closed_by TEXT,
    protected INTEGER NOT NULL DEFAULT 0,
    resume_unconfirmed INTEGER NOT NULL DEFAULT 0,
    resumes_row_id TEXT,
    parent_row_id TEXT,
    repo_id TEXT,
    start_dir_rel TEXT,
    cwd_rel TEXT,
    raw_line TEXT,
    detail TEXT
);

CREATE INDEX IF NOT EXISTS idx_session_ledger_terminal_id
    ON session_ledger_rows (terminal_id);
";

const UPSERT_ROW_SQL: &str = "
INSERT INTO session_ledger_rows (
    row_id, entry_kind, schema_v, terminal_id, launcher, native_id,
    repo_path, start_dir, cwd, mode, started_at, ended_at, end_state,
    signal, exit_code, last_error, title, title_pinned, withdrawn,
    closed_by, protected, resume_unconfirmed, resumes_row_id, parent_row_id,
    repo_id, start_dir_rel, cwd_rel, raw_line, detail
) VALUES (
    ?1, ?2, ?3, ?4, ?5, ?6,
    ?7, ?8, ?9, ?10, ?11, ?12, ?13,
    ?14, ?15, ?16, ?17, ?18, ?19,
    ?20, ?21, ?22, ?23, ?24,
    ?25, ?26, ?27, ?28, ?29
)
ON CONFLICT(row_id) DO UPDATE SET
    entry_kind = excluded.entry_kind,
    schema_v = excluded.schema_v,
    terminal_id = excluded.terminal_id,
    launcher = excluded.launcher,
    native_id = excluded.native_id,
    repo_path = excluded.repo_path,
    start_dir = excluded.start_dir,
    cwd = excluded.cwd,
    mode = excluded.mode,
    started_at = excluded.started_at,
    ended_at = excluded.ended_at,
    end_state = excluded.end_state,
    signal = excluded.signal,
    exit_code = excluded.exit_code,
    last_error = excluded.last_error,
    title = excluded.title,
    title_pinned = excluded.title_pinned,
    withdrawn = excluded.withdrawn,
    closed_by = excluded.closed_by,
    protected = excluded.protected,
    resume_unconfirmed = excluded.resume_unconfirmed,
    resumes_row_id = excluded.resumes_row_id,
    parent_row_id = excluded.parent_row_id,
    repo_id = excluded.repo_id,
    start_dir_rel = excluded.start_dir_rel,
    cwd_rel = excluded.cwd_rel,
    raw_line = excluded.raw_line,
    detail = excluded.detail
";

struct LoadedSqliteStore {
    conn: Connection,
    entries: Vec<Entry>,
    imported_legacy: bool,
    repaired_during_import: usize,
    /// Why the JSONL ledger could not be imported, if it could not.
    import_error: Option<String>,
}

fn resolve_db_and_legacy_paths(requested: &Path) -> (PathBuf, Option<PathBuf>) {
    match requested.extension().and_then(|e| e.to_str()) {
        Some("jsonl") => (
            requested.with_extension("sqlite"),
            Some(requested.to_path_buf()),
        ),
        Some("sqlite") | Some("db") => (
            requested.to_path_buf(),
            Some(requested.with_extension("jsonl")),
        ),
        _ => (requested.to_path_buf(), None),
    }
}

fn check_sqlite_file_safety(db_path: &Path) -> Result<(), String> {
    let Some(parent) = db_path.parent() else {
        return Err("session ledger path has no parent directory".into());
    };
    ensure_private_dir(parent)?;
    for candidate in [
        db_path.to_path_buf(),
        sqlite_sidecar_path(db_path, "-wal"),
        sqlite_sidecar_path(db_path, "-shm"),
    ] {
        match fs::symlink_metadata(&candidate) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "refusing symlinked session ledger file {}",
                        candidate.display()
                    ));
                }
                if !meta.is_file() {
                    return Err(format!(
                        "session ledger path {} is not a regular file",
                        candidate.display()
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!("could not stat {}: {error}", candidate.display()));
            }
        }
    }
    Ok(())
}

fn sqlite_sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

#[cfg(unix)]
fn ensure_private_sqlite_files(db_path: &Path) -> Result<(), String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if !db_path.exists() {
        let file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(db_path)
            .map_err(|e| format!("cannot create {}: {e}", db_path.display()))?;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
    } else {
        let _ = fs::set_permissions(db_path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_private_sqlite_files(_db_path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(unix)]
fn tighten_sqlite_sidecar_permissions(db_path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    for candidate in [
        db_path.to_path_buf(),
        sqlite_sidecar_path(db_path, "-wal"),
        sqlite_sidecar_path(db_path, "-shm"),
    ] {
        if candidate.is_file() {
            let _ = fs::set_permissions(&candidate, fs::Permissions::from_mode(0o600));
        }
    }
}

#[cfg(not(unix))]
fn tighten_sqlite_sidecar_permissions(_db_path: &Path) {}

fn configure_sqlite_wal(conn: &Connection) -> Result<(), String> {
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| format!("cannot set sqlite busy_timeout: {e}"))?;
    crate::engine::sqlite_wal::enter_wal(conn, crate::engine::sqlite_wal::LEDGER_WAL_PATIENCE)
        .map_err(|e| format!("cannot enable sqlite WAL mode: {e}"))?;
    conn.execute_batch(
        "PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;",
    )
    .map_err(|e| format!("cannot configure sqlite pragmas: {e}"))?;
    Ok(())
}

fn end_state_to_str(state: SessionEndState) -> &'static str {
    match state {
        SessionEndState::Running => "running",
        SessionEndState::ExitedClean => "exited_clean",
        SessionEndState::ExitedSignal => "exited_signal",
        SessionEndState::AppQuit => "app_quit",
        SessionEndState::Lost => "lost",
        SessionEndState::Unreadable => "unreadable",
    }
}

fn str_to_end_state(raw: &str) -> Option<SessionEndState> {
    match raw {
        "running" => Some(SessionEndState::Running),
        "exited_clean" => Some(SessionEndState::ExitedClean),
        "exited_signal" => Some(SessionEndState::ExitedSignal),
        "app_quit" => Some(SessionEndState::AppQuit),
        "lost" => Some(SessionEndState::Lost),
        "unreadable" => Some(SessionEndState::Unreadable),
        _ => None,
    }
}

fn kill_origin_to_str(origin: KillOrigin) -> Option<String> {
    serde_json::to_string(&origin)
        .ok()
        .map(|s| s.trim_matches('"').to_owned())
}

fn str_to_kill_origin(raw: &str) -> Option<KillOrigin> {
    serde_json::from_str::<KillOrigin>(&format!("\"{raw}\"")).ok()
}

fn upsert_entry_stmt(stmt: &mut rusqlite::Statement<'_>, entry: &Entry) -> Result<(), String> {
    match entry {
        Entry::Valid(row) => {
            let closed_by = row.closed_by.and_then(kill_origin_to_str);
            stmt.execute(params![
                row.row_id,
                "valid",
                i64::from(row.v),
                row.terminal_id,
                row.launcher,
                row.native_id,
                row.repo_path,
                row.start_dir,
                row.cwd,
                row.mode,
                row.started_at as i64,
                row.ended_at.map(|v| v as i64),
                end_state_to_str(row.end_state),
                row.signal,
                row.exit_code,
                row.last_error,
                row.title,
                i64::from(row.title_pinned),
                i64::from(row.withdrawn),
                closed_by,
                i64::from(row.protected),
                i64::from(row.resume_unconfirmed),
                row.resumes_row_id,
                row.parent_row_id,
                row.repo_id,
                row.start_dir_rel,
                row.cwd_rel,
                Option::<&str>::None,
                Option::<&str>::None,
            ])
            .map_err(|e| format!("sqlite upsert valid row {}: {e}", row.row_id))?;
        }
        Entry::Corrupt {
            row_id,
            raw_line,
            detail,
        } => {
            stmt.execute(params![
                row_id,
                "corrupt",
                0i64,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<i64>::None,
                Option::<i64>::None,
                "unreadable",
                Option::<&str>::None,
                Option::<i32>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                0i64,
                0i64,
                Option::<&str>::None,
                0i64,
                0i64,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                raw_line,
                detail,
            ])
            .map_err(|e| format!("sqlite upsert corrupt row {row_id}: {e}"))?;
        }
        Entry::UnsupportedVersion {
            row_id,
            version,
            raw_line,
            detail,
        } => {
            stmt.execute(params![
                row_id,
                "unsupported_version",
                i64::from(*version),
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<i64>::None,
                Option::<i64>::None,
                "unreadable",
                Option::<&str>::None,
                Option::<i32>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                0i64,
                0i64,
                Option::<&str>::None,
                0i64,
                0i64,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                Option::<&str>::None,
                raw_line,
                detail,
            ])
            .map_err(|e| format!("sqlite upsert unsupported row {row_id}: {e}"))?;
        }
    }
    Ok(())
}

fn decode_sqlite_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    let row_id: String = r.get(0)?;
    let entry_kind: String = r.get(1)?;
    let schema_v: i64 = r.get(2)?;
    match entry_kind.as_str() {
        "valid" => {
            let end_state_raw: String = r.get(12)?;
            let end_state = str_to_end_state(&end_state_raw).unwrap_or(SessionEndState::Lost);
            let closed_by_raw: Option<String> = r.get(19)?;
            let closed_by = closed_by_raw.as_deref().and_then(str_to_kill_origin);
            let started_at: i64 = r.get::<_, Option<i64>>(10)?.unwrap_or(0);
            let ended_at: Option<i64> = r.get(11)?;
            Ok(Entry::Valid(Box::new(StoredRow {
                v: u32::try_from(schema_v).unwrap_or(LEDGER_SCHEMA_VERSION),
                row_id,
                terminal_id: r.get(3)?,
                launcher: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                native_id: r.get(5)?,
                repo_path: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                start_dir: r.get(7)?,
                cwd: r.get::<_, Option<String>>(8)?.unwrap_or_default(),
                mode: r.get(9)?,
                started_at: u64::try_from(started_at).unwrap_or(0),
                ended_at: ended_at.and_then(|v| u64::try_from(v).ok()),
                end_state,
                signal: r.get(13)?,
                exit_code: r.get(14)?,
                last_error: r.get(15)?,
                title: r.get(16)?,
                title_pinned: r.get::<_, i64>(17)? != 0,
                withdrawn: r.get::<_, i64>(18)? != 0,
                closed_by,
                protected: r.get::<_, i64>(20)? != 0,
                resume_unconfirmed: r.get::<_, i64>(21)? != 0,
                resumes_row_id: r.get(22)?,
                parent_row_id: r.get(23)?,
                repo_id: r.get(24)?,
                start_dir_rel: r.get(25)?,
                cwd_rel: r.get(26)?,
            })))
        }
        "unsupported_version" => Ok(Entry::UnsupportedVersion {
            row_id,
            version: u32::try_from(schema_v).unwrap_or(u32::MAX),
            raw_line: r.get::<_, Option<String>>(27)?.unwrap_or_default(),
            detail: r.get::<_, Option<String>>(28)?.unwrap_or_default(),
        }),
        _ => Ok(Entry::Corrupt {
            row_id,
            raw_line: r.get::<_, Option<String>>(27)?.unwrap_or_default(),
            detail: r.get::<_, Option<String>>(28)?.unwrap_or_default(),
        }),
    }
}

/// Every saved row, oldest first. A row that cannot be decoded is listed as
/// unreadable; it does not keep the others from being read.
fn load_sqlite_entries(conn: &Connection) -> Result<Vec<Entry>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT
                row_id, entry_kind, schema_v, terminal_id, launcher, native_id,
                repo_path, start_dir, cwd, mode, started_at, ended_at, end_state,
                signal, exit_code, last_error, title, title_pinned, withdrawn,
                closed_by, protected, resume_unconfirmed, resumes_row_id, parent_row_id,
                repo_id, start_dir_rel, cwd_rel, raw_line, detail, seq
             FROM session_ledger_rows
             ORDER BY seq ASC",
        )
        .map_err(|e| format!("cannot prepare session ledger query: {e}"))?;
    let rows = stmt
        .query_map([], |r| {
            Ok(decode_sqlite_row(r).unwrap_or_else(|error| {
                let seq: i64 = r.get(29).unwrap_or_default();
                Entry::Corrupt {
                    row_id: r.get(0).unwrap_or_else(|_| format!("unreadable-row-{seq}")),
                    raw_line: String::new(),
                    detail: format!("saved session row {seq} could not be read: {error}"),
                }
            }))
        })
        .map_err(|e| format!("cannot query session ledger rows: {e}"))?;
    let mut entries = Vec::new();
    for item in rows {
        entries.push(item.map_err(|e| format!("cannot read session ledger row: {e}"))?);
    }
    Ok(entries)
}

/// Imports the JSONL ledger in one transaction and returns how many rows were
/// repaired. Its rows go before any the database has: an earlier launch may have
/// saved sessions while the import failed, and the newest row speaks for a
/// conversation.
fn import_legacy_jsonl(
    conn: &mut Connection,
    legacy_path: &Path,
    archive: Option<&RotatingJsonl>,
) -> Result<usize, String> {
    let (mut entries, evicted) = load_entries(legacy_path)?;
    let repaired = repair_unobserved_entries(&mut entries).len();
    let unreadable = entries
        .iter()
        .chain(&evicted)
        .filter(|entry| matches!(entry, Entry::Corrupt { .. }))
        .count();
    if unreadable > 0 {
        log::warn!(
            target: "terminal",
            "{unreadable} unreadable line(s) of {} were skipped; the file is left as it is",
            legacy_path.display()
        );
    }

    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| format!("cannot begin legacy import transaction: {e}"))?;
    let last_saved: Option<i64> = tx
        .query_row("SELECT MAX(seq) FROM session_ledger_rows", [], |row| {
            row.get(0)
        })
        .map_err(|e| format!("cannot query session ledger rows: {e}"))?;
    {
        let mut stmt = tx
            .prepare_cached(UPSERT_ROW_SQL)
            .map_err(|e| format!("cannot prepare import upsert: {e}"))?;
        for entry in &entries {
            upsert_entry_stmt(&mut stmt, entry)?;
        }
    }
    if let Some(last_saved) = last_saved {
        tx.execute(
            "UPDATE session_ledger_rows
             SET seq = seq + (SELECT MAX(seq) FROM session_ledger_rows)
             WHERE seq <= ?1",
            [last_saved],
        )
        .map_err(|e| format!("cannot reorder session ledger rows: {e}"))?;
    }
    tx.execute(
        "INSERT INTO session_ledger_meta (key, value) VALUES (?1, '1')
         ON CONFLICT(key) DO UPDATE SET value = '1'",
        [META_LEGACY_JSONL_IMPORTED],
    )
    .map_err(|e| format!("cannot record legacy import marker: {e}"))?;
    tx.commit()
        .map_err(|e| format!("cannot commit legacy import transaction: {e}"))?;
    archive_evicted(archive, &evicted);
    Ok(repaired)
}

fn open_or_init_sqlite_store(
    db_path: &Path,
    legacy_jsonl_path: Option<&Path>,
    archive: Option<&RotatingJsonl>,
) -> Result<LoadedSqliteStore, String> {
    check_sqlite_file_safety(db_path)?;
    ensure_private_sqlite_files(db_path)?;

    let mut conn = Connection::open(db_path).map_err(|e| {
        format!(
            "cannot open sqlite session ledger {}: {e}",
            db_path.display()
        )
    })?;
    configure_sqlite_wal(&conn)?;
    tighten_sqlite_sidecar_permissions(db_path);

    let user_version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| format!("cannot read sqlite user_version: {e}"))?;
    if user_version == 0 {
        conn.execute_batch(SESSION_LEDGER_SCHEMA_SQL)
            .map_err(|e| format!("cannot initialize session ledger schema: {e}"))?;
        conn.pragma_update(None, "user_version", SESSION_LEDGER_SQLITE_VERSION)
            .map_err(|e| format!("cannot set sqlite user_version: {e}"))?;
    } else if user_version != SESSION_LEDGER_SQLITE_VERSION {
        return Err(format!(
            "unsupported session ledger sqlite schema version {user_version} (expected {SESSION_LEDGER_SQLITE_VERSION})"
        ));
    } else {
        // Ensure tables/indexes exist even if an older file bumped user_version.
        conn.execute_batch(SESSION_LEDGER_SCHEMA_SQL)
            .map_err(|e| format!("cannot verify session ledger schema: {e}"))?;
    }

    let already_imported: bool = conn
        .query_row(
            "SELECT value FROM session_ledger_meta WHERE key = ?1",
            [META_LEGACY_JSONL_IMPORTED],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| format!("cannot query session_ledger_meta: {e}"))?
        .is_some_and(|v| v == "1");

    let mut imported_legacy = false;
    let mut repaired_during_import = 0usize;
    let mut import_error = None;

    if !already_imported {
        if let Some(legacy_path) = legacy_jsonl_path {
            if fs::symlink_metadata(legacy_path).is_ok() {
                match import_legacy_jsonl(&mut conn, legacy_path, archive) {
                    Ok(repaired) => {
                        repaired_during_import = repaired;
                        imported_legacy = true;
                    }
                    // This run's sessions are still saved, and the import is
                    // tried again at the next launch.
                    Err(error) => {
                        log::warn!(
                            target: "terminal",
                            "the earlier session list {} was not imported and is left as it is: {error}",
                            legacy_path.display()
                        );
                        import_error = Some(error);
                    }
                }
                tighten_sqlite_sidecar_permissions(db_path);
            }
        }
    }

    let entries = load_sqlite_entries(&conn)?;
    Ok(LoadedSqliteStore {
        conn,
        entries,
        imported_legacy,
        repaired_during_import,
        import_error,
    })
}

/// Writes every queued row and the extra ones in one transaction. `false` when
/// the write failed, in which case all of them are queued again.
fn flush_dirty_to_sqlite(
    db: &Mutex<Connection>,
    state: &RwLock<LedgerState>,
    pending_flush: &(Mutex<PendingFlush>, Condvar),
    extra_upserts: impl IntoIterator<Item = String>,
    extra_deletes: impl IntoIterator<Item = String>,
    path_for_log: Option<&Path>,
) -> bool {
    // Lock order: `db` -> `pending_flush` (brief) -> `state.read()` (brief) -> SQLite I/O.
    // Neither `state` nor `pending_flush` is ever held across SQLite disk I/O.
    let mut conn = db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (mut upsert_ids, mut delete_ids) = {
        let mut pending = pending_flush
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.take()
    };
    for id in extra_upserts {
        delete_ids.remove(&id);
        upsert_ids.insert(id);
    }
    for id in extra_deletes {
        upsert_ids.remove(&id);
        delete_ids.insert(id);
    }
    if upsert_ids.is_empty() && delete_ids.is_empty() {
        return true;
    }

    // Snapshot the latest in-memory version of only the dirty rows so a
    // deferred flush can never overwrite a newer synchronous mutation.
    let mut to_upsert: Vec<Entry> = Vec::with_capacity(upsert_ids.len());
    {
        let guard = state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut found_ids: HashSet<String> = HashSet::with_capacity(upsert_ids.len());
        for entry in &guard.entries {
            let id = entry_row_id(entry);
            if upsert_ids.contains(id) {
                to_upsert.push(entry.clone());
                found_ids.insert(id.to_owned());
            }
        }
        // Any dirty id that was subsequently evicted/removed becomes a delete.
        for id in &upsert_ids {
            if !found_ids.contains(id) {
                delete_ids.insert(id.clone());
            }
        }
    }

    let result: Result<(), String> = (|| {
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| format!("cannot begin sqlite transaction: {e}"))?;
        if !to_upsert.is_empty() {
            let mut stmt = tx
                .prepare_cached(UPSERT_ROW_SQL)
                .map_err(|e| format!("cannot prepare row upsert: {e}"))?;
            for entry in &to_upsert {
                upsert_entry_stmt(&mut stmt, entry)?;
            }
        }
        if !delete_ids.is_empty() {
            let mut stmt = tx
                .prepare_cached("DELETE FROM session_ledger_rows WHERE row_id = ?1")
                .map_err(|e| format!("cannot prepare row delete: {e}"))?;
            for id in &delete_ids {
                stmt.execute([id])
                    .map_err(|e| format!("cannot delete row {id}: {e}"))?;
            }
        }
        tx.commit()
            .map_err(|e| format!("cannot commit sqlite transaction: {e}"))?;
        Ok(())
    })();

    if let Err(error) = result {
        log::warn!(
            target: "terminal",
            "could not persist session ledger to {}: {error}",
            path_for_log
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<unknown>".to_owned())
        );
        // Nothing was written: the rows stay queued for the next write.
        pending_flush
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .requeue(upsert_ids, delete_ids);
        return false;
    }
    if let Some(path) = path_for_log {
        tighten_sqlite_sidecar_permissions(path);
    }
    true
}

/// Opens a staged ledger database. It may come from someone else's archive, so
/// nothing its schema names may run with this connection's rights.
fn open_staged_ledger(db_path: &Path) -> Result<Connection, String> {
    let conn =
        Connection::open(db_path).map_err(|e| format!("cannot open {}: {e}", db_path.display()))?;
    conn.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
        .and_then(|_| {
            conn.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA cell_size_check = ON;")
        })
        .map_err(|e| format!("cannot configure {}: {e}", db_path.display()))?;
    Ok(conn)
}

/// Builds the SQLite ledger an archived `terminal-sessions.v1.jsonl` stands for
/// at `db_path`, which must not exist yet. A profile that already has a SQLite
/// ledger never reads a JSONL file again, so installing the file would restore
/// nothing.
pub(crate) fn convert_jsonl_to_sqlite(jsonl_path: &Path, db_path: &Path) -> Result<(), String> {
    let store = open_or_init_sqlite_store(db_path, Some(jsonl_path), None)?;
    if let Some(error) = store.import_error {
        return Err(error);
    }
    // One file is installed, so nothing may be left in the write-ahead log. Out
    // of WAL mode, like every other installed store, a mere read of it leaves no
    // `-wal` and `-shm` beside it either; the app turns WAL on when it opens it.
    let mode: String = store
        .conn
        .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
        .map_err(|e| format!("cannot checkpoint {}: {e}", db_path.display()))?;
    if mode != "delete" {
        return Err(format!(
            "cannot checkpoint {}: it is in use",
            db_path.display()
        ));
    }
    Ok(())
}

/// Validates a staged SQLite session ledger file's schema version and row
/// versions (`workspace/migrate.rs` export/import).
pub(crate) fn validate_sqlite_session_ledger(db_path: &Path) -> Result<i64, String> {
    let conn = open_staged_ledger(db_path)?;
    let user_version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| format!("cannot read user_version of {}: {e}", db_path.display()))?;
    if user_version != SESSION_LEDGER_SQLITE_VERSION {
        return Err(format!(
            "unsupported terminal-sessions.v1.sqlite schema version {user_version} (expected {SESSION_LEDGER_SQLITE_VERSION})"
        ));
    }
    let bad_row_version: Option<i64> = conn
        .query_row(
            "SELECT schema_v FROM session_ledger_rows WHERE entry_kind = 'valid' AND schema_v != ?1 LIMIT 1",
            [i64::from(LEDGER_SCHEMA_VERSION)],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| format!("cannot validate rows in {}: {e}", db_path.display()))?;
    if let Some(ver) = bad_row_version {
        return Err(format!(
            "unsupported terminal-sessions.v1.sqlite row schema version {ver} (expected {LEDGER_SCHEMA_VERSION})"
        ));
    }
    Ok(user_version)
}

/// Rebind all persisted valid rows in a `terminal-sessions.v1.sqlite` database
/// that match `repo_id` (or `legacy_repo_root`) to `new_repo_root`, resolving
/// repo-relative `cwd_rel` and `start_dir_rel` against `new_repo_root`.
pub(crate) fn rebind_sqlite_file_for_repo(
    db_path: &Path,
    repo_id: &str,
    legacy_repo_root: Option<&str>,
    new_repo_root: &Path,
) -> Result<usize, String> {
    if !db_path.is_file() {
        return Ok(0);
    }
    let new_root_str = new_repo_root
        .to_str()
        .ok_or_else(|| "destination repository path is not valid UTF-8".to_owned())?;
    let mut conn = open_staged_ledger(db_path)?;
    let entries = load_sqlite_entries(&conn)?;
    let mut updated_entries: Vec<Entry> = Vec::new();
    for entry in entries {
        let Entry::Valid(mut row) = entry else {
            continue;
        };
        let matches_id = row.repo_id.as_deref() == Some(repo_id);
        let matches_legacy =
            legacy_repo_root.is_some_and(|old| row.repo_path == old || row.cwd.starts_with(old));
        if !(matches_id || matches_legacy) {
            continue;
        }
        let cwd_rel = row.cwd_rel.clone().or_else(|| {
            crate::portable_repo_id::repo_relative_path(
                Path::new(&row.repo_path),
                Path::new(&row.cwd),
            )
        });
        let start_dir_rel = row.start_dir_rel.clone().or_else(|| {
            row.start_dir.as_deref().and_then(|s| {
                let p = Path::new(s);
                if p.is_absolute() {
                    crate::portable_repo_id::repo_relative_path(Path::new(&row.repo_path), p)
                } else {
                    Some(s.to_owned())
                }
            })
        });
        row.repo_id = Some(repo_id.to_owned());
        row.repo_path = new_root_str.to_owned();
        if let Some(ref rel) = cwd_rel {
            if let Some(resolved) =
                crate::portable_repo_id::resolve_relative_path(new_repo_root, rel, false)
            {
                if let Some(s) = resolved.to_str() {
                    row.cwd = s.to_owned();
                }
            }
        } else {
            row.cwd = new_root_str.to_owned();
        }
        row.cwd_rel = cwd_rel.or_else(|| Some(".".to_owned()));
        if let Some(ref rel) = start_dir_rel {
            if rel == "." {
                row.start_dir = None;
            } else {
                row.start_dir = Some(rel.clone());
            }
        }
        row.start_dir_rel = start_dir_rel;
        updated_entries.push(Entry::Valid(row));
    }
    let rebound = updated_entries.len();
    if rebound > 0 {
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| format!("cannot begin sqlite rebind transaction: {e}"))?;
        {
            let mut stmt = tx
                .prepare_cached(UPSERT_ROW_SQL)
                .map_err(|e| format!("cannot prepare sqlite rebind upsert: {e}"))?;
            for entry in &updated_entries {
                upsert_entry_stmt(&mut stmt, entry)?;
            }
        }
        tx.commit()
            .map_err(|e| format!("cannot commit sqlite rebind transaction: {e}"))?;
    }
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    Ok(rebound)
}

/// Rewrites `repo_path`, `start_dir`, and `cwd` path prefixes from `old_root`
/// to `new_root` in a staged `terminal-sessions.v1.sqlite` database
/// (`workspace/migrate.rs` rebind).
pub(crate) fn rebind_sqlite_prefixes(
    db_path: &Path,
    old_root: &Path,
    new_root: &Path,
) -> Result<usize, String> {
    validate_sqlite_session_ledger(db_path)?;
    let mut conn = open_staged_ledger(db_path)?;
    let entries = load_sqlite_entries(&conn)?;
    let mut updated_entries: Vec<Entry> = Vec::new();
    for entry in entries {
        let Entry::Valid(mut row) = entry else {
            continue;
        };
        let mut changed = false;
        if let Some(rewritten) =
            rewrite_path_prefix_for_rebind(Path::new(&row.repo_path), old_root, new_root)
        {
            let new_str = rewritten
                .to_str()
                .ok_or_else(|| "rebound repo_path is not valid UTF-8".to_owned())?
                .to_owned();
            if new_str != row.repo_path {
                row.repo_path = new_str;
                changed = true;
            }
        }
        if let Some(ref current_start) = row.start_dir {
            if let Some(rewritten) =
                rewrite_path_prefix_for_rebind(Path::new(current_start), old_root, new_root)
            {
                let new_str = rewritten
                    .to_str()
                    .ok_or_else(|| "rebound start_dir is not valid UTF-8".to_owned())?
                    .to_owned();
                if new_str != *current_start {
                    row.start_dir = Some(new_str);
                    changed = true;
                }
            }
        }
        if let Some(rewritten) =
            rewrite_path_prefix_for_rebind(Path::new(&row.cwd), old_root, new_root)
        {
            let new_str = rewritten
                .to_str()
                .ok_or_else(|| "rebound cwd is not valid UTF-8".to_owned())?
                .to_owned();
            if new_str != row.cwd {
                row.cwd = new_str;
                changed = true;
            }
        }
        if changed {
            updated_entries.push(Entry::Valid(row));
        }
    }
    let updated = updated_entries.len();
    if updated > 0 {
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| format!("cannot begin sqlite prefix rebind transaction: {e}"))?;
        {
            let mut stmt = tx
                .prepare_cached(UPSERT_ROW_SQL)
                .map_err(|e| format!("cannot prepare sqlite prefix rebind upsert: {e}"))?;
            for entry in &updated_entries {
                upsert_entry_stmt(&mut stmt, entry)?;
            }
        }
        tx.commit()
            .map_err(|e| format!("cannot commit sqlite prefix rebind transaction: {e}"))?;
    }
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    Ok(updated)
}

/// `row` with the paths of a moved worktree at its new place. The relative ones
/// are taken again from the new paths, and a repository that kept its own place
/// keeps it here.
fn carry_row(row: &mut StoredRow, moved: &crate::engine::worktree_move::Relocated) -> bool {
    let mut changed = moved.carry(&mut row.repo_path);
    changed |= moved.carry(&mut row.cwd);
    if let Some(start) = &mut row.start_dir {
        changed |= moved.carry(start);
    }
    if changed {
        let root = PathBuf::from(&row.repo_path);
        let relative =
            |path: &str| crate::portable_repo_id::repo_relative_path(&root, Path::new(path));
        if row.cwd_rel.is_some() {
            row.cwd_rel = relative(&row.cwd);
        }
        if row.start_dir_rel.is_some() {
            if let Some(start) = row
                .start_dir
                .as_deref()
                .filter(|s| Path::new(s).is_absolute())
            {
                row.start_dir_rel = relative(start);
            }
        }
    }
    changed
}

fn rewrite_path_prefix_for_rebind(
    path: &Path,
    old_root: &Path,
    new_root: &Path,
) -> Option<PathBuf> {
    if path == old_root {
        return Some(new_root.to_path_buf());
    }
    if let Ok(rel) = path.strip_prefix(old_root) {
        return Some(new_root.join(rel));
    }
    None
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
        let relaunched = SessionLedger::open(&ledger_path);
        assert_eq!(relaunched.reconcile_startup(&HashSet::new()), 0);
        assert_eq!(
            relaunched.view_with(|_, _| Transcript::Found).offers.len(),
            1
        );
    }

    /// A closed tab opens where its worktree is now, also after a restart.
    #[test]
    fn the_tabs_of_a_moved_worktree_follow_it() {
        let dir = tempfile::tempdir().unwrap();
        let ledger_path = dir.path().join(SESSION_LEDGER_FILE);
        let base = crate::engine::process::canonicalize_plain(dir.path()).unwrap();
        let (from, near, to) = (base.join("wt"), base.join("wt-2"), base.join("moved"));
        fs::create_dir_all(from.join("src")).unwrap();
        fs::create_dir_all(&near).unwrap();
        let ledger = SessionLedger::open(&ledger_path);
        let mut inside = spawn_spec("term-1-0", "claude", Some(UUID_1), &from, None);
        inside.cwd = from.join("src").to_str().unwrap().to_owned();
        inside.start_dir = Some(inside.cwd.clone());
        let row = ledger.record_spawn(inside);
        let other = ledger.record_spawn(spawn_spec("term-1-1", "claude", None, &near, None));
        assert!(ledger.mark_parked("term-1-0") && ledger.mark_parked("term-1-1"));

        fs::rename(&from, &to).unwrap();
        ledger.follow_moved_worktree(&crate::engine::worktree_move::Relocated::new(
            from.to_str().unwrap(),
            to.to_str().unwrap(),
        ));
        drop(ledger);
        let relaunched = SessionLedger::open(&ledger_path);
        let offer = relaunched.check_reopen(&row).expect("the row").offer;
        assert_eq!(Path::new(&offer.repo_path), to);
        assert_eq!(Path::new(&offer.cwd), to.join("src"));
        let offer = relaunched.check_reopen(&other).expect("the row").offer;
        assert_eq!(Path::new(&offer.repo_path), near);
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

        // Exceeding MAX_LEDGER_ROWS evicts finished rows so stored row count stays at MAX_LEDGER_ROWS.
        for i in 0..(MAX_LEDGER_ROWS + 15) {
            let id = format!("term-bound-{i}");
            reloaded.record_spawn(spawn_spec(&id, "claude", Some(UUID_1), &repo, None));
            exit_facts(&reloaded, &id, false, Some(0), None, None, true);
        }
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        let conn = Connection::open(&db_path).unwrap();
        let row_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM session_ledger_rows", [], |r| r.get(0))
            .unwrap();
        assert_eq!(row_count as usize, MAX_LEDGER_ROWS);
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
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        let conn = Connection::open(&db_path).unwrap();
        let row_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM session_ledger_rows", [], |r| r.get(0))
            .unwrap();
        assert_eq!(row_count as usize, MAX_LEDGER_ROWS);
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
        let reopened = SessionLedger::open(&ledger_path);
        assert!(
            reopened.is_protected("term-old"),
            "protection survives a reload"
        );
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        let conn = Connection::open(&db_path).unwrap();
        let closed_by: Option<String> = conn
            .query_row(
                "SELECT closed_by FROM session_ledger_rows WHERE row_id = 'row-old'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(closed_by.as_deref(), Some("batch_close"));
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
                repo_id: None,
                start_dir_rel: None,
                cwd_rel: None,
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

        // Importing through SessionLedger::open preserves the v2 raw_line verbatim in SQLite.
        let ledger = SessionLedger::open(&path);
        drop(ledger);
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        let conn = Connection::open(&db_path).unwrap();
        let persisted_raw: String = conn
            .query_row(
                "SELECT raw_line FROM session_ledger_rows WHERE entry_kind = 'unsupported_version'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(persisted_raw, future_line);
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
            repo_id: None,
            start_dir_rel: None,
            cwd_rel: None,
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
        let ledger = SessionLedger::open(&path);
        drop(ledger);
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        let conn = Connection::open(&db_path).unwrap();
        let line: String = conn
            .query_row(
                "SELECT raw_line FROM session_ledger_rows WHERE entry_kind = 'unsupported_version'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(line, future_line);
        let reparsed: serde_json::Value =
            serde_json::from_str(&line).expect("preserved v2 row must remain valid JSON");
        assert_eq!(reparsed["v"], 2);
        assert_eq!(reparsed["payload"], padding);
    }

    #[test]
    fn sqlite_wal_mode_permissions_and_symlink_safety() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        let ledger = SessionLedger::open(&db_path);
        ledger.record_spawn(spawn_spec(
            "term-wal",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));

        let conn = Connection::open(&db_path).unwrap();
        let journal_mode: String = conn
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(journal_mode.to_lowercase(), "wal");

        let index_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_session_ledger_terminal_id'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(index_exists, 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "sqlite db must have 0o600 permissions");

            // Symlinked DB file must be refused by check_sqlite_file_safety.
            let target = dir.path().join("real.sqlite");
            fs::write(&target, b"").unwrap();
            let symlink_db = dir.path().join("link.sqlite");
            std::os::unix::fs::symlink(&target, &symlink_db).unwrap();
            assert!(check_sqlite_file_safety(&symlink_db).is_err());

            // Symlinked -wal sidecar must be refused.
            let safe_db = dir.path().join("safe.sqlite");
            let wal_link = sqlite_sidecar_path(&safe_db, "-wal");
            std::os::unix::fs::symlink(&target, &wal_link).unwrap();
            assert!(check_sqlite_file_safety(&safe_db).is_err());
        }
    }

    #[test]
    fn a_lost_codex_tab_is_offered_only_with_the_thread_codex_named_and_saved() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SessionLedger::open(dir.path().join(SESSION_LEDGER_DB_FILE));
        let root = dir.path().join("sessions");
        let day = root.join("2026").join("04").join("12");
        fs::create_dir_all(&day).unwrap();
        // Both tabs ran here, and both threads are saved; only one was named.
        for uuid in [UUID_1, UUID_2] {
            fs::write(
                day.join(format!("rollout-2026-04-12T10-00-00-{uuid}.jsonl")),
                "{}\n",
            )
            .unwrap();
        }
        let named = ledger.record_spawn(spawn_spec("term-1", "codex", None, dir.path(), None));
        let unnamed = ledger.record_spawn(spawn_spec("term-2", "codex", None, dir.path(), None));
        assert!(ledger.bind_native_id("term-1", "codex", UUID_1));
        ledger.reconcile_startup(&HashSet::new());

        let view_at = |root: &Path| {
            ledger.view_with(|provider, sid| {
                probe_with_dirs(
                    &conversation::ClaudeConfigDirs::default(),
                    &[],
                    Some(root),
                    provider,
                    sid,
                )
            })
        };
        let view = view_at(&root);
        assert_eq!(view.reopenable_count, 1);
        let offer = |id: &str| view.offers.iter().find(|o| o.row_id == id).unwrap();
        assert!(offer(&named).resumable);
        assert_eq!(offer(&named).native_id.as_deref(), Some(UUID_1));
        assert!(!offer(&unnamed).resumable);
        assert_eq!(offer(&unnamed).native_id, None);
        assert!(offer(&unnamed).reason.is_some());

        assert_eq!(view_at(&dir.path().join("gone")).reopenable_count, 0);
    }

    #[test]
    fn sqlite_row_level_upsert_preserves_untouched_row_seq() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        let ledger = SessionLedger::open(&db_path);
        let r1 = ledger.record_spawn(spawn_spec(
            "term-1",
            "claude",
            Some(UUID_1),
            dir.path(),
            None,
        ));
        let r2 = ledger.record_spawn(spawn_spec(
            "term-2",
            "codex",
            Some(UUID_2),
            dir.path(),
            None,
        ));

        let conn = Connection::open(&db_path).unwrap();
        let seq1_before: i64 = conn
            .query_row(
                "SELECT seq FROM session_ledger_rows WHERE row_id = ?1",
                [&r1],
                |r| r.get(0),
            )
            .unwrap();
        let seq2_before: i64 = conn
            .query_row(
                "SELECT seq FROM session_ledger_rows WHERE row_id = ?1",
                [&r2],
                |r| r.get(0),
            )
            .unwrap();

        assert!(ledger.set_title("term-2", Some("Updated Title"), true).0);

        let seq1_after: i64 = conn
            .query_row(
                "SELECT seq FROM session_ledger_rows WHERE row_id = ?1",
                [&r1],
                |r| r.get(0),
            )
            .unwrap();
        let (seq2_after, title2): (i64, Option<String>) = conn
            .query_row(
                "SELECT seq, title FROM session_ledger_rows WHERE row_id = ?1",
                [&r2],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(seq1_before, seq1_after);
        assert_eq!(seq2_before, seq2_after);
        assert_eq!(title2.as_deref(), Some("Updated Title"));
    }

    #[test]
    fn resolve_listing_metadata_batches_15_sessions_asynchronously() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        let ledger = SessionLedger::open(&db_path);

        let mut sessions = Vec::new();
        for i in 0..15 {
            let tid = format!("term-list-{i}");
            ledger.record_spawn(spawn_spec(&tid, "claude", Some(UUID_1), dir.path(), None));
            sessions.push(super::super::TerminalListing {
                id: tid,
                shell: "/bin/sh".into(),
                cwd: dir.path().to_string_lossy().into_owned(),
                repo: dir.path().to_string_lossy().into_owned(),
                launcher: Some("claude".into()),
                run_id: None,
                detached: false,
                ending: false,
                parent_session_id: None,
                title: Some(format!("Task #{i}")),
                name: None,
                quiet_ms: None,
                protected: false,
                isolation: None,
            });
        }

        // Batch-resolve all 15 titles; should update in-memory immediately and enqueue a single flush.
        ledger.resolve_listing_metadata(&mut sessions);
        for (i, s) in sessions.iter().enumerate() {
            assert_eq!(s.title.as_deref(), Some(format!("Task #{i}").as_str()));
        }
        // Readers can access state concurrently without stalling.
        let view = ledger.view_with(|_, _| Transcript::Found);
        assert!(view.offers.is_empty());

        // Drain the deferred flush and verify all 15 titles are persisted in SQLite.
        ledger.flush_deferred();
        let conn = Connection::open(&db_path).unwrap();
        for i in 0..15 {
            let tid = format!("term-list-{i}");
            let title: Option<String> = conn
                .query_row(
                    "SELECT title FROM session_ledger_rows WHERE terminal_id = ?1",
                    [&tid],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(title.as_deref(), Some(format!("Task #{i}").as_str()));
        }
    }

    #[test]
    fn a_failed_write_keeps_its_rows_queued() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SESSION_LEDGER_SCHEMA_SQL).unwrap();
        conn.execute_batch(
            "INSERT INTO session_ledger_meta (key, value) VALUES ('probe', '1');
             PRAGMA query_only = ON;",
        )
        .unwrap();
        let db = Mutex::new(conn);
        let state = RwLock::new(LedgerState {
            entries: Vec::new(),
            load_error: None,
            early_exits: std::collections::VecDeque::new(),
        });
        let pending = (Mutex::new(PendingFlush::default()), Condvar::new());
        pending
            .0
            .lock()
            .unwrap()
            .enqueue([], ["row-queued".to_owned()]);

        let extra = ["row-now".to_owned()];
        assert!(!flush_dirty_to_sqlite(
            &db,
            &state,
            &pending,
            [],
            extra,
            None
        ));
        let kept = pending.0.lock().unwrap().delete_ids.clone();
        assert_eq!(
            kept,
            HashSet::from(["row-queued".to_owned(), "row-now".to_owned()])
        );

        db.lock()
            .unwrap()
            .execute_batch("PRAGMA query_only = OFF;")
            .unwrap();
        assert!(flush_dirty_to_sqlite(&db, &state, &pending, [], [], None));
        assert!(pending.0.lock().unwrap().is_empty());
    }

    #[test]
    fn a_requeued_row_does_not_undo_a_newer_change() {
        let mut pending = PendingFlush::default();
        pending.enqueue(["back".to_owned()], ["gone".to_owned()]);
        pending.requeue(
            HashSet::from(["gone".to_owned()]),
            HashSet::from(["back".to_owned()]),
        );
        assert_eq!(pending.upsert_ids, HashSet::from(["back".to_owned()]));
        assert_eq!(pending.delete_ids, HashSet::from(["gone".to_owned()]));
    }

    #[test]
    fn an_archived_jsonl_becomes_a_ledger_that_opens_with_its_rows() {
        let dir = tempfile::tempdir().unwrap();
        let jsonl_path = dir.path().join("archived.jsonl");
        let staged = dir.path().join("staged.sqlite");
        fs::write(
            &jsonl_path,
            format!(
                r#"{{"v":1,"row_id":"row-quit","terminal_id":"t-quit","launcher":"codex","native_id":"{UUID_2}","repo_path":"/r","start_dir":null,"cwd":"/r","mode":null,"started_at":20,"ended_at":30,"end_state":"app_quit","signal":null,"exit_code":null,"last_error":null,"withdrawn":false}}"#
            ) + "\n",
        )
        .unwrap();
        convert_jsonl_to_sqlite(&jsonl_path, &staged).unwrap();
        validate_sqlite_session_ledger(&staged).unwrap();
        for suffix in ["-wal", "-shm"] {
            assert!(
                !sqlite_sidecar_path(&staged, suffix).exists(),
                "reading it left a {suffix} file"
            );
        }

        // Only the one file is installed.
        let profile = tempfile::tempdir().unwrap();
        let live = profile.path().join(SESSION_LEDGER_DB_FILE);
        fs::copy(&staged, &live).unwrap();
        let ledger = SessionLedger::open(&live);
        assert!(ledger
            .raw_states()
            .iter()
            .any(|(id, _, _)| id == "row-quit"));
    }

    #[test]
    fn legacy_jsonl_imports_once_and_preserves_corrupt_and_valid_rows() {
        let dir = tempfile::tempdir().unwrap();
        let jsonl_path = dir.path().join(SESSION_LEDGER_FILE);
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let repo_json = serde_json::to_string(&repo.to_string_lossy()).unwrap();

        let unobserved_line = format!(
            r#"{{"v":1,"row_id":"row-unobs","terminal_id":"t-unobs","launcher":"claude","native_id":"{UUID_1}","repo_path":{repo_json},"start_dir":null,"cwd":{repo_json},"mode":null,"started_at":10,"ended_at":15,"end_state":"exited_clean","signal":null,"exit_code":null,"last_error":null,"withdrawn":false}}"#
        );
        let quit_line = format!(
            r#"{{"v":1,"row_id":"row-quit","terminal_id":"t-quit","launcher":"codex","native_id":"{UUID_2}","repo_path":{repo_json},"start_dir":null,"cwd":{repo_json},"mode":null,"started_at":20,"ended_at":30,"end_state":"app_quit","signal":null,"exit_code":null,"last_error":null,"withdrawn":false}}"#
        );
        let corrupt_line = "{bad-json";
        fs::write(
            &jsonl_path,
            format!("{unobserved_line}\n{quit_line}\n{corrupt_line}\n"),
        )
        .unwrap();

        let ledger = SessionLedger::open(&db_path);
        let view = ledger.view_with(|_, _| Transcript::Found);
        assert_eq!(view.unreadable_count, 1);
        assert!(view
            .offers
            .iter()
            .any(|o| o.row_id == "row-unobs" && o.end_state == SessionEndState::Lost));
        assert!(view
            .offers
            .iter()
            .any(|o| o.row_id == "row-quit" && o.end_state == SessionEndState::AppQuit));
        drop(ledger);

        // Append another corrupt line to the legacy JSONL; reopening must NOT re-import it.
        {
            use std::io::Write as _;
            let mut f = fs::OpenOptions::new()
                .append(true)
                .open(&jsonl_path)
                .unwrap();
            writeln!(f, "{{second-corrupt-after-import").unwrap();
        }

        let reopened = SessionLedger::open(&db_path);
        assert_eq!(
            reopened
                .view_with(|_, _| Transcript::Found)
                .unreadable_count,
            1
        );
    }

    /// A line as the app wrote it: the folder encoded as JSON, so that a
    /// backslash in it is escaped.
    fn legacy_line(row_id: &str, native_id: &str, repo: &str) -> String {
        let repo = serde_json::to_string(repo).unwrap();
        format!(
            r#"{{"v":1,"row_id":"{row_id}","terminal_id":"t-{row_id}","launcher":"claude","native_id":"{native_id}","repo_path":{repo},"start_dir":null,"cwd":{repo},"mode":null,"started_at":20,"ended_at":30,"end_state":"app_quit","signal":null,"exit_code":null,"last_error":null,"withdrawn":false}}"#
        )
    }

    fn row_ids(ledger: &SessionLedger) -> Vec<String> {
        ledger
            .raw_states()
            .into_iter()
            .map(|(id, _, _)| id)
            .collect()
    }

    #[test]
    fn a_line_that_is_not_utf8_is_skipped_and_counted_and_the_rest_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let jsonl_path = dir.path().join(SESSION_LEDGER_FILE);
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        let repo = dir.path().to_string_lossy().into_owned();
        let mut old = legacy_line("row-a", UUID_1, &repo).into_bytes();
        old.extend_from_slice(b"\n{\"v\":1,\"title\":\"\xff\xfe\"}\n");
        old.extend_from_slice(legacy_line("row-b", UUID_2, &repo).as_bytes());
        old.push(b'\n');
        fs::write(&jsonl_path, &old).unwrap();

        let ledger = SessionLedger::open(&db_path);
        let view = ledger.view_with(|_, _| Transcript::Found);
        assert_eq!(view.not_saved, None);
        assert_eq!(view.unreadable_count, 1);
        let spawned = ledger.record_spawn(spawn_spec("t-new", "claude", None, dir.path(), None));
        drop(ledger);
        assert_eq!(fs::read(&jsonl_path).unwrap(), old, "the old file is kept");

        let ids = row_ids(&SessionLedger::open(&db_path));
        for id in ["row-a", "row-b", spawned.as_str()] {
            assert!(ids.iter().any(|known| known == id), "{id} not in {ids:?}");
        }
    }

    /// Read on every system, so that a Windows folder is not only tested there.
    #[test]
    fn a_folder_keeps_its_spelling_through_the_import() {
        let dir = tempfile::tempdir().unwrap();
        let folders = [
            r"C:\Users\ada\new\repo",
            r"\\server\share\repo",
            r"\\?\C:\repo",
            "/home/ada/a \"quoted\" folder",
        ];
        let lines: Vec<String> = folders
            .iter()
            .enumerate()
            .map(|(i, folder)| {
                let line = legacy_line(&format!("row-{i}"), UUID_1, folder);
                let row: StoredRow = serde_json::from_str(&line).unwrap();
                serde_json::to_string(&row).unwrap()
            })
            .collect();
        fs::write(dir.path().join(SESSION_LEDGER_FILE), lines.join("\n")).unwrap();

        let ledger = SessionLedger::open(dir.path().join(SESSION_LEDGER_DB_FILE));
        let state = ledger.state.read().unwrap();
        let kept: Vec<(&str, &str)> = state
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Valid(row) => Some((row.repo_path.as_str(), row.cwd.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(kept, folders.map(|folder| (folder, folder)));
    }

    /// The import fails as a whole (the path is a folder): this run is saved all
    /// the same, and a later import puts the older rows first.
    #[test]
    fn a_failed_import_does_not_stop_saving_and_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let jsonl_path = dir.path().join(SESSION_LEDGER_FILE);
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        fs::create_dir(&jsonl_path).unwrap();

        let ledger = SessionLedger::open(&db_path);
        let view = ledger.view_with(|_, _| Transcript::Found);
        assert_eq!(view.not_saved, None);
        assert_eq!(view.unreadable_count, 1, "the person is told");
        let spawned = ledger.record_spawn(spawn_spec("t-new", "claude", None, dir.path(), None));
        drop(ledger);

        fs::remove_dir(&jsonl_path).unwrap();
        let repo = dir.path().to_string_lossy().into_owned();
        fs::write(&jsonl_path, legacy_line("row-a", UUID_1, &repo)).unwrap();
        assert_eq!(
            row_ids(&SessionLedger::open(&db_path)),
            ["row-a".to_string(), spawned]
        );
    }

    #[test]
    fn a_list_that_cannot_be_opened_is_said_and_the_file_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        let garbage = b"this is not a database, but it is somebody's file\n".repeat(200);
        fs::write(&db_path, &garbage).unwrap();

        let ledger = SessionLedger::open(&db_path);
        let view = ledger.view_with(|_, _| Transcript::Found);
        assert!(view.not_saved.is_some_and(|why| !why.is_empty()));
        ledger.record_spawn(spawn_spec("t-new", "claude", None, dir.path(), None));
        drop(ledger);
        assert_eq!(fs::read(&db_path).unwrap(), garbage);
    }

    #[test]
    fn one_undecodable_saved_row_does_not_hide_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        let ledger = SessionLedger::open(&db_path);
        let bad = ledger.record_spawn(spawn_spec("t-1", "claude", None, dir.path(), None));
        let good = ledger.record_spawn(spawn_spec("t-2", "claude", None, dir.path(), None));
        drop(ledger);
        Connection::open(&db_path)
            .unwrap()
            .execute(
                "UPDATE session_ledger_rows SET title = x'fffe' WHERE row_id = ?1",
                [&bad],
            )
            .unwrap();

        let ledger = SessionLedger::open(&db_path);
        let view = ledger.view_with(|_, _| Transcript::Found);
        assert_eq!(view.not_saved, None);
        assert_eq!(view.unreadable_count, 1);
        assert!(row_ids(&ledger).contains(&good));
    }

    #[test]
    fn deferred_startup_repair_and_trim_persist_on_flush_deferred() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        // Create a SQLite store directly with 1 unobserved ExitedClean row (no code/signal)
        // and MAX_LEDGER_ROWS + 3 normal finished rows.
        {
            let ledger = SessionLedger::open(&db_path);
            drop(ledger);
            let conn = Connection::open(&db_path).unwrap();
            let mut stmt = conn.prepare(UPSERT_ROW_SQL).unwrap();
            let unobserved_clean = Entry::Valid(Box::new(StoredRow {
                v: LEDGER_SCHEMA_VERSION,
                row_id: "row-stale-clean".into(),
                terminal_id: Some("term-stale".into()),
                launcher: "claude".into(),
                native_id: Some(UUID_1.into()),
                repo_path: repo.to_string_lossy().into_owned(),
                start_dir: None,
                cwd: repo.to_string_lossy().into_owned(),
                mode: None,
                started_at: 1000,
                ended_at: Some(1005),
                end_state: SessionEndState::ExitedClean,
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
                repo_id: None,
                start_dir_rel: None,
                cwd_rel: None,
            }));
            upsert_entry_stmt(&mut stmt, &unobserved_clean).unwrap();
            for i in 0..(MAX_LEDGER_ROWS + 3) {
                let finished = Entry::Valid(Box::new(StoredRow {
                    v: LEDGER_SCHEMA_VERSION,
                    row_id: format!("row-fin-{i}"),
                    terminal_id: Some(format!("term-fin-{i}")),
                    launcher: "claude".into(),
                    native_id: None,
                    repo_path: repo.to_string_lossy().into_owned(),
                    start_dir: None,
                    cwd: repo.to_string_lossy().into_owned(),
                    mode: None,
                    started_at: 10 + i as u64,
                    ended_at: Some(20 + i as u64),
                    end_state: SessionEndState::ExitedClean,
                    signal: None,
                    exit_code: Some(0),
                    last_error: None,
                    title: None,
                    title_pinned: false,
                    withdrawn: false,
                    closed_by: None,
                    protected: false,
                    resume_unconfirmed: false,
                    resumes_row_id: None,
                    parent_row_id: None,
                    repo_id: None,
                    start_dir_rel: None,
                    cwd_rel: None,
                }));
                upsert_entry_stmt(&mut stmt, &finished).unwrap();
            }
        }

        // Open: repair and trim apply in memory immediately without blocking on SQLite writes.
        let ledger = SessionLedger::open(&db_path);
        let view = ledger.view_with(|_, _| Transcript::Found);
        assert!(view
            .offers
            .iter()
            .any(|o| o.row_id == "row-stale-clean" && o.end_state == SessionEndState::Lost));

        // Before flush_deferred, SQLite still holds the pre-flush state (proving open() did not block on write).
        let conn = Connection::open(&db_path).unwrap();
        let pre_state: String = conn
            .query_row(
                "SELECT end_state FROM session_ledger_rows WHERE row_id = 'row-stale-clean'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pre_state, "exited_clean");

        // Flush deferred maintenance; SQLite now reflects repaired state and bounded row count.
        ledger.flush_deferred();
        let post_state: String = conn
            .query_row(
                "SELECT end_state FROM session_ledger_rows WHERE row_id = 'row-stale-clean'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(post_state, "lost");
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM session_ledger_rows", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count as usize, MAX_LEDGER_ROWS);
    }
}
