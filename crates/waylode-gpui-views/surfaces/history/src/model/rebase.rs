// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The plan of an interactive rebase. Ported from `src/lib/rebase/planner.ts`.

use crate::wire::{RebaseActionKind, RebaseRangeCommit, RebaseStep};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Action {
    #[default]
    Pick,
    Reword,
    Edit,
    Squash,
    Fixup,
    Drop,
}

impl Action {
    pub const ALL: [Self; 6] = [
        Self::Pick,
        Self::Reword,
        Self::Edit,
        Self::Squash,
        Self::Fixup,
        Self::Drop,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Pick => "Pick",
            Self::Reword => "Reword",
            Self::Edit => "Edit",
            Self::Squash => "Squash",
            Self::Fixup => "Fixup",
            Self::Drop => "Drop",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub action: Action,
    /// The commit's subject, or the message typed for a reword.
    pub summary: String,
}

pub fn seed(commits: &[RebaseRangeCommit]) -> Vec<Item> {
    commits
        .iter()
        .map(|commit| Item {
            id: commit.id.clone(),
            action: Action::Pick,
            summary: commit.summary.clone(),
        })
        .collect()
}

pub fn steps(items: &[Item]) -> Vec<RebaseStep> {
    items
        .iter()
        .map(|item| RebaseStep {
            commit_id: item.id.clone(),
            action: match item.action {
                Action::Pick => RebaseActionKind::Pick,
                Action::Reword => RebaseActionKind::Reword(item.summary.clone()),
                Action::Edit => RebaseActionKind::Edit,
                Action::Squash => RebaseActionKind::Squash,
                Action::Fixup => RebaseActionKind::Fixup,
                Action::Drop => RebaseActionKind::Drop,
            },
        })
        .collect()
}

/// Takes one "fixup! " or "squash! " off the front.
fn prefix(summary: &str) -> Option<(Action, &str)> {
    let text = summary.trim_start();
    let (word, rest) = text.split_once('!')?;
    let action = match word.to_ascii_lowercase().as_str() {
        "fixup" => Action::Fixup,
        "squash" => Action::Squash,
        _ => return None,
    };
    rest.starts_with(char::is_whitespace)
        .then(|| (action, rest.trim_start()))
}

/// What a subject folds into, the innermost name first.
fn targets(summary: &str) -> Option<(Action, Vec<&str>)> {
    let (action, mut rest) = prefix(summary)?;
    let mut targets = Vec::new();
    while !rest.is_empty() {
        targets.push(rest);
        match prefix(rest) {
            Some((_, inner)) => rest = inner,
            None => break,
        }
    }
    targets.reverse();
    (!targets.is_empty()).then_some((action, targets))
}

fn names(item: &Item, target: &str) -> bool {
    let hash = (4..=40).contains(&target.len()) && target.bytes().all(|b| b.is_ascii_hexdigit());
    item.summary.starts_with(target)
        || hash
            && item
                .id
                .to_ascii_lowercase()
                .starts_with(&target.to_ascii_lowercase())
}

/// Puts each "fixup!" and "squash!" commit after the one it names. One that
/// names no earlier commit stays where it is, as a pick.
pub fn autosquash(items: &[Item]) -> Vec<Item> {
    let mut roots: Vec<(Item, Vec<Item>)> = Vec::new();
    for item in items {
        let Some((action, targets)) = targets(&item.summary) else {
            roots.push((item.clone(), Vec::new()));
            continue;
        };
        let root = targets
            .iter()
            .find_map(|target| roots.iter().position(|(root, _)| names(root, target)));
        match root {
            Some(at) => roots[at].1.push(Item {
                action,
                ..item.clone()
            }),
            None => roots.push((
                Item {
                    action: Action::Pick,
                    ..item.clone()
                },
                Vec::new(),
            )),
        }
    }
    roots
        .into_iter()
        .flat_map(|(root, folded)| std::iter::once(root).chain(folded))
        .collect()
}

/// Why Git would refuse the plan, if it would.
pub fn problem(items: &[Item]) -> Option<String> {
    let mut kept = false;
    for item in items {
        match item.action {
            Action::Pick | Action::Reword | Action::Edit => kept = true,
            Action::Squash | Action::Fixup if !kept => {
                return Some(format!(
                    "Can't {} {}: no kept commit before it to combine into.",
                    item.action.label().to_lowercase(),
                    super::short(&item.id, 8)
                ))
            }
            _ => {}
        }
    }
    None
}

/// Moves one step up or down; `None` at the ends.
pub fn moved(items: &[Item], at: usize, down: bool) -> Option<Vec<Item>> {
    let to = if down { at + 1 } else { at.checked_sub(1)? };
    if at >= items.len() || to >= items.len() {
        return None;
    }
    let mut next = items.to_vec();
    next.swap(at, to);
    Some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, summary: &str, action: Action) -> Item {
        Item {
            id: id.into(),
            action,
            summary: summary.into(),
        }
    }
    fn picks(list: &[(&str, &str)]) -> Vec<Item> {
        list.iter()
            .map(|(id, summary)| item(id, summary, Action::Pick))
            .collect()
    }
    fn shape(items: &[Item]) -> Vec<(&str, Action)> {
        items
            .iter()
            .map(|item| (item.id.as_str(), item.action))
            .collect()
    }

    /// The table the host and real Git are held to as well.
    #[test]
    fn agrees_with_git_on_which_plans_run() {
        #[derive(serde::Deserialize)]
        struct Case {
            plan: Vec<String>,
            accepted: bool,
        }
        let cases: Vec<Case> = serde_json::from_str(include_str!(
            "../../../../../../src/lib/rebase/planCases.json"
        ))
        .unwrap();
        assert!(cases.len() >= 20);
        for case in cases {
            let plan: Vec<Item> = case
                .plan
                .iter()
                .map(|name| {
                    let action = Action::ALL
                        .into_iter()
                        .find(|action| action.label() == name)
                        .unwrap();
                    item("c000000000", "s", action)
                })
                .collect();
            assert_eq!(problem(&plan).is_none(), case.accepted, "{:?}", case.plan);
        }
    }

    #[test]
    fn says_which_commit_has_nothing_to_join() {
        let plan = [
            item("c000000000", "x", Action::Drop),
            item("c100000000", "x", Action::Fixup),
        ];
        assert_eq!(
            problem(&plan).unwrap(),
            "Can't fixup c1000000: no kept commit before it to combine into."
        );
    }

    #[test]
    fn a_plan_starts_as_picks_in_order_however_long() {
        let commits: Vec<RebaseRangeCommit> = (0..25)
            .map(|n| RebaseRangeCommit {
                id: format!("c{n}"),
                summary: format!("summary c{n}"),
            })
            .collect();
        let plan = seed(&commits);
        assert_eq!(plan.len(), 25);
        assert!(plan.iter().all(|item| item.action == Action::Pick));
        assert_eq!(plan[24].summary, "summary c24");
        assert!(seed(&[]).is_empty());
    }

    #[test]
    fn a_step_moves_by_one_and_stops_at_the_ends() {
        let plan = picks(&[("c1", "a"), ("c2", "b"), ("c3", "c")]);
        let ids = |plan: &[Item]| plan.iter().map(|i| i.id.clone()).collect::<Vec<_>>();
        let up = moved(&plan, 1, false).unwrap();
        assert_eq!(ids(&up), ["c2", "c1", "c3"]);
        assert_eq!(ids(&moved(&up, 1, true).unwrap()), ["c2", "c3", "c1"]);
        for (at, down) in [(0, false), (2, true), (99, false)] {
            assert!(moved(&plan, at, down).is_none());
        }
    }

    #[test]
    fn folds_after_the_commit_named() {
        let plan = picks(&[
            ("11111111aaaa", "feat: auth"),
            ("22222222bbbb", "docs: readme"),
            ("33333333cccc", "fixup! feat: auth"),
            ("44444444dddd", "squash! feat: auth"),
            ("55555555eeee", " fixup!  docs: readme"),
        ]);
        let out = autosquash(&plan);
        assert_eq!(
            shape(&out),
            [
                ("11111111aaaa", Action::Pick),
                ("33333333cccc", Action::Fixup),
                ("44444444dddd", Action::Squash),
                ("22222222bbbb", Action::Pick),
                ("55555555eeee", Action::Fixup),
            ]
        );
        assert_eq!(problem(&out), None);
    }

    #[test]
    fn a_fold_of_a_fold_goes_to_the_first_commit() {
        let out = autosquash(&picks(&[
            ("aaaa0001", "feat: login"),
            ("aaaa0002", "feat: login v2"),
            ("aaaa0003", "fixup! feat: login"),
            ("aaaa0004", "chore: lint"),
            ("aaaa0005", "squash! fixup! feat: login"),
            ("aaaa0006", "fixup! fixup! feat: login"),
        ]));
        assert_eq!(
            shape(&out),
            [
                ("aaaa0001", Action::Pick),
                ("aaaa0003", Action::Fixup),
                ("aaaa0005", Action::Squash),
                ("aaaa0006", Action::Fixup),
                ("aaaa0002", Action::Pick),
                ("aaaa0004", Action::Pick),
            ]
        );
    }

    #[test]
    fn a_fold_may_name_a_hash_or_the_start_of_a_subject() {
        let out = autosquash(&picks(&[
            ("deadbeef1234567890", "refactor: parser"),
            ("cafebabe0987654321", "test: parser"),
            ("000011112222333344", "fixup! deadbeef"),
            ("999988887777666655", "squash! test: par"),
        ]));
        assert_eq!(
            shape(&out),
            [
                ("deadbeef1234567890", Action::Pick),
                ("000011112222333344", Action::Fixup),
                ("cafebabe0987654321", Action::Pick),
                ("999988887777666655", Action::Squash),
            ]
        );
    }

    #[test]
    fn a_fold_without_its_commit_stays_a_pick() {
        let plan = picks(&[
            ("c1000000", "fixup! nonexistent target"),
            ("c2000000", "feat: real commit"),
            ("c3000000", "squash! future commit"),
            ("c4000000", "future commit"),
        ]);
        assert_eq!(autosquash(&plan), plan);
    }

    #[test]
    fn a_reword_carries_its_message() {
        let steps = steps(&[
            item("c1", "new words", Action::Reword),
            item("c2", "x", Action::Drop),
        ]);
        assert_eq!(
            steps[0].action,
            RebaseActionKind::Reword("new words".into())
        );
        assert_eq!(steps[1].action, RebaseActionKind::Drop);
    }
}
