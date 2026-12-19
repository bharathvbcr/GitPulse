// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Recovery lock (`<config>/awake/.recovery.lock`) serialized via `flock(2)`.
//!
//! # Invariants
//! - The lock file is opened with `O_RDWR | O_CREAT | O_CLOEXEC | O_NOFOLLOW` and
//!   tightened in place to mode `0600`.
//! - The lock file is NEVER unlinked, so concurrent processes never end up
//!   locking two different inodes behind the same path.
//! - [`RecoveryLockHandle::dup_for_child`] duplicates the descriptor with
//!   `F_DUPFD_CLOEXEC` (the child's `pre_exec` clears `FD_CLOEXEC` right before
//!   `exec`), so an in-flight `sudo pmset` child holds the kernel `flock` even
//!   if the parent process exits or times out.
//! - [`Drop`] closes only our own descriptor WITHOUT calling `LOCK_UN`, so
//!   dropping the parent handle never strips the lock from a still-running child.

use std::fmt;
#[cfg(unix)]
use std::io;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

/// Name of the recovery lock file inside `<config>/awake/`.
pub const RECOVERY_LOCK_FILE: &str = ".recovery.lock";

/// Canonical path to `<config>/awake/.recovery.lock`.
pub fn recovery_lock_path(config_dir: &Path) -> PathBuf {
    config_dir.join("awake").join(RECOVERY_LOCK_FILE)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockError {
    /// Another process (or in-flight privileged child) currently holds the lock.
    Busy,
    /// Path validation failed (symlink, wrong owner, or unsafe permissions).
    Unsafe(String),
    /// Platform does not support Unix `flock(2)` recovery locking.
    Unsupported,
    /// Underlying I/O error.
    Io(String),
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => write!(f, "recovery lock is currently held by another process"),
            Self::Unsafe(why) => write!(f, "recovery lock path is unsafe: {why}"),
            Self::Unsupported => write!(f, "recovery lock is unsupported on this platform"),
            Self::Io(why) => write!(f, "recovery lock I/O error: {why}"),
        }
    }
}

impl std::error::Error for LockError {}

/// Held exclusive `flock(2)` handle on `.recovery.lock`.
///
/// Dropping this closes only our file descriptor and never calls `LOCK_UN` and
/// never unlinks the file.
#[cfg(unix)]
pub struct RecoveryLockHandle {
    fd: OwnedFd,
    path: PathBuf,
}

#[cfg(not(unix))]
pub struct RecoveryLockHandle {
    path: PathBuf,
}

impl fmt::Debug for RecoveryLockHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecoveryLockHandle")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl RecoveryLockHandle {
    /// Path of the held `.recovery.lock` file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Acquires the recovery lock non-blockingly under `config_dir/awake/.recovery.lock`.
    pub fn try_acquire(config_dir: &Path) -> Result<Self, LockError> {
        Self::acquire_at(&recovery_lock_path(config_dir), false)
    }

    /// Acquires the recovery lock, blocking until available, under `config_dir/awake/.recovery.lock`.
    pub fn acquire_blocking(config_dir: &Path) -> Result<Self, LockError> {
        Self::acquire_at(&recovery_lock_path(config_dir), true)
    }

    /// Acquires the recovery lock non-blockingly at an explicit lock file path.
    pub fn try_acquire_at(lock_path: &Path) -> Result<Self, LockError> {
        Self::acquire_at(lock_path, false)
    }

    /// Acquires the recovery lock blocking at an explicit lock file path.
    pub fn acquire_blocking_at(lock_path: &Path) -> Result<Self, LockError> {
        Self::acquire_at(lock_path, true)
    }

    #[cfg(unix)]
    fn acquire_at(lock_path: &Path, blocking: bool) -> Result<Self, LockError> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

        let parent = lock_path.parent().ok_or_else(|| {
            LockError::Io(format!("lock path {} has no parent", lock_path.display()))
        })?;
        // SAFETY: `geteuid` has no preconditions.
        let uid = unsafe { libc::geteuid() };

        match std::fs::symlink_metadata(parent) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(LockError::Unsafe(format!(
                        "{} is a symlink",
                        parent.display()
                    )));
                }
                if !meta.is_dir() {
                    return Err(LockError::Unsafe(format!(
                        "{} is not a directory",
                        parent.display()
                    )));
                }
                if meta.uid() != uid {
                    return Err(LockError::Unsafe(format!(
                        "{} is owned by uid {}, expected {uid}",
                        parent.display(),
                        meta.uid()
                    )));
                }
                if meta.mode() & 0o077 != 0 {
                    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
                        .map_err(|e| LockError::Io(format!("chmod {}: {e}", parent.display())))?;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)
                    .map_err(|e| LockError::Io(format!("mkdir {}: {e}", parent.display())))?;
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| LockError::Io(format!("chmod {}: {e}", parent.display())))?;
            }
            Err(err) => return Err(LockError::Io(format!("lstat {}: {err}", parent.display()))),
        }

        let c_path = CString::new(lock_path.as_os_str().as_bytes())
            .map_err(|_| LockError::Unsafe("lock path contains NUL byte".into()))?;

        // SAFETY: `c_path` is NUL-terminated; O_NOFOLLOW rejects symlink leaf.
        let raw_fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                0o600 as libc::c_uint,
            )
        };
        if raw_fd < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ELOOP) {
                return Err(LockError::Unsafe(format!(
                    "{} is a symlink",
                    lock_path.display()
                )));
            }
            return Err(LockError::Io(format!(
                "open {}: {err}",
                lock_path.display()
            )));
        }

        // SAFETY: `raw_fd` is a newly opened owned descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `fd` is open and `st` is valid stack storage.
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
            return Err(LockError::Io(format!(
                "fstat {}: {}",
                lock_path.display(),
                io::Error::last_os_error()
            )));
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err(LockError::Unsafe(format!(
                "{} is not a regular file",
                lock_path.display()
            )));
        }
        if st.st_uid != uid {
            return Err(LockError::Unsafe(format!(
                "{} is owned by uid {}, expected {uid}",
                lock_path.display(),
                st.st_uid
            )));
        }
        if (st.st_mode & 0o777) != 0o600 {
            // SAFETY: `fd` is owned by this user and open.
            if unsafe { libc::fchmod(fd.as_raw_fd(), 0o600) } != 0 {
                return Err(LockError::Io(format!(
                    "fchmod {}: {}",
                    lock_path.display(),
                    io::Error::last_os_error()
                )));
            }
        }

        let op = libc::LOCK_EX | if blocking { 0 } else { libc::LOCK_NB };
        loop {
            // SAFETY: `fd` is a valid descriptor for `.recovery.lock`.
            if unsafe { libc::flock(fd.as_raw_fd(), op) } == 0 {
                return Ok(Self {
                    fd,
                    path: lock_path.to_path_buf(),
                });
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::EWOULDBLOCK) => return Err(LockError::Busy),
                _ => {
                    return Err(LockError::Io(format!(
                        "flock {}: {err}",
                        lock_path.display()
                    )))
                }
            }
        }
    }

    #[cfg(not(unix))]
    fn acquire_at(_lock_path: &Path, _blocking: bool) -> Result<Self, LockError> {
        Err(LockError::Unsupported)
    }

    /// Duplicates the lock descriptor with `FD_CLOEXEC` set so a spawned child
    /// can clear `FD_CLOEXEC` in `pre_exec` and keep the kernel `flock` alive
    /// across `exec`.
    #[cfg(unix)]
    pub fn dup_for_child(&self) -> io::Result<OwnedFd> {
        // SAFETY: `self.fd` is a valid open descriptor.
        let dup_fd: RawFd = unsafe { libc::fcntl(self.fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if dup_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `dup_fd` is a newly allocated owned descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(dup_fd) })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn creates_0600_lock_tightens_existing_and_never_unlinks() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = recovery_lock_path(dir.path());
        std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
        std::fs::set_permissions(
            lock_path.parent().unwrap(),
            PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        std::fs::write(&lock_path, b"").unwrap();
        std::fs::set_permissions(&lock_path, PermissionsExt::from_mode(0o644)).unwrap();

        let guard = RecoveryLockHandle::try_acquire(dir.path()).unwrap();
        let dir_mode = std::fs::symlink_metadata(lock_path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = std::fs::symlink_metadata(&lock_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);

        drop(guard);
        assert!(lock_path.exists(), "lock file must never be unlinked");
    }

    #[test]
    fn refuses_symlink_lock_file() {
        let dir = tempfile::tempdir().unwrap();
        let awake_dir = dir.path().join("awake");
        std::fs::create_dir_all(&awake_dir).unwrap();
        let target = dir.path().join("elsewhere");
        std::fs::write(&target, b"").unwrap();
        std::os::unix::fs::symlink(&target, awake_dir.join(RECOVERY_LOCK_FILE)).unwrap();

        let err = RecoveryLockHandle::try_acquire(dir.path()).unwrap_err();
        assert!(matches!(err, LockError::Unsafe(_)), "{err:?}");
    }

    #[test]
    fn dup_for_child_keeps_lock_held_after_parent_drop_without_lock_un() {
        let dir = tempfile::tempdir().unwrap();
        let guard = RecoveryLockHandle::try_acquire(dir.path()).unwrap();
        assert_eq!(
            RecoveryLockHandle::try_acquire(dir.path()).unwrap_err(),
            LockError::Busy
        );

        let child_fd = guard.dup_for_child().unwrap();
        // Dropping parent must close only parent's fd without LOCK_UN.
        drop(guard);
        assert_eq!(
            RecoveryLockHandle::try_acquire(dir.path()).unwrap_err(),
            LockError::Busy
        );

        // Once child's fd closes, lock is released.
        drop(child_fd);
        let reacquired = RecoveryLockHandle::try_acquire(dir.path()).unwrap();
        drop(reacquired);
    }
}
