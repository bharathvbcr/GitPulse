// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What became of the branches stacked on one that landed, and the question
//! before branches are rewritten. Ported from
//! `src/lib/workbench/postLandRestack.ts`.

use std::collections::HashSet;

use waylode_gpui_views::kit::widgets::Tone;

use crate::text::{is_unseen, with_unseen_shown};
use crate::wire::{
    AgreedRestack, AutoResolvedFile, LeftOutBranch, PostLandRestackMode, PostLandRestackStep,
    RestackRecord, RestackStatus, StackRestack, StackRestackPlan,
};

fn join_shown(lines: impl IntoIterator<Item = Option<String>>, between: &str) -> String {
    let lines = lines.into_iter().flatten().filter(|line| !line.is_empty());
    lines
        .map(|line| with_unseen_shown(&line))
        .collect::<Vec<_>>()
        .join(between)
}

/// The branches of `plans` that stay where they are, each once.
pub fn describe_staying(plans: &[StackRestackPlan]) -> Option<String> {
    let mut seen = HashSet::new();
    let left: Vec<LeftOutBranch> = plans
        .iter()
        .flat_map(|plan| &plan.left_out)
        .filter(|left| seen.insert(left.branch.as_str()))
        .cloned()
        .collect();
    describe_left_out(&left)
}

/// The only branch that moves has no commits of its own, so nothing is
/// rewritten.
fn only_moves_along(plan: &StackRestackPlan) -> bool {
    matches!(plan.moves.as_slice(), [only] if only.old_tip == plan.base)
}

/// The question before branches are rewritten: every branch that moves, and
/// what is lost.
pub fn describe_plans(plans: &[StackRestackPlan]) -> String {
    let rewritten: Vec<String> = plans
        .iter()
        .filter(|plan| !plan.moves.is_empty() && !only_moves_along(plan))
        .map(|plan| {
            let moves: Vec<&str> = plan.moves.iter().map(|m| m.branch.as_str()).collect();
            format!("{} onto {}", moves.join(", "), plan.onto)
        })
        .collect();
    let mut lines = vec![(!rewritten.is_empty())
        .then(|| format!("This rewrites the commits of {}.", rewritten.join("; ")))];
    lines.extend(plans.iter().filter(|p| only_moves_along(p)).map(|p| {
        Some(format!(
            "'{}' has nothing of its own and would become the same as '{}'. If it is your backup, press Cancel: afterwards it no longer keeps the old version.",
            p.branch, p.onto
        ))
    }));
    lines.push(describe_staying(plans));
    let mut seen = HashSet::new();
    let warnings = plans.iter().flat_map(|p| &p.warnings);
    lines.extend(
        warnings
            .filter(|w| seen.insert(w.as_str()))
            .map(|w| Some(w.clone())),
    );
    lines.push(Some(
        "None of these branches has been pushed, as far as this clone knows.".into(),
    ));
    join_shown(lines, "\n\n")
}

/// How many branches the plans move. Without any there is nothing to ask.
pub fn branches_moved(plans: &[StackRestackPlan]) -> usize {
    let moves = plans.iter().flat_map(|plan| &plan.moves);
    moves
        .map(|m| m.branch.as_str())
        .collect::<HashSet<_>>()
        .len()
}

/// The restacks that finished, and the host's account of the one that did not.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ran {
    pub done: Vec<StackRestack>,
    pub failure: Option<String>,
}

/// Does what the person was shown, in order, and exactly that. Ask with
/// [`describe_plans`] first. Stops at the first that fails; `restack` checks
/// again that what was agreed to still holds.
pub fn run_restacks(
    plans: &[StackRestackPlan],
    mut restack: impl FnMut(&StackRestackPlan, AgreedRestack) -> Result<StackRestack, String>,
) -> Ran {
    let mut ran = Ran::default();
    for plan in plans {
        // A branch an earlier step moved is where that step put it.
        let moved = ran.done.iter().flat_map(|one| &one.moved);
        let onto_tip = moved
            .filter(|m| m.branch == plan.onto)
            .map(|m| m.new_tip.clone())
            .next()
            .unwrap_or_else(|| plan.onto_tip.clone());
        let agreed = AgreedRestack {
            base: plan.base.clone(),
            onto_tip,
            moves: plan.moves.clone(),
        };
        match restack(plan, agreed) {
            Ok(one) => ran.done.push(one),
            Err(error) => {
                ran.failure = Some(error);
                break;
            }
        }
    }
    ran
}

pub fn describe_moved(done: &StackRestack) -> String {
    if done.moved.is_empty() {
        return format!("{} is already on {}.", done.branch, done.onto);
    }
    let moved: Vec<&str> = done.moved.iter().map(|m| m.branch.as_str()).collect();
    format!("Restacked {} onto {}.", moved.join(", "), done.onto)
}

/// What moved, how to take it back, what was not done, and what went wrong.
/// The failure is the host's own account of the step after `done`, and says
/// itself whether that one moved anything.
pub fn describe_restacks(plans: &[StackRestackPlan], ran: &Ran) -> String {
    let done = &ran.done;
    let backups: Vec<&str> = done
        .iter()
        .filter_map(|one| one.backup.as_deref())
        .collect();
    let ended = done.len() + usize::from(ran.failure.is_some());
    let rest: Vec<&str> = plans
        .iter()
        .skip(ended)
        .map(|p| p.branch.as_str())
        .collect();
    let mut lines = vec![ran.failure.clone()];
    lines.extend(done.iter().map(|one| Some(describe_moved(one))));
    lines.push((!backups.is_empty()).then(|| {
        format!(
            "\"Undo restack\" in the Worktrees panel puts them back; the old commits are kept in {}.",
            backups.join(", ")
        )
    }));
    lines.extend(done.iter().map(|one| one.note.clone()));
    lines
        .push((!rest.is_empty()).then(|| format!("Still on their old base: {}.", rest.join(", "))));
    join_shown(lines, " ")
}

/// A line an agent handed over, read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestackProposal {
    pub branch: String,
    pub onto: String,
    /// The last commit that is not the branch's own; `None` to work it out.
    pub fork_point: Option<String>,
}

/// Two names of 1,024 bytes, the longest the host takes, a commit, and the words.
const LONGEST_PROPOSAL: usize = 2200;

/// `branch onto target`, with `after commit` or without.
pub fn parse_proposal(text: &str) -> Option<RestackProposal> {
    let line = text.trim();
    if text.chars().count() > LONGEST_PROPOSAL || line.chars().any(is_unseen) {
        return None;
    }
    let line = line.trim_start_matches('`').trim_end_matches(['`', '.']);
    let words: Vec<&str> = line.split_whitespace().collect();
    let (branch, onto, target) = match words.as_slice() {
        [branch, onto, target] | [branch, onto, target, _, _] => (branch, onto, target),
        _ => return None,
    };
    if !onto.eq_ignore_ascii_case("onto") {
        return None;
    }
    let fork_point = match words.as_slice() {
        [_, _, _, after, commit] => {
            let hex = commit.chars().all(|c| c.is_ascii_hexdigit());
            if !after.eq_ignore_ascii_case("after") || !hex || !matches!(commit.len(), 40 | 64) {
                return None;
            }
            Some(commit.to_ascii_lowercase())
        }
        _ => None,
    };
    Some(RestackProposal {
        branch: branch.to_string(),
        onto: target.to_string(),
        fork_point,
    })
}

pub fn describe_left_out(left: &[LeftOutBranch]) -> Option<String> {
    if left.is_empty() {
        return None;
    }
    let left: Vec<String> = left
        .iter()
        .map(|b| format!("{} ({})", b.branch, b.why))
        .collect();
    Some(with_unseen_shown(&format!(
        "Left where they were: {}.",
        left.join("; ")
    )))
}

pub fn status_label(status: RestackStatus) -> &'static str {
    match status {
        RestackStatus::Planned => "not done",
        RestackStatus::Rewriting => "unclear",
        RestackStatus::Restacked => "restacked",
        RestackStatus::Suggested => "to restack",
        RestackStatus::Skipped => "left alone",
        RestackStatus::Kept => "never restacked",
        RestackStatus::Refused => "refused by policy",
        RestackStatus::Conflict => "conflict",
        RestackStatus::Failed => "failed",
    }
}

pub fn status_tone(status: RestackStatus) -> Tone {
    match status {
        RestackStatus::Restacked => Tone::Ok,
        RestackStatus::Suggested | RestackStatus::Kept => Tone::Muted,
        RestackStatus::Refused | RestackStatus::Failed => Tone::Danger,
        _ => Tone::Warn,
    }
}

/// Whether a step can be done by hand now. One that belongs on another step
/// waits for it, or it would go onto the old commits.
pub fn can_restack(step: &PostLandRestackStep, steps: &[PostLandRestackStep]) -> bool {
    if matches!(step.status, RestackStatus::Restacked | RestackStatus::Kept) {
        return false;
    }
    let below = steps.iter().find(|other| other.branch == step.onto);
    below.is_none_or(|below| below.status == RestackStatus::Restacked)
}

/// Marks `branch` as restacked by hand.
pub fn mark_restacked(steps: &mut [PostLandRestackStep], branch: &str) {
    for step in steps.iter_mut().filter(|step| step.branch == branch) {
        step.status = RestackStatus::Restacked;
        step.new_tip = None;
        step.note = None;
    }
}

/// What an undo did, and whether there is something to look at.
pub fn describe_undo(record: Option<&RestackRecord>) -> (String, bool) {
    let undone = record.is_some_and(|record| record.undone);
    let left = record
        .map(|record| record.undo_left.clone())
        .unwrap_or_default();
    let did = if undone {
        "The restack was undone."
    } else {
        "Some branches were not put back; each one says why."
    };
    let look = !undone || !left.is_empty();
    let lines = std::iter::once(Some(did.to_string())).chain(left.into_iter().map(Some));
    (join_shown(lines, " "), look)
}

/// Whether the record says where a branch went, so that an undo has something
/// to put back.
pub fn has_new_tip(record: &RestackRecord) -> bool {
    record.steps.iter().any(|step| step.new_tip.is_some())
}

/// The restacks worth showing on their own: every interrupted one, and the
/// latest that can still be undone unless `shown` is that one. After an undo
/// that was held back the one before follows: a stack restacked by hand has one
/// for each step.
pub fn restacks_to_show<'a>(
    records: &'a [RestackRecord],
    shown: Option<&str>,
) -> Vec<&'a RestackRecord> {
    let moved = |s: &PostLandRestackStep| s.new_tip.as_ref().is_some_and(|tip| *tip != s.old_tip);
    let mut offered = HashSet::new();
    for record in records {
        if record.finished && !record.undone && record.steps.iter().any(moved) {
            offered.insert(record.id.as_str());
            if !record.undo_held {
                break;
            }
        }
    }
    records
        .iter()
        .filter(|r| {
            r.interrupted || (offered.contains(r.id.as_str()) && Some(r.id.as_str()) != shown)
        })
        .collect()
}

pub fn mode_explained(mode: PostLandRestackMode) -> &'static str {
    match mode {
        PostLandRestackMode::Off => "Stacked branches are not looked at after a landing.",
        PostLandRestackMode::Suggest => "Lists the branches stacked on a landed one. Nothing is rewritten until you press Restack.",
        PostLandRestackMode::Auto => "Rewrites the branches stacked on a landed one, without asking each time. Branches that are in use, changed, already pushed, or contain a merge or signed commits are left alone, and each restack can be undone.",
    }
}

/// The sentence about files that were settled by rule: the first ten by name.
pub fn settled_by_rule(files: &[AutoResolvedFile]) -> Option<String> {
    const SHOWN: usize = 10;
    if files.is_empty() {
        return None;
    }
    let names: Vec<String> = files
        .iter()
        .take(SHOWN)
        .map(|f| with_unseen_shown(&f.path))
        .collect();
    let more = files.len().saturating_sub(SHOWN);
    let more = if more > 0 {
        format!(", and {more} more")
    } else {
        String::new()
    };
    Some(format!(
        "Conflicts were settled by rule, so look these over: {}{more}.",
        names.join(", ")
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::wire::{MovedBranch, PlannedMove};

    pub(crate) fn step(branch: &str, onto: &str) -> PostLandRestackStep {
        PostLandRestackStep {
            branch: branch.into(),
            onto: onto.into(),
            fork_point: "f".repeat(40),
            old_tip: "a".repeat(40),
            status: RestackStatus::Suggested,
            ..Default::default()
        }
    }

    fn moved_step() -> PostLandRestackStep {
        PostLandRestackStep {
            status: RestackStatus::Restacked,
            new_tip: Some("b".repeat(40)),
            ..step("feat/a", "main")
        }
    }

    pub(crate) fn record(id: &str) -> RestackRecord {
        RestackRecord {
            id: id.into(),
            finished: true,
            target_branch: "main".into(),
            steps: vec![moved_step()],
            ..Default::default()
        }
    }

    pub(crate) fn plan(branch: &str, onto: &str) -> StackRestackPlan {
        StackRestackPlan {
            branch: branch.into(),
            onto: onto.into(),
            onto_tip: "c".repeat(40),
            base: "d".repeat(40),
            moves: vec![PlannedMove {
                branch: branch.into(),
                old_tip: format!("{branch}-tip"),
            }],
            ..Default::default()
        }
    }

    fn did(branch: &str, onto: &str) -> StackRestack {
        StackRestack {
            branch: branch.into(),
            onto: onto.into(),
            moved: vec![MovedBranch {
                branch: branch.into(),
                old_tip: "a".into(),
                new_tip: "b".into(),
                ..Default::default()
            }],
            record_id: Some(format!("of {branch}")),
            backup: Some(format!("refs/gitpulse/ops/{branch}")),
            ..Default::default()
        }
    }

    fn left(branch: &str, why: &str) -> LeftOutBranch {
        LeftOutBranch {
            branch: branch.into(),
            why: why.into(),
        }
    }

    #[test]
    fn a_refusal_is_shown_as_one() {
        assert_eq!(status_label(RestackStatus::Refused), "refused by policy");
        assert_eq!(status_label(RestackStatus::Failed), "failed");
        assert_eq!(status_tone(RestackStatus::Refused), Tone::Danger);
        assert_eq!(status_tone(RestackStatus::Restacked), Tone::Ok);
    }

    #[test]
    fn a_branch_waits_for_the_one_below_it() {
        let mut steps = vec![step("feat/a", "main"), step("feat/b", "feat/a")];
        let can = |steps: &[PostLandRestackStep]| {
            steps
                .iter()
                .map(|s| can_restack(s, steps))
                .collect::<Vec<_>>()
        };
        assert_eq!(can(&steps), [true, false]);
        mark_restacked(&mut steps, "feat/a");
        assert_eq!(can(&steps), [false, true]);
        let kept = PostLandRestackStep {
            status: RestackStatus::Kept,
            ..step("develop", "main")
        };
        assert!(!can_restack(&kept, std::slice::from_ref(&kept)));
        assert_eq!(status_label(kept.status), "never restacked");
    }

    #[test]
    fn interrupted_restacks_and_the_latest_undoable_one_are_offered() {
        let ids = |records: &[RestackRecord], shown| {
            let all = restacks_to_show(records, shown);
            all.iter().map(|r| r.id.clone()).collect::<Vec<_>>()
        };
        let crashed = RestackRecord {
            finished: false,
            interrupted: true,
            ..record("2")
        };
        let all = [record("3"), crashed, record("1")];
        assert_eq!(ids(&all, None), ["3", "2"]);
        assert_eq!(ids(&all[..2], Some("3")), ["2"]);
        let undone = RestackRecord {
            undone: true,
            ..record("3")
        };
        assert_eq!(ids(&[undone.clone(), record("1")], None), ["1"]);
        assert!(ids(&[undone], None).is_empty());
        let mut unmoved = record("3");
        unmoved.steps[0].new_tip = Some("a".repeat(40));
        assert!(ids(&[unmoved], None).is_empty());
        let held = RestackRecord {
            undo_held: true,
            ..record("3")
        };
        let all = [held, record("2"), record("1")];
        assert_eq!(ids(&all, None), ["3", "2"]);
        assert_eq!(ids(&all, Some("3")), ["2"]);
    }

    #[test]
    fn a_record_without_a_new_tip_has_no_undo() {
        let mut old = RestackRecord {
            finished: false,
            interrupted: true,
            ..record("2")
        };
        old.steps = vec![step("feat/a", "main")];
        assert_eq!(restacks_to_show(std::slice::from_ref(&old), None).len(), 1);
        assert!(!has_new_tip(&old) && has_new_tip(&record("3")));
    }

    #[test]
    fn an_undo_says_what_there_is_to_look_at() {
        let mut r = RestackRecord {
            undone: true,
            ..record("1")
        };
        assert_eq!(
            describe_undo(Some(&r)),
            ("The restack was undone.".into(), false)
        );
        r.undo_left = vec!["'feat/a': These files: x\u{202e}.txt".into()];
        let want = "The restack was undone. 'feat/a': These files: x\\u{202e}.txt";
        assert_eq!(describe_undo(Some(&r)), (want.into(), true));
        assert!(
            describe_undo(Some(&RestackRecord {
                undo_held: true,
                ..record("1")
            }))
            .1
        );
        assert!(describe_undo(None).1);
    }

    #[test]
    fn what_moved_and_what_stayed_are_named() {
        let mut done = did("feat/b", "main");
        done.moved.insert(
            0,
            MovedBranch {
                branch: "feat/a".into(),
                ..Default::default()
            },
        );
        assert_eq!(describe_moved(&done), "Restacked feat/a, feat/b onto main.");
        done.moved.clear();
        assert_eq!(describe_moved(&done), "feat/b is already on main.");
        assert_eq!(
            describe_left_out(&[left("archive/a-old", "it is locked, or under archive/")]).unwrap(),
            "Left where they were: archive/a-old (it is locked, or under archive/)."
        );
        assert_eq!(describe_left_out(&[]), None);
        assert_eq!(
            describe_left_out(&[left("ke\u{a0}pt", "it is locked")]).unwrap(),
            "Left where they were: ke\\u{a0}pt (it is locked)."
        );
        assert!(mode_explained(PostLandRestackMode::Auto).starts_with("Rewrites the branches"));
        assert!(mode_explained(PostLandRestackMode::Auto).contains("without asking"));
    }

    #[test]
    fn several_steps_tell_what_moved_the_way_back_and_the_rest() {
        let plans = [
            plan("feat/a", "main"),
            plan("feat/b", "feat/a"),
            plan("feat/c", "feat/b"),
        ];
        let mut ran = Ran {
            done: vec![did("feat/a", "main")],
            failure: None,
        };
        let told = describe_restacks(&plans, &ran);
        assert!(told.contains("Restacked feat/a onto main.") && told.contains("Undo restack"));
        assert!(told.contains("refs/gitpulse/ops/feat/a."));
        assert!(told.contains("Still on their old base: feat/b, feat/c."));
        let failure = "The checkout could not follow. These branches are on their new commits all the same: feat/b.";
        ran.failure = Some(failure.into());
        let told = describe_restacks(&plans, &ran);
        assert!(told.starts_with(failure) && told.contains("Still on their old base: feat/c."));
        assert!(!told.to_lowercase().contains("no branch"));
        let refused = Ran {
            done: vec![],
            failure: Some("refused".into()),
        };
        assert_eq!(describe_restacks(&[], &refused), "refused");
        let note = "Where the branches start now could not be recorded.";
        let mut one = did("feat/a", "main");
        one.note = Some(note.into());
        let told = describe_restacks(
            &plans[..1],
            &Ran {
                done: vec![one],
                failure: None,
            },
        );
        assert!(told.contains("Restacked feat/a onto main.") && told.contains(note));
    }

    #[test]
    fn a_proposal_is_read_as_it_was_given() {
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let want = RestackProposal {
            branch: "feat/b".into(),
            onto: "main".into(),
            fork_point: Some(commit.into()),
        };
        assert_eq!(
            parse_proposal(&format!("feat/b onto main after {commit}")),
            Some(want.clone())
        );
        let quoted = format!("  `feat/b onto main after {commit}`.\n");
        assert_eq!(parse_proposal(&quoted), Some(want));
        let plain = parse_proposal("feat/b onto release/1.2").unwrap();
        assert_eq!(
            (plain.onto.as_str(), plain.fork_point),
            ("release/1.2", None)
        );
        for line in [
            "",
            "feat/b",
            "feat/b main",
            "feat/b onto",
            "feat/b onto main after",
            "feat/b onto main after 0123abc",
            &format!("feat/b onto main before {commit}"),
            &format!("feat/b onto main after {commit} and more"),
            "restack feat/b onto main",
        ] {
            assert_eq!(parse_proposal(line), None, "{line}");
        }
    }

    #[test]
    fn a_proposal_with_what_nobody_sees_or_too_long_is_refused() {
        for unseen in [
            '\u{200b}', '\u{200d}', '\u{202e}', '\u{2066}', '\u{2069}', '\u{feff}', '\u{ad}',
            '\u{3164}', '\u{7}', '\u{a0}', '\u{2003}', '\u{3000}', '\u{2800}',
        ] {
            assert_eq!(parse_proposal(&format!("feat/{unseen}b onto main")), None);
            assert_eq!(parse_proposal(&format!("feat/b onto ma{unseen}in")), None);
        }
        assert_eq!(
            parse_proposal("prüfung/größe onto main").unwrap().branch,
            "prüfung/größe"
        );
        let long = "b".repeat(1024);
        let commit = "0".repeat(40);
        assert!(parse_proposal(&format!("{long} onto {long} after {commit}")).is_some());
        assert_eq!(
            parse_proposal(&format!("feat/b onto {}", "m".repeat(2200))),
            None
        );
    }

    fn two() -> Vec<StackRestackPlan> {
        let mut first = plan("feat/b", "main");
        let old = PlannedMove {
            branch: "feat/unrecorded".into(),
            old_tip: "u".into(),
        };
        first.moves.insert(0, old);
        first.left_out = vec![left("archive/a", "it is locked, or under archive/")];
        let notes = "Git notes stay with the old commits.".to_string();
        first.warnings = vec!["Not copied: \"a2 fix the parser\".".into(), notes.clone()];
        vec![
            first,
            StackRestackPlan {
                warnings: vec![notes],
                ..plan("feat/c", "feat/b")
            },
        ]
    }

    #[test]
    fn the_question_names_everything_once() {
        let text = describe_plans(&two());
        assert!(text.contains("feat/unrecorded, feat/b onto main; feat/c onto feat/b"));
        assert!(text.contains("archive/a (it is locked, or under archive/)"));
        assert!(text.contains("a2 fix the parser"));
        assert_eq!(text.matches("Git notes").count(), 1);
        let many: Vec<_> = (0..9).map(|i| plan(&format!("b{i}"), "main")).collect();
        let text = describe_plans(&many);
        assert!(many.iter().all(|p| text.contains(&p.branch)));
        assert_eq!(branches_moved(&two()), 3);
    }

    #[test]
    fn a_branch_without_commits_of_its_own_may_be_a_backup() {
        let mut backup = plan("a-old", "release");
        backup.base = "o".into();
        backup.moves[0].old_tip = "o".into();
        let alone = describe_plans(std::slice::from_ref(&backup));
        assert!(alone
            .starts_with("'a-old' has nothing of its own and would become the same as 'release'."));
        assert!(
            alone.contains("If it is your backup, press Cancel") && !alone.contains("rewrites")
        );
        let mut both = two();
        both.push(backup);
        let both = describe_plans(&both);
        assert!(both.contains(
            "This rewrites the commits of feat/unrecorded, feat/b onto main; feat/c onto feat/b."
        ));
        assert!(both.contains("'a-old' has nothing of its own"));
    }

    #[test]
    fn the_question_writes_out_what_nobody_sees() {
        let mut hidden = plan("feat/\u{202e}b", "ma\u{200b}in");
        hidden.left_out = vec![left("ke\u{2066}pt", "it is locked")];
        hidden.warnings = vec!["Not copied: \u{feff}one".into()];
        let text = describe_plans(&[hidden]);
        for shown in [
            "feat/\\u{202e}b",
            "ma\\u{200b}in",
            "ke\\u{2066}pt",
            "\\u{feff}one",
        ] {
            assert!(text.contains(shown), "{shown}");
        }
        assert!(text.contains("\n\n"));
        assert!(!text.chars().any(|c| c != '\n' && is_unseen(c)));
    }

    #[test]
    fn exactly_what_was_shown_is_done_in_order() {
        let plans = two();
        let mut seen = Vec::new();
        let ran = run_restacks(&plans, |plan, agreed| {
            let moved = agreed.moves.iter().map(|m| MovedBranch {
                branch: m.branch.clone(),
                old_tip: m.old_tip.clone(),
                new_tip: format!("new {}", m.branch),
                ..Default::default()
            });
            let one = StackRestack {
                moved: moved.collect(),
                ..did(&plan.branch, &plan.onto)
            };
            seen.push(agreed);
            Ok(one)
        });
        assert_eq!((ran.done.len(), ran.failure), (2, None));
        assert_eq!(seen[0].onto_tip, plans[0].onto_tip);
        // The second goes onto what the first made.
        assert_eq!(seen[1].onto_tip, "new feat/b");
        assert_eq!(seen[1].moves, plans[1].moves);
    }

    #[test]
    fn the_first_failure_stops_the_rest() {
        let mut runs = 0;
        let ran = run_restacks(&two(), |_, _| {
            runs += 1;
            Err("moved meanwhile".into())
        });
        assert_eq!((runs, ran.failure.as_deref()), (1, Some("moved meanwhile")));
        assert_eq!(
            branches_moved(&[StackRestackPlan {
                moves: vec![],
                ..plan("a", "b")
            }]),
            0
        );
    }

    #[test]
    fn the_first_ten_files_settled_by_rule_are_named() {
        let files: Vec<_> = (0..12)
            .map(|i| AutoResolvedFile {
                path: format!("f{i}"),
                ..Default::default()
            })
            .collect();
        assert_eq!(settled_by_rule(&[]), None);
        let told = settled_by_rule(&files).unwrap();
        assert!(told.ends_with("f9, and 2 more.") && !told.contains("f10"));
    }
}
