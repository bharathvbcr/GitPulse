// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The state of something read from disk, Git or the network.
//!
//! The app never shows a read that failed as an empty list, and never lets an
//! answer for an old question replace a newer one. Both rules live here.

/// A read, and what is known from the last one that worked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Load<T> {
    /// Nobody asked yet.
    Idle,
    /// Being read. `last` is still shown.
    Loading {
        last: Option<T>,
    },
    Ready(T),
    /// The read failed. `last` is still shown, marked as old.
    Failed {
        message: String,
        last: Option<T>,
    },
}

impl<T> Default for Load<T> {
    fn default() -> Self {
        Self::Idle
    }
}

impl<T> Load<T> {
    /// What can be shown: the answer, or the last one that worked.
    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Idle => None,
            Self::Loading { last } | Self::Failed { last, .. } => last.as_ref(),
            Self::Ready(value) => Some(value),
        }
    }

    pub fn value_mut(&mut self) -> Option<&mut T> {
        match self {
            Self::Idle => None,
            Self::Loading { last } | Self::Failed { last, .. } => last.as_mut(),
            Self::Ready(value) => Some(value),
        }
    }

    fn take(&mut self) -> Option<T> {
        match std::mem::take(self) {
            Self::Idle => None,
            Self::Loading { last } | Self::Failed { last, .. } => last,
            Self::Ready(value) => Some(value),
        }
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Failed { message, .. } => Some(message),
            _ => None,
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading { .. })
    }

    /// Whether what is shown is known to be older than the last attempt.
    pub fn is_stale(&self) -> bool {
        matches!(self, Self::Failed { last: Some(_), .. })
    }

    /// Starts a read and keeps what was there.
    pub fn start(&mut self) {
        let last = self.take();
        *self = Self::Loading { last };
    }

    /// Takes the answer. A failure keeps what was there.
    pub fn finish(&mut self, answer: Result<T, String>) {
        *self = match answer {
            Ok(value) => Self::Ready(value),
            Err(message) => Self::Failed {
                message,
                last: self.take(),
            },
        };
    }
}

/// Numbers the questions a view asks, so that a late answer to an old one is
/// dropped:
///
/// ```
/// use waylode_gpui_views::kit::load::Turn;
/// let mut turn = Turn::default();
/// let old = turn.next();
/// let new = turn.next();
/// assert!(!turn.is_current(old) && turn.is_current(new));
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct Turn(u64);

impl Turn {
    /// A new question; every earlier one is now old.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> u64 {
        self.0 += 1;
        self.0
    }

    pub fn is_current(self, turn: u64) -> bool {
        self.0 == turn
    }
}

#[cfg(test)]
mod tests {
    use super::Load;

    #[test]
    fn a_failure_keeps_what_was_shown_and_says_it_is_old() {
        let mut load = Load::default();
        load.start();
        assert!(load.is_loading() && load.value().is_none());
        load.finish(Ok(vec![1, 2]));
        load.start();
        assert_eq!(load.value(), Some(&vec![1, 2]));
        load.finish(Err("no network".into()));
        assert_eq!(load.value(), Some(&vec![1, 2]));
        assert_eq!(load.error(), Some("no network"));
        assert!(load.is_stale());
    }

    #[test]
    fn a_first_failure_is_not_an_empty_answer() {
        let mut load = Load::<Vec<u8>>::default();
        load.start();
        load.finish(Err("denied".into()));
        assert!(load.value().is_none() && !load.is_stale());
    }
}
