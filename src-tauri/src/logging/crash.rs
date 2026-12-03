//! What a launch needs to know about how the last one ended.
//!
//! Three things can leave a mark in `<log dir>/crash/`:
//!
//! * `pending.json` — a crash marker. The panic hook writes one (kind
//!   `panic`), the macOS web-content handler writes one (`web_content`), and
//!   a launch that finds a leftover sentinel promotes it to one (`unclean_exit`).
//! * `session.json` — the sentinel: written once single-instance ownership is
//!   established, removed by the one teardown every *clean* way out runs. A
//!   sentinel that survives to the next launch is an exit nobody asked for
//!   (abort, OOM kill, power loss, force quit).
//! * `dismissed.json` — the signatures of crashes the user said not to ask
//!   about again.
//!
//! Nothing here sends anything. The marker is local until the person clicks a
//! send button in the crash dialog; see PRIVACY.md.
//!
//! The panic hook calls [`record_panic`], so everything on that path is written
//! to never panic itself (a panic raised while one unwinds aborts the process)
//! and to take no lock another thread can hold across a panic.

use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// Layout version of every file here. A file with another number is discarded
/// loudly rather than half-read.
const SCHEMA: u32 = 1;
const MARKER_FILE: &str = "pending.json";
const SESSION_FILE: &str = "session.json";
const DISMISSED_FILE: &str = "dismissed.json";
/// No file here is read past this size: a corrupt or hostile one must not be
/// pulled whole into memory at startup.
const MAX_FILE_BYTES: u64 = 64 * 1024;
const MAX_MESSAGE_BYTES: usize = 2048;
const MAX_LOCATION_BYTES: usize = 256;
const MAX_FRAMES: usize = 60;
const MAX_FRAME_BYTES: usize = 300;
const MAX_FIELD_BYTES: usize = 64;
/// Dismissals kept; the oldest go first.
const MAX_DISMISSED: usize = 64;
/// Log lines offered with a report.
pub(crate) const MAX_TAIL_LINES: usize = 200;
pub(crate) const MAX_TAIL_BYTES: usize = 32 * 1024;
/// A second panic this close behind the first is almost always its fallout
/// (a poisoned lock, a closed channel) and would overwrite the cause.
const PANIC_BURST_SECS: u64 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrashKind {
    Panic,
    WebContent,
    UncleanExit,
}

impl CrashKind {
    /// Which marker survives when two land in one session.
    fn rank(self) -> u8 {
        match self {
            Self::Panic => 3,
            Self::WebContent => 2,
            Self::UncleanExit => 1,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Panic => "panic",
            Self::WebContent => "web_content",
            Self::UncleanExit => "unclean_exit",
        }
    }
}

/// One crash, described by the build that crashed (not the one reading it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashMarker {
    pub schema: u32,
    pub kind: CrashKind,
    /// `<pid>-<start epoch seconds>`: ties a marker to the process that wrote it.
    pub session_id: String,
    pub version: String,
    /// `stable` or `beta`, from the version's pre-release tag.
    pub channel: String,
    /// `release` or `debug`.
    pub build: String,
    pub os: String,
    pub arch: String,
    pub at_secs: u64,
    pub message: String,
    pub location: String,
    pub backtrace: Vec<String>,
}

impl CrashMarker {
    fn for_this_build(kind: CrashKind, session_id: &str, at_secs: u64) -> Self {
        let version = crate::updates::CURRENT_VERSION;
        Self {
            schema: SCHEMA,
            kind,
            session_id: session_id.to_string(),
            version: version.to_string(),
            channel: if version.contains('-') {
                "beta"
            } else {
                "stable"
            }
            .to_string(),
            build: if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            }
            .to_string(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            at_secs,
            message: String::new(),
            location: String::new(),
            backtrace: Vec::new(),
        }
    }

    /// Every field redacted and bounded. Applied on the way in (so the file on
    /// disk is already safe) and on the way out (so a file from another build,
    /// or one edited by hand, is too).
    fn sanitized(mut self) -> Self {
        let clean =
            |text: &str, max: usize| super::bound_utf8(&crate::ledger::redact::text(text), max);
        self.session_id = super::bound_utf8(&self.session_id, MAX_FIELD_BYTES);
        self.version = super::bound_utf8(&self.version, MAX_FIELD_BYTES);
        self.channel = super::bound_utf8(&self.channel, MAX_FIELD_BYTES);
        self.build = super::bound_utf8(&self.build, MAX_FIELD_BYTES);
        self.os = super::bound_utf8(&self.os, MAX_FIELD_BYTES);
        self.arch = super::bound_utf8(&self.arch, MAX_FIELD_BYTES);
        self.message = clean(&self.message, MAX_MESSAGE_BYTES);
        self.location = clean(&self.location, MAX_LOCATION_BYTES);
        self.backtrace.truncate(MAX_FRAMES);
        for frame in &mut self.backtrace {
            *frame = clean(frame.trim_end(), MAX_FRAME_BYTES);
        }
        self
    }
}

/// The identity of a crash for "don't ask again": the same kind of failure at
/// the same place in the same build. FNV-1a, because `DefaultHasher` is not
/// stable across releases and a stored signature must outlive one.
pub fn signature(marker: &CrashMarker) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in [
        marker.kind.label(),
        marker.version.as_str(),
        marker.location.as_str(),
    ] {
        for byte in part.bytes().chain(std::iter::once(0)) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

// ---- files ----------------------------------------------------------------

fn ensure_dir(dir: &Path) -> Result<(), String> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => return Ok(()),
        Ok(_) => return Err(format!("{} is not a plain directory", dir.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("inspect {}: {error}", dir.display())),
    }
    fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("secure {}: {e}", dir.display()))?;
    }
    Ok(())
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Writes `name` whole or not at all: a temp file in the same directory, then a
/// rename, so a reader (or a second panic) never sees half a file.
fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(format!(
            "{name} would be {} bytes, over the {MAX_FILE_BYTES} cap",
            bytes.len()
        ));
    }
    ensure_dir(dir)?;
    let temp = dir.join(format!(
        "{name}.tmp-{}-{}",
        std::process::id(),
        TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let written = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        super::secure_file(&file)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, dir.join(name))
    })();
    written.map_err(|error| {
        let _ = fs::remove_file(&temp);
        format!("write {name}: {error}")
    })
}

fn remove(dir: &Path, name: &str) -> Result<(), String> {
    match fs::remove_file(dir.join(name)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("remove {name}: {error}")),
    }
}

/// Why a file could not be read. `corrupt` means the file itself is wrong
/// (not a regular file, too large) and may be removed; otherwise the failure
/// was the disk's, possibly transient, and the file is left alone.
#[derive(Debug)]
struct ReadFailure {
    reason: String,
    corrupt: bool,
}

impl ReadFailure {
    fn io(reason: String) -> Self {
        Self {
            reason,
            corrupt: false,
        }
    }

    fn corrupt(reason: String) -> Self {
        Self {
            reason,
            corrupt: true,
        }
    }
}

/// `Ok(None)` is only "no such file"; every other way of not reading is an error.
fn read_bounded(dir: &Path, name: &str) -> Result<Option<Vec<u8>>, ReadFailure> {
    let path = dir.join(name);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ReadFailure::io(format!("inspect {name}: {error}"))),
    };
    if !meta.is_file() {
        return Err(ReadFailure::corrupt(format!(
            "{name} is not a regular file"
        )));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(ReadFailure::corrupt(format!(
            "{name} is {} bytes, over the {MAX_FILE_BYTES} cap",
            meta.len()
        )));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    fs::File::open(&path)
        .and_then(|file| file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| ReadFailure::io(format!("read {name}: {e}")))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(ReadFailure::corrupt(format!(
            "{name} grew past the {MAX_FILE_BYTES} cap while it was read"
        )));
    }
    Ok(Some(bytes))
}

#[derive(Debug, PartialEq, Eq)]
enum Loaded {
    Absent,
    Present(Box<CrashMarker>),
    /// Not understood. The reason is for the log, not the user. A file that is
    /// itself wrong has been removed; one the disk merely failed to read is
    /// still there.
    Unreadable(String),
}

/// Reads a marker file. One that is itself wrong is removed — it would
/// otherwise be found, and fail, on every launch — and reported as unreadable,
/// never as "no crash". A transient read error removes nothing.
fn load(dir: &Path, name: &str) -> Loaded {
    let bytes = match read_bounded(dir, name) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Loaded::Absent,
        Err(failure) => {
            if failure.corrupt {
                let _ = remove(dir, name);
            }
            return Loaded::Unreadable(failure.reason);
        }
    };
    match serde_json::from_slice::<CrashMarker>(&bytes) {
        Ok(marker) if marker.schema == SCHEMA => Loaded::Present(Box::new(marker.sanitized())),
        Ok(marker) => {
            let _ = remove(dir, name);
            Loaded::Unreadable(format!(
                "{name} has schema {}, expected {SCHEMA}",
                marker.schema
            ))
        }
        Err(error) => {
            let _ = remove(dir, name);
            Loaded::Unreadable(format!("{name} is not a crash marker: {error}"))
        }
    }
}

fn store(dir: &Path, name: &str, marker: &CrashMarker) -> Result<(), String> {
    let bytes = serde_json::to_vec(&marker.clone().sanitized())
        .map_err(|e| format!("encode {name}: {e}"))?;
    write_atomic(dir, name, &bytes)
}

// ---- the session ----------------------------------------------------------

/// Reads how the previous launch ended, then marks this one as running.
///
/// A leftover marker wins (it carries the panic); otherwise a leftover sentinel
/// is promoted to an `unclean_exit` marker. Either way the result is on disk in
/// `pending.json`, so a dialog that is never answered is offered again.
fn begin_session_in(
    dir: &Path,
    session_id: &str,
    now_secs: u64,
) -> Result<Option<CrashMarker>, String> {
    ensure_dir(dir)?;
    let mut notes = Vec::new();
    let mut read = |name: &str| match load(dir, name) {
        Loaded::Present(marker) => Some(*marker),
        Loaded::Absent => None,
        Loaded::Unreadable(reason) => {
            notes.push(reason);
            None
        }
    };
    let pending = read(MARKER_FILE);
    let sentinel = read(SESSION_FILE);
    let previous = match (pending, sentinel) {
        (Some(marker), _) => Some(marker),
        (None, Some(mut sentinel)) => {
            sentinel.kind = CrashKind::UncleanExit;
            sentinel.message =
                "The previous session did not shut down cleanly: it ended without the normal quit path, and no panic was recorded."
                    .to_string();
            store(dir, MARKER_FILE, &sentinel)?;
            Some(sentinel)
        }
        (None, None) => None,
    };
    // Written last: if anything above failed, the old sentinel is still the
    // evidence and this launch has not yet claimed to be running.
    store(
        dir,
        SESSION_FILE,
        &CrashMarker::for_this_build(CrashKind::UncleanExit, session_id, now_secs),
    )?;
    for note in notes {
        log::warn!(target: "crash", "an unreadable crash file: {note}");
    }
    Ok(previous)
}

/// Whether an exit was clean, as the files record it: the sentinel goes, and a
/// panic marker this same session wrote goes with it — the process outlived the
/// panic and quit by the normal path, so it did not "quit unexpectedly". A
/// web-content marker stays: the window did crash, and the person saw it.
fn clean_exit_in(dir: &Path, session_id: &str) -> Result<(), String> {
    if let Loaded::Present(marker) = load(dir, MARKER_FILE) {
        if marker.session_id == session_id && marker.kind == CrashKind::Panic {
            remove(dir, MARKER_FILE)?;
        }
    }
    remove(dir, SESSION_FILE)
}

/// Writes `marker` unless a stronger one from this session is already there.
/// Equal rank replaces only when `replace_equal`.
fn record_in(dir: &Path, marker: &CrashMarker, replace_equal: bool) -> Result<(), String> {
    if let Loaded::Present(existing) = load(dir, MARKER_FILE) {
        if existing.session_id == marker.session_id {
            let (old, new) = (existing.kind.rank(), marker.kind.rank());
            if old > new || (old == new && !replace_equal) {
                return Ok(());
            }
        }
    }
    store(dir, MARKER_FILE, marker)
}

// ---- the process ----------------------------------------------------------

struct Armed {
    dir: PathBuf,
    session_id: String,
    last_panic_secs: AtomicU64,
}

/// Set by the app (and only the app): the other binaries that install the panic
/// hook — the MCP server, the hook runner, the daemons — must not leave a
/// "Waylode quit unexpectedly" for the next app launch. `RwLock`, not a
/// `OnceLock`, so a test can arm and disarm; the hook only ever `try_read`s.
static ARMED: RwLock<Option<Arc<Armed>>> = RwLock::new(None);

fn armed() -> Option<Arc<Armed>> {
    ARMED.try_read().ok().and_then(|slot| slot.clone())
}

fn arm(dir: PathBuf, session_id: String) {
    let mut slot = ARMED
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = Some(Arc::new(Armed {
        dir,
        session_id,
        last_panic_secs: AtomicU64::new(0),
    }));
}

#[cfg(test)]
pub(crate) fn disarm_for_tests() {
    *ARMED
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

#[cfg(test)]
pub(crate) fn pending_for_tests(dir: &Path) -> Option<CrashMarker> {
    match load(dir, MARKER_FILE) {
        Loaded::Present(marker) => Some(*marker),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) fn arm_for_tests(dir: PathBuf, session_id: &str) {
    arm(dir, session_id.to_string());
}

fn crash_dir() -> Option<PathBuf> {
    let base = super::sink_location()
        .map(|(dir, _)| dir)
        .or_else(super::default_log_dir)?;
    Some(base.join("crash"))
}

/// Called once, after this process owns the single-instance slot: reads how the
/// last launch ended and arms the panic hook's marker. Never fails the launch.
pub fn begin_session() {
    let Some(dir) = crash_dir() else {
        log::warn!(target: "crash", "no log directory, so crashes cannot be recorded for the next launch");
        return;
    };
    let now = super::now_epoch_secs();
    let session_id = format!("{}-{now}", std::process::id());
    match begin_session_in(&dir, &session_id, now) {
        Ok(Some(previous)) => log::warn!(
            target: "crash",
            "the previous session ended abnormally ({}, v{})",
            previous.kind.label(),
            previous.version
        ),
        Ok(None) => {}
        Err(error) => {
            log::warn!(target: "crash", "could not read or write the session sentinel: {error}")
        }
    }
    arm(dir, session_id);
}

/// The clean-exit seam: `teardown::run`, which every quit and every signal
/// shutdown reaches.
pub fn mark_clean_exit() {
    let Some(armed) = armed() else { return };
    if let Err(error) = clean_exit_in(&armed.dir, &armed.session_id) {
        log::warn!(target: "crash", "could not clear the session sentinel: {error}");
    }
}

/// The panic hook's call. Returns the failure, if any, for the hook to log; it
/// must not panic and must not wait on a lock.
pub(crate) fn record_panic(
    message: &str,
    location: &str,
    backtrace: &[String],
) -> Result<(), String> {
    let Some(armed) = armed() else { return Ok(()) };
    record_panic_for(
        &armed,
        super::now_epoch_secs(),
        message,
        location,
        backtrace,
    )
}

/// [`record_panic`] against an explicit session and clock, so the burst rule is
/// testable without the process-global hook.
fn record_panic_for(
    armed: &Armed,
    now: u64,
    message: &str,
    location: &str,
    backtrace: &[String],
) -> Result<(), String> {
    let previous = armed.last_panic_secs.swap(now.max(1), Ordering::AcqRel);
    // The first panic of a burst is the cause; later ones are its fallout.
    if previous != 0 && now.saturating_sub(previous) <= PANIC_BURST_SECS {
        return Ok(());
    }
    let mut marker = CrashMarker::for_this_build(CrashKind::Panic, &armed.session_id, now);
    marker.message = message.to_string();
    marker.location = location.to_string();
    marker.backtrace = backtrace.to_vec();
    record_in(&armed.dir, &marker, true)
}

/// The macOS web-content handler's call: the window's renderer died and the app
/// lived. Not a panic, so it never replaces one.
pub(crate) fn record_web_content(label: &str) {
    let Some(armed) = armed() else { return };
    let mut marker = CrashMarker::for_this_build(
        CrashKind::WebContent,
        &armed.session_id,
        super::now_epoch_secs(),
    );
    marker.message = format!("The web content process of window '{label}' terminated.");
    if let Err(error) = record_in(&armed.dir, &marker, true) {
        log::warn!(target: "crash", "could not record the web-content crash: {error}");
    }
}

// ---- dismissals -----------------------------------------------------------

#[derive(Debug, Default, Serialize, Deserialize)]
struct Dismissed {
    schema: u32,
    signatures: Vec<String>,
}

fn load_dismissed(dir: &Path) -> Dismissed {
    let empty = || Dismissed {
        schema: SCHEMA,
        signatures: Vec::new(),
    };
    let bytes = match read_bounded(dir, DISMISSED_FILE) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return empty(),
        Err(failure) => {
            // Unreadable means "ask again", never "stay quiet forever". Only a
            // list that is itself wrong is removed; a transient read error
            // keeps it for the next look.
            if failure.corrupt {
                let _ = remove(dir, DISMISSED_FILE);
            }
            return empty();
        }
    };
    match serde_json::from_slice::<Dismissed>(&bytes) {
        Ok(list) if list.schema == SCHEMA => list,
        _ => {
            let _ = remove(dir, DISMISSED_FILE);
            empty()
        }
    }
}

fn is_dismissed(dir: &Path, signature: &str) -> bool {
    load_dismissed(dir)
        .signatures
        .iter()
        .any(|s| s == signature)
}

fn dismiss(dir: &Path, signature: &str) -> Result<(), String> {
    let mut list = load_dismissed(dir);
    list.signatures.retain(|s| s != signature);
    list.signatures.push(signature.to_string());
    let excess = list.signatures.len().saturating_sub(MAX_DISMISSED);
    list.signatures.drain(..excess);
    let bytes = serde_json::to_vec(&list).map_err(|e| format!("encode dismissals: {e}"))?;
    write_atomic(dir, DISMISSED_FILE, &bytes)
}

// ---- what the dialog is given ---------------------------------------------

/// A pending crash as the dialog sees it: redacted, bounded, with the tail of
/// the crashed session's log.
#[derive(Debug, Clone, Serialize)]
pub struct CrashReportView {
    pub marker: CrashMarker,
    pub signature: String,
    pub home_dir: String,
    pub log_tail: Vec<String>,
    /// Why the tail is short or absent, when it is.
    pub log_note: Option<String>,
}

/// The pid at the front of a session id.
fn pid_of(session_id: &str) -> Option<u32> {
    session_id.split('-').next()?.parse().ok()
}

/// A session marker line (`--- waylode start pid 123 at … ---`): its kind
/// (`start` when a process began, `rotated` when its file rolled over) and pid.
fn marker_line(line: &str) -> Option<(&str, u32)> {
    let mut words = line.strip_prefix("--- ")?.split(' ');
    let (_stem, kind, pid_word, pid) = (words.next()?, words.next()?, words.next()?, words.next()?);
    (pid_word == "pid").then_some(())?;
    Some((kind, pid.parse().ok()?))
}

/// The last marker for `pid`, preferring the one where that process started.
fn last_marker_of(lines: &[String], pid: u32) -> Option<usize> {
    let kind_of =
        |l: &str| marker_line(l).and_then(|(kind, p)| (p == pid).then_some(kind == "start"));
    lines
        .iter()
        .rposition(|l| kind_of(l) == Some(true))
        .or_else(|| lines.iter().rposition(|l| kind_of(l).is_some()))
}

/// The crashed session's last lines: everything before this session's start
/// marker (the durable log already holds this launch's own lines), from the
/// crashed session's own start marker when it is there, newest `max_lines`
/// within `max_bytes`, redacted again on the way out.
pub(crate) fn session_tail(
    lines: &[String],
    crashed_pid: Option<u32>,
    current_pid: u32,
    max_lines: usize,
    max_bytes: usize,
) -> Vec<String> {
    // This launch begins at its own start marker; a later rotation marker of
    // the same pid is inside it, not its beginning.
    let end = last_marker_of(lines, current_pid).unwrap_or(lines.len());
    let before = &lines[..end];
    let start = crashed_pid
        .and_then(|pid| last_marker_of(before, pid))
        .unwrap_or(0);
    let mut kept: Vec<String> = Vec::new();
    let mut bytes = 0usize;
    for line in before[start..].iter().rev().take(max_lines) {
        let line = super::bound_utf8(
            &crate::ledger::redact::text(line),
            super::MAX_LOG_ENTRY_BYTES,
        );
        if bytes + line.len() + 1 > max_bytes {
            break;
        }
        bytes += line.len() + 1;
        kept.push(line);
    }
    kept.reverse();
    kept
}

/// The pending crash for the dialog, if it is one the previous launch left.
/// A marker from `current_session` is this process's own (a panic it survived,
/// a window crash it recovered from): the dialog remounts on every webview
/// reload and must not call a still-running app "quit unexpectedly".
fn view_in(
    dir: &Path,
    log: &super::PersistedLog,
    current_session: &str,
) -> Result<Option<CrashReportView>, String> {
    let marker = match load(dir, MARKER_FILE) {
        Loaded::Absent => return Ok(None),
        Loaded::Present(marker) if marker.session_id == current_session => return Ok(None),
        Loaded::Present(marker) => *marker,
        Loaded::Unreadable(reason) => {
            return Err(format!("the crash marker could not be read: {reason}"));
        }
    };
    let signature = signature(&marker);
    if is_dismissed(dir, &signature) {
        remove(dir, MARKER_FILE)?;
        return Ok(None);
    }
    let log_tail = session_tail(
        &log.lines,
        pid_of(&marker.session_id),
        std::process::id(),
        MAX_TAIL_LINES,
        MAX_TAIL_BYTES,
    );
    let log_note = match (&log.degraded, log_tail.is_empty()) {
        (Some(reason), _) => Some(format!("The log is incomplete: {reason}")),
        (None, true) => Some("No log lines from that session were found.".to_string()),
        (None, false) => None,
    };
    Ok(Some(CrashReportView {
        marker,
        signature,
        home_dir: super::retention::home_dir(),
        log_tail,
        log_note,
    }))
}

/// Forgets the pending crash if it is still the one the dialog showed.
fn resolve_in(dir: &Path, signature_shown: &str, dont_ask_again: bool) -> Result<(), String> {
    match load(dir, MARKER_FILE) {
        Loaded::Absent => Ok(()),
        Loaded::Unreadable(reason) => Err(format!("the crash marker could not be read: {reason}")),
        Loaded::Present(marker) => {
            let current = signature(&marker);
            if current != signature_shown {
                return Err("a different crash is pending now; reopen the report".to_string());
            }
            if dont_ask_again {
                dismiss(dir, &current)?;
            }
            remove(dir, MARKER_FILE)
        }
    }
}

fn pending_dir() -> Result<PathBuf, String> {
    armed()
        .map(|a| a.dir.clone())
        .ok_or_else(|| "crash reports are not recorded by this process".to_string())
}

// ---- commands -------------------------------------------------------------

/// The crash to offer a report for, if the last launch ended in one.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_crash_report_pending() -> Result<Option<CrashReportView>, String> {
    super::on_blocking_pool(|| {
        let dir = pending_dir()?;
        let session = armed().map(|a| a.session_id.clone()).unwrap_or_default();
        view_in(&dir, &super::persisted_log(MAX_TAIL_LINES * 10), &session)
    })
    .await?
}

/// "Don't send" (`dont_ask_again: false`) and "Don't ask again for this crash".
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_crash_report_resolve(
    signature: String,
    dont_ask_again: bool,
) -> Result<(), String> {
    super::on_blocking_pool(move || resolve_in(&pending_dir()?, &signature, dont_ask_again)).await?
}

/// Posts the report to the project's upstream tracker as the signed-in `gh`
/// user. Only reachable from a button the person pressed after reading the
/// exact title and body, and only while a crash with this signature is pending,
/// so it cannot be used as a general issue-creation route. One crash, one post:
/// the marker is consumed on success.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_crash_report_post(
    signature: String,
    title: String,
    body: String,
) -> Result<String, String> {
    super::on_blocking_pool(move || {
        let dir = pending_dir()?;
        match load(&dir, MARKER_FILE) {
            Loaded::Present(marker) if self::signature(&marker) == signature => {}
            _ => return Err("no crash report with this signature is pending".to_string()),
        }
        let url = crate::github::create_upstream_issue(&title, &body)
            .map_err(|e| e.message().to_string())?;
        if let Err(error) = remove(&dir, MARKER_FILE) {
            log::warn!(target: "crash", "posted the crash report but could not clear its marker: {error}");
        }
        Ok(url)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    fn marker(kind: CrashKind, session: &str, message: &str, location: &str) -> CrashMarker {
        let mut m = CrashMarker::for_this_build(kind, session, 1_000);
        m.message = message.to_string();
        m.location = location.to_string();
        m.backtrace = vec!["   0: waylode::main".to_string()];
        m
    }

    fn pending(dir: &Path) -> Loaded {
        load(dir, MARKER_FILE)
    }

    #[test]
    fn a_launch_after_a_panic_finds_the_marker_untouched() {
        let d = dir();
        begin_session_in(d.path(), "1-1", 1).unwrap();
        record_in(
            d.path(),
            &marker(CrashKind::Panic, "1-1", "boom", "src/a.rs:1:2"),
            true,
        )
        .unwrap();
        // The process dies here: no clean exit.
        let previous = begin_session_in(d.path(), "2-2", 2)
            .unwrap()
            .expect("previous crash");
        assert_eq!(previous.kind, CrashKind::Panic);
        assert_eq!(previous.message, "boom");
        assert_eq!(previous.session_id, "1-1");
        assert!(
            matches!(pending(d.path()), Loaded::Present(_)),
            "still offered if the dialog is never answered"
        );
    }

    #[test]
    fn a_sentinel_without_a_marker_becomes_an_unclean_exit_of_the_crashed_build() {
        let d = dir();
        // Written by "the old build", with its own version.
        let mut old = CrashMarker::for_this_build(CrashKind::UncleanExit, "7-7", 5);
        old.version = "0.1.9-old".to_string();
        store(d.path(), SESSION_FILE, &old).unwrap();
        let previous = begin_session_in(d.path(), "8-8", 9)
            .unwrap()
            .expect("previous");
        assert_eq!(previous.kind, CrashKind::UncleanExit);
        assert_eq!(
            previous.version, "0.1.9-old",
            "the report describes the build that crashed"
        );
        assert!(previous.message.contains("did not shut down cleanly"));
        // And this launch has replaced the sentinel.
        match load(d.path(), SESSION_FILE) {
            Loaded::Present(current) => assert_eq!(current.session_id, "8-8"),
            other => panic!("expected the new sentinel, got {other:?}"),
        }
    }

    #[test]
    fn a_clean_exit_leaves_nothing_behind_for_the_next_launch() {
        let d = dir();
        begin_session_in(d.path(), "1-1", 1).unwrap();
        clean_exit_in(d.path(), "1-1").unwrap();
        assert_eq!(begin_session_in(d.path(), "2-2", 2).unwrap(), None);
    }

    #[test]
    fn a_panic_the_process_survived_is_not_a_crash_but_a_window_crash_still_is() {
        let d = dir();
        begin_session_in(d.path(), "1-1", 1).unwrap();
        record_in(
            d.path(),
            &marker(CrashKind::Panic, "1-1", "worker", "w.rs:1:1"),
            true,
        )
        .unwrap();
        clean_exit_in(d.path(), "1-1").unwrap();
        assert_eq!(pending(d.path()), Loaded::Absent);

        begin_session_in(d.path(), "2-2", 2).unwrap();
        record_in(
            d.path(),
            &marker(CrashKind::WebContent, "2-2", "renderer", ""),
            true,
        )
        .unwrap();
        clean_exit_in(d.path(), "2-2").unwrap();
        assert!(matches!(pending(d.path()), Loaded::Present(m) if m.kind == CrashKind::WebContent));
    }

    #[test]
    fn a_clean_exit_never_clears_another_sessions_marker() {
        let d = dir();
        record_in(
            d.path(),
            &marker(CrashKind::Panic, "1-1", "old", "o.rs:1:1"),
            true,
        )
        .unwrap();
        clean_exit_in(d.path(), "2-2").unwrap();
        assert!(matches!(pending(d.path()), Loaded::Present(m) if m.session_id == "1-1"));
    }

    #[test]
    fn a_panic_outranks_a_window_crash_and_never_the_reverse() {
        let d = dir();
        record_in(
            d.path(),
            &marker(CrashKind::WebContent, "1-1", "renderer", ""),
            true,
        )
        .unwrap();
        record_in(
            d.path(),
            &marker(CrashKind::Panic, "1-1", "boom", "a.rs:1:1"),
            true,
        )
        .unwrap();
        record_in(
            d.path(),
            &marker(CrashKind::WebContent, "1-1", "renderer again", ""),
            true,
        )
        .unwrap();
        assert!(
            matches!(pending(d.path()), Loaded::Present(m) if m.kind == CrashKind::Panic && m.message == "boom")
        );
    }

    #[test]
    fn equal_rank_keeps_the_first_unless_asked_to_replace() {
        let d = dir();
        record_in(
            d.path(),
            &marker(CrashKind::Panic, "1-1", "first", "a.rs:1:1"),
            false,
        )
        .unwrap();
        record_in(
            d.path(),
            &marker(CrashKind::Panic, "1-1", "second", "a.rs:2:1"),
            false,
        )
        .unwrap();
        assert!(matches!(pending(d.path()), Loaded::Present(m) if m.message == "first"));
        record_in(
            d.path(),
            &marker(CrashKind::Panic, "1-1", "third", "a.rs:3:1"),
            true,
        )
        .unwrap();
        assert!(matches!(pending(d.path()), Loaded::Present(m) if m.message == "third"));
    }

    #[test]
    fn the_file_is_redacted_and_bounded_before_it_is_written() {
        let d = dir();
        let mut m = marker(
            CrashKind::Panic,
            "1-1",
            &"é".repeat(MAX_MESSAGE_BYTES * 3),
            "x",
        );
        m.message
            .push_str(" token=ghp_abcdefghijklmnopqrstuvwxyz0123456789");
        m.backtrace = (0..500)
            .map(|i| format!("{i}: {}", "ü".repeat(900)))
            .collect();
        record_in(d.path(), &m, true).unwrap();
        let raw = fs::read_to_string(d.path().join(MARKER_FILE)).unwrap();
        assert!(
            raw.len() as u64 <= MAX_FILE_BYTES,
            "marker file is {} bytes",
            raw.len()
        );
        assert!(
            !raw.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
            "secret reached disk"
        );
        let Loaded::Present(back) = pending(d.path()) else {
            panic!("expected a marker")
        };
        assert!(back.message.len() <= MAX_MESSAGE_BYTES);
        assert_eq!(back.backtrace.len(), MAX_FRAMES);
        assert!(back.backtrace.iter().all(|f| f.len() <= MAX_FRAME_BYTES));
    }

    #[test]
    fn multibyte_truncation_boundaries_never_panic() {
        // A 2-byte character straddling every budget the fields use.
        for max in [
            MAX_MESSAGE_BYTES,
            MAX_LOCATION_BYTES,
            MAX_FRAME_BYTES,
            MAX_FIELD_BYTES,
            0,
            1,
            27,
        ] {
            for text in [
                "é".repeat(max + 3),
                "日".repeat(max + 3),
                format!("a{}", "🦀".repeat(max + 3)),
            ] {
                let out = super::super::bound_utf8(&text, max);
                if max >= 28 {
                    assert!(out.len() <= max, "len {} for budget {max}", out.len());
                }
            }
        }
        let mut m = marker(
            CrashKind::Panic,
            "1-1",
            &"日".repeat(5000),
            &"🦀".repeat(500),
        );
        m = m.sanitized();
        assert!(m.message.len() <= MAX_MESSAGE_BYTES && m.location.len() <= MAX_LOCATION_BYTES);
    }

    #[test]
    fn a_corrupt_or_foreign_marker_is_discarded_loudly_not_read_as_no_crash() {
        let d = dir();
        fs::create_dir_all(d.path()).unwrap();
        for bytes in [
            &b"{not json"[..],
            b"",
            &[0xff, 0xfe, 0x00][..],
            br#"{"schema":99}"#,
        ] {
            fs::write(d.path().join(MARKER_FILE), bytes).unwrap();
            assert!(
                matches!(pending(d.path()), Loaded::Unreadable(_)),
                "{bytes:?}"
            );
            assert!(
                !d.path().join(MARKER_FILE).exists(),
                "a discarded file must not be re-found next launch"
            );
        }
        fs::write(d.path().join(MARKER_FILE), b"{oops").unwrap();
        // The launch itself survives a corrupt file and still arms this session.
        assert_eq!(begin_session_in(d.path(), "3-3", 3).unwrap(), None);
        assert!(matches!(load(d.path(), SESSION_FILE), Loaded::Present(_)));
    }

    #[test]
    fn an_oversized_marker_is_refused_without_being_read_whole() {
        let d = dir();
        fs::write(
            d.path().join(MARKER_FILE),
            vec![b'x'; (MAX_FILE_BYTES + 1) as usize],
        )
        .unwrap();
        let failure = read_bounded(d.path(), MARKER_FILE).unwrap_err();
        assert!(failure.reason.contains("cap") && failure.corrupt);
        assert!(matches!(pending(d.path()), Loaded::Unreadable(_)));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_marker_or_directory_is_refused() {
        let d = dir();
        let real = d.path().join("real");
        fs::create_dir_all(&real).unwrap();
        let target = real.join("t.json");
        fs::write(&target, b"{}").unwrap();
        std::os::unix::fs::symlink(&target, real.join(MARKER_FILE)).unwrap();
        assert!(
            read_bounded(&real, MARKER_FILE).is_err(),
            "a link is not a marker"
        );
        let link = d.path().join("crash");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(
            ensure_dir(&link).is_err(),
            "a linked crash directory is refused"
        );
    }

    #[test]
    fn concurrent_writers_never_leave_a_torn_file() {
        let d = dir();
        let path = d.path().to_path_buf();
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let path = path.clone();
                std::thread::spawn(move || {
                    (0..25)
                        .filter(|n| {
                            let m =
                                marker(CrashKind::Panic, "1-1", &format!("t{i}-{n}"), "c.rs:1:1");
                            // A rename can lose a race on some platforms; what must hold is the end state.
                            record_in(&path, &m, true).is_ok()
                        })
                        .count()
                })
            })
            .collect();
        let written: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
        assert!(written > 0, "no writer succeeded");
        assert!(
            matches!(pending(&path), Loaded::Present(_)),
            "the final file parses"
        );
        let stray: Vec<_> = fs::read_dir(&path)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(stray.is_empty(), "temp files left behind: {stray:?}");
    }

    #[test]
    fn the_signature_is_stable_and_separates_what_it_should() {
        let a = marker(CrashKind::Panic, "1-1", "msg one", "src/a.rs:10:5");
        // Pinned: a stored dismissal must keep matching across releases.
        assert_eq!(signature(&a), signature(&a.clone()));
        assert_eq!(signature(&a).len(), 16);
        let mut other_session = a.clone();
        other_session.session_id = "9-9".to_string();
        other_session.message = "different words".to_string();
        assert_eq!(
            signature(&a),
            signature(&other_session),
            "session and message wording are not the crash"
        );
        let mut other_place = a.clone();
        other_place.location = "src/a.rs:11:5".to_string();
        let mut other_version = a.clone();
        other_version.version = "9.9.9".to_string();
        let mut other_kind = a.clone();
        other_kind.kind = CrashKind::WebContent;
        let all = [&a, &other_place, &other_version, &other_kind].map(signature);
        for (i, x) in all.iter().enumerate() {
            for y in &all[i + 1..] {
                assert_ne!(x, y);
            }
        }
        // FNV-1a of "panic\0" + version + "\0" + location + "\0": fixed vector.
        let fixed = CrashMarker {
            version: "1.0.0".into(),
            location: "l".into(),
            ..a
        };
        assert_eq!(signature(&fixed), "03a30261b3b26651");
    }

    #[test]
    fn dismissals_are_remembered_bounded_and_unreadable_means_ask_again() {
        let d = dir();
        assert!(!is_dismissed(d.path(), "aa"));
        dismiss(d.path(), "aa").unwrap();
        assert!(is_dismissed(d.path(), "aa"));
        for i in 0..(MAX_DISMISSED + 10) {
            dismiss(d.path(), &format!("{i:016x}")).unwrap();
        }
        assert_eq!(load_dismissed(d.path()).signatures.len(), MAX_DISMISSED);
        assert!(!is_dismissed(d.path(), "aa"), "the oldest went first");
        fs::write(d.path().join(DISMISSED_FILE), b"garbage").unwrap();
        assert!(
            !is_dismissed(d.path(), &format!("{:016x}", MAX_DISMISSED + 9)),
            "unreadable list asks again"
        );
    }

    #[test]
    fn a_dismissed_crash_is_not_offered_again_and_its_marker_is_cleared() {
        let d = dir();
        let m = marker(CrashKind::Panic, "1-1", "boom", "a.rs:1:1");
        record_in(d.path(), &m, true).unwrap();
        let log = super::super::PersistedLog {
            path: String::new(),
            lines: vec![],
            degraded: None,
        };
        let view = view_in(d.path(), &log, "99-99").unwrap().expect("offered");
        resolve_in(d.path(), &view.signature, true).unwrap();
        assert_eq!(pending(d.path()), Loaded::Absent);
        record_in(d.path(), &m, true).unwrap();
        assert!(
            view_in(d.path(), &log, "99-99").unwrap().is_none(),
            "same crash, dismissed"
        );
        assert_eq!(pending(d.path()), Loaded::Absent);
        let other = marker(CrashKind::Panic, "2-2", "boom", "a.rs:2:2");
        record_in(d.path(), &other, true).unwrap();
        assert!(
            view_in(d.path(), &log, "99-99").unwrap().is_some(),
            "a different crash is still offered"
        );
    }

    #[test]
    fn resolve_refuses_a_signature_that_is_not_the_pending_crash() {
        let d = dir();
        record_in(
            d.path(),
            &marker(CrashKind::Panic, "1-1", "boom", "a.rs:1:1"),
            true,
        )
        .unwrap();
        assert!(resolve_in(d.path(), "0000000000000000", true).is_err());
        assert!(
            matches!(pending(d.path()), Loaded::Present(_)),
            "nothing was dropped"
        );
        assert!(!is_dismissed(d.path(), "0000000000000000"));
    }

    fn lines(spec: &[&str]) -> Vec<String> {
        spec.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_tail_is_the_crashed_sessions_not_this_launchs() {
        let log = lines(&[
            "--- waylode start pid 10 at 2026-01-01T00:00:00Z (v1, macos aarch64) ---",
            "older session line",
            "--- waylode start pid 20 at 2026-01-02T00:00:00Z (v1, macos aarch64) ---",
            "crashed line 1",
            "crashed line 2",
            "--- waylode start pid 30 at 2026-01-03T00:00:00Z (v1, macos aarch64) ---",
            "this launch line",
        ]);
        let tail = session_tail(&log, Some(20), 30, 200, 32 * 1024);
        assert_eq!(
            tail.first().map(String::as_str),
            Some("--- waylode start pid 20 at 2026-01-02T00:00:00Z (v1, macos aarch64) ---")
        );
        assert!(tail.iter().any(|l| l == "crashed line 2"));
        assert!(!tail
            .iter()
            .any(|l| l.contains("this launch") || l.contains("older session")));
    }

    #[test]
    fn the_tail_is_bounded_by_lines_and_bytes_and_redacted() {
        let mut log: Vec<String> = (0..1000)
            .map(|i| format!("line {i} {}", "x".repeat(100)))
            .collect();
        log.push("secret=ghp_abcdefghijklmnopqrstuvwxyz0123456789".to_string());
        let tail = session_tail(&log, None, 1, MAX_TAIL_LINES, MAX_TAIL_BYTES);
        assert!(tail.len() <= MAX_TAIL_LINES);
        assert!(tail.iter().map(|l| l.len() + 1).sum::<usize>() <= MAX_TAIL_BYTES);
        assert!(tail
            .last()
            .is_some_and(|l| !l.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789")));
        let small = session_tail(&log, None, 1, 1000, 500);
        assert!(small.iter().map(|l| l.len() + 1).sum::<usize>() <= 500);
        assert!(session_tail(&[], Some(1), 2, 10, 10).is_empty());
        assert!(session_tail(&log, None, 1, 0, 100).is_empty());
    }

    #[test]
    fn marker_line_parsing_ignores_look_alikes() {
        assert_eq!(
            marker_line("--- waylode start pid 42 at x ---"),
            Some(("start", 42))
        );
        assert_eq!(
            marker_line("--- waylode rotated pid 7 at x ---"),
            Some(("rotated", 7))
        );
        assert_eq!(
            marker_line("2026-01-01T00:00:00Z INFO [x] --- a pid 5 ---"),
            None
        );
        assert_eq!(marker_line("--- no pid here ---"), None);
        assert_eq!(marker_line("--- a start pid  ---"), None);
        assert_eq!(marker_line("--- a start pid nan at x"), None);
        assert_eq!(pid_of("123-456"), Some(123));
        assert_eq!(pid_of("nope"), None);
    }

    #[test]
    fn a_rotation_marker_of_this_launch_does_not_pull_its_lines_into_the_tail() {
        let log = lines(&[
            "--- waylode start pid 20 at 2026-01-02T00:00:00Z (v1, macos aarch64) ---",
            "crashed line",
            "--- waylode start pid 30 at 2026-01-03T00:00:00Z (v1, macos aarch64) ---",
            "this launch before rotation",
            "--- waylode rotated pid 30 at 2026-01-04T00:00:00Z (v1, macos aarch64) ---",
            "this launch after rotation",
        ]);
        let tail = session_tail(&log, Some(20), 30, 200, 32 * 1024);
        assert!(tail.iter().any(|l| l == "crashed line"));
        assert!(!tail.iter().any(|l| l.contains("this launch")), "{tail:?}");
    }

    #[test]
    fn a_rotated_crashed_session_is_still_found_when_its_start_is_gone() {
        let log = lines(&[
            "older line",
            "--- waylode rotated pid 20 at 2026-01-02T00:00:00Z (v1, macos aarch64) ---",
            "crashed line after rotation",
            "--- waylode start pid 30 at 2026-01-03T00:00:00Z (v1, macos aarch64) ---",
        ]);
        let tail = session_tail(&log, Some(20), 30, 200, 32 * 1024);
        assert!(tail.iter().any(|l| l == "crashed line after rotation"));
        assert!(!tail.iter().any(|l| l == "older line"));
    }

    #[test]
    fn this_sessions_own_marker_is_never_offered_back_to_it() {
        let d = dir();
        let log = super::super::PersistedLog {
            path: String::new(),
            lines: vec![],
            degraded: None,
        };
        record_in(
            d.path(),
            &marker(CrashKind::Panic, "7-7", "survived", "w.rs:1:1"),
            true,
        )
        .unwrap();
        record_in(
            d.path(),
            &marker(CrashKind::WebContent, "7-7", "renderer", ""),
            false,
        )
        .unwrap();
        assert!(
            view_in(d.path(), &log, "7-7").unwrap().is_none(),
            "a reloaded webview must not see its own crash"
        );
        assert!(
            matches!(pending(d.path()), Loaded::Present(_)),
            "and nothing was consumed"
        );
        assert!(
            view_in(d.path(), &log, "8-8").unwrap().is_some(),
            "the next launch is offered it"
        );
    }

    #[test]
    fn the_first_panic_of_a_burst_is_kept_and_a_later_one_replaces_it() {
        let d = dir();
        let armed = Armed {
            dir: d.path().to_path_buf(),
            session_id: "5-5".to_string(),
            last_panic_secs: AtomicU64::new(0),
        };
        record_panic_for(
            &armed,
            1_000,
            "root cause",
            "r.rs:1:1",
            &["  0: frame".to_string()],
        )
        .unwrap();
        record_panic_for(&armed, 1_000 + PANIC_BURST_SECS, "fallout", "f.rs:2:2", &[]).unwrap();
        assert!(
            matches!(pending(d.path()), Loaded::Present(m) if m.message == "root cause" && m.backtrace.len() == 1)
        );
        record_panic_for(
            &armed,
            1_000 + PANIC_BURST_SECS * 3,
            "much later",
            "l.rs:3:3",
            &[],
        )
        .unwrap();
        assert!(matches!(pending(d.path()), Loaded::Present(m) if m.message == "much later"));
    }
}
