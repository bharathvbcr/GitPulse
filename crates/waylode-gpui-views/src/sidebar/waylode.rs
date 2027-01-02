// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reads the sidebar from a real repository, through `waylode_lib`. Everything
//! here runs Git: call it off the main thread.

use waylode_lib::engine::git_reader::{BranchInfo, FileStatus, GitReader, TagInfo};

use super::model::{Branch, Change, Tag};
use super::{Churn, Read, SidebarState};

impl From<BranchInfo> for Branch {
    fn from(info: BranchInfo) -> Self {
        // As the web list: a remote branch whose remote is unknown is origin's.
        let remote = info
            .is_remote
            .then(|| info.remote_name.unwrap_or_else(|| "origin".to_string()));
        Self {
            name: info.name,
            is_current: info.is_current,
            is_default: info.is_default,
            remote,
            tip: info.tip_commit_id,
            ahead: info.ahead_count,
            behind: info.behind_count,
            upstream_gone: info.is_gone,
            timestamp: info.last_commit_timestamp,
            author: info.last_author,
            summary: info.last_summary,
            churn: None,
        }
    }
}

impl From<TagInfo> for Tag {
    fn from(info: TagInfo) -> Self {
        Self {
            name: info.name,
            commit: info.commit_id,
            message: info.message,
            ahead_of_base: info.compared_to.map(|_| info.commits_ahead_of_base),
        }
    }
}

impl From<FileStatus> for Change {
    fn from(file: FileStatus) -> Self {
        let all = (file.additions, file.deletions);
        Self {
            path: file.path,
            code: file.status_code,
            is_staged: file.is_staged,
            is_conflicted: file.is_conflicted,
            staged: (
                file.staged_additions.unwrap_or(all.0),
                file.staged_deletions.unwrap_or(all.1),
            ),
            unstaged: (
                file.unstaged_additions.unwrap_or(all.0),
                file.unstaged_deletions.unwrap_or(all.1),
            ),
            warning: file.warnings.into_iter().next(),
        }
    }
}

/// The three reads fail apart: a repository whose tags cannot be read still
/// shows its files.
pub fn read_state(path: &str) -> SidebarState {
    let changes = GitReader::get_status(path);
    let branches = GitReader::list_branches(path);
    let tags = GitReader::list_tags(path);
    SidebarState {
        tags_truncated: tags.as_ref().is_ok_and(|list| list.truncated),
        changes: Read::from(changes.map_err(|error| error.message().to_string())),
        branches: Read::from(branches.map_err(|error| error.message().to_string())),
        tags: Read::from(
            tags.map(|list| list.tags)
                .map_err(|error| error.message().to_string()),
        ),
    }
}

/// Lines added and deleted by each branch.
/// `Err` is a failed read, not a repository without changes.
pub fn read_churn(path: &str) -> Result<Churn, String> {
    let report = GitReader::branch_stats(path).map_err(|error| error.message().to_string())?;
    let sizes = report.updates.into_iter();
    let sizes = sizes.map(|branch| (branch.name, (branch.additions, branch.deletions)));
    Ok(Churn {
        sizes: sizes.collect(),
        is_all: !report.capped,
    })
}

impl<A, B: From<A>> From<Result<Vec<A>, String>> for Read<Vec<B>> {
    fn from(read: Result<Vec<A>, String>) -> Self {
        match read {
            Ok(list) => Self::Ready(list.into_iter().map(B::from).collect()),
            Err(error) => Self::Failed(error),
        }
    }
}
