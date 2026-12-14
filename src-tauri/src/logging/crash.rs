//! What a launch needs to know about how the last one ended.
//!
//! Files in `<log dir>/crash/`, and who writes them:
//!
//! * `current.json` — a marker this session wrote about itself: the panic hook
//!   writes one (kind `panic`), the macOS web-content handler writes one
//!   (`web_content`). It is never shown to the session that wrote it, and it
//!   can never replace a report the dialog is showing.
//! * `pending.json` — the report offered at this launch, always about a
//!   previous session. `begin_session_in` promotes `current.json` (or an
//!   unclean exit) to it.
//! * `session.json` — the sentinel: written once single-instance ownership is
//!   established, removed when a quit begins. One that survives to the next
//!   launch is an exit nobody asked for (abort, OOM kill, power loss).
//! * `dismissed.json` — the keys of crashes the user said not to ask about
//!   again, and of reports already posted.
//! * `launches.json` — the last few launches and whether each one lasted, for
//!   crash-loop detection.
//!
//! Nothing here sends anything. The marker is local until the person clicks a
//! send button in the crash dialog; see PRIVACY.md.
//!
//! The panic hook calls [`record_panic`], so everything on that path is written
//! to never panic itself (a panic raised while one unwinds aborts the process)
//! and to take no lock another thread can hold across a panic.

use crate::github::upstream::{
    comment_with, create_issue_with, identity_with, search_with, GhRun, IssueHit,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// Layout version of every file here. A file with another number is discarded
/// loudly rather than half-read.
const SCHEMA: u32 = 1;
const MARKER_FILE: &str = "pending.json";
const CURRENT_FILE: &str = "current.json";
const LAUNCHES_FILE: &str = "launches.json";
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
/// Launches remembered for crash-loop detection.
const MAX_LAUNCHES: usize = 5;
/// This many unclean launches inside the window put the next one in safe mode.
const SAFE_MODE_LAUNCHES: usize = 3;
const SAFE_MODE_WINDOW_SECS: u64 = 5 * 60;
/// A launch that stayed up this long was not part of a crash loop.
const CLEAN_UPTIME_SECS: u64 = 60;
/// In-crate frames that are part of a crash's identity.
const SIGNATURE_FRAMES: usize = 3;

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
    /// The build that crashed: short commit, `-dirty` when the tree had
    /// uncommitted changes, and the target triple; `unknown` when it could not
    /// say. Empty in a marker written before this field existed.
    #[serde(default)]
    pub build_id: String,
    /// True when the process outlived the failure and later quit normally.
    #[serde(default)]
    pub recovered: bool,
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
            build_id: env!("WAYLODE_BUILD_ID").to_string(),
            recovered: false,
        }
    }

    /// Every field redacted and bounded. Applied on the way in (so the file on
    /// disk is already safe) and on the way out (so a file from another build,
    /// or one edited by hand, is too).
    fn sanitized(mut self) -> Self {
        let home = super::retention::home_dir();
        let clean = |text: &str, max: usize| {
            let redacted = crate::ledger::redact::text(prefix_for_redaction(text, max));
            super::bound_utf8(&super::retention::scrub_home_dir(&redacted, &home), max)
        };
        self.session_id = super::bound_utf8(&self.session_id, MAX_FIELD_BYTES);
        self.version = super::bound_utf8(&self.version, MAX_FIELD_BYTES);
        self.channel = super::bound_utf8(&self.channel, MAX_FIELD_BYTES);
        self.build = super::bound_utf8(&self.build, MAX_FIELD_BYTES);
        self.os = super::bound_utf8(&self.os, MAX_FIELD_BYTES);
        self.arch = super::bound_utf8(&self.arch, MAX_FIELD_BYTES);
        self.build_id = super::bound_utf8(&self.build_id, MAX_FIELD_BYTES);
        self.message = clean(&self.message, MAX_MESSAGE_BYTES);
        self.location = clean(&self.location, MAX_LOCATION_BYTES);
        self.backtrace.truncate(MAX_FRAMES);
        for frame in &mut self.backtrace {
            *frame = clean(frame.trim_end(), MAX_FRAME_BYTES);
        }
        self
    }
}

/// The part of a field worth redacting: at most eight times its final budget,
/// cut back to a whitespace boundary so a token is never cut in two (half a
/// credential would not match any pattern and would survive). The panic hook
/// runs this per field, so a hostile multi-megabyte message costs bounded work.
fn prefix_for_redaction(text: &str, max_bytes: usize) -> &str {
    let limit = max_bytes.saturating_mul(8);
    if text.len() <= limit {
        return text;
    }
    let head = &text[..text.floor_char_boundary(limit)];
    match head.rfind(char::is_whitespace) {
        Some(end) => &head[..end],
        None => "",
    }
}

fn fnv1a(seed: u64, parts: &[&str]) -> u64 {
    let mut hash = seed;
    for part in parts {
        for byte in part.bytes().chain(std::iter::once(0)) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

/// The first [`SIGNATURE_FRAMES`] backtrace frames that belong to this crate,
/// as symbol names without the trailing `::h<hash>` (which changes with every
/// build). Frames are `  N: symbol` lines; `at path` lines are not frames.
fn in_crate_frames(backtrace: &[String]) -> Vec<String> {
    backtrace
        .iter()
        .filter_map(|line| {
            let (index, symbol) = line.trim().split_once(':')?;
            index
                .trim()
                .bytes()
                .all(|b| b.is_ascii_digit())
                .then_some(())?;
            let symbol = symbol.trim();
            symbol.starts_with("waylode").then_some(())?;
            let stem = match symbol.rsplit_once("::h") {
                Some((stem, hash))
                    if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) =>
                {
                    stem
                }
                _ => symbol,
            };
            Some(stem.to_string())
        })
        .take(SIGNATURE_FRAMES)
        .collect()
}

/// The identity of a crash for de-duplication: the same kind of failure at the
/// same place, in any release. The version is deliberately not part of it, so
/// a report can find the same crash filed against an earlier build; the
/// version belongs to [`dismiss_key`]. FNV-1a, because `DefaultHasher` is not
/// stable across releases and a stored or posted signature must outlive one.
pub fn signature(marker: &CrashMarker) -> String {
    let frames = in_crate_frames(&marker.backtrace);
    let mut parts = vec![marker.kind.label(), marker.location.as_str()];
    parts.extend(frames.iter().map(String::as_str));
    format!("{:016x}", fnv1a(FNV_OFFSET, &parts))
}

/// What "don't ask again" remembers: the signature on this release. A later
/// release that still crashes there is worth one more question.
fn dismiss_key(marker: &CrashMarker) -> String {
    format!(
        "{:016x}",
        fnv1a(FNV_OFFSET, &[&signature(marker), &marker.version])
    )
}

/// A token for one report, stable across retries of it: a post that timed out
/// can be searched for by this id before it is made again. 128 bits of FNV over
/// the session, the time and the crash, as lowercase hex.
pub fn report_id(marker: &CrashMarker) -> String {
    let at = marker.at_secs.to_string();
    let parts = [
        marker.session_id.as_str(),
        at.as_str(),
        marker.kind.label(),
        marker.location.as_str(),
    ];
    format!(
        "{:016x}{:016x}",
        fnv1a(FNV_OFFSET, &parts),
        fnv1a(0x9e37_79b9_7f4a_7c15, &parts)
    )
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

// ---- persisted lists ------------------------------------------------------

/// A small JSON list under `crash/` with a layout number.
trait StateList: serde::de::DeserializeOwned + Serialize {
    fn empty() -> Self;
    fn schema(&self) -> u32;
}

#[derive(Debug, Serialize, Deserialize)]
struct Dismissed {
    schema: u32,
    /// Dismissal keys (see [`dismiss_key`]), oldest first.
    signatures: Vec<String>,
}

impl StateList for Dismissed {
    fn empty() -> Self {
        Self {
            schema: SCHEMA,
            signatures: Vec::new(),
        }
    }
    fn schema(&self) -> u32 {
        self.schema
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LaunchEntry {
    session_id: String,
    at: u64,
    /// Set once the launch lasted [`CLEAN_UPTIME_SECS`] or quit normally.
    clean: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct Launches {
    schema: u32,
    launches: Vec<LaunchEntry>,
}

impl StateList for Launches {
    fn empty() -> Self {
        Self {
            schema: SCHEMA,
            launches: Vec::new(),
        }
    }
    fn schema(&self) -> u32 {
        self.schema
    }
}

/// Reads a list. Unreadable means the empty list, never a guess: for
/// dismissals that is "ask again", for launches "no loop seen". Only a file
/// that is itself wrong is removed; a transient read error keeps it.
fn load_state<T: StateList>(dir: &Path, name: &str) -> T {
    let bytes = match read_bounded(dir, name) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return T::empty(),
        Err(failure) => {
            if failure.corrupt {
                let _ = remove(dir, name);
            }
            return T::empty();
        }
    };
    match serde_json::from_slice::<T>(&bytes) {
        Ok(list) if list.schema() == SCHEMA => list,
        _ => {
            let _ = remove(dir, name);
            T::empty()
        }
    }
}

fn save_state<T: StateList>(dir: &Path, name: &str, list: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec(list).map_err(|e| format!("encode {name}: {e}"))?;
    write_atomic(dir, name, &bytes)
}

fn is_dismissed(dir: &Path, key: &str) -> bool {
    load_state::<Dismissed>(dir, DISMISSED_FILE)
        .signatures
        .iter()
        .any(|s| s == key)
}

fn dismiss(dir: &Path, key: &str) -> Result<(), String> {
    let mut list: Dismissed = load_state(dir, DISMISSED_FILE);
    list.signatures.retain(|s| s != key);
    list.signatures.push(key.to_string());
    let excess = list.signatures.len().saturating_sub(MAX_DISMISSED);
    list.signatures.drain(..excess);
    save_state(dir, DISMISSED_FILE, &list)
}

/// Whether the launches on record are a crash loop as of `now`: enough of them
/// ended without lasting or quitting, close enough together.
fn crash_loop(launches: &[LaunchEntry], now: u64) -> bool {
    launches
        .iter()
        .filter(|l| !l.clean && now.saturating_sub(l.at) <= SAFE_MODE_WINDOW_SECS)
        .count()
        >= SAFE_MODE_LAUNCHES
}

/// Appends this launch (not yet clean) and says whether the ones before it
/// were a crash loop.
fn record_launch(dir: &Path, session_id: &str, now: u64) -> Result<bool, String> {
    let mut list: Launches = load_state(dir, LAUNCHES_FILE);
    let looping = crash_loop(&list.launches, now);
    list.launches.push(LaunchEntry {
        session_id: session_id.to_string(),
        at: now,
        clean: false,
    });
    let excess = list.launches.len().saturating_sub(MAX_LAUNCHES);
    list.launches.drain(..excess);
    save_state(dir, LAUNCHES_FILE, &list)?;
    Ok(looping)
}

/// Records the launch of a session that crashed before it recorded itself, from
/// its marker. A launch already on the list is left as it is.
fn backfill_launch(dir: &Path, marker: &CrashMarker) -> Result<(), String> {
    let mut list: Launches = load_state(dir, LAUNCHES_FILE);
    if list
        .launches
        .iter()
        .any(|l| l.session_id == marker.session_id)
    {
        return Ok(());
    }
    list.launches.push(LaunchEntry {
        session_id: marker.session_id.clone(),
        at: marker.at_secs,
        clean: false,
    });
    list.launches.sort_by_key(|l| l.at);
    let excess = list.launches.len().saturating_sub(MAX_LAUNCHES);
    list.launches.drain(..excess);
    save_state(dir, LAUNCHES_FILE, &list)
}

fn mark_launch_clean_in(dir: &Path, session_id: &str) -> Result<(), String> {
    let mut list: Launches = load_state(dir, LAUNCHES_FILE);
    let mut changed = false;
    for launch in list
        .launches
        .iter_mut()
        .filter(|l| l.session_id == session_id)
    {
        changed |= !launch.clean;
        launch.clean = true;
    }
    if changed {
        save_state(dir, LAUNCHES_FILE, &list)?;
    }
    Ok(())
}

/// Forgets the loop: every launch on record counts as clean.
fn clear_launches_in(dir: &Path) -> Result<(), String> {
    let mut list: Launches = load_state(dir, LAUNCHES_FILE);
    list.launches.iter_mut().for_each(|l| l.clean = true);
    save_state(dir, LAUNCHES_FILE, &list)
}

// ---- the session ----------------------------------------------------------

/// What reading the last launch's ending produced.
#[derive(Debug, PartialEq, Eq)]
struct Launch {
    /// The report now pending (a new one, or an older one never answered).
    previous: Option<CrashMarker>,
    /// The launches before this one were a crash loop.
    safe_mode: bool,
}

/// Reads how the previous launch ended, then marks this one as running.
///
/// The previous session's own marker (`current.json`) becomes the pending
/// report: `recovered` when the sentinel is gone (the process outlived the
/// failure and quit), a real crash when the sentinel is still there for the
/// same session. A sentinel with no marker of its own session is an unclean
/// exit, and a marker that belongs to some older session never takes the blame
/// for it. Either way the result is on disk in `pending.json`, so a dialog that
/// is never answered is offered again.
fn begin_session_in(dir: &Path, session_id: &str, now_secs: u64) -> Result<Launch, String> {
    ensure_dir(dir)?;
    let mut notes = Vec::new();
    let (current, sentinel, pending) = {
        let mut read = |name: &str| match load(dir, name) {
            Loaded::Present(marker) => Some(*marker),
            Loaded::Absent => None,
            Loaded::Unreadable(reason) => {
                notes.push(reason);
                None
            }
        };
        (read(CURRENT_FILE), read(SESSION_FILE), read(MARKER_FILE))
    };
    // A panic is "recovered" only on the evidence that the session went on to
    // end well: its launch is on record as clean. A session that never reached
    // `begin_session` has no launch at all, so a panic before that point (plugin
    // setup, migration) is fatal, whatever else is on disk.
    let known: Launches = load_state(dir, LAUNCHES_FILE);
    let ended_cleanly = |id: &str| known.launches.iter().any(|l| l.session_id == id && l.clean);
    let candidate = match (current, sentinel) {
        (Some(mut marker), None) => {
            marker.recovered = ended_cleanly(&marker.session_id);
            Some(marker)
        }
        (Some(mut marker), Some(sentinel))
            if marker.session_id == sentinel.session_id || !ended_cleanly(&marker.session_id) =>
        {
            // The session that wrote it was still running (or never got as far
            // as writing a sentinel) when it ended: a real crash, never stale.
            marker.recovered = false;
            Some(marker)
        }
        (stale, Some(mut sentinel)) => {
            if stale.is_some() {
                notes.push("a marker from an older session was set aside".to_string());
            }
            sentinel.kind = CrashKind::UncleanExit;
            sentinel.message =
                "The previous session did not shut down cleanly: it ended without the normal quit path, and no panic was recorded."
                    .to_string();
            Some(sentinel)
        }
        (None, None) => None,
    };
    if let Some(marker) = &candidate {
        store(dir, MARKER_FILE, marker)?;
        remove(dir, CURRENT_FILE)?;
        if !marker.recovered {
            // A launch that died before it could record itself still counts
            // toward a crash loop.
            if let Err(error) = backfill_launch(dir, marker) {
                notes.push(format!("the launch list: {error}"));
            }
        }
    }
    let safe_mode = match record_launch(dir, session_id, now_secs) {
        Ok(looping) => looping,
        Err(error) => {
            notes.push(format!("the launch list: {error}"));
            false
        }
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
    Ok(Launch {
        previous: candidate.or(pending),
        safe_mode,
    })
}

/// A quit has begun: this session's sentinel goes, and the launch counts as
/// clean. It is recorded when the quit starts, not when teardown ends, because
/// a teardown that wedges and is then killed was still a quit someone asked
/// for. A sentinel that belongs to another launch is left alone.
fn clean_exit_in(dir: &Path, session_id: &str) -> Result<(), String> {
    match load(dir, SESSION_FILE) {
        Loaded::Present(sentinel) if sentinel.session_id == session_id => {
            remove(dir, SESSION_FILE)?
        }
        Loaded::Present(_) | Loaded::Absent => {}
        Loaded::Unreadable(reason) => return Err(reason),
    }
    mark_launch_clean_in(dir, session_id)
}

/// Writes `marker` as this session's own unless a stronger one from this
/// session is already there. Equal rank replaces only when `replace_equal`.
fn record_in(dir: &Path, marker: &CrashMarker, replace_equal: bool) -> Result<(), String> {
    if let Loaded::Present(existing) = load(dir, CURRENT_FILE) {
        if existing.session_id != marker.session_id {
            // A marker no launch ever promoted: its session died before it
            // recorded itself and this one is about to overwrite the only trace.
            // Keep the fact of that launch for the crash-loop count.
            if let Err(error) = backfill_launch(dir, &existing) {
                log::warn!(target: "crash", "could not keep an earlier launch: {error}");
            }
        } else {
            let (old, new) = (existing.kind.rank(), marker.kind.rank());
            if old > new || (old == new && !replace_equal) {
                return Ok(());
            }
        }
    }
    store(dir, CURRENT_FILE, marker)
}

// ---- the process ----------------------------------------------------------

struct Armed {
    dir: PathBuf,
    session_id: String,
    started: u64,
    last_panic_secs: AtomicU64,
}

/// Set by the app (and only the app): the other binaries that install the panic
/// hook — the MCP server, the hook runner, the daemons — must not leave a
/// "Waylode quit unexpectedly" for the next app launch. `RwLock`, not a
/// `OnceLock`, so a test can arm and disarm; the hook only ever `try_read`s.
static ARMED: RwLock<Option<Arc<Armed>>> = RwLock::new(None);

/// The launches before this one were a crash loop (set by [`begin_session`]).
static SAFE_MODE: AtomicBool = AtomicBool::new(false);

fn armed() -> Option<Arc<Armed>> {
    ARMED.try_read().ok().and_then(|slot| slot.clone())
}

fn arm(dir: PathBuf, session_id: String, started: u64) {
    let mut slot = ARMED
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = Some(Arc::new(Armed {
        dir,
        session_id,
        started,
        last_panic_secs: AtomicU64::new(0),
    }));
}

#[cfg(test)]
pub(crate) fn disarm_for_tests() {
    *ARMED
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// The marker a session wrote about itself, for tests of the writers.
#[cfg(test)]
pub(crate) fn current_for_tests(dir: &Path) -> Option<CrashMarker> {
    match load(dir, CURRENT_FILE) {
        Loaded::Present(marker) => Some(*marker),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) fn arm_for_tests(dir: PathBuf, session_id: &str) {
    arm(dir, session_id.to_string(), 1);
}

/// The app arms from `lib.rs` outside tests; a test process must not arm the
/// real log directory.
#[cfg(not(test))]
fn crash_dir() -> Option<PathBuf> {
    let base = super::sink_location()
        .map(|(dir, _)| dir)
        .or_else(super::default_log_dir)?;
    Some(base.join("crash"))
}

/// Arms the panic hook's marker writer as soon as the crash directory can be
/// resolved, before plugins, migrations and window creation: a panic there
/// would otherwise happen with nothing listening. It touches no file; reading
/// the last launch and claiming this one is [`begin_session`].
#[cfg(not(test))]
pub fn arm_early() {
    let Some(dir) = crash_dir() else {
        log::warn!(target: "crash", "no log directory, so crashes cannot be recorded for the next launch");
        return;
    };
    let now = super::now_epoch_secs();
    arm(dir, format!("{}-{now}", std::process::id()), now);
}

/// Called once, after this process owns the single-instance slot: reads how the
/// last launch ended and marks this one as running. Never fails the launch.
pub fn begin_session() {
    let Some(armed) = armed() else { return };
    match begin_session_in(&armed.dir, &armed.session_id, armed.started) {
        Ok(launch) => {
            if let Some(previous) = &launch.previous {
                log::warn!(
                    target: "crash",
                    "the previous session ended abnormally ({}, v{})",
                    previous.kind.label(),
                    previous.version
                );
            }
            prune_bundles(&armed.dir, armed.started);
            if launch.safe_mode {
                SAFE_MODE.store(true, Ordering::SeqCst);
                // Mods exist only in the app; the headless binaries never start a session.
                #[cfg(feature = "gui")]
                crate::mods::set_safe_mode(
                    true,
                    Some("Waylode quit unexpectedly three times in five minutes".to_string()),
                );
                log::warn!(target: "crash", "crash loop: starting in safe mode");
            }
        }
        Err(error) => {
            log::warn!(target: "crash", "could not read or write the session sentinel: {error}")
        }
    }
    let (dir, session) = (armed.dir.clone(), armed.session_id.clone());
    let spawned = crate::supervisor::spawn_once("crash-uptime", "crash uptime check", move || {
        std::thread::sleep(std::time::Duration::from_secs(CLEAN_UPTIME_SECS));
        if let Err(error) = mark_launch_clean_in(&dir, &session) {
            log::warn!(target: "crash", "could not record a lasting launch: {error}");
        }
    });
    if let Err(error) = spawned {
        log::warn!(target: "crash", "could not start the uptime check: {error}");
    }
}

/// Keeps the crash folder's diagnostics bundles to the newest few, and none older
/// than two weeks (the retention rules live in `retention.rs`).
fn prune_bundles(dir: &Path, now_secs: u64) {
    let errors = super::retention::prune_crash_bundles(
        dir,
        now_secs,
        super::retention::CRASH_BUNDLES_KEPT,
        super::retention::CRASH_BUNDLE_MAX_AGE_SECS,
    );
    for error in errors {
        log::warn!(target: "crash", "could not remove an old diagnostics bundle: {error}");
    }
}

/// Whether this launch follows a crash loop and runs without mods and other
/// restored state until the person says to start normally.
pub fn safe_mode() -> bool {
    SAFE_MODE.load(Ordering::SeqCst)
}

/// The clean-exit seam: `teardown::run`, which every quit and every signal
/// shutdown reaches, calls it as the quit begins.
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
/// lived. Not a panic, so it never replaces one. Gated like its only caller,
/// `desktop::webcrash`, which exists on macOS alone.
#[cfg(target_os = "macos")]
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

// ---- what the dialog is given ---------------------------------------------

/// A pending crash as the dialog sees it: redacted, bounded, with the tail of
/// the crashed session's log.
#[derive(Debug, Clone, Serialize)]
pub struct CrashReportView {
    pub marker: CrashMarker,
    /// De-duplication identity: the same crash in any release.
    pub signature: String,
    /// Stable token for this one report, searched for before posting.
    pub report_id: String,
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

/// The pending crash for the dialog. `pending.json` is always about a previous
/// session (a session writes only `current.json`), so nothing here can be the
/// running app's own crash, and nothing a session does can replace what is
/// being shown.
fn view_in(dir: &Path, log: &super::PersistedLog) -> Result<Option<CrashReportView>, String> {
    let marker = match load(dir, MARKER_FILE) {
        Loaded::Absent => return Ok(None),
        Loaded::Present(marker) => *marker,
        Loaded::Unreadable(reason) => {
            return Err(format!("the crash marker could not be read: {reason}"));
        }
    };
    if is_dismissed(dir, &dismiss_key(&marker)) {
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
        signature: signature(&marker),
        report_id: report_id(&marker),
        marker,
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
            if signature(&marker) != signature_shown {
                return Err("a different crash is pending now; reopen the report".to_string());
            }
            if dont_ask_again {
                dismiss(dir, &dismiss_key(&marker))?;
            }
            remove(dir, MARKER_FILE)
        }
    }
}

/// The report is done with: removed, or, if the removal fails, remembered as
/// dismissed so the next launch does not offer it again.
fn consume(dir: &Path, marker: &CrashMarker) {
    consume_with(dir, marker, &remove);
}

fn consume_with(
    dir: &Path,
    marker: &CrashMarker,
    remover: &dyn Fn(&Path, &str) -> Result<(), String>,
) {
    let Err(removal) = remover(dir, MARKER_FILE) else {
        return;
    };
    match dismiss(dir, &dismiss_key(marker)) {
        Ok(()) => log::warn!(target: "crash", "{removal}; recorded the report as done instead"),
        Err(error) => log::warn!(
            target: "crash",
            "{removal}; and could not record it as done either ({error}): the report may be offered again"
        ),
    }
}

fn pending_dir() -> Result<PathBuf, String> {
    armed()
        .map(|a| a.dir.clone())
        .ok_or_else(|| "crash reports are not recorded by this process".to_string())
}

// ---- posting --------------------------------------------------------------

/// Why this crash cannot be posted from the report dialog, if it cannot. A
/// debug or uncommitted build's crash is a developer's own, and its commit id
/// names no code anyone else has. The browser path stays open.
pub fn post_block_reason(marker: &CrashMarker) -> Option<String> {
    if marker.build == "debug" {
        return Some("That crash is from a debug build, which does not post reports.".to_string());
    }
    if marker.build_id.contains("-dirty") {
        return Some(
            "That crash is from a build with uncommitted changes, which does not post reports."
                .to_string(),
        );
    }
    // A build that could not name its commit (no git at build time, or a
    // marker from before build ids) names no code a maintainer can check out.
    let id = marker.build_id.trim();
    (id.is_empty() || id.starts_with("unknown")).then(|| {
        "That crash is from a build that does not know its own commit, which does not post reports."
            .to_string()
    })
}

/// A report that has passed every check the backend makes before anything
/// leaves: the text as it will be sent.
struct Gated {
    marker: CrashMarker,
    title: String,
    body: String,
}

/// The one gate every send goes through. The webview is not trusted to have
/// done any of this: the crash must be a previous session's pending one with
/// the signature shown, the home folder is scrubbed from the exact text again,
/// a text that looks like a credential is refused (not rewritten), and the
/// report must carry its own id and signature lines (which make a retry findable and a
/// duplicate recognisable).
fn gate_in(
    dir: &Path,
    current_session: &str,
    signature_shown: &str,
    title: &str,
    body: &str,
) -> Result<Gated, String> {
    let marker = match load(dir, MARKER_FILE) {
        Loaded::Present(marker) if signature(&marker) == signature_shown => *marker,
        Loaded::Unreadable(reason) => {
            return Err(format!("the crash marker could not be read: {reason}"));
        }
        _ => return Err("no crash report with this signature is pending".to_string()),
    };
    if marker.session_id == current_session {
        return Err("a crash from the running session cannot be reported yet".to_string());
    }
    if let Some(reason) = post_block_reason(&marker) {
        return Err(reason);
    }
    // The home folder is scrubbed here again (the webview's own pass is not
    // trusted), so what is sent never names the account. A credential is
    // refused, not rewritten: the person confirmed this exact text, and a
    // secret the dialog's redaction missed means the two disagree about it.
    let home = super::retention::home_dir();
    let title = super::retention::scrub_home_dir(title, &home);
    let body = super::retention::scrub_home_dir(body, &home);
    if crate::ledger::redact::carries_secret(&title) || crate::ledger::redact::carries_secret(&body)
    {
        return Err(
            "the report still looks like it holds a credential, so it was not sent".to_string(),
        );
    }
    for line in [
        format!("Crash-Report-Id: {}", report_id(&marker)),
        format!("Crash-Signature: {signature_shown}"),
    ] {
        if !body.lines().any(|l| l.trim() == line) {
            return Err(format!("the report must keep its {line:?} line"));
        }
    }
    Ok(Gated {
        marker,
        title,
        body,
    })
}

/// Reports being sent right now, so a double click posts once.
static IN_FLIGHT: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

struct InFlight(String);

impl InFlight {
    fn acquire(key: String) -> Result<Self, String> {
        let mut set = IN_FLIGHT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !set.insert(key.clone()) {
            return Err("this report is already being sent".to_string());
        }
        Ok(Self(key))
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// Where a send runs: the crash directory, who is running, where the body
/// file may be staged, and how `gh` is called.
struct SendCtx<'a> {
    dir: &'a Path,
    session: &'a str,
    scratch: &'a Path,
    run: GhRun<'a>,
}

impl SendCtx<'_> {
    fn flight_key(&self, marker: &CrashMarker) -> String {
        format!("{}|{}", self.dir.display(), report_id(marker))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PostOutcome {
    pub url: String,
    /// The report had been posted before (a retry after a timeout): nothing new
    /// was created.
    pub already_posted: bool,
}

/// Posts the report once. A search for its id comes first, so a retry after a
/// timeout finds the issue it already made; if that search cannot run, nothing
/// is posted. The marker goes only after the post is confirmed.
fn post_in(
    ctx: &SendCtx<'_>,
    signature_shown: &str,
    title: &str,
    body: &str,
) -> Result<PostOutcome, String> {
    let gated = gate_in(ctx.dir, ctx.session, signature_shown, title, body)?;
    let _flight = InFlight::acquire(ctx.flight_key(&gated.marker))?;
    match search_with(ctx.run, &report_id(&gated.marker)) {
        Ok(hits) => {
            if let Some(hit) = hits.into_iter().next() {
                consume(ctx.dir, &gated.marker);
                return Ok(PostOutcome {
                    url: hit.url,
                    already_posted: true,
                });
            }
        }
        Err(error) => {
            return Err(format!(
                "could not check whether this report was already posted ({error}); nothing was posted, try again"
            ));
        }
    }
    let url = create_issue_with(ctx.run, ctx.scratch, &gated.title, &gated.body)
        .map_err(|e| e.message().to_string())?;
    consume(ctx.dir, &gated.marker);
    Ok(PostOutcome {
        url,
        already_posted: false,
    })
}

/// Issues each pending report's duplicate search returned, held here and not in
/// the webview: a comment may go only to one of these.
static OFFERED: Mutex<BTreeMap<String, BTreeSet<u64>>> = Mutex::new(BTreeMap::new());

fn offer_issues(key: String, numbers: BTreeSet<u64>) {
    let mut offered = OFFERED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if numbers.is_empty() {
        offered.remove(&key);
    } else {
        offered.insert(key, numbers);
    }
}

fn was_offered(key: &str, number: u64) -> bool {
    OFFERED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(key)
        .is_some_and(|numbers| numbers.contains(&number))
}

/// Adds a comment (the "+1") to an issue this report's own duplicate search
/// returned. It goes through the same gate and in-flight guard as a post, and
/// carries the report's id line; the marker is consumed once the comment is
/// confirmed, so the same report cannot be added twice.
fn comment_in(
    ctx: &SendCtx<'_>,
    signature_shown: &str,
    number: u64,
    body: &str,
) -> Result<String, String> {
    let gated = gate_in(ctx.dir, ctx.session, signature_shown, "comment", body)?;
    let key = ctx.flight_key(&gated.marker);
    let _flight = InFlight::acquire(key.clone())?;
    if !was_offered(&key, number) {
        return Err(format!(
            "issue #{number} was not found by this report's duplicate search, so no comment was added"
        ));
    }
    let url = comment_with(ctx.run, ctx.scratch, number, &gated.body)
        .map_err(|e| e.message().to_string())?;
    offer_issues(key, BTreeSet::new());
    consume(ctx.dir, &gated.marker);
    Ok(url)
}

/// What the confirmation step shows before anything is posted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Preflight {
    /// The GitHub login `gh` will post as.
    pub identity: Option<String>,
    pub identity_error: Option<String>,
    pub duplicates: DuplicateCheck,
    /// Why Post is unavailable for this crash, when it is.
    pub blocked: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DuplicateStatus {
    Found,
    None,
    /// The search could not run. Never reported as "none".
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DuplicateCheck {
    pub status: DuplicateStatus,
    pub hits: Vec<IssueHit>,
    pub reason: Option<String>,
}

fn preflight_in(ctx: &SendCtx<'_>, signature_shown: &str) -> Result<Preflight, String> {
    let marker = match load(ctx.dir, MARKER_FILE) {
        Loaded::Present(marker) if signature(&marker) == signature_shown => *marker,
        _ => return Err("no crash report with this signature is pending".to_string()),
    };
    let blocked = post_block_reason(&marker);
    let (identity, identity_error) = match identity_with(ctx.run) {
        Ok(login) => (Some(login), None),
        Err(error) => (None, Some(error)),
    };
    let duplicates = match search_with(ctx.run, signature_shown) {
        Ok(hits) if hits.is_empty() => DuplicateCheck {
            status: DuplicateStatus::None,
            hits,
            reason: None,
        },
        Ok(hits) => DuplicateCheck {
            status: DuplicateStatus::Found,
            hits,
            reason: None,
        },
        Err(reason) => DuplicateCheck {
            status: DuplicateStatus::Unavailable,
            hits: Vec::new(),
            reason: Some(reason),
        },
    };
    // Only these issues may later receive a "+1" for this report: the number
    // the webview sends is checked against what this search returned.
    offer_issues(
        ctx.flight_key(&marker),
        duplicates.hits.iter().map(|hit| hit.number).collect(),
    );
    Ok(Preflight {
        identity,
        identity_error,
        duplicates,
        blocked,
    })
}

// ---- commands -------------------------------------------------------------

/// The crash to offer a report for, if the last launch ended in one.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_crash_report_pending() -> Result<Option<CrashReportView>, String> {
    super::on_blocking_pool(|| {
        let dir = pending_dir()?;
        view_in(&dir, &super::persisted_log(MAX_TAIL_LINES * 10))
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

/// Runs `work` with the real `gh` against the pending crash's directory.
#[cfg(feature = "gui")]
fn with_real_gh<T>(work: impl FnOnce(&SendCtx<'_>) -> Result<T, String>) -> Result<T, String> {
    let armed =
        armed().ok_or_else(|| "crash reports are not recorded by this process".to_string())?;
    crate::github::upstream::require_gh().map_err(|e| e.message().to_string())?;
    let scratch = std::env::temp_dir();
    work(&SendCtx {
        dir: &armed.dir,
        session: &armed.session_id,
        scratch: &scratch,
        run: &crate::github::upstream::run_gh,
    })
}

/// Who `gh` would post as and whether the crash was already reported, for the
/// confirmation step. Only for the pending crash, so it is not a general
/// search route; the search term is the crash's own signature.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_crash_report_preflight(signature: String) -> Result<Preflight, String> {
    super::on_blocking_pool(move || with_real_gh(|ctx| preflight_in(ctx, &signature))).await?
}

/// Posts the report to the project's upstream tracker as the signed-in `gh`
/// user. Only reachable from a button the person pressed after reading the
/// exact title and body, and only for a previous session's pending crash with
/// this signature, so it cannot be used as a general issue-creation route.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_crash_report_post(
    signature: String,
    title: String,
    body: String,
) -> Result<PostOutcome, String> {
    super::on_blocking_pool(move || with_real_gh(|ctx| post_in(ctx, &signature, &title, &body)))
        .await?
}

/// "Add a +1 comment" on an issue the duplicate search listed.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_crash_report_comment(
    signature: String,
    issue_number: u64,
    body: String,
) -> Result<String, String> {
    super::on_blocking_pool(move || {
        with_real_gh(|ctx| comment_in(ctx, &signature, issue_number, &body))
    })
    .await?
}

/// Where the redacted diagnostics bundle was written.
#[cfg(feature = "gui")]
#[derive(Debug, Clone, Serialize)]
pub struct CrashBundle {
    pub path: String,
    pub redacted_count: usize,
}

/// Writes the existing redacted diagnostics bundle (the same zip the Settings
/// card exports) into the crash folder and opens that folder, so the person
/// can drag the file into the issue; `gh` cannot attach files.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_crash_report_bundle(
    app: tauri::AppHandle,
    signature: String,
) -> Result<CrashBundle, String> {
    super::on_blocking_pool(move || {
        let dir = pending_dir()?;
        let Loaded::Present(marker) = load(&dir, MARKER_FILE) else {
            return Err("no crash report is pending".to_string());
        };
        if self::signature(&marker) != signature {
            return Err("no crash report with this signature is pending".to_string());
        }
        ensure_dir(&dir)?;
        let path = dir.join(format!("diagnostics-{}.zip", &report_id(&marker)[..16]));
        let receipt = crate::desktop::diagnostics::export_diagnostics_bundle(
            None,
            Some(&path.to_string_lossy()),
        )
        .map_err(|e| e.message().to_string())?;
        prune_bundles(&dir, super::now_epoch_secs());
        crate::desktop::shell::open_owned_directory(&app, &dir)?;
        Ok(CrashBundle {
            path: path.to_string_lossy().into_owned(),
            redacted_count: receipt.redacted_count,
        })
    })
    .await?
}

/// "Start normally": forgets the crash loop. Safe mode the person asked for
/// (`--safe-mode`, `--no-mods`, `WAYLODE_SAFE_MODE`) is theirs to end, not this
/// button's, so it stays on and the answer says so.
fn leave_crash_safe_mode(
    dir: &Path,
    user_requested: Option<&str>,
) -> Result<SafeModeStatus, String> {
    clear_launches_in(dir)?;
    Ok(SafeModeStatus {
        active: user_requested.is_some(),
        reason: user_requested.map(|why| format!("{why}. Restart without it to start normally.")),
    })
}

/// Whether this launch is a crash-loop safe-mode launch.
#[derive(Debug, Clone, Serialize)]
pub struct SafeModeStatus {
    pub active: bool,
    pub reason: Option<String>,
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_crash_safe_mode_status() -> SafeModeStatus {
    SafeModeStatus {
        active: safe_mode(),
        reason: safe_mode().then(|| {
            "Waylode quit unexpectedly three times in five minutes, so mods and restored state were skipped.".to_string()
        }),
    }
}

#[cfg(feature = "gui")]
fn apply_crash_safe_mode_clear_to_mods<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    crash_loop: bool,
    still_active: bool,
) {
    if crash_loop && !still_active {
        use tauri::Manager as _;
        if let Some(mods_state) = app.try_state::<crate::mods::ModsState>() {
            mods_state.apply_safe_mode(app, false, None);
        } else {
            crate::mods::set_safe_mode(false, None);
        }
    }
}

/// "Start normally": forgets the loop and takes mods out of safe mode. What
/// was skipped at startup comes back at the next launch.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_crash_safe_mode_clear(app: tauri::AppHandle) -> Result<SafeModeStatus, String> {
    super::on_blocking_pool(move || {
        let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
        let requested = crate::mods::safe_mode_requested_in_env_or_args(&args);
        let crash_loop = SAFE_MODE.swap(false, Ordering::SeqCst);
        let status = leave_crash_safe_mode(&pending_dir()?, requested.as_deref())?;
        apply_crash_safe_mode_clear_to_mods(&app, crash_loop, status.active);
        Ok(status)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::time::Duration;

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    fn marker(kind: CrashKind, session: &str, message: &str, location: &str) -> CrashMarker {
        let mut m = CrashMarker::for_this_build(kind, session, 1_000);
        m.build = "release".to_string();
        m.build_id = "abc123def456 aarch64-apple-darwin".to_string();
        m.message = message.to_string();
        m.location = location.to_string();
        m.backtrace = vec!["   0: waylode::main".to_string()];
        m
    }

    fn pending(dir: &Path) -> Loaded {
        load(dir, MARKER_FILE)
    }

    fn current(dir: &Path) -> Loaded {
        load(dir, CURRENT_FILE)
    }

    fn no_log() -> super::super::PersistedLog {
        super::super::PersistedLog {
            path: String::new(),
            lines: vec![],
            degraded: None,
        }
    }

    fn launch(dir: &Path, session: &str, now: u64) -> Launch {
        begin_session_in(dir, session, now).unwrap()
    }

    // ---- sessions -------------------------------------------------------

    #[test]
    fn a_panic_that_killed_the_process_is_a_real_crash_at_the_next_launch() {
        let d = dir();
        launch(d.path(), "1-1", 1);
        record_in(
            d.path(),
            &marker(CrashKind::Panic, "1-1", "boom", "src/a.rs:1:2"),
            true,
        )
        .unwrap();
        // The process dies here: no quit began.
        let previous = launch(d.path(), "2-2", 2).previous.expect("previous crash");
        assert_eq!(previous.kind, CrashKind::Panic);
        assert_eq!(previous.message, "boom");
        assert_eq!(previous.session_id, "1-1");
        assert!(!previous.recovered, "the process did not survive it");
        assert!(
            matches!(pending(d.path()), Loaded::Present(_)),
            "offered until answered"
        );
        assert_eq!(
            current(d.path()),
            Loaded::Absent,
            "promoted, not duplicated"
        );
    }

    #[test]
    fn a_panic_the_process_survived_is_still_reported_but_marked_recovered() {
        let d = dir();
        launch(d.path(), "1-1", 1);
        record_in(
            d.path(),
            &marker(CrashKind::Panic, "1-1", "worker", "w.rs:1:1"),
            true,
        )
        .unwrap();
        clean_exit_in(d.path(), "1-1").unwrap();
        let previous = launch(d.path(), "2-2", 2)
            .previous
            .expect("a recovered panic is reported");
        assert_eq!(previous.message, "worker");
        assert!(previous.recovered);
        assert!(matches!(pending(d.path()), Loaded::Present(m) if m.recovered));
    }

    #[test]
    fn a_window_crash_the_app_survived_is_reported_too() {
        let d = dir();
        launch(d.path(), "1-1", 1);
        record_in(
            d.path(),
            &marker(CrashKind::WebContent, "1-1", "renderer", ""),
            true,
        )
        .unwrap();
        clean_exit_in(d.path(), "1-1").unwrap();
        let previous = launch(d.path(), "2-2", 2).previous.expect("previous");
        assert_eq!(previous.kind, CrashKind::WebContent);
        assert!(previous.recovered);
    }

    #[test]
    fn a_sentinel_without_a_marker_becomes_an_unclean_exit_of_the_crashed_build() {
        let d = dir();
        let mut old = CrashMarker::for_this_build(CrashKind::UncleanExit, "7-7", 5);
        old.version = "0.1.9-old".to_string();
        store(d.path(), SESSION_FILE, &old).unwrap();
        let previous = launch(d.path(), "8-8", 9).previous.expect("previous");
        assert_eq!(previous.kind, CrashKind::UncleanExit);
        assert_eq!(
            previous.version, "0.1.9-old",
            "the report describes the build that crashed"
        );
        assert!(previous.message.contains("did not shut down cleanly"));
        match load(d.path(), SESSION_FILE) {
            Loaded::Present(now) => assert_eq!(now.session_id, "8-8"),
            other => panic!("expected the new sentinel, got {other:?}"),
        }
    }

    #[test]
    fn a_leftover_marker_from_another_session_never_takes_the_blame_for_a_force_kill() {
        let d = dir();
        // An old session's survived panic whose launch is on record as clean
        // (it was never promoted), and then a later session that was
        // force-killed. A marker from a session with no launch on record is a
        // different case, and fatal: see the early-panic tests below.
        launch(d.path(), "1-1", 1);
        mark_launch_clean_in(d.path(), "1-1").unwrap();
        store(
            d.path(),
            CURRENT_FILE,
            &marker(CrashKind::Panic, "1-1", "old panic", "o.rs:1:1"),
        )
        .unwrap();
        store(
            d.path(),
            SESSION_FILE,
            &CrashMarker::for_this_build(CrashKind::UncleanExit, "5-5", 5),
        )
        .unwrap();
        let previous = launch(d.path(), "6-6", 6).previous.expect("previous");
        assert_eq!(previous.kind, CrashKind::UncleanExit);
        assert_eq!(previous.session_id, "5-5");
        assert_eq!(current(d.path()), Loaded::Absent);
    }

    #[test]
    fn a_panic_then_a_force_kill_of_the_same_session_keeps_the_panic() {
        let d = dir();
        launch(d.path(), "5-5", 5);
        record_in(
            d.path(),
            &marker(CrashKind::Panic, "5-5", "root cause", "r.rs:1:1"),
            true,
        )
        .unwrap();
        let previous = launch(d.path(), "6-6", 6).previous.expect("previous");
        assert_eq!(previous.kind, CrashKind::Panic);
        assert!(!previous.recovered);
    }

    #[test]
    fn a_clean_exit_leaves_nothing_behind_for_the_next_launch() {
        let d = dir();
        launch(d.path(), "1-1", 1);
        clean_exit_in(d.path(), "1-1").unwrap();
        assert_eq!(launch(d.path(), "2-2", 2).previous, None);
    }

    #[test]
    fn a_clean_exit_checks_whose_sentinel_it_is() {
        let d = dir();
        store(
            d.path(),
            SESSION_FILE,
            &CrashMarker::for_this_build(CrashKind::UncleanExit, "9-9", 9),
        )
        .unwrap();
        clean_exit_in(d.path(), "2-2").unwrap();
        assert!(
            matches!(load(d.path(), SESSION_FILE), Loaded::Present(s) if s.session_id == "9-9"),
            "another launch's sentinel is still the evidence"
        );
        clean_exit_in(d.path(), "9-9").unwrap();
        assert_eq!(load(d.path(), SESSION_FILE), Loaded::Absent);
    }

    #[test]
    fn a_quit_that_began_counts_as_clean_even_if_it_never_finished() {
        // The seam is called as the quit starts (teardown::run), so a teardown
        // that wedges and is killed leaves no sentinel. Nothing after the call
        // is needed for the next launch to read it as clean.
        let d = dir();
        launch(d.path(), "1-1", 1);
        clean_exit_in(d.path(), "1-1").unwrap();
        // ... the process is killed here, mid-teardown ...
        assert_eq!(launch(d.path(), "2-2", 2).previous, None);
    }

    #[test]
    fn a_marker_a_session_writes_never_replaces_the_report_being_shown() {
        let d = dir();
        launch(d.path(), "1-1", 1);
        record_in(
            d.path(),
            &marker(CrashKind::Panic, "1-1", "first", "a.rs:1:1"),
            true,
        )
        .unwrap();
        // Session 2 starts: the previous crash is pending and shown.
        launch(d.path(), "2-2", 2);
        let view = view_in(d.path(), &no_log()).unwrap().expect("offered");
        // Session 2 survives a panic while the dialog is open.
        let armed = Armed {
            dir: d.path().to_path_buf(),
            session_id: "2-2".to_string(),
            started: 2,
            last_panic_secs: AtomicU64::new(0),
        };
        record_panic_for(&armed, 50, "later panic", "l.rs:9:9", &[]).unwrap();
        assert!(
            matches!(pending(d.path()), Loaded::Present(m) if m.message == view.marker.message),
            "the shown report is untouched"
        );
        resolve_in(d.path(), &view.signature, false).expect("the dialog's answer still lands");
        assert!(matches!(current(d.path()), Loaded::Present(m) if m.message == "later panic"));
        // And the panic is offered at the next launch.
        clean_exit_in(d.path(), "2-2").unwrap();
        let next = launch(d.path(), "3-3", 3)
            .previous
            .expect("the survived panic");
        assert_eq!(next.message, "later panic");
    }

    #[test]
    fn a_session_marker_is_never_offered_to_the_session_that_wrote_it() {
        let d = dir();
        record_in(
            d.path(),
            &marker(CrashKind::Panic, "7-7", "survived", "w.rs:1:1"),
            true,
        )
        .unwrap();
        assert!(
            view_in(d.path(), &no_log()).unwrap().is_none(),
            "current.json is not a report"
        );
        assert!(
            matches!(current(d.path()), Loaded::Present(_)),
            "and nothing was consumed"
        );
    }

    // ---- writers --------------------------------------------------------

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
            matches!(current(d.path()), Loaded::Present(m) if m.kind == CrashKind::Panic && m.message == "boom")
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
        assert!(matches!(current(d.path()), Loaded::Present(m) if m.message == "first"));
        record_in(
            d.path(),
            &marker(CrashKind::Panic, "1-1", "third", "a.rs:3:1"),
            true,
        )
        .unwrap();
        assert!(matches!(current(d.path()), Loaded::Present(m) if m.message == "third"));
    }

    #[test]
    fn the_first_panic_of_a_burst_is_kept_and_a_later_one_replaces_it() {
        let d = dir();
        let armed = Armed {
            dir: d.path().to_path_buf(),
            session_id: "5-5".to_string(),
            started: 1,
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
            matches!(current(d.path()), Loaded::Present(m) if m.message == "root cause" && m.backtrace.len() == 1)
        );
        record_panic_for(
            &armed,
            1_000 + PANIC_BURST_SECS * 3,
            "much later",
            "l.rs:3:3",
            &[],
        )
        .unwrap();
        assert!(matches!(current(d.path()), Loaded::Present(m) if m.message == "much later"));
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
        let raw = fs::read_to_string(d.path().join(CURRENT_FILE)).unwrap();
        assert!(
            raw.len() as u64 <= MAX_FILE_BYTES,
            "marker file is {} bytes",
            raw.len()
        );
        assert!(
            !raw.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
            "secret reached disk"
        );
        let Loaded::Present(back) = current(d.path()) else {
            panic!("expected a marker")
        };
        assert!(back.message.len() <= MAX_MESSAGE_BYTES);
        assert_eq!(back.backtrace.len(), MAX_FRAMES);
        assert!(back.backtrace.iter().all(|f| f.len() <= MAX_FRAME_BYTES));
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
        assert_eq!(launch(d.path(), "3-3", 3).previous, None);
        assert!(matches!(load(d.path(), SESSION_FILE), Loaded::Present(_)));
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
            matches!(current(&path), Loaded::Present(_)),
            "the final file parses"
        );
        let stray: Vec<_> = fs::read_dir(&path)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(stray.is_empty(), "temp files left behind: {stray:?}");
    }

    // ---- identity -------------------------------------------------------

    #[test]
    fn frames_that_name_the_crate_are_the_signature_not_the_build_hash() {
        let frames = vec![
            "   0: std::panicking::begin_panic".to_string(),
            "             at /rustc/abc/library/std/src/panicking.rs:1".to_string(),
            "   1: waylode_lib::graph::lanes::assign::h0123456789abcdef".to_string(),
            "             at /Users/ann/work/src/lanes.rs:210".to_string(),
            "   2: waylode_lib::graph::run".to_string(),
            "   3: tokio::runtime::task".to_string(),
            "   4: waylode::main::hfedcba9876543210".to_string(),
            "   5: waylode::extra".to_string(),
        ];
        assert_eq!(
            in_crate_frames(&frames),
            [
                "waylode_lib::graph::lanes::assign",
                "waylode_lib::graph::run",
                "waylode::main"
            ]
        );
        assert!(in_crate_frames(&["nonsense".to_string(), "x: waylode".to_string()]).is_empty());
    }

    #[test]
    fn the_signature_is_the_same_crash_in_any_release_and_the_dismissal_key_is_not() {
        let a = marker(CrashKind::Panic, "1-1", "msg one", "src/a.rs:10:5");
        assert_eq!(signature(&a).len(), 16);
        let mut later = a.clone();
        later.version = "9.9.9".to_string();
        later.session_id = "9-9".to_string();
        later.message = "different words".to_string();
        later.build_id = "other".to_string();
        assert_eq!(
            signature(&a),
            signature(&later),
            "version, session and wording are not the crash"
        );
        assert_ne!(
            dismiss_key(&a),
            dismiss_key(&later),
            "but a new release is asked again"
        );
        let mut other_place = a.clone();
        other_place.location = "src/a.rs:11:5".to_string();
        let mut other_frame = a.clone();
        other_frame.backtrace = vec!["   0: waylode::elsewhere".to_string()];
        let mut other_kind = a.clone();
        other_kind.kind = CrashKind::WebContent;
        let all = [&a, &other_place, &other_frame, &other_kind].map(signature);
        for (i, x) in all.iter().enumerate() {
            for y in &all[i + 1..] {
                assert_ne!(x, y);
            }
        }
    }

    #[test]
    fn the_signature_is_pinned_so_posted_ones_keep_matching() {
        let m = CrashMarker {
            location: "l".into(),
            backtrace: vec!["   0: waylode::f".into()],
            ..marker(CrashKind::Panic, "1-1", "m", "l")
        };
        assert_eq!(signature(&m), "c103b7e27fb93ffb");
    }

    #[test]
    fn a_report_id_is_stable_for_a_report_and_distinct_between_reports() {
        let a = marker(CrashKind::Panic, "1-1", "m", "a.rs:1:1");
        let id = report_id(&a);
        assert_eq!(id.len(), 32);
        assert!(id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        assert_eq!(id, report_id(&a.clone()));
        let mut other = a.clone();
        other.session_id = "2-2".to_string();
        assert_ne!(id, report_id(&other));
        other = a.clone();
        other.at_secs += 1;
        assert_ne!(id, report_id(&other));
        assert!(
            !crate::ledger::redact::carries_secret(&format!(
                "Crash-Report-Id: {id}\nCrash-Signature: {}",
                signature(&a)
            )),
            "the redactor must not eat the report's own ids"
        );
    }

    // ---- dismissals -----------------------------------------------------

    #[test]
    fn dismissals_are_remembered_bounded_and_unreadable_means_ask_again() {
        let d = dir();
        assert!(!is_dismissed(d.path(), "aa"));
        dismiss(d.path(), "aa").unwrap();
        assert!(is_dismissed(d.path(), "aa"));
        for i in 0..(MAX_DISMISSED + 10) {
            dismiss(d.path(), &format!("{i:016x}")).unwrap();
        }
        assert_eq!(
            load_state::<Dismissed>(d.path(), DISMISSED_FILE)
                .signatures
                .len(),
            MAX_DISMISSED
        );
        assert!(!is_dismissed(d.path(), "aa"), "the oldest went first");
        fs::write(d.path().join(DISMISSED_FILE), b"garbage").unwrap();
        assert!(
            !is_dismissed(d.path(), &format!("{:016x}", MAX_DISMISSED + 9)),
            "unreadable list asks again"
        );
    }

    #[test]
    fn a_dismissed_crash_is_not_offered_again_on_that_release_and_is_on_the_next() {
        let d = dir();
        let m = marker(CrashKind::Panic, "1-1", "boom", "a.rs:1:1");
        store(d.path(), MARKER_FILE, &m).unwrap();
        let view = view_in(d.path(), &no_log()).unwrap().expect("offered");
        resolve_in(d.path(), &view.signature, true).unwrap();
        assert_eq!(pending(d.path()), Loaded::Absent);
        store(d.path(), MARKER_FILE, &m).unwrap();
        assert!(
            view_in(d.path(), &no_log()).unwrap().is_none(),
            "same crash, same release, dismissed"
        );
        assert_eq!(pending(d.path()), Loaded::Absent);
        let mut newer = m.clone();
        newer.version = "9.9.9".to_string();
        store(d.path(), MARKER_FILE, &newer).unwrap();
        assert!(
            view_in(d.path(), &no_log()).unwrap().is_some(),
            "the same crash on a new release is asked about once more"
        );
        let other = marker(CrashKind::Panic, "2-2", "boom", "a.rs:2:2");
        store(d.path(), MARKER_FILE, &other).unwrap();
        assert!(
            view_in(d.path(), &no_log()).unwrap().is_some(),
            "a different crash is still offered"
        );
    }

    #[test]
    fn resolve_refuses_a_signature_that_is_not_the_pending_crash() {
        let d = dir();
        store(
            d.path(),
            MARKER_FILE,
            &marker(CrashKind::Panic, "1-1", "boom", "a.rs:1:1"),
        )
        .unwrap();
        assert!(resolve_in(d.path(), "0000000000000000", true).is_err());
        assert!(
            matches!(pending(d.path()), Loaded::Present(_)),
            "nothing was dropped"
        );
        assert!(!is_dismissed(d.path(), "0000000000000000"));
    }

    #[test]
    fn a_report_that_cannot_be_removed_is_recorded_so_it_is_not_offered_again() {
        let d = dir();
        let m = marker(CrashKind::Panic, "1-1", "boom", "a.rs:1:1");
        store(d.path(), MARKER_FILE, &m).unwrap();
        consume_with(d.path(), &m, &|_, _| Err("disk said no".to_string()));
        assert!(
            pending(d.path()) != Loaded::Absent,
            "the removal really failed"
        );
        assert!(is_dismissed(d.path(), &dismiss_key(&m)));
        assert!(
            view_in(d.path(), &no_log()).unwrap().is_none(),
            "the next launch does not offer it"
        );
    }

    // ---- crash loop -----------------------------------------------------

    #[test]
    fn three_unclean_launches_within_five_minutes_make_the_next_one_safe_mode() {
        let d = dir();
        let t = 10_000;
        for (i, at) in [t, t + 30, t + 90].into_iter().enumerate() {
            let l = launch(d.path(), &format!("{i}-{i}"), at);
            assert!(!l.safe_mode, "launch {i} is not yet a loop");
        }
        assert!(launch(d.path(), "3-3", t + 120).safe_mode);
    }

    #[test]
    fn launches_spread_out_or_that_lasted_are_not_a_loop() {
        let d = dir();
        for (i, at) in [0u64, 400, 800, 1_200].into_iter().enumerate() {
            assert!(
                !launch(d.path(), &format!("{i}-{i}"), at).safe_mode,
                "five-minute window"
            );
        }
        let d = dir();
        for (i, at) in [0u64, 10, 20].into_iter().enumerate() {
            let session = format!("{i}-{i}");
            launch(d.path(), &session, at);
            mark_launch_clean_in(d.path(), &session).unwrap();
        }
        assert!(
            !launch(d.path(), "9-9", 30).safe_mode,
            "launches that lasted do not count"
        );
    }

    #[test]
    fn a_quit_marks_its_launch_clean_and_the_list_is_capped() {
        let d = dir();
        launch(d.path(), "1-1", 1);
        clean_exit_in(d.path(), "1-1").unwrap();
        let list: Launches = load_state(d.path(), LAUNCHES_FILE);
        assert!(list.launches.iter().all(|l| l.clean));
        for i in 0..20 {
            launch(d.path(), &format!("{i}-x"), 100 + i);
        }
        let list: Launches = load_state(d.path(), LAUNCHES_FILE);
        assert_eq!(list.launches.len(), MAX_LAUNCHES);
    }

    #[test]
    fn starting_normally_forgets_the_loop() {
        let d = dir();
        for (i, at) in [0u64, 10, 20, 30].into_iter().enumerate() {
            launch(d.path(), &format!("{i}-{i}"), at);
        }
        clear_launches_in(d.path()).unwrap();
        assert!(!launch(d.path(), "9-9", 40).safe_mode);
    }

    // ---- sending --------------------------------------------------------

    type Reply = Box<dyn Fn() -> Result<Vec<u8>, crate::ipc_error::CommandError>>;

    struct Gh {
        calls: RefCell<Vec<Vec<String>>>,
        search: Reply,
        create: Reply,
    }

    impl Gh {
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                search: Box::new(|| Ok(b"[]".to_vec())),
                create: Box::new(|| {
                    Ok(b"https://github.com/bharathvbcr/GitPulse/issues/9\n".to_vec())
                }),
            }
        }

        fn run(
            &self,
            args: &[&str],
            _t: Duration,
        ) -> Result<Vec<u8>, crate::ipc_error::CommandError> {
            self.calls
                .borrow_mut()
                .push(args.iter().map(|a| a.to_string()).collect());
            match args[0] {
                "search" => (self.search)(),
                "api" => Ok(b"octo-cat\n".to_vec()),
                _ => (self.create)(),
            }
        }

        fn creates(&self) -> usize {
            self.calls
                .borrow()
                .iter()
                .filter(|c| c[0] == "issue")
                .count()
        }
    }

    fn body_for(m: &CrashMarker) -> String {
        format!(
            "Waylode crash report\n\nCrash-Signature: {}\nCrash-Report-Id: {}",
            signature(m),
            report_id(m)
        )
    }

    fn ready() -> (tempfile::TempDir, tempfile::TempDir, CrashMarker) {
        let d = dir();
        let m = marker(CrashKind::Panic, "1-1", "boom", "a.rs:1:1");
        store(d.path(), MARKER_FILE, &m).unwrap();
        (d, dir(), m)
    }

    fn ctx<'a>(
        d: &'a tempfile::TempDir,
        scratch: &'a tempfile::TempDir,
        run: GhRun<'a>,
        session: &'a str,
    ) -> SendCtx<'a> {
        SendCtx {
            dir: d.path(),
            session,
            scratch: scratch.path(),
            run,
        }
    }

    #[test]
    fn a_post_searches_for_its_id_first_creates_once_and_then_consumes_the_marker() {
        let (d, s, m) = ready();
        let gh = Gh::new();
        let run = |a: &[&str], t| gh.run(a, t);
        let out = post_in(
            &ctx(&d, &s, &run, "2-2"),
            &signature(&m),
            "bug: boom",
            &body_for(&m),
        )
        .unwrap();
        assert_eq!(
            out,
            PostOutcome {
                url: "https://github.com/bharathvbcr/GitPulse/issues/9".into(),
                already_posted: false
            }
        );
        let calls = gh.calls.borrow();
        assert_eq!(
            calls[0][0], "search",
            "the id is searched for before anything is created"
        );
        assert_eq!(
            calls[0].last().map(String::as_str),
            Some(report_id(&m).as_str())
        );
        assert_eq!(gh.creates(), 1);
        assert_eq!(
            pending(d.path()),
            Loaded::Absent,
            "consumed only after the post"
        );
    }

    #[test]
    fn a_retry_after_a_timeout_finds_the_issue_that_was_already_made() {
        let (d, s, m) = ready();
        let mut gh = Gh::new();
        gh.search = Box::new(|| {
            Ok(br#"[{"number":4,"title":"t","url":"https://github.com/bharathvbcr/GitPulse/issues/4","state":"OPEN"}]"#.to_vec())
        });
        let run = |a: &[&str], t| gh.run(a, t);
        let out = post_in(
            &ctx(&d, &s, &run, "2-2"),
            &signature(&m),
            "bug: boom",
            &body_for(&m),
        )
        .unwrap();
        assert!(out.already_posted);
        assert_eq!(out.url, "https://github.com/bharathvbcr/GitPulse/issues/4");
        assert_eq!(gh.creates(), 0, "no second issue");
        assert_eq!(pending(d.path()), Loaded::Absent);
    }

    #[test]
    fn if_the_search_cannot_run_nothing_is_posted_and_the_marker_stays() {
        let (d, s, m) = ready();
        let mut gh = Gh::new();
        gh.search = Box::new(|| Err("network is down".to_string().into()));
        let run = |a: &[&str], t| gh.run(a, t);
        let error = post_in(
            &ctx(&d, &s, &run, "2-2"),
            &signature(&m),
            "bug: boom",
            &body_for(&m),
        )
        .unwrap_err();
        assert!(error.contains("nothing was posted"), "{error}");
        assert_eq!(gh.creates(), 0);
        assert!(matches!(pending(d.path()), Loaded::Present(_)));
    }

    #[test]
    fn a_failed_post_keeps_the_marker_for_another_try() {
        let (d, s, m) = ready();
        let mut gh = Gh::new();
        gh.create = Box::new(|| Err("command timed out".to_string().into()));
        let run = |a: &[&str], t| gh.run(a, t);
        assert!(post_in(
            &ctx(&d, &s, &run, "2-2"),
            &signature(&m),
            "bug: boom",
            &body_for(&m)
        )
        .is_err());
        assert!(matches!(pending(d.path()), Loaded::Present(_)));
    }

    #[test]
    fn the_gate_refuses_what_is_not_a_previous_sessions_pending_crash_with_its_lines() {
        let (d, s, m) = ready();
        let gh = Gh::new();
        let run = |a: &[&str], t| gh.run(a, t);
        let sig = signature(&m);
        let good = body_for(&m);
        let refused = |session: &str, signature: &str, title: &str, body: &str| {
            post_in(&ctx(&d, &s, &run, session), signature, title, body).is_err()
        };
        assert!(
            refused("2-2", "0000000000000000", "t", &good),
            "another signature"
        );
        assert!(
            refused("1-1", &sig, "t", &good),
            "the running session's own crash"
        );
        assert!(
            refused("2-2", &sig, "t", "no ids in this body"),
            "missing id lines"
        );
        assert!(
            refused("2-2", &sig, "t", &format!("Crash-Signature: {sig}")),
            "missing report id"
        );
        assert!(
            refused(
                "2-2",
                &sig,
                "t",
                &good.replace("Crash-Report-Id: ", "Crash-Report-Id: x")
            ),
            "wrong report id"
        );
        let token = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        assert!(
            refused("2-2", &sig, "t", &format!("{good}\ntoken={token}")),
            "a credential in the body"
        );
        assert!(
            refused("2-2", &sig, &format!("key {token}"), &good),
            "a credential in the title"
        );
        assert_eq!(gh.calls.borrow().len(), 0, "gh was never reached");
        assert!(matches!(pending(d.path()), Loaded::Present(_)));
    }

    #[test]
    fn debug_and_uncommitted_builds_cannot_post() {
        for (build, build_id) in [("debug", "abc"), ("release", "abc123-dirty aarch64")] {
            let d = dir();
            let s = dir();
            let mut m = marker(CrashKind::Panic, "1-1", "boom", "a.rs:1:1");
            m.build = build.to_string();
            m.build_id = build_id.to_string();
            store(d.path(), MARKER_FILE, &m).unwrap();
            let gh = Gh::new();
            let run = |a: &[&str], t| gh.run(a, t);
            let error = post_in(
                &ctx(&d, &s, &run, "2-2"),
                &signature(&m),
                "t",
                &body_for(&m),
            )
            .unwrap_err();
            assert!(error.contains("does not post"), "{error}");
            assert_eq!(gh.calls.borrow().len(), 0);
            assert!(post_block_reason(&m).is_some());
        }
        assert!(post_block_reason(&marker(CrashKind::Panic, "1-1", "m", "l")).is_none());
    }

    #[test]
    fn a_second_click_while_the_first_is_in_flight_posts_nothing() {
        let (d, s, m) = ready();
        let gh = Gh::new();
        let run = |a: &[&str], t| gh.run(a, t);
        let context = ctx(&d, &s, &run, "2-2");
        let _first = InFlight::acquire(context.flight_key(&m)).unwrap();
        let error = post_in(&context, &signature(&m), "t", &body_for(&m)).unwrap_err();
        assert!(error.contains("already being sent"), "{error}");
        assert_eq!(gh.calls.borrow().len(), 0);
        drop(_first);
        assert!(
            post_in(&context, &signature(&m), "bug: boom", &body_for(&m)).is_ok(),
            "released when the first ends"
        );
    }

    const HIT_7: &str = r#"[{"number":7,"title":"t","url":"https://github.com/bharathvbcr/GitPulse/issues/7","state":"OPEN"}]"#;

    #[test]
    fn a_plus_one_comment_goes_through_the_same_gate_and_consumes_the_marker() {
        let (d, s, m) = ready();
        let mut gh = Gh::new();
        gh.search = Box::new(|| Ok(HIT_7.as_bytes().to_vec()));
        let run = |a: &[&str], t| gh.run(a, t);
        let context = ctx(&d, &s, &run, "2-2");
        preflight_in(&context, &signature(&m)).unwrap();
        let before = gh.calls.borrow().len();
        assert!(comment_in(&context, &signature(&m), 7, "no ids").is_err());
        assert!(comment_in(&context, &signature(&m), 0, &body_for(&m)).is_err());
        assert_eq!(gh.calls.borrow().len(), before, "refused before gh");
        comment_in(&context, &signature(&m), 7, &body_for(&m)).unwrap();
        assert_eq!(gh.calls.borrow()[before][..3], ["issue", "comment", "7"]);
        assert_eq!(pending(d.path()), Loaded::Absent);
    }

    #[test]
    fn a_comment_goes_only_to_an_issue_this_reports_own_search_returned() {
        let (d, s, m) = ready();
        let mut gh = Gh::new();
        gh.search = Box::new(|| Ok(HIT_7.as_bytes().to_vec()));
        let run = |a: &[&str], t| gh.run(a, t);
        let context = ctx(&d, &s, &run, "2-2");
        let comments = |gh: &Gh| gh.calls.borrow().iter().filter(|c| c[0] == "issue").count();
        // Before any preflight nothing has been offered.
        let early = comment_in(&context, &signature(&m), 7, &body_for(&m)).unwrap_err();
        assert!(early.contains("duplicate search"), "{early}");
        preflight_in(&context, &signature(&m)).unwrap();
        // An arbitrary number the webview sends is refused; no gh call is made.
        let other = comment_in(&context, &signature(&m), 8, &body_for(&m)).unwrap_err();
        assert!(other.contains("#8"), "{other}");
        assert_eq!(comments(&gh), 0);
        // The in-flight guard covers a comment too.
        let held = InFlight::acquire(context.flight_key(&m)).unwrap();
        let busy = comment_in(&context, &signature(&m), 7, &body_for(&m)).unwrap_err();
        assert!(busy.contains("already being sent"), "{busy}");
        drop(held);
        comment_in(&context, &signature(&m), 7, &body_for(&m)).unwrap();
        assert_eq!(comments(&gh), 1);
        // Confirmed once: the marker is gone and the offer with it, so a repeat
        // cannot add the same report a second time.
        assert!(comment_in(&context, &signature(&m), 7, &body_for(&m)).is_err());
        assert_eq!(comments(&gh), 1);
    }

    #[test]
    fn the_gate_scrubs_the_home_folder_again_and_still_refuses_a_credential() {
        let (d, _s, m) = ready();
        let sig = signature(&m);
        let body = format!(
            "crashed in /Users/ann/secret-repo and C:\\Users\\Bob\\x\n{}",
            body_for(&m)
        );
        let gated = gate_in(d.path(), "2-2", &sig, "bug at /home/runner/work", &body).unwrap();
        assert!(!gated.body.contains("/Users/ann") && !gated.body.contains("Bob"));
        assert!(gated.body.contains("~/secret-repo"));
        assert_eq!(gated.title, "bug at ~/work");
        let token = "ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8";
        assert!(gate_in(d.path(), "2-2", &sig, "t", &format!("{body}\nkey {token}")).is_err());
    }

    /// A body built by `outgoingText` in `crashReport.ts` (the fixture is also
    /// asserted against it in `scripts/crash-report-contract.test.ts`) passes the
    /// Rust gate unchanged: the two redactors agree about a real report.
    #[test]
    fn a_body_the_frontend_builds_passes_the_rust_secret_check() {
        let (d, _s, m) = ready();
        let body = include_str!("crash_report_body.fixture.txt")
            .replace("{{ID}}", &report_id(&m))
            .replace("{{SIG}}", &signature(&m));
        assert!(!crate::ledger::redact::carries_secret(&body), "{body}");
        let gated = gate_in(d.path(), "2-2", &signature(&m), "bug: boom", &body).unwrap();
        assert_eq!(gated.body, body, "nothing in it needed rewriting");
    }

    #[test]
    fn builds_that_cannot_name_their_commit_cannot_post_either() {
        for build_id in ["unknown", "unknown-aarch64-apple-darwin", "", "  "] {
            let mut m = marker(CrashKind::Panic, "1-1", "boom", "a.rs:1:1");
            m.build_id = build_id.to_string();
            let reason = post_block_reason(&m).unwrap_or_default();
            assert!(reason.contains("own commit"), "{build_id:?}: {reason}");
        }
        let mut known = marker(CrashKind::Panic, "1-1", "boom", "a.rs:1:1");
        known.build_id = "0123456789ab-aarch64-apple-darwin".to_string();
        assert!(post_block_reason(&known).is_none());
    }

    #[test]
    fn starting_normally_does_not_end_a_safe_mode_the_person_asked_for() {
        let d = dir();
        launch(d.path(), "1-1", 1);
        let loop_only = leave_crash_safe_mode(d.path(), None).unwrap();
        assert!(!loop_only.active);
        let list: Launches = load_state(d.path(), LAUNCHES_FILE);
        assert!(
            list.launches.iter().all(|l| l.clean),
            "the loop is forgotten"
        );
        let asked = leave_crash_safe_mode(d.path(), Some("Started with --safe-mode")).unwrap();
        assert!(asked.active);
        assert!(asked.reason.unwrap().contains("--safe-mode"));
    }

    #[test]
    fn a_hostile_field_costs_bounded_work_and_never_exposes_half_a_token() {
        let token = "ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8";
        let filler = "x ".repeat(MAX_MESSAGE_BYTES * 4 - 10);
        // A credential that straddles the 8x prefix limit.
        let text = format!("{filler}{token} tail");
        let prefix = prefix_for_redaction(&text, MAX_MESSAGE_BYTES);
        assert!(prefix.len() <= MAX_MESSAGE_BYTES * 8);
        assert!(
            !prefix.contains("ghp_"),
            "cut before the token, not through it"
        );
        let huge = "word ".repeat(4_000_000);
        let started = std::time::Instant::now();
        let mut m = marker(CrashKind::Panic, "1-1", &huge, "a.rs:1:1");
        m = m.sanitized();
        assert!(m.message.len() <= MAX_MESSAGE_BYTES);
        assert!(started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(30)));
        assert_eq!(prefix_for_redaction("short", 10), "short");
        assert_eq!(
            prefix_for_redaction(&"y".repeat(100), 1),
            "",
            "no boundary, no text"
        );
    }

    // ---- launches that died before they recorded themselves ---------------

    /// A session that panicked before `begin_session`: only its marker exists.
    fn early_panic(dir: &Path, session: &str, at: u64) {
        let mut m = marker(CrashKind::Panic, session, "early", "src/lib.rs:1:1");
        m.at_secs = at;
        record_in(dir, &m, true).unwrap();
    }

    #[test]
    fn a_panic_before_the_sentinel_is_a_real_crash_not_a_recovery() {
        let d = dir();
        early_panic(d.path(), "7-7", 100);
        let l = launch(d.path(), "8-8", 200);
        let previous = l.previous.expect("reported");
        assert_eq!(previous.kind, CrashKind::Panic);
        assert_eq!(previous.session_id, "7-7");
        assert!(!previous.recovered, "no clean launch is on record for it");
    }

    #[test]
    fn a_panic_before_the_sentinel_is_not_discarded_as_stale_beside_an_older_sentinel() {
        let d = dir();
        launch(d.path(), "1-1", 10); // dies unclean: its sentinel stays
        early_panic(d.path(), "7-7", 100);
        let l = launch(d.path(), "8-8", 200);
        let previous = l.previous.expect("reported");
        assert_eq!(
            previous.kind,
            CrashKind::Panic,
            "the panic, not the old sentinel"
        );
        assert_eq!(previous.session_id, "7-7");
        assert!(!previous.recovered);
    }

    #[test]
    fn a_survived_panic_is_recovered_only_when_its_launch_ended_clean() {
        let d = dir();
        launch(d.path(), "1-1", 1);
        record_in(
            d.path(),
            &marker(CrashKind::Panic, "1-1", "boom", "a.rs:1:1"),
            true,
        )
        .unwrap();
        clean_exit_in(d.path(), "1-1").unwrap();
        assert!(launch(d.path(), "2-2", 50).previous.unwrap().recovered);
    }

    #[test]
    fn three_launches_that_panic_before_setup_trip_safe_mode() {
        let d = dir();
        let t = 10_000;
        for (i, at) in [t, t + 30, t + 60].into_iter().enumerate() {
            early_panic(d.path(), &format!("e{i}-{i}"), at);
        }
        let l = launch(d.path(), "next-1", t + 90);
        assert!(
            l.safe_mode,
            "three early panics inside five minutes are a loop"
        );
        // The same three, spread over more than the window, are not.
        let d = dir();
        for (i, at) in [t, t + 400, t + 800].into_iter().enumerate() {
            early_panic(d.path(), &format!("e{i}-{i}"), at);
        }
        assert!(!launch(d.path(), "next-2", t + 900).safe_mode);
    }

    #[test]
    fn the_preflight_names_the_account_and_never_turns_a_failed_search_into_none() {
        let (d, s, m) = ready();
        let mut gh = Gh::new();
        let run = |a: &[&str], t| gh.run(a, t);
        let none = preflight_in(&ctx(&d, &s, &run, "2-2"), &signature(&m)).unwrap();
        assert_eq!(none.identity.as_deref(), Some("octo-cat"));
        assert_eq!(none.duplicates.status, DuplicateStatus::None);
        assert_eq!(none.blocked, None);
        assert_eq!(
            gh.calls
                .borrow()
                .iter()
                .find(|c| c[0] == "search")
                .unwrap()
                .last()
                .map(String::as_str),
            Some(signature(&m).as_str())
        );
        gh.search = Box::new(|| Err("rate limited".to_string().into()));
        let run = |a: &[&str], t| gh.run(a, t);
        let down = preflight_in(&ctx(&d, &s, &run, "2-2"), &signature(&m)).unwrap();
        assert_eq!(down.duplicates.status, DuplicateStatus::Unavailable);
        assert!(down.duplicates.reason.is_some() && down.duplicates.hits.is_empty());
        gh.search = Box::new(|| {
            Ok(br#"[{"number":4,"title":"t","url":"https://github.com/bharathvbcr/GitPulse/issues/4","state":"OPEN"}]"#.to_vec())
        });
        let run = |a: &[&str], t| gh.run(a, t);
        let found = preflight_in(&ctx(&d, &s, &run, "2-2"), &signature(&m)).unwrap();
        assert_eq!(found.duplicates.status, DuplicateStatus::Found);
        assert_eq!(found.duplicates.hits[0].number, 4);
        assert!(
            preflight_in(&ctx(&d, &s, &run, "2-2"), "0000000000000000").is_err(),
            "not a general search route"
        );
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

    fn lines(spec: &[&str]) -> Vec<String> {
        spec.iter().map(|s| s.to_string()).collect()
    }

    #[cfg(feature = "gui")]
    #[test]
    fn crash_safe_mode_clear_restarts_mod_watcher() {
        use tauri::Manager as _;

        let _guard = crate::mods::safe_mode_test_lock();
        let tmp = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        app.manage(crate::mods::ModsState::with_root(tmp.path().to_path_buf()));

        let mods_state = app.state::<crate::mods::ModsState>();
        mods_state.apply_safe_mode(app.handle(), true, Some("crash loop".into()));
        assert!(crate::mods::is_safe_mode());
        assert!(mods_state.watcher.lock().unwrap().is_none());

        apply_crash_safe_mode_clear_to_mods(app.handle(), true, false);
        assert!(!crate::mods::is_safe_mode());
        assert!(mods_state.watcher.lock().unwrap().is_some());

        crate::mods::set_safe_mode(false, None);
    }
}
