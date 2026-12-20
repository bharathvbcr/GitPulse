// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Fail-closed persistence for Keep Awake session state (`<config>/awake/session.json`).
//!
//! # Security & Durability Invariants
//! - Directories are `0700`, files are `0600`, owned by the current user.
//! - Symlinks are rejected on every path check via `lstat` (`symlink_metadata`).
//! - Writes are atomic: temp file (`create_new`, `0600`) -> `write_all` -> `sync_all` -> `rename`.
//! - [`load_state`] fails closed with [`StoreError::Corrupt`] on malformed JSON or
//!   unknown schema versions WITHOUT modifying or deleting the corrupt file.
//! - [`quarantine_unreadable_session`] renames `session.json` to
//!   `session.unreadable-<UTC>.json` using non-overwriting atomic rename.

use super::model::{AwakeSession, SESSION_SCHEMA_VERSION};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const SESSION_FILE_NAME: &str = "session.json";
const MAX_SESSION_BYTES: u64 = 1024 * 1024;
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// Path is a symlink, wrong owner, or has unsafe permissions.
    Unsafe(String),
    /// File exists but failed JSON parsing or schema validation (left untouched).
    Corrupt(String),
    /// Underlying filesystem error.
    Io(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsafe(why) => write!(f, "unsafe awake store path: {why}"),
            Self::Corrupt(why) => write!(f, "corrupt awake session journal: {why}"),
            Self::Io(why) => write!(f, "awake store I/O error: {why}"),
        }
    }
}

impl std::error::Error for StoreError {}

/// Directory holding Keep Awake state (`<config>/awake`).
pub fn awake_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("awake")
}

/// Path to `session.json` inside `awake_dir`.
pub fn session_path(awake_dir: &Path) -> PathBuf {
    awake_dir.join(SESSION_FILE_NAME)
}

fn ensure_safe_dir(dir: &Path, create: bool) -> Result<bool, StoreError> {
    #[cfg(unix)]
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(StoreError::Unsafe(format!(
                    "{} is a symlink",
                    dir.display()
                )));
            }
            if !meta.is_dir() {
                return Err(StoreError::Unsafe(format!(
                    "{} is not a directory",
                    dir.display()
                )));
            }
            #[cfg(unix)]
            {
                // SAFETY: `geteuid` has no preconditions.
                let uid = unsafe { libc::geteuid() };
                if meta.uid() != uid {
                    return Err(StoreError::Unsafe(format!(
                        "{} is owned by uid {}, expected {uid}",
                        dir.display(),
                        meta.uid()
                    )));
                }
                if meta.mode() & 0o077 != 0 {
                    return Err(StoreError::Unsafe(format!(
                        "{} has permissive mode {:04o}; expected 0700",
                        dir.display(),
                        meta.mode() & 0o777
                    )));
                }
            }
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if !create {
                return Ok(false);
            }
            #[cfg(unix)]
            {
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(dir)
                    .map_err(|e| StoreError::Io(format!("mkdir {}: {e}", dir.display())))?;
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                    .map_err(|e| StoreError::Io(format!("chmod {}: {e}", dir.display())))?;
            }
            #[cfg(not(unix))]
            {
                fs::create_dir_all(dir)
                    .map_err(|e| StoreError::Io(format!("mkdir {}: {e}", dir.display())))?;
            }
            Ok(true)
        }
        Err(err) => Err(StoreError::Io(format!("lstat {}: {err}", dir.display()))),
    }
}

fn check_safe_regular_file(path: &Path) -> Result<bool, StoreError> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;

    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(StoreError::Unsafe(format!(
                    "{} is a symlink",
                    path.display()
                )));
            }
            if !meta.is_file() {
                return Err(StoreError::Unsafe(format!(
                    "{} is not a regular file",
                    path.display()
                )));
            }
            #[cfg(unix)]
            {
                // SAFETY: `geteuid` has no preconditions.
                let uid = unsafe { libc::geteuid() };
                if meta.uid() != uid {
                    return Err(StoreError::Unsafe(format!(
                        "{} is owned by uid {}, expected {uid}",
                        path.display(),
                        meta.uid()
                    )));
                }
                if meta.mode() & 0o077 != 0 {
                    return Err(StoreError::Unsafe(format!(
                        "{} has permissive mode {:04o}; expected 0600",
                        path.display(),
                        meta.mode() & 0o777
                    )));
                }
            }
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(StoreError::Io(format!("lstat {}: {err}", path.display()))),
    }
}

/// Atomically writes `bytes` to `target` with `0600` permissions (`temp + sync_all + rename`).
pub fn write_atomic(target: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let parent = target
        .parent()
        .ok_or_else(|| StoreError::Io(format!("{} has no parent", target.display())))?;
    ensure_safe_dir(parent, true)?;

    // Reject a symlink at the target before renaming over it.
    if let Ok(meta) = fs::symlink_metadata(target) {
        if meta.file_type().is_symlink() {
            return Err(StoreError::Unsafe(format!(
                "{} is a symlink",
                target.display()
            )));
        }
        if !meta.is_file() {
            return Err(StoreError::Unsafe(format!(
                "{} is not a regular file",
                target.display()
            )));
        }
    }

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("state");
    let tmp = parent.join(format!(".{name}.tmp.{pid}.{seq}"));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }

    let mut file = opts
        .open(&tmp)
        .map_err(|e| StoreError::Io(format!("create {}: {e}", tmp.display())))?;

    let write_res = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(StoreError::Io(format!("write {}: {err}", tmp.display())));
    }

    if let Err(err) = fs::rename(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        return Err(StoreError::Io(format!(
            "rename {} -> {}: {err}",
            tmp.display(),
            target.display()
        )));
    }

    // Best-effort parent directory sync so the directory entry survives power loss.
    if let Ok(dir_handle) = File::open(parent) {
        let _ = dir_handle.sync_all();
    }
    Ok(())
}

/// Loads `session.json` from `awake_dir`.
///
/// Returns `Ok(None)` when absent. Fails closed with [`StoreError::Corrupt`] on
/// unreadable/malformed JSON or unsupported schema version without touching the file.
pub fn load_state(awake_dir: &Path) -> Result<Option<AwakeSession>, StoreError> {
    if !ensure_safe_dir(awake_dir, false)? {
        return Ok(None);
    }
    let path = session_path(awake_dir);
    if !check_safe_regular_file(&path)? {
        return Ok(None);
    }

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(&path)
        .map_err(|e| StoreError::Io(format!("open {}: {e}", path.display())))?;

    let mut text = String::new();
    file.take(MAX_SESSION_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| StoreError::Corrupt(format!("read {}: {e}", path.display())))?;
    if text.len() as u64 > MAX_SESSION_BYTES {
        return Err(StoreError::Corrupt(format!(
            "{} exceeds {MAX_SESSION_BYTES} bytes",
            path.display()
        )));
    }

    let session: AwakeSession = serde_json::from_str(&text)
        .map_err(|e| StoreError::Corrupt(format!("invalid JSON in {}: {e}", path.display())))?;
    if session.version == 0 || session.version > SESSION_SCHEMA_VERSION {
        return Err(StoreError::Corrupt(format!(
            "unsupported session schema version {} in {}",
            session.version,
            path.display()
        )));
    }
    Ok(Some(session))
}

/// Persists `session.json` atomically inside `awake_dir`.
pub fn save_state(awake_dir: &Path, session: &AwakeSession) -> Result<(), StoreError> {
    let mut normalized = session.clone();
    normalized.version = SESSION_SCHEMA_VERSION;
    let json = serde_json::to_vec_pretty(&normalized)
        .map_err(|e| StoreError::Io(format!("serialize awake session: {e}")))?;
    write_atomic(&session_path(awake_dir), &json)
}

/// Removes `session.json` if present (ignoring `NotFound`), rejecting symlinks.
pub fn clear_state(awake_dir: &Path) -> Result<(), StoreError> {
    if !ensure_safe_dir(awake_dir, false)? {
        return Ok(());
    }
    let path = session_path(awake_dir);
    match fs::symlink_metadata(&path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(StoreError::Unsafe(format!(
                    "{} is a symlink",
                    path.display()
                )));
            }
            fs::remove_file(&path)
                .map_err(|e| StoreError::Io(format!("remove {}: {e}", path.display())))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(StoreError::Io(format!("lstat {}: {err}", path.display()))),
    }
}

/// Formats UTC seconds since epoch as `YYYYMMDDTHHMMSSZ` using Howard Hinnant's
/// civil-from-days algorithm (zero external date crates).
fn format_utc_stamp(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + i64::from(m <= 2);

    format!("{y:04}{m:02}{d:02}T{hour:02}{minute:02}{second:02}Z")
}

/// Renames an unreadable/corrupt `session.json` to `session.unreadable-<UTC>.json`
/// without ever overwriting an existing quarantine file.
pub fn quarantine_unreadable_session(awake_dir: &Path) -> Result<Option<PathBuf>, StoreError> {
    if !ensure_safe_dir(awake_dir, false)? {
        return Ok(None);
    }
    let src = session_path(awake_dir);
    match fs::symlink_metadata(&src) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(StoreError::Unsafe(format!(
                    "{} is a symlink",
                    src.display()
                )));
            }
            if !meta.is_file() {
                return Err(StoreError::Unsafe(format!(
                    "{} is not a regular file",
                    src.display()
                )));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(StoreError::Io(format!("lstat {}: {err}", src.display()))),
    }

    let stamp = format_utc_stamp(SystemTime::now());
    for idx in 0..100u32 {
        let candidate = if idx == 0 {
            awake_dir.join(format!("session.unreadable-{stamp}.json"))
        } else {
            awake_dir.join(format!("session.unreadable-{stamp}-{idx}.json"))
        };
        match crate::fs_entry::rename_noreplace(&src, &candidate) {
            Ok(()) => return Ok(Some(candidate)),
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(libc::EEXIST) | Some(libc::ENOTEMPTY)
                ) || err.kind() == io::ErrorKind::AlreadyExists =>
            {
                continue;
            }
            Err(err) => {
                return Err(StoreError::Io(format!(
                    "quarantine {} -> {}: {err}",
                    src.display(),
                    candidate.display()
                )))
            }
        }
    }
    Err(StoreError::Io(
        "could not allocate unique quarantine filename for unreadable session.json".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::awake::model::{AwakeSessionMode, AwakeTier};

    #[test]
    fn saves_loads_and_clears_session_atomically_with_private_modes() {
        let root = tempfile::tempdir().unwrap();
        let dir = awake_dir(root.path());
        assert_eq!(load_state(&dir).unwrap(), None);

        let mut session = AwakeSession {
            session_id: "sess-1".into(),
            mode: AwakeSessionMode::AutoAgents {
                max_cap_secs: 7200,
                idle_grace_secs: 90,
            },
            tier: AwakeTier::LidClosedPmset,
            started_at_unix_ms: 1_700_000_000_000,
            ..AwakeSession::default()
        };
        session.runtime.sleep_disabled_by_us = true;
        save_state(&dir, &session).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::symlink_metadata(&dir).unwrap().permissions().mode() & 0o777;
            let file_mode = fs::symlink_metadata(session_path(&dir))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }

        let loaded = load_state(&dir).unwrap().expect("saved session");
        assert_eq!(loaded, session);

        clear_state(&dir).unwrap();
        assert_eq!(load_state(&dir).unwrap(), None);
    }

    #[test]
    fn load_state_fails_closed_without_touching_corrupt_file_and_quarantines_safely() {
        let root = tempfile::tempdir().unwrap();
        let dir = awake_dir(root.path());
        write_atomic(&session_path(&dir), b"{not valid json").unwrap();

        let err = load_state(&dir).unwrap_err();
        assert!(matches!(err, StoreError::Corrupt(_)), "{err:?}");
        // Corrupt file must remain untouched by load_state.
        assert_eq!(
            fs::read_to_string(session_path(&dir)).unwrap(),
            "{not valid json"
        );

        let q1 = quarantine_unreadable_session(&dir)
            .unwrap()
            .expect("quarantined path");
        assert!(q1
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("session.unreadable-"));
        assert!(!session_path(&dir).exists());
        assert_eq!(fs::read_to_string(&q1).unwrap(), "{not valid json");

        // Second corrupt file in the same second must NOT overwrite q1.
        write_atomic(&session_path(&dir), b"{\"version\":999}").unwrap();
        assert!(matches!(load_state(&dir), Err(StoreError::Corrupt(_))));
        let q2 = quarantine_unreadable_session(&dir)
            .unwrap()
            .expect("second quarantined path");
        assert_ne!(q1, q2);
        assert_eq!(fs::read_to_string(&q1).unwrap(), "{not valid json");
        assert_eq!(fs::read_to_string(&q2).unwrap(), "{\"version\":999}");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_at_dir_and_session_file() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let real_dir = root.path().join("real");
        fs::create_dir_all(&real_dir).unwrap();
        fs::set_permissions(&real_dir, PermissionsExt::from_mode(0o700)).unwrap();

        let link_dir = root.path().join("awake_link");
        std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();
        assert!(matches!(load_state(&link_dir), Err(StoreError::Unsafe(_))));
        assert!(matches!(
            save_state(&link_dir, &AwakeSession::default()),
            Err(StoreError::Unsafe(_))
        ));

        let dir = awake_dir(root.path());
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, PermissionsExt::from_mode(0o700)).unwrap();
        let decoy = root.path().join("decoy.json");
        fs::write(&decoy, b"{}").unwrap();
        std::os::unix::fs::symlink(&decoy, session_path(&dir)).unwrap();
        assert!(matches!(load_state(&dir), Err(StoreError::Unsafe(_))));
        assert!(matches!(
            save_state(&dir, &AwakeSession::default()),
            Err(StoreError::Unsafe(_))
        ));
    }
}
