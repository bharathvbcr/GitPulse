// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Canonical held-out JSONL caller-record store
//! (`DevCouncil/protocols/lappi/caller-record.schema.json`).
//!
//! The store byte cap (`MAX_STORE_BYTES`) counts every regular file directly in
//! the store directory, not only the `.jsonl` day files, matching Go's
//! `dirBytes` and `caller-record.schema.json`.

use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use serde::Serialize;

pub const RECORD: &str = "lappi.caller_record";
pub const RECORD_VERSION: u64 = 1;
pub const ADMISSION_NOT_ADMITTED: &str = "not_admitted";
pub const STORE_RELATIVE_TO_HOME: &str = "Library/Application Support/Lappi/heldout/caller-records";
pub const HELD_OUT_MARKERS: [&str; 3] = ["heldout", "held_out", "held-out"];
pub const STORE_FILE_EXTENSION: &str = ".jsonl";
pub const MAX_RECORD_BYTES: usize = 64 * 1024;
pub const MAX_DAY_FILE_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_STORE_BYTES: u64 = 256 * 1024 * 1024;
#[cfg(unix)]
const MAX_STORE_FILES: usize = 4096;
pub const COLLECT_ENV: &str = "LAPPI_COLLECT";

/// Why a store stopped recording, as [`Appended::Dropped`] and
/// [`StoreStatus::stopped`] spell it.
pub const STOPPED_STORE_OVER_CAP: &str = "store_over_cap";
pub const STOPPED_TOO_MANY_FILES: &str = "store_too_many_files";
pub const STOPPED_DAY_FILE_OVER_CAP: &str = "day_file_over_cap";
/// The day file is a link, a pipe, a folder, or has a second name.
pub const STOPPED_NOT_A_PLAIN_FILE: &str = "day_file_not_a_plain_file";
pub const STOPPED_NOT_OUR_FILE: &str = "day_file_not_ours";
pub const STOPPED_SHORT_WRITE: &str = "short_write";

/// Whether `LAPPI_COLLECT=0` forces recording off.
pub fn collect_forced_off() -> bool {
    std::env::var_os(COLLECT_ENV).is_some_and(|value| value == "0")
}

/// Draws 32 lowercase hex characters from `/dev/urandom`.
#[cfg(unix)]
pub fn new_record_id() -> io::Result<String> {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(not(unix))]
pub fn new_record_id() -> io::Result<String> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "caller records draw their ids from /dev/urandom, which this platform does not have",
    ))
}

/// Result of one append attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appended {
    Written,
    ForcedOff,
    Dropped(&'static str),
}

/// Process-lifetime status snapshot of a [`Store`].
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct StoreStatus {
    pub dir: String,
    pub written: u64,
    pub dropped: u64,
    pub stopped: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Default)]
struct StoreState {
    written: u64,
    dropped: u64,
    stopped: Option<&'static str>,
    #[cfg_attr(not(unix), allow(dead_code))]
    store_bytes: Option<u64>,
    last_error: Option<String>,
    failure_logged: bool,
}

/// One app's held-out JSONL caller-record directory and its byte caps.
pub struct Store {
    dir: PathBuf,
    state: Mutex<StoreState>,
}

impl Store {
    /// Opens a store at `dir`, refusing any path without a held-out segment and
    /// any path with a `..` in it, which could leave that segment again.
    pub fn new(dir: PathBuf) -> Result<Self, String> {
        if dir
            .components()
            .any(|component| component == Component::ParentDir)
        {
            return Err(format!("{} has a `..` in it", dir.display()));
        }
        let held = dir.components().any(|component| match component {
            Component::Normal(segment) => segment.to_str().is_some_and(|segment| {
                HELD_OUT_MARKERS
                    .iter()
                    .any(|marker| segment.eq_ignore_ascii_case(marker))
            }),
            _ => false,
        });
        if !held {
            return Err(format!(
                "{} is not under a held-out path segment ({HELD_OUT_MARKERS:?})",
                dir.display()
            ));
        }
        Ok(Self {
            dir,
            state: Mutex::new(StoreState::default()),
        })
    }

    /// `$HOME/` + [`STORE_RELATIVE_TO_HOME`] + `/<app>`, or `None` when `$HOME`
    /// is unset or empty.
    pub fn default_dir_for_app(app: &str) -> Option<PathBuf> {
        let home = std::env::var_os("HOME")?;
        if home.is_empty() {
            return None;
        }
        Some(PathBuf::from(home).join(STORE_RELATIVE_TO_HOME).join(app))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn status(&self) -> StoreStatus {
        let state = self.lock();
        StoreStatus {
            dir: self.dir.display().to_string(),
            written: state.written,
            dropped: state.dropped,
            stopped: state.stopped.map(str::to_string),
            last_error: state.last_error.clone(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StoreState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Appends one complete JSON line (without trailing newline) to
    /// `<dir>/<day>.jsonl` with `0700` dir, `0600` file, `O_APPEND`, and
    /// `fsync`.
    pub fn append(&self, day: &str, line: &[u8]) -> io::Result<Appended> {
        if collect_forced_off() {
            return Ok(Appended::ForcedOff);
        }
        let mut state = self.lock();
        if state.stopped.is_some() {
            state.dropped += 1;
            return Ok(Appended::Dropped("stopped"));
        }
        if line.len() > MAX_RECORD_BYTES || line.contains(&b'\n') {
            state.dropped += 1;
            return Ok(Appended::Dropped("line_over_cap"));
        }
        if !is_day(day) {
            state.dropped += 1;
            return Ok(Appended::Dropped("bad_day"));
        }
        match self.append_locked(&mut state, day, line) {
            Ok(appended) => {
                if let Appended::Dropped(_) = appended {
                    state.dropped += 1;
                } else {
                    state.written += 1;
                }
                Ok(appended)
            }
            Err(error) => {
                state.dropped += 1;
                state.last_error = Some(error.to_string());
                Err(error)
            }
        }
    }

    /// Returns `true` on the first call for this store so callers log once.
    pub fn first_failure(&self) -> bool {
        let mut state = self.lock();
        !std::mem::replace(&mut state.failure_logged, true)
    }

    #[cfg(unix)]
    fn append_locked(
        &self,
        state: &mut StoreState,
        day: &str,
        line: &[u8],
    ) -> io::Result<Appended> {
        use std::fs::{DirBuilder, OpenOptions, Permissions};
        use std::io::Write;
        use std::os::unix::fs::{
            DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt,
        };

        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)?;
        let framed_len = line.len() as u64 + 1;
        let store_bytes = match state.store_bytes {
            Some(bytes) => bytes,
            None => {
                let Some(bytes) = scan_entries(&self.dir)? else {
                    return Ok(stop(state, STOPPED_TOO_MANY_FILES));
                };
                state.store_bytes = Some(bytes);
                bytes
            }
        };
        if store_bytes.saturating_add(framed_len) > MAX_STORE_BYTES {
            return Ok(stop(state, STOPPED_STORE_OVER_CAP));
        }
        let path = self.dir.join(format!("{day}{STORE_FILE_EXTENSION}"));
        // Never through a link, and never waiting on a pipe: what is appended
        // to and given mode 0600 must be the day file itself.
        let opened = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path);
        let mut file = match opened {
            Ok(file) => file,
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(libc::ELOOP | libc::ENXIO | libc::EISDIR)
                ) =>
            {
                return Ok(stop(state, STOPPED_NOT_A_PLAIN_FILE));
            }
            Err(error) => return Err(error),
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Ok(stop(state, STOPPED_NOT_A_PLAIN_FILE));
        }
        // The system lets only a file's owner set its mode, so this also tells
        // another user's file from ours.
        if let Err(error) = file.set_permissions(Permissions::from_mode(0o600)) {
            if error.kind() == io::ErrorKind::PermissionDenied {
                return Ok(stop(state, STOPPED_NOT_OUR_FILE));
            }
            return Err(error);
        }
        // An earlier short write can have left half a line; ours starts on its own.
        let unfinished = match metadata.len() {
            0 => false,
            len => {
                let mut last = [0u8; 1];
                file.read_exact_at(&mut last, len - 1)?;
                last[0] != b'\n'
            }
        };
        let framed_len = framed_len + u64::from(unfinished);
        if metadata.len().saturating_add(framed_len) > MAX_DAY_FILE_BYTES {
            return Ok(stop(state, STOPPED_DAY_FILE_OVER_CAP));
        }
        let mut framed = Vec::with_capacity(line.len() + 2);
        if unfinished {
            framed.push(b'\n');
        }
        framed.extend_from_slice(line);
        framed.push(b'\n');
        let wrote = file.write(&framed)?;
        if wrote != framed.len() {
            state.stopped = Some(STOPPED_SHORT_WRITE);
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                format!(
                    "{} took {wrote} of {} bytes; recording stopped",
                    path.display(),
                    framed.len()
                ),
            ));
        }
        file.sync_all()?;
        state.store_bytes = Some(store_bytes.saturating_add(framed_len));
        Ok(Appended::Written)
    }

    #[cfg(not(unix))]
    fn append_locked(
        &self,
        _state: &mut StoreState,
        _day: &str,
        _line: &[u8],
    ) -> io::Result<Appended> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "caller records need Unix file modes, which this platform does not offer",
        ))
    }
}

/// Stops the store for the rest of the process and says why.
#[cfg(unix)]
fn stop(state: &mut StoreState, reason: &'static str) -> Appended {
    state.stopped = Some(reason);
    Appended::Dropped(reason)
}

/// Validates `YYYY-MM-DD` (ASCII digits and dashes only).
pub fn is_day(day: &str) -> bool {
    let bytes = day.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, byte)| match i {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

/// Sums the bytes of every regular file directly in `dir`, whatever its name.
/// Subdirectories and symlinks are not followed. More than [`MAX_STORE_FILES`]
/// entries is treated as over the cap.
#[cfg(unix)]
pub fn scan_store(dir: &Path) -> io::Result<u64> {
    Ok(scan_entries(dir)?.unwrap_or(u64::MAX))
}

/// [`scan_store`], with `None` for a folder of more than [`MAX_STORE_FILES`]
/// entries, which is not walked to the end.
#[cfg(unix)]
fn scan_entries(dir: &Path) -> io::Result<Option<u64>> {
    let mut total = 0u64;
    for (seen, entry) in std::fs::read_dir(dir)?.enumerate() {
        if seen >= MAX_STORE_FILES {
            return Ok(None);
        }
        let entry = entry?;
        if entry.file_type()?.is_file() {
            total = total.saturating_add(entry.metadata()?.len());
        }
    }
    Ok(Some(total))
}
