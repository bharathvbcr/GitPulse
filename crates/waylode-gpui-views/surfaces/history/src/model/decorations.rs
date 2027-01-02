// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What is drawn on a commit: refs, the commit its branch line ends at, and
//! how often its author appears. Ported from `src/lib/graph/graphDecorations.ts`.

use std::collections::HashMap;

use super::author;
use crate::wire::{RefDecoration, RefKind, TagInfo, VisualCommitRow};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefItemKind {
    Head,
    CurrentBranch,
    LocalBranch,
    RemoteBranch,
    Tag,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefItem {
    pub name: String,
    pub kind: RefItemKind,
    pub ahead_of_base: Option<usize>,
    pub compared_to: Option<String>,
}

pub fn refs_by_commit(refs: &[RefDecoration], tags: &[TagInfo]) -> HashMap<String, Vec<RefItem>> {
    let standing: HashMap<&str, &TagInfo> =
        tags.iter().map(|tag| (tag.name.as_str(), tag)).collect();
    let mut map: HashMap<String, Vec<RefItem>> = HashMap::new();
    for item in refs {
        let kind = match item.kind {
            RefKind::Head => RefItemKind::Head,
            RefKind::Tag => RefItemKind::Tag,
            RefKind::Remote => RefItemKind::RemoteBranch,
            RefKind::Other => RefItemKind::Other,
            RefKind::Local if item.is_head => RefItemKind::CurrentBranch,
            RefKind::Local => RefItemKind::LocalBranch,
        };
        let list = map.entry(item.commit_id.clone()).or_default();
        if list
            .iter()
            .any(|at| at.name == item.name && at.kind == kind)
        {
            continue;
        }
        let tag = (kind == RefItemKind::Tag)
            .then(|| standing.get(item.name.as_str()))
            .flatten();
        list.push(RefItem {
            name: item.name.clone(),
            kind,
            ahead_of_base: tag.map(|tag| tag.commits_ahead_of_base),
            compared_to: tag.and_then(|tag| tag.compared_to.clone()),
        });
    }
    map
}

/// The row each branch's closing line descends to, by the row it leaves.
pub fn close_targets(rows: &[VisualCommitRow]) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    for (at, row) in rows.iter().enumerate() {
        let Some(first) = row.connections.first() else {
            continue;
        };
        if first.is_dangling || first.is_merge || first.to_lane == first.from_lane {
            continue;
        }
        let target = at + first.to_row_offset as usize;
        if target > at && target < rows.len() {
            map.insert(row.id.clone(), target);
        }
    }
    map
}

/// Commits of each person, whatever name they used.
pub fn commits_by_author(rows: &[VisualCommitRow]) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for row in rows {
        *counts
            .entry(author::key(&row.author_name, &row.author_email).to_string())
            .or_insert(0) += 1;
    }
    counts
}

pub fn author_count(counts: &HashMap<String, usize>, name: &str, email: &str) -> Option<usize> {
    counts.get(author::key(name, email)).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::fixture::{edge, row};
    use crate::wire::LaneConnection;

    fn named(name: &str, kind: RefKind, commit: &str, is_head: bool) -> RefDecoration {
        RefDecoration {
            name: name.into(),
            kind,
            commit_id: commit.into(),
            is_head,
            remote: None,
        }
    }

    #[test]
    fn labels_every_kind_and_the_checked_out_branch_apart() {
        let map = refs_by_commit(
            &[
                named("HEAD", RefKind::Head, "c1", false),
                named("main", RefKind::Local, "c1", true),
                named("feat", RefKind::Local, "c2", false),
                named("origin/main", RefKind::Remote, "c1", false),
                named("v1", RefKind::Tag, "c2", false),
                named("refs/agent/x", RefKind::Other, "c2", false),
            ],
            &[],
        );
        let kinds = |id: &str| {
            map[id]
                .iter()
                .map(|item| (item.name.as_str(), item.kind))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            kinds("c1"),
            [
                ("HEAD", RefItemKind::Head),
                ("main", RefItemKind::CurrentBranch),
                ("origin/main", RefItemKind::RemoteBranch)
            ]
        );
        assert_eq!(
            kinds("c2"),
            [
                ("feat", RefItemKind::LocalBranch),
                ("v1", RefItemKind::Tag),
                ("refs/agent/x", RefItemKind::Other)
            ]
        );
    }

    #[test]
    fn standing_goes_to_tags_only_and_what_is_not_known_stays_unknown() {
        let map = refs_by_commit(
            &[
                named("v1", RefKind::Tag, "c1", false),
                named("v1", RefKind::Local, "c2", false),
                named("v2", RefKind::Tag, "c3", false),
            ],
            &[TagInfo {
                name: "v1".into(),
                commits_ahead_of_base: 3,
                compared_to: Some("main".into()),
                ..Default::default()
            }],
        );
        assert_eq!(map["c1"][0].ahead_of_base, Some(3));
        assert_eq!(map["c1"][0].compared_to.as_deref(), Some("main"));
        assert_eq!(map["c2"][0].ahead_of_base, None);
        assert_eq!(map["c3"][0].compared_to, None);
    }

    #[test]
    fn one_chip_for_a_name_and_kind() {
        let main = named("main", RefKind::Local, "c1", false);
        assert_eq!(refs_by_commit(&[main.clone(), main], &[])["c1"].len(), 1);
    }

    #[test]
    fn names_where_a_closing_line_ends() {
        let mut tip = row("tip");
        tip.connections = vec![edge(1, 0, 2)];
        let rows = [tip, row("main1"), row("base")];
        assert_eq!(close_targets(&rows)["tip"], 2);
    }

    #[test]
    fn ignores_straight_merge_dangling_and_unloaded_lines() {
        let with = |id: &str, line: LaneConnection| {
            let mut row = row(id);
            row.connections = vec![line];
            row
        };
        let rows = [
            with("straight", edge(0, 0, 1)),
            with(
                "merge",
                LaneConnection {
                    is_merge: true,
                    ..edge(0, 1, 1)
                },
            ),
            with(
                "dangling",
                LaneConnection {
                    is_dangling: true,
                    ..edge(1, 0, 1)
                },
            ),
            with("past", edge(1, 0, 99)),
            row("last"),
        ];
        assert!(close_targets(&rows).is_empty());
    }

    #[test]
    fn counts_a_person_once_across_names() {
        let by = |id: &str, name: &str, email: &str| {
            let mut row = row(id);
            row.author_name = name.into();
            row.author_email = email.into();
            row
        };
        let rows = [
            by("a", "Ada", "ada@example.com"),
            by("b", "Ada Lovelace", "ada@example.com"),
            by("c", "Bob", "bob@example.com"),
        ];
        let counts = commits_by_author(&rows);
        assert_eq!(author_count(&counts, "Ada", "ada@example.com"), Some(2));
        assert_eq!(author_count(&counts, "Bob", "bob@example.com"), Some(1));
        assert_eq!(author_count(&counts, "Eve", "eve@example.com"), None);
    }
}
