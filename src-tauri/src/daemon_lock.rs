// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The one-owner lock for `wayloded`.
//!
//! Nothing started, stopped or tracked the daemon: two copies ran silently
//! against one ledger, and a daemon left over from before an upgrade kept
//! writing with the old build's idea of the transcript cursors. A running
//! daemon now holds an exclusive lock on `wayloded.lock` in its profile
//! directory for its whole life; the kernel drops it when the process ends,
//! so there is no stale-lock cleanup to get wrong. The file also names the
//! owner (`pid`, then the build's version) so the app can say which daemon is
//! running and whether it is the app's own version.

use serde::Serialize;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const LOCK_FILE: &str = "wayloded.lock";
/// The daemon's folder.
pub const DIR: &str = "wayloded";
pub const LEGACY_DIR: &str = "gitpulsed";
pub const LEGACY_LOCK_FILE: &str = "gitpulsed.lock";

/// The longest the owner record is read: pid and version are a few bytes.
const MAX_RECORD: u64 = 256;

/// A probe holds the lock for an instant; a daemon starting at that instant
/// asks again before concluding someone else owns it.
const RETRIES: u32 = 3;
const RETRY_PAUSE: Duration = Duration::from_millis(40);

/// Whoever holds the lock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Owner {
    pub pid: Option<u32>,
    pub version: Option<String>,
}

/// The outcome of [`acquire`].
#[derive(Debug)]
pub enum Acquire {
    /// This process is the daemon. Dropping the value releases the lock.
    Held(DaemonLock),
    /// Another daemon holds it.
    Occupied(Owner),
    /// The lock could not be checked at all, which is not "nobody holds it".
    Unavailable(String),
}

#[derive(Debug)]
pub struct DaemonLock {
    _file: File,
    path: PathBuf,
}

impl DaemonLock {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for DaemonLock {
    fn drop(&mut self) {
        unlock(&self._file);
    }
}

fn open(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Share reading only (FILE_SHARE_READ): a second open for writing,
        // which is how the lock is taken, fails while the first is held, and
        // that is the whole lock. Sharing nothing would also refuse the plain
        // read of the owner record, so the app could not name the daemon.
        options.share_mode(1);
    }
    options.open(path)
}

/// `Ok(true)` locked, `Ok(false)` held elsewhere.
#[cfg(unix)]
fn try_lock(file: &File) -> std::io::Result<bool> {
    use std::os::unix::io::AsRawFd;
    loop {
        // SAFETY: a valid descriptor owned by `file` for the whole call.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(true);
        }
        let error = std::io::Error::last_os_error();
        match error.kind() {
            std::io::ErrorKind::WouldBlock => return Ok(false),
            std::io::ErrorKind::Interrupted => continue,
            _ => return Err(error),
        }
    }
}

/// On Windows the exclusive open is the lock; holding the handle is holding it.
#[cfg(windows)]
fn try_lock(_file: &File) -> std::io::Result<bool> {
    Ok(true)
}

/// Gives the lock back now, whoever else still holds a descriptor to the file.
///
/// An `flock` belongs to the open file description, not to one descriptor, and
/// closing a descriptor releases it only when it is the last. The file is
/// opened close-on-exec, but a process forked on another thread between the
/// open and the close (the terminal's `fork`, a `posix_spawn`) copies the
/// descriptor and keeps the copy until its `exec` runs. Releasing by close
/// alone left the lock held for that long: a probe saw a daemon that had
/// already stopped, and a daemon starting at that instant could be refused as
/// a second owner. `LOCK_UN` ends the lock on the description itself.
#[cfg(unix)]
pub(crate) fn unlock(file: &File) {
    use std::os::unix::io::AsRawFd;
    loop {
        // SAFETY: a valid descriptor owned by `file` for the whole call.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        // Nothing to report on failure: closing the descriptor, which follows,
        // is the release this falls back to.
        if rc == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return;
        }
    }
}

/// On Windows the handle is the lock, and handles are not inherited by copy.
#[cfg(windows)]
fn unlock(_file: &File) {}

fn read_owner(path: &Path) -> Owner {
    let mut text = String::new();
    let read = File::open(path).and_then(|file| file.take(MAX_RECORD).read_to_string(&mut text));
    let mut lines = text.lines();
    let (pid, version) = if read.is_ok() {
        (
            lines.next().and_then(|l| l.trim().parse().ok()),
            lines
                .next()
                .map(|l| {
                    l.trim()
                        .chars()
                        .filter(|c| !c.is_control())
                        .collect::<String>()
                })
                .filter(|v| !v.is_empty()),
        )
    } else {
        (None, None)
    };
    Owner { pid, version }
}

/// Takes the daemon lock in `dir` for a process running `version`.
pub fn acquire(dir: &Path, version: &str) -> Acquire {
    acquire_named(dir, LOCK_FILE, version)
}

/// [`acquire`] for another one-owner process, under its own file name in
/// `dir`: the terminal host takes one per protocol version.
pub fn acquire_named(dir: &Path, file: &str, version: &str) -> Acquire {
    if let Err(error) = std::fs::create_dir_all(dir) {
        return Acquire::Unavailable(format!("cannot create {}: {error}", dir.display()));
    }
    let path = dir.join(file);
    for attempt in 0..RETRIES {
        let file = match open(&path) {
            Ok(file) => file,
            #[cfg(windows)]
            Err(_) if path.exists() => {
                if attempt + 1 < RETRIES {
                    std::thread::sleep(RETRY_PAUSE);
                    continue;
                }
                return Acquire::Occupied(read_owner(&path));
            }
            Err(error) => {
                return Acquire::Unavailable(format!("cannot open {}: {error}", path.display()))
            }
        };
        match try_lock(&file) {
            Ok(true) => {
                let mut file = file;
                let record = format!("{}\n{version}\n", std::process::id());
                let written = file
                    .set_len(0)
                    .and_then(|()| file.write_all(record.as_bytes()))
                    .and_then(|()| file.flush());
                if let Err(error) = written {
                    unlock(&file);
                    return Acquire::Unavailable(format!(
                        "cannot record the owner in {}: {error}",
                        path.display()
                    ));
                }
                return Acquire::Held(DaemonLock { _file: file, path });
            }
            Ok(false) if attempt + 1 < RETRIES => std::thread::sleep(RETRY_PAUSE),
            Ok(false) => return Acquire::Occupied(read_owner(&path)),
            Err(error) => {
                return Acquire::Unavailable(format!("cannot lock {}: {error}", path.display()))
            }
        }
    }
    Acquire::Occupied(read_owner(&path))
}

/// [`acquire_named`] in the first of `dirs`, refused too while the lock is held
/// in one of the others, where an earlier build took it.
pub fn acquire_in(dirs: &[PathBuf], file: &str, version: &str) -> Acquire {
    let Some((dir, earlier)) = dirs.split_first() else {
        return Acquire::Unavailable("there is no folder for the lock".into());
    };
    let taken = acquire_named(dir, file, version);
    if matches!(taken, Acquire::Held(_)) {
        match running_in(earlier, file) {
            Ok(None) => {}
            Ok(Some(owner)) => return Acquire::Occupied(owner),
            Err(error) => return Acquire::Unavailable(error),
        }
    }
    taken
}

/// [`running_named`] for whichever of `dirs` the lock is held in.
pub fn running_in(dirs: &[PathBuf], file: &str) -> Result<Option<Owner>, String> {
    for dir in dirs {
        if let Some(owner) = running_named(dir, file)? {
            return Ok(Some(owner));
        }
    }
    Ok(None)
}

/// The daemon running against `dir` right now, or `None` when nobody holds
/// the lock. `Err` when the lock could not be examined.
pub fn running(dir: &Path) -> Result<Option<Owner>, String> {
    running_named(dir, LOCK_FILE)
}

/// [`running`] for the owner of the lock `file` in `dir`.
pub fn running_named(dir: &Path, file: &str) -> Result<Option<Owner>, String> {
    let path = dir.join(file);
    if !path.exists() {
        return Ok(None);
    }
    let file = match open(&path) {
        Ok(file) => file,
        #[cfg(windows)]
        Err(_) => return Ok(Some(read_owner(&path))),
        #[cfg(not(windows))]
        Err(error) => return Err(format!("cannot open {}: {error}", path.display())),
    };
    match try_lock(&file) {
        // We took it, so nobody held it. The probe gives it back by unlocking
        // rather than by closing alone, or a process forked meanwhile would
        // hold it for the daemon that starts next.
        Ok(true) => {
            unlock(&file);
            Ok(None)
        }
        Ok(false) => Ok(Some(read_owner(&path))),
        Err(error) => Err(format!("cannot lock {}: {error}", path.display())),
    }
}

/// What the app shows about the daemon.
#[derive(Debug, Clone, Serialize)]
pub struct DaemonStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub version: Option<String>,
    pub app_version: &'static str,
    /// A daemon is running and is not this build: it writes with another
    /// build's rules and should be restarted.
    pub mismatch: bool,
    /// It is `gitpulsed`, from before the rename. `wayloded` does not start
    /// while it runs ([`legacy_owner`]).
    pub legacy: bool,
    /// Set when the lock could not be examined: not the same as "not running".
    pub error: Option<String>,
}

pub fn status_in(dirs: &[PathBuf], app_version: &'static str) -> DaemonStatus {
    match running_in(dirs, LOCK_FILE) {
        Ok(None) => DaemonStatus {
            running: false,
            pid: None,
            version: None,
            app_version,
            mismatch: false,
            legacy: false,
            error: None,
        },
        Ok(Some(owner)) => DaemonStatus {
            running: true,
            mismatch: owner.version.as_deref() != Some(app_version),
            legacy: false,
            pid: owner.pid,
            version: owner.version,
            app_version,
            error: None,
        },
        Err(error) => DaemonStatus {
            running: false,
            pid: None,
            version: None,
            app_version,
            mismatch: false,
            legacy: false,
            error: Some(error),
        },
    }
}

/// The folders of the daemon's lock ([`acquire_in`]): its own in
/// `path_layout::lock_dir`, then where an earlier build took it. Empty when
/// there is no profile folder.
pub fn default_dirs() -> Vec<PathBuf> {
    let own = crate::path_layout::runtime_dir().map(|dir| dir.join(DIR));
    own.clone().map_or_else(Vec::new, |dir| {
        crate::path_layout::owner_lock_dirs(&dir, own, DIR)
    })
}

/// The `gitpulsed` from before the rename that still runs for this person's
/// profile. It takes a lock of its own, so nothing else keeps `wayloded` from
/// recording into the same ledgers beside it. A lock file nobody holds is not
/// one, and neither is one beside a profile named by an override.
pub fn legacy_owner() -> Result<Option<Owner>, String> {
    if crate::path_layout::any_override_active() {
        return Ok(None);
    }
    match legacy_default_dir() {
        Some(dir) => running_named(&dir, LEGACY_LOCK_FILE),
        None => Ok(None),
    }
}

/// Where a pre-rename `gitpulsed` daemon kept its lock.
pub fn legacy_default_dir() -> Option<PathBuf> {
    crate::tool_config::legacy_config_dir().map(|dir| dir.join(LEGACY_DIR))
}

/// Status of `wayloded` in `dirs`, falling back to probing `legacy_dir/gitpulsed.lock`
/// when no `wayloded` owns them, so an orphaned pre-upgrade `gitpulsed` is surfaced
/// as a version-mismatched running daemon.
pub fn status_with_legacy(
    dirs: &[PathBuf],
    legacy_dir: Option<&Path>,
    app_version: &'static str,
) -> DaemonStatus {
    let primary = status_in(dirs, app_version);
    if primary.running || primary.error.is_some() {
        return primary;
    }
    let Some(legacy_dir) = legacy_dir else {
        return primary;
    };
    match running_named(legacy_dir, LEGACY_LOCK_FILE) {
        Ok(Some(owner)) => DaemonStatus {
            running: true,
            pid: owner.pid,
            version: owner.version,
            app_version,
            mismatch: true,
            legacy: true,
            error: None,
        },
        Ok(None) => primary,
        Err(error) => DaemonStatus {
            running: false,
            pid: None,
            version: None,
            app_version,
            mismatch: false,
            legacy: false,
            error: Some(error),
        },
    }
}

/// The Tauri command the diagnostics view reads. Off the GUI thread and off
/// the async runtime's workers: it reads the lock file from disk on every
/// poll, so the read runs on the blocking pool.
/// Only the desktop build registers it, and only it has a Tauri runtime.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_daemon_status() -> DaemonStatus {
    let app_version = env!("CARGO_PKG_VERSION");
    tauri::async_runtime::spawn_blocking(daemon_status)
        .await
        .unwrap_or_else(|error| DaemonStatus {
            running: false,
            pid: None,
            version: None,
            app_version,
            mismatch: false,
            legacy: false,
            error: Some(format!(
                "The daemon status read stopped unexpectedly: {error}"
            )),
        })
}

/// What `cmd_daemon_status` answers, read on the calling thread.
pub fn daemon_status() -> DaemonStatus {
    let app_version = env!("CARGO_PKG_VERSION");
    match default_dirs() {
        dirs if !dirs.is_empty() => {
            status_with_legacy(&dirs, legacy_default_dir().as_deref(), app_version)
        }
        _ => DaemonStatus {
            running: false,
            pid: None,
            version: None,
            app_version,
            mismatch: false,
            legacy: false,
            error: Some("Application config directory unavailable".into()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The defect: nothing stopped a second daemon. A second acquire is
    /// refused, names the first owner, and succeeds once the first is gone.
    #[test]
    fn a_second_daemon_is_refused_and_names_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let first = match acquire(dir.path(), "1.5.0") {
            Acquire::Held(lock) => lock,
            other => panic!("the first daemon was not admitted: {other:?}"),
        };
        match acquire(dir.path(), "1.4.1") {
            Acquire::Occupied(owner) => {
                assert_eq!(owner.pid, Some(std::process::id()));
                assert_eq!(owner.version.as_deref(), Some("1.5.0"));
            }
            other => panic!("a second daemon ran beside the first: {other:?}"),
        }
        let status_in = |_: &Path, version| super::status_in(&[dir.path().to_path_buf()], version);
        let status = status_in(dir.path(), "1.4.1");
        assert!(status.running && status.mismatch, "{status:?}");
        assert!(!status_in(dir.path(), "1.5.0").mismatch);
        drop(first);
        assert!(!status_in(dir.path(), "1.5.0").running);
        assert!(matches!(acquire(dir.path(), "1.4.1"), Acquire::Held(_)));
    }

    /// The flake from the full suite: a process forked on another thread
    /// while the lock was held copies the descriptor and keeps the copy until
    /// its `exec`; closing ours then left the lock held, and the daemon read
    /// as still running. A duplicated descriptor shares the open file
    /// description exactly as a forked copy does, so it stands in for the
    /// child deterministically.
    #[cfg(unix)]
    #[test]
    fn releasing_the_lock_does_not_wait_for_a_forked_copy_of_the_descriptor() {
        let dir = tempfile::tempdir().unwrap();
        let first = match acquire(dir.path(), "1.5.0") {
            Acquire::Held(lock) => lock,
            other => panic!("the first daemon was not admitted: {other:?}"),
        };
        let status_in = |_: &Path, version| super::status_in(&[dir.path().to_path_buf()], version);
        let forked_copy = first._file.try_clone().unwrap();
        assert!(status_in(dir.path(), "1.5.0").running);
        drop(first);
        assert!(
            !status_in(dir.path(), "1.5.0").running,
            "a copy of the descriptor kept a stopped daemon's lock held"
        );
        assert!(matches!(acquire(dir.path(), "1.4.1"), Acquire::Held(_)));
        drop(forked_copy);
    }

    #[test]
    fn an_unwritable_directory_is_unavailable_not_free() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-directory");
        std::fs::write(&file, "x").unwrap();
        assert!(matches!(
            acquire(&file.join("sub"), "1"),
            Acquire::Unavailable(_)
        ));
    }

    #[test]
    fn an_owner_record_is_bounded_and_printable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LOCK_FILE);
        std::fs::write(&path, format!("77\n1.\u{1b}[31m{}\n", "x".repeat(5000))).unwrap();
        let owner = read_owner(&path);
        assert_eq!(owner.pid, Some(77));
        let version = owner.version.unwrap();
        assert!(version.len() <= MAX_RECORD as usize && !version.chars().any(char::is_control));
        // Garbage names no one rather than the wrong one.
        std::fs::write(&path, "not a pid\n\n").unwrap();
        assert_eq!(
            read_owner(&path),
            Owner {
                pid: None,
                version: None
            }
        );
    }

    #[test]
    fn wayloded_lock_name_and_legacy_gitpulsed_orphan_detection() {
        assert_eq!(LOCK_FILE, "wayloded.lock");
        assert!(default_dirs()[0].ends_with("wayloded"));
        assert!(legacy_default_dir().unwrap().ends_with("gitpulsed"));

        let waylode_dir = tempfile::tempdir().unwrap();
        let legacy_dir = tempfile::tempdir().unwrap();
        // No daemon running anywhere.
        let dirs = [waylode_dir.path().to_path_buf()];
        let clean = status_with_legacy(&dirs, Some(legacy_dir.path()), "0.2.0");
        assert!(!clean.running && !clean.legacy);

        // Orphaned pre-upgrade gitpulsed holds legacy gitpulsed.lock even with same version.
        let orphan = match acquire_named(legacy_dir.path(), LEGACY_LOCK_FILE, "0.2.0") {
            Acquire::Held(lock) => lock,
            other => panic!("legacy lock was not acquired: {other:?}"),
        };
        let detected = status_with_legacy(&dirs, Some(legacy_dir.path()), "0.2.0");
        assert!(detected.running && detected.legacy);
        assert!(
            detected.mismatch,
            "orphaned legacy daemon must be flagged as mismatch"
        );
        assert_eq!(detected.pid, Some(std::process::id()));
        assert_eq!(detected.version.as_deref(), Some("0.2.0"));
        drop(orphan);
    }

    /// An earlier build's lock, in the folder it used, is respected, and so is
    /// ours: only when nobody holds either is the daemon admitted.
    #[test]
    fn a_lock_an_earlier_build_holds_elsewhere_refuses_the_start() {
        let root = tempfile::tempdir().unwrap();
        let dirs = [root.path().join("now"), root.path().join("before")];
        let earlier = acquire(&dirs[1], "1");
        assert!(matches!(earlier, Acquire::Held(_)));
        assert!(matches!(
            acquire_in(&dirs, LOCK_FILE, "2"),
            Acquire::Occupied(owner) if owner.version.as_deref() == Some("1")
        ));
        assert!(super::status_in(&dirs, "2").mismatch);
        drop(earlier);
        let held = acquire_in(&dirs, LOCK_FILE, "2");
        assert!(matches!(&held, Acquire::Held(lock) if lock.path().starts_with(&dirs[0])));
        assert!(matches!(
            acquire_in(&dirs, LOCK_FILE, "2"),
            Acquire::Occupied(_)
        ));
        assert!(matches!(
            acquire_in(&[], LOCK_FILE, "2"),
            Acquire::Unavailable(_)
        ));
    }

    /// A `gitpulsed` counts while a process holds its lock, not for the file it
    /// leaves, and not beside a profile an override names.
    #[test]
    fn only_a_running_gitpulsed_is_the_legacy_owner() {
        use crate::test_support::env::{bind_env, env_serial};
        let serial = env_serial();
        let home = tempfile::tempdir().unwrap();
        let bind = || {
            bind_env(&serial)
                .set("HOME", home.path())
                .set("APPDATA", home.path())
                .set("XDG_CONFIG_HOME", home.path().join(".config"))
                .remove(crate::path_layout::WAYLODE_HOME_ENV)
                .remove(crate::path_layout::WAYLODE_CONFIG_DIR_ENV)
                .remove(crate::path_layout::WAYLODE_STATE_DIR_ENV)
                .remove(crate::path_layout::WAYLODE_RUNTIME_DIR_ENV)
                .remove(crate::tool_config::TOOL_CONFIG_ENV)
                .remove(crate::tool_config::LEGACY_TOOL_CONFIG_ENV)
        };
        let _env = bind();
        let dir = legacy_default_dir().unwrap();
        assert!(dir.starts_with(home.path()));
        assert_eq!(legacy_owner(), Ok(None));
        let running = acquire_named(&dir, LEGACY_LOCK_FILE, "0.2.0-beta.1");
        assert!(matches!(running, Acquire::Held(_)));
        let owner = legacy_owner().unwrap().expect("it runs");
        assert_eq!(owner.pid, Some(std::process::id()));
        {
            let _own = bind().set(crate::path_layout::WAYLODE_HOME_ENV, home.path().join("p"));
            assert_eq!(legacy_owner(), Ok(None));
        }
        drop(running);
        assert!(dir.join(LEGACY_LOCK_FILE).exists());
        assert_eq!(legacy_owner(), Ok(None), "a leftover file does not block");
    }
}
