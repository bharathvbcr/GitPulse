// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whether a branch needs a look. Port of `src/lib/branches/health.ts`.

use waylode_gpui_views::kit::format::plural;
use waylode_gpui_views::kit::widgets::Tone;

use crate::wire::BranchInfo;

pub const STALE_DAYS: i64 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    Healthy,
    Current,
    Unpublished,
    Merged,
    Behind,
    Diverged,
    Stale,
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Healthy,
    Info,
    Warn,
    Attention,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Health {
    pub code: Code,
    pub level: Level,
    pub title: &'static str,
    pub detail: String,
}

impl Health {
    pub fn needs_attention(&self) -> bool {
        matches!(self.level, Level::Warn | Level::Attention)
    }

    pub fn tone(&self) -> Tone {
        match self.level {
            Level::Healthy => Tone::Ok,
            Level::Info => Tone::Info,
            Level::Warn => Tone::Warn,
            Level::Attention => Tone::Danger,
        }
    }
}

/// Whole days since the last commit; `None` when its date is not known.
pub fn age_in_days(branch: &BranchInfo, now: i64) -> Option<i64> {
    let at = branch.last_commit_timestamp;
    (at > 0).then(|| ((now - at).max(0)) / 86_400)
}

pub fn health(branch: &BranchInfo, now: i64, stale_days: i64) -> Health {
    let commits = |count| plural(count, "commit", "commits");
    let base = branch.compared_to.as_deref().unwrap_or("the base");
    let (ahead, behind) = (branch.commits_ahead_of_base, branch.commits_behind_base);
    let say = |code, level, title, detail| Health {
        code,
        level,
        title,
        detail,
    };
    if branch.is_gone {
        return say(
            Code::Gone,
            Level::Attention,
            "Upstream gone",
            format!(
                "The upstream {} no longer exists on the remote. That does not show this branch was merged: check its commits before deleting it.",
                branch.upstream.as_deref().unwrap_or("branch")
            ),
        );
    }
    if branch.is_default {
        return say(
            Code::Healthy,
            Level::Healthy,
            "Default branch",
            "The branch other branches are compared against.".into(),
        );
    }
    if let (0, 1.., Some(base)) = (ahead, behind, branch.compared_to.as_deref()) {
        return say(
            Code::Merged,
            Level::Info,
            "Merged",
            format!("Every commit is already in {base}. Safe to delete."),
        );
    }
    if ahead > 0 && behind > 0 {
        return say(
            Code::Diverged,
            Level::Warn,
            "Diverged",
            format!(
                "{} ahead and {} behind {base}. Rebase or merge before it can land cleanly.",
                commits(ahead),
                commits(behind)
            ),
        );
    }
    if let Some(days) = age_in_days(branch, now).filter(|days| *days >= stale_days.max(1)) {
        let author = match branch.last_author.as_str() {
            "" => "an unknown author",
            author => author,
        };
        let days = plural(usize::try_from(days).unwrap_or(0), "day", "days");
        return say(
            Code::Stale,
            Level::Warn,
            "Stale",
            format!("No commits for {days}. The last was by {author}."),
        );
    }
    if behind > 0 {
        return say(
            Code::Behind,
            Level::Info,
            "Behind",
            format!("{} behind {base}.", commits(behind)),
        );
    }
    if branch.upstream.is_none() && !branch.is_remote {
        return say(
            Code::Unpublished,
            Level::Info,
            "Not published",
            "This branch has no upstream. Push it to share the work.".into(),
        );
    }
    if branch.is_current {
        return say(
            Code::Current,
            Level::Healthy,
            "Up to date",
            "The checked-out branch is current with its base.".into(),
        );
    }
    say(
        Code::Healthy,
        Level::Healthy,
        "Healthy",
        "Up to date with its base, with recent activity.".into(),
    )
}

#[cfg(test)]
mod tests {
    use super::super::branch;
    use super::*;

    const NOW: i64 = 1_780_000_000;

    fn aged(days: i64) -> BranchInfo {
        BranchInfo {
            last_commit_timestamp: NOW - days * 86_400,
            ..branch("feature/x")
        }
    }

    fn with(ahead: usize, behind: usize, days: i64) -> BranchInfo {
        BranchInfo {
            commits_ahead_of_base: ahead,
            commits_behind_base: behind,
            ..aged(days)
        }
    }

    fn code(branch: &BranchInfo) -> Code {
        health(branch, NOW, STALE_DAYS).code
    }

    #[test]
    fn age_is_in_whole_days_and_never_negative() {
        assert_eq!(age_in_days(&aged(0), NOW), Some(0));
        assert_eq!(age_in_days(&aged(45), NOW), Some(45));
        assert_eq!(age_in_days(&aged(-10), NOW), Some(0));
        assert_ne!(code(&aged(-10)), Code::Stale);
        assert_eq!(age_in_days(&branch("x"), NOW), None);
    }

    #[test]
    fn a_fresh_branch_is_healthy_and_an_old_one_stale() {
        let fresh = health(&aged(1), NOW, STALE_DAYS);
        assert_eq!((fresh.code, fresh.level), (Code::Healthy, Level::Healthy));
        assert!(!fresh.needs_attention());
        let old = health(&aged(45), NOW, STALE_DAYS);
        assert_eq!((old.code, old.level), (Code::Stale, Level::Warn));
        assert!(old.detail.contains("45 days") && old.detail.contains("Ada"));
        assert_ne!(code(&aged(29)), Code::Stale);
        assert_eq!(code(&aged(30)), Code::Stale);
        assert_eq!(health(&aged(10), NOW, 7).code, Code::Stale);
        assert_eq!(health(&aged(10), NOW, 0).code, Code::Stale);
    }

    #[test]
    fn merged_needs_the_base_to_have_moved() {
        let merged = health(&with(0, 1, 1), NOW, STALE_DAYS);
        assert_eq!(merged.code, Code::Merged);
        assert!(merged.detail.contains("main") && merged.detail.contains("Safe to delete"));
        assert_ne!(code(&with(0, 0, 1)), Code::Merged);
        assert_eq!(code(&with(0, 1, 200)), Code::Merged);
        let unknown_base = BranchInfo {
            compared_to: None,
            ..with(0, 4, 1)
        };
        assert_eq!(code(&unknown_base), Code::Behind);
    }

    #[test]
    fn a_gone_upstream_is_no_proof_of_a_merge() {
        let gone = BranchInfo {
            is_gone: true,
            ..with(0, 0, 400)
        };
        let gone = health(&gone, NOW, STALE_DAYS);
        assert_eq!((gone.code, gone.level), (Code::Gone, Level::Attention));
        assert!(gone.needs_attention());
        assert!(gone.detail.contains("does not show"));
    }

    #[test]
    fn divergence_outranks_age() {
        let split = health(&with(3, 5, 90), NOW, STALE_DAYS);
        assert_eq!((split.code, split.level), (Code::Diverged, Level::Warn));
        assert!(split.detail.contains("3 commits ahead"));
        assert!(split.detail.contains("5 commits behind"));
    }

    #[test]
    fn unpublished_and_default_branches_are_not_broken() {
        let local = BranchInfo {
            upstream: None,
            ..with(2, 0, 1)
        };
        let local = health(&local, NOW, STALE_DAYS);
        assert_eq!((local.code, local.level), (Code::Unpublished, Level::Info));
        let default = BranchInfo {
            is_default: true,
            ..with(0, 9, 1)
        };
        assert_eq!(code(&default), Code::Healthy);
        let current = BranchInfo {
            is_current: true,
            ..aged(1)
        };
        assert_eq!(code(&current), Code::Current);
    }

    #[test]
    fn every_verdict_explains_itself() {
        for branch in [aged(1), with(0, 1, 1), with(1, 1, 1), aged(90)] {
            let health = health(&branch, NOW, STALE_DAYS);
            assert!(!health.title.is_empty());
            assert!(health.detail.len() > 10 && health.detail.ends_with('.'));
        }
    }
}
