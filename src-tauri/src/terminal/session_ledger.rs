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
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
#[cfg(test)]
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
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

/// Legacy JSONL filename inside GitPulse's config directory (imported once on startup).
pub const SESSION_LEDGER_FILE: &str = "terminal-sessions.v1.jsonl";
/// Durable WAL-mode SQLite filename inside GitPulse's config directory.
pub const SESSION_LEDGER_DB_FILE: &str = "terminal-sessions.v1.sqlite";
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

/// Thread-safe, bounded durable store for hosted terminal tab recovery rows,
/// backed by WAL-mode SQLite (`PRAGMA journal_mode = WAL`, `synchronous = NORMAL`).
pub struct SessionLedger {
    /// Path of the durable SQLite database file, or `None` when in-memory.
    path: Option<PathBuf>,
    /// Single WAL-mode SQLite writer connection (or `:memory:` for unit tests).
    writer: Mutex<Connection>,
    /// Dedicated read-only WAL SQLite connection for file-backed ledgers so
    /// concurrent reads (`brief`, `is_protected`, `resolve_listing_metadata`)
    /// never block behind writes. `None` when in-memory or degraded fallback.
    reader: Option<Mutex<Connection>>,
    /// Any open or legacy-migration error surfaced as `"corrupt-ledger-file"`.
    load_error: Mutex<Option<String>>,
    /// Exits for sessions with no row yet, oldest first, at most
    /// [`MAX_EARLY_EXITS`]. In memory only: a restart reconciles instead.
    early_exits: Mutex<VecDeque<EarlyExit>>,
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
    /// Counter of batched listing lookups executed.
    batch_lookups: AtomicU64,
    /// Counter of indexed single-row title `UPDATE` statements executed.
    title_updates: AtomicU64,
    /// Counter of full-file rewrites executed (always 0 on the SQLite backend).
    full_file_rewrites: AtomicU64,
}

/// What a close needs to know about a session, from its ledger row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionBrief {
    pub launcher: String,
    pub repo_path: String,
    pub protected: bool,
}

/// Per-session metadata resolved in one batched lookup for [`super::list_sessions`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListingMetadata {
    pub title: Option<String>,
    pub protected: bool,
    pub launcher: Option<String>,
}

/// Lightweight operation counters exposed for regression tests and benchmarks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LedgerStats {
    pub batch_lookups: u64,
    pub title_updates: u64,
    pub full_file_rewrites: u64,
}

impl SessionLedger {
    /// Creates an in-memory-only ledger (used by `TerminalSessions::default`
    /// in isolated unit tests so tests never touch `~/.config/gitpulse`).
    pub fn in_memory() -> Self {
        let conn = open_in_memory_sqlite().expect("in-memory SQLite session ledger");
        Self {
            path: None,
            writer: Mutex::new(conn),
            reader: None,
            load_error: Mutex::new(None),
            early_exits: Mutex::new(VecDeque::new()),
            lifecycle: None,
            archive: None,
            repaired_on_open: AtomicUsize::new(0),
            reconcile_pending: AtomicBool::new(false),
            reconcile_attempts: AtomicU32::new(0),
            reconcile_gate: Mutex::new(()),
            elsewhere: Mutex::default(),
            batch_lookups: AtomicU64::new(0),
            title_updates: AtomicU64::new(0),
            full_file_rewrites: AtomicU64::new(0),
        }
    }

    /// Opens the ledger at `crate::tool_config::default_config_dir()/terminal-sessions.v1.sqlite`
    /// (importing any legacy `terminal-sessions.v1.jsonl` once on startup),
    /// falling back to in-memory if no home/config directory exists.
    pub fn for_app() -> Self {
        match crate::tool_config::default_config_dir() {
            Some(dir) => Self::open(dir.join(SESSION_LEDGER_DB_FILE)),
            None => Self::in_memory(),
        }
    }

    /// Opens (or initializes) a durable WAL-mode SQLite ledger backed by `path`.
    ///
    /// Callers may pass either the `.sqlite` path or the legacy `.jsonl` path:
    /// a `.jsonl` path maps to its sibling `.sqlite` database and triggers the
    /// one-time startup import from the legacy `.jsonl` file when present.
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let (db_path, legacy_jsonl) = resolve_ledger_paths(path.into());
        let lifecycle = db_path
            .parent()
            .map(|dir| RotatingJsonl::standard(dir.join(lifecycle::LIFECYCLE_FILE)));
        let archive = db_path
            .parent()
            .map(|dir| RotatingJsonl::standard(dir.join(lifecycle::ARCHIVE_FILE)));

        let mut load_error: Option<String> = None;
        let (mut writer, reader) = match open_sqlite_pair(&db_path) {
            Ok((w, r)) => (w, Some(Mutex::new(r))),
            Err(error) => {
                log::warn!(
                    target: "terminal",
                    "session ledger at {} could not be opened: {error}",
                    db_path.display()
                );
                load_error = Some(error);
                (
                    open_in_memory_sqlite().expect("fallback in-memory SQLite session ledger"),
                    None,
                )
            }
        };

        if load_error.is_none() {
            if let Some(legacy_path) = legacy_jsonl.as_deref() {
                if let Err(error) =
                    migrate_legacy_jsonl_if_present(&mut writer, legacy_path, archive.as_ref())
                {
                    log::warn!(
                        target: "terminal",
                        "legacy session ledger at {} could not be migrated: {error}",
                        legacy_path.display()
                    );
                    load_error = Some(error);
                }
            }
        }

        let ledger = Self {
            path: Some(db_path),
            writer: Mutex::new(writer),
            reader,
            load_error: Mutex::new(load_error),
            early_exits: Mutex::new(VecDeque::new()),
            lifecycle,
            archive,
            repaired_on_open: AtomicUsize::new(0),
            reconcile_pending: AtomicBool::new(true),
            reconcile_attempts: AtomicU32::new(0),
            reconcile_gate: Mutex::new(()),
            elsewhere: Mutex::default(),
            batch_lookups: AtomicU64::new(0),
            title_updates: AtomicU64::new(0),
            full_file_rewrites: AtomicU64::new(0),
        };
        // Before anything can deliver an exit: rows an older build recorded
        // as clean for sessions whose outcome it never saw become offers.
        let repaired = ledger.repair_unobserved_exits();
        ledger.repaired_on_open.store(repaired, Ordering::Relaxed);
        ledger
    }

    fn with_reader<T>(&self, f: impl FnOnce(&Connection) -> T) -> T {
        if let Some(reader) = &self.reader {
            let guard = reader
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            f(&guard)
        } else {
            let guard = self
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            f(&guard)
        }
    }

    /// Returns lightweight operation counters for regression tests and benchmarks.
    pub fn stats(&self) -> LedgerStats {
        LedgerStats {
            batch_lookups: self.batch_lookups.load(Ordering::Relaxed),
            title_updates: self.title_updates.load(Ordering::Relaxed),
            full_file_rewrites: self.full_file_rewrites.load(Ordering::Relaxed),
        }
    }

    /// Returns the total number of rows currently stored in the SQLite ledger.
    pub fn stored_row_count(&self) -> usize {
        self.with_reader(|conn| {
            conn.query_row("SELECT COUNT(*) FROM session_ledger_rows", [], |row| {
                row.get::<_, i64>(0)
            })
            .ok()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0)
        })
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
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT launcher, repo_path, protected, withdrawn, end_state
                 FROM session_ledger_rows
                 WHERE kind = 'valid' AND terminal_id = ?1
                 ORDER BY seq DESC
                 LIMIT 1",
                params![terminal_id],
                |row| {
                    let launcher: String = row.get(0)?;
                    let repo_path: String = row.get(1)?;
                    let protected: i64 = row.get(2)?;
                    let withdrawn: i64 = row.get(3)?;
                    let end_state: String = row.get(4)?;
                    Ok(SessionBrief {
                        launcher,
                        repo_path,
                        // Only a live, unwithdrawn row protects: terminal ids
                        // repeat across restarts, and an old row that ended must
                        // never shield an unrelated session that reuses its id.
                        protected: protected != 0 && withdrawn == 0 && end_state == "running",
                    })
                },
            )
            .optional()
            .unwrap_or_else(|error| {
                log::warn!(target: "terminal", "session ledger brief query failed: {error}");
                None
            })
        })
    }

    /// Whether `terminal_id` is protected from batch closes, agent closes and
    /// the load governor. A session the ledger does not know is not.
    pub fn is_protected(&self, terminal_id: &str) -> bool {
        self.brief(terminal_id).is_some_and(|brief| brief.protected)
    }

    /// Resolves `title`, `protected`, and `launcher` for every `(terminal_id, live_title)`
    /// pair in a single batched indexed read, then persists any changed unpinned
    /// live OSC titles in one batched transaction outside the read lock.
    pub fn resolve_listing_metadata(&self, items: &[(&str, Option<&str>)]) -> Vec<ListingMetadata> {
        if items.is_empty() {
            return Vec::new();
        }
        self.batch_lookups.fetch_add(1, Ordering::Relaxed);

        let sanitized_live: Vec<Option<String>> = items
            .iter()
            .map(|(_, live)| {
                live.map(crate::alerts::scan::sanitize_osc_title)
                    .filter(|t| !t.is_empty())
            })
            .collect();

        // Deduplicate terminal_ids for the batched IN (...) query.
        let mut unique_ids: Vec<&str> = Vec::with_capacity(items.len());
        let mut seen_ids: HashSet<&str> = HashSet::with_capacity(items.len());
        for (id, _) in items {
            if seen_ids.insert(*id) {
                unique_ids.push(*id);
            }
        }

        struct CachedMeta {
            row_id: String,
            title: Option<String>,
            title_pinned: bool,
            protected: bool,
            launcher: String,
            end_state: SessionEndState,
            withdrawn: bool,
        }

        // Phase 1: single batched read under the reader lock (never blocks on writer).
        let by_terminal: HashMap<String, CachedMeta> = self.with_reader(|conn| {
            let mut map: HashMap<String, CachedMeta> = HashMap::with_capacity(unique_ids.len());
            for chunk in unique_ids.chunks(500) {
                let placeholders = vec!["?"; chunk.len()].join(", ");
                let sql = format!(
                    "SELECT row_id, terminal_id, title, title_pinned, protected, launcher, end_state, withdrawn
                     FROM session_ledger_rows
                     WHERE kind = 'valid' AND terminal_id IN ({placeholders})
                     ORDER BY seq DESC"
                );
                let mut stmt = match conn.prepare(&sql) {
                    Ok(s) => s,
                    Err(error) => {
                        log::warn!(target: "terminal", "batched listing prepare failed: {error}");
                        continue;
                    }
                };
                let rows = match stmt.query_map(rusqlite::params_from_iter(chunk.iter().copied()), |row| {
                    let row_id: String = row.get(0)?;
                    let terminal_id: String = row.get(1)?;
                    let title: Option<String> = row.get(2)?;
                    let title_pinned: i64 = row.get(3)?;
                    let protected: i64 = row.get(4)?;
                    let launcher: String = row.get(5)?;
                    let end_state: String = row.get(6)?;
                    let withdrawn: i64 = row.get(7)?;
                    Ok((
                        terminal_id,
                        CachedMeta {
                            row_id,
                            title,
                            title_pinned: title_pinned != 0,
                            protected: protected != 0,
                            launcher,
                            end_state: str_to_end_state(&end_state),
                            withdrawn: withdrawn != 0,
                        },
                    ))
                }) {
                    Ok(r) => r,
                    Err(error) => {
                        log::warn!(target: "terminal", "batched listing query failed: {error}");
                        continue;
                    }
                };
                for item in rows.flatten() {
                    // ORDER BY seq DESC ensures the first entry per terminal_id is the newest row.
                    map.entry(item.0).or_insert(item.1);
                }
            }
            map
        });

        // Phase 2: resolve metadata in memory and collect any unpinned OSC title updates.
        let mut results = Vec::with_capacity(items.len());
        let mut pending_updates: Vec<(String, String)> = Vec::new();
        for ((terminal_id, _), live_clean) in items.iter().zip(sanitized_live) {
            if let Some(meta) = by_terminal.get(*terminal_id) {
                let protected =
                    meta.protected && !meta.withdrawn && meta.end_state == SessionEndState::Running;
                let title = if meta.title_pinned && meta.title.is_some() {
                    meta.title.clone()
                } else if let Some(fresh) = live_clean {
                    if meta.title.as_deref() != Some(fresh.as_str()) {
                        pending_updates.push((meta.row_id.clone(), fresh.clone()));
                    }
                    Some(fresh)
                } else {
                    meta.title.clone()
                };
                results.push(ListingMetadata {
                    title,
                    protected,
                    launcher: Some(meta.launcher.clone()),
                });
            } else {
                results.push(ListingMetadata {
                    title: live_clean,
                    protected: false,
                    launcher: None,
                });
            }
        }

        // Phase 3: apply unpinned title updates in one batched transaction outside the read lock.
        if !pending_updates.is_empty() {
            let mut guard = self
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let updated = (|| -> rusqlite::Result<u64> {
                let tx = guard.transaction()?;
                let mut count = 0u64;
                {
                    let mut stmt = tx.prepare_cached(
                        "UPDATE session_ledger_rows
                         SET title = ?1
                         WHERE row_id = ?2 AND title_pinned = 0",
                    )?;
                    for (row_id, title) in &pending_updates {
                        count += stmt.execute(params![title, row_id])? as u64;
                    }
                }
                tx.commit()?;
                Ok(count)
            })();
            match updated {
                Ok(n) => {
                    self.title_updates.fetch_add(n, Ordering::Relaxed);
                }
                Err(error) => {
                    log::warn!(target: "terminal", "batched title update failed: {error}");
                }
            }
        }

        results
    }

    /// Sets or clears the protected flag on the newest row for `terminal_id`.
    /// Returns whether the flag changed (false for an unknown session).
    pub fn set_protected(&self, terminal_id: &str, protected: bool) -> bool {
        let guard = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let row: Option<(String, i64)> = guard
            .query_row(
                "SELECT row_id, protected FROM session_ledger_rows
                 WHERE kind = 'valid' AND terminal_id = ?1
                 ORDER BY seq DESC
                 LIMIT 1",
                params![terminal_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .unwrap_or(None);
        let Some((row_id, current)) = row else {
            return false;
        };
        if (current != 0) == protected {
            return false;
        }
        match guard.execute(
            "UPDATE session_ledger_rows SET protected = ?1 WHERE row_id = ?2",
            params![i64::from(protected), row_id],
        ) {
            Ok(n) => n > 0,
            Err(error) => {
                log::warn!(target: "terminal", "set_protected failed: {error}");
                false
            }
        }
    }

    /// Notes which route asked for each of `terminal_ids` to be closed, in one
    /// write. Returns how many rows changed.
    pub fn set_closed_by_many(&self, terminal_ids: &[String], origin: KillOrigin) -> usize {
        if terminal_ids.is_empty() {
            return 0;
        }
        let encoded = encode_kill_origin(origin);
        let mut guard = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let res = (|| -> rusqlite::Result<usize> {
            let tx = guard.transaction()?;
            let mut changed = 0usize;
            {
                let mut select = tx.prepare_cached(
                    "SELECT row_id, closed_by FROM session_ledger_rows
                     WHERE kind = 'valid' AND terminal_id = ?1
                     ORDER BY seq DESC
                     LIMIT 1",
                )?;
                let mut update = tx.prepare_cached(
                    "UPDATE session_ledger_rows SET closed_by = ?1 WHERE row_id = ?2",
                )?;
                for id in terminal_ids {
                    let found: Option<(String, Option<String>)> = select
                        .query_row(params![id], |r| Ok((r.get(0)?, r.get(1)?)))
                        .optional()?;
                    if let Some((row_id, current)) = found {
                        if current.as_deref() != Some(encoded.as_str()) {
                            update.execute(params![encoded, row_id])?;
                            changed += 1;
                        }
                    }
                }
            }
            tx.commit()?;
            Ok(changed)
        })();
        match res {
            Ok(n) => n,
            Err(error) => {
                log::warn!(target: "terminal", "set_closed_by_many failed: {error}");
                0
            }
        }
    }

    /// Notes which route asked for `terminal_id` to be closed. Returns whether
    /// a row changed; a session with no row has nowhere to carry it.
    pub fn set_closed_by(&self, terminal_id: &str, origin: KillOrigin) -> bool {
        let encoded = encode_kill_origin(origin);
        let guard = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let found: Option<(String, Option<String>)> = guard
            .query_row(
                "SELECT row_id, closed_by FROM session_ledger_rows
                 WHERE kind = 'valid' AND terminal_id = ?1
                 ORDER BY seq DESC
                 LIMIT 1",
                params![terminal_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .unwrap_or(None);
        let Some((row_id, current)) = found else {
            return false;
        };
        if current.as_deref() == Some(encoded.as_str()) {
            return false;
        }
        match guard.execute(
            "UPDATE session_ledger_rows SET closed_by = ?1 WHERE row_id = ?2",
            params![encoded, row_id],
        ) {
            Ok(n) => n > 0,
            Err(error) => {
                log::warn!(target: "terminal", "set_closed_by failed: {error}");
                false
            }
        }
    }

    /// The newest row recorded for the tab `terminal_id`.
    pub fn row_id_for_terminal(&self, terminal_id: &str) -> Option<String> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT row_id FROM session_ledger_rows
                 WHERE kind = 'valid' AND terminal_id = ?1
                 ORDER BY seq DESC
                 LIMIT 1",
                params![terminal_id],
                |r| r.get(0),
            )
            .optional()
            .unwrap_or(None)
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
        let spawned_launcher = launcher.clone();
        let spawned_repo = spec.repo_path.clone();
        let spawned_terminal = Some(spec.terminal_id.clone());

        let evicted = {
            let mut guard = self
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let res = (|| -> rusqlite::Result<Vec<Entry>> {
                let tx = guard.transaction()?;
                let mut inherited_title: Option<String> = None;
                let mut inherited_pinned = false;
                let mut resumes_row_id: Option<String> = None;
                if let Some(reopen_id) = spec.reopen_row_id.as_deref() {
                    if let Some((t, p)) = tx
                        .query_row(
                            "SELECT title, title_pinned FROM session_ledger_rows
                             WHERE kind = 'valid' AND row_id = ?1
                             LIMIT 1",
                            params![reopen_id],
                            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?)),
                        )
                        .optional()?
                    {
                        inherited_title = t;
                        inherited_pinned = p != 0 && inherited_title.is_some();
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
                insert_entry_tx(&tx, &Entry::Valid(Box::new(row)))?;
                let evicted = enforce_bound_tx(&tx)?;
                tx.commit()?;
                Ok(evicted)
            })();
            match res {
                Ok(ev) => ev,
                Err(error) => {
                    log::warn!(target: "terminal", "record_spawn failed: {error}");
                    Vec::new()
                }
            }
        };

        let early = spawned_terminal.as_deref().and_then(|id| {
            let mut early_guard = self
                .early_exits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let at = early_guard.iter().position(|e| e.terminal_id == id)?;
            early_guard.remove(at)
        });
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
        let guard = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let found: Option<(String, Option<String>, i64, i64, String)> = guard
            .query_row(
                "SELECT row_id, title, title_pinned, withdrawn, end_state
                 FROM session_ledger_rows
                 WHERE kind = 'valid' AND terminal_id = ?1
                 ORDER BY seq DESC
                 LIMIT 1",
                params![terminal_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .unwrap_or(None);
        let Some((row_id, current_title, current_pinned, withdrawn, end_state_str)) = found else {
            return (false, false);
        };
        let was_pinned = current_pinned != 0;
        if !user_named && was_pinned && current_title.is_some() {
            return (false, false);
        }
        let next_pinned = user_named && normalized.is_some();
        if current_title == normalized && was_pinned == next_pinned {
            return (false, false);
        }
        let offer_changed = withdrawn == 0 && is_offer_end_state(str_to_end_state(&end_state_str));
        match guard.execute(
            "UPDATE session_ledger_rows
             SET title = ?1, title_pinned = ?2
             WHERE row_id = ?3",
            params![normalized, i64::from(next_pinned), row_id],
        ) {
            Ok(n) if n > 0 => {
                self.title_updates.fetch_add(1, Ordering::Relaxed);
                (true, offer_changed)
            }
            Ok(_) => (false, false),
            Err(error) => {
                log::warn!(target: "terminal", "set_title failed: {error}");
                (false, false)
            }
        }
    }

    /// Resolves the best known session title for `terminal_id` by combining a
    /// live host `OSC 0`/`OSC 2` title with the durable ledger's stored (or
    /// user-pinned) title, syncing new host titles into the ledger row.
    pub fn resolved_title_for_terminal(
        &self,
        terminal_id: &str,
        live_title: Option<&str>,
    ) -> Option<String> {
        self.resolve_listing_metadata(&[(terminal_id, live_title)])
            .into_iter()
            .next()
            .and_then(|meta| meta.title)
    }

    /// Associates a validated conversation UUID (from hook `SessionStart` /
    /// `AgentSessionMeta`) with a running or ended tab row.
    pub fn bind_native_id(&self, terminal_id: &str, agent: &str, conversation_id: &str) -> bool {
        if !terminal_command::is_canonical_uuid(conversation_id) {
            return false;
        }
        let normalized_id = conversation_id.trim().to_ascii_lowercase();
        let mut guard = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let res = (|| -> rusqlite::Result<bool> {
            let tx = guard.transaction()?;
            let found: Option<(String, String, Option<String>, i64)> = tx
                .query_row(
                    "SELECT row_id, launcher, native_id, resume_unconfirmed
                     FROM session_ledger_rows
                     WHERE kind = 'valid' AND terminal_id = ?1
                     ORDER BY seq DESC
                     LIMIT 1",
                    params![terminal_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((row_id, launcher, native_id, resume_unconfirmed)) = found else {
                return Ok(false);
            };
            let mut changed = false;
            let next_launcher = if launcher == "shell" {
                normalize_launcher(agent)
            } else {
                launcher
            };
            if native_id.as_deref() != Some(normalized_id.as_str()) {
                tx.execute(
                    "UPDATE session_ledger_rows
                     SET launcher = ?1, native_id = ?2
                     WHERE row_id = ?3",
                    params![next_launcher, normalized_id, row_id],
                )?;
                changed = true;
            }
            // SessionStart fired: the agent is alive, whether or not the id moved.
            if resume_unconfirmed != 0 {
                changed |= confirm_reopen_tx(&tx, &row_id)?;
            }
            if changed {
                tx.commit()?;
            }
            Ok(changed)
        })();
        match res {
            Ok(changed) => changed,
            Err(error) => {
                log::warn!(target: "terminal", "bind_native_id failed: {error}");
                false
            }
        }
    }

    /// Marks a tab closed by explicit user action (`cmd_terminal_kill`) as
    /// cleanly withdrawn so it is never offered for reopen.
    pub fn mark_user_closed(&self, terminal_id: &str) -> bool {
        let mut guard = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = now_ms();
        let res = (|| -> rusqlite::Result<bool> {
            let tx = guard.transaction()?;
            let found: Option<(String, i64, String, Option<i64>, i64)> = tx
                .query_row(
                    "SELECT row_id, withdrawn, end_state, ended_at, resume_unconfirmed
                     FROM session_ledger_rows
                     WHERE kind = 'valid' AND terminal_id = ?1
                     ORDER BY seq DESC
                     LIMIT 1",
                    params![terminal_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let Some((row_id, withdrawn, end_state, ended_at, resume_unconfirmed)) = found else {
                return Ok(false);
            };
            let mut changed = false;
            if withdrawn == 0 || end_state != "exited_clean" {
                let next_ended = ended_at.unwrap_or(now as i64);
                tx.execute(
                    "UPDATE session_ledger_rows
                     SET end_state = 'exited_clean', withdrawn = 1, ended_at = ?1
                     WHERE row_id = ?2",
                    params![next_ended, row_id],
                )?;
                changed = true;
            }
            if resume_unconfirmed != 0 {
                changed |= confirm_reopen_tx(&tx, &row_id)?;
            }
            if changed {
                tx.commit()?;
            }
            Ok(changed)
        })();
        match res {
            Ok(changed) => changed,
            Err(error) => {
                log::warn!(target: "terminal", "mark_user_closed failed: {error}");
                false
            }
        }
    }

    /// Marks a tab GitPulse closed on the person's click to give its memory back
    /// (`sysload::activity::park`) as [`SessionEndState::AppQuit`], so it is
    /// offered for reopening with its conversation resumed and the hangup
    /// that follows cannot overwrite it ([`Self::record_exit`] never does).
    /// Unlike [`Self::mark_user_closed`] it is never withdrawn: a parked
    /// session is meant to come back. Returns whether a row changed.
    pub fn mark_parked(&self, terminal_id: &str) -> bool {
        let mut guard = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = now_ms();
        let res = (|| -> rusqlite::Result<bool> {
            let tx = guard.transaction()?;
            let found: Option<(String, String, Option<String>, i64)> = tx
                .query_row(
                    "SELECT row_id, launcher, native_id, resume_unconfirmed
                     FROM session_ledger_rows
                     WHERE kind = 'valid' AND terminal_id = ?1
                     ORDER BY seq DESC
                     LIMIT 1",
                    params![terminal_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((row_id, launcher, native_id, resume_unconfirmed)) = found else {
                return Ok(false);
            };
            let next_native = if launcher == "agy" && native_id.is_none() {
                Some(terminal_command::AGY_CONTINUE_SENTINEL.to_owned())
            } else {
                native_id
            };
            tx.execute(
                "UPDATE session_ledger_rows
                 SET end_state = 'app_quit', withdrawn = 0, ended_at = ?1, native_id = ?2
                 WHERE row_id = ?3",
                params![now as i64, next_native, row_id],
            )?;
            if resume_unconfirmed != 0 {
                let _ = confirm_reopen_tx(&tx, &row_id)?;
            }
            tx.commit()?;
            Ok(true)
        })();
        match res {
            Ok(changed) => changed,
            Err(error) => {
                log::warn!(target: "terminal", "mark_parked failed: {error}");
                false
            }
        }
    }

    /// Marks every non-withdrawn `Running` row as [`SessionEndState::AppQuit`]
    /// synchronously, commits, and runs a WAL checkpoint before teardown sends `SIGHUP`.
    pub fn mark_app_quit(&self) -> usize {
        let mut guard = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = now_ms();
        let res = (|| -> rusqlite::Result<usize> {
            let tx = guard.transaction()?;
            // A reopened session still running at quit is alive: it becomes the
            // one offer for its conversation and the row it reopened goes.
            let alive: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT row_id FROM session_ledger_rows
                     WHERE kind = 'valid'
                       AND resume_unconfirmed = 1
                       AND withdrawn = 0
                       AND end_state = 'running'
                     ORDER BY seq ASC",
                )?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))?
                    .filter_map(Result::ok)
                    .collect();
                rows
            };
            for id in alive {
                let _ = confirm_reopen_tx(&tx, &id)?;
            }
            let _ = settle_reopens_tx(&tx, now)?;
            // Apply agy fallback before flipping end_state to app_quit.
            tx.execute(
                "UPDATE session_ledger_rows
                 SET native_id = ?1
                 WHERE kind = 'valid'
                   AND withdrawn = 0
                   AND end_state = 'running'
                   AND launcher = 'agy'
                   AND native_id IS NULL",
                params![terminal_command::AGY_CONTINUE_SENTINEL],
            )?;
            let count = tx.execute(
                "UPDATE session_ledger_rows
                 SET end_state = 'app_quit', ended_at = ?1
                 WHERE kind = 'valid'
                   AND withdrawn = 0
                   AND end_state = 'running'",
                params![now as i64],
            )?;
            tx.commit()?;
            Ok(count)
        })();

        // Checkpoint the WAL into the main database file so clean quit leaves a
        // durable, self-contained SQLite file on disk.
        if self.path.is_some() {
            if let Err(error) = guard.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())) {
                log::warn!(target: "terminal", "session ledger WAL checkpoint on quit failed: {error}");
            }
        }

        match res {
            Ok(count) => count,
            Err(error) => {
                log::warn!(target: "terminal", "mark_app_quit failed: {error}");
                0
            }
        }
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
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let res = (|| -> rusqlite::Result<bool> {
            let tx = guard.transaction()?;
            let changed = settle_reopens_tx(&tx, now)?;
            if changed {
                tx.commit()?;
            }
            Ok(changed)
        })();
        res.unwrap_or(false)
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
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = now_ms();
        let res = (|| -> rusqlite::Result<usize> {
            let tx = guard.transaction()?;
            tx.execute(
                "UPDATE session_ledger_rows
                 SET native_id = ?1
                 WHERE kind = 'valid'
                   AND end_state = 'exited_clean'
                   AND withdrawn = 0
                   AND exit_code IS NULL
                   AND signal IS NULL
                   AND launcher = 'agy'
                   AND native_id IS NULL",
                params![terminal_command::AGY_CONTINUE_SENTINEL],
            )?;
            let repaired = tx.execute(
                "UPDATE session_ledger_rows
                 SET end_state = 'lost',
                     last_error = ?1,
                     ended_at = COALESCE(ended_at, ?2)
                 WHERE kind = 'valid'
                   AND end_state = 'exited_clean'
                   AND withdrawn = 0
                   AND exit_code IS NULL
                   AND signal IS NULL",
                params![REPAIRED_UNOBSERVED_EXIT, now as i64],
            )?;
            if repaired > 0 {
                tx.commit()?;
            }
            Ok(repaired)
        })();
        match res {
            Ok(n) => n,
            Err(error) => {
                log::warn!(target: "terminal", "repair_unobserved_exits failed: {error}");
                0
            }
        }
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
        let now = now_ms();
        let signal = facts.signal.map(str::trim).filter(|s| !s.is_empty());
        let error = facts.error.map(str::trim).filter(|e| !e.is_empty());
        let mut matched = false;
        let changed = {
            let mut guard = self
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let res = (|| -> rusqlite::Result<(bool, bool)> {
                let tx = guard.transaction()?;
                // A reopened session that lived long enough is confirmed before the
                // exit is classified, so only an early exit can fail the reopen.
                let settled = settle_reopens_tx(&tx, now)?;
                let found = load_newest_valid_row_tx(&tx, terminal_id)?;
                let Some(mut row) = found else {
                    if settled {
                        tx.commit()?;
                    }
                    return Ok((false, false));
                };
                let mut changed = false;
                let mut reopen: Option<(String, bool, String)> = None;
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
                            tx.execute(
                                "UPDATE session_ledger_rows SET last_error = ?1 WHERE row_id = ?2",
                                params![row.last_error, row.row_id],
                            )?;
                            changed = true;
                        }
                    }
                } else if row.end_state == SessionEndState::AppQuit || row.withdrawn {
                    if settled {
                        tx.commit()?;
                    }
                    return Ok((true, false));
                } else {
                    let deliberate = row.closed_by.is_some_and(is_deliberate_close);
                    let observed = facts.reaped || signal.is_some();
                    let unknown = (!observed && !deliberate)
                        || (facts.ended_by_gitpulse && error.is_some() && !deliberate);
                    if unknown {
                        row.end_state = SessionEndState::Lost;
                        row.last_error = Some(error.unwrap_or(UNOBSERVED_EXIT).to_owned());
                        ensure_agy_fallback(&mut row);
                    } else if facts.ended_by_gitpulse || !observed {
                        row.end_state = SessionEndState::ExitedClean;
                        row.withdrawn = true;
                    } else if let Some(sig) = signal {
                        row.end_state = SessionEndState::ExitedSignal;
                        row.signal = Some(sig.to_owned());
                        ensure_agy_fallback(&mut row);
                    } else {
                        row.end_state = SessionEndState::ExitedClean;
                    }
                    row.ended_at = Some(now);
                    row.exit_code = facts.exit_code;
                    tx.execute(
                        "UPDATE session_ledger_rows
                         SET end_state = ?1,
                             withdrawn = ?2,
                             ended_at = ?3,
                             exit_code = ?4,
                             signal = ?5,
                             last_error = ?6,
                             native_id = ?7
                         WHERE row_id = ?8",
                        params![
                            end_state_to_str(row.end_state),
                            i64::from(row.withdrawn),
                            row.ended_at.map(|v| v as i64),
                            row.exit_code,
                            row.signal,
                            row.last_error,
                            row.native_id,
                            row.row_id,
                        ],
                    )?;
                    changed = true;
                }

                if let Some((id, deliberate, why)) = reopen {
                    changed |= if deliberate {
                        confirm_reopen_tx(&tx, &id)?
                    } else {
                        fail_reopen_tx(&tx, &id, &why)?
                    };
                }
                if changed || settled {
                    tx.commit()?;
                }
                Ok((true, changed))
            })();
            match res {
                Ok((m, c)) => {
                    matched = m;
                    c
                }
                Err(error) => {
                    log::warn!(target: "terminal", "record_exit failed: {error}");
                    false
                }
            }
        };

        if !matched {
            // Its row is not written yet: hold the exit for `record_spawn`.
            let mut early_guard = self
                .early_exits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            early_guard.retain(|early| early.terminal_id != terminal_id);
            if early_guard.len() >= MAX_EARLY_EXITS {
                early_guard.pop_front();
            }
            early_guard.push_back(EarlyExit {
                terminal_id: terminal_id.to_owned(),
                ended_by_gitpulse: facts.ended_by_gitpulse,
                exit_code: facts.exit_code,
                signal: signal.map(str::to_owned),
                error: error.map(str::to_owned),
                reaped: facts.reaped,
            });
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
        let now = now_ms();
        let mut elsewhere: HashMap<String, &'static str> = HashMap::new();
        let count = {
            let mut guard = self
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let res = (|| -> rusqlite::Result<usize> {
                let tx = guard.transaction()?;
                let mut count = 0usize;
                // A reopen that outlived the window before the crash is confirmed; one
                // that did not, and is no longer live, fails below and the old offer
                // stands, so exactly one row offers the conversation either way.
                if settle_reopens_tx(&tx, now)? {
                    count += 1;
                }
                let running_rows: Vec<(String, Option<String>, String, Option<String>)> = {
                    let mut stmt = tx.prepare(
                        "SELECT row_id, terminal_id, launcher, native_id
                         FROM session_ledger_rows
                         WHERE kind = 'valid' AND withdrawn = 0 AND end_state = 'running'
                         ORDER BY seq ASC",
                    )?;
                    let rows = stmt
                        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                        .filter_map(Result::ok)
                        .collect();
                    rows
                };
                for (row_id, terminal_id, launcher, native_id) in running_rows {
                    let still_alive = terminal_id
                        .as_deref()
                        .is_some_and(|id| live_terminal_ids.contains(id));
                    if still_alive {
                        continue;
                    }
                    if let Some(id) = terminal_id.as_deref() {
                        if foreign.held.contains(id) {
                            elsewhere.insert(id.to_owned(), OLDER_HOST_REASON);
                            continue;
                        }
                        if foreign.unverified {
                            elsewhere.insert(id.to_owned(), UNVERIFIED_HOST_REASON);
                            continue;
                        }
                    }
                    let next_native = if launcher == "agy" && native_id.is_none() {
                        Some(terminal_command::AGY_CONTINUE_SENTINEL.to_owned())
                    } else {
                        native_id
                    };
                    tx.execute(
                        "UPDATE session_ledger_rows
                         SET end_state = 'lost', ended_at = ?1, native_id = ?2
                         WHERE row_id = ?3",
                        params![now as i64, next_native, row_id],
                    )?;
                    count += 1;
                }
                if settle_reopens_tx(&tx, now)? {
                    count += 1;
                }
                if count > 0 {
                    tx.commit()?;
                }
                Ok(count)
            })();
            match res {
                Ok(n) => n,
                Err(error) => {
                    log::warn!(target: "terminal", "reconcile_startup_with failed: {error}");
                    0
                }
            }
        };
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
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let res = (|| -> rusqlite::Result<bool> {
            let tx = guard.transaction()?;
            let deleted = tx.execute(
                "DELETE FROM session_ledger_rows
                 WHERE row_id = ?1 AND kind IN ('corrupt', 'unsupported_version')",
                params![row_id],
            )?;
            let updated = tx.execute(
                "UPDATE session_ledger_rows
                 SET withdrawn = 1, last_error = NULL
                 WHERE row_id = ?1 AND kind = 'valid' AND withdrawn = 0",
                params![row_id],
            )?;
            let changed = deleted > 0 || updated > 0;
            if changed {
                tx.commit()?;
            }
            Ok(changed)
        })();
        match res {
            Ok(changed) => changed,
            Err(error) => {
                log::warn!(target: "terminal", "dismiss failed: {error}");
                false
            }
        }
    }

    /// Attaches a per-row error when Reopen fails (e.g., gone `cwd`) without
    /// withdrawing the row so it stays listed (`S2-03`).
    pub fn record_reopen_failure(&self, row_id: &str, error: String) -> Option<SessionLedgerOffer> {
        let mut guard = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let row = (|| -> rusqlite::Result<Option<StoredRow>> {
            let tx = guard.transaction()?;
            let updated = tx.execute(
                "UPDATE session_ledger_rows
                 SET last_error = ?1
                 WHERE kind = 'valid' AND row_id = ?2 AND withdrawn = 0",
                params![error, row_id],
            )?;
            if updated == 0 {
                return Ok(None);
            }
            let row = load_entry_by_row_id_tx(&tx, row_id)?;
            tx.commit()?;
            match row {
                Some(Entry::Valid(r)) => Ok(Some(*r)),
                _ => Ok(None),
            }
        })()
        .unwrap_or(None)?;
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
        let mut guard = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = {
            let tx = guard
                .transaction()
                .map_err(|e| format!("session ledger transaction failed: {e}"))?;
            load_entry_by_row_id_tx(&tx, row_id)
                .map_err(|e| format!("session ledger lookup failed: {e}"))?
        };
        let Some(entry) = entry else {
            return Err(format!("Session ledger row {row_id:?} was not found."));
        };
        match entry {
            Entry::Corrupt {
                row_id: id, detail, ..
            }
            | Entry::UnsupportedVersion {
                row_id: id, detail, ..
            } => Ok(SessionReopenCheck {
                offer: project_corrupt_row(&id, &detail),
            }),
            Entry::Valid(mut row) if !row.withdrawn => {
                let check = conversation::check_session_resumability_with(
                    &row.launcher,
                    row.native_id.as_deref(),
                    Path::new(&row.cwd),
                    |prov, sid| probe(prov, sid),
                );
                let mut dirty = false;
                if !check.resumable {
                    if row.last_error != check.reason {
                        row.last_error = check.reason.clone();
                        dirty = true;
                    }
                } else if row.last_error.take().is_some() {
                    dirty = true;
                }
                if dirty {
                    let _ = guard.execute(
                        "UPDATE session_ledger_rows SET last_error = ?1 WHERE row_id = ?2",
                        params![row.last_error, row.row_id],
                    );
                }
                Ok(SessionReopenCheck {
                    offer: project_valid_row_with_status(&row, check),
                })
            }
            Entry::Valid(_) => Err(format!("Session ledger row {row_id:?} was not found.")),
        }
    }

    /// Verifies right now whether `row_id` can be reopened against real disk
    /// transcripts and checkout paths.
    pub fn check_reopen(&self, row_id: &str) -> Result<SessionReopenCheck, String> {
        let configs = conversation::claude_config_dirs();
        let agy_homes = conversation::antigravity_homes();
        self.check_reopen_with(row_id, |provider, sid| {
            probe_with_dirs(&configs, &agy_homes, provider, sid)
        })
    }

    /// Projects the durable ledger with an injected transcript probe (for tests).
    pub(crate) fn view_with<F>(&self, mut probe: F) -> SessionLedgerView
    where
        F: FnMut(&str, &str) -> conversation::Transcript,
    {
        // Fast path: only take the writer lock if any row has an unconfirmed reopen.
        let has_unconfirmed = self.with_reader(|conn| {
            conn.query_row(
                "SELECT 1 FROM session_ledger_rows
                 WHERE kind = 'valid' AND resume_unconfirmed = 1
                 LIMIT 1",
                [],
                |_| Ok(true),
            )
            .optional()
            .unwrap_or(None)
            .unwrap_or(false)
        });
        if has_unconfirmed {
            let mut guard = self
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Ok(tx) = guard.transaction() {
                if matches!(settle_reopens_tx(&tx, now_ms()), Ok(true)) {
                    let _ = tx.commit();
                }
            };
        }

        let entries = self.with_reader(load_all_entries_conn);
        let load_error = self
            .load_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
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
        // Cache repeated (provider, session_id) transcript filesystem probes within one view build.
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

    /// Projects the durable ledger against live transcript directories on disk.
    pub fn view(&self) -> SessionLedgerView {
        let configs = conversation::claude_config_dirs();
        let agy_homes = conversation::antigravity_homes();
        self.view_with(|provider, sid| probe_with_dirs(&configs, &agy_homes, provider, sid))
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
        self.with_reader(load_all_entries_conn)
            .into_iter()
            .map(|entry| match entry {
                Entry::Valid(r) => (r.row_id, r.end_state, r.withdrawn),
                Entry::Corrupt { row_id, .. } | Entry::UnsupportedVersion { row_id, .. } => {
                    (row_id, SessionEndState::Unreadable, false)
                }
            })
            .collect()
    }
}

const SESSION_LEDGER_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS session_ledger_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS session_ledger_rows (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    row_id TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL CHECK (kind IN ('valid', 'corrupt', 'unsupported_version')),
    terminal_id TEXT,
    v INTEGER NOT NULL,
    launcher TEXT NOT NULL DEFAULT '',
    native_id TEXT,
    repo_path TEXT NOT NULL DEFAULT '',
    start_dir TEXT,
    cwd TEXT NOT NULL DEFAULT '',
    mode TEXT,
    started_at INTEGER NOT NULL DEFAULT 0,
    ended_at INTEGER,
    end_state TEXT NOT NULL DEFAULT 'running',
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
    raw_line TEXT,
    detail TEXT
);

CREATE INDEX IF NOT EXISTS idx_session_ledger_terminal_seq
    ON session_ledger_rows (terminal_id, seq DESC)
    WHERE terminal_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_session_ledger_row_id
    ON session_ledger_rows (row_id);
";

fn resolve_ledger_paths(path: PathBuf) -> (PathBuf, Option<PathBuf>) {
    if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
        let db_path = path.with_extension("sqlite");
        (db_path, Some(path))
    } else {
        let legacy = path.parent().map(|dir| dir.join(SESSION_LEDGER_FILE));
        (path, legacy)
    }
}

fn open_in_memory_sqlite() -> rusqlite::Result<Connection> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch(SESSION_LEDGER_SCHEMA)?;
    Ok(conn)
}

fn check_regular_non_symlink(path: &Path) -> Result<(), String> {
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
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("could not stat {}: {error}", path.display())),
    }
}

fn sqlite_sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn open_sqlite_pair(db_path: &Path) -> Result<(Connection, Connection), String> {
    let Some(parent) = db_path.parent() else {
        return Err("session ledger path has no parent directory".into());
    };
    ensure_private_dir(parent)?;
    check_regular_non_symlink(db_path)?;
    check_regular_non_symlink(&sqlite_sidecar_path(db_path, "-wal"))?;
    check_regular_non_symlink(&sqlite_sidecar_path(db_path, "-shm"))?;

    // Pre-create and enforce 0o600 permissions BEFORE opening any SQLite
    // connection so we never close a file descriptor after WAL fcntl locks are
    // acquired. SQLite's -wal and -shm files inherit the database file's mode.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if fs::symlink_metadata(db_path).is_err() {
            let file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(db_path)
                .map_err(|e| format!("create session ledger {}: {e}", db_path.display()))?;
            drop(file);
        }
        fs::set_permissions(db_path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod session ledger {}: {e}", db_path.display()))?;
    }

    let writer = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open session ledger {}: {e}", db_path.display()))?;
    writer
        .busy_timeout(Duration::from_secs(5))
        .map_err(|e| format!("busy_timeout: {e}"))?;
    crate::engine::sqlite_wal::enter_wal(&writer, crate::engine::sqlite_wal::LEDGER_WAL_PATIENCE)
        .map_err(|e| format!("journal_mode WAL: {e}"))?;
    writer
        .pragma_update(None, "synchronous", "NORMAL")
        .map_err(|e| format!("synchronous NORMAL: {e}"))?;
    writer
        .pragma_update(None, "temp_store", "MEMORY")
        .map_err(|e| format!("temp_store MEMORY: {e}"))?;
    writer
        .execute_batch(SESSION_LEDGER_SCHEMA)
        .map_err(|e| format!("init session ledger schema: {e}"))?;

    let reader = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open session ledger reader {}: {e}", db_path.display()))?;
    reader
        .busy_timeout(Duration::from_secs(5))
        .map_err(|e| format!("reader busy_timeout: {e}"))?;
    reader
        .pragma_update(None, "query_only", true)
        .map_err(|e| format!("reader query_only: {e}"))?;
    reader
        .pragma_update(None, "temp_store", "MEMORY")
        .map_err(|e| format!("reader temp_store: {e}"))?;

    Ok((writer, reader))
}

/// Imports a legacy `terminal-sessions.v1.jsonl` file once into SQLite and
/// archives the legacy file only after a verified commit.
fn migrate_legacy_jsonl_if_present(
    writer: &mut Connection,
    legacy_path: &Path,
    archive: Option<&RotatingJsonl>,
) -> Result<(), String> {
    match fs::symlink_metadata(legacy_path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        _ => {}
    }
    let (entries, mut evicted) = load_entries(legacy_path)?;
    let stamp = format!("{}-{}", now_ms(), TMP_SEQ.fetch_add(1, Ordering::Relaxed));
    let extra_evicted = (|| -> rusqlite::Result<Vec<Entry>> {
        let tx = writer.transaction()?;
        for entry in &entries {
            insert_entry_tx(&tx, entry)?;
        }
        let extra = enforce_bound_tx(&tx)?;
        tx.execute(
            "INSERT OR REPLACE INTO session_ledger_meta (key, value)
             VALUES ('migrated_from_jsonl_stamp', ?1)",
            params![stamp],
        )?;
        tx.commit()?;
        Ok(extra)
    })()
    .map_err(|e| format!("migrate legacy session ledger into SQLite: {e}"))?;

    // Verify the commit actually landed before archiving the legacy file.
    let verified: Option<String> = writer
        .query_row(
            "SELECT value FROM session_ledger_meta WHERE key = 'migrated_from_jsonl_stamp'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("verify legacy migration commit: {e}"))?;
    if verified.as_deref() != Some(stamp.as_str()) {
        return Err("legacy session ledger migration commit verification failed".into());
    }

    evicted.extend(extra_evicted);
    archive_evicted(archive, &evicted);

    // Archive the legacy JSONL file only after verified commit.
    if let Some(parent) = legacy_path.parent() {
        let file_name = legacy_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(SESSION_LEDGER_FILE);
        let mut archived_path = parent.join(format!("{file_name}.migrated"));
        if fs::symlink_metadata(&archived_path).is_ok() {
            archived_path = parent.join(format!("{file_name}.migrated.{stamp}"));
        }
        if let Err(error) = fs::rename(legacy_path, &archived_path) {
            log::warn!(
                target: "terminal",
                "could not archive migrated legacy ledger {}: {error}",
                legacy_path.display()
            );
        }
    }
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

fn str_to_end_state(raw: &str) -> SessionEndState {
    match raw {
        "running" => SessionEndState::Running,
        "exited_clean" => SessionEndState::ExitedClean,
        "exited_signal" => SessionEndState::ExitedSignal,
        "app_quit" => SessionEndState::AppQuit,
        "lost" => SessionEndState::Lost,
        "unreadable" => SessionEndState::Unreadable,
        _ => SessionEndState::Lost,
    }
}

fn encode_kill_origin(origin: KillOrigin) -> String {
    serde_json::to_value(origin)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unspecified".to_owned())
}

fn decode_kill_origin(raw: Option<String>) -> Option<KillOrigin> {
    let s = raw?;
    serde_json::from_value(serde_json::Value::String(s)).ok()
}

fn insert_entry_tx(tx: &Transaction<'_>, entry: &Entry) -> rusqlite::Result<()> {
    match entry {
        Entry::Valid(row) => {
            tx.execute(
                "INSERT OR IGNORE INTO session_ledger_rows (
                    row_id, kind, terminal_id, v, launcher, native_id, repo_path,
                    start_dir, cwd, mode, started_at, ended_at, end_state, signal,
                    exit_code, last_error, title, title_pinned, withdrawn, closed_by,
                    protected, resume_unconfirmed, resumes_row_id, parent_row_id,
                    raw_line, detail
                 ) VALUES (
                    ?1, 'valid', ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                    ?14, ?15, ?16, ?17, ?18, ?19,
                    ?20, ?21, ?22, ?23,
                    NULL, NULL
                 )",
                params![
                    row.row_id,
                    row.terminal_id,
                    i64::from(row.v),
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
                    row.closed_by.map(encode_kill_origin),
                    i64::from(row.protected),
                    i64::from(row.resume_unconfirmed),
                    row.resumes_row_id,
                    row.parent_row_id,
                ],
            )?;
        }
        Entry::Corrupt {
            row_id,
            raw_line,
            detail,
        } => {
            tx.execute(
                "INSERT OR IGNORE INTO session_ledger_rows (
                    row_id, kind, v, end_state, raw_line, detail
                 ) VALUES (?1, 'corrupt', 0, 'unreadable', ?2, ?3)",
                params![row_id, raw_line, detail],
            )?;
        }
        Entry::UnsupportedVersion {
            row_id,
            version,
            raw_line,
            detail,
        } => {
            tx.execute(
                "INSERT OR IGNORE INTO session_ledger_rows (
                    row_id, kind, v, end_state, raw_line, detail
                 ) VALUES (?1, 'unsupported_version', ?2, 'unreadable', ?3, ?4)",
                params![row_id, i64::from(*version), raw_line, detail],
            )?;
        }
    }
    Ok(())
}

fn entry_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    let kind: String = row.get(1)?;
    let row_id: String = row.get(0)?;
    match kind.as_str() {
        "corrupt" => Ok(Entry::Corrupt {
            row_id,
            raw_line: row.get::<_, Option<String>>(24)?.unwrap_or_default(),
            detail: row.get::<_, Option<String>>(25)?.unwrap_or_default(),
        }),
        "unsupported_version" => Ok(Entry::UnsupportedVersion {
            row_id,
            version: u32::try_from(row.get::<_, i64>(3)?).unwrap_or(u32::MAX),
            raw_line: row.get::<_, Option<String>>(24)?.unwrap_or_default(),
            detail: row.get::<_, Option<String>>(25)?.unwrap_or_default(),
        }),
        _ => {
            let end_state_str: String = row.get(12)?;
            let started_at_i64: i64 = row.get(10)?;
            let ended_at_i64: Option<i64> = row.get(11)?;
            Ok(Entry::Valid(Box::new(StoredRow {
                v: u32::try_from(row.get::<_, i64>(3)?).unwrap_or(LEDGER_SCHEMA_VERSION),
                row_id,
                terminal_id: row.get(2)?,
                launcher: row.get(4)?,
                native_id: row.get(5)?,
                repo_path: row.get(6)?,
                start_dir: row.get(7)?,
                cwd: row.get(8)?,
                mode: row.get(9)?,
                started_at: u64::try_from(started_at_i64).unwrap_or(0),
                ended_at: ended_at_i64.and_then(|v| u64::try_from(v).ok()),
                end_state: str_to_end_state(&end_state_str),
                signal: row.get(13)?,
                exit_code: row.get(14)?,
                last_error: row.get(15)?,
                title: row.get(16)?,
                title_pinned: row.get::<_, i64>(17)? != 0,
                withdrawn: row.get::<_, i64>(18)? != 0,
                closed_by: decode_kill_origin(row.get(19)?),
                protected: row.get::<_, i64>(20)? != 0,
                resume_unconfirmed: row.get::<_, i64>(21)? != 0,
                resumes_row_id: row.get(22)?,
                parent_row_id: row.get(23)?,
            })))
        }
    }
}

const SELECT_ENTRY_COLUMNS: &str = "
    row_id, kind, terminal_id, v, launcher, native_id, repo_path,
    start_dir, cwd, mode, started_at, ended_at, end_state, signal,
    exit_code, last_error, title, title_pinned, withdrawn, closed_by,
    protected, resume_unconfirmed, resumes_row_id, parent_row_id,
    raw_line, detail
";

fn load_all_entries_conn(conn: &Connection) -> Vec<Entry> {
    let sql = format!("SELECT {SELECT_ENTRY_COLUMNS} FROM session_ledger_rows ORDER BY seq ASC");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], entry_from_row) else {
        return Vec::new();
    };
    rows.filter_map(Result::ok).collect()
}

fn load_entry_by_row_id_tx(tx: &Transaction<'_>, row_id: &str) -> rusqlite::Result<Option<Entry>> {
    let sql =
        format!("SELECT {SELECT_ENTRY_COLUMNS} FROM session_ledger_rows WHERE row_id = ?1 LIMIT 1");
    tx.query_row(&sql, params![row_id], entry_from_row)
        .optional()
}

fn load_newest_valid_row_tx(
    tx: &Transaction<'_>,
    terminal_id: &str,
) -> rusqlite::Result<Option<StoredRow>> {
    let sql = format!(
        "SELECT {SELECT_ENTRY_COLUMNS}
         FROM session_ledger_rows
         WHERE kind = 'valid' AND terminal_id = ?1
         ORDER BY seq DESC
         LIMIT 1"
    );
    let entry = tx
        .query_row(&sql, params![terminal_id], entry_from_row)
        .optional()?;
    Ok(match entry {
        Some(Entry::Valid(row)) => Some(*row),
        _ => None,
    })
}

fn enforce_bound_tx(tx: &Transaction<'_>) -> rusqlite::Result<Vec<Entry>> {
    let total: i64 = tx.query_row("SELECT COUNT(*) FROM session_ledger_rows", [], |r| r.get(0))?;
    let excess = total.saturating_sub(MAX_LEDGER_ROWS as i64);
    if excess <= 0 {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {SELECT_ENTRY_COLUMNS}, seq
         FROM session_ledger_rows
         WHERE NOT (kind = 'valid' AND end_state = 'running' AND withdrawn = 0)
         ORDER BY
             CASE
                 WHEN kind = 'valid' AND withdrawn = 1 THEN 1
                 WHEN kind = 'valid' AND end_state = 'exited_clean' THEN 2
                 WHEN kind = 'corrupt' THEN 3
                 WHEN kind = 'valid' AND end_state != 'running' THEN 4
                 WHEN kind = 'unsupported_version' THEN 5
                 ELSE 6
             END ASC,
             seq ASC
         LIMIT ?1"
    );
    let to_evict: Vec<(i64, Entry)> = {
        let mut stmt = tx.prepare(&sql)?;
        let rows = stmt
            .query_map(params![excess], |row| {
                let entry = entry_from_row(row)?;
                let seq: i64 = row.get(26)?;
                Ok((seq, entry))
            })?
            .filter_map(Result::ok)
            .collect();
        rows
    };
    let mut evicted = Vec::with_capacity(to_evict.len());
    {
        let mut delete = tx.prepare_cached("DELETE FROM session_ledger_rows WHERE seq = ?1")?;
        for (seq, entry) in to_evict {
            delete.execute(params![seq])?;
            evicted.push(entry);
        }
    }
    Ok(evicted)
}

fn confirm_reopen_tx(tx: &Transaction<'_>, new_row_id: &str) -> rusqlite::Result<bool> {
    let found: Option<(Option<String>, String, Option<String>)> = tx
        .query_row(
            "SELECT resumes_row_id, launcher, native_id
             FROM session_ledger_rows
             WHERE kind = 'valid' AND row_id = ?1 AND resume_unconfirmed = 1
             LIMIT 1",
            params![new_row_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((old_id, launcher, native_id)) = found else {
        return Ok(false);
    };
    tx.execute(
        "UPDATE session_ledger_rows
         SET resume_unconfirmed = 0, resumes_row_id = NULL
         WHERE row_id = ?1",
        params![new_row_id],
    )?;
    let Some(old_id) = old_id else {
        return Ok(false);
    };
    tx.execute(
        "UPDATE session_ledger_rows
         SET withdrawn = 1, last_error = NULL
         WHERE kind = 'valid' AND row_id = ?1 AND row_id != ?2 AND withdrawn = 0",
        params![old_id, new_row_id],
    )?;
    if let Some(native) = native_id
        .as_deref()
        .filter(|n| *n != terminal_command::AGY_CONTINUE_SENTINEL)
    {
        tx.execute(
            "UPDATE session_ledger_rows
             SET withdrawn = 1, last_error = NULL
             WHERE kind = 'valid'
               AND launcher = ?1
               AND native_id = ?2
               AND end_state != 'running'
               AND row_id != ?3
               AND withdrawn = 0",
            params![launcher, native, new_row_id],
        )?;
    }
    Ok(true)
}

fn fail_reopen_tx(tx: &Transaction<'_>, new_row_id: &str, why: &str) -> rusqlite::Result<bool> {
    let old_id: Option<Option<String>> = tx
        .query_row(
            "SELECT resumes_row_id
             FROM session_ledger_rows
             WHERE kind = 'valid' AND row_id = ?1 AND resume_unconfirmed = 1
             LIMIT 1",
            params![new_row_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(old_id) = old_id else {
        return Ok(false);
    };
    tx.execute(
        "UPDATE session_ledger_rows
         SET resume_unconfirmed = 0, withdrawn = 1, last_error = ?1
         WHERE row_id = ?2",
        params![why, new_row_id],
    )?;
    let Some(old_id) = old_id else {
        return Ok(false);
    };
    tx.execute(
        "UPDATE session_ledger_rows
         SET last_error = ?1
         WHERE kind = 'valid' AND row_id = ?2 AND withdrawn = 0",
        params![why, old_id],
    )?;
    Ok(true)
}

fn settle_reopens_tx(tx: &Transaction<'_>, now: u64) -> rusqlite::Result<bool> {
    let pending: Vec<(String, bool, bool, u64)> = {
        let mut stmt = tx.prepare(
            "SELECT row_id, withdrawn, end_state, started_at
             FROM session_ledger_rows
             WHERE kind = 'valid' AND resume_unconfirmed = 1
             ORDER BY seq ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let id: String = r.get(0)?;
                let withdrawn: i64 = r.get(1)?;
                let end_state: String = r.get(2)?;
                let started_at: i64 = r.get(3)?;
                Ok((
                    id,
                    withdrawn != 0,
                    end_state == "running",
                    u64::try_from(started_at).unwrap_or(0),
                ))
            })?
            .filter_map(Result::ok)
            .collect();
        rows
    };
    let mut changed = false;
    for (id, withdrawn, running, started) in pending {
        if withdrawn || (running && now.saturating_sub(started) >= REOPEN_SURVIVAL_MS) {
            changed |= confirm_reopen_tx(tx, &id)?;
        } else if !running {
            changed |= fail_reopen_tx(
                tx,
                &id,
                "Reopen failed: the resumed session was no longer running when the app checked.",
            )?;
        }
    }
    Ok(changed)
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
    provider: &str,
    sid: &str,
) -> conversation::Transcript {
    if provider == "agy" || provider == "antigravity" {
        conversation::search_antigravity_homes(agy_homes, sid)
    } else {
        conversation::search_claude_configs(configs, sid)
    }
}

/// A row that reopened another and was withdrawn without being confirmed.
fn is_failed_reopen(row: &StoredRow) -> bool {
    row.resumes_row_id.is_some() && !row.resume_unconfirmed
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

#[cfg(test)]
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
        assert_eq!(reloaded.stored_row_count(), MAX_LEDGER_ROWS);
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
        assert_eq!(ledger.stored_row_count(), MAX_LEDGER_ROWS);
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

    #[test]
    fn batched_listing_metadata_resolves_16_sessions_in_one_lookup_with_zero_full_rewrites() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        let ledger = SessionLedger::open(&db_path);
        for i in 0..16 {
            let tid = format!("term-{i:02}");
            ledger.record_spawn(spawn_spec(&tid, "claude", Some(UUID_1), &repo, None));
            if i % 4 == 0 {
                assert_eq!(
                    ledger.set_title(&tid, Some(&format!("Pinned {i}")), true),
                    (true, false)
                );
            }
            if i % 3 == 0 {
                assert!(ledger.set_protected(&tid, true));
            }
        }

        let before = ledger.stats();
        let queries: Vec<(String, Option<String>)> = (0..16)
            .map(|i| (format!("term-{i:02}"), Some(format!("⠋ Working {i}"))))
            .collect();
        let query_refs: Vec<(&str, Option<&str>)> = queries
            .iter()
            .map(|(id, title)| (id.as_str(), title.as_deref()))
            .collect();

        let resolved = ledger.resolve_listing_metadata(&query_refs);
        let after = ledger.stats();

        assert_eq!(resolved.len(), 16);
        assert_eq!(
            after.batch_lookups - before.batch_lookups,
            1,
            "16 sessions must resolve in exactly 1 batched lookup"
        );
        assert_eq!(
            after.full_file_rewrites, 0,
            "SQLite ledger must perform 0 full-file rewrites"
        );

        for (i, meta) in resolved.iter().enumerate() {
            assert_eq!(meta.protected, i % 3 == 0);
            if i % 4 == 0 {
                assert_eq!(
                    meta.title.as_deref(),
                    Some(format!("Pinned {i}")).as_deref()
                );
            } else {
                assert_eq!(
                    meta.title.as_deref(),
                    Some(format!("Working {i}")).as_deref()
                );
            }
        }

        // Unpinned titles persisted as single-row updates and survive reload.
        drop(ledger);
        let reopened = SessionLedger::open(&db_path);
        assert_eq!(
            reopened.resolved_title_for_terminal("term-01", None),
            Some("Working 1".into())
        );
        assert_eq!(
            reopened.resolved_title_for_terminal("term-00", Some("ignored")),
            Some("Pinned 0".into())
        );
    }

    #[test]
    fn legacy_jsonl_migration_preserves_valid_pinned_corrupt_and_unsupported_rows() {
        let dir = tempfile::tempdir().unwrap();
        let legacy_path = dir.path().join(SESSION_LEDGER_FILE);
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let repo_str = repo.to_string_lossy().into_owned();

        let valid_row = StoredRow {
            v: LEDGER_SCHEMA_VERSION,
            row_id: "row-valid-1".into(),
            terminal_id: Some("term-valid-1".into()),
            launcher: "claude".into(),
            native_id: Some(UUID_1.into()),
            repo_path: repo_str.clone(),
            start_dir: Some(repo_str.clone()),
            cwd: repo_str.clone(),
            mode: Some("default".into()),
            started_at: 1_700_000_000_000,
            ended_at: Some(1_700_000_001_000),
            end_state: SessionEndState::AppQuit,
            signal: None,
            exit_code: None,
            last_error: None,
            title: Some("Valid Session".into()),
            title_pinned: false,
            withdrawn: false,
            closed_by: None,
            protected: false,
            resume_unconfirmed: false,
            resumes_row_id: None,
            parent_row_id: None,
        };
        let pinned_row = StoredRow {
            v: LEDGER_SCHEMA_VERSION,
            row_id: "row-pinned-1".into(),
            terminal_id: Some("term-pinned-1".into()),
            launcher: "agy".into(),
            native_id: Some(UUID_2.into()),
            repo_path: repo_str.clone(),
            start_dir: Some(repo_str.clone()),
            cwd: repo_str,
            mode: None,
            started_at: 1_700_000_002_000,
            ended_at: None,
            end_state: SessionEndState::Running,
            signal: None,
            exit_code: None,
            last_error: None,
            title: Some("Pinned Name".into()),
            title_pinned: true,
            withdrawn: false,
            closed_by: None,
            protected: true,
            resume_unconfirmed: false,
            resumes_row_id: None,
            parent_row_id: None,
        };
        let corrupt_line = "{not valid json at all";
        let future_line = r#"{"v":2,"row_id":"row-future-9","launcher":"claude","repo_path":"/repo","cwd":"/repo","started_at":1,"end_state":"app_quit","extra":"preserved"}"#;

        let payload = format!(
            "{}\n{}\n{}\n{}\n",
            serde_json::to_string(&valid_row).unwrap(),
            serde_json::to_string(&pinned_row).unwrap(),
            corrupt_line,
            future_line
        );
        fs::write(&legacy_path, payload).unwrap();

        let ledger = SessionLedger::open(&legacy_path);
        // Legacy file is archived only after verified SQLite commit.
        assert!(
            !legacy_path.exists(),
            "legacy JSONL file should be archived after verified migration"
        );
        assert!(
            dir.path()
                .join(format!("{SESSION_LEDGER_FILE}.migrated"))
                .exists(),
            "archived legacy JSONL file must exist"
        );
        assert!(db_path.exists(), "SQLite database file must be created");

        // All 4 rows imported without dropping corrupt or unsupported-version rows.
        assert_eq!(ledger.stored_row_count(), 4);
        let view = ledger.view_with(|_, _| Transcript::Found);
        assert_eq!(view.unreadable_count, 2, "corrupt + unsupported v2 rows");
        assert_eq!(view.reopenable_count, 1, "app_quit valid row is reopenable");
        assert!(view
            .offers
            .iter()
            .any(|o| o.row_id == "row-valid-1" && o.title.as_deref() == Some("Valid Session")));
        assert!(view
            .offers
            .iter()
            .any(|o| o.end_state == SessionEndState::Unreadable
                && o.last_error
                    .as_deref()
                    .is_some_and(|e| e.contains("newer Waylode"))));

        // Pinned running row preserved title_pinned + protected.
        assert!(ledger.is_protected("term-pinned-1"));
        assert_eq!(
            ledger.resolved_title_for_terminal("term-pinned-1", Some("osc override")),
            Some("Pinned Name".into())
        );

        // Reopening SQLite directly yields identical view without duplicating rows.
        drop(ledger);
        let reopened = SessionLedger::open(&db_path);
        assert_eq!(reopened.stored_row_count(), 4);
        assert_eq!(reopened.view_with(|_, _| Transcript::Found), view);
    }

    #[test]
    fn concurrent_brief_protection_spawn_and_title_updates_do_not_starve_or_lose_writes() {
        use std::sync::Arc;
        use std::thread;

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(SESSION_LEDGER_DB_FILE);
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        let ledger = Arc::new(SessionLedger::open(&db_path));
        for i in 0..8 {
            let tid = format!("term-c-{i}");
            ledger.record_spawn(spawn_spec(&tid, "claude", Some(UUID_1), &repo, None));
            if i % 2 == 0 {
                ledger.set_protected(&tid, true);
            }
        }

        let l_titles = Arc::clone(&ledger);
        let t_titles = thread::spawn(move || {
            for round in 0..25 {
                for i in 0..8 {
                    let tid = format!("term-c-{i}");
                    l_titles.set_title(&tid, Some(&format!("Frame {round}-{i}")), false);
                }
            }
        });

        let l_readers = Arc::clone(&ledger);
        let t_readers = thread::spawn(move || {
            for _ in 0..40 {
                for i in 0..8 {
                    let tid = format!("term-c-{i}");
                    let brief = l_readers.brief(&tid).expect("existing session brief");
                    assert_eq!(brief.protected, i % 2 == 0);
                    assert_eq!(l_readers.is_protected(&tid), i % 2 == 0);
                }
            }
        });

        let l_spawner = Arc::clone(&ledger);
        let repo_spawn = repo.clone();
        let t_spawner = thread::spawn(move || {
            for i in 0..8 {
                let tid = format!("term-new-{i}");
                l_spawner.record_spawn(spawn_spec(&tid, "claude", Some(UUID_2), &repo_spawn, None));
            }
        });

        t_titles.join().unwrap();
        t_readers.join().unwrap();
        t_spawner.join().unwrap();

        for i in 0..8 {
            assert!(
                ledger.brief(&format!("term-new-{i}")).is_some(),
                "concurrent spawn {i} must persist"
            );
            assert_eq!(
                ledger.resolved_title_for_terminal(&format!("term-c-{i}"), None),
                Some(format!("Frame 24-{i}"))
            );
        }
    }

    #[test]
    fn sqlite_store_enables_wal_normal_synchronous_and_private_permissions() {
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

        {
            let conn = ledger.writer.lock().unwrap();
            let journal_mode: String = conn
                .pragma_query_value(None, "journal_mode", |r| r.get(0))
                .unwrap();
            assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
            let synchronous: i64 = conn
                .pragma_query_value(None, "synchronous", |r| r.get(0))
                .unwrap();
            assert_eq!(synchronous, 1, "PRAGMA synchronous must be NORMAL (1)");
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::symlink_metadata(&db_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "SQLite DB file must be 0o600");
        }

        // mark_app_quit checkpoints WAL (TRUNCATE) cleanly.
        assert_eq!(ledger.mark_app_quit(), 1);
    }
}
