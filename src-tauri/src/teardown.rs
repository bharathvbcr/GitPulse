// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

/// How long terminal shutdown may take before the sweep goes ahead without it.
/// A PTY close waits out the hangup grace and a reap, all sessions at once;
/// this is only the bound on a wedged one.
pub const TERMINAL_DEADLINE: Duration = Duration::from_secs(8);

/// Stops everything this process started, once. A second caller (a signal
/// during a normal quit) waits for the first rather than racing it.
///
/// `hosts` begins what has to be asked of other computers, which needs new
/// processes; what it answers waits for them, briefly, just before the sweep
/// that refuses every one.
pub fn run<W: FnOnce()>(terminals: &TerminalSessions, hosts: impl FnOnce() -> W) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // First: a quit has begun. Recorded now, not when teardown ends, because
        // a terminal wait or a procguard hook that wedges and is then killed
        // was still a quit somebody asked for, not a crash.
        crate::logging::crash::mark_clean_exit();
        // Asked early, so a clone has the rest of the teardown to remove its
        // staging directory before the sweep kills its git. Here and not in
        // `steps`, which tests run beside other tests' clones.
        let clones = crate::engine::GitWriter::cancel_all_clones();
        if clones > 0 {
            log::info!(target: "shutdown", "asked {clones} running clone(s) to stop");
        }
        steps_after(terminals, TERMINAL_DEADLINE, hosts, || {
            let sweep = crate::procguard::reap_all(crate::procguard::CHILD_GRACE);
            if sweep.is_complete() {
                log::info!(target: "shutdown", "{}", sweep.describe());
            } else {
                log::warn!(target: "shutdown", "{}", sweep.describe());
            }
        });
    });
}

/// [`steps`], with `hosts` begun first, so they are asked while the rest is
/// torn down, and waited for before the sweep.
pub(crate) fn steps_after<W: FnOnce()>(
    terminals: &TerminalSessions,
    deadline: Duration,
    hosts: impl FnOnce() -> W,
    sweep: impl FnOnce(),
) {
    let hosts_answered = hosts();
    steps(terminals, deadline, || {
        hosts_answered();
        sweep();
    });
}

/// The teardown with the procguard sweep injected, so a test can exercise the
/// order without sweeping every child the test process owns.
pub(crate) fn steps(terminals: &TerminalSessions, deadline: Duration, sweep: impl FnOnce()) {
    // First: a launch from here on must wait for this process to be gone and
    // take over, not hand its request to one that is leaving.
    #[cfg(all(target_os = "macos", feature = "gui"))]
    crate::desktop::launch::shutdown();
    // Before anything that can stall, so a hung terminal shutdown cannot lose it.
    crate::logging::performance::flush();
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
    // Drain and commit any queued per-repo ledger batches before exit so no
    // buffered events are lost.
    crate::ledger::flush_all();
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
