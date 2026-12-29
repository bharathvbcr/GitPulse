// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Branches other clones pushed, as this clone last fetched them.
//!
//! An agent on another host has no worktree here, so no listing of checkouts
//! shows it; what it pushed is in `refs/remotes`. Those commits are compared as
//! read-only lanes by [`super::merge_conflicts`] and listed by
//! `waylode_insights`. They are never fetched here, so every answer carries the
//! age of the last fetch: a branch pushed since then is not in it.
//!
//! They are committed work, not uncommitted files, so
//! `waylode_collision_risk` does not read them.

use crate::engine::git_cli::{git_text, resolve_git_common_dir};
use crate::engine::git_reader::{configured_remote_names, default_base, is_remote_head};
use crate::engine::git_writer::is_full_oid;
use crate::engine::gix_refs::{for_each_ref_oids, GixRead};
use crate::engine::worktree::{self, WorktreeInfo};
use crate::github::orchestrate::LEGACY_PR_REF_PREFIX;
use crate::ipc_error::CommandError;
use serde::Serialize;
use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::time::UNIX_EPOCH;

/// Most remote branches one answer carries, newest first.
pub(crate) const MAX_REMOTE_BRANCHES: usize = 32;

/// A branch nobody has pushed to for this long is not work in flight. It is
/// counted in `left_out_old`, never dropped in silence.
const MAX_TIP_AGE_MS: u64 = 30 * 24 * 60 * 60 * 1000;

/// Linked worktrees whose own `FETCH_HEAD` is looked at.
const MAX_FETCH_HEADS: usize = 1024;

/// One branch as last fetched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteBranch {
    /// The full ref name, `refs/remotes/<remote>/<branch>`.
    pub ref_name: String,
    pub head: String,
    /// Age of its newest commit by committer date, which the pushing host set.
    pub tip_age_ms: u64,
}

impl RemoteBranch {
    /// This branch as a lane of the merge read: a HEAD with no checkout.
    pub(crate) fn as_lane(&self) -> WorktreeInfo {
        let short = self.ref_name.strip_prefix("refs/remotes/");
        WorktreeInfo {
            path: self.ref_name.clone(),
            name: short.unwrap_or(&self.ref_name).to_string(),
            head: self.head.clone(),
            branch: Some(self.ref_name.clone()),
            is_bare: false,
            is_detached: false,
            is_main: false,
            is_locked: false,
            lock_reason: None,
            is_prunable: false,
            prunable_reason: None,
            dirty_files: None,
            diff_stat: None,
            main_divergence: None,
            active_routes: Vec::new(),
            scan_note: None,
            status_read: worktree::StatusRead::NotRead,
        }
    }
}

/// What of a checkout, or of a pull request compared as one, decides whether a
/// remote branch adds anything beside it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Lane<'a> {
    pub head: &'a str,
    pub branch: Option<&'a str>,
}

impl<'a> From<&'a WorktreeInfo> for Lane<'a> {
    fn from(info: &'a WorktreeInfo) -> Self {
        Self {
            head: &info.head,
            branch: info.branch.as_deref(),
        }
    }
}

impl<'a> From<&'a super::WorktreeSummary> for Lane<'a> {
    fn from(row: &'a super::WorktreeSummary) -> Self {
        Self {
            head: row.head.as_deref().unwrap_or_default(),
            branch: row.branch.as_deref(),
        }
    }
}

/// The unmerged remote-tracking branches no lane here already stands for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteBranches {
    /// False when the refs could not be read: an empty `items` is then "we
    /// could not look", not "nobody pushed".
    pub ok: bool,
    pub error: String,
    /// Unmerged branches found, whether listed or left out.
    pub total: u32,
    /// Of `total`, those whose newest commit is over thirty days old.
    pub left_out_old: u32,
    /// Of `total`, those recent enough that did not fit.
    pub left_out_cap: u32,
    /// Milliseconds since anything was last fetched into this clone; `None`
    /// when no fetch is on record (a fresh clone records none) or its time
    /// could not be read. A branch pushed after it is not here.
    pub last_fetch_age_ms: Option<u64>,
    pub items: Vec<RemoteBranch>,
}

impl RemoteBranches {
    pub(crate) fn failed(error: String) -> Self {
        Self {
            ok: false,
            error,
            total: 0,
            left_out_old: 0,
            left_out_cap: 0,
            last_fetch_age_ms: None,
            items: Vec::new(),
        }
    }
}

/// The remote branches worth comparing beside `lanes`, at most `room` of them
/// and never more than [`MAX_REMOTE_BRANCHES`].
///
/// Left out without being counted, because another lane already stands for
/// them: the default branch and whatever it contains, the upstream of a branch
/// checked out in `lanes`, a commit some lane is on or has in its history, a
/// fetched pull request ref, and a remote's own `HEAD` pointer.
pub(crate) fn remote_branches(repo: &Path, lanes: &[Lane<'_>], room: usize) -> RemoteBranches {
    match read(repo, lanes, room.min(MAX_REMOTE_BRANCHES)) {
        Ok(found) => found,
        Err(error) => RemoteBranches::failed(error.into_message()),
    }
}

fn read(repo: &Path, lanes: &[Lane<'_>], room: usize) -> Result<RemoteBranches, CommandError> {
    let now = super::claims::now_ms();
    let mut found = RemoteBranches {
        ok: true,
        last_fetch_age_ms: last_fetch_ms(repo).map(|at| now.saturating_sub(at)),
        ..RemoteBranches::failed(String::new())
    };
    // A clone with no remote is answered in this process, without the git
    // children below.
    if let GixRead::Value(refs) = for_each_ref_oids(repo, &["refs/remotes/"])? {
        if refs.is_empty() {
            return Ok(found);
        }
    }
    let default = default_base(repo).checked()?;
    let default_ref = default
        .base
        .as_ref()
        .map(|(name, _)| format!("refs/remotes/{}/{name}", default.remote));

    let base = default.base.as_ref().map(|(_, oid)| oid.as_str());
    let heads = lanes
        .iter()
        .map(|lane| lane.head)
        .filter(|oid| is_full_oid(oid));
    let contained: BTreeSet<&str> = heads
        .chain(base)
        .chain(default.remote_head.as_deref())
        .collect();
    let raw = unmerged(repo, &contained)
        // A head or a remote HEAD that no longer resolves must not hide every
        // branch another clone pushed.
        .or_else(|_| unmerged(repo, &base.into_iter().collect()))?;

    let upstreams = upstreams_of(repo, lanes)?;
    let remotes = configured_remote_names(repo);
    for line in raw.lines() {
        let mut fields = line.split('\0');
        let (Some(name), Some(oid), Some(date), Some(symref)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if !symref.is_empty()
            || is_remote_head(&remotes, name)
            || name.starts_with(LEGACY_PR_REF_PREFIX)
            || Some(name) == default_ref.as_deref()
            || upstreams.contains(name)
        {
            continue;
        }
        found.total += 1;
        let committed_ms = date.parse::<u64>().unwrap_or(0).saturating_mul(1000);
        let tip_age_ms = now.saturating_sub(committed_ms);
        if tip_age_ms > MAX_TIP_AGE_MS {
            found.left_out_old += 1;
        } else if found.items.len() >= room {
            found.left_out_cap += 1;
        } else {
            found.items.push(RemoteBranch {
                ref_name: name.to_string(),
                head: oid.to_string(),
                tip_age_ms,
            });
        }
    }
    Ok(found)
}

/// The remote-tracking refs no commit of `contained` has in its history,
/// newest first, one `refname NUL oid NUL date NUL symref` line each.
fn unmerged(repo: &Path, contained: &BTreeSet<&str>) -> Result<String, CommandError> {
    let not_merged: Vec<String> = contained
        .iter()
        .map(|tip| format!("--no-merged={tip}"))
        .collect();
    let mut args = vec![
        "for-each-ref",
        "--sort=-committerdate",
        "--format=%(refname)%00%(objectname)%00%(committerdate:unix)%00%(symref)",
    ];
    args.extend(not_merged.iter().map(String::as_str));
    args.push("refs/remotes/");
    git_text(repo, &args)
}

/// The full upstream refs of the branches checked out in `lanes`.
fn upstreams_of(repo: &Path, lanes: &[Lane<'_>]) -> Result<HashSet<String>, CommandError> {
    let checked_out: HashSet<&str> = lanes.iter().filter_map(|lane| lane.branch).collect();
    let raw = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname:lstrip=2)%00%(upstream)",
            "refs/heads/",
        ],
    )?;
    Ok(raw
        .lines()
        .filter_map(|line| line.split_once('\0'))
        .filter(|(branch, upstream)| checked_out.contains(branch) && !upstream.is_empty())
        .map(|(_, upstream)| upstream.to_string())
        .collect())
}

/// When anything was last fetched into this clone, in milliseconds since the
/// epoch. Each linked worktree writes a `FETCH_HEAD` of its own while the refs
/// it updates are shared, so the newest of them all is the answer.
fn last_fetch_ms(repo: &Path) -> Option<u64> {
    let common = resolve_git_common_dir(repo).ok()?;
    let linked = std::fs::read_dir(common.join("worktrees"))
        .into_iter()
        .flatten()
        .take(MAX_FETCH_HEADS)
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("FETCH_HEAD"));
    std::iter::once(common.join("FETCH_HEAD"))
        .chain(linked)
        .filter_map(|path| std::fs::metadata(path).ok()?.modified().ok())
        .filter_map(|at| at.duration_since(UNIX_EPOCH).ok())
        .filter_map(|since| u64::try_from(since.as_millis()).ok())
        .max()
}

#[cfg(test)]
#[path = "remote_lanes_tests.rs"]
mod tests;
