// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The commit list beside a diff. Ported from `src/lib/diff/historyRail.ts`.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RailTab {
    #[default]
    Files,
    History,
    Turns,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RailState {
    pub open: bool,
    pub tab: RailTab,
}

impl RailState {
    /// Opens the rail on `tab`, or goes back to the files when it is there.
    pub fn toggle(self, tab: RailTab) -> Self {
        let back = self.open && self.tab == tab;
        Self {
            open: true,
            tab: if back { RailTab::Files } else { tab },
        }
    }
}

pub const ROW_HEIGHT: f32 = 26.0;
pub const LANE_WIDTH: f32 = 10.0;
pub const NODE_RADIUS: f32 = 3.0;
pub const MERGE_NODE_RADIUS: f32 = 4.0;
pub const LINE_WIDTH: f32 = 1.5;
pub const ORIGIN_X: f32 = 9.0;
pub const MAX_GUTTER_SHARE: f32 = 0.42;
pub const MIN_GUTTER_WIDTH: f32 = ORIGIN_X * 2.0 + NODE_RADIUS;
/// Older commits are asked for when the end is this close.
pub const LOAD_MORE_WITHIN_ROWS: usize = 12;

pub fn lane_x(lane: u32) -> f32 {
    ORIGIN_X + lane as f32 * LANE_WIDTH
}

/// How wide the lanes are drawn, and whether some do not fit.
pub fn gutter_layout(wanted: f32, rail: f32) -> (f32, bool) {
    let wanted = if wanted.is_finite() && wanted > 0.0 {
        wanted.ceil()
    } else {
        MIN_GUTTER_WIDTH
    };
    let room = if rail.is_finite() && rail > 0.0 {
        rail
    } else {
        0.0
    };
    let cap = (room * MAX_GUTTER_SHARE).floor().max(MIN_GUTTER_WIDTH);
    let width = wanted.min(cap).max(MIN_GUTTER_WIDTH);
    (width, wanted > width)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowAction {
    Open(String),
    /// The commit becomes the side to compare from.
    Arm(String),
    Disarm,
    Compare {
        base: String,
        target: String,
    },
}

/// What pressing a commit does. A comparison always runs older to newer.
pub fn resolve_row_action(
    commit: &str,
    armed: Option<&str>,
    compare: bool,
    order_of: impl Fn(&str) -> Option<usize>,
) -> RowAction {
    let Some(armed) = armed else {
        return if compare {
            RowAction::Arm(commit.into())
        } else {
            RowAction::Open(commit.into())
        };
    };
    if armed == commit {
        return if compare {
            RowAction::Disarm
        } else {
            RowAction::Open(commit.into())
        };
    }
    // Rows run newest first, so the larger index is the older commit.
    let (base, target) = match (order_of(armed), order_of(commit)) {
        (Some(a), Some(b)) if b > a => (commit, armed),
        _ => (armed, commit),
    };
    RowAction::Compare {
        base: base.into(),
        target: target.into(),
    }
}

pub fn short7(id: &str) -> &str {
    id.get(..7).unwrap_or(id)
}

pub fn compare_label(base: &str, target: &str) -> String {
    format!("{}..{}", short7(base), short7(target))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    Down,
    Up,
    PageDown,
    PageUp,
    First,
    Last,
}

/// Where the cursor goes, kept inside the list.
pub fn step_row(current: Option<usize>, by: Move, total: usize, page: usize) -> Option<usize> {
    let last = total.checked_sub(1)?;
    let page = page.max(1);
    let from = current.map(|at| at.min(last));
    Some(match by {
        Move::Down => from.map_or(0, |at| at + 1),
        Move::Up => from.map_or(0, |at| at.saturating_sub(1)),
        Move::PageDown => from.map_or(page - 1, |at| at + page),
        Move::PageUp => from.map_or(0, |at| at.saturating_sub(page)),
        Move::First => 0,
        Move::Last => last,
    })
    .map(|at| at.min(last))
}

/// Whether the list is close enough to its end to ask for older commits.
pub fn should_load_more(last_visible: usize, total: usize, has_more: bool, loading: bool) -> bool {
    has_more && !loading && total > 0 && last_visible + LOAD_MORE_WITHIN_ROWS >= total
}

/// The same commit, either id cut short. Fewer than 7 characters say nothing.
pub fn same_commit(a: &str, b: &str) -> bool {
    !b.is_empty() && (a == b || a.len().min(b.len()) >= 7 && (a.starts_with(b) || b.starts_with(a)))
}

pub fn commit_label(summary: &str) -> &str {
    match summary.trim() {
        "" => "(no commit message)",
        summary => summary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shortcut_opens_a_tab_and_goes_back_to_files() {
        let state = |open, tab| RailState { open, tab };
        for tab in [RailTab::History, RailTab::Turns] {
            for from in [
                state(false, RailTab::Files),
                state(false, tab),
                state(true, RailTab::Files),
            ] {
                assert_eq!(from.toggle(tab), state(true, tab));
            }
            assert_eq!(state(true, tab).toggle(tab), state(true, RailTab::Files));
        }
        assert_eq!(
            state(true, RailTab::Turns).toggle(RailTab::History),
            state(true, RailTab::History)
        );
    }

    #[test]
    fn lanes_take_a_share_of_the_rail_and_never_less_than_one_lane() {
        assert_eq!(gutter_layout(60.0, 248.0), (60.0, false));
        assert_eq!(gutter_layout(400.0, 248.0), (104.0, true));
        assert!(gutter_layout(400.0, 520.0).0 > 104.0);
        for (wanted, rail) in [
            (0.0, 248.0),
            (f32::NAN, 248.0),
            (-5.0, 248.0),
            (60.0, 0.0),
            (60.0, f32::NAN),
        ] {
            assert!(
                gutter_layout(wanted, rail).0 >= MIN_GUTTER_WIDTH,
                "{wanted} in {rail}"
            );
        }
    }

    #[test]
    fn two_commits_compare_from_older_to_newer() {
        let order = ["new", "mid", "old"];
        let press = |commit: &str, armed, compare| {
            resolve_row_action(commit, armed, compare, |id| {
                order.iter().position(|at| *at == id)
            })
        };
        let compare = |base: &str, target: &str| RowAction::Compare {
            base: base.into(),
            target: target.into(),
        };
        assert_eq!(press("mid", None, false), RowAction::Open("mid".into()));
        assert_eq!(press("mid", None, true), RowAction::Arm("mid".into()));
        assert_eq!(press("mid", Some("mid"), true), RowAction::Disarm);
        assert_eq!(
            press("mid", Some("mid"), false),
            RowAction::Open("mid".into())
        );
        assert_eq!(press("new", Some("old"), false), compare("old", "new"));
        assert_eq!(press("old", Some("new"), false), compare("old", "new"));
        assert_eq!(press("old", Some("new"), true), compare("old", "new"));
        assert_eq!(press("gone", Some("new"), false), compare("new", "gone"));
        assert_eq!(
            compare_label("a1b2c3d4e5f6", "f6e5d4c3b2a1"),
            "a1b2c3d..f6e5d4c"
        );
    }

    #[test]
    fn the_cursor_stays_in_the_list() {
        let step = |from, by, total| step_row(from, by, total, 8);
        assert_eq!(step(Some(3), Move::Down, 10), Some(4));
        assert_eq!(step(Some(3), Move::Up, 10), Some(2));
        assert_eq!(step(Some(9), Move::Down, 10), Some(9));
        assert_eq!(step(Some(0), Move::Up, 10), Some(0));
        assert_eq!(step(None, Move::Down, 10), Some(0));
        assert_eq!(step(None, Move::Up, 10), Some(0));
        assert_eq!(step(Some(2), Move::PageDown, 100), Some(10));
        assert_eq!(step(Some(2), Move::PageUp, 100), Some(0));
        assert_eq!(step(Some(40), Move::First, 100), Some(0));
        assert_eq!(step(Some(40), Move::Last, 100), Some(99));
        assert_eq!(step(Some(3), Move::Down, 0), None);
        assert_eq!(step(Some(50), Move::Up, 10), Some(8));
    }

    #[test]
    fn older_commits_are_asked_for_before_the_end() {
        assert!(should_load_more(88, 100, true, false));
        assert!(!should_load_more(10, 100, true, false));
        assert!(!should_load_more(99, 100, true, true));
        assert!(!should_load_more(99, 100, false, false));
        assert!(!should_load_more(0, 0, true, false));
        assert!(should_load_more(4, 5, true, false));
    }

    #[test]
    fn a_shortened_id_is_the_same_commit() {
        assert!(same_commit("a1b2c3d", "a1b2c3d4e5f6"));
        assert!(same_commit("a1b2c3d4e5f6", "a1b2c3d"));
        assert!(!same_commit("a1b2c3d4e5f6", "a1b"));
        assert!(!same_commit("a1b2c3d4e5f6", ""));
        assert!(!same_commit("a1b2c3d4e5f6", "ffffffffffff"));
        assert_eq!(commit_label("Add parser"), "Add parser");
        for summary in ["", "   ", "\n"] {
            assert_eq!(commit_label(summary), "(no commit message)");
        }
    }
}
