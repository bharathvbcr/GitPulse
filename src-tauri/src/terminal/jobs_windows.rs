//! Stopping the processes of a Windows terminal session that is closing.
//!
//! Each Windows PTY session assigns its spawned shell to a kill-on-close Job
//! Object without breakaway (see `crate::procguard::PtyJob`). On an active
//! close, the caller stops the shell, drops the `child` mutex, and calls
//! [`wait_for_exit`] to give processes in the job up to `super::HANGUP_GRACE`
//! to exit cleanly while polling `active_processes()`. Any stragglers still in
//! the job when the grace window expires are terminated via
//! [`kill_stragglers`] (`TerminateJobObject`).

use crate::procguard::PtyJob;
use std::io;
use std::thread;
use std::time::{Duration, Instant};

/// How often the session Job Object's active process count is polled during
/// the grace window.
const POLL: Duration = Duration::from_millis(20);

/// Waits up to `grace` for every process in `job` to exit. Returns `true` as
/// soon as `job.active_processes()` reaches `0`, or `false` if processes
/// remain when `grace` expires (or if the job cannot be queried).
pub(super) fn wait_for_exit(job: &PtyJob, grace: Duration) -> bool {
    wait_for_exit_with(grace, || job.active_processes())
}

fn wait_for_exit_with(grace: Duration, mut active_count: impl FnMut() -> io::Result<u32>) -> bool {
    let deadline = Instant::now() + grace;
    loop {
        match active_count() {
            Ok(0) => return true,
            Ok(_) => {}
            Err(error) => {
                log::warn!(
                    target: "terminal",
                    "could not query terminal job object membership: {error}"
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

/// Terminates any processes still active in `job`.
pub(super) fn kill_stragglers(job: &PtyJob) {
    if matches!(job.active_processes(), Ok(0)) {
        return;
    }
    if let Err(error) = job.terminate(1) {
        log::warn!(
            target: "terminal",
            "could not terminate remaining processes in terminal job object: {error}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn wait_for_exit_returns_early_when_job_empties() {
        let polls = AtomicUsize::new(0);
        let started = Instant::now();
        let done = wait_for_exit_with(Duration::from_secs(5), || {
            let n = polls.fetch_add(1, Ordering::SeqCst);
            Ok(if n < 3 { 2 } else { 0 })
        });
        assert!(done);
        assert_eq!(polls.load(Ordering::SeqCst), 4);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn wait_for_exit_honors_grace_when_processes_remain() {
        let grace = Duration::from_millis(120);
        let started = Instant::now();
        let done = wait_for_exit_with(grace, || Ok(1));
        assert!(!done);
        assert!(started.elapsed() >= grace);
    }

    #[test]
    fn wait_for_exit_returns_false_immediately_on_query_error() {
        let polls = AtomicUsize::new(0);
        let done = wait_for_exit_with(Duration::from_secs(5), || {
            polls.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::other("query failed"))
        });
        assert!(!done);
        assert_eq!(polls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn wait_for_exit_with_zero_grace_checks_once() {
        let polls = AtomicUsize::new(0);
        let done = wait_for_exit_with(Duration::ZERO, || {
            polls.fetch_add(1, Ordering::SeqCst);
            Ok(0)
        });
        assert!(done);
        assert_eq!(polls.load(Ordering::SeqCst), 1);

        let polls = AtomicUsize::new(0);
        let done = wait_for_exit_with(Duration::ZERO, || {
            polls.fetch_add(1, Ordering::SeqCst);
            Ok(1)
        });
        assert!(!done);
        assert_eq!(polls.load(Ordering::SeqCst), 1);
    }
}
