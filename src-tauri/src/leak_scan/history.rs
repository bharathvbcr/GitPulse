//! Bounded in-process secret scan of local Git commit history.
//!
//! Reuses the batched `git log`, `parse_patch`, `parse_raw`, `pair_sections`,
//! and `scan_blobs` pipeline from [`super::range`], but resolves `HEAD`,
//! `refs/heads/`, and `refs/tags/` without excluding `refs/remotes/<remote>/*`.
//!
//! Every bound (commit count, patch bytes, wall-clock deadline) and every
//! unsupported input (octopus merge, non-commit ref, oversized single commit)
//! is recorded as a typed [`super::SkipReason`] so a bounded scan that left
//! commits unread is always reported as partial, never clean.
//!
//! Missing objects are never fetched from promisor remotes: every git call
//! runs under `without_lazy_fetch`.

use super::range::{optional, ref_commits, scan_range, PushRange, RangeLimits, RangeScan};
use super::staged::ScanFailure;
use super::Tally;
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

/// The bounds one history scan works within.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryLimits {
    /// Commits read, newest first. Any older commits are recorded as a
    /// [`super::SkipReason::CommitLimit`] skip.
    pub commits: usize,
    /// Bytes of `git log -p` output read across the whole scan.
    pub patch_bytes: u64,
    /// Wall-clock deadline for the history walk.
    pub time: Duration,
}

impl HistoryLimits {
    /// Default bounds for an opt-in Health panel history scan.
    pub const DEFAULT: Self = Self {
        commits: RangeLimits::DEFAULT.commits,
        patch_bytes: RangeLimits::DEFAULT.patch_bytes,
        time: RangeLimits::DEFAULT.time,
    };
}

impl From<HistoryLimits> for RangeLimits {
    fn from(limits: HistoryLimits) -> Self {
        Self {
            commits: limits.commits,
            patch_bytes: limits.patch_bytes,
            time: limits.time,
        }
    }
}

/// A completed scan of local commit history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryScan {
    pub tally: Tally,
    /// Commits whose diffs were read.
    pub commits_scanned: u64,
    pub duration_ms: u64,
}

/// Resolve `HEAD`, `refs/heads/`, and `refs/tags/` into a commit range with no
/// remote exclusions.
pub fn resolve_history(repo: &Path) -> Result<PushRange, ScanFailure> {
    let mut include = Vec::new();
    let mut non_commits = Vec::new();

    if let Some(head_commit) =
        optional(repo, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])?
    {
        if !head_commit.is_empty() {
            include.push(head_commit);
        }
    }
    ref_commits(
        repo,
        &["refs/heads/", "refs/tags/"],
        &mut include,
        &mut non_commits,
    )?;

    let mut seen = HashSet::with_capacity(include.len());
    include.retain(|oid| seen.insert(oid.clone()));

    Ok(PushRange {
        remote: String::new(),
        include,
        exclude: Vec::new(),
        non_commits,
    })
}

/// Scan local commit history reachable from `HEAD`, `refs/heads/`, and
/// `refs/tags/`, newest first, within `limits`.
pub fn scan_history(repo: &Path, limits: HistoryLimits) -> Result<HistoryScan, ScanFailure> {
    let range = resolve_history(repo)?;
    let RangeScan {
        tally,
        commits_scanned,
        duration_ms,
    } = scan_range(repo, &range, limits.into())?;
    Ok(HistoryScan {
        tally,
        commits_scanned,
        duration_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::leak_scan::tests::github_pat;
    use crate::leak_scan::SkipReason;
    use crate::test_support::{git_in, git_repo, write};
    use tempfile::TempDir;

    fn repo() -> TempDir {
        let dir = git_repo();
        for (k, v) in [
            ("user.name", "History Scan Test"),
            ("user.email", "history@example.com"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
        ] {
            git_in(dir.path(), &["config", k, v]);
        }
        dir
    }

    fn commit(dir: &Path, file: &str, content: &str, msg: &str) -> String {
        write(dir, file, content);
        git_in(dir, &["add", "--", file]);
        git_in(dir, &["commit", "-q", "-m", msg]);
        let out = crate::engine::git_cli::git(dir, &["rev-parse", "HEAD"]).expect("HEAD");
        String::from_utf8_lossy(&out).trim().to_string()
    }

    #[test]
    fn finds_a_secret_committed_and_later_deleted_without_leaking_its_value() {
        let dir = repo();
        let token = github_pat();
        let leaked_oid = commit(
            dir.path(),
            "config/secrets.txt",
            &format!("TOKEN={token}\n"),
            "add secret",
        );
        // Delete the file in a follow-up commit so the working tree is clean.
        git_in(dir.path(), &["rm", "-q", "config/secrets.txt"]);
        git_in(dir.path(), &["commit", "-q", "-m", "remove secret"]);

        let scan = scan_history(dir.path(), HistoryLimits::DEFAULT).expect("history scan runs");
        assert_eq!(scan.commits_scanned, 2);
        assert_eq!(scan.tally.hits_total, 1, "{:?}", scan.tally);
        let expected_path = format!("{}:config/secrets.txt", &leaked_oid[..12]);
        assert_eq!(scan.tally.hits[0].path, expected_path);
        assert_eq!(scan.tally.hits[0].line, 1);

        let wire = serde_json::to_string(&scan.tally).unwrap();
        assert!(
            !wire.contains(&token) && !wire.contains(&token[..12]),
            "secret leaked: {wire}"
        );
    }

    #[test]
    fn empty_repository_with_unborn_head_scans_clean() {
        let dir = repo();
        let scan = scan_history(dir.path(), HistoryLimits::DEFAULT).expect("history scan runs");
        assert_eq!(scan.commits_scanned, 0);
        assert!(scan.tally.is_clean(), "{:?}", scan.tally);
    }

    #[test]
    fn hitting_commit_limit_records_commit_limit_skip() {
        let dir = repo();
        commit(dir.path(), "a.txt", "one\n", "c1");
        commit(dir.path(), "a.txt", "two\n", "c2");
        commit(dir.path(), "a.txt", "three\n", "c3");

        let scan = scan_history(
            dir.path(),
            HistoryLimits {
                commits: 1,
                ..HistoryLimits::DEFAULT
            },
        )
        .expect("history scan runs");
        assert_eq!(scan.commits_scanned, 1);
        assert_eq!(scan.tally.skipped_total, 2, "{:?}", scan.tally);
        assert_eq!(scan.tally.skipped[0].reason, SkipReason::CommitLimit);
        assert!(!scan.tally.is_clean());
    }

    #[test]
    fn hitting_time_limit_records_time_limit_skip() {
        let dir = repo();
        commit(dir.path(), "a.txt", "one\n", "c1");
        commit(dir.path(), "a.txt", "two\n", "c2");

        let scan = scan_history(
            dir.path(),
            HistoryLimits {
                time: Duration::ZERO,
                ..HistoryLimits::DEFAULT
            },
        )
        .expect("history scan runs");
        assert_eq!(scan.commits_scanned, 0);
        assert_eq!(scan.tally.skipped_total, 2, "{:?}", scan.tally);
        assert_eq!(scan.tally.skipped[0].reason, SkipReason::TimeLimit);
        assert!(!scan.tally.is_clean());
    }
}
