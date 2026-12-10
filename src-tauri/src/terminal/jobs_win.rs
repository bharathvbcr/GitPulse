//! Stopping the jobs of a Windows terminal session that is being closed.
//!
//! Mirror of [`super::jobs`] for Windows ConPTY sessions backed by a strict
//! kill-on-close [`crate::procguard::PtyJob`]:
//!
//! 1. [`wait_for_exit`], with no shell lock held: poll the Job Object's active
//!    process count up to [`super::HANGUP_GRACE`], returning early as soon as
//!    every member has exited.
//! 2. [`terminate_remaining`]: call `TerminateJobObject` on any members still
//!    standing (stubborn console clients or detached descendants).

use crate::procguard::PtyJob;
use std::thread;
use std::time::{Duration, Instant};

/// How often the Job Object's active process count is polled during the grace
/// window. Matches Unix's `jobs::POLL`.
const POLL: Duration = Duration::from_millis(20);

/// Waits up to `grace` for every process in `job` to exit.
///
/// Returns `true` when no active processes remain (or when the session is
/// uncontained), and `false` if `grace` expires or the job cannot be queried
/// (so the caller escalates to [`terminate_remaining`]).
pub(super) fn wait_for_exit(job: &PtyJob, grace: Duration) -> bool {
    if !job.is_contained() {
        return true;
    }
    let deadline = Instant::now() + grace;
    loop {
        match job.has_active_processes() {
            Ok(false) => return true,
            Ok(true) => {}
            Err(error) => {
                log::warn!(
                    target: "terminal",
                    "could not query Windows terminal job object: {error}"
                );
                return false;
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        thread::sleep(POLL.min(deadline.saturating_duration_since(now)));
    }
}

/// Terminates every remaining process in `job` via `TerminateJobObject`.
///
/// Idempotent: if the job is uncontained or was already terminated, this is a
/// no-op.
pub(super) fn terminate_remaining(job: &PtyJob) {
    if !job.is_contained() {
        return;
    }
    if let Err(error) = job.terminate(1) {
        log::warn!(
            target: "terminal",
            "could not terminate remaining Windows terminal job members: {error}"
        );
    }
}
