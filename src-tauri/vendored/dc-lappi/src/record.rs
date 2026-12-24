// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Canonical held-out JSONL caller-record store
//! (`DevCouncil/protocols/lappi/caller-record.schema.json`).
//!
//! Store byte caps (`MAX_STORE_BYTES`) count only regular `.jsonl` day files,
//! matching Go's `dirBytes` and `caller-record.schema.json`.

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
    /// Opens a store at `dir`, refusing any path without a held-out segment.
    pub fn new(dir: PathBuf) -> Result<Self, String> {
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
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)?;
        let framed_len = line.len() as u64 + 1;
        let store_bytes = match state.store_bytes {
            Some(bytes) => bytes,
            None => {
                let bytes = scan_store(&self.dir)?;
                state.store_bytes = Some(bytes);
                bytes
            }
        };
        if store_bytes.saturating_add(framed_len) > MAX_STORE_BYTES {
            state.stopped = Some("store_over_cap");
            return Ok(Appended::Dropped("store_over_cap"));
        }
        let path = self.dir.join(format!("{day}{STORE_FILE_EXTENSION}"));
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(&path)?;
        let metadata = file.metadata()?;
        if metadata.permissions().mode() & 0o777 != 0o600 {
            file.set_permissions(Permissions::from_mode(0o600))?;
        }
        if metadata.len().saturating_add(framed_len) > MAX_DAY_FILE_BYTES {
            state.stopped = Some("day_file_over_cap");
            return Ok(Appended::Dropped("day_file_over_cap"));
        }
        let mut framed = Vec::with_capacity(line.len() + 1);
        framed.extend_from_slice(line);
        framed.push(b'\n');
        let wrote = file.write(&framed)?;
        if wrote != framed.len() {
            state.stopped = Some("short_write");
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

/// Validates `YYYY-MM-DD` (ASCII digits and dashes only).
pub fn is_day(day: &str) -> bool {
    let bytes = day.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, byte)| match i {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

/// Sums regular `.jsonl` file bytes in `dir`, ignoring non-`.jsonl` files.
/// More than [`MAX_STORE_FILES`] entries is treated as over the cap.
#[cfg(unix)]
pub fn scan_store(dir: &Path) -> io::Result<u64> {
    let mut total = 0u64;
    for (seen, entry) in std::fs::read_dir(dir)?.enumerate() {
        if seen >= MAX_STORE_FILES {
            return Ok(u64::MAX);
        }
        let entry = entry?;
        let file_type = entry.file_type()?;
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "jsonl") {
            total = total.saturating_add(entry.metadata()?.len());
        }
    }
    Ok(total)
}
