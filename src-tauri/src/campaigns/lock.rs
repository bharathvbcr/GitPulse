// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Cross-process exclusive file lock for Campaign DAG mutations.
//!
//! Acquired at `<git-common-dir>/gitpulse/campaigns/<campaign_id>.lock` so
//! standalone CLI invocations (`waylode campaign ...` / `wl campaign ...`) and
//! the Waylode desktop app cannot concurrently start, drive, cancel, or land
//! the same campaign.

use super::dag::validate_identifier;
use crate::engine::git_cli::resolve_git_common_dir;
use crate::fs_entry::ensure_private_dir;
use crate::ipc_error::CommandError;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Maximum bytes read when diagnosing the lock holder PID.
const MAX_LOCK_RECORD_BYTES: u64 = 128;

/// Exclusive cross-process lock held for the lifetime of a campaign mutation
/// (`start_campaign` + `drive`, `land_campaign`, or `cancel_node`).
#[derive(Debug)]
pub struct CampaignProcessLock {
    file: File,
    path: PathBuf,
}

impl CampaignProcessLock {
    /// Resolves `<git-common-dir>/gitpulse/campaigns/<campaign_id>.lock`.
    pub fn lock_path(repo: &Path, campaign_id: &str) -> Result<PathBuf, CommandError> {
        if !validate_identifier(campaign_id) {
            return Err(CommandError::plain(format!(
                "invalid campaign id: {campaign_id:?}"
            )));
        }
        let common = resolve_git_common_dir(repo)?;
        Ok(common
            .join("gitpulse")
            .join("campaigns")
            .join(format!("{campaign_id}.lock")))
    }

    /// Acquires an exclusive non-blocking OS lock for `campaign_id` in `repo`.
    ///
    /// Fails immediately if another process (desktop app or CLI invocation)
    /// already holds the lock for this campaign.
    pub fn try_acquire(repo: &Path, campaign_id: &str) -> Result<Self, CommandError> {
        let path = Self::lock_path(repo, campaign_id)?;
        if let Some(parent) = path.parent() {
            ensure_private_dir(parent).map_err(CommandError::plain)?;
        }
        let mut file = match open_lock_file(&path) {
            Ok(file) => file,
            Err(err) if is_windows_sharing_violation(&err) => {
                return Err(contended_error(campaign_id, &path));
            }
            Err(err) => {
                return Err(CommandError::plain(format!(
                    "failed to open campaign lock {}: {err}",
                    path.display()
                )));
            }
        };
        match try_lock_exclusive(&file) {
            Ok(true) => {
                let _ = file.set_len(0);
                let _ = file.seek(SeekFrom::Start(0));
                let _ = writeln!(file, "{}", std::process::id());
                let _ = file.flush();
                Ok(Self { file, path })
            }
            Ok(false) => Err(contended_error(campaign_id, &path)),
            Err(err) => Err(CommandError::plain(format!(
                "failed to lock campaign {}: {err}",
                path.display()
            ))),
        }
    }

    /// Returns the path to the held lock file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for CampaignProcessLock {
    fn drop(&mut self) {
        unlock_exclusive(&self.file);
    }
}

fn contended_error(campaign_id: &str, path: &Path) -> CommandError {
    let holder = read_holder_pid(path)
        .map(|pid| format!(" (held by PID {pid})"))
        .unwrap_or_default();
    CommandError::plain(format!(
        "Campaign '{campaign_id}' is already locked by another Waylode process{holder}."
    ))
}

fn read_holder_pid(path: &Path) -> Option<u32> {
    let mut text = String::new();
    File::open(path)
        .ok()?
        .take(MAX_LOCK_RECORD_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    text.lines().next()?.trim().parse::<u32>().ok()
}

fn open_lock_file(path: &Path) -> std::io::Result<File> {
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
        options.share_mode(1); // FILE_SHARE_READ
    }
    options.open(path)
}

#[cfg(unix)]
fn is_windows_sharing_violation(_err: &std::io::Error) -> bool {
    false
}

#[cfg(windows)]
fn is_windows_sharing_violation(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(32 | 33))
}

#[cfg(unix)]
fn try_lock_exclusive(file: &File) -> std::io::Result<bool> {
    use std::os::unix::io::AsRawFd;
    loop {
        // SAFETY: `file` owns a valid open file descriptor for the duration of this call.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(true);
        }
        let err = std::io::Error::last_os_error();
        match err.kind() {
            std::io::ErrorKind::WouldBlock => return Ok(false),
            std::io::ErrorKind::Interrupted => continue,
            _ => return Err(err),
        }
    }
}

#[cfg(windows)]
fn try_lock_exclusive(_file: &File) -> std::io::Result<bool> {
    Ok(true)
}

#[cfg(unix)]
fn unlock_exclusive(file: &File) {
    use std::os::unix::io::AsRawFd;
    loop {
        // SAFETY: `file` owns a valid open file descriptor for the duration of this call.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        if rc == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return;
        }
    }
}

#[cfg(windows)]
fn unlock_exclusive(_file: &File) {}
