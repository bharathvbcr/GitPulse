// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Stacked pull requests, and where an opened one is shown.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::lists::is_open;
use crate::wire::PullRequestInfo;

/// A pull request's place in its stack, by number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackPlace {
    /// The whole stack, parents before children.
    pub chain: Vec<u64>,
    /// From 1.
    pub position: usize,
    pub parent: Option<u64>,
    pub children: Vec<u64>,
    /// The branch the bottom of the stack merges into.
    pub root_base: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackRow {
    /// Index into the list the rows were made from.
    pub index: usize,
    pub number: u64,
    pub depth: usize,
    pub parent: Option<u64>,
    pub position: usize,
    pub size: usize,
}

#[derive(Default)]
struct Graph {
    parent: HashMap<u64, u64>,
    children: HashMap<u64, Vec<u64>>,
}

/// Only open pull requests of this repository can stack: a fork's branch name
/// says nothing about a branch of ours.
fn graph(prs: &[PullRequestInfo]) -> Graph {
    let eligible: Vec<&PullRequestInfo> = prs
        .iter()
        .filter(|pr| {
            !pr.head_ref.is_empty()
                && !pr.base_ref.is_empty()
                && !pr.is_cross_repository
                && is_open(pr)
        })
        .collect();
    let mut by_head: HashMap<&str, u64> = HashMap::new();
    for pr in &eligible {
        by_head.entry(pr.head_ref.as_str()).or_insert(pr.number);
    }
    let raw: HashMap<u64, u64> = eligible
        .iter()
        .filter(|pr| pr.base_ref != pr.head_ref)
        .filter_map(|pr| Some((pr.number, *by_head.get(pr.base_ref.as_str())?)))
        .filter(|(number, parent)| number != parent)
        .collect();
    let mut cyclic: BTreeSet<u64> = BTreeSet::new();
    for pr in &eligible {
        let mut seen = BTreeSet::from([pr.number]);
        let mut at = raw.get(&pr.number);
        while let Some(next) = at {
            if !seen.insert(*next) {
                cyclic.extend(&seen);
                break;
            }
            at = raw.get(next);
        }
    }
    let mut out = Graph::default();
    for pr in &eligible {
        let Some(parent) = raw.get(&pr.number) else {
            continue;
        };
        if cyclic.contains(&pr.number) || cyclic.contains(parent) {
            continue;
        }
        out.parent.insert(pr.number, *parent);
        out.children.entry(*parent).or_default().push(pr.number);
    }
    out
}

/// `root` and everything stacked on it, each with its depth and parent.
fn subtree(graph: &Graph, root: u64) -> Vec<(u64, usize, Option<u64>)> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut stack = vec![(root, 0, None)];
    while let Some((number, depth, parent)) = stack.pop() {
        if !seen.insert(number) {
            continue;
        }
        out.push((number, depth, parent));
        for child in graph.children.get(&number).into_iter().flatten().rev() {
            stack.push((*child, depth + 1, Some(number)));
        }
    }
    out
}

/// The place of every pull request that is part of a stack.
pub fn stack_index(prs: &[PullRequestInfo]) -> BTreeMap<u64, StackPlace> {
    let graph = graph(prs);
    let mut out = BTreeMap::new();
    for pr in prs {
        if graph.parent.contains_key(&pr.number) || !graph.children.contains_key(&pr.number) {
            continue;
        }
        let chain: Vec<u64> = subtree(&graph, pr.number).iter().map(|n| n.0).collect();
        for (at, number) in chain.iter().enumerate() {
            out.insert(
                *number,
                StackPlace {
                    chain: chain.clone(),
                    position: at + 1,
                    parent: graph.parent.get(number).copied(),
                    children: graph.children.get(number).cloned().unwrap_or_default(),
                    root_base: pr.base_ref.clone(),
                },
            );
        }
    }
    out
}

/// The list with each stack's members under the one they are stacked on.
pub fn group_by_stack(prs: &[PullRequestInfo]) -> Vec<StackRow> {
    let graph = graph(prs);
    let mut at: HashMap<u64, usize> = HashMap::new();
    for (index, pr) in prs.iter().enumerate() {
        at.entry(pr.number).or_insert(index);
    }
    let mut rows = Vec::with_capacity(prs.len());
    let mut shown = BTreeSet::new();
    for pr in prs {
        if graph.parent.contains_key(&pr.number) || shown.contains(&pr.number) {
            continue;
        }
        let tree = subtree(&graph, pr.number);
        let size = tree.len();
        for (place, (number, depth, parent)) in tree.into_iter().enumerate() {
            shown.insert(number);
            rows.push(StackRow {
                index: at[&number],
                number,
                depth,
                parent,
                position: place + 1,
                size,
            });
        }
    }
    for (index, pr) in prs.iter().enumerate() {
        if shown.insert(pr.number) {
            rows.push(StackRow {
                index,
                number: pr.number,
                depth: 0,
                parent: None,
                position: 1,
                size: 1,
            });
        }
    }
    rows
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DetailTab {
    #[default]
    Overview,
    Conversation,
    Files,
}

impl DetailTab {
    pub const EVERY: [Self; 3] = [Self::Overview, Self::Conversation, Self::Files];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenDetail {
    pub number: u64,
    pub tab: DetailTab,
    /// A link or another view asked for it, rather than a press on its row.
    pub requested: bool,
}

/// Which pull request is open under its row, and which is pinned above the list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Placement {
    pub row: Option<OpenDetail>,
    pub pin: Option<OpenDetail>,
}

impl Placement {
    /// Opens a number somebody asked for, pinned when the list does not hold it.
    pub fn reveal(self, number: u64, tab: DetailTab, listed: bool) -> Self {
        let detail = Some(OpenDetail {
            number,
            tab,
            requested: true,
        });
        let pinned = self.pin.is_some_and(|pin| pin.number == number);
        if listed && !pinned {
            return Self {
                row: detail,
                ..self
            };
        }
        Self {
            row: self.row.filter(|row| pinned || row.number != number),
            pin: detail,
        }
    }

    pub fn toggle_row(self, number: u64) -> Self {
        if self.row.is_some_and(|row| row.number == number) {
            return Self { row: None, ..self };
        }
        Self {
            row: Some(OpenDetail {
                number,
                tab: DetailTab::Overview,
                requested: false,
            }),
            pin: self.pin.filter(|pin| pin.number != number),
        }
    }

    pub fn close_pin(self) -> Self {
        Self { pin: None, ..self }
    }

    /// After a merge or a close the row may leave the list and is let go.
    pub fn acted(mut self, number: u64) -> Self {
        if let Some(row) = self.row.as_mut().filter(|row| row.number == number) {
            row.requested = false;
        }
        self
    }

    pub fn settle(self, listed: &[u64]) -> Self {
        match self.row {
            Some(row) if !listed.contains(&row.number) => Self {
                row: None,
                pin: if row.requested { Some(row) } else { self.pin },
            },
            _ => self,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(number: u64, head: &str, base: &str) -> PullRequestInfo {
        PullRequestInfo {
            number,
            head_ref: head.into(),
            base_ref: base.into(),
            state: "OPEN".into(),
            ..Default::default()
        }
    }

    fn fork(number: u64, head: &str, base: &str) -> PullRequestInfo {
        PullRequestInfo {
            is_cross_repository: true,
            ..pr(number, head, base)
        }
    }

    fn shape(prs: &[PullRequestInfo]) -> Vec<(u64, usize, Option<u64>)> {
        group_by_stack(prs)
            .iter()
            .map(|row| (row.number, row.depth, row.parent))
            .collect()
    }

    #[test]
    fn groups_a_linear_stack_in_order() {
        let prs = [
            pr(103, "feat/b3", "feat/b2"),
            pr(104, "fix/typo", "main"),
            pr(101, "feat/b1", "main"),
            pr(102, "feat/b2", "feat/b1"),
        ];
        let index = stack_index(&prs);
        assert!(!index.contains_key(&104));
        let first = &index[&101];
        assert_eq!((first.position, first.parent), (1, None));
        assert_eq!(first.chain, [101, 102, 103]);
        assert_eq!(first.children, [102]);
        assert_eq!(first.root_base, "main");
        assert_eq!(index[&102].parent, Some(101));
        assert_eq!(index[&103].position, 3);
        assert!(index[&103].children.is_empty());
        let rows: Vec<_> = group_by_stack(&prs)
            .iter()
            .map(|r| (r.index, r.number, r.depth, r.parent, r.position, r.size))
            .collect();
        assert_eq!(
            rows,
            [
                (1, 104, 0, None, 1, 1),
                (2, 101, 0, None, 1, 3),
                (3, 102, 1, Some(101), 2, 3),
                (0, 103, 2, Some(102), 3, 3)
            ]
        );
    }

    #[test]
    fn a_parent_may_have_several_children() {
        let prs = [
            pr(10, "feat/base", "main"),
            pr(11, "feat/left", "feat/base"),
            pr(12, "feat/right", "feat/base"),
            pr(13, "feat/left-leaf", "feat/left"),
        ];
        assert_eq!(stack_index(&prs)[&10].children, [11, 12]);
        assert_eq!(stack_index(&prs)[&10].chain, [10, 11, 13, 12]);
        assert_eq!(
            shape(&prs),
            [
                (10, 0, None),
                (11, 1, Some(10)),
                (13, 2, Some(11)),
                (12, 1, Some(10))
            ]
        );
    }

    #[test]
    fn a_cycle_becomes_flat_rows() {
        let prs = [
            pr(20, "branch/a", "branch/b"),
            pr(21, "branch/b", "branch/a"),
            pr(22, "branch/c", "branch/a"),
            pr(23, "branch/self", "branch/self"),
        ];
        assert!(stack_index(&prs).is_empty());
        assert_eq!(
            shape(&prs),
            [(20, 0, None), (21, 0, None), (22, 0, None), (23, 0, None)]
        );
    }

    #[test]
    fn a_fork_is_never_part_of_a_stack() {
        let prs = [
            pr(30, "feat/auth", "main"),
            fork(31, "feat/oauth", "feat/auth"),
            fork(32, "feat/other", "main"),
            pr(33, "feat/local", "feat/other"),
        ];
        assert!(stack_index(&prs).is_empty());
        assert!(group_by_stack(&prs)
            .iter()
            .all(|r| r.depth == 0 && r.parent.is_none() && r.size == 1));
    }

    #[test]
    fn a_missing_parent_leaves_the_rest_of_the_stack() {
        let prs = [pr(42, "feat/b2", "feat/b1"), pr(43, "feat/b3", "feat/b2")];
        assert_eq!(shape(&prs), [(42, 0, None), (43, 1, Some(42))]);
    }

    const NONE: Placement = Placement {
        row: None,
        pin: None,
    };

    fn open(number: u64, tab: DetailTab, requested: bool) -> Option<OpenDetail> {
        Some(OpenDetail {
            number,
            tab,
            requested,
        })
    }

    #[test]
    fn a_listed_number_opens_under_its_row_and_another_is_pinned() {
        let at = NONE.reveal(4, DetailTab::Files, true);
        assert_eq!(at.row, open(4, DetailTab::Files, true));
        assert_eq!(at.pin, None);
        let at = NONE.toggle_row(4).reveal(90, DetailTab::Overview, false);
        assert_eq!(at.row.unwrap().number, 4);
        assert_eq!(at.pin.unwrap().number, 90);
    }

    #[test]
    fn one_number_is_never_shown_twice() {
        let again =
            NONE.reveal(4, DetailTab::Overview, false)
                .reveal(4, DetailTab::Conversation, true);
        assert_eq!(again.row, None);
        assert_eq!(again.pin.unwrap().tab, DetailTab::Conversation);
        let opened = again.toggle_row(4);
        assert_eq!(opened.row.unwrap().number, 4);
        assert_eq!(opened.pin, None);
        let lost = opened.reveal(4, DetailTab::Overview, false);
        assert_eq!(lost.row, None);
        assert_eq!(lost.pin.unwrap().number, 4);
    }

    #[test]
    fn rows_toggle_one_at_a_time() {
        let four = NONE.toggle_row(4);
        assert_eq!(four.toggle_row(5).row.unwrap().number, 5);
        assert_eq!(four.toggle_row(4), NONE);
    }

    #[test]
    fn a_row_that_left_the_list_closes_unless_it_was_asked_for() {
        assert_eq!(NONE.toggle_row(4).settle(&[5]), NONE);
        let asked = NONE.reveal(4, DetailTab::Files, true);
        assert_eq!(asked.settle(&[5]).row, None);
        assert_eq!(asked.settle(&[5]).pin, open(4, DetailTab::Files, true));
        assert_eq!(asked.acted(4).settle(&[]), NONE);
        assert_eq!(asked.acted(5), asked);
        assert_eq!(asked.settle(&[4]), asked);
        assert_eq!(
            asked.reveal(9, DetailTab::Overview, false).close_pin().pin,
            None
        );
    }
}
