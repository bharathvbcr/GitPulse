// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Cross-process file locks for campaigns, under `<git-common-dir>/gitpulse/`.
//!
//! The desktop app, `waylode daemon` and a direct CLI run (`wl campaign
//! --direct`) can all reach the same campaign. Two locks keep them apart: one
//! per campaign, held for as long as a process runs, lands or cancels it
//! ([`CampaignFileLock::run`]), and one per repository, held over each
//! read-change-write of a campaign's file ([`CampaignFileLock::state`]).

use super::dag::validate_identifier;
use crate::engine::git_cli::resolve_git_common_dir;
use crate::fs_entry::ensure_private_dir;
use crate::ipc_error::CommandError;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Most bytes read to name the process that holds a lock.
const MAX_LOCK_RECORD_BYTES: u64 = 128;
/// How long Windows waits for a state lock: it has no blocking wait here.
#[cfg(windows)]
const STATE_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// An exclusive lock on one file, released when dropped or when the process
/// that holds it ends.
#[derive(Debug)]
pub struct CampaignFileLock {
    file: File,
}

impl Drop for CampaignFileLock {
    fn drop(&mut self) {
        // On Windows the exclusive handle is the lock, and closing it releases.
        #[cfg(unix)]
        crate::daemon_lock::unlock(&self.file);
        #[cfg(not(unix))]
        let _ = &self.file;
    }
}

impl CampaignFileLock {
    /// Where the lock a process holds while it runs or lands a campaign is.
    pub fn run_path(repo: &Path, campaign_id: &str) -> Result<PathBuf, CommandError> {
        if !validate_identifier(campaign_id) {
            return Err(CommandError::plain(format!(
                "invalid campaign id: {campaign_id:?}"
            )));
        }
        Ok(lock_dir(repo)?.join(format!("campaign-run-{campaign_id}.lock")))
    }

    /// The right to run, land or cancel `campaign_id`. Refused at once, naming
    /// the process, when another one holds it.
    pub fn run(repo: &Path, campaign_id: &str) -> Result<Self, CommandError> {
        let path = Self::run_path(repo, campaign_id)?;
        let Some(mut lock) = acquire(&path, false)? else {
            let holder = read_holder_pid(&path)
                .map(|pid| format!(" (PID {pid})"))
                .unwrap_or_default();
            return Err(CommandError::plain(format!(
                "Campaign '{campaign_id}' is already running or landing in another process{holder}."
            )));
        };
        // Only names the holder in the refusal above; the lock is the file's.
        let _ = lock
            .file
            .set_len(0)
            .and_then(|()| lock.file.seek(SeekFrom::Start(0)).map(|_| ()))
            .and_then(|()| writeln!(lock.file, "{}", std::process::id()))
            .and_then(|()| lock.file.flush());
        Ok(lock)
    }

    /// Waits for the right to change the campaigns' files of `repo`.
    pub(crate) fn state(repo: &Path) -> Result<Self, CommandError> {
        let path = lock_dir(repo)?.join("campaign-state.lock");
        acquire(&path, true)?.ok_or_else(|| {
            CommandError::plain(format!(
                "another process keeps the campaigns locked ({})",
                path.display()
            ))
        })
    }
}

fn lock_dir(repo: &Path) -> Result<PathBuf, CommandError> {
    let dir = resolve_git_common_dir(repo)?.join("gitpulse");
    ensure_private_dir(&dir).map_err(CommandError::plain)?;
    Ok(dir)
}

fn read_holder_pid(path: &Path) -> Option<u32> {
    let mut text = String::new();
    File::open(path)
        .ok()?
        .take(MAX_LOCK_RECORD_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    text.lines().next()?.trim().parse().ok()
}

/// `None` when another holder has it and `wait` is off, or outlasts the wait.
#[cfg(unix)]
fn acquire(path: &Path, wait: bool) -> Result<Option<CampaignFileLock>, CommandError> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(|e| CommandError::plain(format!("open campaign lock {}: {e}", path.display())))?;
    let flags = if wait {
        libc::LOCK_EX
    } else {
        libc::LOCK_EX | libc::LOCK_NB
    };
    loop {
        // SAFETY: `file` owns a valid descriptor for the duration of this call.
        if unsafe { libc::flock(file.as_raw_fd(), flags) } == 0 {
            return Ok(Some(CampaignFileLock { file }));
        }
        let err = std::io::Error::last_os_error();
        match err.kind() {
            std::io::ErrorKind::WouldBlock if !wait => return Ok(None),
            std::io::ErrorKind::Interrupted => continue,
            _ => {
                return Err(CommandError::plain(format!(
                    "lock campaign file {}: {err}",
                    path.display()
                )));
            }
        }
    }
}

/// `None` when another holder has it and `wait` is off, or outlasts the wait.
#[cfg(windows)]
fn acquire(path: &Path, wait: bool) -> Result<Option<CampaignFileLock>, CommandError> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    let began = std::time::Instant::now();
    loop {
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(FILE_SHARE_READ)
            .open(path);
        match opened {
            Ok(file) => return Ok(Some(CampaignFileLock { file })),
            // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION.
            Err(e) if matches!(e.raw_os_error(), Some(32 | 33)) => {
                if !wait || began.elapsed() >= STATE_WAIT {
                    return Ok(None);
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(e) => {
                return Err(CommandError::plain(format!(
                    "open campaign lock {}: {e}",
                    path.display()
                )));
            }
        }
    }
}
