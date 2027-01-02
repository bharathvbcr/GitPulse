// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a branch or a tag says when it is pointed at. Port of
//! `src/lib/branches/branchTooltip.ts`.

use waylode_gpui_views::kit::format::{plural, relative_time};

use super::health::{health, STALE_DAYS};
use super::pull_request;
use crate::wire::{BranchInfo, PullRequestInfo, TagInfo};

pub fn branch(branch: &BranchInfo, pr: Option<&PullRequestInfo>, now: i64) -> String {
    let mut lines = vec![branch.name.clone()];
    let mut push = |line: String| {
        if !line.is_empty() {
            lines.push(line);
        }
    };
    push(branch.last_summary.trim().to_string());
    let mut by = vec![branch.last_author.trim().to_string()];
    if branch.last_commit_timestamp > 0 {
        by.push(relative_time(branch.last_commit_timestamp, now));
    }
    by.retain(|part| !part.is_empty());
    push(by.join(" · "));

    let mut facts = Vec::new();
    let mut counts = Vec::new();
    if branch.ahead_count > 0 {
        counts.push(format!("ahead {}", branch.ahead_count));
    }
    if branch.behind_count > 0 {
        counts.push(format!("behind {}", branch.behind_count));
    }
    if !counts.is_empty() {
        facts.push(counts.join(", "));
    }
    if !branch.is_remote && branch.commits_ahead_of_base > 0 && !branch.is_current {
        facts.push(format!("+{} vs base", branch.commits_ahead_of_base));
    }
    let named = |name: &Option<String>| {
        let name = name.as_deref().unwrap_or("").trim();
        (!name.is_empty()).then(|| name.to_string())
    };
    let upstream = named(&branch.upstream).or_else(|| {
        branch
            .is_remote
            .then(|| named(&branch.remote_name))
            .flatten()
    });
    if let Some(upstream) = upstream {
        facts.push(format!("tracks {upstream}"));
    }
    for (on, word) in [
        (branch.is_default, "default"),
        (branch.is_current, "checked out"),
        (branch.is_gone, "upstream gone"),
    ] {
        if on {
            facts.push(word.to_string());
        }
    }
    push(facts.join(" · "));
    push(pr.map(pull_request::line).unwrap_or_default());
    let health = health(branch, now, STALE_DAYS);
    if health.needs_attention() {
        push(format!("{} — {}", health.title, health.detail));
    }
    lines.join("\n")
}

pub fn tag(tag: &TagInfo) -> String {
    let mut lines = vec![format!("Tag {}", tag.name)];
    let message = tag.message.as_deref().unwrap_or("").trim();
    if !message.is_empty() {
        lines.push(message.to_string());
    }
    if !tag.commit_id.is_empty() {
        lines.push(tag.commit_id.chars().take(12).collect());
    }
    let base = tag.compared_to.as_deref().unwrap_or("").trim();
    if !base.is_empty() {
        let commits = |count| plural(count, "commit", "commits");
        lines.push(match (tag.commits_ahead_of_base, tag.commits_behind_base) {
            (0, _) => format!("Every commit is already in {base}."),
            (ahead, 0) => format!("{} not in {base}", commits(ahead)),
            (ahead, behind) => {
                format!(
                    "{} not in {base}, {} behind",
                    commits(ahead),
                    commits(behind)
                )
            }
        });
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::super::branch as sample;
    use super::*;

    const NOW: i64 = 1_780_000_000;

    #[test]
    fn a_branch_says_who_when_and_against_what() {
        let text = branch(
            &BranchInfo {
                last_commit_timestamp: NOW - 3600,
                ahead_count: 2,
                behind_count: 1,
                is_gone: true,
                ..sample("feat/x")
            },
            None,
            NOW,
        );
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines[0], "feat/x");
        assert_eq!(lines[1], "work");
        assert!(lines[2].starts_with("Ada · "));
        assert_eq!(
            lines[3],
            "ahead 2, behind 1 · +1 vs base · tracks origin/feat/x · upstream gone"
        );
        assert!(lines[4].starts_with("Upstream gone — "));
    }

    #[test]
    fn nothing_is_said_about_what_is_not_known() {
        let bare = BranchInfo {
            name: "x".into(),
            is_current: true,
            ..Default::default()
        };
        assert_eq!(branch(&bare, None, NOW), "x\nchecked out");
        let remote = BranchInfo {
            name: "origin/x".into(),
            is_remote: true,
            remote_name: Some("origin".into()),
            commits_ahead_of_base: 4,
            ..Default::default()
        };
        assert_eq!(branch(&remote, None, NOW), "origin/x\ntracks origin");
    }

    #[test]
    fn a_tag_says_how_far_it_is_from_its_base() {
        let v1 = TagInfo {
            name: "v1".into(),
            commit_id: "0123456789abcdef".into(),
            message: Some(" First \n".into()),
            commits_ahead_of_base: 2,
            commits_behind_base: 1,
            compared_to: Some("main".into()),
        };
        assert_eq!(
            tag(&v1),
            "Tag v1\nFirst\n0123456789ab\n2 commits not in main, 1 commit behind"
        );
        let level = TagInfo {
            commits_ahead_of_base: 0,
            ..v1.clone()
        };
        assert!(tag(&level).ends_with("Every commit is already in main."));
        let alone = TagInfo {
            compared_to: None,
            ..v1
        };
        assert!(tag(&alone).ends_with("0123456789ab"));
    }
}
