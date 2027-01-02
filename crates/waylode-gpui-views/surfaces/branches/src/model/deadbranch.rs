// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The cleanup of stale branches. Port of `src/lib/branches/deadbranch.ts`.

use std::collections::BTreeSet;

use waylode_gpui_views::kit::format::plural;
use waylode_gpui_views::kit::widgets::Tone;

use crate::wire::StaleBranchInfo;

pub fn age(days: i64) -> String {
    let (months, years) = (days / 30, days / 365);
    match days {
        ..=0 => "today".to_string(),
        1 => "1 day ago".to_string(),
        2..=29 => format!("{days} days ago"),
        _ if months == 1 => "1 month ago".to_string(),
        _ if months < 12 => format!("{months} months ago"),
        // Twelve months of thirty days end before the year does.
        _ if years <= 1 => "1 year ago".to_string(),
        _ => format!("{years} years ago"),
    }
}

/// How old the host calls it. A word this app does not know has no colour.
pub fn severity(word: &str) -> Tone {
    match word {
        "fresh" => Tone::Ok,
        "moderate" => Tone::Warn,
        "stale" => Tone::Danger,
        _ => Tone::Neutral,
    }
}

/// Whether it may be chosen: not protected and not in use by a checkout.
pub fn selectable(branch: &StaleBranchInfo) -> bool {
    !branch.is_protected && !branch.is_current_or_worktree
}

/// What is ticked when a scan is done: only what is merged.
pub fn preselect(branches: &[StaleBranchInfo]) -> BTreeSet<String> {
    branches
        .iter()
        .filter(|branch| selectable(branch) && branch.is_merged)
        .map(|branch| branch.full_ref.clone())
        .collect()
}

pub struct Filter<'a> {
    pub query: &'a str,
    pub min_days: u32,
    pub merged_only: bool,
    pub local_only: bool,
}

impl Filter<'_> {
    pub fn takes(&self, branch: &StaleBranchInfo) -> bool {
        let query = self.query.trim().to_lowercase();
        let named = query.is_empty()
            || branch.name.to_lowercase().contains(&query)
            || branch.last_author.to_lowercase().contains(&query);
        named
            && (branch.is_merged || branch.age_days >= i64::from(self.min_days))
            && (branch.is_merged || !self.merged_only)
            && (!branch.is_remote || !self.local_only)
    }
}

pub fn cleaned(deleted: usize, selected: usize) -> String {
    if deleted == selected {
        return format!("Cleaned {}.", plural(deleted, "branch", "branches"));
    }
    let word = if selected == 1 { "branch" } else { "branches" };
    format!("Cleaned {deleted} of {selected} selected {word}.")
}

/// What is asked before a cleanup: which branches go and what brings them back.
pub fn question(branches: &[&StaleBranchInfo], backup: bool, force: bool) -> String {
    let count = branches.len();
    let mut lines = vec![format!(
        "{} will be deleted:",
        plural(count, "branch", "branches")
    )];
    for branch in branches {
        let note = if branch.is_merged {
            ""
        } else {
            " (not merged)"
        };
        lines.push(format!("• {}{note}", branch.name));
    }
    lines.push(String::new());
    lines.push(
        if backup {
            "Their tips are saved to a backup file first, so they can be restored from Backups."
        } else {
            "No backup is made, so they can't be restored from here."
        }
        .to_string(),
    );
    if force {
        lines.push("Git's refusal to delete an unmerged branch is bypassed (-D).".to_string());
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stale(name: &str) -> StaleBranchInfo {
        StaleBranchInfo {
            name: name.into(),
            full_ref: format!("refs/heads/{name}"),
            short_name: name.into(),
            age_days: 60,
            is_merged: true,
            last_author: "Ada".into(),
            ..Default::default()
        }
    }

    const ALL: Filter = Filter {
        query: "",
        min_days: 30,
        merged_only: false,
        local_only: false,
    };

    #[test]
    fn ages_read_as_a_person_says_them() {
        for (days, text) in [
            (-3, "today"),
            (0, "today"),
            (1, "1 day ago"),
            (29, "29 days ago"),
            (30, "1 month ago"),
            (90, "3 months ago"),
            (362, "1 year ago"),
            (365, "1 year ago"),
            (800, "2 years ago"),
        ] {
            assert_eq!(age(days), text);
        }
    }

    #[test]
    fn only_merged_and_free_branches_are_ticked() {
        let all = [
            stale("merged"),
            StaleBranchInfo {
                is_merged: false,
                ..stale("open")
            },
            StaleBranchInfo {
                is_protected: true,
                ..stale("main")
            },
            StaleBranchInfo {
                is_current_or_worktree: true,
                ..stale("here")
            },
        ];
        assert_eq!(
            preselect(&all).into_iter().collect::<Vec<_>>(),
            ["refs/heads/merged"]
        );
    }

    #[test]
    fn filters_go_by_name_author_age_merge_and_place() {
        let branch = stale("Feat/Login");
        assert!(Filter {
            query: " login ",
            ..ALL
        }
        .takes(&branch));
        assert!(Filter {
            query: "ADA",
            ..ALL
        }
        .takes(&branch));
        assert!(!Filter {
            query: "bob",
            ..ALL
        }
        .takes(&branch));
        let young = StaleBranchInfo {
            age_days: 3,
            ..stale("young")
        };
        assert!(ALL.takes(&young), "a merged branch is listed at any age");
        assert!(!ALL.takes(&StaleBranchInfo {
            is_merged: false,
            ..young
        }));
        let open = StaleBranchInfo {
            is_merged: false,
            ..stale("open")
        };
        assert!(ALL.takes(&open));
        assert!(!Filter {
            merged_only: true,
            ..ALL
        }
        .takes(&open));
        let remote = StaleBranchInfo {
            is_remote: true,
            ..stale("origin/x")
        };
        assert!(!Filter {
            local_only: true,
            ..ALL
        }
        .takes(&remote));
    }

    #[test]
    fn a_partial_cleanup_says_so() {
        assert_eq!(cleaned(1, 1), "Cleaned 1 branch.");
        assert_eq!(cleaned(3, 3), "Cleaned 3 branches.");
        assert_eq!(cleaned(0, 1), "Cleaned 0 of 1 selected branch.");
        assert_eq!(cleaned(2, 3), "Cleaned 2 of 3 selected branches.");
    }

    #[test]
    fn the_question_names_every_branch_and_the_way_back() {
        let open = StaleBranchInfo {
            is_merged: false,
            ..stale("open")
        };
        let text = question(&[&stale("a"), &open], true, false);
        assert!(text.starts_with("2 branches will be deleted:\n• a\n• open (not merged)"));
        assert!(text.contains("backup file first") && !text.contains("-D"));
        let text = question(&[&open], false, true);
        assert!(text.contains("can't be restored") && text.contains("(-D)"));
    }
}
