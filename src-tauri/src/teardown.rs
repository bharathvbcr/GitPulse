//! The one teardown every way out of the app runs.
//!
//! Quitting from the menu, the Dock or a logout ends in `RunEvent::Exit`; a
//! `kill` or a hangup ends in procguard's signal watcher. Before this, the
//! first stopped the terminals and never swept procguard's children, and the
//! second swept the children and never stopped the terminals — so a `git
//! fetch` outlived a Cmd-Q, and a SIGTERM left every task run "running" with
//! the exit code lost. Both now call [`run`].

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::terminal::{self, TerminalSessions};
use crate::watcher::WatcherState;

/// How long terminal shutdown may take before the sweep goes ahead without it.
/// A PTY close waits out the hangup grace and a reap, all sessions at once;
/// this is only the bound on a wedged one.
pub const TERMINAL_DEADLINE: Duration = Duration::from_secs(8);

/// Stops everything this process started, once. A second caller (a signal
/// during a normal quit) waits for the first rather than racing it.
pub fn run(terminals: &TerminalSessions, watchers: &WatcherState) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // First: a quit has begun. Recorded now, not when teardown ends, because
        // a terminal wait or a procguard hook that wedges and is then killed
        // was still a quit somebody asked for, not a crash.
        crate::logging::crash::mark_clean_exit();
        steps_with_watchers(terminals, Some(watchers), TERMINAL_DEADLINE, || {
            let sweep = crate::procguard::reap_all(crate::procguard::CHILD_GRACE);
            if sweep.is_complete() {
                log::info!(target: "shutdown", "{}", sweep.describe());
            } else {
                log::warn!(target: "shutdown", "{}", sweep.describe());
            }
        });
    });
}

/// The teardown with the procguard sweep injected, so a test can exercise the
/// order without sweeping every child the test process owns.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn steps(terminals: &TerminalSessions, deadline: Duration, sweep: impl FnOnce()) {
    steps_with_watchers(terminals, None, deadline, sweep);
}

/// [`steps`] with an explicit [`WatcherState`] so teardown retires all tab and
/// scan watchers before stopping terminals and child processes.
pub(crate) fn steps_with_watchers(
    terminals: &TerminalSessions,
    watchers: Option<&WatcherState>,
    deadline: Duration,
    sweep: impl FnOnce(),
) {
    // First: a launch from here on must wait for this process to be gone and
    // take over, not hand its request to one that is leaving.
    #[cfg(all(target_os = "macos", feature = "gui"))]
    crate::desktop::launch::shutdown();
    // Before anything that can stall, so a hung terminal shutdown cannot lose it.
    crate::logging::performance::flush();
    // Stop all native repository watchers and scan watches first so late watch
    // requests are rejected and no watch threads or OS directory handles
    // outlive application exit (bounded by the 3-second retirement deadline).
    if let Some(watchers) = watchers {
        if let Err(error) = watchers.shutdown_all() {
            log::warn!(target: "watcher", "watcher shutdown incomplete: {error}");
        }
    }
    crate::watcher::scan_watch::shutdown();
    // Anything the pressure relief stopped or slowed is continued and put back
    // before the terminals are closed: a hangup sent to a stopped process
    // stays pending until it is continued, and a terminal that "closed" would
    // leave a build frozen with nothing left to resume it.
    crate::desktop::awake::shutdown();
    crate::sysload::relief::shutdown();
    close_terminals_within(terminals, deadline);
    // Restore any agent child processes placed into OS background throttle and
    // remove `<config>/steward/active.json` before stopping Manvi workers.
    crate::harness::steward::shutdown();
    // Managed runs in a hosted Manvi are stopped or left as the quit chose
    // (an exit nobody was asked about leaves them, like the terminals'), and
    // the connection to it is closed. Never the server: it is not procguard's
    // child, so the sweep below does not reach it either.
    crate::harness::sidecar::settle_hosted_for_exit();
    // The sidecar is asked to finish (it closes its runs) before the sweep
    // would kill it outright; the call gives up on its own after ~1.2 s.
    crate::harness::sidecar::shutdown();
    sweep();
}

/// The terminals' part of every exit: stop them, or — when a terminal host
/// holds them and the quit did not choose to stop them (a crash, a signal, or
/// "Quit and leave them running") — let the host go with every session still
/// running, for the next launch to find.
pub fn close_terminals(terminals: &TerminalSessions) {
    close_terminals_within(terminals, TERMINAL_DEADLINE);
}

fn close_terminals_within(terminals: &TerminalSessions, deadline: Duration) {
    if terminals.leaves_sessions_running() {
        terminals.disconnect_host();
        log::info!(target: "terminal", "quitting with every terminal left running in the terminal host");
        return;
    }
    // Durable ledger contract (S2-03): persist AppQuit synchronously BEFORE
    // SIGHUP stops any child PTYs so reader-thread exit delivery never
    // overwrites AppQuit as ExitedSignal or ExitedClean.
    let marked = terminals.mark_app_quit_sessions();
    if marked > 0 {
        log::info!(target: "terminal", "recorded app_quit for {marked} running session(s) before terminal shutdown");
    }
    stop_terminals(terminals, deadline);
    // Nothing is left to hold the connection for; the next launch must not
    // find a host still talking to an app that is leaving.
    terminals.disconnect_host();
}

fn stop_terminals(terminals: &TerminalSessions, deadline: Duration) {
    let (done, finished) = mpsc::channel();
    let terminals = terminals.clone();
    let spawned = thread::Builder::new()
        .name("terminal-shutdown".into())
        .spawn(move || {
            let _ = done.send(terminal::shutdown_sessions(&terminals));
        });
    match spawned {
        Ok(_) => match finished.recv_timeout(deadline) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                log::warn!(target: "terminal", "terminal shutdown incomplete: {error}")
            }
            Err(_) => {
                log::warn!(target: "terminal", "terminal shutdown did not finish in {deadline:?}")
            }
        },
        Err(error) => log::warn!(target: "terminal", "terminal shutdown did not start: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watcher::{start_watch_observed, WatcherLifecycleState, WatcherState};
    use std::time::Instant;

    #[test]
    fn steps_with_watchers_shuts_down_watchers_and_blocks_late_creation() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_support::git_in(dir.path(), &["init", "-b", "main", "."]);
        crate::test_support::trust_repo(dir.path());
        let repo_path = dir
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();

        let terminals = TerminalSessions::default();
        let watchers = WatcherState::default();
        start_watch_observed(&watchers, repo_path.clone(), |_| {}, |_| {}).unwrap();
        assert_eq!(watchers.watched_roots(), vec![repo_path.clone()]);

        let started = Instant::now();
        let mut swept = false;
        steps_with_watchers(&terminals, Some(&watchers), Duration::from_secs(3), || {
            swept = true;
        });
        assert!(swept);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "teardown watcher shutdown exceeded 3-second budget"
        );
        assert_eq!(
            watchers.lifecycle_state(),
            WatcherLifecycleState::ShuttingDown
        );
        assert!(watchers.watched_roots().is_empty());

        // Late watch creation after teardown must not register a new session.
        start_watch_observed(&watchers, repo_path, |_| {}, |_| {}).unwrap();
        assert!(watchers.watched_roots().is_empty());
    }
}
