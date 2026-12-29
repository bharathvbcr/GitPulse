// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whether a finished task may be sent to Manvi's model to be checked.
//!
//! The one decision every send goes through. A stored answer wins. Without one,
//! a model the person chose is their answer, Manvi's built-in default needs
//! one, and a choice that cannot be read sends nothing.

use super::WorkbenchError;
use crate::harness::manvi_use::{self, ManviStatus};

/// The code of a check nothing was sent for.
pub(crate) const NOT_SENT: &str = "verification_not_sent";
/// The code of a check held back because the live worker runs another model.
pub(crate) const OTHER_MODEL: &str = "verification_model_busy";
/// The code of a person's Verify that has to ask them first.
pub(crate) const NEEDS_ANSWER: &str = "verification_needs_answer";

pub(super) const UNREADABLE_MODEL: &str = "Couldn't read which model Manvi uses. Try again.";
pub(crate) const NOT_INSTALLED: &str = "Manvi is not installed, so nothing was sent.";
pub(crate) const OUTDATED: &str =
    "This Manvi is too old to say which model it uses, so nothing was sent. Update Manvi.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Permit {
    Send,
    /// The person turned automatic checks off.
    Off,
    /// No model is chosen and the person has not answered.
    Ask,
    Unreadable,
    /// The model could not be asked for under load.
    Busy,
}

impl Permit {
    /// What a card that is not sent shows as its reason to wait.
    pub(crate) fn waiting(self) -> Option<&'static str> {
        match self {
            Self::Send => None,
            Self::Off => Some("off"),
            Self::Ask => Some("ask"),
            Self::Unreadable | Self::Busy => Some("unreadable"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartedBy {
    /// The person pressed Verify.
    Person,
    /// Anything that runs without that press.
    Automatic,
}

/// `read` runs only when nothing is stored; `None` from it is a read deferred
/// under load.
pub(crate) fn decide(
    answer: Result<Option<bool>, String>,
    read: impl FnOnce() -> Option<ManviStatus>,
) -> Permit {
    match answer {
        Err(_) => Permit::Unreadable,
        Ok(Some(true)) => Permit::Send,
        Ok(Some(false)) => Permit::Off,
        Ok(None) => read().map_or(Permit::Busy, |manvi| unanswered(&manvi)),
    }
}

/// [`decide`] for a person who has given no answer.
fn unanswered(manvi: &ManviStatus) -> Permit {
    if !matches!(manvi.state.as_str(), "ready" | "not_chosen") {
        return Permit::Unreadable;
    }
    // A choice made only in the environment counts when Waylode can start a
    // worker on it: a default worker is started without those variables.
    let chosen = if manvi.provider_from == "env" {
        manvi.typed.is_some()
    } else {
        manvi_use::person_allows(manvi, false)
    };
    if chosen {
        Permit::Send
    } else {
        Permit::Ask
    }
}

/// Whether `by` may send, and the read of Manvi's choice that the worker has
/// to be picked by: a press asks Manvi anew, anything else takes the cached
/// answer. `None` from that is a read deferred under load.
pub(crate) fn judge(
    by: StartedBy,
    answer: Result<Option<bool>, String>,
    cached: impl FnOnce() -> Option<ManviStatus>,
    fresh: impl FnOnce() -> ManviStatus,
) -> Result<Option<ManviStatus>, WorkbenchError> {
    let refused = |message: &str| Err(WorkbenchError::new(NOT_SENT, message));
    let automatic = by == StartedBy::Automatic;
    match answer {
        Err(_) => return refused("Couldn't read your settings, so nothing was sent."),
        Ok(Some(false)) if automatic => {
            return refused("Automatic verification is off, so nothing was sent.")
        }
        Ok(_) => {}
    }
    let manvi = if automatic { cached() } else { Some(fresh()) };
    // A stored yes is left to the worker rule, which also reads the choice.
    if answer == Ok(Some(true)) {
        return Ok(manvi);
    }
    let Some(status) = &manvi else {
        return refused(UNREADABLE_MODEL);
    };
    match status.state.as_str() {
        "not_installed" => return refused(NOT_INSTALLED),
        "needs_update" => return refused(OUTDATED),
        _ => {}
    }
    // A press sends on a model the person chose, also while automatic checks
    // are off.
    match unanswered(status) {
        Permit::Send => Ok(manvi),
        Permit::Ask if automatic => {
            refused("Checking finished tasks needs your answer first, so nothing was sent.")
        }
        Permit::Ask => Err(WorkbenchError::new(
            NEEDS_ANSWER,
            "Checking this task needs your answer first, so nothing was sent.",
        )),
        _ => refused(UNREADABLE_MODEL),
    }
}

/// The refusal for a local choice no worker can be held to.
pub(crate) const UNPINNED_LOCAL: &str = "Waylode can't start Manvi on the local model you chose, and a check might not stay on this computer, so nothing was sent. Choose a local model in the Manvi pane.";

/// What automatic verification may do now.
pub(crate) fn permit() -> Permit {
    decide(crate::tool_config::auto_verify(), manvi_use::read_cached)
}

/// What the app's window shows: the stored answer and what would happen now.
#[cfg(feature = "gui")]
#[derive(Debug, Clone, serde::Serialize)]
pub struct AutoVerifyView {
    /// The person's stored answer; `None` until they give one.
    pub answer: Option<bool>,
    /// `send`, `off`, `ask`, `unreadable` or `busy`.
    pub state: String,
    /// Whether no model is chosen, so that turning checks on is a yes to
    /// Claude. `None` when that could not be read.
    pub ask: Option<bool>,
}

#[cfg(feature = "gui")]
pub(crate) fn view() -> Result<AutoVerifyView, String> {
    let answer = crate::tool_config::auto_verify()?;
    // Read also with a stored yes, so that a wave's first check finds it.
    let manvi = manvi_use::read_cached();
    let ask = manvi.as_ref().and_then(|manvi| match unanswered(manvi) {
        Permit::Ask => Some(true),
        Permit::Send => Some(false),
        _ => None,
    });
    let state = match decide(Ok(answer), || manvi) {
        Permit::Send => "send",
        Permit::Off => "off",
        Permit::Ask => "ask",
        Permit::Unreadable => "unreadable",
        Permit::Busy => "busy",
    };
    Ok(AutoVerifyView {
        answer,
        state: state.to_owned(),
        ask,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manvi(state: &str, from: &str) -> ManviStatus {
        ManviStatus {
            state: state.into(),
            provider_from: from.into(),
            ..ManviStatus::default()
        }
    }

    fn unread() -> Option<ManviStatus> {
        panic!("Manvi's cached choice is not read")
    }

    fn not_asked() -> ManviStatus {
        panic!("Manvi is not asked")
    }

    #[test]
    fn a_stored_answer_wins_and_an_unreadable_one_sends_nothing() {
        assert_eq!(decide(Ok(Some(true)), unread), Permit::Send);
        assert_eq!(decide(Ok(Some(false)), unread), Permit::Off);
        assert_eq!(decide(Err("broken".into()), unread), Permit::Unreadable);
    }

    #[test]
    fn without_an_answer_only_a_chosen_model_is_sent_to() {
        let of = |status: ManviStatus| decide(Ok(None), || Some(status));
        assert_eq!(of(manvi("ready", "config")), Permit::Send);
        assert_eq!(of(manvi("ready", "flag")), Permit::Send);
        assert_eq!(of(manvi("not_chosen", "default")), Permit::Ask);
        // Set only in the environment, on a model no worker can be started on.
        assert_eq!(of(manvi("ready", "env")), Permit::Ask);
        for state in ["failed", "needs_update", "not_installed"] {
            assert_eq!(of(manvi(state, "")), Permit::Unreadable, "{state}");
        }
        assert_eq!(decide(Ok(None), || None), Permit::Busy);
    }

    #[test]
    fn a_press_asks_again_over_a_stored_no_and_sends_to_a_chosen_model() {
        let press = |answer: Option<bool>, status: ManviStatus| {
            judge(StartedBy::Person, Ok(answer), unread, || status)
                .map(|_| ())
                .map_err(|e| e.code)
        };
        for answer in [None, Some(false)] {
            assert_eq!(
                press(answer, manvi("not_chosen", "default")),
                Err(NEEDS_ANSWER.to_string()),
                "{answer:?}"
            );
            assert_eq!(press(answer, manvi("ready", "config")), Ok(()));
            assert_eq!(
                press(answer, manvi("not_installed", "")),
                Err(NOT_SENT.to_string())
            );
            assert_eq!(
                press(answer, manvi("failed", "")),
                Err(NOT_SENT.to_string())
            );
        }
        let stored = judge(StartedBy::Person, Ok(Some(true)), unread, || {
            manvi("ready", "local")
        });
        assert_eq!(stored.ok().flatten().map(|m| m.state), Some("ready".into()));
        assert!(judge(StartedBy::Person, Err("x".into()), unread, not_asked).is_err());
    }

    #[test]
    fn nothing_automatic_is_sent_while_off_or_unanswered() {
        let automatic = |answer, status: ManviStatus| {
            judge(StartedBy::Automatic, answer, || Some(status), not_asked)
                .map(|_| ())
                .map_err(|e| e.code)
        };
        let refused = Err(NOT_SENT.to_string());
        assert_eq!(
            automatic(Ok(Some(false)), manvi("ready", "config")),
            refused
        );
        assert_eq!(automatic(Ok(None), manvi("not_chosen", "default")), refused);
        assert_eq!(automatic(Ok(None), manvi("ready", "config")), Ok(()));
    }
}
