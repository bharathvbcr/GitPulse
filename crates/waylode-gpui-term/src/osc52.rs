// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Per-pane OSC 52 clipboard write consent policy mirroring
//! `LOCAL_OSC52_LAUNCHERS`, `osc52WriteDecision`, and `createOsc52Gate` in
//! `src/lib/terminal/copyActions.ts`.
//!
//! Security invariants:
//! - Only known local Waylode agent launchers auto-copy OSC 52 payloads.
//! - Unknown or untrusted foreground processes hold the latest payload until
//!   the user explicitly allows or denies clipboard writes for that pane.
//! - Decisions are strictly per-pane and never shared across panes.

/// Foreground process names that are Waylode's own local coding-agent launchers.
///
/// Mirrors `LOCAL_OSC52_LAUNCHERS` in `src/lib/terminal/copyActions.ts`.
pub const LOCAL_OSC52_LAUNCHERS: &[&str] = &[
    "claude",
    "codex",
    "antigravity",
    "devcouncil",
    "manvi",
    "cursor",
    "grok",
    "agy",
];

/// Returns `true` when `foreground` names one of Waylode's local agent launchers.
///
/// Trims whitespace, reduces a path (POSIX `/` or Windows `\`) to its last
/// component, and matches ASCII case-insensitively against [`LOCAL_OSC52_LAUNCHERS`].
/// Unknown or missing foreground names always return `false`.
pub fn is_local_launcher(foreground: Option<&str>) -> bool {
    let Some(raw) = foreground else {
        return false;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or("");
    LOCAL_OSC52_LAUNCHERS
        .iter()
        .any(|launcher| launcher.eq_ignore_ascii_case(name))
}

/// User's remembered per-pane decision for untrusted OSC 52 writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Osc52Answer {
    Allow,
    Deny,
}

/// Policy outcome for a single OSC 52 clipboard write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Osc52Decision {
    Allow,
    Ask,
    Deny,
}

/// Remembered per-pane consent state (`None` until the user answers).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Osc52PaneState {
    pub answer: Option<Osc52Answer>,
}

/// Pure policy decision matching `osc52WriteDecision` in `copyActions.ts`.
///
/// - A known local launcher is allowed without modifying `state`.
/// - Otherwise an unanswered pane asks, and an answered pane follows its
///   remembered answer.
pub fn osc52_write_decision(
    state: Osc52PaneState,
    foreground: Option<&str>,
) -> (Osc52Decision, Osc52PaneState) {
    if is_local_launcher(foreground) {
        return (Osc52Decision::Allow, state);
    }
    let decision = match state.answer {
        Some(Osc52Answer::Allow) => Osc52Decision::Allow,
        Some(Osc52Answer::Deny) => Osc52Decision::Deny,
        None => Osc52Decision::Ask,
    };
    (decision, state)
}

/// Per-pane OSC 52 consent gate owned by `TerminalPaneState`.
///
/// Holds at most one pending untrusted write (a burst replaces the held write
/// instead of queueing unbounded clipboard writes) and buffers at most one
/// approved write for the GPUI foreground view to flush to the system clipboard.
#[derive(Debug, Default)]
pub struct Osc52Gate {
    state: Osc52PaneState,
    foreground: Option<String>,
    held_write: Option<String>,
    ready_to_copy: Option<String>,
}

impl Osc52Gate {
    /// Sets the foreground process or classified agent launcher name for this pane.
    ///
    /// Passing `None` marks the foreground as unknown (never auto-allowed).
    pub fn set_foreground(&mut self, foreground: Option<String>) {
        self.foreground = foreground;
    }

    /// Returns the currently configured foreground process or launcher name.
    pub fn foreground(&self) -> Option<&str> {
        self.foreground.as_deref()
    }

    /// Returns the remembered per-pane consent answer, if the user has answered.
    pub fn answer_state(&self) -> Option<Osc52Answer> {
        self.state.answer
    }

    /// Returns `true` when an untrusted OSC 52 write is held awaiting user consent.
    pub fn is_asking(&self) -> bool {
        self.held_write.is_some()
    }

    /// Returns the currently held untrusted payload, if a consent prompt is open.
    pub fn held_write(&self) -> Option<&str> {
        self.held_write.as_deref()
    }

    /// Evaluates a decoded OSC 52 write payload against the pane's consent state.
    pub fn handle_write(&mut self, text: String) -> Osc52Decision {
        let (decision, next_state) = osc52_write_decision(self.state, self.foreground.as_deref());
        self.state = next_state;
        match decision {
            Osc52Decision::Allow => {
                self.ready_to_copy = Some(text);
            }
            Osc52Decision::Ask => {
                self.held_write = Some(text);
            }
            Osc52Decision::Deny => {}
        }
        decision
    }

    /// Records the user's allow or deny response to an open consent prompt.
    ///
    /// Returns `Some(payload)` when the user allowed the held write so the view
    /// can copy it immediately to the GPUI clipboard.
    pub fn answer(&mut self, answer: Osc52Answer) -> Option<String> {
        let held = self.held_write.take()?;
        self.state.answer = Some(answer);
        match answer {
            Osc52Answer::Allow => Some(held),
            Osc52Answer::Deny => None,
        }
    }

    /// Drops any held write and closes the prompt without changing the pane's
    /// remembered answer (e.g. when the foreground session restarts).
    pub fn discard_held(&mut self) {
        self.held_write = None;
    }

    /// Takes the latest approved clipboard payload ready to be written to the
    /// GPUI system clipboard.
    pub fn take_ready_to_copy(&mut self) -> Option<String> {
        self.ready_to_copy.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_launcher_classifier_matches_shipping_list_and_paths() {
        for launcher in LOCAL_OSC52_LAUNCHERS {
            assert!(is_local_launcher(Some(launcher)), "{launcher}");
            assert!(
                is_local_launcher(Some(&format!("/usr/local/bin/{launcher}"))),
                "posix path for {launcher}"
            );
            assert!(
                is_local_launcher(Some(&format!("C:\\tools\\{launcher}"))),
                "windows path for {launcher}"
            );
            assert!(
                is_local_launcher(Some(&launcher.to_uppercase())),
                "uppercase {launcher}"
            );
        }

        for untrusted in [
            None,
            Some(""),
            Some("   "),
            Some("zsh"),
            Some("ssh"),
            Some("vim"),
            Some("/bin/bash"),
        ] {
            assert!(
                !is_local_launcher(untrusted),
                "must not trust {untrusted:?}"
            );
        }
    }

    #[test]
    fn trusted_launcher_auto_copies_without_mutating_pane_answer() {
        let mut gate = Osc52Gate::default();
        gate.set_foreground(Some("claude".to_owned()));

        assert_eq!(
            gate.handle_write("copied by claude".to_owned()),
            Osc52Decision::Allow
        );
        assert!(!gate.is_asking());
        assert_eq!(gate.answer_state(), None);
        assert_eq!(
            gate.take_ready_to_copy().as_deref(),
            Some("copied by claude")
        );
        assert_eq!(gate.take_ready_to_copy(), None);

        // Switching to an untrusted process still asks because the trusted write
        // did not grant permanent pane consent.
        gate.set_foreground(Some("ssh".to_owned()));
        assert_eq!(gate.handle_write("from ssh".to_owned()), Osc52Decision::Ask);
        assert!(gate.is_asking());
        assert_eq!(gate.take_ready_to_copy(), None);
    }

    #[test]
    fn untrusted_process_holds_latest_write_until_allowed_or_denied() {
        // Allow path: unknown foreground asks, burst replaces held payload, allow copies & remembers.
        let mut allow_gate = Osc52Gate::default();
        assert_eq!(
            allow_gate.handle_write("first".to_owned()),
            Osc52Decision::Ask
        );
        assert!(allow_gate.is_asking());
        assert_eq!(allow_gate.held_write(), Some("first"));
        assert_eq!(allow_gate.take_ready_to_copy(), None);

        assert_eq!(
            allow_gate.handle_write("second".to_owned()),
            Osc52Decision::Ask
        );
        assert_eq!(allow_gate.held_write(), Some("second"));

        assert_eq!(
            allow_gate.answer(Osc52Answer::Allow).as_deref(),
            Some("second")
        );
        assert!(!allow_gate.is_asking());
        assert_eq!(allow_gate.answer_state(), Some(Osc52Answer::Allow));

        // Subsequent untrusted writes in this pane are allowed automatically.
        assert_eq!(
            allow_gate.handle_write("third".to_owned()),
            Osc52Decision::Allow
        );
        assert_eq!(allow_gate.take_ready_to_copy().as_deref(), Some("third"));

        // Deny path: untrusted foreground asks, deny drops held payload & remembers deny.
        let mut deny_gate = Osc52Gate::default();
        deny_gate.set_foreground(Some("zsh".to_owned()));
        assert_eq!(
            deny_gate.handle_write("secret".to_owned()),
            Osc52Decision::Ask
        );
        assert_eq!(deny_gate.answer(Osc52Answer::Deny), None);
        assert!(!deny_gate.is_asking());
        assert_eq!(deny_gate.answer_state(), Some(Osc52Answer::Deny));

        assert_eq!(
            deny_gate.handle_write("again".to_owned()),
            Osc52Decision::Deny
        );
        assert!(!deny_gate.is_asking());
        assert_eq!(deny_gate.take_ready_to_copy(), None);

        // discard_held clears a pending prompt without recording an answer.
        let mut discard_gate = Osc52Gate::default();
        assert_eq!(
            discard_gate.handle_write("temp".to_owned()),
            Osc52Decision::Ask
        );
        discard_gate.discard_held();
        assert!(!discard_gate.is_asking());
        assert_eq!(discard_gate.answer_state(), None);
    }
}
