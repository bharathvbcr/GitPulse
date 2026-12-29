// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use log::{Level, LevelFilter, Log, Metadata, Record};
use serde::Serialize;
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

thread_local! {
    /// Whether this thread is inside the logger, holding its locks.
    static INSIDE_LOGGER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks this thread as inside the logger until dropped.
///
/// A panic raised while the logger holds its ring or file lock runs the panic
/// hook on the same thread, and the hook logs through those same locks. A std
/// `Mutex` is not re-entrant, so that thread would wait on itself forever — a
/// crash turned into a hang with nothing recorded. The nested entry is dropped
/// and counted instead, and [`PersistedLog`] says so.
struct InsideLogger {
    outermost: bool,
}

impl InsideLogger {
    fn enter() -> Self {
        let outermost = !INSIDE_LOGGER.with(|inside| inside.replace(true));
        Self { outermost }
    }

    fn nested(&self) -> bool {
        !self.outermost
    }
}

impl Drop for InsideLogger {
    fn drop(&mut self) {
        if self.outermost {
            INSIDE_LOGGER.with(|inside| inside.set(false));
        }
    }
}

/// The marker writers belong to every build, the dialog and the send path only
/// to the app (the headless binaries link the library without its commands),
/// so the half the commands use is unused there.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub(crate) mod crash;
pub(crate) mod forward;
pub(crate) mod performance;
pub(crate) mod retention;

pub use forward::{ForwardOutcome, FrontendLogEntry};
pub use retention::{start_log_pruner, LogFileInfo, LogFilesReport, LogPruneSummary};

pub const MAX_LOG_ENTRIES: usize = 1000;
const TAIL_MAX_LINES: usize = 500;
const DEFAULT_TAIL_LINES: usize = 200;
/// A single hostile error must not consume the whole ring, file generation,
/// IPC response, or clipboard report. Measured in UTF-8 bytes because that is
/// what the file and IPC payload actually pay for.
const MAX_LOG_ENTRY_BYTES: usize = 32 * 1024;
const LOG_TRUNCATION_MARKER: &str = " … log entry truncated … ";

/// Directory override for the durable log.
///
/// Also the only way a binary outside [`LOGGED_BINARIES`] gets a file at all,
/// which is what keeps a test run from writing into the real log directory.
pub const LOG_DIR_ENV: &str = "WAYLODE_LOG_DIR";
pub const LEGACY_LOG_DIR_ENV: &str = "GITPULSE_LOG_DIR";

/// Size at which the live log rotates into a dated archive. Rotation also
/// happens when the day changes, so a file never mixes two UTC days; how many
/// archives are kept, and for how long, is [`retention`]'s decision.
const LOG_FILE_MAX_BYTES: u64 = 2 * 1_048_576;

/// Overrides the level the logger starts at, for every binary:
/// `error`, `warn`, `info`, `debug` or `trace`.
pub const LOG_LEVEL_ENV: &str = "WAYLODE_LOG_LEVEL";
pub const LEGACY_LOG_LEVEL_ENV: &str = "GITPULSE_LOG_LEVEL";
/// Independent processes can queue behind several short-lived owners during
/// startup. Give that burst time to drain while retaining a hard I/O admission
/// ceiling; this does not extend the separate 100 ms stderr mirror budget.
const GENERATION_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// The shipped binaries, each of which writes its own durable log.
///
/// The file is named from `current_exe()`, so without this gate every `cargo
/// test` binary would drop a log into the user's real log directory. Unknown
/// stems fail closed and get no file; [`LOG_DIR_ENV`] opts anything in.
const LOGGED_BINARIES: [&str; 7] = [
    "waylode",
    "wayloded",
    "waylode-mcp",
    "waylode-hook",
    "waylode-ptyd",
    "waylode-worktree",
    "wl",
];

/// Lines of panic backtrace kept.
///
/// A capture can run to a hundred frames of runtime scaffolding, and the bug
/// is at the top. Bounded so one panic cannot flush the ring it is being
/// written into — and the elision is announced, because a stack that stops
/// early looks exactly like a stack that ended.
const PANIC_BACKTRACE_LINES: usize = 40;

type Entries = Arc<Mutex<VecDeque<(Level, String)>>>;

/// The durable log's own account of itself.
///
/// `lines` being empty is not the same fact as there being no log, and neither
/// is the same as a log that could not be written — a reader given only the
/// lines would present all three as a quiet session. `path` and `degraded`
/// are what let the report say which of the three it is.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PersistedLog {
    /// The live log file, or empty when this binary keeps none.
    pub path: String,
    /// Tail of the durable record, oldest first, spanning both generations.
    pub lines: Vec<String>,
    /// Why the record is incomplete, when it is. `None` means the sink has
    /// accepted every line it was given.
    pub degraded: Option<String>,
}

impl PersistedLog {
    /// The answer for a binary that keeps no durable log. Stated, not implied
    /// by an empty `lines`.
    fn unavailable(reason: &str) -> Self {
        Self {
            path: String::new(),
            lines: Vec::new(),
            degraded: Some(reason.to_string()),
        }
    }
}

/// Mutable half of the file sink.
struct SinkState {
    /// `None` once opening or writing has failed; `degraded` says why.
    file: Option<File>,
    /// Bytes written to the live generation, for the rotation bound.
    bytes: u64,
    degraded: Option<String>,
    /// The disk mirror is off for good: rotation failed (the existing record
    /// is preserved, never truncated through a possibly substituted link), or
    /// opening/writing failed [`MAX_CONSECUTIVE_FAILURES`] times running.
    /// Contention on the generation lock is not this: it drops the one line
    /// that met it (`dropped`) and nothing more.
    retired: bool,
    /// Lines dropped because the generation lock stayed busy, or the disk
    /// refused the write, or the sink was backing off from a refusal.
    dropped: u64,
    /// Opens or writes that failed since the last one that succeeded.
    failures: u32,
    /// While set and in the future, lines are dropped without touching the
    /// disk: a full or failing disk is not hammered once per log line.
    retry_at: Option<std::time::Instant>,
    /// What the last failure was, so lines dropped while backing off still
    /// report why.
    cause: String,
    /// The session's start marker has not been written yet and goes in ahead
    /// of the first line that is ([`FileSink::open_marked_on_first_line`]).
    marker_owed: bool,
    /// Next writes that fail as if the disk refused them.
    #[cfg(test)]
    inject_write_errors: u32,
}

/// Consecutive open/write failures after which the sink is retired. A
/// transient ENOSPC or EIO clears within the backoff ladder; one that outlasts
/// it (about two minutes at [`WRITE_BACKOFF_CAP`]) is a persistent condition.
const MAX_CONSECUTIVE_FAILURES: u32 = 8;
const WRITE_BACKOFF_BASE: std::time::Duration = std::time::Duration::from_millis(250);
const WRITE_BACKOFF_CAP: std::time::Duration = std::time::Duration::from_secs(30);

impl SinkState {
    /// Records that this line could not reach the disk. The line is dropped
    /// and counted; the next attempt waits out an exponential backoff, and
    /// only a run of [`MAX_CONSECUTIVE_FAILURES`] retires the sink.
    fn note_failure(&mut self, cause: String) {
        self.file = None;
        self.dropped = self.dropped.saturating_add(1);
        self.failures = self.failures.saturating_add(1);
        self.cause = cause;
        if self.failures >= MAX_CONSECUTIVE_FAILURES {
            self.retired = true;
            self.retry_at = None;
            self.degraded = Some(format!(
                "{}; disk log disabled after {} consecutive failures; {} log line(s) dropped",
                self.cause, self.failures, self.dropped
            ));
            return;
        }
        let shift = (self.failures - 1).min(16);
        let wait = WRITE_BACKOFF_BASE
            .saturating_mul(1u32 << shift)
            .min(WRITE_BACKOFF_CAP);
        self.retry_at = Some(std::time::Instant::now() + wait);
        self.degraded = Some(format!(
            "{}; {} log line(s) dropped",
            self.cause, self.dropped
        ));
    }

    fn note_success(&mut self) {
        self.failures = 0;
        self.retry_at = None;
    }
}

/// Append-only mirror of the ring, on disk.
///
/// The ring alone answers "what happened" only for a process that is still
/// alive to be asked. The panic hook's own entry was the clearest casualty:
/// it was recorded into memory and then lost with the process that recorded
/// it. Every line therefore reaches the file synchronously, before the
/// process has a chance to die, and the file outlives it.
struct FileSink {
    current: PathBuf,
    state: Mutex<SinkState>,
    release_error: Mutex<Option<String>>,
    /// Epoch seconds. A field rather than a call so rotation, which is decided
    /// by the calendar, can be tested without waiting for midnight.
    clock: fn() -> u64,
}

/// Unlock explicitly: closing one descriptor does not release a file lock
/// while a fork/dup retains the same open file description. Release failures
/// are recorded outside the sink mutex, which the owner may already hold.
struct GenerationLock<'a> {
    file: File,
    release_error: &'a Mutex<Option<String>>,
}

impl std::ops::Deref for GenerationLock<'_> {
    type Target = File;
    fn deref(&self) -> &File {
        &self.file
    }
}

impl Drop for GenerationLock<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.file.unlock() {
            *self
                .release_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner) =
                Some(format!("log generation unlock failed: {error}"));
        }
    }
}

impl FileSink {
    /// Opens (or creates) `<dir>/<stem>.log` in append mode and marks the
    /// session. Appending rather than truncating is deliberate: the lines
    /// above the marker are the previous session's, which is exactly the
    /// context wanted after a crash and a relaunch.
    fn open_in(dir: &Path, stem: &str) -> Self {
        let sink = Self::unopened(dir, stem, false);
        sink.write_line(&session_marker(stem, "start"));
        sink
    }

    /// [`Self::open_in`] for a process that usually has nothing to say: the
    /// start marker is written ahead of its first line, so a run that logs
    /// nothing leaves the file as it found it. launchd wakes the headless
    /// cleanup every minute, and an eager marker made each idle wake a line in
    /// the app's own log.
    fn open_marked_on_first_line(dir: &Path, stem: &str) -> Self {
        Self::unopened(dir, stem, true)
    }

    fn unopened(dir: &Path, stem: &str, marker_owed: bool) -> Self {
        Self {
            current: dir.join(format!("{stem}.log")),
            state: Mutex::new(SinkState {
                file: None,
                bytes: 0,
                degraded: None,
                retired: false,
                dropped: 0,
                failures: 0,
                retry_at: None,
                cause: String::new(),
                marker_owed,
                #[cfg(test)]
                inject_write_errors: 0,
            }),
            release_error: Mutex::new(None),
            clock: now_epoch_secs,
        }
    }

    fn open_append(dir: &Path, path: &Path) -> Result<(File, u64), String> {
        debug_assert_eq!(parent_of(path), dir);
        let file =
            open_log_file(path, true).map_err(|e| format!("open {}: {e}", path.display()))?;
        secure_file(&file).map_err(|e| format!("secure {}: {e}", path.display()))?;
        let bytes = file
            .metadata()
            .map_err(|e| format!("inspect {}: {e}", path.display()))?
            .len();
        Ok((file, bytes))
    }

    /// Writes one line, rotating first if the live generation is full.
    ///
    /// Every failure path here is silent by design: this runs inside the
    /// panic hook, and a panic raised while a panic is unwinding aborts the
    /// process immediately — turning the one moment the log matters most into
    /// the one moment it destroys the evidence. The failure is recorded in
    /// `degraded` instead, where [`PersistedLog`] reports it.
    fn write_line(&self, line: &str) {
        // This is repeated at the final sink boundary deliberately. Today all
        // production callers arrive through RingLogger, but the invariant is
        // about bytes on disk, not about remembering a particular call path.
        let line = safe_log_line(line);
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.retired {
                return;
            }
            if state
                .retry_at
                .is_some_and(|t| std::time::Instant::now() < t)
            {
                state.dropped = state.dropped.saturating_add(1);
                state.degraded = Some(format!(
                    "{}; {} log line(s) dropped",
                    state.cause, state.dropped
                ));
                return;
            }
        }
        // All cooperating processes lock the same stable sidecar, not the
        // file being renamed. The guard explicitly releases the OS lock. It is
        // taken before the state mutex and without it: the wait can spin for
        // up to `GENERATION_LOCK_WAIT`, and no other writer or reader should
        // queue on the state mutex behind that. `tail` takes them in the same
        // order.
        let generation = self.generation_lock();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let _generation = match generation {
            Ok(lock) => lock,
            Err(error) => {
                // One busy lock costs this line, not the sink: the next write
                // retries, and the report says how many were lost.
                state.dropped = state.dropped.saturating_add(1);
                state.degraded = Some(format!("{error}; {} log line(s) dropped", state.dropped));
                return;
            }
        };
        if state.retired {
            return;
        }
        // Another logger may have appended or rotated since our last entry.
        // Reopen under the lock so neither byte counts nor inodes go stale.
        state.file = None;
        match Self::open_append(parent_of(&self.current), &self.current) {
            Ok((file, bytes)) => {
                state.file = Some(file);
                state.bytes = bytes;
            }
            Err(error) => {
                state.note_failure(error);
                return;
            }
        }
        // Decided before the session marker so the marker opens the new day's
        // file rather than closing the old one. An empty file has nothing to
        // archive, and a file whose date cannot be read is rotated by size only.
        if state.bytes > 0 && self.day_changed(&state) {
            self.rotate(&mut state);
            if state.retired {
                return;
            }
        }
        if std::mem::take(&mut state.marker_owed) {
            Self::write_locked(
                &mut state,
                &session_marker(&stem_of(&self.current), "start"),
            );
        }
        let projected = state
            .bytes
            .saturating_add(line.len() as u64)
            .saturating_add(1);
        if state.bytes > 0 && projected > LOG_FILE_MAX_BYTES {
            self.rotate(&mut state);
        }
        Self::write_locked(&mut state, &line);
    }

    /// Whether the live file's last write was on an earlier UTC day than today,
    /// judged from the descriptor already open under the generation lock.
    fn day_changed(&self, state: &SinkState) -> bool {
        let Some(modified) = state
            .file
            .as_ref()
            .and_then(|file| file.metadata().ok())
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        else {
            return false;
        };
        modified.as_secs() / 86_400 < (self.clock)() / 86_400
    }

    fn generation_lock(&self) -> Result<GenerationLock<'_>, String> {
        if let Some(error) = self
            .release_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            return Err(error.clone());
        }
        let dir = parent_of(&self.current);
        fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        secure_directory(dir)?;
        let path = self.current.with_extension("log.lock");
        let file = open_log_file(&path, true).map_err(|e| format!("open log lock: {e}"))?;
        secure_file(&file).map_err(|e| format!("secure log lock: {e}"))?;
        let deadline = std::time::Instant::now() + GENERATION_LOCK_WAIT;
        loop {
            match file.try_lock() {
                Ok(()) => {
                    return Ok(GenerationLock {
                        file,
                        release_error: &self.release_error,
                    });
                }
                Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(error) => return Err(format!("log generation lock unavailable: {error}")),
            }
        }
    }

    fn write_locked(state: &mut SinkState, line: &str) {
        let Some(file) = state.file.as_mut() else {
            return;
        };
        #[cfg(test)]
        let injected = std::mem::take(&mut state.inject_write_errors)
            .checked_sub(1)
            .map(|left| {
                state.inject_write_errors = left;
                std::io::Error::other("injected: no space left on device")
            });
        #[cfg(not(test))]
        let injected: Option<std::io::Error> = None;
        let written = match injected {
            Some(error) => Err(error),
            None => writeln!(file, "{line}"),
        };
        match written {
            // `File` is unbuffered, so a successful write is already on the
            // way to disk; there is no flush left to miss on the way out.
            Ok(()) => {
                state.bytes += line.len() as u64 + 1;
                state.note_success();
            }
            // A full or failing disk is usually transient: this line is
            // dropped and counted, not the sink.
            Err(e) => state.note_failure(format!("write failed: {e}")),
        }
    }

    /// Moves the live generation into `<stem>.<UTC time>.log` and starts a
    /// fresh one. The time in the name is the file's own last write, so an
    /// archive rolled at midnight carries the date its lines are from.
    fn rotate(&self, state: &mut SinkState) {
        // Read before the descriptor is closed; the clock only stands in when
        // the file's time cannot be read.
        let rolled_at = state
            .file
            .as_ref()
            .and_then(|file| file.metadata().ok())
            .or_else(|| fs::symlink_metadata(&self.current).ok())
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or_else(|| (self.clock)(), |elapsed| elapsed.as_secs());
        // Closed before the rename: Windows will not move an open file.
        state.file = None;
        let stem = stem_of(&self.current);
        let archive = retention::archive_path(parent_of(&self.current), &stem, rolled_at);
        let reopened = match archive
            .and_then(|archive| fs::rename(&self.current, &archive).map_err(|e| e.to_string()))
        {
            Ok(()) => Self::open_append(parent_of(&self.current), &self.current),
            // Preserve the existing record and stop disk writes. Reopening
            // with truncate could follow a substituted link and destroy a
            // foreign file, as well as losing the only remaining evidence.
            Err(e) => Err(format!("rotate failed; disk log disabled: {e}")),
        };
        state.bytes = 0;
        match reopened {
            Ok((file, bytes)) => {
                state.file = Some(file);
                state.bytes = bytes;
                Self::write_locked(state, &session_marker(&stem_of(&self.current), "rotated"));
            }
            Err(e) => {
                state.degraded = Some(e);
                state.retired = true;
            }
        }
    }

    /// The durable tail, oldest line first, spanning both generations.
    fn tail(&self, max_lines: usize) -> PersistedLog {
        let max_lines = max_lines.clamp(1, TAIL_MAX_LINES);
        let _inside = InsideLogger::enter();
        // Keep the sink lock across both reads. Otherwise a writer can rotate
        // `current` into `previous` between them and make a whole generation
        // disappear from an apparently complete response.
        let generation = self.generation_lock();
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let _generation = match generation {
            Ok(lock) => lock,
            Err(error) => {
                return PersistedLog {
                    path: self.current.display().to_string(),
                    lines: Vec::new(),
                    degraded: Some(format!(
                        "{}; {error}",
                        state
                            .degraded
                            .as_deref()
                            .unwrap_or("durable tail unavailable")
                    )),
                }
            }
        };
        // The newest archive and the live file: what a size rotation or the
        // midnight rotation just moved aside is still part of the recent past.
        let previous_path =
            retention::newest_archive(parent_of(&self.current), &stem_of(&self.current));
        let previous = previous_path
            .as_deref()
            .map(read_generation)
            .unwrap_or_default();
        let current = read_generation(&self.current);
        let mut degraded = state.degraded.clone().into_iter().collect::<Vec<_>>();
        // Only the bounded byte snapshot needs exclusion. Redacting hundreds
        // of lines while holding this cross-process lock starved live writers
        // past their deadline when several diagnostic readers finished at once.
        drop(_generation);
        drop(state);
        degraded.extend(
            self.release_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        );
        let previous = read_lines(previous_path.as_deref().unwrap_or(&self.current), previous);
        let current = read_lines(&self.current, current);
        degraded.extend(previous.degraded);
        degraded.extend(current.degraded);
        let mut lines = previous.lines;
        lines.extend(current.lines);
        let start = lines.len().saturating_sub(max_lines);
        PersistedLog {
            path: self.current.display().to_string(),
            lines: lines.split_off(start),
            degraded: (!degraded.is_empty()).then(|| degraded.join("; ")),
        }
    }
}

#[cfg(unix)]
fn secure_directory(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| format!("open log directory {}: {e}", path.display()))?;
    directory
        .set_permissions(fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("secure {}: {e}", path.display()))
}

#[cfg(not(unix))]
fn secure_directory(path: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(|e| format!("inspect log directory: {e}"))?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err("log directory cannot be a reparse point".into());
        }
    }
    if metadata.is_dir() {
        Ok(())
    } else {
        Err("log directory must be a directory without links".into())
    }
}

#[cfg(unix)]
fn secure_file(file: &File) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn secure_file(_file: &File) -> std::io::Result<()> {
    Ok(())
}

/// Both append and tail reads validate the opened object before using it.
/// Never truncate on open: validation must precede any content mutation.
fn open_log_file(path: &Path, append: bool) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    if append {
        options.create(true).append(true);
        // Windows File::try_lock requires read or write access in addition
        // to append; this helper also opens the generation lock sidecar.
        #[cfg(windows)]
        options.read(true);
    } else {
        options.read(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: inspect the link, never its target.
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || !log_file_is_unaliased(&file, &metadata)? {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "log target must be a regular file without links",
        ));
    }
    Ok(file)
}

#[cfg(unix)]
fn log_file_is_unaliased(_file: &File, metadata: &fs::Metadata) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(metadata.nlink() == 1)
}

#[cfg(windows)]
fn log_file_is_unaliased(file: &File, metadata: &fs::Metadata) -> std::io::Result<bool> {
    use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
    // std's number_of_links remains nightly-only. Match the documented
    // BY_HANDLE_FILE_INFORMATION ABI rather than following a pathname again.
    #[repr(C)]
    struct FileInformation {
        attributes: u32,
        creation: [u32; 2],
        access: [u32; 2],
        write: [u32; 2],
        volume: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(
            handle: *mut std::ffi::c_void,
            information: *mut FileInformation,
        ) -> i32;
    }
    let mut information = std::mem::MaybeUninit::<FileInformation>::uninit();
    // SAFETY: the file keeps the handle alive and the writable output buffer
    // has the Win32 layout; it is read only after the API reports success.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), information.as_mut_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let information = unsafe { information.assume_init() };
    Ok(metadata.file_attributes() & 0x400 == 0 && information.links == 1)
}

#[cfg(not(any(unix, windows)))]
fn log_file_is_unaliased(_file: &File, _metadata: &fs::Metadata) -> std::io::Result<bool> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "this platform cannot validate log file links",
    ))
}

struct ReadLines {
    lines: Vec<String>,
    degraded: Vec<String>,
}

#[derive(Default)]
struct ReadGeneration {
    bytes: Vec<u8>,
    clipped: bool,
    degraded: Vec<String>,
}

/// Copy one bounded generation while the caller owns the rotation lock.
fn read_generation(path: &Path) -> ReadGeneration {
    let mut file = match open_log_file(path, false) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ReadGeneration::default();
        }
        Err(error) => {
            return ReadGeneration {
                degraded: vec![format!("read {} failed: {error}", path.display())],
                ..ReadGeneration::default()
            };
        }
    };

    let read_cap = LOG_FILE_MAX_BYTES + MAX_LOG_ENTRY_BYTES as u64 + 1_024;
    let mut degraded = Vec::new();
    let length = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
    let clipped = length > read_cap;
    if clipped {
        if let Err(error) = file.seek(SeekFrom::End(-(read_cap as i64))) {
            return ReadGeneration {
                degraded: vec![format!("seek {} failed: {error}", path.display())],
                ..ReadGeneration::default()
            };
        }
        degraded.push(format!(
            "{} exceeded the durable-log read bound; older bytes were omitted",
            path.display()
        ));
    }

    let mut bytes = Vec::with_capacity(length.min(read_cap) as usize);
    if let Err(error) = file.take(read_cap).read_to_end(&mut bytes) {
        return ReadGeneration {
            degraded: vec![format!("read {} failed: {error}", path.display())],
            ..ReadGeneration::default()
        };
    }
    ReadGeneration {
        bytes,
        clipped,
        degraded,
    }
}

/// Decode and redact outside the rotation lock, preserving malformed legacy
/// diagnostics and reporting every cap or replacement applied to the snapshot.
fn read_lines(path: &Path, generation: ReadGeneration) -> ReadLines {
    let ReadGeneration {
        mut bytes,
        clipped,
        mut degraded,
    } = generation;
    if clipped {
        if let Some(first_newline) = bytes.iter().position(|byte| *byte == b'\n') {
            bytes.drain(..=first_newline);
        }
    }

    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => {
            degraded.push(format!(
                "{} contained invalid UTF-8; replacement characters were inserted",
                path.display()
            ));
            String::from_utf8_lossy(error.as_bytes()).into_owned()
        }
    };
    // No caller can return more than this tail. Bound parsing/redaction too:
    // a sub-megabyte file can otherwise contain hundreds of thousands of tiny
    // lines, all allocated and redacted before almost all of them are dropped.
    let mut lines: Vec<String> = text
        .lines()
        .rev()
        .take(TAIL_MAX_LINES)
        .map(safe_log_line)
        .collect();
    lines.reverse();
    ReadLines { lines, degraded }
}

fn parent_of(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new("."))
}

fn stem_of(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "waylode".to_string())
}

/// Delimits one process's lines from the ones already in the file.
///
/// Names the build and platform that wrote the lines below it, because a log
/// file read on its own (or sent to a maintainer) otherwise cannot say which
/// release produced it.
fn session_marker(stem: &str, kind: &str) -> String {
    format!(
        "--- {stem} {kind} pid {} at {} (v{}, {} {}) ---",
        std::process::id(),
        format_utc(now_epoch_secs()),
        crate::updates::CURRENT_VERSION,
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
}

/// The running binary's file stem, or `None` when it cannot be determined.
fn exe_stem() -> Option<String> {
    std::env::current_exe()
        .ok()?
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
}

/// Where the platform keeps a user's application logs. `None` for root when that
/// is among another user's files.
fn default_log_dir() -> Option<PathBuf> {
    let dir = platform_log_dir("Waylode")?;
    #[cfg(unix)]
    {
        // SAFETY: `geteuid` takes nothing, cannot fail and touches no memory.
        if is_root_in_a_users_folder(unsafe { libc::geteuid() }, &dir) {
            return None;
        }
    }
    Some(dir)
}

/// Whether root would write among a user's files, going by who owns `dir`, or the
/// nearest folder above it that exists. `sudo` on macOS keeps the user's `HOME`,
/// and a private folder or file that root makes there shuts out that user's own
/// Waylode from then on. A folder that cannot be examined counts as a user's.
#[cfg(unix)]
fn is_root_in_a_users_folder(euid: u32, dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    euid == 0
        && dir
            .ancestors()
            .map(fs::metadata)
            .find(|found| !matches!(found, Err(e) if e.kind() == std::io::ErrorKind::NotFound))
            .is_some_and(|found| found.map_or(true, |metadata| metadata.uid() != 0))
}

/// The directory the transition-era `gitpulse*` binaries still write to.
/// Pruned by [`retention`] and never created or removed by it.
fn legacy_log_dir() -> Option<PathBuf> {
    platform_log_dir("GitPulse")
}

fn platform_log_dir(brand: &str) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        crate::env_compat::absolute_base(std::env::var_os("HOME"))
            .map(|home| home.join("Library/Logs").join(brand))
    }
    #[cfg(target_os = "windows")]
    {
        crate::env_compat::absolute_base(std::env::var_os("LOCALAPPDATA"))
            .map(|base| base.join(brand).join("logs"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        crate::env_compat::xdg_base(
            std::env::var_os("XDG_STATE_HOME"),
            std::env::var_os("HOME"),
            ".local/state",
        )
        .map(|base| base.join(brand.to_ascii_lowercase()))
    }
}

/// Which directory and file stem this process's durable log uses, if any.
///
/// Split out from [`durable_sink`] so the decision is testable without
/// mutating process-global environment state from a parallel test run.
fn sink_target(stem: Option<&str>, explicit: Option<&Path>) -> Option<(PathBuf, String)> {
    match explicit {
        Some(dir) => Some((dir.to_path_buf(), stem.unwrap_or("waylode").to_string())),
        None => {
            let stem = stem.filter(|s| LOGGED_BINARIES.contains(s))?;
            Some((default_log_dir()?, stem.to_string()))
        }
    }
}

fn durable_sink() -> Option<FileSink> {
    let explicit = crate::env_compat::var_os_compat(LOG_DIR_ENV, LEGACY_LOG_DIR_ENV);
    let (dir, stem) = sink_target(exe_stem().as_deref(), explicit.as_deref().map(Path::new))?;
    if MARK_ON_FIRST_LINE.load(Ordering::Acquire) {
        Some(FileSink::open_marked_on_first_line(&dir, &stem))
    } else {
        Some(FileSink::open_in(&dir, &stem))
    }
}

/// Set by [`init_for_headless_tick`] before the logger is built.
static MARK_ON_FIRST_LINE: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
pub(crate) struct RingLogger {
    /// A [`LevelFilter`] as its `usize`, shared with panic-hook clones so the
    /// runtime switch reaches every handle to this logger.
    max_level: Arc<AtomicUsize>,
    entries: Entries,
    /// The durable mirror. `None` for a binary that keeps no file, and for
    /// every logger a test builds by hand.
    sink: Option<Arc<FileSink>>,
    /// Shared with panic-hook clones. A failed mirror stays disabled for this
    /// logger's lifetime; the ring and durable sink continue independently.
    stderr_failed: Arc<AtomicBool>,
    stderr: Arc<OnceLock<Result<crate::output::BoundedOutput, std::io::Error>>>,
    /// Process-wide loggers (`build_logger`) mirror to stderr. Hand-built test
    /// loggers must not: `--nocapture` shares a pipe with the harness, and a
    /// timeout there injects "stderr mirror disabled" into the ring.
    mirror_stderr: bool,
    /// Entries dropped because this logger was entered again from inside
    /// itself (see [`InsideLogger`]). Shared with panic-hook clones.
    reentrant_drops: Arc<AtomicU64>,
}

static LOGGER: OnceLock<RingLogger> = OnceLock::new();

impl RingLogger {
    pub(crate) fn new(max_level: LevelFilter) -> Self {
        Self {
            max_level: Arc::new(AtomicUsize::new(max_level as usize)),
            entries: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_ENTRIES))),
            sink: None,
            stderr_failed: Arc::new(AtomicBool::new(false)),
            stderr: Arc::new(OnceLock::new()),
            mirror_stderr: false,
            reentrant_drops: Arc::new(AtomicU64::new(0)),
        }
    }

    fn max_level(&self) -> LevelFilter {
        level_filter_from(self.max_level.load(Ordering::Relaxed))
    }

    fn set_max_level(&self, level: LevelFilter) {
        self.max_level.store(level as usize, Ordering::Relaxed);
    }

    fn push(&self, level: Level, line: String) {
        let mut queue = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if queue.len() >= MAX_LOG_ENTRIES {
            queue.pop_front();
        }
        queue.push_back((level, line));
    }

    fn write_entry(&self, level: Level, target: &str, message: &str) {
        self.write_to(level, target, message, self.mirror_stderr);
    }

    fn write_to(&self, level: Level, target: &str, message: &str, mirror_stderr: bool) {
        let inside = InsideLogger::enter();
        if inside.nested() {
            self.reentrant_drops.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let line = format_entry(now_epoch_secs(), level, target, message);
        self.push(level, line.clone());
        // Disk before stderr: stderr is discarded for a bundled app launched
        // from a desktop shell, and is the half that cannot be read back.
        if let Some(sink) = self.sink.as_ref() {
            sink.write_line(&line);
        }
        if !mirror_stderr {
            return;
        }
        if self.stderr_failed.load(Ordering::Relaxed) {
            return;
        }
        // A blocking pipe can remain open forever without a reader draining
        // it. Only the bounded worker touches stderr or its global lock.
        let output = self.stderr.get_or_init(|| {
            crate::output::BoundedOutput::new(
                std::io::stderr(),
                "waylode-stderr",
                MAX_LOG_ENTRY_BYTES + 1,
                std::time::Duration::from_millis(100),
            )
        });
        let result = match output {
            Ok(output) => output
                .write(format!("{line}\n").as_bytes())
                .map_err(|e| e.to_string()),
            Err(error) => Err(error.to_string()),
        };
        if let Err(error) = result {
            if !self.stderr_failed.swap(true, Ordering::Relaxed) {
                let warning = format_entry(
                    now_epoch_secs(),
                    Level::Warn,
                    "logging",
                    &format!("stderr mirror disabled: {error}; continuing with ring and configured disk log"),
                );
                self.push(Level::Warn, warning.clone());
                if let Some(sink) = self.sink.as_ref() {
                    sink.write_line(&warning);
                }
            }
        }
    }

    fn snapshot_tail(&self, max_lines: usize) -> Vec<String> {
        let max_lines = max_lines.clamp(1, TAIL_MAX_LINES);
        let _inside = InsideLogger::enter();
        let queue = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out: Vec<String> = queue
            .iter()
            .rev()
            .take(max_lines)
            .map(|(_, line)| line.clone())
            .collect();
        out.reverse();
        out
    }
}

impl Log for RingLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= self.max_level()
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) || !admits_origin(record) {
            return;
        }
        self.write_entry(record.level(), record.target(), &record.args().to_string());
    }

    fn flush(&self) {}
}

/// Debug and trace are for this app's own code. A dependency's debug output is
/// narration nobody here asked for: the `ignore` walker reports every path it
/// whitelists, and with `globset` it wrote 2,312 of the 2,609 debug lines in
/// one debug-build hook log.
///
/// Decided by `module_path`, not `target`: our code often logs under a short
/// custom target (`hooks`, `desktop`), while the module path of a record always
/// names the crate the macro was written in. A record that carries no module
/// path was built by hand, and is kept.
fn admits_origin(record: &Record) -> bool {
    record.level() <= Level::Info || record.module_path().is_none_or(is_first_party_module)
}

/// Every crate this repository builds is named `waylode*` or `gitpulse*`:
/// the library, the app, and the daemon/MCP/hook/ptyd binaries.
fn is_first_party_module(module_path: &str) -> bool {
    module_path
        .split("::")
        .next()
        .is_some_and(|root| root.starts_with("waylode") || root.starts_with("gitpulse"))
}

fn level_filter_from(value: usize) -> LevelFilter {
    match value {
        0 => LevelFilter::Off,
        1 => LevelFilter::Error,
        2 => LevelFilter::Warn,
        3 => LevelFilter::Info,
        4 => LevelFilter::Debug,
        _ => LevelFilter::Trace,
    }
}

/// `error`, `warn`, `info`, `debug` or `trace`, in any case. Anything else is
/// `None`: a misspelt level must not silently become some other level.
fn parse_level(value: &str) -> Option<LevelFilter> {
    match value.trim().to_ascii_lowercase().as_str() {
        "error" => Some(LevelFilter::Error),
        "warn" => Some(LevelFilter::Warn),
        "info" => Some(LevelFilter::Info),
        "debug" => Some(LevelFilter::Debug),
        "trace" => Some(LevelFilter::Trace),
        _ => None,
    }
}

/// What a build records without being asked to record more.
fn default_level() -> LevelFilter {
    if cfg!(debug_assertions) {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    }
}

/// The level this process starts at: [`LOG_LEVEL_ENV`] (or its legacy name)
/// when it names a level, otherwise the build's default. Third-party debug and
/// trace stay dropped at any level (see [`admits_origin`]).
fn configured_level() -> LevelFilter {
    crate::env_compat::var_compat(LOG_LEVEL_ENV, LEGACY_LOG_LEVEL_ENV)
        .as_deref()
        .and_then(parse_level)
        .unwrap_or_else(default_level)
}

/// Whether debug-level lines from this app's own code are being recorded.
pub fn detailed_logging() -> bool {
    LOGGER
        .get()
        .is_some_and(|logger| logger.max_level() >= LevelFilter::Debug)
}

/// Turns debug-level recording on or off until the process exits. Off returns
/// to the level the process started at, not to a hard-coded one, so a process
/// launched with `WAYLODE_LOG_LEVEL=debug` stays detailed. Returns the state
/// now in force.
pub fn set_detailed_logging(enabled: bool) -> bool {
    let logger = LOGGER.get_or_init(build_logger);
    let target = detailed_target(enabled, configured_level());
    logger.set_max_level(target);
    log::set_max_level(target);
    logger.write_entry(
        Level::Info,
        "logging",
        &format!(
            "detailed logging {} (level {target})",
            if enabled { "on" } else { "off" }
        ),
    );
    detailed_logging()
}

fn detailed_target(enabled: bool, baseline: LevelFilter) -> LevelFilter {
    if enabled {
        baseline.max(LevelFilter::Debug)
    } else {
        baseline
    }
}

/// The process-wide logger, ring and durable sink together.
fn build_logger() -> RingLogger {
    let mut logger = RingLogger::new(configured_level());
    logger.sink = durable_sink().map(Arc::new);
    logger.mirror_stderr = true;
    logger
}

pub fn init() {
    #[cfg(not(test))]
    {
        let logger = LOGGER.get_or_init(build_logger);
        if log::set_logger(logger).is_ok() {
            log::set_max_level(logger.max_level());
        }
    }
    #[cfg(test)]
    {
        LOGGER.get_or_init(build_logger);
    }
}

/// [`init`] for a process launchd wakes on a timer that usually finds nothing
/// to do (`gitpulse --cleaner-due`, every 60 s). It shares the app's durable
/// log, so a failure lands in the tail a diagnostics export reads, but a wake
/// that logs nothing writes nothing: not even the session marker.
pub fn init_for_headless_tick() {
    MARK_ON_FIRST_LINE.store(true, Ordering::Release);
    init();
}

pub fn diagnostic_tail(max_lines: usize) -> Vec<String> {
    match LOGGER.get() {
        Some(logger) => logger.snapshot_tail(max_lines),
        None => Vec::new(),
    }
}

/// DevMap subprocess observations share the existing redaction, rotation and
/// timestamps. Direct dispatch also works in tests without a global log facade.
pub(crate) fn record_devmap(message: &str) {
    LOGGER
        .get_or_init(build_logger)
        .write_entry(Level::Info, "devmap", message);
}

/// A warning for the log file and the diagnostics alone. What a process writes to stderr can
/// reach an agent: a hook's does.
pub(crate) fn record_in_file(message: &str) {
    if let Some(logger) = LOGGER.get() {
        logger.write_to(Level::Warn, "process", message, false);
    }
}

/// The log file this process writes to, if it keeps one.
pub(crate) fn file_in_use() -> Option<PathBuf> {
    let sink = LOGGER.get()?.sink.as_ref()?;
    Some(sink.current.clone())
}

/// The durable record, which unlike [`diagnostic_tail`] survives the process
/// that wrote it — so the lines it returns after a relaunch include the ones
/// the previous session died producing.
pub fn persisted_log(max_lines: usize) -> PersistedLog {
    let Some(logger) = LOGGER.get() else {
        return PersistedLog::unavailable("logging not initialised");
    };
    let mut log = match logger.sink.as_ref() {
        Some(sink) => sink.tail(max_lines),
        None => PersistedLog::unavailable(&format!(
            "no durable log for this binary; set {LOG_DIR_ENV} to enable one"
        )),
    };
    note_reentrant_drops(&mut log, logger.reentrant_drops.load(Ordering::Relaxed));
    log
}

/// A record that silently lost entries must not read as complete.
fn note_reentrant_drops(log: &mut PersistedLog, dropped: u64) {
    if dropped == 0 {
        return;
    }
    let note = format!(
        "{dropped} entr{} raised inside the logger itself (a panic while it held its locks) could not be recorded",
        if dropped == 1 { "y" } else { "ies" }
    );
    log.degraded = Some(match log.degraded.take() {
        Some(existing) => format!("{existing}; {note}"),
        None => note,
    });
}

/// Writes the status-poll skip counters into the log as an ordinary `watcher`
/// entry, so the diagnostics export (ring and durable log) carries them on a
/// healthy host too. Called when the export is read, so it adds no timer and
/// no log site of its own; a line is written only when the counters changed.
pub(crate) fn record_poll_skip() {
    if let Some(line) = crate::watcher::skip::summary_if_changed() {
        record_poll_skip_into(LOGGER.get_or_init(build_logger), &line);
    }
}

fn record_poll_skip_into(logger: &RingLogger, line: &str) {
    logger.write_entry(Level::Info, "watcher", line);
}

/// Off the GUI thread and off the async runtime's workers: the diagnostics
/// view polls this, and the poll-skip line it records goes to the durable log
/// on disk, which must not freeze the window or hold a runtime worker.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_diagnostic_log_tail(max_lines: Option<usize>) -> Result<Vec<String>, String> {
    on_blocking_pool(move || {
        record_poll_skip();
        diagnostic_tail(max_lines.unwrap_or(DEFAULT_TAIL_LINES))
    })
    .await
}

/// On the blocking pool, not the GUI thread a plain `#[tauri::command]` runs
/// on: the read can wait up to [`GENERATION_LOCK_WAIT`] for the cross-process
/// lock, then reads and redacts two generations of the durable log.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_diagnostic_persisted_log(max_lines: Option<usize>) -> PersistedLog {
    let max_lines = max_lines.unwrap_or(DEFAULT_TAIL_LINES);
    on_blocking_pool(move || persisted_log(max_lines))
        .await
        .unwrap_or_else(|error| PersistedLog {
            path: String::new(),
            lines: Vec::new(),
            degraded: Some(format!("could not read the durable log: {error}")),
        })
}

/// The directory and stem of this process's durable log, when it keeps one.
pub(crate) fn sink_location() -> Option<(PathBuf, String)> {
    let sink = LOGGER.get()?.sink.as_ref()?;
    Some((
        parent_of(&sink.current).to_path_buf(),
        stem_of(&sink.current),
    ))
}

/// Why the sink has lost lines, if it has.
pub(crate) fn sink_degraded() -> Option<String> {
    let sink = LOGGER.get()?.sink.as_ref()?;
    sink.state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .degraded
        .clone()
}

/// Runs `work` on the blocking pool; a panic in it reaches the caller as the
/// error. For the log-file commands below, which read or write a disk another
/// process may hold a lock on, and for the desktop commands that block (a
/// dialog, a file read, a process launch) and do not use `off_thread`.
/// `tests/supervised_threads.rs` fails on a raw
/// `tauri::async_runtime::spawn_blocking` in a file it does not list.
#[cfg(feature = "gui")]
pub(crate) async fn on_blocking_pool<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())
}

/// The log directory's own account of itself: what is kept, how long, and what
/// the last prune did.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_diagnostic_log_files() -> LogFilesReport {
    on_blocking_pool(retention::log_files_report)
        .await
        .unwrap_or_else(|error| {
            LogFilesReport::unavailable(&format!("could not list the log files: {error}"))
        })
}

/// The frontend's route into the durable log. Redaction, the ring and the disk
/// all apply because the lines go through the same logger as the backend's own.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_diagnostic_log_forward(entries: Vec<FrontendLogEntry>) -> ForwardOutcome {
    let offered = entries.len() as u64;
    on_blocking_pool(move || forward::forward(entries))
        .await
        .unwrap_or(ForwardOutcome {
            accepted: 0,
            dropped: offered,
        })
}

/// Debug-level recording on or off, until the app restarts.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_diagnostic_set_detailed(enabled: bool) -> bool {
    on_blocking_pool(move || set_detailed_logging(enabled))
        .await
        .unwrap_or_else(|_| detailed_logging())
}

/// Opens the log directory in the platform file manager.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_diagnostic_reveal_logs(app: tauri::AppHandle) -> Result<(), String> {
    let (dir, _) = sink_location().ok_or_else(|| {
        "This process keeps no durable log, so there is no folder to open".to_string()
    })?;
    on_blocking_pool(move || crate::desktop::shell::open_owned_directory(&app, &dir))
        .await
        .map_err(|error| format!("Could not open the log folder: {error}"))?
}

pub fn install_panic_hook() {
    // Capture the handle at install time rather than looking up the static
    // per-panic: a hook installed before init() used to silently record
    // nothing forever, because `LOGGER.get()` stayed empty on every fire.
    let logger = LOGGER.get_or_init(build_logger);
    install_panic_hook_for(Arc::new(logger.clone()));
}

/// Core of [`install_panic_hook`], parameterized over the destination so a
/// test can point it at its own ring without polluting the global one. Still
/// global process state — callers must serialize and restore the prior hook.
pub(crate) fn install_panic_hook_for(logger: Arc<RingLogger>) {
    // Own the complete diagnostic route. Chaining the default hook prints
    // the raw payload again, bypassing redaction and the stderr deadline.
    std::panic::set_hook(Box::new(move |info| {
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "<non-string panic payload>".to_string());
        let location = info
            .location()
            .map(|l| l.to_string())
            .unwrap_or_else(|| "<unknown>".to_string());
        logger.write_entry(
            Level::Error,
            "panic",
            &format!("panic at {location}: {payload}"),
        );
        // One entry per line, never one entry holding a multi-line string:
        // every reader of this log — the ring, the file, the report — treats a
        // line as an entry, and an embedded newline would forge entries that
        // no longer parse.
        let frames = backtrace_lines(PANIC_BACKTRACE_LINES);
        for line in &frames {
            logger.write_entry(Level::Error, "panic", line);
        }
        // The same capture, for the next launch to offer as a crash report.
        // Armed by the app alone; a no-op in every other binary.
        if let Err(error) = crash::record_panic(&payload, &location, &frames) {
            logger.write_entry(
                Level::Warn,
                "panic",
                &format!("crash marker not written: {error}"),
            );
        }
    }));
}

/// The panicking stack, trimmed to `max_lines` and labelled.
///
/// `force_capture` rather than `capture`: RUST_BACKTRACE is not set for an app
/// launched from a desktop shell, which is every crash a user will ever
/// report. Symbols survive in shipped builds because the release profile
/// strips debuginfo only — see `strip` in Cargo.toml.
fn backtrace_lines(max_lines: usize) -> Vec<String> {
    let captured = std::backtrace::Backtrace::force_capture().to_string();
    let all: Vec<&str> = captured
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect();
    if all.is_empty() {
        return Vec::new();
    }
    let kept = all.len().min(max_lines);
    let mut out = Vec::with_capacity(kept + 2);
    out.push(format!("backtrace ({kept} of {} lines):", all.len()));
    out.extend(all[..kept].iter().map(|line| format!("  {line}")));
    if kept < all.len() {
        // A stack that stops early must not read as a stack that ended.
        out.push(format!("  … {} further lines elided …", all.len() - kept));
    }
    out
}

fn now_epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Days-from-civil inverse (Howard Hinnant's algorithm): converts a day count
/// relative to 1970-01-01 into a proleptic Gregorian (year, month, day).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

pub(crate) fn format_utc(epoch_secs: u64) -> String {
    let days = (epoch_secs / 86_400) as i64;
    let secs_of_day = epoch_secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs_of_day / 3_600,
        (secs_of_day % 3_600) / 60,
        secs_of_day % 60
    )
}

fn format_entry(epoch_secs: u64, level: Level, target: &str, message: &str) -> String {
    safe_log_line(&format!(
        "{} {} [{}] {}",
        format_utc(epoch_secs),
        level,
        target,
        message
    ))
}

/// Redacts credentials, escapes physical line breaks/control characters, and
/// retains both ends of a bounded record. This happens before the record is
/// copied to the ring, stderr, or disk, so no later renderer has to remember
/// to make an already-persisted secret safe.
fn safe_log_line(value: &str) -> String {
    // The ledger redactor is the native write-boundary owner for both vendor
    // tokens and context-shaped secrets; logs must not grow a second table.
    let redacted = crate::ledger::redact::text(value);
    let mut single_line = String::with_capacity(redacted.len());
    for ch in redacted.chars() {
        match ch {
            '\n' => single_line.push_str("\\n"),
            '\r' => single_line.push_str("\\r"),
            '\t' => single_line.push_str("\\t"),
            c if c.is_control() => single_line.extend(c.escape_default()),
            c => single_line.push(c),
        }
    }
    bound_utf8(&single_line, MAX_LOG_ENTRY_BYTES)
}

// Every byte budget in `bound_utf8` goes through `str::floor_char_boundary`
// before it reaches a slice: a raw `&str[..n]` panics whenever `n` lands inside
// a multi-byte character, and this module *is* the panic hook's formatter, so a
// panic raised here re-enters the hook and aborts the process.
fn bound_utf8(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    if max_bytes <= LOG_TRUNCATION_MARKER.len() {
        // The marker is not ASCII — it carries two U+2026 ellipses — so the
        // budget must be floored onto a boundary here too. Slicing it raw
        // panicked for every budget of 2, 3, 26 or 27 bytes.
        return LOG_TRUNCATION_MARKER[..LOG_TRUNCATION_MARKER.floor_char_boundary(max_bytes)]
            .to_string();
    }

    let body = max_bytes - LOG_TRUNCATION_MARKER.len();
    let head_end = value.floor_char_boundary(body * 35 / 100);
    let tail_budget = body - head_end;
    let mut tail_start = value.len().saturating_sub(tail_budget);
    while tail_start < value.len() && !value.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    format!(
        "{}{}{}",
        &value[..head_end],
        LOG_TRUNCATION_MARKER,
        &value[tail_start..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// `std::panic::set_hook` is process-global, so every test that installs
    /// one serializes here. Declared once at module scope on purpose: a
    /// per-test `static HOOK_LOCK` looks like the same guard and is not — two
    /// such tests hold *different* mutexes and race each other for the hook.
    static HOOK_LOCK: Mutex<()> = Mutex::new(());

    fn assert_parses(line: &str) {
        let parts: Vec<&str> = line.splitn(3, ' ').collect();
        assert_eq!(parts.len(), 3, "malformed entry: {line:?}");
        let ts = parts[0];
        assert_eq!(ts.len(), 20, "timestamp shape wrong in {ts:?}");
        assert!(ts.ends_with('Z'), "timestamp must be UTC-suffixed: {ts:?}");
        for (i, b) in ts.bytes().enumerate() {
            match i {
                4 | 7 => assert!(b == b'-', "expected '-' at {i} in {ts:?}"),
                10 => assert!(b == b'T', "expected 'T' at {i} in {ts:?}"),
                13 | 16 => assert!(b == b':', "expected ':' at {i} in {ts:?}"),
                19 => assert!(b == b'Z', "expected UTC 'Z' suffix in {ts:?}"),
                _ => assert!(b.is_ascii_digit(), "expected digit at {i} in {ts:?}"),
            }
        }
        assert!(
            matches!(parts[1], "ERROR" | "WARN" | "INFO" | "DEBUG" | "TRACE"),
            "unknown level token {:?}",
            parts[1]
        );
        assert!(
            parts[2].starts_with('['),
            "entry must carry [target]: {:?}",
            parts[2]
        );
    }

    fn message_of(line: &str) -> &str {
        line.split_once("] ")
            .map(|(_, message)| message)
            .expect("entry carries [target] prefix")
    }

    fn messages_of(lines: &[String]) -> Vec<&str> {
        lines.iter().map(|l| message_of(l)).collect()
    }

    #[test]
    fn timestamp_formatter_matches_known_epochs() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(59), "1970-01-01T00:00:59Z");
        assert_eq!(format_utc(86_399), "1970-01-01T23:59:59Z");
        assert_eq!(format_utc(86_400), "1970-01-02T00:00:00Z");
        assert_eq!(format_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(format_utc(951_868_800), "2000-03-01T00:00:00Z");
        assert_eq!(format_utc(1_234_567_890), "2009-02-13T23:31:30Z");
        assert_eq!(format_utc(2_000_000_000), "2033-05-18T03:33:20Z");
        assert_eq!(format_utc(4_102_444_799), "2099-12-31T23:59:59Z");
        assert_eq!(format_utc(4_102_444_800), "2100-01-01T00:00:00Z");
    }

    #[test]
    fn hand_built_loggers_do_not_record_harness_stderr_failures_in_the_ring() {
        let logger = RingLogger::new(LevelFilter::Trace);
        logger.write_entry(Level::Info, "iso", "only");
        let queue = logger.entries.lock().unwrap();
        assert_eq!(queue.len(), 1);
        assert!(queue.front().unwrap().1.contains("[iso] only"));
        assert!(
            !queue
                .iter()
                .any(|(_, line)| line.contains("stderr mirror disabled")),
            "hand-built loggers must not share the harness stderr pipe: {queue:?}"
        );
    }

    #[test]
    fn ring_buffer_evicts_oldest_at_cap_in_fifo_order() {
        let logger = RingLogger::new(LevelFilter::Trace);
        let total = (MAX_LOG_ENTRIES + 25) as i32;
        for i in 0..total {
            logger.write_entry(Level::Info, "ring", &format!("m{i}"));
        }
        let queue = logger.entries.lock().unwrap();
        assert_eq!(queue.len(), MAX_LOG_ENTRIES, "cap enforced");
        assert_eq!(
            message_of(&queue.front().unwrap().1),
            "m25",
            "oldest entries evicted first"
        );
        assert_eq!(
            message_of(&queue.back().unwrap().1),
            format!("m{}", total - 1),
            "newest entry retained at back"
        );
    }

    #[test]
    fn tail_is_newest_last_and_clamped_to_bounds() {
        let logger = RingLogger::new(LevelFilter::Trace);
        for i in 0..5 {
            logger.write_entry(Level::Info, "tail", &format!("m{i}"));
        }
        assert_eq!(
            messages_of(&logger.snapshot_tail(3)),
            vec!["m2", "m3", "m4"]
        );
        assert_eq!(messages_of(&logger.snapshot_tail(1)), vec!["m4"]);
        assert_eq!(logger.snapshot_tail(TAIL_MAX_LINES).len(), 5);
        assert_eq!(
            logger.snapshot_tail(usize::MAX).len(),
            5,
            "tail must never exceed what exists"
        );
        assert_eq!(
            messages_of(&logger.snapshot_tail(0)),
            vec!["m4"],
            "clamp raises 0 to 1"
        );
        let empty = RingLogger::new(LevelFilter::Trace);
        assert!(empty.snapshot_tail(10).is_empty());
    }

    #[test]
    fn global_tail_clamps_requested_line_count() {
        init();
        let logger = LOGGER.get_or_init(|| RingLogger::new(configured_level()));
        for i in 0..5 {
            logger.write_entry(Level::Info, "global-tail", &format!("g{i}"));
        }
        assert_eq!(diagnostic_tail(0).len(), 1);
        assert_eq!(
            messages_of(&diagnostic_tail(2)),
            vec!["g3", "g4"],
            "tail is newest-last"
        );
        assert!(diagnostic_tail(usize::MAX).len() <= TAIL_MAX_LINES);
        assert_eq!(messages_of(&diagnostic_tail(1)), vec!["g4"]);
    }

    /// A dependency's debug narration is dropped even when debug is on; ours
    /// is kept whatever target it logs under, and a dependency's warning is
    /// never dropped.
    #[test]
    fn debug_from_a_dependency_is_dropped_but_its_warnings_are_kept() {
        let logger = RingLogger::new(LevelFilter::Debug);
        let log = |level: Level, module: Option<&'static str>, message: &str| {
            logger.log(
                &Record::builder()
                    .level(level)
                    .target("t")
                    .module_path_static(module)
                    .args(format_args!("{message}"))
                    .build(),
            );
        };
        log(Level::Debug, Some("ignore::walk"), "whitelisting");
        log(Level::Trace, Some("globset"), "glob");
        log(Level::Debug, Some("waylode_lib::hooks"), "ours");
        log(Level::Debug, Some("gitpulse_hook"), "hook binary");
        log(Level::Debug, None, "hand built");
        log(Level::Info, Some("ignore::walk"), "info");
        log(Level::Warn, Some("globset"), "careful");
        assert_eq!(
            messages_of(&logger.snapshot_tail(10)),
            vec!["ours", "hook binary", "hand built", "info", "careful"]
        );
    }

    #[test]
    fn entries_below_max_level_are_dropped() {
        let logger = RingLogger::new(LevelFilter::Info);
        logger.log(
            &Record::builder()
                .level(Level::Debug)
                .target("filter")
                .args(format_args!("chatty"))
                .build(),
        );
        assert!(
            logger.entries.lock().unwrap().is_empty(),
            "debug must be filtered under Info"
        );
        logger.log(
            &Record::builder()
                .level(Level::Warn)
                .target("filter")
                .args(format_args!("careful"))
                .build(),
        );
        logger.log(
            &Record::builder()
                .level(Level::Error)
                .target("filter")
                .args(format_args!("broken"))
                .build(),
        );
        let queue = logger.entries.lock().unwrap();
        assert_eq!(queue.len(), 2);
        assert_eq!(queue[0].0, Level::Warn);
        assert_eq!(queue[1].0, Level::Error);
        assert!(logger.enabled(&Metadata::builder().level(Level::Info).build()));
        assert!(
            !logger.enabled(&Metadata::builder().level(Level::Trace).build()),
            "trace must not be enabled under Info filter"
        );
    }

    #[test]
    fn concurrent_writers_never_corrupt_the_ring() {
        let logger = Arc::new(RingLogger::new(LevelFilter::Trace));
        let mut joins = Vec::new();
        for t in 0..8u32 {
            let logger = Arc::clone(&logger);
            joins.push(
                std::thread::Builder::new()
                    .name(format!("logging-test-{t}"))
                    .spawn(move || {
                        for i in 0..100u32 {
                            logger.write_entry(
                                Level::Info,
                                "concurrent",
                                &format!("thread{t}-i{i}"),
                            );
                        }
                    })
                    .expect("spawn writer"),
            );
        }
        for join in joins {
            join.join().expect("writer thread panicked");
        }
        let queue = logger.entries.lock().unwrap();
        assert!(queue.len() <= MAX_LOG_ENTRIES);
        assert_eq!(queue.len(), 800, "800 entries fit below the cap");
        for (_, line) in queue.iter() {
            assert_parses(line);
        }
    }

    #[test]
    fn formatted_entries_round_trip_through_parser() {
        let logger = RingLogger::new(LevelFilter::Trace);
        for level in [
            Level::Error,
            Level::Warn,
            Level::Info,
            Level::Debug,
            Level::Trace,
        ] {
            logger.write_entry(level, "round-trip", "hello");
        }
        let queue = logger.entries.lock().unwrap();
        assert_eq!(queue.len(), 5);
        for ((recorded_level, line), expected) in queue.iter().zip([
            Level::Error,
            Level::Warn,
            Level::Info,
            Level::Debug,
            Level::Trace,
        ]) {
            assert_eq!(*recorded_level, expected);
            assert!(line.contains("[round-trip] hello"), "{line}");
            assert_parses(line);
        }
    }

    #[test]
    fn entries_redact_credentials_and_cannot_forge_extra_log_lines() {
        let logger = RingLogger::new(LevelFilter::Trace);
        let key = "ghp_0123456789abcdefghijklmnopqrstuvwxyzA";
        logger.write_entry(
            Level::Error,
            "auth\n2026-01-01T00:00:00Z INFO [forged]",
            &format!("request failed\nAuthorization: Bearer {key}"),
        );

        let lines = logger.snapshot_tail(10);
        assert_eq!(lines.len(), 1, "one record must stay one physical line");
        assert!(
            !lines[0].contains(key),
            "credential reached the ring: {:?}",
            lines
        );
        assert!(
            lines[0].contains("Authorization: Bearer <redacted>"),
            "the header and authentication scheme should remain diagnosable"
        );
        assert!(
            !lines[0].contains("ghp_"),
            "a contextual authorization header must not retain a vendor-token prefix"
        );
        assert!(
            !lines[0].contains('\n'),
            "embedded newline can forge a record"
        );
        assert!(
            lines[0].contains("\\n"),
            "escaped structure should remain visible"
        );
    }

    /// The panic hook must actually record what it observes. set_hook is
    /// global process state, so the test serializes on a mutex and restores
    /// the prior (test-harness) hook before any assertion can fail.
    #[test]
    fn panic_hook_records_payload_and_location_through_its_logger() {
        let _guard = HOOK_LOCK.lock().unwrap_or_else(PoisonError::into_inner);

        let original = std::panic::take_hook();
        let logger = Arc::new(RingLogger::new(LevelFilter::Trace));
        install_panic_hook_for(logger.clone());
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            panic!("boom-gap-probe");
        }));
        std::panic::set_hook(original);

        assert!(caught.is_err(), "the panic must still unwind");
        let lines = logger.snapshot_tail(50);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("[panic]") && l.contains("boom-gap-probe")),
            "hook must record payload under the [panic] target: {lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("panic at ")),
            "hook must record a location: {lines:?}"
        );
    }

    /// The hook is also the crash marker's only writer. Unarmed (every binary but
    /// the app) it leaves nothing; armed, a panic is what the next launch is
    /// offered, with the same backtrace the log got.
    ///
    /// The hook is process-global, so an unrelated test's panic can land in the
    /// armed window and win the burst rule. The probe is unique and the arming
    /// is retried on a fresh directory until the marker is ours, so the test
    /// asserts the hook's behaviour and not the scheduler's.
    #[test]
    fn panic_hook_writes_the_crash_marker_only_when_the_app_armed_it() {
        let _guard = HOOK_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let original = std::panic::take_hook();
        let logger = Arc::new(RingLogger::new(LevelFilter::Trace));
        install_panic_hook_for(logger.clone());

        // Armed on a directory and then disarmed: the hook has a directory it
        // could write to and must still leave it empty.
        let unarmed = tempfile::tempdir().expect("tempdir");
        crash::arm_for_tests(unarmed.path().to_path_buf(), "1-1");
        crash::disarm_for_tests();
        let _ = std::panic::catch_unwind(|| panic!("unarmed-probe-7c1e"));
        assert!(
            crash::current_for_tests(unarmed.path()).is_none(),
            "unarmed panic wrote a marker"
        );

        let mut ours = None;
        // The hook is process-wide, so another test's panic can replace ours
        // between the arm and the read; each attempt is a fresh arm, retried
        // until the marker is the one this panic wrote.
        crate::test_support::wait_until(std::time::Duration::from_secs(10), || {
            let dir = tempfile::tempdir().expect("tempdir");
            crash::arm_for_tests(dir.path().to_path_buf(), "4242-1");
            let _ = std::panic::catch_unwind(|| panic!("armed-probe-7c1e"));
            crash::disarm_for_tests();
            ours = crash::current_for_tests(dir.path())
                .filter(|marker| marker.message == "armed-probe-7c1e");
            ours.is_some()
        });
        std::panic::set_hook(original);

        let marker = ours.expect("the armed hook never wrote its own panic's marker");
        assert_eq!(marker.kind, crash::CrashKind::Panic);
        assert_eq!(marker.session_id, "4242-1");
        assert!(
            marker.location.contains("logging.rs"),
            "location: {}",
            marker.location
        );
        assert!(
            !marker.backtrace.is_empty(),
            "the marker carries the backtrace the log got"
        );
    }

    /// A panic raised while the logger holds its own lock reaches the panic
    /// hook on that same thread. It must cost that one entry, not hang the
    /// thread on a lock it already holds.
    #[test]
    fn a_panic_inside_the_logger_does_not_deadlock_its_own_hook() {
        let _guard = HOOK_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let original = std::panic::take_hook();
        let logger = Arc::new(RingLogger::new(LevelFilter::Trace));
        install_panic_hook_for(logger.clone());

        let (done, finished) = std::sync::mpsc::channel();
        let inside = logger.clone();
        std::thread::spawn(move || {
            let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // Exactly the state `write_entry` is in while it pushes.
                let _inside = InsideLogger::enter();
                let _held = inside.entries.lock().unwrap();
                panic!("panic inside the logger");
            }));
            let _ = done.send(caught.is_err());
        });
        let outcome = finished.recv_timeout(std::time::Duration::from_secs(5));
        if outcome.is_err() {
            // The stuck thread is inside the panic hook, holding std's hook
            // lock, so `set_hook` (and any assertion's panic) would hang too.
            eprintln!(
                "FAIL a_panic_inside_the_logger_does_not_deadlock_its_own_hook: \
                 the panic hook deadlocked on the logger's own lock"
            );
            std::process::exit(1);
        }
        std::panic::set_hook(original);

        assert_eq!(
            outcome,
            Ok(true),
            "the thread must unwind, not wait on itself"
        );
        assert!(
            logger.reentrant_drops.load(Ordering::Relaxed) >= 1,
            "the dropped entry is counted"
        );
        let mut persisted = PersistedLog::unavailable("no sink");
        note_reentrant_drops(&mut persisted, 1);
        assert!(persisted
            .degraded
            .as_deref()
            .is_some_and(|why| why.contains("no sink") && why.contains("1 entry")));
        // The logger works again once the faulting call has unwound.
        logger.write_entry(Level::Info, "after", "still recording");
        assert!(logger
            .snapshot_tail(10)
            .iter()
            .any(|line| line.contains("still recording")));
    }

    // ---- durable sink -------------------------------------------------
    //
    // The ring answers "what happened" only for a process still alive to be
    // asked, which is never true of the process whose crash you are trying to
    // explain. These pin the half that outlives it.

    fn sunk(dir: &std::path::Path, stem: &str) -> RingLogger {
        let mut logger = RingLogger::new(LevelFilter::Trace);
        logger.sink = Some(Arc::new(FileSink::open_in(dir, stem)));
        logger
    }

    fn file_lines(path: &std::path::Path) -> Vec<String> {
        read_lines(path, read_generation(path)).lines
    }

    #[test]
    fn a_headless_tick_with_nothing_to_say_leaves_the_app_log_untouched() {
        // launchd wakes `gitpulse --cleaner-due` every 60 s. A tick with no
        // cleanup due logged nothing of its own, yet each one appended a start
        // marker to gitpulse.log: 13 of the 200 lines a diagnostics export
        // carried were these markers, crowding out the app's own record.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("gitpulse.log");
        std::fs::write(&path, "the app's own line\n").expect("seed");
        {
            let mut logger = RingLogger::new(LevelFilter::Trace);
            logger.sink = Some(Arc::new(FileSink::open_marked_on_first_line(
                dir.path(),
                "gitpulse",
            )));
        }
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "the app's own line\n",
            "a silent tick must not mark a session it never logged in"
        );
    }

    #[test]
    fn a_headless_tick_that_logs_is_still_marked_before_its_first_line() {
        // A tick that fails must still land in the tail the diagnostics export
        // reads, delimited like any other process's lines.
        let dir = tempfile::tempdir().expect("temp dir");
        let mut logger = RingLogger::new(LevelFilter::Trace);
        logger.sink = Some(Arc::new(FileSink::open_marked_on_first_line(
            dir.path(),
            "gitpulse",
        )));
        logger.write_entry(Level::Error, "cleaner", "Background cleanup failed: x");
        logger.write_entry(Level::Info, "cleaner", "second line");
        let lines = file_lines(&dir.path().join("gitpulse.log"));
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[0].contains("gitpulse start pid"), "{lines:?}");
        assert!(
            lines[1].contains("Background cleanup failed: x"),
            "{lines:?}"
        );
        assert!(lines[2].contains("second line"), "{lines:?}");
    }

    #[test]
    fn durable_log_outlives_the_logger_that_wrote_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        {
            let logger = sunk(dir.path(), "gitpulse");
            logger.write_entry(Level::Error, "boot", "engine failed to start");
        } // logger dropped: the process it stood for is gone.

        let lines = file_lines(&dir.path().join("gitpulse.log"));
        assert!(
            lines
                .iter()
                .any(|l| l.contains("[boot] engine failed to start")),
            "the entry must survive its logger: {lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("gitpulse start pid")),
            "the session must be marked so a relaunch is distinguishable: {lines:?}"
        );
    }

    #[test]
    fn contextual_credentials_never_reach_the_durable_log() {
        let dir = tempfile::tempdir().expect("temp dir");
        let logger = sunk(dir.path(), "gitpulse");
        logger.write_entry(
            Level::Error,
            "auth",
            "Authorization: Basic opaque-basic-secret\n\
             Cookie: session=opaque-cookie\n\
             https://alice:opaque-password@example.test/repo?api_key=opaque-query-secret\n\
             -----BEGIN PRIVATE KEY-----\nopaque-key-body\n-----END PRIVATE KEY-----\n\
             argv=[\"tool\",\"--password\",\"opaque-cli-password\",\"next\"]\n\
             command=curl --user alice:opaque-user-password https://example.test",
        );

        let raw =
            std::fs::read_to_string(dir.path().join("gitpulse.log")).expect("read durable log");
        for secret in [
            "opaque-basic-secret",
            "opaque-cookie",
            "opaque-password",
            "opaque-query-secret",
            "opaque-key-body",
            "opaque-cli-password",
            "opaque-user-password",
        ] {
            assert!(!raw.contains(secret), "secret reached durable log: {raw}");
        }
        assert!(
            raw.contains("<redacted>"),
            "redaction should be explicit: {raw}"
        );
        assert!(
            raw.contains("<private key redacted>"),
            "private-key removal should be explicit: {raw}"
        );
        assert!(
            raw.contains(r#"argv=["tool","--password","<redacted>","next"]"#),
            "serialized command shape should remain useful: {raw}"
        );
    }

    #[test]
    fn persisted_tail_redacts_legacy_bytes_and_reports_decode_loss_without_truncating() {
        let dir = tempfile::tempdir().expect("temp dir");
        let logger = sunk(dir.path(), "gitpulse");
        let path = dir.path().join("gitpulse.log");
        let secret = "opaque-legacy-auth-secret";
        let mut legacy = OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open legacy log");
        legacy
            .write_all(format!("legacy Authorization: Bearer {secret}\ninvalid byte: ").as_bytes())
            .expect("write legacy prefix");
        legacy.write_all(&[0xff]).expect("write invalid byte");
        legacy
            .write_all(b"\nnewer diagnostic survives\n")
            .expect("write legacy suffix");

        let tail = logger.sink.as_ref().expect("sink").tail(500);
        let joined = tail.lines.join("\n");
        assert!(
            !joined.contains(secret),
            "legacy credential escaped: {joined}"
        );
        assert!(
            joined.contains("Authorization: Bearer <redacted>"),
            "legacy header shape should remain diagnosable: {joined}"
        );
        assert!(
            joined.contains("newer diagnostic survives"),
            "one bad byte must not hide later diagnostics: {joined}"
        );
        assert!(
            tail.degraded
                .as_deref()
                .is_some_and(|reason| reason.contains("UTF-8")),
            "decode loss must be explicit: {:?}",
            tail.degraded
        );
    }

    #[cfg(unix)]
    #[test]
    fn durable_log_directory_and_files_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("logs");
        let logger = sunk(&dir, "gitpulse");
        logger.write_entry(Level::Info, "privacy", "ready");

        assert_eq!(
            std::fs::metadata(&dir)
                .expect("log dir metadata")
                .permissions()
                .mode()
                & 0o777,
            0o700,
        );
        assert_eq!(
            std::fs::metadata(dir.join("gitpulse.log"))
                .expect("log metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600,
        );
    }

    #[test]
    fn one_hostile_record_cannot_exceed_the_entry_or_generation_budget() {
        let dir = tempfile::tempdir().expect("temp dir");
        let logger = sunk(dir.path(), "gitpulse");
        logger.write_entry(Level::Error, "oversized", &"💥".repeat(2_000_000));

        let lines = logger.snapshot_tail(1);
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].len() <= 32 * 1024,
            "ring entry exceeded its byte budget: {}",
            lines[0].len()
        );
        assert!(lines[0].contains("log entry truncated"));
        let live = std::fs::metadata(dir.path().join("gitpulse.log")).expect("live log");
        assert!(
            live.len() <= LOG_FILE_MAX_BYTES,
            "one record exceeded the file generation budget: {}",
            live.len()
        );
    }

    /// The gap this sink exists to close. The hook recorded the panic into a
    /// ring that died with the process, so the one entry that explained the
    /// crash was the one guaranteed to be lost.
    #[test]
    fn panic_hook_entry_reaches_disk_before_the_process_can_die() {
        let _guard = HOOK_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::tempdir().expect("temp dir");

        let original = std::panic::take_hook();
        let logger = Arc::new(sunk(dir.path(), "gitpulse"));
        install_panic_hook_for(logger.clone());
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            panic!("durable-boom");
        }));
        std::panic::set_hook(original);
        assert!(caught.is_err(), "the panic must still unwind");

        // Read the file, not the ring: the ring is what used to be lost.
        let lines = file_lines(&dir.path().join("gitpulse.log"));
        assert!(
            lines
                .iter()
                .any(|l| l.contains("[panic]") && l.contains("durable-boom")),
            "the panic must be on disk, not only in memory: {lines:?}"
        );
    }

    #[test]
    fn a_relaunch_appends_below_the_previous_sessions_lines() {
        let dir = tempfile::tempdir().expect("temp dir");
        sunk(dir.path(), "gitpulse").write_entry(Level::Error, "run1", "died here");
        sunk(dir.path(), "gitpulse").write_entry(Level::Info, "run2", "back up");

        let lines = file_lines(&dir.path().join("gitpulse.log"));
        let first = lines
            .iter()
            .position(|l| l.contains("died here"))
            .expect("previous session retained");
        let second = lines
            .iter()
            .position(|l| l.contains("back up"))
            .expect("current session recorded");
        assert!(
            first < second,
            "the crash must still be readable above the relaunch: {lines:?}"
        );
        assert_eq!(
            lines.iter().filter(|l| l.contains("start pid")).count(),
            2,
            "each session marks itself: {lines:?}"
        );
    }

    #[test]
    fn rotation_bounds_the_file_and_keeps_the_older_generation() {
        let dir = tempfile::tempdir().expect("temp dir");
        let logger = sunk(dir.path(), "gitpulse");
        let sink = logger.sink.clone().expect("sink");

        // Fill the generation with many individually bounded records. The old
        // test used one over-limit line, which encoded the defect this test
        // now guards against: one record was allowed to make the previous
        // generation arbitrarily large.
        let record = "x".repeat(MAX_LOG_ENTRY_BYTES);
        let writes = LOG_FILE_MAX_BYTES as usize / (record.len() + 1) + 1;
        for _ in 0..writes {
            sink.write_line(&record);
        }
        sink.write_line("after the rotation");

        let current = dir.path().join("gitpulse.log");
        let previous = retention::newest_archive(dir.path(), "gitpulse")
            .expect("the full generation must be kept aside as a dated archive");
        assert!(
            previous
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("gitpulse.20") && name.contains("Z.log")),
            "{previous:?}"
        );
        assert!(
            std::fs::metadata(&previous).expect("previous log").len() <= LOG_FILE_MAX_BYTES,
            "the previous generation must also stay bounded"
        );
        assert!(
            std::fs::metadata(&current).expect("live log").len() < LOG_FILE_MAX_BYTES,
            "the live generation restarts small"
        );
        let live = file_lines(&current);
        assert!(
            live.iter().any(|l| l.contains("after the rotation")),
            "writing continues past a rotation: {live:?}"
        );
        assert!(
            live.iter().any(|l| l.contains("rotated pid")),
            "the rotation announces itself so a gap is never silent: {live:?}"
        );
    }

    #[test]
    fn independent_loggers_share_the_generation_byte_bound() {
        let dir = tempfile::tempdir().unwrap();
        let first = FileSink::open_in(dir.path(), "shared");
        let second = FileSink::open_in(dir.path(), "shared");
        for sink in [&first, &second, &first, &second] {
            for _ in 0..20 {
                sink.write_line(&"x".repeat(MAX_LOG_ENTRY_BYTES));
                assert!(
                    fs::metadata(dir.path().join("shared.log")).unwrap().len()
                        <= LOG_FILE_MAX_BYTES,
                    "active generation exceeded the byte bound between rotations"
                );
            }
        }
        let mut generations = vec![dir.path().join("shared.log")];
        let archives = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().contains("shared.20"));
        generations.extend(archives);
        assert!(
            generations.len() > 1,
            "the writers rotated: {generations:?}"
        );
        for path in generations {
            assert!(
                fs::metadata(&path).unwrap().len() <= LOG_FILE_MAX_BYTES,
                "independent writers exceeded the shared generation bound: {path:?}"
            );
        }
    }

    #[test]
    fn a_held_generation_lock_degrades_within_a_bounded_wait() {
        let dir = tempfile::tempdir().unwrap();
        let sink = FileSink::open_in(dir.path(), "gitpulse");
        let held = sink.generation_lock().unwrap();
        let started = std::time::Instant::now();
        sink.write_line("cannot acquire generation lock");
        let tail = sink.tail(10);
        // Both append and tail attempt the one-second admission deadline.
        assert!(
            started.elapsed()
                < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(3))
        );
        assert!(tail.degraded.unwrap().contains("lock unavailable"));
        drop(held);
        // Reason this changed: it asserted the sink stayed off for the rest of
        // the process after one lock timeout. A busy lock drops the line that
        // met it and the next write goes through; the loss stays reported.
        sink.write_line("writes resume once the lock is free");
        let tail = sink.tail(10);
        assert!(tail.degraded.unwrap().contains("1 log line(s) dropped"));
        assert!(!tail
            .lines
            .iter()
            .any(|line| line.contains("cannot acquire generation lock")));
        assert!(tail
            .lines
            .iter()
            .any(|line| line.contains("writes resume once the lock is free")));
    }

    #[test]
    fn a_duplicated_descriptor_cannot_extend_the_generation_lock_lifetime() {
        let dir = tempfile::tempdir().unwrap();
        let sink = FileSink::open_in(dir.path(), "gitpulse");
        let generation = sink.generation_lock().unwrap();
        // A duplicated descriptor retains the same OS file description, just
        // as a forked child does before closing inherited handles during exec.
        let inherited = generation.try_clone().unwrap();
        drop(generation);
        sink.write_line("the owner released its generation");
        let tail = sink.tail(10);
        assert!(tail.degraded.is_none(), "{tail:?}");
        assert!(tail
            .lines
            .iter()
            .any(|line| line.contains("owner released its generation")));
        drop(inherited);
    }

    #[test]
    fn transient_generation_contention_does_not_disable_a_healthy_disk() {
        let dir = tempfile::tempdir().unwrap();
        let sink = FileSink::open_in(dir.path(), "gitpulse");
        let path = sink.current.with_extension("log.lock");
        let held = open_log_file(&path, true).unwrap();
        held.try_lock().unwrap();
        let release = std::thread::spawn(move || {
            // Loaded eight-process startup bursts exceeded the original
            // 100 ms wait. A short, healthy owner must be allowed to finish.
            std::thread::sleep(std::time::Duration::from_millis(250));
            held.unlock().unwrap();
        });
        sink.write_line("accepted after transient contention");
        release.join().unwrap();
        let tail = sink.tail(10);
        assert!(tail.degraded.is_none(), "{tail:?}");
        assert!(tail
            .lines
            .iter()
            .any(|line| line.contains("accepted after transient contention")));
    }

    fn lines_of(sink: &FileSink) -> Vec<String> {
        sink.tail(50).lines
    }

    #[test]
    fn a_transient_write_error_drops_the_line_and_the_sink_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let sink = FileSink::open_in(dir.path(), "gitpulse");
        sink.state.lock().unwrap().inject_write_errors = 1;
        sink.write_line("lost to a full disk");
        {
            let state = sink.state.lock().unwrap();
            assert!(!state.retired, "one write error must not retire the sink");
            assert!(state.retry_at.is_some(), "the next attempt backs off");
        }
        // Inside the backoff the disk is not touched at all.
        sink.write_line("dropped while backing off");
        let degraded = sink.tail(10).degraded.unwrap();
        assert!(degraded.contains("write failed"), "{degraded}");
        assert!(degraded.contains("2 log line(s) dropped"), "{degraded}");
        // Time passes.
        sink.state.lock().unwrap().retry_at = None;
        sink.write_line("lands after recovery");
        let lines = lines_of(&sink);
        assert!(lines.iter().any(|l| l.contains("lands after recovery")));
        assert!(!lines.iter().any(|l| l.contains("lost to a full disk")));
        assert!(!lines
            .iter()
            .any(|l| l.contains("dropped while backing off")));
        let state = sink.state.lock().unwrap();
        assert_eq!((state.failures, state.retry_at.is_none()), (0, true));
    }

    #[test]
    fn a_persistent_write_failure_retires_the_sink_after_bounded_attempts() {
        let dir = tempfile::tempdir().unwrap();
        let sink = FileSink::open_in(dir.path(), "gitpulse");
        for attempt in 1..=MAX_CONSECUTIVE_FAILURES {
            {
                let mut state = sink.state.lock().unwrap();
                assert!(!state.retired, "retired early, before attempt {attempt}");
                state.inject_write_errors = 1;
                state.retry_at = None;
            }
            sink.write_line("refused");
        }
        let state = sink.state.lock().unwrap();
        assert!(state.retired);
        assert!(state
            .degraded
            .as_deref()
            .unwrap()
            .contains("disk log disabled after"));
    }

    /// An open that fails (here the log path is briefly a directory) costs
    /// the line and backs off like a failed write; it neither retires the sink
    /// nor touches the path again until the backoff has passed, and the sink
    /// writes again once the path is usable.
    #[test]
    fn a_failed_open_backs_off_and_recovers_when_the_path_is_usable() {
        let dir = tempfile::tempdir().unwrap();
        let sink = FileSink::open_in(dir.path(), "gitpulse");
        let previous = sink.current.with_extension("log.moved");
        fs::rename(&sink.current, &previous).unwrap();
        fs::create_dir(&sink.current).unwrap();
        sink.write_line("refused by the open");
        {
            let state = sink.state.lock().unwrap();
            assert!(!state.retired, "one failed open must not retire the sink");
            assert_eq!(state.failures, 1);
            assert!(state.retry_at.is_some());
        }
        fs::remove_dir(&sink.current).unwrap();
        // Inside the backoff nothing is opened, so the path stays absent.
        sink.write_line("dropped while backing off");
        assert!(
            !sink.current.exists(),
            "the disk was touched while backing off"
        );
        sink.state.lock().unwrap().retry_at = None;
        sink.write_line("lands once the path is usable");
        let written = fs::read_to_string(&sink.current).unwrap();
        assert!(
            written.contains("lands once the path is usable"),
            "{written}"
        );
        assert!(!written.contains("refused by the open"));
        assert_eq!(sink.state.lock().unwrap().dropped, 2);
    }

    /// Counters saturate rather than wrap, and a saturated failure count still
    /// retires the sink instead of computing a backoff from it.
    #[test]
    fn saturated_counters_neither_wrap_nor_overflow_the_backoff() {
        let mut state = SinkState {
            file: None,
            bytes: 0,
            degraded: None,
            retired: false,
            dropped: u64::MAX,
            failures: u32::MAX - 1,
            retry_at: None,
            cause: String::new(),
            marker_owed: false,
            inject_write_errors: 0,
        };
        state.note_failure("EIO".into());
        assert_eq!((state.dropped, state.failures), (u64::MAX, u32::MAX));
        assert!(state.retired && state.retry_at.is_none());
    }

    #[test]
    fn the_backoff_grows_and_is_capped() {
        let mut state = SinkState {
            file: None,
            bytes: 0,
            degraded: None,
            retired: false,
            dropped: 0,
            failures: 0,
            retry_at: None,
            cause: String::new(),
            marker_owed: false,
            inject_write_errors: 0,
        };
        let mut waits = Vec::new();
        for _ in 1..MAX_CONSECUTIVE_FAILURES {
            let before = std::time::Instant::now();
            state.note_failure("EIO".into());
            waits.push(state.retry_at.unwrap() - before);
        }
        assert!(waits.windows(2).all(|w| w[1] >= w[0]), "{waits:?}");
        assert!(waits
            .iter()
            .all(|w| *w <= WRITE_BACKOFF_CAP + std::time::Duration::from_secs(1)));
        assert!(waits[0] >= WRITE_BACKOFF_BASE);
    }

    #[test]
    fn waiting_for_the_generation_lock_does_not_hold_the_state_mutex() {
        let dir = tempfile::tempdir().unwrap();
        let sink = Arc::new(FileSink::open_in(dir.path(), "gitpulse"));
        let held = sink.generation_lock().unwrap();
        let writer = {
            let sink = Arc::clone(&sink);
            std::thread::spawn(move || sink.write_line("spins on the lock"))
        };
        // Let the writer reach its spin on the held lock.
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            sink.state.try_lock().is_ok(),
            "the state mutex was held across the lock spin"
        );
        drop(held);
        writer.join().unwrap();
    }

    #[test]
    fn dense_generations_only_decode_the_requested_tail_capacity() {
        let mut bytes = b"secret=x\n".repeat(100_000);
        bytes.extend_from_slice(b"newest diagnostic\n");
        assert!(bytes.len() < LOG_FILE_MAX_BYTES as usize);
        let decoded = read_lines(
            Path::new("history.log"),
            ReadGeneration {
                bytes,
                ..ReadGeneration::default()
            },
        );
        assert_eq!(decoded.lines.len(), TAIL_MAX_LINES);
        assert_eq!(decoded.lines.last().unwrap(), "newest diagnostic");
        assert!(decoded.lines.iter().all(|line| !line.contains("secret=x")));
        assert!(decoded.degraded.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn log_directory_alias_does_not_change_foreign_permissions_or_contents() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let foreign = dir.path().join("foreign");
        fs::create_dir(&foreign).unwrap();
        fs::set_permissions(&foreign, fs::Permissions::from_mode(0o750)).unwrap();
        let alias = dir.path().join("logs");
        symlink(&foreign, &alias).unwrap();
        let sink = FileSink::open_in(&alias, "gitpulse");
        sink.write_line("must not land in foreign directory");
        assert_eq!(
            fs::metadata(&foreign).unwrap().permissions().mode() & 0o777,
            0o750
        );
        assert_eq!(fs::read_dir(&foreign).unwrap().count(), 0);
        assert!(sink.tail(10).degraded.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn failed_rotation_preserves_existing_bytes_and_refuses_a_substituted_link() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let sink = FileSink::open_in(dir.path(), "gitpulse");
        use std::os::unix::fs::PermissionsExt;
        let foreign = dir.path().join("foreign");
        fs::write(&foreign, "private sentinel").unwrap();
        fs::remove_file(&sink.current).unwrap();
        symlink(&foreign, &sink.current).unwrap();
        // The rename is refused: a directory that cannot be written to.
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).unwrap();
        sink.rotate(&mut sink.state.lock().unwrap());
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        if !sink.state.lock().unwrap().retired {
            return; // privileges that ignore directory modes cannot refuse a rename
        }
        assert_eq!(fs::read_to_string(foreign).unwrap(), "private sentinel");
        assert!(sink.tail(10).degraded.is_some());
        assert!(
            retention::newest_archive(dir.path(), "gitpulse").is_none(),
            "a refused rotation leaves no archive behind"
        );
    }

    #[cfg(unix)]
    #[test]
    fn rotation_renames_a_substituted_link_and_never_writes_through_it() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let sink = FileSink::open_in(dir.path(), "gitpulse");
        let foreign = dir.path().join("foreign");
        fs::write(&foreign, "private sentinel").unwrap();
        fs::remove_file(&sink.current).unwrap();
        symlink(&foreign, &sink.current).unwrap();
        sink.rotate(&mut sink.state.lock().unwrap());
        assert_eq!(fs::read_to_string(&foreign).unwrap(), "private sentinel");
        let live = fs::symlink_metadata(&sink.current).unwrap();
        assert!(
            live.is_file(),
            "the live path is a fresh regular file again"
        );
    }

    // ---- dated rotation -------------------------------------------------

    // 2026-11-28T00:00:05Z, five seconds into the day after the file's last write.
    fn just_after_midnight() -> u64 {
        1_795_824_005
    }
    // 2026-11-28T12:00:00Z.
    fn midday() -> u64 {
        1_795_867_200
    }

    fn set_modified(path: &Path, epoch_secs: u64) {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(epoch_secs))
            .unwrap();
    }

    #[test]
    fn a_new_utc_day_rotates_the_live_file_into_a_dated_archive() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = FileSink::unopened(dir.path(), "waylode", false);
        sink.write_line("written yesterday");
        // 23:59:59 the day before.
        set_modified(&sink.current, 1_795_823_999);
        sink.clock = just_after_midnight;
        sink.write_line("written today");

        // Named for when its lines were written, not for when it was rolled.
        let archive = dir.path().join("waylode.2026-11-27T235959Z.log");
        let archived = fs::read_to_string(&archive).expect("yesterday's file was archived by day");
        assert!(archived.contains("written yesterday"), "{archived}");
        assert!(!archived.contains("written today"), "{archived}");
        let live = fs::read_to_string(&sink.current).unwrap();
        assert!(live.contains("written today"), "{live}");
        assert!(!live.contains("written yesterday"), "{live}");
        assert!(
            live.contains("rotated pid"),
            "a day rotation announces itself: {live}"
        );
    }

    #[test]
    fn the_same_day_does_not_rotate_and_an_empty_file_is_never_archived() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = FileSink::unopened(dir.path(), "waylode", false);
        sink.clock = midday;
        sink.write_line("early");
        // 01:00 the same day.
        set_modified(&sink.current, 1_795_827_600);
        sink.write_line("later");
        assert!(retention::newest_archive(dir.path(), "waylode").is_none());
        let live = fs::read_to_string(&sink.current).unwrap();
        assert!(live.contains("early") && live.contains("later"), "{live}");

        let empty = tempfile::tempdir().unwrap();
        fs::write(empty.path().join("waylode.log"), "").unwrap();
        set_modified(&empty.path().join("waylode.log"), 1_000_000);
        let mut sink = FileSink::unopened(empty.path(), "waylode", false);
        sink.clock = midday;
        sink.write_line("first");
        assert!(retention::newest_archive(empty.path(), "waylode").is_none());
    }

    #[test]
    fn two_rotations_in_one_second_keep_both_archives() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = FileSink::unopened(dir.path(), "waylode", false);
        sink.clock = just_after_midnight;
        for round in 0..2 {
            sink.write_line(&format!("round {round}"));
            set_modified(&sink.current, 1_795_823_999);
            sink.write_line("trigger");
        }
        let archives: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with("waylode.2026-"))
            .collect();
        assert_eq!(archives.len(), 2, "{archives:?}");
    }

    #[test]
    fn the_tail_reads_the_newest_archive_and_the_live_file_only() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("waylode.2026-11-20T000000Z.log"),
            "ancient\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("waylode.2026-11-27T000000Z.log"),
            "yesterday-a\nyesterday-b\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("waylode-mcp.2026-11-28T000000Z.log"),
            "foreign\n",
        )
        .unwrap();
        let sink = FileSink::unopened(dir.path(), "waylode", false);
        sink.write_line("today");
        let tail = sink.tail(TAIL_MAX_LINES);
        assert_eq!(
            tail.lines,
            ["yesterday-a", "yesterday-b", "today"],
            "{tail:?}"
        );
        assert_eq!(tail.degraded, None);
    }

    #[test]
    fn the_session_marker_names_the_build_and_platform() {
        let marker = session_marker("waylode", "start");
        assert!(marker.starts_with("--- waylode start pid "), "{marker}");
        assert!(marker.ends_with(" ---"), "{marker}");
        let build = format!(
            "(v{}, {} {})",
            crate::updates::CURRENT_VERSION,
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        assert!(marker.contains(&build), "{marker}");
    }

    // ---- level ----------------------------------------------------------

    #[test]
    fn level_names_parse_in_any_case_and_a_misspelling_is_not_a_level() {
        for (text, level) in [
            ("error", LevelFilter::Error),
            ("WARN", LevelFilter::Warn),
            (" Info ", LevelFilter::Info),
            ("debug", LevelFilter::Debug),
            ("TRACE", LevelFilter::Trace),
        ] {
            assert_eq!(parse_level(text), Some(level), "{text}");
        }
        for bad in ["", "verbose", "warning", "3", "off"] {
            assert_eq!(parse_level(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_runtime_switch_changes_what_every_clone_admits() {
        let logger = RingLogger::new(LevelFilter::Info);
        let clone = logger.clone();
        let debug = |logger: &RingLogger, module: &'static str| {
            logger.log(
                &Record::builder()
                    .level(Level::Debug)
                    .target("t")
                    .module_path_static(Some(module))
                    .args(format_args!("detail"))
                    .build(),
            );
        };
        debug(&logger, "waylode_lib::hooks");
        assert!(logger.snapshot_tail(10).is_empty(), "debug is off at info");
        clone.set_max_level(detailed_target(true, LevelFilter::Info));
        debug(&logger, "waylode_lib::hooks");
        debug(&logger, "ignore::walk");
        assert_eq!(
            messages_of(&logger.snapshot_tail(10)),
            vec!["detail"],
            "our debug is admitted, a dependency's still is not"
        );
        clone.set_max_level(detailed_target(false, LevelFilter::Info));
        assert_eq!(logger.max_level(), LevelFilter::Info);
    }

    #[test]
    fn turning_detail_off_returns_to_the_starting_level_not_a_fixed_one() {
        assert_eq!(detailed_target(true, LevelFilter::Info), LevelFilter::Debug);
        assert_eq!(
            detailed_target(true, LevelFilter::Trace),
            LevelFilter::Trace
        );
        assert_eq!(detailed_target(false, LevelFilter::Warn), LevelFilter::Warn);
        assert_eq!(
            detailed_target(false, LevelFilter::Debug),
            LevelFilter::Debug
        );
    }

    #[test]
    fn tail_spans_both_generations_oldest_first_and_clamps() {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("gitpulse.log.1"), "older-a\nolder-b\n").expect("seed");
        let logger = sunk(dir.path(), "gitpulse");
        let sink = logger.sink.clone().expect("sink");
        sink.write_line("newer-a");

        let all = sink.tail(TAIL_MAX_LINES);
        assert_eq!(all.lines.first().map(String::as_str), Some("older-a"));
        assert_eq!(all.lines.last().map(String::as_str), Some("newer-a"));
        assert_eq!(
            all.degraded, None,
            "a healthy sink claims nothing is missing"
        );
        assert!(all.path.ends_with("gitpulse.log"), "{}", all.path);

        assert_eq!(sink.tail(1).lines, vec!["newer-a".to_string()]);
        assert_eq!(sink.tail(0).lines.len(), 1, "clamp raises 0 to 1");
        assert!(sink.tail(usize::MAX).lines.len() <= TAIL_MAX_LINES);
    }

    /// A sink that cannot write must not report the same thing as one that
    /// wrote everything: an empty tail would read as a quiet session.
    #[test]
    fn an_unwritable_directory_degrades_loudly_and_never_panics() {
        let dir = tempfile::tempdir().expect("temp dir");
        let blocked = dir.path().join("not-a-directory");
        std::fs::write(&blocked, b"occupied").expect("occupy the path");

        let sink = FileSink::open_in(&blocked, "gitpulse");
        // No panic, and the failure is still reported through the sink.
        sink.write_line("this cannot land anywhere");
        let reported = sink.tail(10);
        assert!(reported.lines.is_empty(), "nothing was written");
        let degraded = reported.degraded.expect("an unwritable sink must say so");
        assert!(
            degraded.contains("not-a-directory"),
            "the reason must name the path: {degraded}"
        );
    }

    #[test]
    fn only_shipped_binaries_get_a_log_directory_of_their_own() {
        // A test binary must never leave a file in the user's log directory,
        // which is exactly what naming the file after current_exe() invites.
        assert_eq!(sink_target(Some("waylode_lib-2a0bc691"), None), None);
        assert_eq!(sink_target(None, None), None);
        for shipped in LOGGED_BINARIES {
            let (dir, stem) = sink_target(Some(shipped), None)
                .unwrap_or_else(|| panic!("{shipped} must keep a durable log"));
            assert_eq!(stem, shipped);
            assert!(!dir.as_os_str().is_empty());
        }
    }

    #[cfg(unix)]
    #[test]
    fn root_keeps_no_log_among_a_users_files() {
        use std::os::unix::fs::{chown, MetadataExt as _};
        let home = tempfile::tempdir().expect("home");
        let logs = home.path().join("Library/Logs");
        fs::create_dir_all(&logs).expect("logs");
        if fs::metadata(&logs).expect("logs").uid() == 0 {
            // Run as root, as in a container: give the folder to somebody.
            assert!(!is_root_in_a_users_folder(0, &logs), "root's own");
            chown(&logs, Some(501), None).expect("chown");
        }
        assert!(is_root_in_a_users_folder(0, &logs), "there already");
        assert!(
            is_root_in_a_users_folder(0, &logs.join("Waylode")),
            "not made yet"
        );
        assert!(!is_root_in_a_users_folder(501, &logs), "not root");
        assert!(!is_root_in_a_users_folder(0, Path::new("/not-there/logs")));
    }

    /// A relative `XDG_STATE_HOME` or `HOME` would put the durable log inside
    /// whichever working tree the process started in.
    #[test]
    fn the_default_log_dir_ignores_a_relative_or_empty_base() {
        use crate::test_support::env::{bind_env, env_serial};
        let serial = env_serial();
        #[cfg_attr(target_os = "windows", allow(unused_variables))]
        let home = tempfile::tempdir().expect("home");

        #[cfg(target_os = "macos")]
        {
            for bad in ["", "rel-home"] {
                let _env = bind_env(&serial).set("HOME", bad);
                assert_eq!(platform_log_dir("Waylode"), None, "HOME={bad:?}");
            }
            let _env = bind_env(&serial).set("HOME", home.path());
            assert_eq!(
                platform_log_dir("Waylode"),
                Some(home.path().join("Library/Logs/Waylode"))
            );
        }
        #[cfg(target_os = "windows")]
        {
            for bad in ["", "rel-local"] {
                let _env = bind_env(&serial).set("LOCALAPPDATA", bad);
                assert_eq!(platform_log_dir("Waylode"), None, "LOCALAPPDATA={bad:?}");
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            {
                let _env = bind_env(&serial)
                    .set("XDG_STATE_HOME", ".state")
                    .set("HOME", home.path());
                assert_eq!(
                    platform_log_dir("Waylode"),
                    Some(home.path().join(".local/state/waylode"))
                );
            }
            for bad in ["", "rel-home"] {
                let _env = bind_env(&serial)
                    .set("XDG_STATE_HOME", ".state")
                    .set("HOME", bad);
                assert_eq!(platform_log_dir("Waylode"), None, "HOME={bad:?}");
            }
        }
    }

    #[test]
    fn an_explicit_directory_opts_any_binary_in() {
        let explicit = std::path::Path::new("/tmp/gitpulse-logs");
        assert_eq!(
            sink_target(Some("some-test-runner"), Some(explicit)),
            Some((explicit.to_path_buf(), "some-test-runner".to_string()))
        );
    }

    #[test]
    fn a_panic_records_the_stack_that_produced_it_not_only_its_location() {
        let _guard = HOOK_LOCK.lock().unwrap_or_else(PoisonError::into_inner);

        let original = std::panic::take_hook();
        let logger = Arc::new(RingLogger::new(LevelFilter::Trace));
        install_panic_hook_for(logger.clone());
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            panic!("stack-probe");
        }));
        std::panic::set_hook(original);
        assert!(caught.is_err());

        let lines = logger.snapshot_tail(TAIL_MAX_LINES);
        assert!(
            lines.iter().any(|l| l.contains("stack-probe")),
            "the payload is still recorded: {lines:?}"
        );
        let header = lines
            .iter()
            .find(|l| l.contains("backtrace ("))
            .expect("a panic must record the stack that produced it");
        assert!(
            header.contains("[panic]"),
            "backtrace belongs to the panic target: {header}"
        );
        // Every recorded line is one entry: a multi-line entry would forge
        // lines that no longer parse when the file is read back.
        for line in &lines {
            assert!(!line.contains('\n'), "entry spans lines: {line:?}");
        }
    }

    #[test]
    fn a_trimmed_backtrace_says_it_was_trimmed() {
        let trimmed = backtrace_lines(3);
        assert!(!trimmed.is_empty(), "a capture must produce something");
        assert!(trimmed[0].starts_with("backtrace ("), "{:?}", trimmed[0]);
        assert!(
            trimmed.len() <= 3 + 2,
            "the bound holds, plus header and elision note: {trimmed:?}"
        );
        // The whole point: a stack that stops early must not read as one that
        // ended. Only assert the notice when there was genuinely more.
        let full = backtrace_lines(usize::MAX);
        if full.len() > trimmed.len() {
            assert!(
                trimmed
                    .last()
                    .is_some_and(|l| l.contains("further lines elided")),
                "truncation must announce itself: {trimmed:?}"
            );
        }
    }

    #[test]
    fn persisted_log_states_absence_rather_than_implying_it() {
        // The global logger under `cargo test` resolves no sink, so this is
        // the real "no durable log" answer, not a fabricated one.
        init();
        let reported = persisted_log(10);
        assert!(reported.lines.is_empty());
        assert!(
            reported
                .degraded
                .as_deref()
                .is_some_and(|d| d.contains(LOG_DIR_ENV)),
            "absence must be stated, and say how to change it: {reported:?}"
        );
    }

    /// Regression: `bound_utf8` sliced `LOG_TRUNCATION_MARKER` at a raw byte
    /// index. The marker carries two U+2026 ellipses, so every budget landing
    /// inside one panicked — the same char-boundary class as the
    /// `parse_co_authors` crash, but sited in the panic hook's own formatter,
    /// where a panic re-enters the hook and aborts the process.
    ///
    /// Swept rather than spot-checked: the failing budgets (2, 3, 26, 27)
    /// depend on where the ellipses sit, so editing the marker text moves
    /// them. A sweep re-derives them from whatever the marker currently is.
    #[test]
    fn bound_utf8_holds_its_budget_on_a_boundary_for_every_marker_sized_budget() {
        for value in ["\u{2014}".repeat(64), "e\u{301}\u{1f600}x".repeat(32)] {
            for max_bytes in 0..=LOG_TRUNCATION_MARKER.len() {
                let out = bound_utf8(&value, max_bytes);
                assert!(
                    out.len() <= max_bytes,
                    "budget {max_bytes} overrun by {out:?}"
                );
            }
        }
    }

    /// The budget is a *byte* cap, and the head/tail split must respect it at
    /// every size — not only the comfortable ones well past the marker.
    #[test]
    fn bound_utf8_never_exceeds_its_budget_at_any_size() {
        let value = "\u{1f600}a\u{4e2d}b\u{301}".repeat(200);
        for max_bytes in 0..=value.len() + 8 {
            let out = bound_utf8(&value, max_bytes);
            assert!(
                out.len() <= max_bytes,
                "budget {max_bytes} overrun by {} bytes",
                out.len().saturating_sub(max_bytes)
            );
            // Output must itself be valid UTF-8 text, which `String` proves,
            // and must never end mid-character.
            assert!(out.is_char_boundary(out.len()));
        }
    }

    /// The diagnostics export carries the status-poll skip counters on a
    /// healthy host: one watch that skipped, one that read after events and
    /// one that is unavailable with its reason, all through the real
    /// recorder into a ring that otherwise holds nothing.
    #[cfg(unix)]
    #[test]
    fn the_export_carries_the_poll_skip_counters_of_all_three_states() {
        use crate::watcher::skip::PollSkip;
        use std::time::Instant;
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let now = Instant::now();

        let firing = PollSkip::new(Some(&root), true);
        let first = firing.begin(now, true);
        firing.settle(first.keep_under.unwrap(), &[], now);
        assert!(firing.begin(now, true).served.is_some());

        let busy = PollSkip::new(Some(&root), true);
        let first = busy.begin(now, true);
        busy.settle(first.keep_under.unwrap(), &[], now);
        busy.event();
        assert!(busy.begin(now, true).served.is_none());

        let unavailable = PollSkip::new(Some(&root), false);
        assert!(unavailable.begin(now, true).served.is_none());

        let line = crate::watcher::skip::summary_if_changed()
            .expect("decisions were made, so there is something to record");
        let logger = RingLogger::new(LevelFilter::Info);
        record_poll_skip_into(&logger, &line);
        let tail = logger.snapshot_tail(10);
        assert_eq!(tail.len(), 1, "{tail:?}");
        let exported = &tail[0];
        assert!(exported.contains("[watcher] [poll-skip] "), "{exported}");
        let count = |key: &str| -> u64 {
            let at = exported
                .find(key)
                .unwrap_or_else(|| panic!("{key} in {exported}"));
            exported[at + key.len()..]
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap()
        };
        // Other tests share the process totals, so each state is at least ours.
        assert!(count("skipped=") >= 1, "{exported}");
        assert!(count("read_after_events=") >= 2, "{exported}");
        assert!(count("unavailable_not_recursive=") >= 1, "{exported}");
    }

    #[test]
    fn waylode_log_dir_and_first_party_module_roots() {
        let log_dir = default_log_dir().expect("default_log_dir resolves");
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        assert!(log_dir.to_string_lossy().contains("Waylode"), "{log_dir:?}");
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        assert!(log_dir.ends_with("waylode"), "{log_dir:?}");

        assert!(is_first_party_module("waylode_hook::cli"));
        assert!(is_first_party_module("wayloded::catchup"));
        assert!(is_first_party_module("waylode_lib::hooks"));
        assert!(!is_first_party_module("globset::something"));
    }
}
