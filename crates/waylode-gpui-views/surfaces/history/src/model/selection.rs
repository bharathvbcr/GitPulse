// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which commits are picked in the graph, and the order Git replays them in.
//! Ported from `src/lib/graph/commitSelection.ts`.

use std::collections::BTreeSet;

use crate::wire::VisualCommitRow;

/// The most commits the host replays in one cherry-pick or revert.
pub const MAX_REPLAY_COMMITS: usize = 200;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommitSelection {
    pub ids: BTreeSet<String>,
    pub anchor: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    /// Command on a Mac, Control elsewhere.
    pub toggle: bool,
}

/// A row that stands for several folded commits cannot be replayed.
pub fn is_selectable(row: &VisualCommitRow) -> bool {
    row.supernode.is_none()
}

fn one(id: &str) -> CommitSelection {
    CommitSelection {
        ids: BTreeSet::from([id.to_string()]),
        anchor: Some(id.to_string()),
    }
}

/// The selection after a click. `current` is the commit shown in the details
/// pane, which a modified click starts from when nothing is picked yet.
pub fn click(
    state: &CommitSelection,
    rows: &[VisualCommitRow],
    clicked: &str,
    keys: Modifiers,
    current: Option<&str>,
) -> CommitSelection {
    let place = |id: &str| {
        rows.iter()
            .position(|row| row.id == id)
            .filter(|at| is_selectable(&rows[*at]))
    };
    let Some(at) = place(clicked) else {
        return state.clone();
    };
    if keys.shift {
        let anchor = state
            .anchor
            .as_deref()
            .or_else(|| state.ids.is_empty().then_some(current).flatten());
        let Some((anchor, from)) = anchor.and_then(|id| place(id).map(|at| (id, at))) else {
            return one(clicked);
        };
        let mut ids = if keys.toggle {
            state.ids.clone()
        } else {
            BTreeSet::new()
        };
        ids.extend(
            rows[from.min(at)..=from.max(at)]
                .iter()
                .filter(|row| is_selectable(row))
                .map(|row| row.id.clone()),
        );
        return CommitSelection {
            ids,
            anchor: Some(anchor.to_string()),
        };
    }
    if keys.toggle {
        let mut ids = state.ids.clone();
        if let Some(current) = current.filter(|id| ids.is_empty() && place(id).is_some()) {
            ids.insert(current.to_string());
        }
        if !ids.remove(clicked) {
            ids.insert(clicked.to_string());
        }
        let anchor = (!ids.is_empty()).then(|| clicked.to_string());
        return CommitSelection { ids, anchor };
    }
    one(clicked)
}

/// Drops the picks a reload or a filter took out of the rows.
pub fn prune(state: &CommitSelection, rows: &[VisualCommitRow]) -> CommitSelection {
    let there: BTreeSet<&str> = rows
        .iter()
        .filter(|row| is_selectable(row))
        .map(|row| row.id.as_str())
        .collect();
    CommitSelection {
        ids: state
            .ids
            .iter()
            .filter(|id| there.contains(id.as_str()))
            .cloned()
            .collect(),
        anchor: state
            .anchor
            .clone()
            .filter(|id| there.contains(id.as_str())),
    }
}

/// The picks oldest first, the order `git cherry-pick` takes them in.
pub fn replay_order(rows: &[VisualCommitRow], ids: &BTreeSet<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    rows.iter()
        .rev()
        .filter(|row| is_selectable(row) && ids.contains(&row.id) && seen.insert(&row.id))
        .map(|row| row.id.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::fixture::{row, supernode};

    fn rows() -> Vec<VisualCommitRow> {
        let mut folded = row("supernode-span");
        folded.supernode = Some(supernode(3));
        vec![
            row("c5-newest"),
            row("c4"),
            folded,
            row("c3"),
            row("c2"),
            row("c1-oldest"),
        ]
    }
    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }
    const PLAIN: Modifiers = Modifiers {
        shift: false,
        toggle: false,
    };
    const SHIFT: Modifiers = Modifiers {
        shift: true,
        toggle: false,
    };
    const TOGGLE: Modifiers = Modifiers {
        shift: false,
        toggle: true,
    };

    #[test]
    fn a_plain_click_picks_one_and_sets_the_anchor() {
        let state = click(&Default::default(), &rows(), "c4", PLAIN, None);
        assert_eq!(state.ids, set(&["c4"]));
        assert_eq!(state.anchor.as_deref(), Some("c4"));
    }

    #[test]
    fn a_toggle_click_starts_from_the_shown_commit() {
        let rows = rows();
        let seeded = click(&Default::default(), &rows, "c2", TOGGLE, Some("c4"));
        assert_eq!(seeded.ids, set(&["c4", "c2"]));
        assert_eq!(seeded.anchor.as_deref(), Some("c2"));
        let added = click(&seeded, &rows, "c5-newest", TOGGLE, None);
        assert_eq!(added.ids, set(&["c4", "c2", "c5-newest"]));
        let removed = click(&added, &rows, "c4", TOGGLE, None);
        assert_eq!(removed.ids, set(&["c2", "c5-newest"]));
    }

    #[test]
    fn a_shift_click_picks_a_range_either_way_without_folded_rows() {
        let rows = rows();
        let start = click(&Default::default(), &rows, "c5-newest", PLAIN, None);
        let down = click(&start, &rows, "c2", SHIFT, None);
        assert_eq!(down.ids, set(&["c5-newest", "c4", "c3", "c2"]));
        assert_eq!(down.anchor.as_deref(), Some("c5-newest"));
        let start = click(&Default::default(), &rows, "c1-oldest", PLAIN, None);
        let up = click(&start, &rows, "c4", SHIFT, None);
        assert_eq!(up.ids, set(&["c4", "c3", "c2", "c1-oldest"]));
    }

    #[test]
    fn a_folded_row_changes_nothing() {
        let rows = rows();
        let start = click(&Default::default(), &rows, "c4", PLAIN, None);
        assert_eq!(click(&start, &rows, "supernode-span", TOGGLE, None), start);
    }

    #[test]
    fn replays_oldest_first_without_folded_rows() {
        let picked = set(&["c5-newest", "supernode-span", "c2", "c4"]);
        assert_eq!(replay_order(&rows(), &picked), ["c2", "c4", "c5-newest"]);
    }

    #[test]
    fn prunes_what_is_gone() {
        let state = CommitSelection {
            ids: set(&["c4", "gone-commit", "supernode-span"]),
            anchor: Some("gone-commit".into()),
        };
        let pruned = prune(&state, &rows());
        assert_eq!(pruned.ids, set(&["c4"]));
        assert_eq!(pruned.anchor, None);
    }
}
