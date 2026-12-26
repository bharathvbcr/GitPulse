// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which terminal sessions each window shows, as that window last reported.
//!
//! The main window and every detached terminal report on their own, and each
//! report is the whole truth about that window only. Kept as one list they
//! replaced each other: a session on screen in one window raised a banner, or
//! had its output held back, because another window had reported since.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// How many on-screen sessions are tracked in one window. A split terminal
/// shows two; the cap is a bound on an IPC-supplied list, not a product limit.
const MAX_VISIBLE: usize = 8;
/// The same bound for a window's hidden tabs. The terminal host applies its
/// own to the combined list.
const MAX_BACKGROUND: usize = 256;

struct Reported {
    /// On screen — plural, because a split terminal shows two at once and
    /// silencing only one of them would be arbitrary.
    visible: Vec<String>,
    /// Open in a tab nobody is looking at.
    background: Vec<String>,
}

struct WindowSessions {
    by_window: BTreeMap<String, Reported>,
}

fn bounded(keys: Vec<String>, limit: usize) -> Vec<String> {
    keys.into_iter()
        .filter(|key| !key.is_empty() && key.len() <= 128)
        .take(limit)
        .collect()
}

impl WindowSessions {
    const fn new() -> Self {
        Self {
            by_window: BTreeMap::new(),
        }
    }

    fn report(&mut self, window: &str, visible: Vec<String>, background: Vec<String>) {
        self.by_window.insert(
            window.to_owned(),
            Reported {
                visible: bounded(visible, MAX_VISIBLE),
                background: bounded(background, MAX_BACKGROUND),
            },
        );
    }

    /// Whether the window had reported anything.
    fn forget(&mut self, window: &str) -> bool {
        self.by_window.remove(window).is_some()
    }

    fn showing(&self, key: &str) -> Vec<String> {
        self.by_window
            .iter()
            .filter(|(_, reported)| reported.visible.iter().any(|seen| seen == key))
            .map(|(window, _)| window.clone())
            .collect()
    }

    /// Every session some window holds in a hidden tab and no window shows.
    fn background(&self) -> Vec<String> {
        let visible: BTreeSet<&str> = self
            .by_window
            .values()
            .flat_map(|reported| reported.visible.iter().map(String::as_str))
            .collect();
        let hidden: BTreeSet<&str> = self
            .by_window
            .values()
            .flat_map(|reported| reported.background.iter().map(String::as_str))
            .filter(|key| !visible.contains(key))
            .collect();
        hidden.into_iter().map(str::to_owned).collect()
    }
}

/// Nothing reported is treated as unattended: failing toward a banner is the
/// safe direction when the renderer is the thing that has gone quiet.
static SESSIONS: Mutex<WindowSessions> = Mutex::new(WindowSessions::new());

/// Held while a combined list is read and handed on, so of two windows
/// reporting at once the older list is never the one that lands last. Apart
/// from [`SESSIONS`], which the notifier reads and must not wait on the
/// terminal host for.
static HAND_ON: Mutex<()> = Mutex::new(());

fn sessions() -> MutexGuard<'static, WindowSessions> {
    SESSIONS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Replaces what `window` shows, and hands `apply` every session that is now
/// in the background everywhere.
pub fn report(
    window: &str,
    visible: Vec<String>,
    background: Vec<String>,
    apply: impl FnOnce(&[String]),
) {
    let _in_order = HAND_ON.lock().unwrap_or_else(PoisonError::into_inner);
    sessions().report(window, visible, background);
    let hidden = sessions().background();
    apply(&hidden);
}

/// Drops what `window` reported: it closed, or its page is being replaced.
/// `apply` runs only if there was something to drop.
pub fn forget(window: &str, apply: impl FnOnce(&[String])) {
    let _in_order = HAND_ON.lock().unwrap_or_else(PoisonError::into_inner);
    if !sessions().forget(window) {
        return;
    }
    let hidden = sessions().background();
    apply(&hidden);
}

/// The windows that last reported `key` as on screen.
pub fn windows_showing(key: &str) -> Vec<String> {
    sessions().showing(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    const POPOUT: &str = "waylode-popout-terminal-1";

    fn ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn one_windows_report_leaves_anothers_sessions_alone() {
        let mut windows = WindowSessions::new();
        windows.report("main", ids(&["a"]), ids(&["b"]));
        windows.report(POPOUT, ids(&["c"]), ids(&["d"]));
        assert_eq!(windows.showing("a"), ["main"]);
        assert_eq!(windows.showing("c"), [POPOUT]);
        assert!(windows.showing("b").is_empty());
        assert_eq!(windows.background(), ["b", "d"]);

        // A window's own next report still replaces its last one.
        windows.report("main", ids(&["b"]), ids(&["a"]));
        assert!(windows.showing("a").is_empty());
        assert_eq!(windows.background(), ["a", "d"]);

        assert!(windows.forget(POPOUT));
        assert!(!windows.forget(POPOUT));
        assert!(windows.showing("c").is_empty());
        assert_eq!(windows.showing("b"), ["main"]);
        assert_eq!(windows.background(), ["a"]);
    }

    #[test]
    fn a_session_any_window_shows_is_not_in_the_background() {
        let mut windows = WindowSessions::new();
        windows.report("main", Vec::new(), ids(&["a", "b"]));
        windows.report(POPOUT, ids(&["a"]), Vec::new());
        assert_eq!(windows.background(), ["b"]);
        windows.report(POPOUT, Vec::new(), Vec::new());
        assert_eq!(windows.background(), ["a", "b"]);
    }

    #[test]
    fn a_report_is_bounded() {
        let many: Vec<String> = (0..MAX_BACKGROUND + 5).map(|n| format!("s{n}")).collect();
        let mut windows = WindowSessions::new();
        windows.report("main", many.clone(), Vec::new());
        assert!(!windows.showing("s7").is_empty());
        assert!(windows.showing("s8").is_empty());
        windows.report("main", vec![String::new(), "x".repeat(129)], many);
        assert!(windows.showing("").is_empty());
        assert!(windows.showing(&"x".repeat(129)).is_empty());
        assert_eq!(windows.background().len(), MAX_BACKGROUND);
    }
}
