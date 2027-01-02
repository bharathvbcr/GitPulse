// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The words of `repos/operation.ts`. They name files and buttons, never a
//! control file or a flag of Git.

use crate::text::count;
use crate::wire::{OperationAction, OperationKind, PauseReason, RepoOperation};

/// Whether an operation is parked here. A probe that could not run is its own
/// state: shown as idle, it would strand somebody in the middle of a merge.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OperationState {
    pub operation: Option<RepoOperation>,
    pub probe_failed: bool,
}

impl OperationState {
    pub fn read(answer: Result<Option<RepoOperation>, String>) -> Self {
        Self {
            probe_failed: answer.is_err(),
            operation: answer.unwrap_or_default(),
        }
    }
}

pub fn kind_label(kind: OperationKind) -> &'static str {
    match kind {
        OperationKind::Merge => "merge",
        OperationKind::SquashMerge => "squash merge",
        OperationKind::Rebase | OperationKind::RebaseApply => "rebase",
        OperationKind::ApplyMailbox => "patch application",
        OperationKind::CherryPick => "cherry-pick",
        OperationKind::Revert => "revert",
        OperationKind::Bisect => "bisect",
    }
}

pub fn kind_title(kind: OperationKind) -> String {
    let label = kind_label(kind);
    label[..1].to_uppercase() + &label[1..]
}

pub fn is_rebase(kind: OperationKind) -> bool {
    matches!(kind, OperationKind::Rebase | OperationKind::RebaseApply)
}

/// "step 2 of 7", or nothing when half of it is unknown or makes no sense.
pub fn progress_label(op: &RepoOperation) -> Option<String> {
    let (at, of) = (op.current_step?, op.total_steps?);
    (at > 0 && at <= of).then(|| format!("step {at} of {of}"))
}

pub fn headline(op: &RepoOperation) -> String {
    // Only a rebase rewrites the branch; the others act on it.
    let on = if is_rebase(op.kind) { "rebasing" } else { "on" };
    let branch = op.head_ref.as_ref().map(|name| format!("{on} {name}"));
    let parts: Vec<_> = progress_label(op).into_iter().chain(branch).collect();
    let about = if parts.is_empty() {
        String::new()
    } else {
        format!(" \u{2014} {}", parts.join(", "))
    };
    format!("{} in progress{about}", kind_title(op.kind))
}

/// What to do next.
pub fn next_step(op: &RepoOperation) -> String {
    if op.kind == OperationKind::Bisect {
        return "Mark commits good or bad in a terminal, or end the bisect to return to where you started.".into();
    }
    if op.conflicted_total > 0 {
        let files = count(op.conflicted_total, "file");
        return format!(
            "Resolve {files} in Work \u{2192} Dashboard, stage the result, then continue."
        );
    }
    match op.pause_reason {
        Some(PauseReason::Edit) => {
            "Stopped at a commit you chose to edit. Amend it or add commits, then continue."
        }
        Some(PauseReason::ExecFailed) => {
            "A command in this rebase failed. Fix what it reported, then continue."
        }
        _ if op.available.contains(&OperationAction::Continue) => {
            "All conflicts are resolved \u{2014} continue to finish the operation."
        }
        _ => "Nothing is left to resolve here. Continue from a terminal, or abort to start over.",
    }
    .into()
}

pub fn action_label(kind: OperationKind, action: OperationAction) -> String {
    match (action, kind) {
        (OperationAction::Abort, OperationKind::Bisect) => "End bisect".into(),
        (OperationAction::Abort, _) => format!("Abort {}", kind_label(kind)),
        (OperationAction::Continue, OperationKind::SquashMerge) => "Commit the squash".into(),
        (OperationAction::Continue, OperationKind::Merge) => "Commit the merge".into(),
        (OperationAction::Continue, _) => format!("Continue {}", kind_label(kind)),
        (OperationAction::Skip, _) => "Skip this commit".into(),
    }
}

/// What the action costs, also the text it is confirmed with.
pub fn action_consequence(kind: OperationKind, action: OperationAction) -> String {
    let label = kind_label(kind);
    match (action, kind) {
        (OperationAction::Abort, OperationKind::Bisect) => "Returns you to the commit you were on before the bisect started.".into(),
        (OperationAction::Abort, _) => format!("Undoes the whole {label} and restores the branch to how it was before it started. Conflict edits made in the working tree are discarded."),
        (OperationAction::Continue, OperationKind::SquashMerge) => "Records the staged changes as one commit.".into(),
        (OperationAction::Continue, OperationKind::Merge) => "Records the resolved files as a merge commit.".into(),
        (OperationAction::Continue, _) => format!("Records the current step and moves the {label} to the next commit."),
        (OperationAction::Skip, _) => "Drops the commit currently being applied and moves on. That commit's changes will not appear in the result.".into(),
    }
}

/// Abort throws away every resolution that was made, skip a whole commit.
pub fn is_destructive(action: OperationAction) -> bool {
    action != OperationAction::Continue
}

/// The safe way forward first.
pub fn ordered_actions(op: &RepoOperation) -> Vec<OperationAction> {
    use OperationAction::{Abort, Continue, Skip};
    [Continue, Abort, Skip]
        .into_iter()
        .filter(|a| op.available.contains(a))
        .collect()
}

/// One word for a tab or the status bar.
pub fn tab_marker(state: &OperationState) -> Option<String> {
    if state.probe_failed {
        return Some("?".into());
    }
    let op = state.operation.as_ref()?;
    let title = kind_title(op.kind);
    Some(
        match (progress_label(op), op.current_step, op.total_steps) {
            (Some(_), Some(at), Some(of)) => format!("{title} {at}/{of}"),
            _ => title,
        },
    )
}

pub fn tab_tooltip(state: &OperationState) -> Option<String> {
    if state.probe_failed {
        return Some(
            "Waylode couldn't determine whether an operation is in progress in this repository."
                .into(),
        );
    }
    let op = state.operation.as_ref()?;
    Some(format!("{}. {}", headline(op), next_step(op)))
}

/// Why another change has to wait. A bisect blocks nothing: to build and commit
/// during one is normal. Nor does a failed probe, which must not freeze the app.
pub fn blocked_reason(state: &OperationState, verb: &str) -> Option<String> {
    let op = state
        .operation
        .as_ref()
        .filter(|op| op.kind != OperationKind::Bisect)?;
    let label = kind_label(op.kind);
    Some(format!(
        "Can't {verb} while a {label} is in progress. Finish or abort it first."
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use OperationAction::*;

    const KINDS: [OperationKind; 8] = [
        OperationKind::Merge,
        OperationKind::SquashMerge,
        OperationKind::Rebase,
        OperationKind::RebaseApply,
        OperationKind::ApplyMailbox,
        OperationKind::CherryPick,
        OperationKind::Revert,
        OperationKind::Bisect,
    ];

    pub fn op(kind: OperationKind) -> RepoOperation {
        RepoOperation {
            kind,
            head_ref: Some("main".into()),
            available: vec![Abort],
            ..Default::default()
        }
    }

    fn parked(op: RepoOperation) -> OperationState {
        OperationState {
            operation: Some(op),
            probe_failed: false,
        }
    }

    #[test]
    fn a_stop_says_why_it_stopped() {
        let paused = |reason, conflicts| {
            next_step(&RepoOperation {
                available: vec![Abort, Skip, Continue],
                pause_reason: reason,
                conflicted_total: conflicts,
                ..op(OperationKind::Rebase)
            })
        };
        assert!(paused(Some(PauseReason::Edit), 0).contains("chose to edit"));
        assert!(paused(Some(PauseReason::ExecFailed), 0).contains("command in this rebase failed"));
        assert!(paused(None, 0).contains("All conflicts are resolved"));
        assert!(paused(Some(PauseReason::Conflict), 2).contains("Resolve 2 files"));
        assert!(paused(None, 1).contains("1 file ") && !paused(None, 1).contains("1 files"));
        assert!(paused(None, 3).contains("Work \u{2192} Dashboard"));
        assert!(paused(None, 250_000).contains("250000 files"));
        assert!(next_step(&op(OperationKind::Merge)).contains("terminal"));
        assert!(next_step(&op(OperationKind::Bisect)).contains("good or bad"));
    }

    #[test]
    fn every_kind_has_words_and_no_git_internals() {
        for kind in KINDS {
            assert_eq!(kind_label(kind), kind_label(kind).to_lowercase());
            let line = headline(&op(kind));
            assert!(
                line.contains(" in progress") && line.contains("main"),
                "{line}"
            );
            assert_eq!(line.contains("rebasing"), is_rebase(kind), "{line}");
            let mut all = vec![line];
            for action in [Abort, Continue, Skip] {
                all.extend([action_label(kind, action), action_consequence(kind, action)]);
            }
            for conflicts in [0, 1, 5] {
                all.push(next_step(&RepoOperation {
                    conflicted_total: conflicts,
                    ..op(kind)
                }));
            }
            for text in all {
                for leak in [
                    "MERGE_HEAD",
                    "rebase-merge",
                    "CHERRY_PICK_HEAD",
                    ".git",
                    "--",
                ] {
                    assert!(!text.is_empty() && !text.contains(leak), "{text}");
                }
            }
        }
    }

    #[test]
    fn actions_are_called_what_they_do() {
        assert_eq!(kind_label(OperationKind::RebaseApply), "rebase");
        assert_eq!(
            action_label(OperationKind::SquashMerge, Continue),
            "Commit the squash"
        );
        assert!(action_consequence(OperationKind::SquashMerge, Continue)
            .contains("staged changes as one commit"));
        assert_eq!(action_label(OperationKind::Bisect, Abort), "End bisect");
        assert_eq!(action_label(OperationKind::Merge, Abort), "Abort merge");
        assert_eq!(
            action_label(OperationKind::Merge, Continue),
            "Commit the merge"
        );
        assert_eq!(
            action_label(OperationKind::Rebase, Continue),
            "Continue rebase"
        );
        assert!(action_consequence(OperationKind::Rebase, Abort).contains("discarded"));
        assert!(action_consequence(OperationKind::CherryPick, Skip).contains("will not appear"));
        assert!(is_destructive(Abort) && is_destructive(Skip) && !is_destructive(Continue));
    }

    #[test]
    fn counters_that_make_no_sense_are_left_out() {
        let at = |at, of| {
            progress_label(&RepoOperation {
                current_step: at,
                total_steps: of,
                ..op(OperationKind::Rebase)
            })
        };
        assert_eq!(at(Some(2), Some(7)).unwrap(), "step 2 of 7");
        for (a, b) in [
            (None, None),
            (Some(2), None),
            (None, Some(7)),
            (Some(9), Some(3)),
            (Some(0), Some(3)),
            (Some(1), Some(0)),
        ] {
            assert_eq!(at(a, b), None);
        }
        let rebase = RepoOperation {
            current_step: Some(2),
            total_steps: Some(7),
            head_ref: Some("side".into()),
            ..op(OperationKind::Rebase)
        };
        assert_eq!(
            headline(&rebase),
            "Rebase in progress \u{2014} step 2 of 7, rebasing side"
        );
        assert_eq!(tab_marker(&parked(rebase)).unwrap(), "Rebase 2/7");
        let bare = RepoOperation {
            head_ref: None,
            ..op(OperationKind::Merge)
        };
        assert_eq!(headline(&bare), "Merge in progress");
        assert_eq!(tab_marker(&parked(bare)).unwrap(), "Merge");
    }

    #[test]
    fn the_way_forward_comes_first() {
        let order = |available| {
            ordered_actions(&RepoOperation {
                available,
                ..op(OperationKind::Merge)
            })
        };
        assert_eq!(order(vec![Abort, Skip, Continue]), [Continue, Abort, Skip]);
        assert_eq!(order(vec![Abort]), [Abort]);
        assert_eq!(order(vec![]), []);
    }

    #[test]
    fn a_failed_probe_is_not_an_idle_repository() {
        let idle = OperationState::default();
        assert_eq!((tab_marker(&idle), tab_tooltip(&idle)), (None, None));
        let failed = OperationState::read(Err("git is gone".into()));
        assert_eq!(tab_marker(&failed).unwrap(), "?");
        assert!(tab_tooltip(&failed).unwrap().contains("couldn't determine"));
        assert_ne!(failed, idle);
        assert_eq!(blocked_reason(&failed, "commit"), None);
        assert_eq!(blocked_reason(&idle, "commit"), None);
    }

    #[test]
    fn all_but_a_bisect_hold_other_changes_back() {
        for kind in KINDS {
            let why = blocked_reason(&parked(op(kind)), "merge");
            assert_eq!(why.is_none(), kind == OperationKind::Bisect);
        }
        let why = blocked_reason(&parked(op(OperationKind::CherryPick)), "merge").unwrap();
        assert!(why.contains("cherry-pick") && why.contains("merge") && why.contains("abort"));
    }
}
