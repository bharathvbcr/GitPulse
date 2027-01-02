// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which rows are on screen, and the line about the folder the person is in.
//! Ported from `work/focus.ts`.

use super::projection::WorkRow;
use crate::wire::{BranchInfo, FileStatus};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Facet {
    #[default]
    All,
    Attention,
    Dirty,
    Agents,
    Blocked,
    PullRequests,
}

impl Facet {
    pub fn holds(self, row: &WorkRow) -> bool {
        match self {
            Facet::All => true,
            Facet::Attention => row.needs_attention(),
            Facet::Blocked => row.operation.is_some(),
            Facet::Dirty => row.dirty_count().is_some_and(|files| files > 0),
            Facet::Agents => !row.agent_kinds().is_empty(),
            Facet::PullRequests => !row.pull_requests.is_empty(),
        }
    }
}

/// What a person may type to find a row: branch, path, task, pull request.
pub fn search_text(row: &WorkRow) -> String {
    let mut parts = vec![row.title.clone(), row.task_id.clone()];
    parts.extend(row.lease.iter().map(|lease| lease.status.clone()));
    for binding in &row.worktrees {
        let worktree = &binding.worktree;
        parts.extend([worktree.path.clone(), worktree.name.clone()]);
        parts.extend(worktree.branch.clone());
    }
    for pr in &row.pull_requests {
        parts.extend([
            format!("#{}", pr.number),
            pr.title.clone(),
            pr.head_ref.clone(),
        ]);
    }
    parts.retain(|part| !part.is_empty());
    parts.join(" ").to_lowercase()
}

/// The places of the rows that match, in the order of the rows.
pub fn filter(rows: &[WorkRow], facet: Facet, query: &str) -> Vec<usize> {
    let needle = query.trim().to_lowercase();
    let fits = |row: &WorkRow| {
        facet.holds(row) && (needle.is_empty() || search_text(row).contains(&needle))
    };
    (0..rows.len()).filter(|at| fits(&rows[*at])).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activity {
    pub branch: String,
    pub at: i64,
    pub author: String,
}

/// When a branch of the row last moved. `None` when none was measured.
pub fn last_activity(row: &WorkRow, branches: &[BranchInfo]) -> Option<Activity> {
    let names = row
        .worktrees
        .iter()
        .filter_map(|b| b.worktree.branch.as_deref());
    let found = names.filter_map(|name| branches.iter().find(|b| !b.is_remote && b.name == name));
    let mut best: Option<&BranchInfo> = None;
    for branch in found.filter(|b| b.last_commit_timestamp > 0) {
        if best.is_none_or(|had| branch.last_commit_timestamp > had.last_commit_timestamp) {
            best = Some(branch);
        }
    }
    best.map(|branch| Activity {
        branch: branch.name.clone(),
        at: branch.last_commit_timestamp,
        author: branch.last_author.clone(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upstream {
    pub name: String,
    pub ahead: usize,
    pub behind: usize,
    pub gone: bool,
}

/// The folder that is open now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Here {
    /// `None` on a detached HEAD.
    pub branch: Option<String>,
    pub upstream: Option<Upstream>,
    pub behind_base: usize,
    pub compared_to: Option<String>,
    pub staged: usize,
    pub unstaged: usize,
    pub conflicted: usize,
    /// The branch list does not name this branch, so nothing above is known.
    pub unmeasured: bool,
}

impl Here {
    pub fn changed(&self) -> usize {
        self.staged + self.unstaged + self.conflicted
    }
}

pub fn here(current: Option<&str>, branches: &[BranchInfo], statuses: &[FileStatus]) -> Here {
    let info = branches
        .iter()
        .find(|b| !b.is_remote && Some(b.name.as_str()) == current);
    let mut out = Here {
        branch: current.map(Into::into),
        unmeasured: info.is_none(),
        behind_base: info.map_or(0, |info| info.commits_behind_base),
        compared_to: info.and_then(|info| info.compared_to.clone()),
        upstream: info.and_then(|info| {
            let name = info.upstream.clone().filter(|name| !name.is_empty())?;
            Some(Upstream {
                name,
                ahead: info.ahead_count,
                behind: info.behind_count,
                gone: info.is_gone,
            })
        }),
        ..Default::default()
    };
    for status in statuses {
        let group = match (status.is_conflicted, status.is_staged) {
            (true, _) => &mut out.conflicted,
            (_, true) => &mut out.staged,
            _ => &mut out.unstaged,
        };
        *group += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use super::super::projection::tests::{inputs, parked, pr, worktree};
    use super::super::projection::{project, Inputs};
    use super::*;
    use crate::wire::WorktreeInfo;

    fn rows() -> Vec<WorkRow> {
        let dirty = WorktreeInfo {
            dirty_files: Some(4),
            ..worktree("/repo/wt", Some("feat"))
        };
        let unscanned = WorktreeInfo {
            dirty_files: None,
            ..worktree("/repo/u", None)
        };
        let agent = worktree("/repo/.claude/worktrees/x-1", None);
        let cached = crate::wire::PullRequestInfo {
            title: "add Caching".into(),
            ..pr(7, "feat-cache")
        };
        let list = [worktree("/stuck", None), dirty, unscanned, agent];
        let input = Inputs {
            operations: HashMap::from([("/stuck".into(), Some(parked()))]),
            worktrees: list.into_iter().map(Arc::new).collect(),
            pull_requests: vec![Arc::new(cached)],
            ..inputs()
        };
        project(input).rows
    }

    fn found(facet: Facet, query: &str) -> Vec<String> {
        let rows = rows();
        filter(&rows, facet, query)
            .into_iter()
            .map(|at| rows[at].key.clone())
            .collect()
    }

    #[test]
    fn a_tile_selects_the_rows_it_counted() {
        assert_eq!(found(Facet::All, "  ").len(), 5);
        assert_eq!(found(Facet::Blocked, ""), ["/stuck"]);
        assert_eq!(found(Facet::Agents, ""), ["/repo/.claude/worktrees/x-1"]);
        // The one nobody scanned is not called dirty.
        assert_eq!(found(Facet::Dirty, ""), ["/repo/wt"]);
        assert_eq!(found(Facet::PullRequests, ""), [""]);
        assert!(found(Facet::Attention, "").contains(&"/repo/u".into()));
    }

    #[test]
    fn a_query_and_a_tile_work_together() {
        assert_eq!(found(Facet::All, "CACHING"), [""]);
        assert_eq!(found(Facet::All, "#7"), [""]);
        assert_eq!(found(Facet::All, "feat"), ["/repo/wt", ""]);
        assert!(found(Facet::Blocked, "caching").is_empty());
        let keys: Vec<_> = rows().iter().map(|row| row.key.clone()).collect();
        assert_eq!(found(Facet::All, ""), keys);
    }

    fn branch(name: &str, at: i64) -> BranchInfo {
        BranchInfo {
            name: name.into(),
            last_commit_timestamp: at,
            last_author: "ada".into(),
            ..Default::default()
        }
    }

    #[test]
    fn activity_is_the_newest_measured_branch() {
        let mut row = rows().remove(0);
        let on = |name| Arc::new(worktree("/x", Some(name)));
        let binding = row.worktrees[0].clone();
        row.worktrees = ["old", "feat"]
            .map(|name| super::super::projection::Binding {
                worktree: on(name),
                ..binding.clone()
            })
            .to_vec();
        let list = [branch("feat", 1000), branch("old", 10)];
        let want = Activity {
            branch: "feat".into(),
            at: 1000,
            author: "ada".into(),
        };
        assert_eq!(last_activity(&row, &list), Some(want));
        // Not the epoch, and not a remote branch of the same name.
        assert_eq!(last_activity(&row, &[branch("feat", 0)]), None);
        let remote = BranchInfo {
            is_remote: true,
            ..branch("feat", 999)
        };
        assert_eq!(last_activity(&row, &[remote]), None);
    }

    #[test]
    fn here_splits_the_files_and_keeps_what_is_not_known() {
        let status = |staged, conflicted| FileStatus {
            is_staged: staged,
            is_conflicted: conflicted,
            ..Default::default()
        };
        let info = BranchInfo {
            upstream: Some("origin/feat".into()),
            ahead_count: 3,
            behind_count: 1,
            commits_behind_base: 8,
            compared_to: Some("main".into()),
            ..branch("feat", 1)
        };
        let files = [
            status(true, false),
            status(false, false),
            status(true, true),
        ];
        let got = here(Some("feat"), &[info], &files);
        assert_eq!((got.staged, got.unstaged, got.conflicted), (1, 1, 1));
        let up = Upstream {
            name: "origin/feat".into(),
            ahead: 3,
            behind: 1,
            gone: false,
        };
        assert_eq!(
            (got.upstream, got.behind_base, got.unmeasured),
            (Some(up), 8, false)
        );

        let unknown = here(Some("feat"), &[], &[]);
        assert!(unknown.unmeasured && unknown.upstream.is_none());
        let detached = here(None, &[], &files);
        assert_eq!((detached.branch, detached.staged), (None, 1));
    }
}
