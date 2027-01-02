// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the log directory keeps, and for how long.
//!
//! The sink in the parent module rotates a live `<stem>.log` into a dated
//! archive `<stem>.<UTC time of its last write>.log` when it fills or the UTC day changes. This
//! module owns the other half: naming and finding those archives, deleting what
//! is older than [`RETENTION_DAYS`] or past the directory's size cap, and
//! reporting what is on disk.
//!
//! The prune is the only code that deletes from the log directory, so its rules
//! are narrow on purpose. It looks only at names built from a known binary
//! stem, never follows a link, never touches a `.lock` sidecar or the directory
//! itself, and takes a live file only when no process holds its generation lock.

use super::{format_utc, now_epoch_secs, open_log_file};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once, PoisonError};
use std::time::Duration;

/// How long a log file is kept, by its last modification.
pub const RETENTION_DAYS: u64 = 7;

/// Size cap across the log directory.
///
/// Measured 2026-11-28 on a development host (debug builds, so the debug lines
/// release builds drop are included): `waylode-hook.log` held 1,059 lines and
/// 64 KB over 10.5 minutes, about 6 KB a minute or 63 MB across seven days for
/// that one binary; the app, MCP server and daemon wrote under 4 KB each in the
/// same window. 128 MiB is twice the busiest observed week, so the cap is a
/// runaway guard that ordinary use does not reach, not what decides retention.
pub const MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;

const DAY_SECS: u64 = 86_400;
/// Most entries one report lists, so a directory somebody filled by hand
/// cannot make the report itself unbounded.
const MAX_LISTED_FILES: usize = 500;
/// Most error strings one prune keeps.
const MAX_PRUNE_ERRORS: usize = 20;
/// How often the prune runs after the first pass at startup.
const PRUNE_INTERVAL: Duration = Duration::from_secs(DAY_SECS);

/// Every binary this repository ships names its log from this list.
pub(super) const CURRENT_STEMS: [&str; 7] = super::LOGGED_BINARIES;
/// The same binaries under their transition-era names, still installed beside
/// the new ones and still writing to the legacy directory.
pub(super) const LEGACY_STEMS: [&str; 5] = [
    "gitpulse",
    "gitpulsed",
    "gitpulse-mcp",
    "gitpulse-hook",
    "gitpulse-ptyd",
];

/// Which files a prune may consider, and how long and how large they may be.
#[derive(Debug, Clone, Copy)]
pub struct LogPolicy<'a> {
    pub retention_secs: u64,
    pub max_total_bytes: u64,
    pub stems: &'a [&'a str],
}

impl<'a> LogPolicy<'a> {
    pub fn standard(stems: &'a [&'a str]) -> Self {
        Self {
            retention_secs: RETENTION_DAYS * DAY_SECS,
            max_total_bytes: MAX_TOTAL_BYTES,
            stems,
        }
    }
}

/// What the most recent prune did.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct LogPruneSummary {
    /// When it ran, ISO-8601 UTC.
    pub at_utc: String,
    pub removed_files: u64,
    pub removed_bytes: u64,
    /// Files the prune could not remove, and why.
    pub errors: Vec<String>,
}

/// A prune's summary plus the one fact the summary's wire shape does not carry:
/// the size cap removed a file younger than the retention window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub summary: LogPruneSummary,
    pub capped_short: bool,
}

/// One file in the log directory.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LogFileInfo {
    pub name: String,
    pub path: String,
    pub bytes: u64,
    pub modified_utc: String,
    pub live: bool,
}

/// The log directory's own account of itself.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LogFilesReport {
    pub dir: String,
    pub dir_display: String,
    pub home_dir: String,
    pub retention_days: u64,
    pub max_total_bytes: u64,
    pub total_bytes: u64,
    pub files: Vec<LogFileInfo>,
    pub oldest_retained_utc: Option<String>,
    pub capped_short: bool,
    pub detailed: bool,
    pub last_prune: Option<LogPruneSummary>,
    pub degraded: Option<String>,
}

impl LogFilesReport {
    /// The answer for a process with no log directory to describe. Says why,
    /// rather than listing nothing as if the directory were empty.
    pub fn unavailable(reason: &str) -> Self {
        Self {
            dir: String::new(),
            dir_display: String::new(),
            home_dir: home_dir(),
            retention_days: RETENTION_DAYS,
            max_total_bytes: MAX_TOTAL_BYTES,
            total_bytes: 0,
            files: Vec::new(),
            oldest_retained_utc: None,
            capped_short: false,
            detailed: super::detailed_logging(),
            last_prune: None,
            degraded: Some(reason.to_string()),
        }
    }
}

// ---- names ----------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Live,
    Archive,
}

/// Orders archives of one stem oldest to newest: the stamp, then the collision
/// counter. A legacy `<stem>.log.1` has an empty stamp and so sorts first.
type ArchiveOrder = (String, u32);

/// `2026-11-28T160324Z`: the UTC time of the rolled file's last write, without colons so the name is
/// valid on every filesystem.
fn archive_stamp(epoch_secs: u64) -> String {
    format_utc(epoch_secs).replace(':', "")
}

fn is_stamp(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 18
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            10 => *byte == b'T',
            17 => *byte == b'Z',
            _ => byte.is_ascii_digit(),
        })
}

/// Classifies `name` as one of `stem`'s files, or `None` for anything else.
fn classify_for(stem: &str, name: &str) -> Option<(Kind, ArchiveOrder)> {
    if name == format!("{stem}.log") {
        return Some((Kind::Live, (String::new(), 0)));
    }
    if name == format!("{stem}.log.1") {
        return Some((Kind::Archive, (String::new(), 0)));
    }
    let rest = name.strip_prefix(stem)?.strip_prefix('.')?;
    let stamp = rest.get(..18)?;
    if !is_stamp(stamp) {
        return None;
    }
    let tail = rest.get(18..)?;
    let counter = if tail == ".log" {
        0
    } else {
        let digits = tail.strip_prefix(".log.")?;
        if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok()?
    };
    Some((Kind::Archive, (stamp.to_string(), counter)))
}

fn classify<'a>(stems: &'a [&'a str], name: &str) -> Option<(&'a str, Kind, ArchiveOrder)> {
    stems
        .iter()
        .find_map(|stem| classify_for(stem, name).map(|(kind, order)| (*stem, kind, order)))
}

/// A free archive name for the live file of `stem`, last written at
/// `epoch_secs`. Two rotations in one second get `.1`, `.2`, ... rather than
/// the second silently replacing the first.
pub(super) fn archive_path(dir: &Path, stem: &str, epoch_secs: u64) -> Result<PathBuf, String> {
    let stamp = archive_stamp(epoch_secs);
    let first = dir.join(format!("{stem}.{stamp}.log"));
    if fs::symlink_metadata(&first).is_err() {
        return Ok(first);
    }
    (1..10_000u32)
        .map(|n| dir.join(format!("{stem}.{stamp}.log.{n}")))
        .find(|path| fs::symlink_metadata(path).is_err())
        .ok_or_else(|| format!("no free archive name for {stem} at {stamp}"))
}

/// The newest rotated file of `stem`, for the tail to read before the live one.
///
/// Whatever holds the newest archive name is returned, regular file or not.
/// The reader opens it with `O_NOFOLLOW | O_NONBLOCK` and refuses anything but
/// an unaliased regular file, so a FIFO or a link there makes the tail report
/// itself incomplete. Skipping it here would hand the reader an older archive
/// and present a record with a hole in it as whole.
pub(super) fn newest_archive(dir: &Path, stem: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            match classify_for(stem, &name)? {
                (Kind::Archive, order) => Some((order, entry.path())),
                (Kind::Live, _) => None,
            }
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, path)| path)
}

// ---- listing --------------------------------------------------------------

struct Found {
    path: PathBuf,
    name: String,
    stem: String,
    kind: Kind,
    order: ArchiveOrder,
    bytes: u64,
    modified: u64,
}

struct Listing {
    found: Vec<Found>,
    error: Option<String>,
}

fn modified_secs(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Regular files in `dir` whose names are ours. Judged by `symlink_metadata`,
/// so a link named like an archive is not a candidate for anything.
fn list(dir: &Path, stems: &[&str]) -> Listing {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Listing {
                found: Vec::new(),
                error: None,
            };
        }
        Err(error) => {
            return Listing {
                found: Vec::new(),
                error: Some(format!("read {}: {error}", dir.display())),
            };
        }
    };
    let mut found = Vec::new();
    let mut error = None;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                error.get_or_insert(format!("read {}: {e}", dir.display()));
                continue;
            }
        };
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some((stem, kind, order)) = classify(stems, &name) else {
            continue;
        };
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        found.push(Found {
            path,
            name,
            stem: stem.to_string(),
            kind,
            order,
            bytes: metadata.len(),
            modified: modified_secs(&metadata),
        });
    }
    Listing { found, error }
}

// ---- prune ----------------------------------------------------------------

struct Pruner {
    summary: LogPruneSummary,
    capped_short: bool,
}

impl Pruner {
    fn error(&mut self, message: String) {
        if self.summary.errors.len() < MAX_PRUNE_ERRORS {
            self.summary.errors.push(message);
        }
    }

    fn removed(&mut self, bytes: u64) {
        self.summary.removed_files += 1;
        self.summary.removed_bytes = self.summary.removed_bytes.saturating_add(bytes);
    }

    /// Deletes one archive. A file another process holds open (Windows) or a
    /// permission refusal is this prune's error and nothing more.
    fn remove(&mut self, file: &Found) -> bool {
        match fs::remove_file(&file.path) {
            Ok(()) => {
                self.removed(file.bytes);
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => {
                self.error(format!("{}: {error}", file.name));
                false
            }
        }
    }

    /// A live file nothing has written for the whole retention window. Taken
    /// only while holding its generation lock, so a writer that is mid-line
    /// finishes first; writers reopen per write, so the next line recreates it.
    fn remove_stale_live(&mut self, file: &Found, now: u64, retention_secs: u64) {
        let Some(dir) = file.path.parent() else {
            return;
        };
        let lock_path = dir.join(format!("{}.log.lock", file.stem));
        let lock = match open_log_file(&lock_path, true) {
            Ok(lock) => lock,
            Err(error) => {
                self.error(format!("{}: lock: {error}", file.name));
                return;
            }
        };
        match lock.try_lock() {
            Ok(()) => {}
            // A writer holds it: the file is in use, so it is not stale.
            Err(fs::TryLockError::WouldBlock) => return,
            Err(error) => {
                self.error(format!("{}: lock: {error}", file.name));
                return;
            }
        }
        // Judged again under the lock: a writer may have appended since the
        // listing.
        let still_stale = fs::symlink_metadata(&file.path)
            .ok()
            .filter(fs::Metadata::is_file);
        if let Some(metadata) = still_stale {
            if now.saturating_sub(modified_secs(&metadata)) > retention_secs {
                match fs::remove_file(&file.path) {
                    Ok(()) => self.removed(metadata.len()),
                    Err(error) => self.error(format!("{}: {error}", file.name)),
                }
            }
        }
        if let Err(error) = lock.unlock() {
            self.error(format!("{}: unlock: {error}", file.name));
        }
    }
}

/// Applies `policy` to `dir` as of `now_secs`.
///
/// 1. Archives older than the retention window are deleted.
/// 2. A live file untouched for the window is deleted if its lock is free.
/// 3. While the directory's files exceed the size cap, the oldest archive goes.
///    Deleting one younger than the window sets `capped_short`, so a report can
///    say the record covers less than it promises.
pub fn prune_log_dir(dir: &Path, now_secs: u64, policy: &LogPolicy<'_>) -> PruneReport {
    let mut pruner = Pruner {
        summary: LogPruneSummary {
            at_utc: format_utc(now_secs),
            ..LogPruneSummary::default()
        },
        capped_short: false,
    };
    let listing = list(dir, policy.stems);
    if let Some(error) = listing.error {
        pruner.error(error);
    }
    let age = |file: &Found| now_secs.saturating_sub(file.modified);

    let mut kept: Vec<Found> = Vec::new();
    for file in listing.found {
        match file.kind {
            Kind::Archive if age(&file) > policy.retention_secs => {
                if !pruner.remove(&file) {
                    kept.push(file);
                }
            }
            Kind::Live if age(&file) > policy.retention_secs => {
                pruner.remove_stale_live(&file, now_secs, policy.retention_secs);
                // Whatever the outcome, its bytes are re-read below only if it
                // survived; a survivor still counts toward the cap.
                if fs::symlink_metadata(&file.path).is_ok() {
                    kept.push(file);
                }
            }
            _ => kept.push(file),
        }
    }

    let mut total: u64 = kept.iter().map(|file| file.bytes).sum();
    if total > policy.max_total_bytes {
        let mut archives: Vec<&Found> = kept
            .iter()
            .filter(|file| file.kind == Kind::Archive)
            .collect();
        archives
            .sort_by(|a, b| (a.modified, &a.name, &a.order).cmp(&(b.modified, &b.name, &b.order)));
        for file in archives {
            if total <= policy.max_total_bytes {
                break;
            }
            if pruner.remove(file) {
                total = total.saturating_sub(file.bytes);
                if age(file) <= policy.retention_secs {
                    pruner.capped_short = true;
                }
            }
        }
    }
    PruneReport {
        summary: pruner.summary,
        capped_short: pruner.capped_short,
    }
}

// ---- schedule -------------------------------------------------------------

static LAST_PRUNE: Mutex<Option<PruneReport>> = Mutex::new(None);

fn last_prune() -> Option<PruneReport> {
    LAST_PRUNE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// One pass over the active log directory and the legacy one. Returned rather
/// than only stored so a test can read it.
fn prune_pass(now_secs: u64) -> PruneReport {
    let mut merged = PruneReport {
        summary: LogPruneSummary {
            at_utc: format_utc(now_secs),
            ..LogPruneSummary::default()
        },
        capped_short: false,
    };
    let mut absorb = |report: PruneReport| {
        merged.summary.removed_files += report.summary.removed_files;
        merged.summary.removed_bytes = merged
            .summary
            .removed_bytes
            .saturating_add(report.summary.removed_bytes);
        let room = MAX_PRUNE_ERRORS.saturating_sub(merged.summary.errors.len());
        merged
            .summary
            .errors
            .extend(report.summary.errors.into_iter().take(room));
        merged.capped_short |= report.capped_short;
    };
    if let Some((dir, own_stem)) = super::sink_location() {
        let mut stems: Vec<&str> = CURRENT_STEMS.to_vec();
        if !stems.contains(&own_stem.as_str()) {
            stems.push(&own_stem);
        }
        absorb(prune_log_dir(&dir, now_secs, &LogPolicy::standard(&stems)));
    }
    // An explicit directory or Waylode profile override is a developer, test,
    // or portable-volume choice; the legacy host directory is not touched then.
    if !crate::path_layout::any_override_active()
        && crate::env_compat::var_os_compat(super::LOG_DIR_ENV, super::LEGACY_LOG_DIR_ENV).is_none()
    {
        if let Some(dir) = super::legacy_log_dir() {
            absorb(prune_log_dir(
                &dir,
                now_secs,
                &LogPolicy::standard(&LEGACY_STEMS),
            ));
        }
    }
    merged
}

/// Starts the retention prune: once now, then daily. Call it only from the app
/// and the daemon, the two processes that stay up long enough for a daily timer
/// to mean anything; the hook, the MCP server, the terminal host and the
/// 60-second headless tick must never delete from the directory they write to.
pub fn start_log_pruner() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let spawned = crate::supervisor::spawn_loop("log-prune", PRUNE_INTERVAL, || {
            let report = prune_pass(now_epoch_secs());
            if report.summary.removed_files > 0 || !report.summary.errors.is_empty() {
                log::info!(
                    target: "logging",
                    "log prune removed {} file(s), {} byte(s); {} error(s){}",
                    report.summary.removed_files,
                    report.summary.removed_bytes,
                    report.summary.errors.len(),
                    if report.capped_short { "; the size cap shortened the retained record" } else { "" },
                );
            }
            *LAST_PRUNE.lock().unwrap_or_else(PoisonError::into_inner) = Some(report);
        });
        if let Err(error) = spawned {
            log::warn!(target: "logging", "log retention prune did not start: {error}");
        }
    });
}

// ---- report ---------------------------------------------------------------

/// Any account-shaped home path, with or without the real home known: macOS
/// `/Users/<name>`, Linux `/home/<name>` and Windows `<drive>:\Users\<name>` in
/// every spelling a log can hold. Mirrors `GENERIC_HOME` in
/// `src/lib/diagnostics/logReport.ts`; both are tested against the same cases.
static GENERIC_HOME: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r#"(?i)(?:[A-Za-z]:[\\/]+Users[\\/]+|/Users/|/home/)[^\\/\s"'`:;,)\]}<>|]+"#)
        .expect("static home-path regex must compile")
});

/// Writes the home directory as `~` wherever it appears: the real home in every
/// separator style (case-insensitively for a Windows path, at a path boundary
/// only), then any account-shaped home path, known or not. A root-length home
/// is ignored, since it would replace every slash. Mirrors `scrubHomeDir` in
/// `src/lib/diagnostics/logReport.ts`.
pub(crate) fn scrub_home_dir(text: &str, home: &str) -> String {
    let home = home.trim().trim_end_matches(['/', '\\']);
    let mut scrubbed = text.to_string();
    if home.len() >= 2 {
        for re in home_patterns(home).iter() {
            scrubbed = re
                .replace_all(&scrubbed, |caps: &regex::Captures<'_>| {
                    if caps.get(1).is_some() {
                        caps[0].to_string()
                    } else {
                        "~".to_string()
                    }
                })
                .into_owned();
        }
    }
    GENERIC_HOME.replace_all(&scrubbed, "~").into_owned()
}

type HomePatterns = std::sync::Arc<Vec<regex::Regex>>;

/// The patterns for one home directory, compiled once and reused: the home does
/// not change while the process runs, and the crash path scrubs several fields.
fn home_patterns(home: &str) -> HomePatterns {
    static CACHE: Mutex<Option<(String, HomePatterns)>> = Mutex::new(None);
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((cached_for, patterns)) = cache.as_ref() {
        if cached_for == home {
            return patterns.clone();
        }
    }
    let windows = home.chars().nth(1) == Some(':') || home.contains('\\');
    let forward = home.replace('\\', "/");
    let back = home.replace('/', "\\");
    let doubled = back.replace('\\', "\\\\");
    let mut seen: Vec<&str> = Vec::new();
    let mut compiled = Vec::new();
    for variant in [home, forward.as_str(), back.as_str(), doubled.as_str()] {
        if seen.contains(&variant) {
            continue;
        }
        seen.push(variant);
        // No look-ahead in this engine: take the next character if it
        // continues a name, and leave such a match alone.
        let pattern = format!("{}([A-Za-z0-9_-])?", regex::escape(variant));
        if let Ok(re) = regex::RegexBuilder::new(&pattern)
            .case_insensitive(windows)
            .build()
        {
            compiled.push(re);
        }
    }
    let patterns = std::sync::Arc::new(compiled);
    *cache = Some((home.to_string(), patterns.clone()));
    patterns
}

/// How many diagnostics bundles the crash folder keeps, and for how long.
pub(crate) const CRASH_BUNDLES_KEPT: usize = 3;
pub(crate) const CRASH_BUNDLE_MAX_AGE_SECS: u64 = 14 * DAY_SECS;

/// Removes `diagnostics-*.zip` files from the crash folder: all but the newest
/// `keep`, and any older than `max_age_secs`. Only regular files with those
/// names are candidates (judged by `symlink_metadata`, so a link is not). Returns
/// what could not be removed.
pub(crate) fn prune_crash_bundles(
    dir: &Path,
    now_secs: u64,
    keep: usize,
    max_age_secs: u64,
) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut bundles: Vec<(u64, String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !(name.starts_with("diagnostics-") && name.ends_with(".zip")) {
                return None;
            }
            let metadata = fs::symlink_metadata(entry.path()).ok()?;
            metadata
                .is_file()
                .then(|| (modified_secs(&metadata), name, entry.path()))
        })
        .take(MAX_LISTED_FILES)
        .collect();
    // Newest first; the name breaks ties so the order is stable.
    bundles.sort_by(|a, b| (b.0, &b.1).cmp(&(a.0, &a.1)));
    let mut errors = Vec::new();
    for (index, (modified, name, path)) in bundles.into_iter().enumerate() {
        if index >= keep || now_secs.saturating_sub(modified) > max_age_secs {
            if let Err(error) = fs::remove_file(&path) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    errors.push(format!("{name}: {error}"));
                }
            }
        }
    }
    errors
}

pub(super) fn home_dir() -> String {
    #[cfg(windows)]
    let var = "USERPROFILE";
    #[cfg(not(windows))]
    let var = "HOME";
    std::env::var(var).unwrap_or_default()
}

/// `dir` with a leading home directory written as `~`, matched on whole path
/// components.
fn display_dir(dir: &Path, home: &str) -> String {
    if !home.is_empty() {
        if let Ok(rest) = dir.strip_prefix(home) {
            return if rest.as_os_str().is_empty() {
                "~".to_string()
            } else {
                format!("~/{}", rest.display())
            };
        }
    }
    dir.display().to_string()
}

pub fn log_files_report() -> LogFilesReport {
    let Some((dir, own_stem)) = super::sink_location() else {
        return LogFilesReport::unavailable(&format!(
            "no durable log for this binary; set {} to enable one",
            super::LOG_DIR_ENV
        ));
    };
    report_for(&dir, &own_stem, last_prune(), super::sink_degraded())
}

fn report_for(
    dir: &Path,
    own_stem: &str,
    last: Option<PruneReport>,
    sink_degraded: Option<String>,
) -> LogFilesReport {
    let mut stems: Vec<&str> = CURRENT_STEMS.to_vec();
    if !stems.contains(&own_stem) {
        stems.push(own_stem);
    }
    let listing = list(dir, &stems);
    let mut found = listing.found;
    found.sort_by(|a, b| (b.modified, &b.name).cmp(&(a.modified, &a.name)));
    let total_bytes = found.iter().map(|file| file.bytes).sum();
    let oldest_retained_utc = found.iter().map(|file| file.modified).min().map(format_utc);
    let mut degraded: Vec<String> = sink_degraded.into_iter().collect();
    degraded.extend(listing.error);
    if found.len() > MAX_LISTED_FILES {
        degraded.push(format!(
            "{} files in the log directory; the first {MAX_LISTED_FILES} are listed",
            found.len()
        ));
        found.truncate(MAX_LISTED_FILES);
    }
    let home = home_dir();
    LogFilesReport {
        dir: dir.display().to_string(),
        dir_display: display_dir(dir, &home),
        home_dir: home,
        retention_days: RETENTION_DAYS,
        max_total_bytes: MAX_TOTAL_BYTES,
        total_bytes,
        files: found
            .into_iter()
            .map(|file| LogFileInfo {
                name: file.name,
                path: file.path.display().to_string(),
                bytes: file.bytes,
                modified_utc: format_utc(file.modified),
                live: file.kind == Kind::Live,
            })
            .collect(),
        oldest_retained_utc,
        capped_short: last.as_ref().is_some_and(|report| report.capped_short),
        detailed: super::detailed_logging(),
        last_prune: last.map(|report| report.summary),
        degraded: (!degraded.is_empty()).then(|| degraded.join("; ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same cases as `scrubHomeDir`'s tests in `logReport.test.ts`.
    #[test]
    fn home_scrubbing_matches_the_frontends_cases() {
        let s = scrub_home_dir;
        assert_eq!(
            s(
                "open /Users/ann/Code/x failed; log /Users/ann/Library/a.log; again /Users/ann",
                "/Users/ann"
            ),
            "open ~/Code/x failed; log ~/Library/a.log; again ~"
        );
        assert_eq!(
            s("/data/annabel/x and /data/ann/x", "/data/ann"),
            "/data/annabel/x and ~/x"
        );
        assert_eq!(
            s("/Users/annabel/x and /Users/ann/x", "/Users/ann"),
            "~/x and ~/x"
        );
        assert_eq!(
            s("C:\\Users\\ann\\a and C:/Users/ann/b", "C:\\Users\\ann\\"),
            "~\\a and ~/b"
        );
        assert_eq!(s("/a/b", ""), "/a/b");
        assert_eq!(s("/a/b", "/"), "/a/b");
        assert_eq!(
            s("/srv/a.b+c/x /srv/aXb+c/x", "/srv/a.b+c"),
            "~/x /srv/aXb+c/x"
        );
        // A Windows home matches in any letter case; a Unix one does not.
        assert_eq!(s("c:\\users\\ANN\\x", "C:\\Users\\Ann"), "~\\x");
        assert_eq!(s("/data/ANN/x", "/data/ann"), "/data/ANN/x");
        // The doubled backslashes a debug-printed string holds.
        assert_eq!(
            s("path: \"C:\\\\Users\\\\Ann\\\\work\"", "C:\\Users\\Ann"),
            "path: \"~\\\\work\""
        );
        // Generic shapes, with the real home known or not.
        assert_eq!(
            s("/home/runner/work and /Users/bob/x", "/Users/ann"),
            "~/work and ~/x"
        );
        assert_eq!(s("D:/Users/Carol/x E:\\users\\dave", ""), "~/x ~");
        assert_eq!(
            s("/Users /homes/x /usr/local", ""),
            "/Users /homes/x /usr/local"
        );
    }
    use std::fs::File;
    use std::time::SystemTime;

    const NOW: u64 = 1_795_000_000; // 2026-11-18 or so; only differences matter.
    const DAY: u64 = DAY_SECS;

    fn put(dir: &Path, name: &str, bytes: usize, age_secs: u64) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, vec![b'x'; bytes]).unwrap();
        set_age(&path, age_secs);
        path
    }

    fn set_age(path: &Path, age_secs: u64) {
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(NOW - age_secs);
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    fn policy() -> LogPolicy<'static> {
        LogPolicy::standard(&CURRENT_STEMS)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn archive_names_round_trip_and_reject_lookalikes() {
        let stamp = archive_stamp(NOW);
        assert_eq!(stamp.len(), 18, "{stamp}");
        assert!(!stamp.contains(':'));
        let name = format!("waylode.{stamp}.log");
        assert_eq!(
            classify_for("waylode", &name),
            Some((Kind::Archive, (stamp.clone(), 0)))
        );
        assert_eq!(
            classify_for("waylode", &format!("{name}.12")),
            Some((Kind::Archive, (stamp.clone(), 12)))
        );
        assert_eq!(
            classify_for("waylode", "waylode.log.1"),
            Some((Kind::Archive, (String::new(), 0)))
        );
        assert_eq!(
            classify_for("waylode", "waylode.log"),
            Some((Kind::Live, (String::new(), 0)))
        );
        for foreign in [
            "waylode.log.lock",
            "waylode.log.2",
            "waylode-mcp.log",
            "waylode.2026-11-28T160324Z.log.",
            "waylode.2026-11-28T160324Z.log.x",
            "waylode.2026-11-28T160324Z.log.1234567",
            "waylode.2026-11-28T160324.log",
            "waylode.notes.log",
            "wayloded.2026-11-28T160324Z.log",
            "xwaylode.log",
        ] {
            assert_eq!(classify_for("waylode", foreign), None, "{foreign}");
        }
        // A stem that is a prefix of another does not claim its files.
        assert_eq!(
            classify_for("waylode", &format!("waylode-mcp.{stamp}.log")),
            None
        );
    }

    #[test]
    fn a_taken_archive_name_gets_a_counter_not_an_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let first = archive_path(dir.path(), "waylode", NOW).unwrap();
        fs::write(&first, "one").unwrap();
        let second = archive_path(dir.path(), "waylode", NOW).unwrap();
        assert_ne!(first, second);
        assert!(second.to_string_lossy().ends_with(".log.1"), "{second:?}");
        fs::write(&second, "two").unwrap();
        let third = archive_path(dir.path(), "waylode", NOW).unwrap();
        assert!(third.to_string_lossy().ends_with(".log.2"), "{third:?}");
        assert_eq!(fs::read_to_string(first).unwrap(), "one");
    }

    #[test]
    fn newest_archive_orders_by_stamp_then_counter_and_ignores_the_live_file() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "waylode.log",
            "waylode.log.1",
            "waylode.2026-11-26T010101Z.log",
            "waylode.2026-11-27T010101Z.log",
            "waylode.2026-11-27T010101Z.log.1",
            "waylode-mcp.2026-11-29T010101Z.log",
        ] {
            fs::write(dir.path().join(name), "x").unwrap();
        }
        assert_eq!(
            newest_archive(dir.path(), "waylode")
                .unwrap()
                .file_name()
                .unwrap(),
            "waylode.2026-11-27T010101Z.log.1"
        );
        assert_eq!(newest_archive(dir.path(), "wayloded"), None);
    }

    #[cfg(unix)]
    #[test]
    fn newest_archive_returns_a_link_in_the_newest_slot_rather_than_an_older_file() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("waylode.2026-11-27T010101Z.log"), "older").unwrap();
        let foreign = dir.path().join("foreign");
        fs::write(&foreign, "private sentinel").unwrap();
        symlink(&foreign, dir.path().join("waylode.2026-11-28T010101Z.log")).unwrap();
        assert_eq!(
            newest_archive(dir.path(), "waylode")
                .unwrap()
                .file_name()
                .unwrap(),
            "waylode.2026-11-28T010101Z.log",
            "the reader must be handed the link to refuse, not the older archive"
        );
    }

    #[test]
    fn prune_removes_old_archives_keeps_young_ones_and_leaves_foreign_names() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "waylode.2026-11-01T000000Z.log", 10, 8 * DAY);
        put(
            dir.path(),
            "wayloded.2026-11-01T000000Z.log.2",
            20,
            30 * DAY,
        );
        put(dir.path(), "waylode-mcp.log.1", 30, 9 * DAY);
        put(dir.path(), "waylode.2026-11-17T000000Z.log", 40, 6 * DAY);
        put(dir.path(), "notes.txt", 50, 90 * DAY);
        put(dir.path(), "waylode.notes.log", 60, 90 * DAY);
        put(dir.path(), "waylode.log.lock", 0, 90 * DAY);
        put(dir.path(), "waylode.log", 70, DAY);
        let report = prune_log_dir(dir.path(), NOW, &policy());
        assert_eq!(report.summary.removed_files, 3, "{report:?}");
        assert_eq!(report.summary.removed_bytes, 60);
        assert!(!report.capped_short);
        assert!(report.summary.errors.is_empty(), "{report:?}");
        assert_eq!(
            names(dir.path()),
            [
                "notes.txt",
                "waylode.2026-11-17T000000Z.log",
                "waylode.log",
                "waylode.log.lock",
                "waylode.notes.log"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn prune_never_follows_a_link_named_like_an_archive() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = put(outside.path(), "precious.txt", 100, 90 * DAY);
        let link = dir.path().join("waylode.2026-11-01T000000Z.log");
        symlink(&target, &link).unwrap();
        // A link named like the live file, too, with an old target.
        let live_link = dir.path().join("wayloded.log");
        symlink(&target, &live_link).unwrap();
        let report = prune_log_dir(dir.path(), NOW, &policy());
        assert_eq!(report.summary.removed_files, 0, "{report:?}");
        assert!(target.exists(), "the link's target must survive");
        assert!(
            fs::symlink_metadata(&link).is_ok(),
            "the link is left alone"
        );
        assert!(fs::symlink_metadata(&live_link).is_ok());
    }

    #[test]
    fn the_size_cap_removes_the_oldest_archives_first_and_says_when_it_cut_into_the_window() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "waylode.2026-11-14T000000Z.log", 100, 4 * DAY);
        put(dir.path(), "waylode.2026-11-15T000000Z.log", 100, 3 * DAY);
        put(dir.path(), "waylode.2026-11-16T000000Z.log", 100, 2 * DAY);
        put(dir.path(), "waylode.log", 100, 10);
        let mut tight = policy();
        tight.max_total_bytes = 250;
        let report = prune_log_dir(dir.path(), NOW, &tight);
        assert_eq!(report.summary.removed_files, 2, "{report:?}");
        assert!(
            report.capped_short,
            "removed files were younger than 7 days"
        );
        assert_eq!(
            names(dir.path()),
            ["waylode.2026-11-16T000000Z.log", "waylode.log"],
            "the oldest went first and the live file is never a cap victim"
        );

        // A file a day short of the window is still inside it.
        let old = tempfile::tempdir().unwrap();
        put(
            old.path(),
            "waylode.2026-10-01T000000Z.log",
            100,
            6 * DAY + 3_600 * 23,
        );
        put(old.path(), "waylode.2026-10-02T000000Z.log", 100, 6 * DAY);
        let report = prune_log_dir(old.path(), NOW, &tight_to(150));
        assert_eq!(report.summary.removed_files, 1);
        assert!(report.capped_short, "6 days old is still inside the window");
    }

    fn tight_to(max: u64) -> LogPolicy<'static> {
        let mut p = policy();
        p.max_total_bytes = max;
        p
    }

    #[test]
    fn a_stale_live_file_is_deleted_only_when_its_lock_is_free() {
        let dir = tempfile::tempdir().unwrap();
        let live = put(dir.path(), "waylode.log", 10, 8 * DAY);
        // A writer holds the generation lock: the file is in use.
        let sidecar = dir.path().join("waylode.log.lock");
        let held = open_log_file(&sidecar, true).unwrap();
        held.try_lock().unwrap();
        let report = prune_log_dir(dir.path(), NOW, &policy());
        assert_eq!(report.summary.removed_files, 0, "{report:?}");
        assert!(live.exists(), "a locked live file must survive");
        held.unlock().unwrap();
        drop(held);

        let report = prune_log_dir(dir.path(), NOW, &policy());
        assert_eq!(report.summary.removed_files, 1, "{report:?}");
        assert!(!live.exists());
        assert!(sidecar.exists(), "the lock sidecar is never deleted");
        assert!(dir.path().exists());

        // A young live file is not touched at all.
        let young = put(dir.path(), "wayloded.log", 10, DAY);
        prune_log_dir(dir.path(), NOW, &policy());
        assert!(young.exists());
    }

    #[test]
    fn a_missing_directory_is_an_empty_prune_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let report = prune_log_dir(&dir.path().join("absent"), NOW, &policy());
        assert_eq!(report.summary.removed_files, 0);
        assert!(report.summary.errors.is_empty());
    }

    #[test]
    fn a_file_that_cannot_be_removed_is_an_error_and_the_prune_continues() {
        // A directory named like an archive is not a regular file and is
        // skipped; an undeletable regular file is reported. Simulate the
        // second with a read-only parent on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let stuck = put(dir.path(), "waylode.2026-11-01T000000Z.log", 10, 8 * DAY);
            fs::create_dir(dir.path().join("waylode.2026-11-02T000000Z.log.1")).unwrap();
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).unwrap();
            let report = prune_log_dir(dir.path(), NOW, &policy());
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
            if !stuck.exists() {
                return; // running with privileges that ignore directory modes
            }
            assert_eq!(report.summary.removed_files, 0);
            assert_eq!(report.summary.errors.len(), 1, "{report:?}");
            assert!(report.summary.errors[0].contains("waylode.2026-11-01T000000Z.log"));
        }
    }

    #[test]
    fn the_legacy_stems_are_pruned_by_the_same_rules_and_the_directory_stays() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "gitpulse-hook.log.1", 10, 9 * DAY);
        put(dir.path(), "gitpulse.2026-11-01T000000Z.log", 10, 9 * DAY);
        put(dir.path(), "gitpulse.log", 10, 9 * DAY);
        put(dir.path(), "waylode.log.1", 10, 9 * DAY);
        let report = prune_log_dir(dir.path(), NOW, &LogPolicy::standard(&LEGACY_STEMS));
        assert_eq!(report.summary.removed_files, 3, "{report:?}");
        assert_eq!(names(dir.path()), ["gitpulse.log.lock", "waylode.log.1"]);
    }

    #[test]
    fn the_report_lists_newest_first_and_states_what_it_cannot_say() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "waylode.2026-11-14T000000Z.log", 100, 4 * DAY);
        put(dir.path(), "waylode.log", 50, 10);
        put(dir.path(), "waylode.log.lock", 0, 10);
        put(dir.path(), "other.log", 5, 10);
        let report = report_for(dir.path(), "waylode", None, Some("lines dropped".into()));
        assert_eq!(
            report
                .files
                .iter()
                .map(|f| f.name.as_str())
                .collect::<Vec<_>>(),
            ["waylode.log", "waylode.2026-11-14T000000Z.log"]
        );
        assert!(report.files[0].live && !report.files[1].live);
        assert_eq!(report.total_bytes, 150);
        assert_eq!(report.retention_days, 7);
        assert_eq!(report.max_total_bytes, MAX_TOTAL_BYTES);
        assert!(report.oldest_retained_utc.is_some());
        assert_eq!(report.degraded.as_deref(), Some("lines dropped"));
        assert!(!report.capped_short && report.last_prune.is_none());

        let missing = report_for(&dir.path().join("absent"), "waylode", None, None);
        assert!(missing.files.is_empty() && missing.degraded.is_none());
        let none = LogFilesReport::unavailable("no log");
        assert_eq!(none.dir, "");
        assert_eq!(none.degraded.as_deref(), Some("no log"));
    }

    #[test]
    fn the_home_directory_is_written_as_a_tilde_on_whole_components_only() {
        assert_eq!(
            display_dir(Path::new("/Users/me/Library/Logs/Waylode"), "/Users/me"),
            "~/Library/Logs/Waylode"
        );
        assert_eq!(display_dir(Path::new("/Users/me"), "/Users/me"), "~");
        assert_eq!(
            display_dir(Path::new("/Users/mellow/logs"), "/Users/me"),
            "/Users/mellow/logs"
        );
        assert_eq!(display_dir(Path::new("/var/log"), ""), "/var/log");
    }

    fn bundle(dir: &Path, name: &str, age_secs: u64, now: u64) {
        let path = dir.join(name);
        fs::write(&path, b"zip").unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(
            std::time::UNIX_EPOCH + Duration::from_secs(now.saturating_sub(age_secs)),
        )
        .unwrap();
    }

    #[test]
    fn crash_bundles_keep_the_newest_three_and_nothing_older_than_two_weeks() {
        let dir = tempfile::tempdir().unwrap();
        let now = 100 * DAY_SECS;
        for (name, age) in [
            ("diagnostics-a.zip", 60),
            ("diagnostics-b.zip", 120),
            ("diagnostics-c.zip", 180),
            ("diagnostics-d.zip", 240),
            ("diagnostics-e.zip", 15 * DAY_SECS),
        ] {
            bundle(dir.path(), name, age, now);
        }
        // Not bundles: another file, and a link named like one.
        fs::write(dir.path().join("pending.json"), b"{}").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("pending.json", dir.path().join("diagnostics-link.zip"))
            .unwrap();
        let errors = prune_crash_bundles(
            dir.path(),
            now,
            CRASH_BUNDLES_KEPT,
            CRASH_BUNDLE_MAX_AGE_SECS,
        );
        assert!(errors.is_empty(), "{errors:?}");
        let mut left: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        // The symlinked bundle is only made where symlinks need no privilege.
        let expected: &[&str] = if cfg!(unix) {
            &[
                "diagnostics-a.zip",
                "diagnostics-b.zip",
                "diagnostics-c.zip",
                "diagnostics-link.zip",
                "pending.json",
            ]
        } else {
            &[
                "diagnostics-a.zip",
                "diagnostics-b.zip",
                "diagnostics-c.zip",
                "pending.json",
            ]
        };
        assert_eq!(left, expected);
    }

    #[test]
    fn an_old_bundle_goes_even_when_fewer_than_three_exist() {
        let dir = tempfile::tempdir().unwrap();
        let now = 100 * DAY_SECS;
        bundle(dir.path(), "diagnostics-new.zip", 60, now);
        bundle(dir.path(), "diagnostics-old.zip", 20 * DAY_SECS, now);
        prune_crash_bundles(
            dir.path(),
            now,
            CRASH_BUNDLES_KEPT,
            CRASH_BUNDLE_MAX_AGE_SECS,
        );
        assert!(dir.path().join("diagnostics-new.zip").exists());
        assert!(!dir.path().join("diagnostics-old.zip").exists());
        assert!(prune_crash_bundles(Path::new("/nonexistent/crash"), now, 3, 1).is_empty());
    }

    #[test]
    fn the_home_patterns_are_compiled_once_per_home_and_switch_when_it_changes() {
        for _ in 0..3 {
            assert_eq!(scrub_home_dir("/data/ann/x", "/data/ann"), "~/x");
        }
        assert_eq!(
            scrub_home_dir("/data/bob/x /data/ann/x", "/data/bob"),
            "~/x /data/ann/x"
        );
        assert!(std::sync::Arc::ptr_eq(
            &home_patterns("/data/bob"),
            &home_patterns("/data/bob")
        ));
    }
}
