// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What may be done to a branch or a tag, and the words that ask first.
//!
//! Ports of `deleteEscalation.ts`, `forcePush.ts`, `mergeSelection.ts`,
//! `remoteRefActions.ts` and `commitActions.ts` in `src/lib/branches`, and of
//! `src/lib/repos/branchUndo.ts`.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use waylode_gpui_views::kit::format::plural;
use waylode_gpui_views::kit::DialogSpec;
use waylode_gpui_views::sidebar::model::compare_names;

use crate::wire::{
    BranchInfo, CommitSignatureCheck, MergeMode, RepoOperation, SignatureKind, SignatureStatus,
};

/// The name without its remote.
pub fn local_name(branch: &BranchInfo) -> &str {
    if !branch.is_remote {
        return &branch.name;
    }
    branch
        .remote_name
        .as_deref()
        .and_then(|remote| branch.name.strip_prefix(remote)?.strip_prefix('/'))
        .unwrap_or(&branch.name)
}

/// The whole ref, which no branch of another kind shares.
pub fn full_ref(branch: &BranchInfo) -> String {
    let space = if branch.is_remote { "remotes" } else { "heads" };
    format!("refs/{space}/{}", branch.name)
}

/// What a commit is called in a sentence: its short id when it is one.
pub fn commit_label(target: &str) -> &str {
    let id = (12..=64).contains(&target.len()) && target.bytes().all(|b| b.is_ascii_hexdigit());
    if id {
        &target[..7]
    } else {
        target
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteFailure {
    Unmerged,
    DefaultBranch,
    WorktreeCheckedOut,
    Other,
}

pub fn classify_delete_failure(error: &str) -> DeleteFailure {
    let text = error.to_lowercase();
    if text.contains("checked out in a linked worktree") || text.contains("used by worktree") {
        DeleteFailure::WorktreeCheckedOut
    } else if text.contains("default branch") {
        DeleteFailure::DefaultBranch
    } else if text.contains("not fully merged") {
        DeleteFailure::Unmerged
    } else {
        DeleteFailure::Other
    }
}

/// What to say before deleting anyway. `None` when forcing would not help, or
/// would take away a guard.
pub fn force_delete_message(error: &str, branch: &BranchInfo) -> Option<String> {
    if classify_delete_failure(error) != DeleteFailure::Unmerged {
        return None;
    }
    let base = branch
        .compared_to
        .as_deref()
        .filter(|base| !base.is_empty())
        .unwrap_or("the base branch");
    let gone = if branch.is_gone {
        "\nIts upstream is gone, so these commits exist nowhere else."
    } else {
        ""
    };
    Some(format!(
        "{} has {} not on {base}.{gone}\nForce-deleting discards them permanently.\n(Counts are from the last refresh.)",
        branch.name,
        plural(branch.commits_ahead_of_base, "commit", "commits"),
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForcePush {
    pub remote: String,
    pub branch: String,
    /// Commits on the remote that the push drops.
    pub dropped: usize,
}

/// Where a force push would go, or why there is none to make.
pub fn plan_force_push(branch: Option<&BranchInfo>) -> Result<ForcePush, String> {
    let Some(branch) = branch.filter(|branch| !branch.is_remote) else {
        return Err("Check out a local branch first.".to_string());
    };
    let name = &branch.name;
    if branch.is_default || name == "main" || name == "master" {
        return Err(format!(
            "{name} is a protected branch, so its remote history is never rewritten."
        ));
    }
    let Some(upstream) = branch.upstream.as_deref().filter(|_| !branch.is_gone) else {
        return Err(format!(
            "{name} has no branch on a remote to replace. A plain push publishes it."
        ));
    };
    let remote = upstream
        .strip_suffix(name.as_str())
        .and_then(|rest| rest.strip_suffix('/'))
        .filter(|remote| !remote.is_empty())
        .ok_or_else(|| format!("{name} tracks {upstream}, a branch of another name."))?;
    if branch.behind_count == 0 {
        return Err(format!(
            "Nothing on {upstream} would be replaced. A plain push is enough."
        ));
    }
    Ok(ForcePush {
        remote: remote.to_string(),
        branch: name.clone(),
        dropped: branch.behind_count,
    })
}

impl ForcePush {
    pub fn question(&self) -> DialogSpec {
        DialogSpec::confirm(
            format!("Force push {}?", self.branch),
            self.message(),
            "Force push",
        )
        .destructive()
    }

    fn message(&self) -> String {
        format!(
            "This replaces {remote}/{branch} with your local {branch}. {} there that your branch does not have will be dropped from it.\n\nGit refuses the push if the remote branch has work you have not fetched and seen (--force-with-lease --force-if-includes).",
            plural(self.dropped, "commit", "commits"),
            remote = self.remote,
            branch = self.branch,
        )
    }
}

/// Remote branches a local one can follow.
pub fn trackable(branches: &[BranchInfo]) -> Vec<&BranchInfo> {
    branches
        .iter()
        .filter(|branch| {
            branch.is_remote && branch.remote_name.is_some() && local_name(branch) != "HEAD"
        })
        .collect()
}

pub fn can_delete_remote(branch: &BranchInfo) -> bool {
    branch.is_remote
        && branch.remote_name.is_some()
        && !branch.is_default
        && local_name(branch) != "HEAD"
}

pub const MERGE_MODES: [(MergeMode, &str, &str); 4] = [
    (
        MergeMode::Default,
        "Merge",
        "Fast-forward when possible, otherwise record a merge commit.",
    ),
    (
        MergeMode::FfOnly,
        "Fast-forward only",
        "Only move the branch forward; stop if a merge commit is needed.",
    ),
    (
        MergeMode::NoFf,
        "Always create a merge commit",
        "Record a merge commit even when a fast-forward was possible (--no-ff).",
    ),
    (
        MergeMode::Squash,
        "Squash into one commit",
        "Combine the source's changes into a single new commit with no merge parent (--squash).",
    ),
];

/// A merge as it was asked for. The destination is the branch that was checked
/// out then, so a checkout in between stops it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeRequest {
    pub target: Option<String>,
    pub source_ref: String,
    pub mode: MergeMode,
}

/// The letters of the query in order, as the branch filter matches them.
fn matches(query: &str, name: &str) -> bool {
    let (query, name) = (query.trim().to_lowercase(), name.to_lowercase());
    if query.is_empty() || name.contains(&query) {
        return true;
    }
    let mut rest = name.chars();
    query
        .chars()
        .filter(|c| !c.is_whitespace())
        .all(|wanted| rest.any(|c| c == wanted))
}

/// Branches that can be merged into the current one, the exact name first.
pub fn merge_candidates<'a>(
    branches: impl IntoIterator<Item = &'a BranchInfo>,
    current: Option<&str>,
    query: &str,
) -> Vec<&'a BranchInfo> {
    let exact = query.trim();
    let folded = exact.to_lowercase();
    let mut seen = HashSet::new();
    let mut found: Vec<&BranchInfo> = branches
        .into_iter()
        .filter(|branch| {
            let own = branch.is_current || (!branch.is_remote && Some(&*branch.name) == current);
            let pointer = branch.is_remote && branch.name.ends_with("/HEAD");
            !branch.name.is_empty()
                && !own
                && !pointer
                && seen.insert(full_ref(branch))
                && matches(query, &branch.name)
        })
        .collect();
    found.sort_by(|a, b| {
        let rank = |branch: &BranchInfo| {
            (
                Reverse(branch.name == exact),
                Reverse(branch.name.to_lowercase() == folded),
                branch.is_remote,
            )
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| compare_names(&a.name, &b.name))
    });
    found
}

/// The state of the repository a merge is checked against just before it runs.
pub struct MergeState<'a> {
    pub current: Option<&'a str>,
    pub is_bare: bool,
    pub is_loading: bool,
    /// An error when the repository could not be asked.
    pub operation: Result<Option<&'a RepoOperation>, &'a str>,
}

pub fn merge_blocked(state: &MergeState, request: &MergeRequest) -> Option<&'static str> {
    if state.is_bare {
        return Some("Open a working copy to merge branches.");
    }
    if state.is_loading {
        return Some("Waiting for repository information…");
    }
    if state.current.is_none() {
        return Some("Check out a local branch before merging.");
    }
    if state.current != request.target.as_deref() {
        return Some(
            "The checked-out branch changed. Close this dialog and review the new destination.",
        );
    }
    match state.operation {
        Err(_) => Some(
            "Couldn't check for an operation in progress. Refresh the repository and try again.",
        ),
        Ok(Some(_)) => {
            Some("Finish or abort the operation in progress before starting another merge.")
        }
        Ok(None) => None,
    }
}

/// A squash answers with more than one paragraph when there is something to do
/// by hand.
pub fn squash_notice(output: &str) -> Option<&str> {
    output.contains("\n\n").then_some(output)
}

/// A branch that was deleted, and the commit it pointed at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeletedTip {
    pub name: String,
    pub tip: String,
}

/// Branches to bring back. A second try asks only for those still missing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchUndo {
    tips: Vec<DeletedTip>,
    /// Deleted twice under one name: only the newest can have the name.
    shadowed: Vec<DeletedTip>,
    missing: Vec<DeletedTip>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoResult {
    All(String),
    Some(String),
    Failed(String),
}

impl BranchUndo {
    pub fn new(tips: Vec<DeletedTip>) -> Self {
        let last: HashMap<&str, usize> = tips
            .iter()
            .enumerate()
            .map(|(at, tip)| (&*tip.name, at))
            .collect();
        let (mut missing, mut shadowed) = (Vec::new(), Vec::new());
        for (at, tip) in tips.iter().enumerate() {
            if last[&*tip.name] == at {
                missing.push(tip.clone());
            } else {
                shadowed.push(tip.clone());
            }
        }
        Self {
            shadowed,
            missing,
            tips,
        }
    }

    pub fn missing(&self) -> &[DeletedTip] {
        &self.missing
    }

    /// Takes the branches that could not be created, with why.
    pub fn finish(&mut self, failed: Vec<(DeletedTip, String)>) -> UndoResult {
        let described = |tip: &DeletedTip| format!("{} at {}", tip.name, tip.tip);
        let total = self.tips.len();
        let restored = total - self.shadowed.len() - failed.len();
        let word = if total == 1 { "branch" } else { "branches" };
        let skipped = self
            .shadowed
            .iter()
            .map(|tip| {
                format!(
                    "{} (a newer deleted branch has the same name)",
                    described(tip)
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        let skipped = match &*skipped {
            "" => skipped,
            _ => format!("Not restorable: {skipped}"),
        };
        if failed.is_empty() {
            self.missing.clear();
            return if !skipped.is_empty() {
                UndoResult::Some(format!("Restored {restored} of {total} {word}. {skipped}"))
            } else if total == 1 {
                UndoResult::All(format!("Restored branch \"{}\"", self.tips[0].name))
            } else {
                UndoResult::All(format!("Restored {total} branches"))
            };
        }
        let head = match (restored, total) {
            (1.., _) => format!("Restored {restored} of {total} {word}."),
            (_, 1) => "Couldn't restore the branch.".to_string(),
            _ => format!("Couldn't restore any of the {total} branches."),
        };
        let why = failed
            .iter()
            .map(|(tip, why)| format!("{} ({why})", described(tip)))
            .collect::<Vec<_>>()
            .join("; ");
        let skipped = match &*skipped {
            "" => String::new(),
            _ => format!(". {skipped}"),
        };
        self.missing = failed.into_iter().map(|(tip, _)| tip).collect();
        UndoResult::Failed(format!("{head} Failed: {why}{skipped}"))
    }
}

/// A suggested branch name out of a model's answer: its first word, unquoted.
pub fn suggested_name(text: &str) -> Option<String> {
    let word = text.split_whitespace().next()?;
    let word = word.trim_start_matches(['#', '`']).trim_end_matches('`');
    (!word.is_empty()).then(|| word.to_string())
}

/// What a signature check says, and whether it is a good signature. `None` is a
/// check that did not run.
pub fn signature_label(check: Option<&CommitSignatureCheck>) -> (&'static str, bool) {
    let Some(check) = check else {
        return ("Signature not checked", false);
    };
    if check.signature == SignatureKind::None {
        return ("Unsigned", false);
    }
    let silent = matches!(
        check.status,
        SignatureStatus::None | SignatureStatus::CannotCheck
    );
    if check.signature == SignatureKind::Unknown && silent {
        return ("Signature state unknown", false);
    }
    match check.status {
        SignatureStatus::Good => ("Verified", true),
        SignatureStatus::Bad => ("Bad signature", false),
        SignatureStatus::GoodUnknownValidity => ("Signed, signer not trusted", false),
        SignatureStatus::Expired => ("Signature expired", false),
        SignatureStatus::ExpiredKey => ("Signed with an expired key", false),
        SignatureStatus::Revoked => ("Signed with a revoked key", false),
        SignatureStatus::CannotCheck | SignatureStatus::None => ("Signed, couldn't verify", false),
    }
}

#[cfg(test)]
mod tests {
    use super::super::branch;
    use super::*;

    const UNMERGED: &str = "error: the branch 'feat/x' is not fully merged.\nIf you are sure you want to delete it, run 'git branch -D feat/x'.";

    #[test]
    fn a_refused_delete_is_told_apart_by_its_words() {
        for (error, kind) in [
            (UNMERGED, DeleteFailure::Unmerged),
            (
                "error: The branch 'feat/x' is not fully merged.",
                DeleteFailure::Unmerged,
            ),
            (
                "refusing to force-delete 'main': it resolves to the repository's default branch",
                DeleteFailure::DefaultBranch,
            ),
            (
                "refusing to force-delete 'feat/x': it is checked out in a linked worktree",
                DeleteFailure::WorktreeCheckedOut,
            ),
            (
                "error: cannot delete branch 'feat/x' used by worktree at '/repo/wt'",
                DeleteFailure::WorktreeCheckedOut,
            ),
            ("fatal: bad object HEAD", DeleteFailure::Other),
            ("", DeleteFailure::Other),
        ] {
            assert_eq!(classify_delete_failure(error), kind, "{error}");
            assert_eq!(
                force_delete_message(error, &branch("feat/x")).is_some(),
                kind == DeleteFailure::Unmerged
            );
        }
    }

    #[test]
    fn forcing_a_delete_says_what_is_lost() {
        let of = |branch: BranchInfo| force_delete_message(UNMERGED, &branch).unwrap();
        let three = BranchInfo {
            commits_ahead_of_base: 3,
            ..branch("feat/x")
        };
        let message = of(three.clone());
        assert!(message.contains("3 commits not on main"));
        assert!(!message.contains("upstream is gone"));
        assert!(message.contains("last refresh"));
        assert!(of(branch("feat/x")).contains("1 commit not on main"));
        let gone = of(BranchInfo {
            is_gone: true,
            ..three.clone()
        });
        assert!(gone.contains("upstream is gone") && gone.contains("exist nowhere else"));
        let unknown = of(BranchInfo {
            compared_to: None,
            ..three
        });
        assert!(unknown.contains("not on the base branch"));
    }

    fn behind(upstream: Option<&str>) -> BranchInfo {
        BranchInfo {
            upstream: upstream.map(str::to_string),
            behind_count: 2,
            ..branch("feat/login")
        }
    }

    #[test]
    fn a_force_push_names_its_remote_and_branch() {
        let plan = plan_force_push(Some(&behind(Some("origin/feat/login")))).unwrap();
        assert_eq!((&*plan.remote, &*plan.branch), ("origin", "feat/login"));
        assert!(plan.message().contains("replaces origin/feat/login"));
        assert!(plan.message().contains("2 commits there"));
        let plan = plan_force_push(Some(&behind(Some("team/fork/feat/login")))).unwrap();
        assert_eq!(plan.remote, "team/fork");
    }

    #[test]
    fn a_force_push_is_refused_where_it_rewrites_or_gives_nothing() {
        let ok = behind(Some("origin/feat/login"));
        let named = |name: &str| BranchInfo {
            name: name.into(),
            upstream: Some(format!("origin/{name}")),
            ..ok.clone()
        };
        let cases = [
            (None, "local branch"),
            (
                Some(BranchInfo {
                    is_remote: true,
                    ..ok.clone()
                }),
                "local branch",
            ),
            (
                Some(BranchInfo {
                    is_default: true,
                    ..named("develop")
                }),
                "protected",
            ),
            (Some(named("main")), "protected"),
            (Some(named("master")), "protected"),
            (Some(behind(None)), "no branch on a remote"),
            (
                Some(BranchInfo {
                    is_gone: true,
                    ..ok.clone()
                }),
                "no branch on a remote",
            ),
            (Some(behind(Some("origin/other"))), "another name"),
            (
                Some(BranchInfo {
                    behind_count: 0,
                    ..ok.clone()
                }),
                "plain push",
            ),
        ];
        for (branch, why) in cases {
            let refused = plan_force_push(branch.as_ref()).unwrap_err();
            assert!(refused.contains(why), "{refused}");
        }
    }

    fn remote(name: &str, of: &str) -> BranchInfo {
        BranchInfo {
            is_remote: true,
            remote_name: Some(of.into()),
            ..branch(name)
        }
    }

    fn names(found: &[&BranchInfo]) -> Vec<String> {
        found.iter().map(|branch| branch.name.clone()).collect()
    }

    #[test]
    fn remote_branches_that_can_be_followed_or_deleted() {
        let all = [
            branch("topic"),
            remote("origin/topic", "origin"),
            remote("origin/HEAD", "origin"),
            BranchInfo {
                remote_name: None,
                ..remote("odd", "x")
            },
        ];
        assert_eq!(names(&trackable(&all)), ["origin/topic"]);
        assert!(can_delete_remote(&all[1]));
        for other in [&all[0], &all[2], &all[3]] {
            assert!(!can_delete_remote(other));
        }
        let default = BranchInfo {
            is_default: true,
            ..remote("origin/main", "origin")
        };
        assert!(!can_delete_remote(&default));
        assert_eq!(local_name(&remote("team/up/a/b", "team/up")), "a/b");
    }

    #[test]
    fn the_exact_branch_comes_before_looser_matches() {
        let mut all: Vec<_> = (0..105).map(|n| branch(&format!("a{n}/z"))).collect();
        all.push(branch("z"));
        assert_eq!(merge_candidates(&all, Some("main"), " z ")[0].name, "z");
        let cases = [branch("Z"), branch("z")];
        assert_eq!(merge_candidates(&cases, Some("main"), "z")[0].name, "z");
    }

    #[test]
    fn a_merge_source_keeps_its_remote_and_is_offered_once() {
        assert_eq!(full_ref(&branch("topic")), "refs/heads/topic");
        let far = remote("upstream/feature/topic", "upstream");
        assert_eq!(full_ref(&far), "refs/remotes/upstream/feature/topic");
        let all = [
            remote("origin/topic", "origin"),
            branch("origin/topic"),
            branch("origin/topic"),
            branch(""),
        ];
        let refs: Vec<_> = merge_candidates(&all, Some("main"), "")
            .into_iter()
            .map(full_ref)
            .collect();
        assert_eq!(
            refs,
            ["refs/heads/origin/topic", "refs/remotes/origin/topic"]
        );
    }

    #[test]
    fn the_destination_is_no_source_but_its_remote_is() {
        let all = [
            branch("main"),
            remote("origin/main", "origin"),
            remote("origin/HEAD", "origin"),
            BranchInfo {
                is_current: true,
                ..branch("topic")
            },
        ];
        assert_eq!(
            names(&merge_candidates(&all, Some("main"), "")),
            ["origin/main"]
        );
        let all = [
            branch("zeta"),
            remote("upstream/feature/topic", "upstream"),
            branch("alpha"),
        ];
        assert_eq!(
            names(&merge_candidates(&all, Some("main"), "  UPSTREAM/TOPIC ")),
            ["upstream/feature/topic"]
        );
        assert!(merge_candidates(&all, Some("main"), "missing").is_empty());
    }

    #[test]
    fn a_merge_needs_the_destination_that_was_reviewed() {
        let request = MergeRequest {
            target: Some("main".into()),
            source_ref: "refs/heads/topic".into(),
            mode: MergeMode::Default,
        };
        let running = RepoOperation::default();
        let state = |current, is_bare, is_loading, operation| MergeState {
            current,
            is_bare,
            is_loading,
            operation,
        };
        assert_eq!(
            merge_blocked(&state(Some("main"), false, false, Ok(None)), &request),
            None
        );
        for blocked in [
            state(None, false, false, Ok(None)),
            state(Some("other"), false, false, Ok(None)),
            state(Some("main"), true, false, Ok(None)),
            state(Some("main"), false, true, Ok(None)),
            state(Some("main"), false, false, Err("no")),
            state(Some("main"), false, false, Ok(Some(&running))),
        ] {
            assert!(merge_blocked(&blocked, &request).is_some());
        }
    }

    fn tip(name: &str, tip: &str) -> DeletedTip {
        DeletedTip {
            name: name.into(),
            tip: tip.into(),
        }
    }

    #[test]
    fn undo_restores_all_or_says_which_are_missing() {
        let mut one = BranchUndo::new(vec![tip("a", "1")]);
        assert_eq!(
            one.finish(vec![]),
            UndoResult::All("Restored branch \"a\"".into())
        );

        let mut two = BranchUndo::new(vec![tip("a", "1"), tip("b", "2")]);
        let failed = two.finish(vec![(tip("b", "2"), "exists".into())]);
        assert_eq!(
            failed,
            UndoResult::Failed("Restored 1 of 2 branches. Failed: b at 2 (exists)".into())
        );
        assert_eq!(two.missing(), [tip("b", "2")]);
        assert_eq!(
            two.finish(vec![]),
            UndoResult::All("Restored 2 branches".into())
        );
    }

    #[test]
    fn undo_gives_a_name_to_the_newest_branch_that_had_it() {
        let mut undo = BranchUndo::new(vec![tip("a", "1"), tip("a", "2")]);
        assert_eq!(undo.missing(), [tip("a", "2")]);
        assert_eq!(
            undo.finish(vec![]),
            UndoResult::Some("Restored 1 of 2 branches. Not restorable: a at 1 (a newer deleted branch has the same name)".into())
        );
    }

    #[test]
    fn a_suggestion_is_one_bare_word() {
        assert_eq!(suggested_name("`feat/x` or so").as_deref(), Some("feat/x"));
        assert_eq!(suggested_name("  \n"), None);
    }

    #[test]
    fn a_signature_is_verified_only_when_it_is_good() {
        let check = |signature, status| CommitSignatureCheck {
            signature,
            status,
            ..Default::default()
        };
        let label = |signature, status| signature_label(Some(&check(signature, status)));
        assert_eq!(signature_label(None), ("Signature not checked", false));
        assert_eq!(
            label(SignatureKind::Ssh, SignatureStatus::Good),
            ("Verified", true)
        );
        assert_eq!(
            label(SignatureKind::None, SignatureStatus::Good),
            ("Unsigned", false)
        );
        assert_eq!(
            label(SignatureKind::Unknown, SignatureStatus::None),
            ("Signature state unknown", false)
        );
        assert_eq!(
            label(SignatureKind::Pgp, SignatureStatus::CannotCheck),
            ("Signed, couldn't verify", false)
        );
    }

    #[test]
    fn a_commit_id_is_shortened_and_a_name_is_not() {
        assert_eq!(commit_label("0123456789abcdef"), "0123456");
        assert_eq!(commit_label("HEAD~2"), "HEAD~2");
    }
}
