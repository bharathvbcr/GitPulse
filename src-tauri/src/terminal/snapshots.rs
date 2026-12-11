//! Per-session persisted xterm.js visual scrollback snapshots.
//!
//! Snapshots contain raw terminal text and ANSI escape sequences, so they
//! follow the same at-rest security posture as `host::transcripts` and
//! `host::receipts` (`docs/TERMINAL_HOST.md`):
//!
//! * `0700` parent directory, refused if any component is a symlink;
//! * `0600` regular files, opened with `O_NOFOLLOW`, verified owned by the
//!   current user on Unix, named only by a validated session id;
//! * atomic writes via a uniquely named `0600` temp file in the same
//!   directory followed by `rename`;
//! * bounded per-entry payload (`MAX_SNAPSHOT_DATA_BYTES`), bounded total
//!   directory size (`MAX_TOTAL_SNAPSHOT_BYTES`), and age eviction
//!   (`MAX_SNAPSHOT_AGE`), plus immediate deletion on session exit.

use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Current on-disk snapshot schema version.
pub const SNAPSHOT_SCHEMA_VERSION: u32 = 1;

/// Maximum UTF-8 byte length of the serialized ANSI `data` field (matches
/// frontend `MAX_SCROLLBACK_SNAPSHOT_BYTES`).
pub const MAX_SNAPSHOT_DATA_BYTES: usize = 256 * 1024;

/// Maximum on-disk JSON file size accepted when reading a snapshot (accounts
/// for JSON escaping of ANSI escape characters + metadata envelope).
pub const MAX_SNAPSHOT_FILE_BYTES: u64 = 512 * 1024;

/// Default total disk budget across all persisted snapshot files.
pub const MAX_TOTAL_SNAPSHOT_BYTES: u64 = 16 * 1024 * 1024;

/// Default maximum age for a persisted snapshot before it is pruned.
pub const MAX_SNAPSHOT_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Maximum directory entries scanned in one eviction/prune pass.
const MAX_SCANNED_ENTRIES: usize = 1024;

/// Stale temporary files older than this are swept during maintenance.
const STALE_TEMP_AGE: Duration = Duration::from_secs(60);

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// A persisted xterm.js visual scrollback snapshot paired with the host's
/// monotonic `Ring::written` byte offset and terminal dimensions at capture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistedTerminalSnapshot {
    pub version: u32,
    pub session_id: String,
    pub data: String,
    pub written_offset: u64,
    pub rows: u16,
    pub cols: u16,
    pub saved_at_ms: u64,
}

/// Bounds controlling total disk usage and snapshot lifetime.
#[derive(Debug, Clone, Copy)]
pub struct SnapshotLimits {
    pub max_total_bytes: u64,
    pub max_age: Duration,
}

impl Default for SnapshotLimits {
    fn default() -> Self {
        Self {
            max_total_bytes: MAX_TOTAL_SNAPSHOT_BYTES,
            max_age: MAX_SNAPSHOT_AGE,
        }
    }
}

/// Disk-backed store for per-session xterm.js scrollback snapshots.
#[derive(Debug, Clone)]
pub struct SnapshotStore {
    dir: PathBuf,
    limits: SnapshotLimits,
}

impl SnapshotStore {
    /// Opens a store rooted at `dir` with default limits.
    pub fn new(dir: PathBuf) -> Self {
        Self::with_limits(dir, SnapshotLimits::default())
    }

    /// Opens a store rooted at `dir` with explicit limits (used in tests).
    pub fn with_limits(dir: PathBuf, limits: SnapshotLimits) -> Self {
        Self { dir, limits }
    }

    /// Default snapshot directory inside Waylode's config directory
    /// (`<config>/pty-host/snapshots`).
    pub fn default_dir() -> Option<PathBuf> {
        crate::tool_config::default_config_dir().map(|dir| dir.join("pty-host").join("snapshots"))
    }

    /// Opens the default app snapshot store, if the config directory is known.
    pub fn for_app() -> Option<Self> {
        Self::default_dir().map(Self::new)
    }

    fn session_path(&self, session_id: &str) -> Result<PathBuf, String> {
        if !crate::terminal::is_session_id(session_id) {
            return Err(format!("{session_id:?} is not a valid terminal session id"));
        }
        Ok(self.dir.join(format!("{session_id}.json")))
    }

    fn ensure_dir(&self) -> Result<(), String> {
        #[cfg(unix)]
        {
            crate::local_socket::private_dir(&self.dir)
        }
        #[cfg(not(unix))]
        {
            fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))
        }
    }

    fn verify_dir_safe(&self) -> Result<(), String> {
        #[cfg(unix)]
        {
            crate::storage::hygiene::tree::no_symlinks(&self.dir)?;
        }
        Ok(())
    }

    /// Atomically persists a snapshot for `session_id` with `0600` permissions
    /// inside a `0700` symlink-free directory, then enforces disk and age bounds.
    pub fn save(
        &self,
        session_id: &str,
        data: String,
        written_offset: u64,
        rows: u16,
        cols: u16,
    ) -> Result<(), String> {
        if data.is_empty() {
            return Err("snapshot data must not be empty".into());
        }
        if data.len() > MAX_SNAPSHOT_DATA_BYTES {
            return Err(format!(
                "snapshot data of {} bytes exceeds limit of {} bytes",
                data.len(),
                MAX_SNAPSHOT_DATA_BYTES
            ));
        }
        if rows == 0 || cols == 0 {
            return Err("snapshot dimensions must be non-zero".into());
        }
        self.ensure_dir()?;
        let final_path = self.session_path(session_id)?;

        // Refuse to overwrite a symlink planted at the target path.
        if let Ok(meta) = fs::symlink_metadata(&final_path) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to write snapshot over symlink: {}",
                    final_path.display()
                ));
            }
        }

        let saved_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let snapshot = PersistedTerminalSnapshot {
            version: SNAPSHOT_SCHEMA_VERSION,
            session_id: session_id.to_owned(),
            data,
            written_offset,
            rows,
            cols,
            saved_at_ms,
        };
        let encoded = serde_json::to_vec(&snapshot).map_err(|e| e.to_string())?;
        if (encoded.len() as u64) > MAX_SNAPSHOT_FILE_BYTES {
            return Err(format!(
                "encoded snapshot of {} bytes exceeds limit of {} bytes",
                encoded.len(),
                MAX_SNAPSHOT_FILE_BYTES
            ));
        }

        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = self.dir.join(format!(
            "{session_id}.json.tmp.{}.{seq}",
            std::process::id()
        ));
        let write_result = (|| -> Result<(), String> {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            }
            let mut file = options
                .open(&tmp_path)
                .map_err(|e| format!("{}: {e}", tmp_path.display()))?;
            file.write_all(&encoded)
                .and_then(|()| file.flush())
                .and_then(|()| file.sync_all())
                .map_err(|e| format!("{}: {e}", tmp_path.display()))?;
            drop(file);

            self.verify_dir_safe()?;
            fs::rename(&tmp_path, &final_path).map_err(|e| {
                format!(
                    "could not rename {} to {}: {e}",
                    tmp_path.display(),
                    final_path.display()
                )
            })
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
            return write_result;
        }

        self.enforce_bounds(Some(session_id));
        Ok(())
    }

    /// Loads a persisted snapshot for `session_id`, returning `Ok(None)` if
    /// missing, expired, or corrupt. Refuses symlinks and foreign-owned files.
    pub fn load(&self, session_id: &str) -> Result<Option<PersistedTerminalSnapshot>, String> {
        let path = self.session_path(session_id)?;
        if !self.dir.exists() {
            return Ok(None);
        }
        self.verify_dir_safe()?;

        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = match options.open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };

        let meta = file
            .metadata()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if !meta.is_file() {
            return Err(format!("{} is not a regular file", path.display()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let euid = unsafe { libc::geteuid() };
            if meta.uid() != euid {
                return Err(format!(
                    "{} is not owned by the current user",
                    path.display()
                ));
            }
        }
        if meta.len() > MAX_SNAPSHOT_FILE_BYTES {
            let _ = fs::remove_file(&path);
            return Ok(None);
        }
        if is_expired(meta.modified().ok(), self.limits.max_age) {
            let _ = fs::remove_file(&path);
            return Ok(None);
        }

        let mut buf = Vec::with_capacity(meta.len() as usize);
        Read::by_ref(&mut file)
            .take(MAX_SNAPSHOT_FILE_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if (buf.len() as u64) > MAX_SNAPSHOT_FILE_BYTES {
            let _ = fs::remove_file(&path);
            return Ok(None);
        }

        let snapshot: PersistedTerminalSnapshot = match serde_json::from_slice(&buf) {
            Ok(parsed) => parsed,
            Err(error) => {
                log::warn!(target: "terminal", "discarding corrupt terminal snapshot: {error}");
                let _ = fs::remove_file(&path);
                return Ok(None);
            }
        };
        if snapshot.version != SNAPSHOT_SCHEMA_VERSION
            || snapshot.session_id != session_id
            || snapshot.rows == 0
            || snapshot.cols == 0
            || snapshot.data.is_empty()
            || snapshot.data.len() > MAX_SNAPSHOT_DATA_BYTES
        {
            let _ = fs::remove_file(&path);
            return Ok(None);
        }

        Ok(Some(snapshot))
    }

    /// Deletes the persisted snapshot for `session_id`, if present.
    pub fn delete(&self, session_id: &str) -> Result<(), String> {
        let path = self.session_path(session_id)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    }

    /// Removes expired snapshots and stale temp files, and enforces the total
    /// disk budget.
    pub fn prune_expired(&self) {
        if !self.dir.exists() || self.verify_dir_safe().is_err() {
            return;
        }
        self.enforce_bounds(None);
    }

    fn enforce_bounds(&self, keep_session: Option<&str>) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let keep_file = keep_session.map(|id| format!("{id}.json"));
        let mut live: Vec<(PathBuf, SystemTime, u64, bool)> = Vec::new();
        let mut total_bytes: u64 = 0;

        for entry in entries.take(MAX_SCANNED_ENTRIES).flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.file_type().is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let modified = meta.modified().unwrap_or(UNIX_EPOCH);
            if name_str.contains(".json.tmp.") {
                if is_expired(Some(modified), STALE_TEMP_AGE) {
                    let _ = fs::remove_file(&path);
                }
                continue;
            }
            if !name_str.ends_with(".json") {
                continue;
            }
            let is_kept = keep_file.as_deref() == Some(name_str);
            if !is_kept && is_expired(Some(modified), self.limits.max_age) {
                let _ = fs::remove_file(&path);
                continue;
            }
            let size = meta.len();
            total_bytes = total_bytes.saturating_add(size);
            live.push((path, modified, size, is_kept));
        }

        if total_bytes <= self.limits.max_total_bytes {
            return;
        }
        // Evict oldest-modified snapshots first, never evicting `keep_session`.
        live.sort_by_key(|(_, modified, _, _)| *modified);
        for (path, _, size, is_kept) in live {
            if total_bytes <= self.limits.max_total_bytes {
                break;
            }
            if is_kept {
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                total_bytes = total_bytes.saturating_sub(size);
            }
        }
    }

    /// Directory path of this store (for diagnostics/tests).
    #[cfg(test)]
    pub(crate) fn dir(&self) -> &std::path::Path {
        &self.dir
    }
}

fn is_expired(modified: Option<SystemTime>, max_age: Duration) -> bool {
    let Some(modified) = modified else {
        return false;
    };
    SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age > max_age)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_load_and_delete_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(dir.path().join("snapshots"));
        let ansi = "\x1b[32mhello\x1b[0m\r\nworld\r\n".to_string();

        store.save("term-1-a", ansi.clone(), 4096, 30, 120).unwrap();
        let loaded = store.load("term-1-a").unwrap().expect("snapshot present");
        assert_eq!(loaded.version, SNAPSHOT_SCHEMA_VERSION);
        assert_eq!(loaded.session_id, "term-1-a");
        assert_eq!(loaded.data, ansi);
        assert_eq!(loaded.written_offset, 4096);
        assert_eq!(loaded.rows, 30);
        assert_eq!(loaded.cols, 120);

        // Atomic overwrite updates cleanly.
        store
            .save("term-1-a", "updated".into(), 8192, 40, 100)
            .unwrap();
        let loaded2 = store.load("term-1-a").unwrap().unwrap();
        assert_eq!(loaded2.data, "updated");
        assert_eq!(loaded2.written_offset, 8192);
        assert_eq!((loaded2.rows, loaded2.cols), (40, 100));

        // Deletion removes the file.
        store.delete("term-1-a").unwrap();
        assert_eq!(store.load("term-1-a").unwrap(), None);
        // Deleting a missing snapshot is a no-op.
        store.delete("term-1-a").unwrap();
    }

    #[test]
    fn rejects_invalid_session_ids_and_oversized_payloads() {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(dir.path().join("snapshots"));

        for bad in ["", "../escape", "a/b", "term with space", ".hidden"] {
            assert!(
                store.save(bad, "ok".into(), 1, 24, 80).is_err(),
                "save should reject {bad:?}"
            );
            assert!(store.load(bad).is_err(), "load should reject {bad:?}");
            assert!(store.delete(bad).is_err(), "delete should reject {bad:?}");
        }

        let too_big = "x".repeat(MAX_SNAPSHOT_DATA_BYTES + 1);
        assert!(store.save("term-1-a", too_big, 10, 24, 80).is_err());
        assert!(store.save("term-1-a", "".into(), 10, 24, 80).is_err());
        assert!(store.save("term-1-a", "ok".into(), 10, 0, 80).is_err());
        assert!(store.save("term-1-a", "ok".into(), 10, 24, 0).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn enforces_0700_dir_0600_files_and_refuses_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let dir = tempfile::tempdir().unwrap();
        let snap_dir = dir.path().join("snapshots");
        let store = SnapshotStore::new(snap_dir.clone());
        store
            .save("term-1-a", "secret".into(), 100, 24, 80)
            .unwrap();

        let dir_mode = fs::metadata(&snap_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "directory must be 0700");

        let file_path = snap_dir.join("term-1-a.json");
        let file_mode = fs::metadata(&file_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600, "snapshot file must be 0600");

        // Plant a symlink at target file path: both load and save must refuse it.
        let decoy = dir.path().join("decoy.txt");
        fs::write(&decoy, b"do not touch").unwrap();
        let link_path = snap_dir.join("term-2-b.json");
        symlink(&decoy, &link_path).unwrap();
        assert!(store.load("term-2-b").is_err(), "load must refuse symlink");
        assert!(
            store.save("term-2-b", "data".into(), 50, 24, 80).is_err(),
            "save must refuse symlink target"
        );
        assert_eq!(fs::read(&decoy).unwrap(), b"do not touch");

        // Symlinked directory must also be refused.
        let linked_dir = dir.path().join("linked-snaps");
        symlink(&snap_dir, &linked_dir).unwrap();
        let linked_store = SnapshotStore::new(linked_dir);
        assert!(linked_store
            .save("term-3-c", "x".into(), 1, 24, 80)
            .is_err());
        assert!(linked_store.load("term-1-a").is_err());
    }

    #[test]
    fn enforces_total_disk_budget_by_evicting_oldest_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        // Each small snapshot JSON is ~140 bytes; cap at 350 bytes so at most 2 fit.
        let store = SnapshotStore::with_limits(
            dir.path().join("snapshots"),
            SnapshotLimits {
                max_total_bytes: 350,
                max_age: MAX_SNAPSHOT_AGE,
            },
        );
        store
            .save("term-1-a", "first-payload-aaaa".into(), 10, 24, 80)
            .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        store
            .save("term-1-b", "second-payload-bbb".into(), 20, 24, 80)
            .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        store
            .save("term-1-c", "third-payload-cccc".into(), 30, 24, 80)
            .unwrap();

        // Oldest ("term-1-a") should be evicted while newest ("term-1-c") is preserved.
        assert_eq!(store.load("term-1-a").unwrap(), None);
        assert!(store.load("term-1-c").unwrap().is_some());
    }

    #[test]
    fn prunes_expired_and_corrupt_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::with_limits(
            dir.path().join("snapshots"),
            SnapshotLimits {
                max_total_bytes: MAX_TOTAL_SNAPSHOT_BYTES,
                max_age: Duration::from_millis(10),
            },
        );
        store.save("term-1-a", "old".into(), 5, 24, 80).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(store.load("term-1-a").unwrap(), None);
        assert!(!store.dir().join("term-1-a.json").exists());

        // Corrupt JSON is discarded cleanly and returns None.
        let fresh_store = SnapshotStore::new(dir.path().join("snapshots"));
        fs::write(fresh_store.dir().join("term-1-b.json"), b"{not valid json").unwrap();
        assert_eq!(fresh_store.load("term-1-b").unwrap(), None);
        assert!(!fresh_store.dir().join("term-1-b.json").exists());
    }
}
