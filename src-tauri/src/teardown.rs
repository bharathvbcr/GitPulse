//! The one teardown every way out of the app runs.
//!
//! Quitting from the menu, the Dock or a logout ends in `RunEvent::Exit`; a
//! `kill` or a hangup ends in procguard's signal watcher. Before this, the
//! first stopped the terminals and never swept procguard's children, and the
//! second swept the children and never stopped the terminals — so a `git
//! fetch` outlived a Cmd-Q, and a SIGTERM left every task run "running" with
//! the exit code lost. Both now call [`run`].

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use crate::terminal::{
    self, KillOrigin, KillOutcome, TerminalContext, TerminalListing, TerminalSessions,
};

/// How long terminal shutdown may take before the sweep goes ahead without it.
/// A PTY close waits out the hangup grace and a reap, all sessions at once;
/// this is only the bound on a wedged one.
pub const TERMINAL_DEADLINE: Duration = Duration::from_secs(8);

/// Strict subset of [`TERMINAL_DEADLINE`] allotted to sweeping provably idle
/// plain shells before disconnecting on "Quit and Leave Running". Exceeding
/// this budget stops the sweep immediately so desktop quit latency never
/// degrades.
pub const IDLE_SWEEP_BUDGET: Duration = Duration::from_secs(2);

/// Stops everything this process started, once. A second caller (a signal
/// during a normal quit) waits for the first rather than racing it.
pub fn run(terminals: &TerminalSessions) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // First: a quit has begun. Recorded now, not when teardown ends, because
        // a terminal wait or a procguard hook that wedges and is then killed
        // was still a quit somebody asked for, not a crash.
        crate::logging::crash::mark_clean_exit();
        steps(terminals, TERMINAL_DEADLINE, || {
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
        let sweep_budget = IDLE_SWEEP_BUDGET.min(deadline);
        let swept = sweep_idle_shells_within(terminals, sweep_budget);
        terminals.disconnect_host();
        log::info!(
            target: "terminal",
            "quitting with remaining terminals left running in the terminal host (swept {swept} idle shell(s))"
        );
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

/// Whether a live session is eligible for the pre-disconnect idle shell sweep:
/// an unprotected, non-ending plain shell (never an agent or tracked task run).
fn is_idle_sweep_candidate(listing: &TerminalListing) -> bool {
    listing.launcher.is_none() && listing.run_id.is_none() && !listing.protected && !listing.ending
}

/// Whether a session context positively proves an idle shell: no foreground
/// command and no background/stopped jobs. Unknown fields fail closed.
fn is_provably_idle_context(context: &TerminalContext) -> bool {
    context.busy == Some(false) && context.jobs == Some(false)
}

/// Sweeps provably idle unprotected plain shells before disconnecting from the
/// terminal host, strictly bounded by `budget`. Fails closed on any unreadable
/// context, error, or timeout.
fn sweep_idle_shells_within(terminals: &TerminalSessions, budget: Duration) -> usize {
    let list_state = terminals.clone();
    let ctx_state = terminals.clone();
    let kill_state = terminals.clone();
    sweep_idle_shells_with(
        budget,
        move || terminal::list_sessions(&list_state),
        move |id| terminal::session_context(&ctx_state, id),
        move |id, origin| terminal::kill_session(&kill_state, id, origin),
    )
}

/// Testable core of [`sweep_idle_shells_within`], with session listing, context
/// inspection, and kill injected so unit tests can exercise filtering,
/// fail-closed behaviour, and timeout bounds deterministically.
pub(crate) fn sweep_idle_shells_with<L, C, K>(
    budget: Duration,
    list: L,
    context: C,
    kill: K,
) -> usize
where
    L: FnOnce() -> Result<Vec<TerminalListing>, String> + Send + 'static,
    C: Fn(&str) -> Result<TerminalContext, String> + Send + 'static,
    K: Fn(&str, KillOrigin) -> Result<KillOutcome, String> + Send + 'static,
{
    if budget.is_zero() {
        return 0;
    }
    let stop = Arc::new(AtomicBool::new(false));
    let swept = Arc::new(AtomicUsize::new(0));
    let (done, finished) = mpsc::channel();
    let worker_stop = stop.clone();
    let worker_swept = swept.clone();
    let deadline = Instant::now() + budget;
    let spawned = thread::Builder::new()
        .name("terminal-idle-sweep".into())
        .spawn(move || {
            let expired = || worker_stop.load(Ordering::Acquire) || Instant::now() >= deadline;
            if expired() {
                let _ = done.send(());
                return;
            }
            let listings = match list() {
                Ok(listings) => listings,
                Err(error) => {
                    log::warn!(
                        target: "terminal",
                        "idle shell teardown sweep skipped: could not list sessions: {error}"
                    );
                    let _ = done.send(());
                    return;
                }
            };
            for listing in listings.into_iter().filter(is_idle_sweep_candidate) {
                if expired() {
                    break;
                }
                match context(&listing.id) {
                    Ok(ctx) if is_provably_idle_context(&ctx) => {
                        if expired() {
                            break;
                        }
                        match kill(&listing.id, KillOrigin::IdleReaper) {
                            Ok(KillOutcome::Killed) => {
                                worker_swept.fetch_add(1, Ordering::Relaxed);
                            }
                            Ok(KillOutcome::SkippedProtected) => {}
                            Err(error) => {
                                log::warn!(
                                    target: "terminal",
                                    "idle shell teardown sweep could not close session {}: {error}",
                                    listing.id
                                );
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        log::debug!(
                            target: "terminal",
                            "idle shell teardown sweep skipping session {}: context unreadable: {error}",
                            listing.id
                        );
                    }
                }
            }
            let _ = done.send(());
        });
    match spawned {
        Ok(_) => match finished.recv_timeout(budget) {
            Ok(()) => swept.load(Ordering::Acquire),
            Err(_) => {
                stop.store(true, Ordering::Release);
                log::warn!(
                    target: "terminal",
                    "idle shell teardown sweep exceeded {budget:?}; disconnecting"
                );
                swept.load(Ordering::Acquire)
            }
        },
        Err(error) => {
            log::warn!(
                target: "terminal",
                "idle shell teardown sweep did not start: {error}"
            );
            0
        }
    }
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
    use std::sync::Mutex;

    fn listing(id: &str) -> TerminalListing {
        TerminalListing {
            id: id.into(),
            shell: "/bin/zsh".into(),
            cwd: "/repo".into(),
            repo: "/repo".into(),
            launcher: None,
            run_id: None,
            detached: false,
            ending: false,
            parent_session_id: None,
            title: None,
            name: None,
            quiet_ms: Some(1_000),
            protected: false,
            isolation: None,
        }
    }

    fn context(busy: Option<bool>, jobs: Option<bool>) -> TerminalContext {
        TerminalContext {
            process: Some("zsh".into()),
            agent: None,
            busy,
            jobs,
            cwd: Some("/repo".into()),
            repo_dir: Some(String::new()),
        }
    }

    #[test]
    fn sweep_closes_only_provably_idle_unprotected_plain_shells() {
        let mut agent = listing("term-agent");
        agent.launcher = Some("claude".into());

        let mut task_run = listing("term-task");
        task_run.run_id = Some("run-1".into());

        let mut protected = listing("term-protected");
        protected.protected = true;

        let mut ending = listing("term-ending");
        ending.ending = true;

        let listings = vec![
            listing("term-idle-1"),
            listing("term-busy"),
            listing("term-bg-job"),
            listing("term-unknown-busy"),
            listing("term-unknown-jobs"),
            listing("term-ctx-err"),
            agent,
            task_run,
            protected,
            ending,
            listing("term-idle-2"),
        ];

        let inspected = Arc::new(Mutex::new(Vec::<String>::new()));
        let killed = Arc::new(Mutex::new(Vec::<(String, KillOrigin)>::new()));
        let inspected_c = inspected.clone();
        let killed_c = killed.clone();

        let swept = sweep_idle_shells_with(
            Duration::from_secs(2),
            move || Ok(listings),
            move |id| {
                inspected_c.lock().unwrap().push(id.to_owned());
                match id {
                    "term-idle-1" | "term-idle-2" => Ok(context(Some(false), Some(false))),
                    "term-busy" => Ok(context(Some(true), Some(false))),
                    "term-bg-job" => Ok(context(Some(false), Some(true))),
                    "term-unknown-busy" => Ok(context(None, Some(false))),
                    "term-unknown-jobs" => Ok(context(Some(false), None)),
                    "term-ctx-err" => Err("context failed".into()),
                    other => panic!("unexpected inspection of non-candidate {other}"),
                }
            },
            move |id, origin| {
                killed_c.lock().unwrap().push((id.to_owned(), origin));
                Ok(KillOutcome::Killed)
            },
        );

        assert_eq!(swept, 2);
        let killed_list = killed.lock().unwrap().clone();
        assert_eq!(
            killed_list,
            vec![
                ("term-idle-1".to_owned(), KillOrigin::IdleReaper),
                ("term-idle-2".to_owned(), KillOrigin::IdleReaper),
            ]
        );
        let inspected_list = inspected.lock().unwrap().clone();
        assert!(!inspected_list.contains(&"term-agent".to_owned()));
        assert!(!inspected_list.contains(&"term-task".to_owned()));
        assert!(!inspected_list.contains(&"term-protected".to_owned()));
        assert!(!inspected_list.contains(&"term-ending".to_owned()));
    }

    #[test]
    fn sweep_stops_promptly_when_context_exceeds_budget_without_killing_unverified_sessions() {
        let listings = vec![listing("term-slow"), listing("term-after")];
        let killed = Arc::new(Mutex::new(Vec::<String>::new()));
        let killed_c = killed.clone();
        let started = Instant::now();

        let swept = sweep_idle_shells_with(
            Duration::from_millis(80),
            move || Ok(listings),
            move |id| {
                if id == "term-slow" {
                    thread::sleep(Duration::from_millis(250));
                }
                Ok(context(Some(false), Some(false)))
            },
            move |id, _origin| {
                killed_c.lock().unwrap().push(id.to_owned());
                Ok(KillOutcome::Killed)
            },
        );

        let elapsed = started.elapsed();
        assert_eq!(swept, 0);
        assert!(
            elapsed < Duration::from_millis(200),
            "sweep must return promptly at budget, took {elapsed:?}"
        );
        // Wait for the background thread to wake up and confirm it honored the
        // stop flag without killing either session.
        thread::sleep(Duration::from_millis(250));
        assert!(
            killed.lock().unwrap().is_empty(),
            "expired sweep must not kill sessions after budget: {:?}",
            killed.lock().unwrap()
        );
    }

    #[test]
    fn sweep_fails_closed_when_listing_errors() {
        let swept = sweep_idle_shells_with(
            Duration::from_secs(1),
            || Err("host unreachable".into()),
            |_| unreachable!("context should not be called"),
            |_, _| unreachable!("kill should not be called"),
        );
        assert_eq!(swept, 0);
    }

    #[test]
    fn idle_sweep_budget_is_a_strict_subset_of_terminal_deadline() {
        assert!(IDLE_SWEEP_BUDGET < TERMINAL_DEADLINE);
    }
}
