// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Snapshots taken at the end of an agent's turn. Ported from
//! `src/lib/diff/turnCheckpoints.ts`.

use crate::wire::{Omissions, TurnCheckpointSummary};

fn skipped_untracked(left: &Omissions) -> usize {
    left.untracked_found.saturating_sub(left.untracked_admitted)
}

pub fn total_omitted(left: &Omissions) -> usize {
    skipped_untracked(left)
        + left.env_files
        + left.secret_flagged
        + left.unreadable_or_special
        + left.too_large
        + left.database_files
        + left.nested_repos
        + left.tool_state
}

/// What a snapshot does not hold, one line for each reason.
pub fn omission_summary(left: &Omissions) -> Vec<String> {
    let mut notes = Vec::new();
    let mut untracked = skipped_untracked(left);
    if let Some(why) = &left.wholesale {
        let detail = left.wholesale_detail.as_deref().filter(|d| !d.is_empty());
        let detail = detail
            .map(|detail| format!(": {detail}"))
            .unwrap_or_default();
        notes.push(format!("Skipped untracked snapshot ({why}{detail})"));
        untracked = 0;
    }
    let files = |kind: &'static str, end: &'static str| {
        move |one: bool| format!("{kind} file{} {end}", if one { "" } else { "s" })
    };
    let mut line = |count: usize, what: &dyn Fn(bool) -> String| {
        if count > 0 {
            notes.push(format!("{count} {}", what(count == 1)));
        }
    };
    line(untracked, &files("untracked", "skipped by cap"));
    line(left.env_files, &files(".env", "excluded"));
    line(left.secret_flagged, &files("secret-flagged", "excluded"));
    line(
        left.unreadable_or_special,
        &files("unreadable or special", "skipped"),
    );
    line(left.too_large, &files("oversized", "skipped"));
    line(left.database_files, &files("database", "not included"));
    line(left.nested_repos, &|one| {
        format!(
            "nested {} skipped",
            if one { "repository" } else { "repositories" }
        )
    });
    line(left.tool_state, &files("tool-state", "skipped"));
    notes
}

/// The turns a query finds, as indexes into the list.
pub fn filter_turns(entries: &[TurnCheckpointSummary], query: &str) -> Vec<usize> {
    let needle = query.trim().to_lowercase();
    let has = |text: &str| text.to_lowercase().contains(&needle);
    let some = |text: &Option<String>| text.as_deref().is_some_and(has);
    entries
        .iter()
        .enumerate()
        .filter(|(_, turn)| {
            has(&turn.label)
                || has(&turn.id)
                || has(&turn.commit)
                || some(&turn.branch)
                || some(&turn.session_id)
                || some(&turn.event)
        })
        .map(|(at, _)| at)
        .collect()
}

/// `label`, or the id of a turn without one.
pub fn turn_name(turn: &TurnCheckpointSummary) -> &str {
    if turn.label.trim().is_empty() {
        &turn.id
    } else {
        &turn.label
    }
}

pub fn relative_turn_time(at: i64, now: i64) -> String {
    if at <= 0 {
        return String::new();
    }
    match (now - at).max(0) / 60 {
        0 => "just now".into(),
        minutes @ 1..=59 => format!("{minutes}m ago"),
        minutes @ 60..=1439 => format!("{}h ago", minutes / 60),
        minutes => format!("{}d ago", minutes / 1440),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_left_out_is_counted_and_named() {
        let capped = Omissions {
            untracked_found: 5,
            untracked_admitted: 3,
            env_files: 1,
            secret_flagged: 2,
            too_large: 1,
            wholesale: Some("cap_bytes".into()),
            wholesale_detail: Some("12 MB".into()),
            ..Omissions::default()
        };
        assert_eq!(total_omitted(&capped), 6);
        assert_eq!(
            omission_summary(&capped),
            [
                "Skipped untracked snapshot (cap_bytes: 12 MB)",
                "1 .env file excluded",
                "2 secret-flagged files excluded",
                "1 oversized file skipped",
            ]
        );
        let each = Omissions {
            untracked_found: 4,
            untracked_admitted: 1,
            unreadable_or_special: 2,
            database_files: 1,
            nested_repos: 1,
            ..Omissions::default()
        };
        assert_eq!(total_omitted(&each), 7);
        assert_eq!(
            omission_summary(&each),
            [
                "3 untracked files skipped by cap",
                "2 unreadable or special files skipped",
                "1 database file not included",
                "1 nested repository skipped",
            ]
        );
    }

    #[test]
    fn turns_are_found_by_what_they_are_called() {
        let turn = |id: &str, label: &str, branch: &str, session: &str| TurnCheckpointSummary {
            id: id.into(),
            label: label.into(),
            branch: Some(branch.into()),
            session_id: Some(session.into()),
            ..TurnCheckpointSummary::default()
        };
        let turns = [
            turn("t-1", "Implement billing", "feat/pay", "s"),
            turn("t-2", " ", "main", "codex-9"),
        ];
        assert_eq!(filter_turns(&turns, " "), [0, 1]);
        assert_eq!(filter_turns(&turns, "FEAT/pay"), [0]);
        assert_eq!(filter_turns(&turns, "codex-9"), [1]);
        assert_eq!(
            (turn_name(&turns[0]), turn_name(&turns[1])),
            ("Implement billing", "t-2")
        );
    }

    #[test]
    fn times_are_short() {
        let now = 1_700_005_000;
        for (ago, want) in [
            (30, "just now"),
            (300, "5m ago"),
            (7_200, "2h ago"),
            (172_800, "2d ago"),
        ] {
            assert_eq!(relative_turn_time(now - ago, now), want);
        }
        assert_eq!(relative_turn_time(0, now), "");
    }
}
