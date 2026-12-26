// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Secret scan of the commits already in this repository, asked for from the
//! Health panel's Secrets scan and never run on its own.
//!
//! It is [`super::range::scan_range`] over everything `HEAD`, the local
//! branches and the tags reach, with nothing left out for being on a remote:
//! a credential deleted from the tree is still in the commit that added it.
//! The same bounds apply, and a bound reached is a counted skip, so a history
//! read only in part is never reported as clean. Neither is a shallow clone's,
//! whose older commits are not here to read.
//!
//! **Not covered.** Commits only a remote-tracking branch, a stash or the
//! reflog reaches.

use super::range::{optional, ref_commits, scan_range, PushRange, RangeLimits, RangeScan};
use super::staged::ScanFailure;
use super::SkipReason;
use std::path::Path;

/// Scan the commits `HEAD`, `refs/heads/` and `refs/tags/` reach, newest
/// first, within `limits`.
pub fn scan_history(repo: &Path, limits: RangeLimits) -> Result<RangeScan, ScanFailure> {
    let mut include = Vec::new();
    let mut non_commits = Vec::new();
    let mut tags = Vec::new();
    // A detached HEAD can be on commits no branch has; an unborn one has none.
    include.extend(optional(
        repo,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
    )?);
    ref_commits(
        repo,
        &["refs/heads/", "refs/tags/"],
        &mut include,
        &mut non_commits,
        &mut tags,
    )?;
    let range = PushRange {
        remote: String::new(),
        include,
        exclude: Vec::new(),
        non_commits,
        tags,
    };
    let mut scan = scan_range(repo, &range, limits)?;
    // `rev-list` ends quietly where a shallow clone was cut.
    if optional(repo, &["rev-parse", "--is-shallow-repository"])?.as_deref() == Some("true") {
        scan.tally.skip(
            "commits this shallow clone left out",
            SkipReason::Unreadable,
            None,
        );
    }
    Ok(scan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::leak_scan::tests::github_pat;
    use crate::test_support::{git_in, git_repo, write};
    use std::time::Duration;
    use tempfile::TempDir;

    fn repo() -> TempDir {
        let dir = git_repo();
        for (key, value) in [
            ("user.name", "History Scan Test"),
            ("user.email", "history@example.com"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
        ] {
            git_in(dir.path(), &["config", key, value]);
        }
        dir
    }

    fn commit(dir: &TempDir, file: &str, content: &str) {
        write(dir.path(), file, content);
        git_in(dir.path(), &["add", "--", file]);
        git_in(dir.path(), &["commit", "-q", "-m", "change"]);
    }

    #[test]
    fn a_secret_deleted_from_the_tree_is_found_in_the_commit_that_added_it() {
        let dir = repo();
        commit(&dir, "app.env", &format!("TOKEN={}\n", github_pat()));
        git_in(dir.path(), &["rm", "-q", "app.env"]);
        git_in(dir.path(), &["commit", "-q", "-m", "remove"]);

        let scan = scan_history(dir.path(), RangeLimits::DEFAULT).expect("history scan runs");
        assert_eq!(scan.commits_scanned, 2);
        assert_eq!(scan.tally.hits_total, 1);
        assert!(scan.tally.hits[0].path.ends_with(":app.env"));
        assert_eq!(scan.tally.hits[0].line, 1);
        assert_eq!(scan.tally.skipped_total, 0);
    }

    #[test]
    fn commits_only_a_tag_or_another_branch_reaches_are_read() {
        let dir = repo();
        commit(&dir, "a.txt", "one\n");
        git_in(dir.path(), &["branch", "-M", "main"]);
        git_in(dir.path(), &["checkout", "-q", "-b", "side"]);
        commit(&dir, "side.env", &format!("TOKEN={}\n", github_pat()));
        git_in(dir.path(), &["checkout", "-q", "main"]);
        git_in(dir.path(), &["checkout", "-q", "--detach"]);
        commit(&dir, "tagged.env", &format!("TOKEN={}\n", github_pat()));
        git_in(dir.path(), &["tag", "v1"]);
        git_in(dir.path(), &["checkout", "-q", "main"]);

        let scan = scan_history(dir.path(), RangeLimits::DEFAULT).expect("history scan runs");
        assert_eq!(scan.commits_scanned, 3);
        assert_eq!(scan.tally.hits_total, 2);
    }

    #[test]
    fn a_repository_with_no_commits_has_nothing_to_read() {
        let dir = repo();
        let scan = scan_history(dir.path(), RangeLimits::DEFAULT).expect("history scan runs");
        assert_eq!(scan.commits_scanned, 0);
        assert!(scan.tally.is_clean());
    }

    #[test]
    fn a_shallow_clones_missing_history_is_never_clean() {
        let dir = repo();
        commit(&dir, "app.env", &format!("TOKEN={}\n", github_pat()));
        git_in(dir.path(), &["rm", "-q", "app.env"]);
        commit(&dir, "a.txt", "one\n");
        let holder = TempDir::new().unwrap();
        let url = format!("file://{}", dir.path().display());
        git_in(
            holder.path(),
            &["clone", "-q", "--depth", "1", &url, "shallow"],
        );
        let shallow = holder.path().join("shallow");
        crate::test_support::trust_repo(&shallow);

        let scan = scan_history(&shallow, RangeLimits::DEFAULT).expect("history scan runs");
        assert_eq!(scan.commits_scanned, 1);
        assert_eq!(scan.tally.hits_total, 0);
        assert_eq!(scan.tally.skipped_total, 1);
        assert_eq!(scan.tally.skipped[0].reason, SkipReason::Unreadable);
    }

    #[test]
    fn a_history_past_a_bound_is_never_clean() {
        let dir = repo();
        for content in ["one\n", "two\n", "three\n"] {
            commit(&dir, "a.txt", content);
        }
        let limited = scan_history(
            dir.path(),
            RangeLimits {
                commits: 1,
                ..RangeLimits::DEFAULT
            },
        )
        .expect("history scan runs");
        assert_eq!(limited.commits_scanned, 1);
        assert_eq!(limited.tally.skipped_total, 2);
        assert_eq!(limited.tally.skipped[0].reason, SkipReason::CommitLimit);

        let late = scan_history(
            dir.path(),
            RangeLimits {
                time: Duration::ZERO,
                ..RangeLimits::DEFAULT
            },
        )
        .expect("history scan runs");
        assert_eq!(late.commits_scanned, 0);
        assert_eq!(late.tally.skipped_total, 3);
        assert_eq!(late.tally.skipped[0].reason, SkipReason::TimeLimit);
    }
}
