// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The one owner of "may GitPulse quit now?".
//!
//! Every way to quit reaches [`begin`]: the status menu's Quit item, the main
//! window's close button, Tauri's `ExitRequested`, and AppKit's own requests
//! (Cmd-Q, Dock → Quit, a Quit Apple event, logout) through `terminate`.
//! Once the frontend has installed its listener and armed the gate, a quit is
//! handed to it for confirmation: running Git actions, in-flight saves and
//! unsaved editor drafts are only known there.
//!
//! The frontend must acknowledge a request within [`ACK_DEADLINE`]. A page
//! that crashed, is reloading, or is wedged never does, and the quit then
//! proceeds rather than leaving Force Quit as the only way out. After the
//! acknowledgement there is no timer: a person deciding whether to keep
//! their edits may take as long as they like.
//!
//! AppKit's requests are answered `NSTerminateLater` and replied to exactly
//! once, so an approved quit leaves through AppKit's own `terminate:` path
//! and a logout waits for the answer instead of being refused.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde::Deserialize;
use tauri::{AppHandle, Emitter, Manager, Runtime};

use super::{reveal_main, DesktopState, EXIT_REQUESTED_EVENT};

/// How long the frontend has to say it received a quit request.
pub const ACK_DEADLINE: Duration = Duration::from_secs(3);

/// Where a quit request came from, which decides how it is finally answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// AppKit asked `applicationShouldTerminate:` and waits for a reply.
    AppKit,
    /// GitPulse's own surfaces; an approved quit calls `AppHandle::exit`.
    Internal,
}

/// What the caller of [`begin`] must do now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Begin {
    /// Nobody can confirm a quit: let it happen.
    Proceed,
    /// The frontend was asked; the answer arrives later.
    Deferred,
    /// A request is already waiting for the frontend; hold this one.
    AlreadyPending,
}

/// The frontend's answers to a quit request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitAnswer {
    /// The request reached the listener; stop the acknowledgement deadline.
    Seen,
    /// The person chose to keep working.
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pending {
    id: u64,
    pub origin: Origin,
    acked: bool,
}

/// The quit state, free of any app handle so every transition is testable.
#[derive(Default)]
pub struct ExitGate {
    armed: AtomicBool,
    next_id: AtomicU64,
    pending: Mutex<Option<Pending>>,
}

impl ExitGate {
    /// The frontend's listener exists: quits are confirmed from now on.
    pub fn arm(&self) {
        self.armed.store(true, Ordering::Release);
    }

    pub fn is_armed(&self) -> bool {
        self.armed.load(Ordering::Acquire)
    }

    /// The page that listens is gone (reload or crash). Returns the request it
    /// can no longer answer, if any, so the caller can settle it.
    pub fn disarm(&self) -> Option<Pending> {
        self.armed.store(false, Ordering::Release);
        self.slot().take()
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Option<Pending>> {
        // A panic while holding this lock must not wedge every later quit.
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Opens a request, or says why none was opened. The id names the request
    /// so a late deadline cannot settle a newer one.
    pub fn open(&self, origin: Origin) -> (Begin, Option<u64>) {
        if !self.is_armed() {
            return (Begin::Proceed, None);
        }
        let mut slot = self.slot();
        if slot.is_some() {
            return (Begin::AlreadyPending, None);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        *slot = Some(Pending {
            id,
            origin,
            acked: false,
        });
        (Begin::Deferred, Some(id))
    }

    /// Records the frontend's acknowledgement. Returns whether a request was
    /// waiting for it.
    pub fn acknowledge(&self) -> bool {
        match self.slot().as_mut() {
            Some(pending) => {
                pending.acked = true;
                true
            }
            None => false,
        }
    }

    /// Takes the open request for its final answer. Taken exactly once: a
    /// second answer finds nothing to settle.
    pub fn take(&self) -> Option<Pending> {
        self.slot().take()
    }

    /// Takes the open request for an approved quit and runs `apply` (the
    /// choices made for that quit) before the slot is released. A quit request
    /// arriving meanwhile waits on the slot, then finds it empty: it can no
    /// longer be held behind the request being approved, which is what made it
    /// discard the choices `apply` had just set.
    pub fn take_approved(&self, apply: impl FnOnce()) -> Option<Pending> {
        let mut slot = self.slot();
        let pending = slot.take();
        apply();
        pending
    }

    /// Takes request `id` only if it is still open and unacknowledged.
    pub fn expire(&self, id: u64) -> Option<Pending> {
        let mut slot = self.slot();
        match *slot {
            Some(pending) if pending.id == id && !pending.acked => slot.take(),
            _ => None,
        }
    }
}

/// Hands a quit to the frontend's confirmation. Returns whether it was handed
/// on: a request nobody received must not hold the app open waiting for it.
fn request_exit_confirmation<R: Runtime>(app: &AppHandle<R>) -> bool {
    if let Err(error) = reveal_main(app) {
        log::warn!(target: "desktop", "Could not reveal quit confirmation: {error}");
    }
    match app.emit(EXIT_REQUESTED_EVENT, ()) {
        Ok(()) => true,
        Err(error) => {
            log::warn!(target: "desktop", "exit-request emit failed: {error}");
            false
        }
    }
}

static AWAKE_QUIT_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// Restores per-quit exit choices to their safe "leave running" defaults so a
/// later unhandled exit or signal does not inherit a `stop` choice from a quit
/// that was held, cancelled, or refused.
pub(crate) fn reset_quit_choices<R: Runtime>(app: &AppHandle<R>) {
    crate::harness::hosted::reset_exit_choice();
    if let Some(sessions) = app.try_state::<crate::terminal::TerminalSessions>() {
        sessions.set_leave_running(true);
    }
}

fn complete_quit_decision<R: Runtime>(
    app: &AppHandle<R>,
    origin: Origin,
    approve: bool,
    awake_refused: bool,
) {
    if !approve {
        reset_quit_choices(app);
        if awake_refused {
            let _ = super::deliver_to_main(app, "awake-open-settings", "awake", true);
        }
    }
    match origin {
        Origin::Internal => {
            if approve {
                app.exit(0);
            }
        }
        Origin::AppKit => reply_to_appkit(app, approve),
    }
}

fn spawn_awake_quit_cleanup<R: Runtime>(app: &AppHandle<R>, origin: Origin) -> Result<(), String> {
    if AWAKE_QUIT_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err("awake quit cleanup already running".into());
    }
    let app_clone = app.clone();
    let spawned = crate::supervisor::spawn_once(
        "awake-quit-cleanup",
        "awake quit cleanup",
        move || {
            let approved = super::awake::prepare_for_quit();
            AWAKE_QUIT_IN_FLIGHT.store(false, Ordering::Release);
            if !approved {
                log::warn!(
                    target: "awake",
                    "Refusing quit because Keep Awake cleanup is incomplete or a privileged command is still running"
                );
            }
            complete_quit_decision(&app_clone, origin, approved, !approved);
        },
    );
    if let Err(err) = spawned {
        AWAKE_QUIT_IN_FLIGHT.store(false, Ordering::Release);
        return Err(err.to_string());
    }
    Ok(())
}

fn finalize_with_awake_gate<R: Runtime>(app: &AppHandle<R>, origin: Origin) -> Begin {
    if !super::awake::needs_quit_cleanup() {
        return Begin::Proceed;
    }
    if AWAKE_QUIT_IN_FLIGHT.load(Ordering::Acquire) {
        return Begin::AlreadyPending;
    }
    match spawn_awake_quit_cleanup(app, origin) {
        Ok(()) => Begin::Deferred,
        Err(_) => {
            // If we cannot spawn a cleanup worker, fall back synchronously.
            if super::awake::prepare_for_quit() {
                Begin::Proceed
            } else {
                log::warn!(
                    target: "awake",
                    "Refusing quit because Keep Awake cleanup is incomplete or a privileged command is still running"
                );
                reset_quit_choices(app);
                let _ = super::deliver_to_main(app, "awake-open-settings", "awake", true);
                Begin::AlreadyPending
            }
        }
    }
}

/// Routes a quit request. See [`Begin`] for what the caller does next.
pub fn begin<R: Runtime>(app: &AppHandle<R>, origin: Origin) -> Begin {
    let gate = &app.state::<DesktopState>().exit;
    let (outcome, id) = gate.open(origin);
    let Some(id) = id else {
        if outcome == Begin::AlreadyPending {
            // Show the confirmation that is already waiting.
            if let Err(error) = reveal_main(app) {
                log::warn!(target: "desktop", "Could not reveal quit confirmation: {error}");
            }
            return Begin::AlreadyPending;
        }
        return finalize_with_awake_gate(app, origin);
    };
    if !request_exit_confirmation(app) {
        gate.take();
        return finalize_with_awake_gate(app, origin);
    }
    let deadline = app.clone();
    let spawned = crate::supervisor::spawn_once("exit-ack-deadline", "exit deadline", move || {
        std::thread::sleep(ACK_DEADLINE);
        let gate = &deadline.state::<DesktopState>().exit;
        if let Some(pending) = gate.expire(id) {
            log::warn!(
                target: "desktop",
                "the window did not acknowledge the quit within {}s; quitting",
                ACK_DEADLINE.as_secs()
            );
            settle(&deadline, pending, true);
        }
    });
    if let Err(error) = spawned {
        // Without a deadline an unanswered request could hold the app forever.
        log::warn!(target: "desktop", "exit deadline did not start ({error}); quitting");
        gate.take();
        return finalize_with_awake_gate(app, origin);
    }
    outcome
}

/// Gives a taken request its final answer.
pub fn settle<R: Runtime>(app: &AppHandle<R>, pending: Pending, approve: bool) {
    if approve && super::awake::needs_quit_cleanup() {
        if spawn_awake_quit_cleanup(app, pending.origin).is_ok() {
            return;
        }
        let ok = super::awake::prepare_for_quit();
        if !ok {
            log::warn!(
                target: "awake",
                "Refusing quit because Keep Awake cleanup is incomplete or a privileged command is still running"
            );
        }
        complete_quit_decision(app, pending.origin, ok, !ok);
        return;
    }
    complete_quit_decision(app, pending.origin, approve, false);
}

#[cfg(target_os = "macos")]
fn reply_to_appkit<R: Runtime>(app: &AppHandle<R>, approve: bool) {
    let replied = app.run_on_main_thread(move || super::terminate::reply(approve));
    if let Err(error) = replied {
        // The event loop is gone; nothing is left to keep alive.
        log::error!(target: "desktop", "could not answer AppKit's quit request: {error}");
        // A quit nobody can stop: it leaves without teardown, but it is not a crash.
        crate::logging::crash::mark_clean_exit();
        std::process::exit(0);
    }
}

#[cfg(not(target_os = "macos"))]
fn reply_to_appkit<R: Runtime>(app: &AppHandle<R>, approve: bool) {
    // AppKit requests exist only on macOS; treat one like an internal quit.
    if approve {
        app.exit(0);
    }
}

/// The listening page is gone. A request it had acknowledged was being
/// decided by a person who can no longer see it, so it is cancelled; one it
/// never saw is treated like an expired deadline and proceeds.
pub fn disarm<R: Runtime>(app: &AppHandle<R>, why: &str) {
    let gate = &app.state::<DesktopState>().exit;
    let was_armed = gate.is_armed();
    if let Some(pending) = gate.disarm() {
        let approve = !pending.acked;
        log::warn!(
            target: "desktop",
            "{why} while a quit was waiting; {}",
            if approve { "quitting" } else { "cancelled" }
        );
        settle(app, pending, approve);
    } else if was_armed {
        log::info!(target: "desktop", "{why}; quit confirmation disarmed until the page listens again");
    }
}

/// Completes a frontend-approved exit. `apply` records the choices made for
/// this quit; it runs once the open request is taken (see
/// [`ExitGate::take_approved`]), never while the request could still be held.
pub fn approve<R: Runtime>(app: &AppHandle<R>, apply: impl FnOnce()) {
    match app.state::<DesktopState>().exit.take_approved(apply) {
        Some(pending) => settle(app, pending, true),
        // No request is open: the frontend chose to quit on its own. An exit
        // code distinguishes this from an OS/user quit request.
        None => {
            if super::awake::needs_quit_cleanup() {
                if spawn_awake_quit_cleanup(app, Origin::Internal).is_err() {
                    if super::awake::prepare_for_quit() {
                        app.exit(0);
                    } else {
                        log::warn!(
                            target: "awake",
                            "Refusing quit because Keep Awake cleanup is incomplete or a privileged command is still running"
                        );
                        reset_quit_choices(app);
                        let _ = super::deliver_to_main(app, "awake-open-settings", "awake", true);
                    }
                }
                return;
            }
            app.exit(0);
        }
    }
}

/// Applies the frontend's acknowledgement or cancellation.
pub fn answer<R: Runtime>(app: &AppHandle<R>, answer: ExitAnswer) {
    let gate = &app.state::<DesktopState>().exit;
    match answer {
        ExitAnswer::Seen => {
            gate.acknowledge();
        }
        ExitAnswer::Cancel => {
            if let Some(pending) = gate.take() {
                settle(app, pending, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unarmed_gate_lets_every_quit_through_without_opening_a_request() {
        let gate = ExitGate::default();
        assert_eq!(gate.open(Origin::AppKit), (Begin::Proceed, None));
        assert!(gate.take().is_none());
        assert!(!gate.acknowledge(), "nothing to acknowledge");
    }

    #[test]
    fn one_request_at_a_time_and_each_is_answered_once() {
        let gate = ExitGate::default();
        gate.arm();
        let (first, id) = gate.open(Origin::AppKit);
        assert_eq!(first, Begin::Deferred);
        assert_eq!(
            gate.open(Origin::Internal),
            (Begin::AlreadyPending, None),
            "a second quit must not open a second request"
        );
        let taken = gate.take().expect("the open request");
        assert_eq!(taken.origin, Origin::AppKit);
        assert!(gate.take().is_none(), "a request is answered exactly once");
        assert!(
            gate.expire(id.unwrap()).is_none(),
            "a late deadline settles nothing"
        );
    }

    /// The choices for an approved quit are applied once its request is taken.
    /// Applied first, a code-less quit arriving in between is held behind the
    /// request (`AlreadyPending`), which discards the choices just applied.
    #[test]
    fn a_quit_arriving_while_an_approval_applies_its_choices_is_not_held_behind_it() {
        use std::sync::{mpsc, Arc};
        let gate = Arc::new(ExitGate::default());
        gate.arm();
        assert_eq!(gate.open(Origin::Internal).0, Begin::Deferred);

        let (applying, applying_rx) = mpsc::channel();
        let racer = {
            let gate = Arc::clone(&gate);
            std::thread::spawn(move || {
                applying_rx.recv().expect("the approval started applying");
                gate.open(Origin::Internal).0
            })
        };
        let taken = gate.take_approved(|| {
            applying.send(()).unwrap();
            // Long enough for the racing quit to reach the gate.
            std::thread::sleep(Duration::from_millis(100));
        });

        assert!(taken.is_some(), "the approved request is the one taken");
        assert_eq!(
            racer.join().unwrap(),
            Begin::Deferred,
            "the racing quit found the slot empty, not the approved request"
        );
    }

    #[test]
    fn the_deadline_settles_only_its_own_unacknowledged_request() {
        let gate = ExitGate::default();
        gate.arm();
        let (_, old) = gate.open(Origin::Internal);
        gate.take();
        let (_, new) = gate.open(Origin::Internal);
        assert!(
            gate.expire(old.unwrap()).is_none(),
            "an old deadline must not settle a newer request"
        );
        assert!(gate.acknowledge());
        assert!(
            gate.expire(new.unwrap()).is_none(),
            "an acknowledged request waits for its person, not a timer"
        );
        assert!(gate.take().is_some(), "still open after both deadlines");
    }

    #[test]
    fn an_unacknowledged_request_expires() {
        let gate = ExitGate::default();
        gate.arm();
        let (_, id) = gate.open(Origin::AppKit);
        let expired = gate.expire(id.unwrap()).expect("unacknowledged");
        assert!(!expired.acked);
        assert!(gate.take().is_none());
    }

    #[test]
    fn disarming_hands_back_the_request_and_stops_guarding() {
        let gate = ExitGate::default();
        gate.arm();
        gate.open(Origin::AppKit);
        gate.acknowledge();
        let orphan = gate.disarm().expect("the request the page was answering");
        assert!(orphan.acked);
        assert!(!gate.is_armed());
        assert_eq!(
            gate.open(Origin::AppKit),
            (Begin::Proceed, None),
            "with no page listening, a quit goes through"
        );
    }

    #[test]
    fn a_poisoned_lock_does_not_wedge_quitting() {
        let gate = std::sync::Arc::new(ExitGate::default());
        gate.arm();
        let poisoner = std::sync::Arc::clone(&gate);
        let _ = std::thread::spawn(move || {
            let _held = poisoner.pending.lock().unwrap();
            panic!("poison the exit gate");
        })
        .join();
        assert!(gate.pending.is_poisoned());
        assert_eq!(gate.open(Origin::Internal).0, Begin::Deferred);
        assert!(gate.take().is_some());
    }

    #[test]
    fn answers_are_the_frontend_vocabulary() {
        assert_eq!(
            serde_json::from_str::<ExitAnswer>("\"seen\"").unwrap(),
            ExitAnswer::Seen
        );
        assert_eq!(
            serde_json::from_str::<ExitAnswer>("\"cancel\"").unwrap(),
            ExitAnswer::Cancel
        );
        assert!(serde_json::from_str::<ExitAnswer>("\"approve\"").is_err());
    }

    #[test]
    fn refused_or_cancelled_quit_restores_terminal_leave_running_to_true() {
        use crate::harness::hosted::{exit_choice, set_exit_choice, ExitChoice};

        let _serial = crate::harness::sidecar::test_serial();
        let app = tauri::test::mock_builder()
            .manage(DesktopState::default())
            .manage(crate::terminal::TerminalSessions::default())
            .build(crate::context())
            .unwrap();
        let handle = app.handle();
        let sessions = handle.state::<crate::terminal::TerminalSessions>();
        let gate = &handle.state::<DesktopState>().exit;

        // Simulate a Stop answer followed by Keep Awake refusing the quit.
        sessions.set_leave_running(false);
        set_exit_choice(ExitChoice::Stop);
        assert!(!sessions.leaves_sessions_running());

        complete_quit_decision(handle, Origin::Internal, false, true);
        assert_eq!(
            sessions.leaves_sessions_running(),
            cfg!(unix),
            "Keep Awake refusal must restore TerminalSessions::leaves_sessions_running(), which only Unix can answer with true"
        );
        assert_eq!(exit_choice(), ExitChoice::Leave);

        // A cancelled quit via settle(false) after Stop was recorded.
        gate.arm();
        let _ = gate.open(Origin::Internal);
        let pending = gate
            .take_approved(|| {
                sessions.set_leave_running(false);
                set_exit_choice(ExitChoice::Stop);
            })
            .expect("open request");
        assert!(!sessions.leaves_sessions_running());

        settle(handle, pending, false);
        assert_eq!(
            sessions.leaves_sessions_running(),
            cfg!(unix),
            "cancelled quit must restore TerminalSessions::leaves_sessions_running(), which only Unix can answer with true"
        );
        assert_eq!(exit_choice(), ExitChoice::Leave);
    }
}
