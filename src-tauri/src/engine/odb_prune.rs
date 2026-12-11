//! Bounded, lock-safe, rate-limited ODB pruning after hidden-ref deletion.
//!
//! When Waylode deletes expired hidden refs (`refs/gitpulse/ops/*`,
//! `refs/gitpulse/turns/*`, `refs/waylode/handoffs/*`,
//! `refs/gitpulse/proposals/*`), their now-unreachable loose blobs stay on disk
//! under `.git/objects` until Git prunes them. This module coordinates a
//! rate-limited, bounded `git prune --expire=<cutoff>` under the repository
//! mutation lock while refusing to run during active [`ObjectQuarantine`]
//! sessions or parked multi-step Git operations (merge/rebase/cherry-pick).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, TryLockError};
use std::time::{Duration, Instant};

use crate::engine::git_cli::{git_with_timeout, resolve_git_common_dir};
use crate::engine::git_writer::repo_mutation_lock;
use crate::engine::object_quarantine::has_active_quarantines;

/// Minimum interval between automatic ODB prune runs for the same repository.
pub const ODB_PRUNE_MIN_INTERVAL: Duration = Duration::from_secs(300);

/// Grace period subtracted from `now_secs` when computing `--expire=<cutoff>`
/// so objects written by concurrent external Git processes are never pruned.
pub const ODB_PRUNE_EXPIRE_GRACE_SECS: u64 = 3600;

/// Wall-clock timeout for a single `git prune` subprocess.
pub const ODB_PRUNE_TIMEOUT: Duration = Duration::from_secs(15);

/// Result of a bounded automatic ODB prune attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OdbPruneOutcome {
    /// `git prune --expire=<cutoff>` ran and succeeded.
    Pruned,
    /// Skipped because this repository was pruned recently.
    SkippedRateLimited,
    /// Skipped because another Git write holds `repo_mutation_lock`.
    SkippedLockBusy,
    /// Skipped because an `ObjectQuarantine` session is currently active.
    SkippedActiveQuarantine,
    /// Skipped because a multi-step Git operation (merge/rebase/etc.) is parked.
    SkippedParkedOp,
    /// `git prune` failed or timed out (logged; never fatal to ref deletion).
    Failed(String),
}

fn last_prune_map() -> &'static Mutex<HashMap<PathBuf, Instant>> {
    static MAP: OnceLock<Mutex<HashMap<PathBuf, Instant>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Best-effort bounded ODB prune that acquires `repo_mutation_lock` with
/// `try_lock()` so it never blocks or races concurrent Git writes.
pub fn maybe_prune_odb(repo: &Path, now_secs: i64) -> OdbPruneOutcome {
    let lock = repo_mutation_lock(repo);
    let _guard = match lock.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => return OdbPruneOutcome::SkippedLockBusy,
    };
    maybe_prune_odb_locked(repo, now_secs)
}

/// Best-effort bounded ODB prune for callers that ALREADY hold
/// `repo_mutation_lock(repo)`.
pub fn maybe_prune_odb_locked(repo: &Path, now_secs: i64) -> OdbPruneOutcome {
    maybe_prune_odb_locked_with_policy(
        repo,
        now_secs,
        ODB_PRUNE_MIN_INTERVAL,
        ODB_PRUNE_EXPIRE_GRACE_SECS,
    )
}

/// Configurable inner entry point used by production defaults and tests.
pub(crate) fn maybe_prune_odb_locked_with_policy(
    repo: &Path,
    now_secs: i64,
    min_interval: Duration,
    grace_secs: u64,
) -> OdbPruneOutcome {
    if has_active_quarantines() {
        return OdbPruneOutcome::SkippedActiveQuarantine;
    }
    if matches!(crate::engine::repo_op::detect(repo), Ok(Some(_))) {
        return OdbPruneOutcome::SkippedParkedOp;
    }

    let key = resolve_git_common_dir(repo)
        .ok()
        .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
        .unwrap_or_else(|| repo.to_path_buf());

    let now_instant = Instant::now();
    {
        let mut map = last_prune_map()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(prev) = map.get(&key) {
            if now_instant.saturating_duration_since(*prev) < min_interval {
                return OdbPruneOutcome::SkippedRateLimited;
            }
        }
        map.insert(key, now_instant);
    }

    let grace_i64 = i64::try_from(grace_secs).unwrap_or(i64::MAX);
    let cutoff = now_secs.saturating_sub(grace_i64).max(0);
    let expire_arg = format!("--expire={cutoff}");

    match git_with_timeout(repo, &["prune", &expire_arg], ODB_PRUNE_TIMEOUT) {
        Ok(_) => OdbPruneOutcome::Pruned,
        Err(err) => {
            log::warn!(
                "bounded ODB prune failed for {}: {}",
                repo.display(),
                err.message()
            );
            OdbPruneOutcome::Failed(err.into_message())
        }
    }
}

/// Clears the rate-limit entry for `repo` (tests only).
#[cfg(test)]
pub(crate) fn reset_rate_limit_for_test(repo: &Path) {
    let key = resolve_git_common_dir(repo)
        .ok()
        .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
        .unwrap_or_else(|| repo.to_path_buf());
    let mut map = last_prune_map()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    map.remove(&key);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit_throttles_back_to_back_prunes_until_reset() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-q", "-b", "main"]);
        crate::test_support::git_in(repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
        crate::test_support::git_in(repo, &["add", "a.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "init"]);

        reset_rate_limit_for_test(repo);
        let first = maybe_prune_odb(repo, 2_000_000_000);
        assert_eq!(first, OdbPruneOutcome::Pruned);

        let second = maybe_prune_odb(repo, 2_000_000_010);
        assert_eq!(second, OdbPruneOutcome::SkippedRateLimited);

        reset_rate_limit_for_test(repo);
        let third = maybe_prune_odb(repo, 2_000_000_020);
        assert_eq!(third, OdbPruneOutcome::Pruned);
    }
}
