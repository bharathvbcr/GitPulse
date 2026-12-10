//! Fail-closed pre-flight spend-breaker and per-repo terminal kickoff rate guards.
//!
//! Used by both `waylode_kickoff_agent` (before worktree creation) and
//! `desktop::serve_kickoff_spawn` (before emitting `AGENT_KICKOFF_EVENT` or
//! preparing a managed run) so runaway kickoff loops fail closed locally.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Default maximum terminal kickoffs admitted per repository within one sliding window.
pub(crate) const TERMINAL_KICKOFF_WINDOW_LIMIT: usize = 10;

/// Default sliding-window duration for per-repository terminal kickoff rate limiting.
pub(crate) const TERMINAL_KICKOFF_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Per-repository sliding-window rate limiter for terminal kickoff spawns.
pub(crate) struct TerminalKickoffRateLimiter {
    limit: usize,
    window: Duration,
    hits: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl TerminalKickoffRateLimiter {
    pub(crate) fn new(limit: usize, window: Duration) -> Self {
        Self {
            limit,
            window,
            hits: Mutex::new(HashMap::new()),
        }
    }

    /// Checks whether a terminal kickoff for `repo_path` is within the sliding-window
    /// rate cap at `now`, recording the launch if admitted or returning a refusal if full.
    pub(crate) fn check_and_record_at(&self, repo_path: &str, now: Instant) -> Result<(), String> {
        let key = canonical_repo_key(repo_path);
        let mut map = self
            .hits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entries = map.entry(key.clone()).or_default();
        while let Some(&oldest) = entries.front() {
            if now.saturating_duration_since(oldest) >= self.window {
                entries.pop_front();
            } else {
                break;
            }
        }
        if entries.len() >= self.limit {
            return Err(format!(
                "terminal_kickoff_rate_limited: repository {key} reached the terminal kickoff rate cap ({}/{} in {}s); wait before spawning another terminal agent",
                entries.len(),
                self.limit,
                self.window.as_secs()
            ));
        }
        entries.push_back(now);
        Ok(())
    }

    pub(crate) fn check_and_record(&self, repo_path: &str) -> Result<(), String> {
        self.check_and_record_at(repo_path, Instant::now())
    }
}

fn shared_terminal_limiter() -> &'static TerminalKickoffRateLimiter {
    static LIMITER: OnceLock<TerminalKickoffRateLimiter> = OnceLock::new();
    LIMITER.get_or_init(|| {
        TerminalKickoffRateLimiter::new(TERMINAL_KICKOFF_WINDOW_LIMIT, TERMINAL_KICKOFF_WINDOW)
    })
}

fn resolve_git_common_dir(worktree_root: &Path) -> Option<std::path::PathBuf> {
    let dot_git = worktree_root.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git.canonicalize().unwrap_or(dot_git));
    }
    if !dot_git.is_file() {
        return None;
    }
    let content = std::fs::read_to_string(&dot_git).ok()?;
    let raw_gitdir = content
        .lines()
        .find_map(|line| line.trim().strip_prefix("gitdir:"))?
        .trim();
    if raw_gitdir.is_empty() {
        return None;
    }
    let gitdir_path = Path::new(raw_gitdir);
    let resolved_gitdir = if gitdir_path.is_absolute() {
        gitdir_path.to_path_buf()
    } else {
        worktree_root.join(gitdir_path)
    };
    let commondir_file = resolved_gitdir.join("commondir");
    if let Ok(common_rel) = std::fs::read_to_string(&commondir_file) {
        let trimmed = common_rel.trim();
        if !trimmed.is_empty() {
            let common_path = Path::new(trimmed);
            let resolved_common = if common_path.is_absolute() {
                common_path.to_path_buf()
            } else {
                resolved_gitdir.join(common_path)
            };
            return Some(resolved_common.canonicalize().unwrap_or(resolved_common));
        }
    }
    Some(resolved_gitdir.canonicalize().unwrap_or(resolved_gitdir))
}

fn canonical_repo_key(repo_path: &str) -> String {
    let trimmed = repo_path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let path = Path::new(trimmed);
    for ancestor in path.ancestors() {
        if ancestor.is_dir() && ancestor.join(".git").exists() {
            if let Some(common_dir) = resolve_git_common_dir(ancestor) {
                return common_dir.to_string_lossy().into_owned();
            }
            return ancestor
                .canonicalize()
                .unwrap_or_else(|_| ancestor.to_path_buf())
                .to_string_lossy()
                .into_owned();
        }
    }
    path.canonicalize()
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// Fail-closed pre-flight check for `waylode_kickoff_agent` with injectable config dir and limiter.
///
/// 1. Refuses both `"terminal"` and `"managed"` spawns when the local spend circuit breaker
///    (`insights::spend::hook_refusal_in_dir`) is tripped.
/// 2. Enforces the per-repo sliding-window rate cap for `"terminal"` spawns.
pub(crate) fn check_kickoff_preflight_in_dir(
    repo_path: &str,
    session_id: &str,
    mode: &str,
    config_dir: Option<&Path>,
    limiter: &TerminalKickoffRateLimiter,
) -> Result<(), String> {
    if let Some(refusal) =
        crate::insights::spend::hook_refusal_in_dir(repo_path, session_id, config_dir)
    {
        return Err(refusal);
    }
    if mode == "terminal" {
        limiter.check_and_record(repo_path)?;
    }
    Ok(())
}

/// Production pre-flight guard called by `waylode_kickoff_agent` before worktree creation.
pub(crate) fn check_kickoff_preflight(
    repo_path: &str,
    session_id: &str,
    mode: &str,
) -> Result<(), String> {
    let config_dir = crate::insights::spend::effective_config_dir();
    check_kickoff_preflight_in_dir(
        repo_path,
        session_id,
        mode,
        config_dir.as_deref(),
        shared_terminal_limiter(),
    )
}

/// Per-repo sliding-window terminal kickoff rate guard for `desktop::serve_kickoff_spawn`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn check_terminal_rate_limit(repo_path: &str) -> Result<(), String> {
    shared_terminal_limiter().check_and_record(repo_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::insights::spend::{save_breaker_config_in_dir, SpendBreakerConfig};
    use crate::ledger::{append, ActorKind, Draft, Outcome};

    fn tripped_repo_and_config() -> (tempfile::TempDir, tempfile::TempDir, String) {
        let cfg = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        crate::test_support::git_in(repo.path(), &["init", "-q"]);
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();

        save_breaker_config_in_dir(
            cfg.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(0.50),
                session_cap_usd: Some(0.50),
                active_waivers: Vec::new(),
            },
        )
        .unwrap();

        append(Draft {
            repo_path: repo_str.clone(),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-kickoff-tripped".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-sonnet-4-6",
                    "usage": {
                        "input": 200_000,
                        "output": 50_000,
                        "cache_read": 0,
                        "cache_creation": 0
                    }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        (repo, cfg, repo_str)
    }

    #[test]
    fn spend_breaker_refuses_both_terminal_and_managed_kickoffs() {
        let (_repo, cfg, repo_str) = tripped_repo_and_config();
        let limiter = TerminalKickoffRateLimiter::new(10, Duration::from_secs(600));

        let term_err = check_kickoff_preflight_in_dir(
            &repo_str,
            "sess-kickoff-tripped",
            "terminal",
            Some(cfg.path()),
            &limiter,
        )
        .expect_err("tripped spend breaker must refuse terminal kickoff");
        assert!(
            term_err.contains("spend_breaker_tripped"),
            "unexpected terminal refusal: {term_err}"
        );

        let managed_err = check_kickoff_preflight_in_dir(
            &repo_str,
            "sess-kickoff-tripped",
            "managed",
            Some(cfg.path()),
            &limiter,
        )
        .expect_err("tripped spend breaker must refuse managed kickoff");
        assert!(
            managed_err.contains("spend_breaker_tripped"),
            "unexpected managed refusal: {managed_err}"
        );
    }

    #[test]
    fn terminal_kickoff_rate_limiter_enforces_per_repo_sliding_window() {
        let repo_a = tempfile::tempdir().unwrap();
        let repo_b = tempfile::tempdir().unwrap();
        crate::test_support::git_in(repo_a.path(), &["init", "-q"]);
        crate::test_support::git_in(repo_b.path(), &["init", "-q"]);
        let a = repo_a.path().to_str().unwrap();
        let b = repo_b.path().to_str().unwrap();

        let limiter = TerminalKickoffRateLimiter::new(2, Duration::from_secs(60));
        let t0 = Instant::now();

        limiter.check_and_record_at(a, t0).unwrap();
        limiter
            .check_and_record_at(a, t0 + Duration::from_secs(10))
            .unwrap();

        let refused = limiter
            .check_and_record_at(a, t0 + Duration::from_secs(20))
            .expect_err("3rd terminal kickoff within window must be refused");
        assert!(
            refused.contains("terminal_kickoff_rate_limited"),
            "unexpected rate refusal: {refused}"
        );

        // Separate repository has its own independent window.
        limiter
            .check_and_record_at(b, t0 + Duration::from_secs(20))
            .expect("other repo must not be affected by repo A rate cap");

        // Once the first hit ages out of the 60s window, repo A is admitted again.
        limiter
            .check_and_record_at(a, t0 + Duration::from_secs(61))
            .expect("repo A must be admitted after sliding window expires");
    }

    #[test]
    fn linked_worktrees_share_same_terminal_rate_limit_bucket() {
        let repo = tempfile::tempdir().unwrap();
        let wt_parent = tempfile::tempdir().unwrap();
        let wt_path = wt_parent.path().join("linked-wt");

        crate::test_support::git_in(repo.path(), &["init", "-q"]);
        crate::test_support::git_in(repo.path(), &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(repo.path(), &["config", "user.name", "Test"]);
        std::fs::write(repo.path().join("README.md"), "hello\n").unwrap();
        crate::test_support::git_in(repo.path(), &["add", "README.md"]);
        crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "init"]);
        crate::test_support::git_in(
            repo.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "wt-branch",
                wt_path.to_str().unwrap(),
            ],
        );

        let main_str = repo.path().to_str().unwrap();
        let wt_str = wt_path.to_str().unwrap();
        assert_eq!(
            canonical_repo_key(main_str),
            canonical_repo_key(wt_str),
            "main repo and linked worktree must resolve to the same rate-limit key"
        );

        let limiter = TerminalKickoffRateLimiter::new(2, Duration::from_secs(60));
        let t0 = Instant::now();
        limiter.check_and_record_at(main_str, t0).unwrap();
        limiter
            .check_and_record_at(wt_str, t0 + Duration::from_secs(5))
            .unwrap();
        let refused = limiter
            .check_and_record_at(wt_str, t0 + Duration::from_secs(10))
            .expect_err("3rd kickoff across main + linked worktree must be refused");
        assert!(refused.contains("terminal_kickoff_rate_limited"));
    }
}
