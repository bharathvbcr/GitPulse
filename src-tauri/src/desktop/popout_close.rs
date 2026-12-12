//! In-memory close-confirmation gate for detached terminal popout windows
//! (`waylode-popout-terminal-*`).
//!
//! When a user clicks the OS close button on a popout terminal window that owns
//! live PTY sessions, the first close request is intercepted and handed to the
//! popout webview (`popout-close-requested`) so the user can choose between
//! **Keep running** (detach) and **Stop and close** (terminate unprotected
//! shells and detach protected ones).
//!
//! To ensure a hung or unresponsive popout webview can never permanently trap
//! a native window open, clicking close a second time while a prompt is pending
//! within [`POPOUT_CLOSE_GUARD_WINDOW`] allows the native close immediately;
//! the authoritative `WindowEvent::Destroyed` fallback then detaches all
//! remaining sessions owned by that window cleanly.
//!
//! All state is strictly process-local and never persisted across restarts.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;

/// Window label prefix for detached terminal popout windows.
pub const POPOUT_TERMINAL_PREFIX: &str = "waylode-popout-terminal-";

/// Event emitted to a popout terminal window when its OS close is intercepted.
pub const POPOUT_CLOSE_REQUESTED_EVENT: &str = "popout-close-requested";

/// Event emitted to `"main"` when a popout window detaches or closes sessions
/// so `"main"` refreshes its adopted detached-session registry.
pub const DETACHED_SESSIONS_CHANGED_EVENT: &str = "gitpulse-detached-sessions-changed";

/// If a second native close request arrives for the same popout window within
/// this window while an earlier prompt is still unanswered, allow the close so
/// an unresponsive webview can never wedge the native window.
pub const POPOUT_CLOSE_GUARD_WINDOW: Duration = Duration::from_secs(5);

/// Payload delivered with [`POPOUT_CLOSE_REQUESTED_EVENT`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PopoutClosePayload {
    pub live_count: usize,
    pub protected_count: usize,
    pub unprotected_count: usize,
}

/// Decision returned by [`PopoutCloseGate::begin_close`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDecision {
    /// Intercept the native close (`api.prevent_close()`) and prompt the user.
    PromptUser,
    /// Allow the native close to proceed immediately.
    AllowClose,
}

/// Returns whether `label` names a detached terminal popout window.
pub fn is_terminal_popout_label(label: &str) -> bool {
    label.starts_with(POPOUT_TERMINAL_PREFIX)
}

#[derive(Default)]
struct GateInner {
    confirmed: HashSet<String>,
    pending: HashMap<String, Instant>,
}

/// Process-local confirmation state for popout terminal windows.
#[derive(Default)]
pub struct PopoutCloseGate {
    inner: Mutex<GateInner>,
}

impl PopoutCloseGate {
    fn lock(&self) -> std::sync::MutexGuard<'_, GateInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Marks `label` as confirmed so its next `CloseRequested` proceeds
    /// immediately without prompting again.
    pub fn mark_confirmed(&self, label: &str) {
        let mut inner = self.lock();
        inner.pending.remove(label);
        inner.confirmed.insert(label.to_owned());
    }

    /// Consumes a prior confirmation for `label`, returning `true` if the
    /// close was already confirmed.
    pub fn take_confirmed(&self, label: &str) -> bool {
        let mut inner = self.lock();
        let confirmed = inner.confirmed.remove(label);
        if confirmed {
            inner.pending.remove(label);
        }
        confirmed
    }

    /// Evaluates a native close request for a popout window that owns at least
    /// one live session.
    pub fn begin_close(&self, label: &str) -> CloseDecision {
        self.begin_close_at(label, Instant::now())
    }

    /// Deterministic clock-injected variant of [`Self::begin_close`] for tests.
    pub fn begin_close_at(&self, label: &str, now: Instant) -> CloseDecision {
        let mut inner = self.lock();
        if inner.confirmed.remove(label) {
            inner.pending.remove(label);
            return CloseDecision::AllowClose;
        }
        if let Some(&requested_at) = inner.pending.get(label) {
            if now.saturating_duration_since(requested_at) <= POPOUT_CLOSE_GUARD_WINDOW {
                inner.pending.remove(label);
                return CloseDecision::AllowClose;
            }
        }
        inner.pending.insert(label.to_owned(), now);
        CloseDecision::PromptUser
    }

    /// Clears all pending and confirmed state for `label` (e.g. on
    /// `WindowEvent::Destroyed` or if emitting the prompt event failed).
    pub fn clear(&self, label: &str) {
        let mut inner = self.lock();
        inner.pending.remove(label);
        inner.confirmed.remove(label);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_close_prompts_and_confirmed_close_allows() {
        let gate = PopoutCloseGate::default();
        let t0 = Instant::now();
        assert_eq!(
            gate.begin_close_at("waylode-popout-terminal-1", t0),
            CloseDecision::PromptUser
        );
        gate.mark_confirmed("waylode-popout-terminal-1");
        assert_eq!(
            gate.begin_close_at("waylode-popout-terminal-1", t0 + Duration::from_secs(1)),
            CloseDecision::AllowClose
        );
    }

    #[test]
    fn second_close_within_guard_window_allows_to_prevent_hung_webview_trap() {
        let gate = PopoutCloseGate::default();
        let t0 = Instant::now();
        assert_eq!(
            gate.begin_close_at("waylode-popout-terminal-2", t0),
            CloseDecision::PromptUser
        );
        assert_eq!(
            gate.begin_close_at("waylode-popout-terminal-2", t0 + Duration::from_secs(2)),
            CloseDecision::AllowClose
        );
    }

    #[test]
    fn close_after_guard_window_prompts_freshly_after_cancel() {
        let gate = PopoutCloseGate::default();
        let t0 = Instant::now();
        assert_eq!(
            gate.begin_close_at("waylode-popout-terminal-3", t0),
            CloseDecision::PromptUser
        );
        assert_eq!(
            gate.begin_close_at(
                "waylode-popout-terminal-3",
                t0 + POPOUT_CLOSE_GUARD_WINDOW + Duration::from_secs(1)
            ),
            CloseDecision::PromptUser
        );
    }

    #[test]
    fn clear_resets_pending_and_confirmed_state() {
        let gate = PopoutCloseGate::default();
        let t0 = Instant::now();
        gate.mark_confirmed("waylode-popout-terminal-4");
        gate.clear("waylode-popout-terminal-4");
        assert!(!gate.take_confirmed("waylode-popout-terminal-4"));
        assert_eq!(
            gate.begin_close_at("waylode-popout-terminal-4", t0),
            CloseDecision::PromptUser
        );
    }

    #[test]
    fn label_matcher_only_matches_terminal_popouts() {
        assert!(is_terminal_popout_label("waylode-popout-terminal-1"));
        assert!(!is_terminal_popout_label("waylode-popout-diff-1"));
        assert!(!is_terminal_popout_label("main"));
    }
}
