//! Unified local admission controller for unattended desktop spawns
//! (`serve_kickoff_spawn`) and background auto-verification
//! (`workbench::verification_driver`).
//!
//! All checks are 100% local and sign-in-free. Spend circuit-breaker reads
//! execute outside the admission mutex so `Request::AgentDeliver` stays well
//! within its 3.2-second IPC timeout.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Environment variable carrying the caller's kickoff recursion depth.
pub const KICKOFF_DEPTH_ENV: &str = "WAYLODE_KICKOFF_DEPTH";
/// Legacy environment variable alias for [`KICKOFF_DEPTH_ENV`].
pub const LEGACY_KICKOFF_DEPTH_ENV: &str = "GITPULSE_KICKOFF_DEPTH";

/// Default maximum kickoff recursion depth, matching `MAX_ORCHESTRATE_DEPTH`.
pub const DEFAULT_MAX_KICKOFF_DEPTH: u32 =
    crate::terminal::orchestrate::MAX_ORCHESTRATE_DEPTH as u32;
/// Default maximum lifetime kickoff spawns per task.
pub const DEFAULT_MAX_SPAWNS_PER_TASK: usize =
    crate::terminal::orchestrate::MAX_CHILDREN_PER_PARENT;
/// Default sliding window for kickoff spawn rate limiting.
pub const DEFAULT_SPAWN_RATE_WINDOW: Duration = Duration::from_secs(60);
/// Default maximum kickoff spawns admitted within [`DEFAULT_SPAWN_RATE_WINDOW`].
pub const DEFAULT_MAX_SPAWNS_PER_WINDOW: usize = 6;

/// Default maximum automatic verifications per task before parking the card.
pub const DEFAULT_MAX_AUTO_VERIFICATIONS_PER_TASK: usize = 3;
/// Default minimum cooldown between automatic verifications of the same task.
pub const DEFAULT_VERIFICATION_COOLDOWN: Duration = Duration::from_secs(60);
/// Default maximum automatic verifications across the workspace per 24 hours.
pub const DEFAULT_MAX_AUTO_VERIFICATIONS_PER_DAY: usize = 25;
/// Default rolling window for the daily workspace verification cap.
pub const DEFAULT_VERIFICATION_DAY_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);

/// Maximum number of managed run depth entries retained in memory.
const MAX_TRACKED_RUN_DEPTHS: usize = 512;

/// Configuration for [`AdmissionController`].
#[derive(Debug, Clone)]
pub struct AdmissionConfig {
    pub max_kickoff_depth: u32,
    pub max_spawns_per_task: usize,
    pub spawn_rate_window: Duration,
    pub max_spawns_per_window: usize,
    pub max_auto_verifications_per_task: usize,
    pub verification_cooldown: Duration,
    pub max_auto_verifications_per_day: usize,
    pub verification_day_window: Duration,
    /// Optional override for the local spend-breaker config directory.
    /// When `None`, production uses `crate::insights::spend::hook_refusal`.
    pub spend_config_dir: Option<PathBuf>,
}

impl Default for AdmissionConfig {
    fn default() -> Self {
        Self {
            max_kickoff_depth: DEFAULT_MAX_KICKOFF_DEPTH,
            max_spawns_per_task: DEFAULT_MAX_SPAWNS_PER_TASK,
            spawn_rate_window: DEFAULT_SPAWN_RATE_WINDOW,
            max_spawns_per_window: DEFAULT_MAX_SPAWNS_PER_WINDOW,
            max_auto_verifications_per_task: DEFAULT_MAX_AUTO_VERIFICATIONS_PER_TASK,
            verification_cooldown: DEFAULT_VERIFICATION_COOLDOWN,
            max_auto_verifications_per_day: DEFAULT_MAX_AUTO_VERIFICATIONS_PER_DAY,
            verification_day_window: DEFAULT_VERIFICATION_DAY_WINDOW,
            spend_config_dir: None,
        }
    }
}

/// Request metadata checked before admitting an unattended kickoff spawn.
#[derive(Debug, Clone)]
pub struct KickoffAdmissionRequest<'a> {
    pub repo: &'a str,
    pub task_id: Option<&'a str>,
    pub caller_id: Option<&'a str>,
    pub reported_depth: u32,
}

/// Grant returned when a kickoff spawn is admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KickoffAdmissionGrant {
    /// Incremented depth that must be propagated to the spawned child.
    pub child_depth: u32,
}

/// Structured refusal returned when admission is denied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionRefusal {
    pub code: &'static str,
    pub message: String,
}

impl AdmissionRefusal {
    pub fn format_error(&self) -> String {
        if self.message.starts_with(self.code) {
            self.message.clone()
        } else {
            format!("{}: {}", self.code, self.message)
        }
    }
}

impl std::fmt::Display for AdmissionRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.format_error())
    }
}

/// Outcome of checking whether a background auto-verification may start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerificationAdmission {
    /// Admitted; caller may start Manvi verification.
    Admitted,
    /// Deferred until the per-task cooldown elapses; do not write `could_not_run`.
    CooldownDeferred,
    /// Permanently capped or blocked by the spend breaker; write terminal `could_not_run`.
    TerminalRefusal(AdmissionRefusal),
}

#[derive(Default)]
struct AdmissionState {
    recent_spawns: VecDeque<Instant>,
    spawns_per_task: HashMap<String, usize>,
    managed_run_depths: HashMap<String, u32>,
    managed_run_order: VecDeque<String>,
    verifications_per_task: HashMap<String, usize>,
    last_verification_per_task: HashMap<String, Instant>,
    daily_verifications: VecDeque<Instant>,
}

/// Unified desktop admission controller for unattended spawns and auto-verifications.
pub struct AdmissionController {
    config: AdmissionConfig,
    state: Mutex<AdmissionState>,
}

impl Default for AdmissionController {
    fn default() -> Self {
        Self::new()
    }
}

impl AdmissionController {
    pub fn new() -> Self {
        Self::with_config(AdmissionConfig::default())
    }

    pub fn with_config(config: AdmissionConfig) -> Self {
        Self {
            config,
            state: Mutex::new(AdmissionState::default()),
        }
    }

    /// Evaluates the local spend circuit breaker outside the admission mutex.
    fn check_spend_breaker(
        &self,
        repo_or_worktree: &str,
        session_id: &str,
    ) -> Option<AdmissionRefusal> {
        let refusal = match self.config.spend_config_dir.as_deref() {
            Some(dir) => {
                crate::insights::spend::hook_refusal_in_dir(repo_or_worktree, session_id, Some(dir))
            }
            None => crate::insights::spend::hook_refusal(repo_or_worktree, session_id),
        };
        refusal.map(|message| AdmissionRefusal {
            code: "spend_breaker_tripped",
            message,
        })
    }

    /// Admits or refuses an unattended kickoff spawn (`"terminal"` or `"managed"`).
    pub fn admit_kickoff_spawn(
        &self,
        req: &KickoffAdmissionRequest<'_>,
        now: Instant,
    ) -> Result<KickoffAdmissionGrant, AdmissionRefusal> {
        // 1. Local spend circuit breaker (outside mutex to avoid blocking IPC).
        let session_hint = req.caller_id.unwrap_or_default();
        if let Some(refusal) = self.check_spend_breaker(req.repo, session_hint) {
            return Err(refusal);
        }

        // 2. Fast in-memory checks under mutex.
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let recorded_depth = req
            .caller_id
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .and_then(|c| guard.managed_run_depths.get(c).copied())
            .unwrap_or(0);
        let effective_depth = req.reported_depth.max(recorded_depth);
        let child_depth = check_kickoff_depth(effective_depth, self.config.max_kickoff_depth)?;

        // Sliding-window rate limit.
        while let Some(&oldest) = guard.recent_spawns.front() {
            if now.saturating_duration_since(oldest) >= self.config.spawn_rate_window {
                guard.recent_spawns.pop_front();
            } else {
                break;
            }
        }
        if guard.recent_spawns.len() >= self.config.max_spawns_per_window {
            return Err(AdmissionRefusal {
                code: "kickoff_rate_limited",
                message: format!(
                    "kickoff spawn rate limit reached ({} spawns within {}s); wait before delegating another session",
                    self.config.max_spawns_per_window,
                    self.config.spawn_rate_window.as_secs()
                ),
            });
        }

        // Per-task lifetime spawn cap.
        let task_key = kickoff_task_key(req.repo, req.task_id);
        let current_task_spawns = guard.spawns_per_task.get(&task_key).copied().unwrap_or(0);
        if current_task_spawns >= self.config.max_spawns_per_task {
            return Err(AdmissionRefusal {
                code: "kickoff_task_cap_reached",
                message: format!(
                    "per-task kickoff spawn cap reached ({}/{}) for task {}",
                    current_task_spawns,
                    self.config.max_spawns_per_task,
                    req.task_id.unwrap_or(req.repo)
                ),
            });
        }

        guard.recent_spawns.push_back(now);
        guard
            .spawns_per_task
            .insert(task_key, current_task_spawns + 1);

        Ok(KickoffAdmissionGrant { child_depth })
    }

    /// Records the kickoff depth of a managed run so child MCP calls carrying
    /// its `run_id` cannot reset their depth to 0.
    pub fn register_managed_run_depth(&self, run_id: &str, depth: u32) {
        let key = run_id.trim();
        if key.is_empty() {
            return;
        }
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !guard.managed_run_depths.contains_key(key) {
            if guard.managed_run_order.len() >= MAX_TRACKED_RUN_DEPTHS {
                if let Some(evicted) = guard.managed_run_order.pop_front() {
                    guard.managed_run_depths.remove(&evicted);
                }
            }
            guard.managed_run_order.push_back(key.to_string());
        }
        guard.managed_run_depths.insert(key.to_string(), depth);
    }

    /// Rolls back an admitted kickoff spawn when downstream launch preparation fails.
    pub fn rollback_kickoff_spawn(&self, repo: &str, task_id: Option<&str>) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.recent_spawns.pop_back();
        let task_key = kickoff_task_key(repo, task_id);
        if let Some(count) = guard.spawns_per_task.get_mut(&task_key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                guard.spawns_per_task.remove(&task_key);
            }
        }
    }

    /// Admits, defers (cooldown), or terminally refuses a background auto-verification.
    pub fn admit_auto_verification(
        &self,
        task_id: &str,
        worktree: &str,
        now: Instant,
    ) -> VerificationAdmission {
        // 1. Local spend circuit breaker (outside mutex).
        if let Some(refusal) = self.check_spend_breaker(worktree, "") {
            return VerificationAdmission::TerminalRefusal(refusal);
        }

        // 2. Fast in-memory checks under mutex.
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let task_count = guard
            .verifications_per_task
            .get(task_id)
            .copied()
            .unwrap_or(0);
        if task_count >= self.config.max_auto_verifications_per_task {
            return VerificationAdmission::TerminalRefusal(AdmissionRefusal {
                code: "verification_task_cap_reached",
                message: format!(
                    "auto-verification budget reached for task {task_id} ({task_count}/{}); click Verify on the card to run a manual check",
                    self.config.max_auto_verifications_per_task
                ),
            });
        }

        // Prune rolling daily window.
        while let Some(&oldest) = guard.daily_verifications.front() {
            if now.saturating_duration_since(oldest) >= self.config.verification_day_window {
                guard.daily_verifications.pop_front();
            } else {
                break;
            }
        }
        if guard.daily_verifications.len() >= self.config.max_auto_verifications_per_day {
            return VerificationAdmission::TerminalRefusal(AdmissionRefusal {
                code: "verification_daily_cap_reached",
                message: format!(
                    "daily workspace auto-verification cap reached ({}/{}); click Verify on the card to run a manual check",
                    guard.daily_verifications.len(),
                    self.config.max_auto_verifications_per_day
                ),
            });
        }

        // Per-task cooldown check (non-terminal: wait for cooldown to elapse).
        if let Some(&last) = guard.last_verification_per_task.get(task_id) {
            if now.saturating_duration_since(last) < self.config.verification_cooldown {
                return VerificationAdmission::CooldownDeferred;
            }
        }

        guard
            .verifications_per_task
            .insert(task_id.to_string(), task_count + 1);
        guard
            .last_verification_per_task
            .insert(task_id.to_string(), now);
        guard.daily_verifications.push_back(now);

        VerificationAdmission::Admitted
    }

    /// Rolls back an admitted auto-verification when git was deferred under load
    /// and Manvi was never actually asked to verify.
    pub fn rollback_auto_verification(&self, task_id: &str) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.daily_verifications.pop_back();
        if let Some(count) = guard.verifications_per_task.get_mut(task_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                guard.verifications_per_task.remove(task_id);
                guard.last_verification_per_task.remove(task_id);
            }
        }
    }
}

/// Parses a kickoff depth environment variable value.
/// Missing or empty values default to `0`; unparseable values fail closed (`u32::MAX`).
pub fn parse_kickoff_depth(raw: Option<&str>) -> u32 {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0;
    };
    trimmed.parse::<u32>().unwrap_or(u32::MAX)
}

/// Reads the caller's kickoff depth from `WAYLODE_KICKOFF_DEPTH` (or legacy `GITPULSE_KICKOFF_DEPTH`).
pub fn read_kickoff_depth_from_env() -> u32 {
    let raw = crate::env_compat::var_compat(KICKOFF_DEPTH_ENV, LEGACY_KICKOFF_DEPTH_ENV);
    parse_kickoff_depth(raw.as_deref())
}

/// Validates that spawning from `caller_depth` stays within `max_depth` and
/// returns the incremented child depth.
pub fn check_kickoff_depth(caller_depth: u32, max_depth: u32) -> Result<u32, AdmissionRefusal> {
    let child_depth = caller_depth.saturating_add(1);
    if child_depth > max_depth {
        return Err(AdmissionRefusal {
            code: "kickoff_depth_exceeded",
            message: format!(
                "kickoff recursion depth {child_depth} exceeds maximum allowed depth {max_depth}"
            ),
        });
    }
    Ok(child_depth)
}

fn kickoff_task_key(repo: &str, task_id: Option<&str>) -> String {
    let tid = task_id.map(str::trim).filter(|s| !s.is_empty());
    let repo_key = Path::new(repo)
        .canonicalize()
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned))
        .unwrap_or_else(|| repo.trim().to_string());
    match tid {
        Some(t) => format!("{repo_key}::{t}"),
        None => repo_key,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::insights::spend::{save_breaker_config_in_dir, SpendBreakerConfig};
    use crate::ledger::{append, ActorKind, Draft, Outcome};

    #[test]
    fn kickoff_depth_succeeds_at_1_and_2_and_refuses_at_3() {
        let ctrl = AdmissionController::new();
        let now = Instant::now();

        let d1 = ctrl
            .admit_kickoff_spawn(
                &KickoffAdmissionRequest {
                    repo: "/tmp/repo",
                    task_id: Some("task-1"),
                    caller_id: Some("root"),
                    reported_depth: 0,
                },
                now,
            )
            .expect("depth 0 -> 1 must succeed");
        assert_eq!(d1.child_depth, 1);

        let d2 = ctrl
            .admit_kickoff_spawn(
                &KickoffAdmissionRequest {
                    repo: "/tmp/repo",
                    task_id: Some("task-2"),
                    caller_id: Some("child-1"),
                    reported_depth: d1.child_depth,
                },
                now,
            )
            .expect("depth 1 -> 2 must succeed");
        assert_eq!(d2.child_depth, 2);

        let err = ctrl
            .admit_kickoff_spawn(
                &KickoffAdmissionRequest {
                    repo: "/tmp/repo",
                    task_id: Some("task-3"),
                    caller_id: Some("child-2"),
                    reported_depth: d2.child_depth,
                },
                now,
            )
            .expect_err("depth 2 -> 3 must be refused");
        assert_eq!(err.code, "kickoff_depth_exceeded");
    }

    #[test]
    fn managed_run_depth_cannot_be_reset_by_child_reporting_zero() {
        let ctrl = AdmissionController::new();
        let now = Instant::now();
        ctrl.register_managed_run_depth("run_depth2", 2);

        let err = ctrl
            .admit_kickoff_spawn(
                &KickoffAdmissionRequest {
                    repo: "/tmp/repo",
                    task_id: Some("task-x"),
                    caller_id: Some("run_depth2"),
                    reported_depth: 0,
                },
                now,
            )
            .expect_err("managed child at depth 2 must not reset depth to 0");
        assert_eq!(err.code, "kickoff_depth_exceeded");
    }

    #[test]
    fn kickoff_rate_limit_and_per_task_cap_refuse_excess_spawns() {
        let ctrl = AdmissionController::with_config(AdmissionConfig {
            max_spawns_per_window: 2,
            spawn_rate_window: Duration::from_secs(30),
            max_spawns_per_task: 3,
            ..Default::default()
        });
        let t0 = Instant::now();

        for i in 0..2 {
            ctrl.admit_kickoff_spawn(
                &KickoffAdmissionRequest {
                    repo: "/tmp/repo",
                    task_id: Some("task-1"),
                    caller_id: None,
                    reported_depth: 0,
                },
                t0 + Duration::from_secs(i),
            )
            .unwrap();
        }
        // 3rd spawn inside the 30s window hits rate limit.
        let rate_err = ctrl
            .admit_kickoff_spawn(
                &KickoffAdmissionRequest {
                    repo: "/tmp/repo",
                    task_id: Some("task-1"),
                    caller_id: None,
                    reported_depth: 0,
                },
                t0 + Duration::from_secs(10),
            )
            .unwrap_err();
        assert_eq!(rate_err.code, "kickoff_rate_limited");

        // After the window passes, 3rd spawn for task-1 succeeds, 4th hits per-task cap.
        ctrl.admit_kickoff_spawn(
            &KickoffAdmissionRequest {
                repo: "/tmp/repo",
                task_id: Some("task-1"),
                caller_id: None,
                reported_depth: 0,
            },
            t0 + Duration::from_secs(35),
        )
        .unwrap();

        let cap_err = ctrl
            .admit_kickoff_spawn(
                &KickoffAdmissionRequest {
                    repo: "/tmp/repo",
                    task_id: Some("task-1"),
                    caller_id: None,
                    reported_depth: 0,
                },
                t0 + Duration::from_secs(36),
            )
            .unwrap_err();
        assert_eq!(cap_err.code, "kickoff_task_cap_reached");
    }

    #[test]
    fn parse_kickoff_depth_handles_missing_valid_and_malformed_values() {
        assert_eq!(parse_kickoff_depth(None), 0);
        assert_eq!(parse_kickoff_depth(Some("")), 0);
        assert_eq!(parse_kickoff_depth(Some("  ")), 0);
        assert_eq!(parse_kickoff_depth(Some("1")), 1);
        assert_eq!(parse_kickoff_depth(Some("2")), 2);
        assert_eq!(parse_kickoff_depth(Some("-1")), u32::MAX);
        assert_eq!(parse_kickoff_depth(Some("nan")), u32::MAX);
    }

    #[test]
    fn auto_verification_enforces_cooldown_per_task_cap_and_daily_cap() {
        let ctrl = AdmissionController::with_config(AdmissionConfig {
            max_auto_verifications_per_task: 2,
            verification_cooldown: Duration::from_secs(60),
            max_auto_verifications_per_day: 3,
            verification_day_window: Duration::from_secs(3600),
            ..Default::default()
        });
        let t0 = Instant::now();

        assert_eq!(
            ctrl.admit_auto_verification("t1", "/tmp/wt", t0),
            VerificationAdmission::Admitted
        );
        // Immediate retry is deferred by cooldown (not terminal).
        assert_eq!(
            ctrl.admit_auto_verification("t1", "/tmp/wt", t0 + Duration::from_secs(10)),
            VerificationAdmission::CooldownDeferred
        );
        // After cooldown elapses, 2nd run is admitted.
        assert_eq!(
            ctrl.admit_auto_verification("t1", "/tmp/wt", t0 + Duration::from_secs(61)),
            VerificationAdmission::Admitted
        );
        // 3rd run on t1 hits per-task cap (terminal).
        match ctrl.admit_auto_verification("t1", "/tmp/wt", t0 + Duration::from_secs(125)) {
            VerificationAdmission::TerminalRefusal(r) => {
                assert_eq!(r.code, "verification_task_cap_reached");
            }
            other => panic!("expected verification_task_cap_reached, got {other:?}"),
        }

        // Another task uses the 3rd daily slot.
        assert_eq!(
            ctrl.admit_auto_verification("t2", "/tmp/wt", t0 + Duration::from_secs(130)),
            VerificationAdmission::Admitted
        );
        // A 4th verification within the daily window hits daily cap.
        match ctrl.admit_auto_verification("t3", "/tmp/wt", t0 + Duration::from_secs(131)) {
            VerificationAdmission::TerminalRefusal(r) => {
                assert_eq!(r.code, "verification_daily_cap_reached");
            }
            other => panic!("expected verification_daily_cap_reached, got {other:?}"),
        }
    }

    #[test]
    fn tripped_spend_breaker_refuses_both_kickoff_and_auto_verification() {
        let repo = tempfile::tempdir().unwrap();
        crate::test_support::git_in(repo.path(), &["init", "-q"]);
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let cfg_dir = tempfile::tempdir().unwrap();

        // Write a high-token ledger event for today and set a tiny daily cap ($0.01).
        append(Draft {
            repo_path: repo_str.clone(),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-spend-test".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-sonnet-4-6",
                    "usage": {
                        "input": 200_000.0,
                        "output": 50_000.0,
                        "cache_read": 0,
                        "cache_creation": 0
                    }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        save_breaker_config_in_dir(
            cfg_dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(0.01),
                session_cap_usd: None,
            },
        )
        .unwrap();

        let ctrl = AdmissionController::with_config(AdmissionConfig {
            spend_config_dir: Some(cfg_dir.path().to_path_buf()),
            ..Default::default()
        });
        let now = Instant::now();

        let kickoff_err = ctrl
            .admit_kickoff_spawn(
                &KickoffAdmissionRequest {
                    repo: &repo_str,
                    task_id: Some("task-spend"),
                    caller_id: Some("sess-spend-test"),
                    reported_depth: 0,
                },
                now,
            )
            .expect_err("tripped spend breaker must refuse kickoff");
        assert_eq!(kickoff_err.code, "spend_breaker_tripped");
        assert!(kickoff_err.format_error().contains("spend_breaker_tripped"));

        match ctrl.admit_auto_verification("task-spend", &repo_str, now) {
            VerificationAdmission::TerminalRefusal(refusal) => {
                assert_eq!(refusal.code, "spend_breaker_tripped");
                assert!(refusal.format_error().contains("spend_breaker_tripped"));
            }
            other => panic!("expected spend_breaker_tripped refusal, got {other:?}"),
        }
    }
}
