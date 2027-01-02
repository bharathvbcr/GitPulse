// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tree the stack page draws, from the host's flat list. Ported from
//! `src/lib/stack/tree.ts`.
//!
//! `parent_branch_name` is set only while a branch sits exactly on the current
//! tip of another one: Git keeps no "was cut from" edge. So a stack that
//! drifted apart does not read as out of date, it reads as separate roots, and
//! [`rootless_branches`] says so.

use std::collections::{HashMap, HashSet};

use crate::text::by_name;
use crate::wire::{BranchInfo, StackHierarchyPayload, StackedBranchNode};

/// One drawn line of the tree.
#[derive(Clone, Debug, PartialEq)]
pub struct StackTreeRow {
    pub node: StackedBranchNode,
    /// 0 for a root.
    pub depth: usize,
    /// The last child of its parent.
    pub is_last: bool,
    pub has_children: bool,
}

type Children<'a> = HashMap<&'a str, Vec<&'a StackedBranchNode>>;

fn index(nodes: &[StackedBranchNode]) -> HashMap<&str, &StackedBranchNode> {
    nodes.iter().map(|n| (n.branch_name.as_str(), n)).collect()
}

/// A parent that names another branch of the list.
fn parent<'a>(
    node: &'a StackedBranchNode,
    by: &HashMap<&str, &StackedBranchNode>,
) -> Option<&'a str> {
    node.parent_branch_name
        .as_deref()
        .filter(|name| !name.is_empty() && *name != node.branch_name && by.contains_key(name))
}

/// From the parent names alone. The host's own child lists say the same thing a
/// second time, and two accounts of one relation can disagree.
fn children(nodes: &[StackedBranchNode]) -> Children<'_> {
    let by = index(nodes);
    let mut out = Children::new();
    for node in nodes {
        if let Some(parent) = parent(node, &by) {
            out.entry(parent).or_default().push(node);
        }
    }
    for list in out.values_mut() {
        list.sort_by(|a, b| by_name(&a.branch_name, &b.branch_name));
    }
    out
}

/// Parents before their children, sorted by name in each level. Every branch is
/// drawn exactly once, also when the parent names form a circle.
pub fn stack_tree_rows(nodes: &[StackedBranchNode]) -> Vec<StackTreeRow> {
    let by = index(nodes);
    let children = children(nodes);
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    let mut roots: Vec<_> = nodes.iter().filter(|n| parent(n, &by).is_none()).collect();
    roots.sort_by(|a, b| by_name(&a.branch_name, &b.branch_name));
    let last = roots.len().saturating_sub(1);
    let roots = roots.into_iter().enumerate().map(|(at, n)| (n, at == last));
    // What no root reaches is inside a circle; it is drawn rather than lost.
    for (root, is_last) in roots.chain(nodes.iter().map(|n| (n, true))) {
        let mut stack = vec![(root, 0, is_last)];
        while let Some((node, depth, is_last)) = stack.pop() {
            if !seen.insert(node.branch_name.as_str()) {
                continue;
            }
            let kids: Vec<_> = children
                .get(node.branch_name.as_str())
                .into_iter()
                .flatten()
                .filter(|kid| !seen.contains(kid.branch_name.as_str()))
                .copied()
                .collect();
            rows.push(StackTreeRow {
                node: node.clone(),
                depth,
                is_last,
                has_children: !kids.is_empty(),
            });
            let last = kids.len().saturating_sub(1);
            let kids = kids.into_iter().enumerate().rev();
            stack.extend(kids.map(|(at, kid)| (kid, depth + 1, at == last)));
        }
    }
    rows
}

/// Every branch above `branch`, nearest first.
pub fn descendants_of<'a>(
    nodes: &'a [StackedBranchNode],
    branch: &str,
) -> Vec<&'a StackedBranchNode> {
    let children = children(nodes);
    let mut seen = HashSet::from([branch.to_string()]);
    let mut out = Vec::new();
    let mut level = vec![branch.to_string()];
    while !level.is_empty() {
        level.sort();
        let mut next = Vec::new();
        for name in &level {
            for child in children.get(name.as_str()).into_iter().flatten() {
                if seen.insert(child.branch_name.clone()) {
                    out.push(*child);
                    next.push(child.branch_name.clone());
                }
            }
        }
        level = next;
    }
    out
}

/// Whether anything is above `branch`, for the words of its button. A branch on
/// the same commit only marks it and does not count. What moves is the host's
/// plan, never this.
pub fn has_branches_above(nodes: &[StackedBranchNode], branch: &str) -> bool {
    let by = index(nodes);
    let tip = by.get(branch).map(|node| node.tip_commit_id.as_str());
    descendants_of(nodes, branch)
        .iter()
        .any(|node| Some(node.tip_commit_id.as_str()) != tip)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Upstream {
    pub name: String,
    pub ahead: usize,
    pub behind: usize,
    pub gone: bool,
}

/// What a row says beyond its place in the tree.
#[derive(Clone, Debug, PartialEq)]
pub struct StackBranchFacts {
    pub behind_base: usize,
    /// What `behind_base` was measured against; `None` when it was not.
    pub compared_to: Option<String>,
    pub upstream: Option<Upstream>,
    pub last_commit_timestamp: i64,
    pub last_author: String,
    pub last_summary: String,
}

/// `None` when the branch list does not have the branch: unknown, and not zero
/// behind.
pub fn stack_branch_facts(name: &str, branches: &[BranchInfo]) -> Option<StackBranchFacts> {
    let info = branches.iter().find(|b| !b.is_remote && b.name == name)?;
    Some(StackBranchFacts {
        behind_base: info.commits_behind_base,
        compared_to: info.compared_to.clone(),
        upstream: info.upstream.clone().map(|name| Upstream {
            name,
            ahead: info.ahead_count,
            behind: info.behind_count,
            gone: info.is_gone,
        }),
        last_commit_timestamp: info.last_commit_timestamp,
        last_author: info.last_author.clone(),
        last_summary: info.last_summary.clone(),
    })
}

/// Local branches on no stack. Not an error: a stack that drifted apart looks
/// like this from the side of Git.
pub fn rootless_branches(
    nodes: &[StackedBranchNode],
    branches: &[BranchInfo],
    default_branch: &str,
) -> Vec<String> {
    let children = children(nodes);
    let mut placed: HashSet<&str> = children.keys().copied().collect();
    let kids = children.values().flatten();
    placed.extend(kids.map(|kid| kid.branch_name.as_str()));
    let mut out: Vec<String> = branches
        .iter()
        .filter(|b| !b.is_remote && b.name != default_branch && !placed.contains(b.name.as_str()))
        .map(|b| b.name.clone())
        .collect();
    out.sort_by(|a, b| by_name(a, b));
    out
}

/// The sentence for branches whose base the host did not finish looking for.
/// Showing one as a root without it would pass an open question off as an
/// answer.
pub fn unresolved_stack_notice(payload: &StackHierarchyPayload) -> Option<String> {
    let n = payload.unresolved_branches;
    if n == 0 {
        return None;
    }
    let why = if payload.walk_incomplete {
        "the history walk did not finish (its commit or time budget ran out, or git failed) before reaching their base"
    } else {
        "their history couldn't be read"
    };
    let (plural, they) = if n == 1 {
        ("", "It is")
    } else {
        ("es", "They are")
    };
    Some(format!(
        "{n} branch{plural} couldn't be placed on a stack: {why}. {they} shown without a base rather than guessed."
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn node(branch: &str, parent: Option<&str>, children: &[&str]) -> StackedBranchNode {
        StackedBranchNode {
            branch_name: branch.into(),
            tip_commit_id: format!("tip-{branch}"),
            parent_branch_name: parent.map(Into::into),
            child_branch_names: children.iter().map(|c| c.to_string()).collect(),
            commit_count_ahead_of_parent: 1,
        }
    }

    pub(crate) fn branch(name: &str) -> BranchInfo {
        BranchInfo {
            name: name.into(),
            tip_commit_id: format!("tip-{name}"),
            ..Default::default()
        }
    }

    /// main <- feat-a <- feat-b, and a second child of main.
    fn chain() -> Vec<StackedBranchNode> {
        vec![
            node("main", None, &["feat-a", "zzz-side"]),
            node("feat-a", Some("main"), &["feat-b"]),
            node("feat-b", Some("feat-a"), &[]),
            node("zzz-side", Some("main"), &[]),
        ]
    }

    fn drawn(rows: &[StackTreeRow]) -> Vec<(&str, usize)> {
        rows.iter()
            .map(|r| (r.node.branch_name.as_str(), r.depth))
            .collect()
    }

    fn names(mut rows: Vec<String>) -> Vec<String> {
        rows.sort();
        rows
    }

    #[test]
    fn parents_come_before_their_children() {
        let rows = stack_tree_rows(&chain());
        assert_eq!(
            drawn(&rows),
            [("main", 0), ("feat-a", 1), ("feat-b", 2), ("zzz-side", 1)]
        );
        assert!(!rows[1].is_last && rows[3].is_last);
        assert!(rows[1].has_children && !rows[2].has_children);
    }

    #[test]
    fn the_same_repository_draws_the_same_tree() {
        let c = chain();
        let shuffled = [c[3].clone(), c[2].clone(), c[0].clone(), c[1].clone()];
        assert_eq!(stack_tree_rows(&shuffled), stack_tree_rows(&c));
    }

    #[test]
    fn a_circle_and_a_missing_parent_lose_no_branch() {
        let circle = [
            node("a", Some("b"), &["b"]),
            node("b", Some("a"), &["a"]),
            node("main", None, &[]),
        ];
        let rows = stack_tree_rows(&circle);
        let all = rows.iter().map(|r| r.node.branch_name.clone()).collect();
        assert_eq!(names(all), ["a", "b", "main"]);
        let orphaned = [node("feat", Some("ghost"), &[]), node("main", None, &[])];
        assert_eq!(
            drawn(&stack_tree_rows(&orphaned)),
            [("feat", 0), ("main", 0)]
        );
    }

    #[test]
    fn only_the_parent_name_decides() {
        let rows = stack_tree_rows(&[
            node("main", None, &["feat"]),
            node("feat", Some("other"), &[]),
            node("other", None, &[]),
        ]);
        assert_eq!(drawn(&rows), [("main", 0), ("other", 0), ("feat", 1)]);
        assert!(!rows[0].has_children);
    }

    #[test]
    fn descendants_are_nearest_first_and_end_on_a_circle() {
        let c = chain();
        let of = |nodes: &[StackedBranchNode], name| -> Vec<String> {
            let all = descendants_of(nodes, name);
            all.iter().map(|n| n.branch_name.clone()).collect()
        };
        assert_eq!(of(&c, "main"), ["feat-a", "zzz-side", "feat-b"]);
        assert_eq!(of(&c, "feat-a"), ["feat-b"]);
        assert!(of(&c, "feat-b").is_empty());
        let circle = [node("a", Some("b"), &["b"]), node("b", Some("a"), &["a"])];
        assert_eq!(of(&circle, "a"), ["b"]);
    }

    #[test]
    fn a_backup_on_the_same_commit_is_not_above() {
        let mut c = chain();
        assert!(has_branches_above(&c, "feat-a"));
        assert!(!has_branches_above(&c, "feat-b") && !has_branches_above(&c, "unknown"));
        let mut backup = node("feat-b-backup", Some("feat-b"), &[]);
        backup.tip_commit_id = "tip-feat-b".into();
        c.push(backup);
        assert!(!has_branches_above(&c, "feat-b"));
        c.push(node("feat-c", Some("feat-b-backup"), &[]));
        assert!(has_branches_above(&c, "feat-b"));
    }

    #[test]
    fn facts_are_unknown_and_never_zero_without_the_branch() {
        assert_eq!(stack_branch_facts("feat-a", &[]), None);
        let mut b = branch("feat-a");
        assert_eq!(
            stack_branch_facts("feat-a", &[b.clone()]).unwrap().upstream,
            None
        );
        b.commits_behind_base = 4;
        b.compared_to = Some("main".into());
        b.upstream = Some("origin/feat-a".into());
        (b.ahead_count, b.behind_count) = (2, 1);
        let facts = stack_branch_facts("feat-a", &[b.clone()]).unwrap();
        assert_eq!(
            (facts.behind_base, facts.compared_to.as_deref()),
            (4, Some("main"))
        );
        let up = facts.upstream.unwrap();
        assert_eq!((up.ahead, up.behind, up.gone), (2, 1, false));
        b.is_remote = true;
        assert_eq!(stack_branch_facts("feat-a", &[b]), None);
    }

    #[test]
    fn branches_on_no_stack_are_named() {
        let mut remote = branch("origin/drifted");
        remote.is_remote = true;
        let all = [
            branch("main"),
            branch("feat-a"),
            branch("feat-b"),
            branch("drifted"),
            remote,
        ];
        assert_eq!(rootless_branches(&chain(), &all, "main"), ["drifted"]);
        assert!(rootless_branches(&[], &all[..1], "main").is_empty());
        let plain = [branch("main"), branch("b"), branch("a")];
        assert_eq!(rootless_branches(&[], &plain, "main"), ["a", "b"]);
    }

    #[test]
    fn an_unfinished_walk_is_said() {
        let told = |unresolved_branches, walk_incomplete| {
            unresolved_stack_notice(&StackHierarchyPayload {
                unresolved_branches,
                walk_incomplete,
                ..Default::default()
            })
        };
        assert_eq!(told(0, false), None);
        assert_eq!(told(0, true), None);
        let many = told(20, true).unwrap();
        assert!(many.contains("20 branches couldn't be placed"));
        assert!(many.contains("budget") && many.contains("git failed"));
        assert!(!many.contains("unplaced"));
        let one = told(1, false).unwrap();
        assert!(one.contains("1 branch couldn't be placed") && !one.contains("budget"));
    }
}
