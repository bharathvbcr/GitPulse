// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Ending a race, and getting the work of its lanes back (`retiredLanes.ts`).

use waylode_gpui_views::kit::DialogSpec;

use crate::text::count;
use crate::wire::{BestOfNCandidateResult, BestOfNRaceView, ComparisonRow};

const RETIRED_REF_PREFIX: &str = "refs/waylode/retired/";

/// The lanes that ending the race would still remove.
pub fn lanes_left(race: &BestOfNRaceView) -> Vec<&BestOfNCandidateResult> {
    let gone = |c: &&BestOfNCandidateResult| matches!(c.status.as_str(), "retired" | "promoted");
    race.candidates.iter().filter(|c| !gone(c)).collect()
}

/// A promoted race can have losers left that could not be saved or removed;
/// cancelling it again finishes those.
pub fn can_cancel(race: &BestOfNRaceView) -> bool {
    match race.status.as_str() {
        "cancelled" => false,
        "promoted" => !lanes_left(race).is_empty(),
        _ => true,
    }
}

/// `rows` is a fresh comparison, or `None` when it could not be read.
pub fn cancel_message(race: &BestOfNRaceView, rows: Option<&[ComparisonRow]>) -> String {
    let left = lanes_left(race);
    let row = |lane: &&&BestOfNCandidateResult| {
        rows.unwrap_or_default()
            .iter()
            .find(|row| row.candidate_id == lane.id)
    };
    let unknown = left
        .iter()
        .filter(|lane| row(lane).is_none_or(|r| r.dirty_unknown))
        .count();
    let dirty = left
        .iter()
        .filter(|lane| row(lane).is_some_and(|r| r.dirty_files > 0))
        .count();
    let lanes = |n| count(n, "worktree");
    let mut parts = Vec::new();
    if dirty > 0 {
        let have = if dirty == 1 { "has" } else { "have" };
        parts.push(format!(
            "{dirty} of {} {have} uncommitted files.",
            lanes(left.len())
        ));
    } else if unknown == 0 {
        parts.push("No worktree has uncommitted files.".into());
    }
    if unknown > 0 {
        let lanes = lanes(unknown);
        parts.push(format!(
            "Waylode couldn't fully check {lanes} for uncommitted files."
        ));
    }
    parts.extend([
        "This stops the agents and removes each worktree and its branch.".into(),
        "Waylode first saves each worktree's commits and uncommitted files in this repository and shows how to get them back.".into(),
        "A worktree that can't be saved, or that a program is still running in, stays, and Waylode says why.".into(),
        "Not saved: files that Git ignores, and commits an agent threw away itself, for example with a reset.".into(),
    ]);
    parts.join(" ")
}

pub fn cancel_question(race: &BestOfNRaceView, rows: Option<&[ComparisonRow]>) -> DialogSpec {
    let (title, yes) = if race.status == "promoted" {
        ("Remove the remaining worktrees?", "Remove worktrees")
    } else {
        ("Cancel this race?", "Cancel race")
    };
    DialogSpec::confirm(title, cancel_message(race, rows), yes).destructive()
}

#[derive(Debug, PartialEq, Eq)]
pub struct SavedState {
    pub label: &'static str,
    /// Brings it back as a branch.
    pub command: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SavedLane {
    pub candidate: String,
    pub text: String,
    /// Oldest first.
    pub states: Vec<SavedState>,
}

fn state_label(name: &str) -> &'static str {
    match name.rsplit('-').next().unwrap_or(name) {
        "files" => "Commits, and files as they were on disk",
        "staged" => "Staged version, where it differs from the files on disk",
        "commits" => "Commits",
        _ => "Saved work",
    }
}

pub fn restore_command(name: &str) -> String {
    format!(
        "git branch {} {name}",
        name.replacen(RETIRED_REF_PREFIX, "restored/", 1)
    )
}

/// Where the work of retired lanes is, one note per lane that had any.
pub fn saved_lanes(race: &BestOfNRaceView) -> Vec<SavedLane> {
    let note = |lane: &BestOfNCandidateResult| {
        let refs = &lane.saved_refs;
        let mut parts = vec!["commits".to_string()];
        if lane.saved_files > 0 {
            parts.push(count(lane.saved_files, "uncommitted file"));
        }
        if refs.iter().any(|name| name.ends_with("-staged")) {
            parts.push("a separate staged version".into());
        }
        let what = match parts.as_slice() {
            [a, b, c] => format!("{a}, {b} and {c}"),
            parts => parts.join(" and "),
        };
        let how = if refs.len() == 1 {
            "To get them back as a branch, run this in the repository:".into()
        } else {
            format!("There are {} saved states, oldest first. To get one back as a branch, run its line in the repository:", refs.len())
        };
        let state = |name: &String| SavedState {
            label: state_label(name),
            command: restore_command(name),
        };
        SavedLane {
            candidate: lane.id.clone(),
            text: format!("{}: {what} are saved. {how}", lane.label),
            states: refs.iter().map(state).collect(),
        }
    };
    race.candidates
        .iter()
        .filter(|lane| !lane.saved_refs.is_empty())
        .map(note)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::model::tests::{lane, race, row};
    use super::*;

    const REF: &str = "refs/waylode/retired/race-1/cand-2/1-files";

    fn three() -> BestOfNRaceView {
        let lanes = ["cand-1", "cand-2", "cand-3"].map(|id| lane(id, "completed"));
        race("ready_for_selection", lanes.into())
    }

    fn dirty(id: &str, files: usize, unknown: bool) -> ComparisonRow {
        ComparisonRow {
            dirty_files: files,
            dirty_unknown: unknown,
            ..row(id, "completed", None)
        }
    }

    fn message(counts: [usize; 3]) -> String {
        let rows = [0, 1, 2].map(|i| dirty(&format!("cand-{}", i + 1), counts[i], false));
        cancel_message(&three(), Some(&rows))
    }

    #[test]
    fn it_names_how_many_lanes_have_uncommitted_files() {
        assert!(message([0, 4, 1]).contains("2 of 3 worktrees have uncommitted files."));
        assert!(message([0, 4, 0]).contains("1 of 3 worktrees has uncommitted files."));
        let clean = message([0, 0, 0]);
        for part in [
            "No worktree has uncommitted files.",
            "saves each worktree's commits and uncommitted files",
            "Not saved: files that Git ignores",
            "commits an agent threw away itself",
            "A worktree that can't be saved, or that a program is still running in, stays, and Waylode says why.",
        ] {
            assert!(clean.contains(part), "{part}");
        }
    }

    #[test]
    fn a_lane_that_was_not_checked_is_never_called_clean() {
        let failed = cancel_message(&three(), None);
        assert!(
            failed.contains("couldn't fully check 3 worktrees")
                && !failed.contains("No worktree has")
        );
        let rows = [
            dirty("cand-1", 0, false),
            dirty("cand-2", 9, true),
            dirty("cand-3", 0, false),
        ];
        let partly = cancel_message(&three(), Some(&rows));
        assert!(partly.contains("1 of 3 worktrees has uncommitted files."));
        assert!(partly.contains("couldn't fully check 1 worktree "));
    }

    #[test]
    fn only_lanes_that_are_still_there_count() {
        let partial = race(
            "x",
            vec![lane("cand-1", "retired"), lane("cand-2", "completed")],
        );
        let rows = [dirty("cand-1", 7, false), dirty("cand-2", 0, false)];
        assert!(cancel_message(&partial, Some(&rows)).contains("No worktree has"));
    }

    #[test]
    fn a_promoted_race_with_a_lane_left_can_be_finished() {
        let promoted = |loser| race("promoted", vec![lane("a", "promoted"), lane("b", loser)]);
        assert!(can_cancel(&promoted("completed")) && !can_cancel(&promoted("retired")));
        assert!(can_cancel(&three()));
        assert!(!can_cancel(&BestOfNRaceView {
            status: "cancelled".into(),
            ..three()
        }));
    }

    fn saved(refs: &[String], files: usize) -> Vec<SavedLane> {
        let mut one = lane("cand-2", "retired");
        one.saved_refs = refs.to_vec();
        one.saved_files = files;
        saved_lanes(&race("x", vec![lane("cand-1", "completed"), one]))
    }

    #[test]
    fn saved_work_has_a_command_that_brings_it_back() {
        let notes = saved(&[REF.into()], 3);
        assert_eq!(notes.len(), 1);
        assert!(notes[0]
            .text
            .contains("Lane cand-2: commits and 3 uncommitted files are saved."));
        let want = SavedState {
            label: "Commits, and files as they were on disk",
            command: format!("git branch restored/race-1/cand-2/1-files {REF}"),
        };
        assert_eq!(notes[0].states, [want]);
        assert!(saved(&[REF.into()], 1)[0]
            .text
            .contains("1 uncommitted file are saved"));
        assert!(saved(&[REF.into()], 0)[0]
            .text
            .contains("commits are saved."));
    }

    #[test]
    fn several_saved_states_are_told_apart() {
        let refs = ["1-files", "2-staged", "3-commits"].map(|end| REF.replace("1-files", end));
        let note = &saved(&refs, 1)[0];
        assert!(note
            .text
            .contains("commits, 1 uncommitted file and a separate staged version are saved"));
        assert!(note.text.contains("3 saved states, oldest first"));
        let labels: Vec<_> = note.states.iter().map(|s| s.label).collect();
        assert_eq!(
            labels[1],
            "Staged version, where it differs from the files on disk"
        );
        assert_eq!(labels[2], "Commits");
    }

    #[test]
    fn the_ref_prefix_is_the_one_the_host_writes() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../../src-tauri/src/engine/retired_lane.rs"
        );
        let host = std::fs::read_to_string(path).unwrap();
        assert!(host.contains(&format!(
            "RETIRED_REF_PREFIX: &str = \"{RETIRED_REF_PREFIX}\""
        )));
        for kind in ["files", "staged", "commits"] {
            assert!(host.contains(&format!("=> \"{kind}\"")));
        }
    }
}
