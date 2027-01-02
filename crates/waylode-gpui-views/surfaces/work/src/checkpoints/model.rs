// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Ported from `diff/turnCheckpoints.ts`, and the files of a patch.

use std::ops::Range;

use waylode_gpui_views::kit::format::plural;

use crate::wire::{Omissions, TurnCheckpointSummary};

fn skipped_untracked(it: &Omissions) -> usize {
    it.untracked_found.saturating_sub(it.untracked_admitted)
}

/// Files a checkpoint left out.
pub fn omitted_files(it: &Omissions) -> usize {
    let parts = [
        skipped_untracked(it),
        it.env_files,
        it.secret_flagged,
        it.unreadable_or_special,
        it.too_large,
        it.database_files,
        it.nested_repos,
        it.tool_state,
    ];
    parts.into_iter().fold(0, usize::saturating_add)
}

pub fn omission_notes(it: &Omissions) -> Vec<String> {
    let mut out = Vec::new();
    let skipped = skipped_untracked(it);
    if let Some(wholesale) = it.wholesale.as_ref().filter(|why| !why.is_empty()) {
        let detail = it
            .wholesale_detail
            .as_ref()
            .map(|detail| format!(": {detail}"));
        out.push(format!(
            "Skipped untracked snapshot ({wholesale}{})",
            detail.unwrap_or_default()
        ));
    } else if skipped > 0 {
        let files = plural(skipped, "untracked file", "untracked files");
        out.push(format!("{files} skipped by cap"));
    }
    let parts = [
        (it.env_files, ".env file", ".env files", "excluded"),
        (
            it.secret_flagged,
            "secret-flagged file",
            "secret-flagged files",
            "excluded",
        ),
        (
            it.unreadable_or_special,
            "unreadable or special file",
            "unreadable or special files",
            "skipped",
        ),
        (it.too_large, "oversized file", "oversized files", "skipped"),
        (
            it.database_files,
            "database file",
            "database files",
            "not included",
        ),
        (
            it.nested_repos,
            "nested repository",
            "nested repositories",
            "skipped",
        ),
        (
            it.tool_state,
            "tool-state file",
            "tool-state files",
            "skipped",
        ),
    ];
    for (count, one, many, what) in parts.into_iter().filter(|(count, ..)| *count > 0) {
        out.push(format!("{} {what}", plural(count, one, many)));
    }
    out
}

/// The places of the turns that match.
pub fn filter_turns(turns: &[TurnCheckpointSummary], query: &str) -> Vec<usize> {
    let needle = query.trim().to_lowercase();
    let fits = |turn: &TurnCheckpointSummary| {
        let or = |text: &Option<String>| text.clone().unwrap_or_default();
        let fields = [
            turn.label.clone(),
            or(&turn.branch),
            or(&turn.session_id),
            turn.id.clone(),
            or(&turn.event),
            turn.commit.clone(),
        ];
        fields
            .iter()
            .any(|field| field.to_lowercase().contains(&needle))
    };
    (0..turns.len())
        .filter(|at| needle.is_empty() || fits(&turns[*at]))
        .collect()
}

/// Never in the future, and nothing for a time that was not recorded.
pub fn turn_time(at: i64, now: i64) -> String {
    if at <= 0 {
        return String::new();
    }
    match (now - at).max(0) {
        0..60 => "just now".into(),
        ago @ 60..3_600 => format!("{}m ago", ago / 60),
        ago @ 3_600..86_400 => format!("{}h ago", ago / 3_600),
        ago => format!("{}d ago", ago / 86_400),
    }
}

/// The turn before this one. The list has the newest first.
pub fn previous_turn<'a>(turns: &'a [TurnCheckpointSummary], id: &str) -> Option<&'a str> {
    let at = turns.iter().position(|turn| turn.id == id)?;
    turns.get(at + 1).map(|turn| turn.id.as_str())
}

/// One file of a patch: its path, its lines, and what was added and removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchFile {
    pub path: String,
    /// Bytes of the patch.
    pub text: Range<usize>,
    pub lines: usize,
    pub added: usize,
    pub removed: usize,
}

fn header_path(line: &str) -> Option<&str> {
    let named = line
        .strip_prefix("+++ ")
        .or_else(|| line.strip_prefix("--- "))?;
    let named = named.trim_end_matches('\t');
    (named != "/dev/null").then(|| {
        let plain = named
            .strip_prefix("b/")
            .or_else(|| named.strip_prefix("a/"));
        plain.unwrap_or(named)
    })
}

/// Splits at the lines that begin a file. Lines of content always start with a
/// space, a plus, a minus or a backslash, so none of them looks like one.
pub fn patch_files(patch: &str) -> Vec<PatchFile> {
    let mut out: Vec<PatchFile> = Vec::new();
    let mut at = 0;
    let mut in_hunk = false;
    for line in patch.split_inclusive('\n') {
        let start = at;
        at += line.len();
        let text = line.trim_end_matches(['\n', '\r']);
        if text.starts_with("diff ") || out.is_empty() {
            in_hunk = false;
            let named = text.rsplit_once(" b/").map_or("", |(_, path)| path);
            out.push(PatchFile {
                path: named.into(),
                text: start..at,
                lines: 0,
                added: 0,
                removed: 0,
            });
        }
        let Some(file) = out.last_mut() else { continue };
        file.text.end = at;
        file.lines += 1;
        if text.starts_with("@@") {
            in_hunk = true;
        } else if in_hunk {
            file.added += usize::from(text.starts_with('+'));
            file.removed += usize::from(text.starts_with('-'));
        } else if let Some(path) = header_path(text) {
            file.path = path.into();
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn omissions() -> Omissions {
        Omissions {
            untracked_found: 2,
            untracked_admitted: 2,
            ..Default::default()
        }
    }

    pub fn turn(id: &str, label: &str) -> TurnCheckpointSummary {
        TurnCheckpointSummary {
            id: id.into(),
            ref_name: format!("refs/gitpulse/turns/repo/{id}"),
            commit: "abcdef123456".into(),
            parent: Some("000000111111".into()),
            created_at: 1_700_000_000,
            label: label.into(),
            files: 3,
            additions: 20,
            deletions: 5,
            stats_complete: true,
            omissions: omissions(),
            ..Default::default()
        }
    }

    #[test]
    fn what_was_left_out_is_counted_and_named() {
        let all = Omissions {
            untracked_found: 5,
            untracked_admitted: 3,
            env_files: 1,
            secret_flagged: 2,
            too_large: 1,
            wholesale: Some("cap_bytes".into()),
            wholesale_detail: Some("12 MB".into()),
            ..omissions()
        };
        assert_eq!(omitted_files(&all), 6);
        let want = [
            "Skipped untracked snapshot (cap_bytes: 12 MB)",
            "1 .env file excluded",
            "2 secret-flagged files excluded",
            "1 oversized file skipped",
        ];
        assert_eq!(omission_notes(&all), want);

        let each = Omissions {
            untracked_found: 4,
            untracked_admitted: 1,
            unreadable_or_special: 2,
            database_files: 1,
            nested_repos: 1,
            ..omissions()
        };
        assert_eq!(omitted_files(&each), 7);
        let want = [
            "3 untracked files skipped by cap",
            "2 unreadable or special files skipped",
            "1 database file not included",
            "1 nested repository skipped",
        ];
        assert_eq!(omission_notes(&each), want);
        assert!(omission_notes(&omissions()).is_empty());
    }

    #[test]
    fn turns_are_found_by_any_of_their_names() {
        let turns = [
            TurnCheckpointSummary {
                branch: Some("feat/pay".into()),
                ..turn("t-1", "Implement billing")
            },
            TurnCheckpointSummary {
                session_id: Some("codex-9".into()),
                ..turn("t-2", "Refactor sidebar")
            },
        ];
        assert_eq!(filter_turns(&turns, " "), [0, 1]);
        assert_eq!(filter_turns(&turns, "feat/PAY"), [0]);
        assert_eq!(filter_turns(&turns, "codex-9"), [1]);
        assert_eq!(previous_turn(&turns, "t-1"), Some("t-2"));
        assert_eq!(previous_turn(&turns, "t-2"), None);
    }

    #[test]
    fn times_are_short() {
        let now = 1_700_005_000;
        let of = |ago| turn_time(now - ago, now);
        assert_eq!(
            [of(30), of(300), of(7_200), of(172_800)],
            ["just now", "5m ago", "2h ago", "2d ago"]
        );
        assert_eq!([of(-900), turn_time(0, now)], ["just now", ""]);
    }

    #[test]
    fn a_patch_is_split_by_file() {
        let patch = "diff --git a/old.rs b/new.rs\nrename from old.rs\n--- a/old.rs\n+++ b/new.rs\n@@ -1 +1,2 @@\n--- a/not a header\n+++ b/nor this\n+diff --git a/x b/x\n\
                     diff --git a/gone b/gone\n--- a/gone\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n\
                     diff --git a/pic.png b/pic.png\nBinary files differ\n";
        let files = patch_files(patch);
        let told: Vec<_> = files
            .iter()
            .map(|f| (f.path.as_str(), f.added, f.removed))
            .collect();
        assert_eq!(told, [("new.rs", 2, 1), ("gone", 0, 1), ("pic.png", 0, 0)]);
        assert!(patch[files[1].text.clone()].starts_with("diff --git a/gone"));
        assert_eq!(
            files.iter().map(|f| f.lines).sum::<usize>(),
            patch.lines().count()
        );
        assert!(patch_files("").is_empty());
    }
}
