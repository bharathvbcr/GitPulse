// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The questions asked before a commit is used to change something, and what
//! is said after. Ported from `src/lib/branches/{commitActions,resetPreview}.ts`.

use waylode_gpui_views::kit::format::plural;

use super::short;
use crate::wire::{BranchInfo, ResetPreview, RestoreLoss};

/// " (HEAD@{3})" when the list has a name for the commit.
pub fn labelled(label: Option<&str>) -> String {
    label.map_or_else(String::new, |label| format!(" ({label})"))
}

/// The title and the message of the reset question.
pub fn reset_question(preview: &ResetPreview, label: Option<&str>) -> (&'static str, String) {
    let subject = match &preview.branch {
        Some(branch) => format!("branch \"{branch}\""),
        None => "detached HEAD".into(),
    };
    let mut lines = vec![format!(
        "Move {subject} from {} to {}{}.",
        short(&preview.head, 7),
        short(&preview.target, 7),
        labelled(label)
    )];
    if preview.leaving_total == 0 {
        lines.push("No commits leave the branch.".into());
    } else {
        lines.push(String::new());
        lines.push(format!(
            "{} would leave the branch:",
            plural(preview.leaving_total, "commit", "commits")
        ));
        for commit in &preview.leaving {
            lines.push(format!(
                "  {} {}",
                short(&commit.commit_id, 7),
                commit.summary
            ));
        }
        let unlisted = preview.leaving_total.saturating_sub(preview.leaving.len());
        if unlisted > 0 {
            lines.push(format!("  …and {unlisted} more"));
        }
        lines.push(String::new());
        lines.push(match preview.unreachable_total {
            0 => "Every one of them is still reachable from another branch, tag or remote.".into(),
            1 => "1 of them is on no other branch, tag or remote; afterwards only the reflog will hold it.".into(),
            many => format!("{many} of them are on no other branch, tag or remote; afterwards only the reflog will hold them."),
        });
    }
    if preview.gaining_total > 0 {
        lines.push(String::new());
        lines.push(format!(
            "The branch would gain {} it does not have now.",
            plural(preview.gaining_total, "commit", "commits")
        ));
    }
    if preview.branch.is_none() {
        lines.push(String::new());
        lines.push("HEAD is detached, so no branch moves — only HEAD.".into());
    }
    lines.push(String::new());
    lines.push("Uncommitted changes are kept (git reset --keep); git refuses the reset if one would be overwritten.".into());
    let title = if preview.branch.is_some() {
        "Reset Branch Here"
    } else {
        "Move Detached HEAD Here"
    };
    (title, lines.join("\n"))
}

pub fn reset_done(preview: &ResetPreview) -> String {
    let left = if preview.leaving_total > 0 {
        format!(
            " — {} left the branch",
            plural(preview.leaving_total, "commit", "commits")
        )
    } else {
        String::new()
    };
    format!(
        "{} reset to {}{left}",
        preview.branch.as_deref().unwrap_or("HEAD"),
        short(&preview.target, 7)
    )
}

/// The local branches that can be moved without touching the checked out one.
pub fn movable(branches: &[BranchInfo]) -> Vec<String> {
    branches
        .iter()
        .filter(|branch| !branch.is_remote && !branch.is_current)
        .map(|branch| branch.name.clone())
        .collect()
}

pub fn move_question(commit: &str, label: Option<&str>, movable: &[String]) -> String {
    let named = movable[..movable.len().min(6)].join(", ");
    let more = match movable.len() {
        0..=6 => String::new(),
        many => format!(", +{} more", many - 6),
    };
    format!(
        "Move a local branch to {}{}.\nAvailable: {named}{more}",
        short(commit, 8),
        labelled(label)
    )
}

/// What is wrong with a branch name typed to be moved.
pub fn move_problem(name: &str, branches: &[BranchInfo]) -> Option<String> {
    let name = name.trim();
    let local = |branch: &&BranchInfo| !branch.is_remote && branch.name == name;
    if name.is_empty() {
        return Some("Enter a local branch name.".into());
    }
    match branches.iter().find(local) {
        Some(branch) if branch.is_current => {
            Some("Use Reset Branch Here to move the checked-out branch.".into())
        }
        Some(_) => None,
        None => Some(format!(
            "Branch \"{name}\" is not an unchecked-out local branch."
        )),
    }
}

pub fn replay_merge_question(revert: bool, commit: &str, parents: &[String]) -> String {
    let what = if revert {
        "Which parent's side stays? What the merge added to that side is undone."
    } else {
        "Which parent is it compared with? What the merge added to that side is applied."
    };
    let list: Vec<String> = parents
        .iter()
        .enumerate()
        .map(|(at, id)| {
            let note = if at == 0 {
                " (the branch it was merged into)"
            } else {
                ""
            };
            format!("{}. {}{note}", at + 1, short(id, 8))
        })
        .collect();
    format!(
        "{} is a merge. {what}\n{}",
        short(commit, 8),
        list.join("\n")
    )
}

pub fn parent_number(typed: &str, parents: usize) -> Result<u32, String> {
    typed
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|number| (1..=parents as u32).contains(number))
        .ok_or_else(|| format!("Enter a number from 1 to {parents}."))
}

/// What is lost when a file is put back over the one on disk.
pub fn restore_question(path: &str, loss: &RestoreLoss, parent: bool, commit: &str) -> String {
    let mut said = Vec::new();
    let real = &loss.path;
    if real != path {
        said.push(format!("On this disk, {path} is the file {real}."));
    }
    if loss.ignored {
        said.push(format!(
            "Git ignores {real} and has no copy of the current version."
        ));
    } else if !loss.tracked {
        said.push(format!(
            "{real} isn't tracked, so Git has no copy of the current version."
        ));
    } else if !loss.saved {
        said.push(format!("{real} has uncommitted changes."));
    }
    said.push(format!(
        "Restoring the version {} {} overwrites it. This cannot be undone.",
        if parent { "before" } else { "at" },
        short(commit, 8)
    ));
    said.join(" ")
}

pub fn too_many(count: usize) -> String {
    format!(
        "Too many commits selected ({count}); the limit is {}.",
        super::selection::MAX_REPLAY_COMMITS
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::PreviewCommit;

    fn oid(letter: char) -> String {
        letter.to_string().repeat(40)
    }
    fn commit(letter: char, summary: &str) -> PreviewCommit {
        PreviewCommit {
            commit_id: oid(letter),
            summary: summary.into(),
            ..Default::default()
        }
    }
    fn preview() -> ResetPreview {
        ResetPreview {
            branch: Some("main".into()),
            head: oid('a'),
            target: oid('b'),
            ..Default::default()
        }
    }

    #[test]
    fn names_every_listed_commit_and_counts_the_rest() {
        let preview = ResetPreview {
            leaving: vec![commit('c', "fix: the thing"), commit('d', "feat: other")],
            leaving_total: 5,
            unreachable_total: 3,
            ..preview()
        };
        let (title, message) = reset_question(&preview, Some("HEAD@{4}"));
        assert_eq!(title, "Reset Branch Here");
        for part in [
            "Move branch \"main\" from aaaaaaa to bbbbbbb (HEAD@{4}).",
            "5 commits would leave the branch:",
            "ccccccc fix: the thing",
            "ddddddd feat: other",
            "…and 3 more",
            "3 of them are on no other branch, tag or remote",
            "git reset --keep",
        ] {
            assert!(message.contains(part), "{part} in {message}");
        }
        assert_eq!(
            reset_done(&preview),
            "main reset to bbbbbbb — 5 commits left the branch"
        );
    }

    #[test]
    fn says_when_nothing_is_lost() {
        let preview = ResetPreview {
            leaving: vec![commit('c', "x")],
            leaving_total: 1,
            ..preview()
        };
        let (_, message) = reset_question(&preview, None);
        assert!(message.starts_with("Move branch \"main\" from aaaaaaa to bbbbbbb.\n"));
        assert!(message.contains("1 commit would leave the branch:"));
        assert!(message.contains("still reachable from another branch"));
        assert!(!message.contains("…and"));
    }

    #[test]
    fn says_a_forward_move_and_a_detached_head() {
        let preview = ResetPreview {
            branch: None,
            gaining_total: 2,
            ..preview()
        };
        let (title, message) = reset_question(&preview, None);
        assert_eq!(title, "Move Detached HEAD Here");
        for part in [
            "Move detached HEAD from",
            "No commits leave the branch.",
            "would gain 2 commits",
            "only HEAD",
        ] {
            assert!(message.contains(part));
        }
        assert_eq!(reset_done(&preview), "HEAD reset to bbbbbbb");
    }

    #[test]
    fn only_an_unchecked_out_local_branch_moves() {
        let branch = |name: &str, current, remote| BranchInfo {
            name: name.into(),
            is_current: current,
            is_remote: remote,
            ..Default::default()
        };
        let branches = [
            branch("main", true, false),
            branch("old", false, false),
            branch("origin/old", false, true),
        ];
        assert_eq!(movable(&branches), ["old"]);
        assert_eq!(move_problem(" old ", &branches), None);
        assert!(move_problem("", &branches).unwrap().contains("Enter"));
        assert!(move_problem("main", &branches)
            .unwrap()
            .contains("Reset Branch Here"));
        assert!(move_problem("origin/old", &branches)
            .unwrap()
            .contains("not an unchecked-out"));
        let many: Vec<String> = (0..8).map(|n| format!("b{n}")).collect();
        assert!(move_question(&oid('a'), None, &many).ends_with("b5, +2 more"));
    }

    #[test]
    fn a_merge_asks_which_side_is_kept() {
        let parents = [oid('a'), oid('b')];
        let text = replay_merge_question(true, &oid('c'), &parents);
        assert!(text.contains("cccccccc is a merge. Which parent's side stays?"));
        assert!(text.contains("1. aaaaaaaa (the branch it was merged into)\n2. bbbbbbbb"));
        assert_eq!(parent_number(" 2 ", 2), Ok(2));
        for typed in ["0", "3", "x", ""] {
            assert_eq!(
                parent_number(typed, 2),
                Err("Enter a number from 1 to 2.".into())
            );
        }
    }

    #[test]
    fn says_what_a_restore_overwrites() {
        let loss = |saved, tracked, ignored| RestoreLoss {
            path: "a.txt".into(),
            saved,
            tracked,
            ignored,
            token: "t".into(),
        };
        let ask = |loss: &RestoreLoss| restore_question("a.txt", loss, false, &oid('a'));
        assert!(ask(&loss(false, true, false)).starts_with("a.txt has uncommitted changes."));
        assert!(ask(&loss(false, false, false)).contains("isn't tracked"));
        assert!(ask(&loss(false, false, true)).contains("Git ignores a.txt"));
        let other = restore_question("A.txt", &loss(false, true, false), true, &oid('a'));
        assert!(other.starts_with("On this disk, A.txt is the file a.txt."));
        assert!(other.contains("the version before aaaaaaaa overwrites it. This cannot be undone."));
    }
}
