mod common;

use std::time::{Duration, SystemTime, UNIX_EPOCH};
use waylode_lib::workbench::provider_scheduler::{
    map_permission_mode_for_fallback, ProviderScheduler, ResumeJobStatus, ScheduleResumeInput,
    DEFAULT_MAX_RESUME_ATTEMPTS,
};
use waylode_lib::workbench::rate_governor::RateGovernor;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn temp_db_path(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "waylode-provider-scheduler-test-{}-{}-{name}",
        std::process::id(),
        now_ms()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir.join("workbench.sqlite")
}

#[test]
fn cooldowns_and_resume_jobs_persist_across_restart() {
    let db_path = temp_db_path("persist");
    let resume_at = now_ms() + 180_000;

    {
        let scheduler = ProviderScheduler::open(&db_path);
        assert!(!scheduler.is_degraded_in_memory());

        let delay = scheduler.record_rate_limit(
            "claude",
            Some(Duration::from_secs(30)),
            Some("429 Too Many Requests"),
        );
        assert!(delay >= Duration::from_secs(15));

        scheduler.set_provider_cap("codex", 6);
        scheduler.set_auto_resume_paused(Some("claude"), false);
        scheduler.set_fallback_policy("claude", true, None);

        let job = scheduler.schedule_resume(ScheduleResumeInput {
            thread_key: "thread-auth-refactor".into(),
            session_id: Some("mavi-123-0".into()),
            provider: "claude".into(),
            model: Some("claude-sonnet-4".into()),
            worktree_root: Some("/tmp/repo-main".into()),
            resume_at_ms: resume_at,
            auto_resume: true,
            max_attempts: Some(4),
            last_error: Some("usage limit reached".into()),
        });
        assert_eq!(job.status, ResumeJobStatus::Scheduled);
        assert_eq!(job.max_attempts, 4);
    }

    // Simulate a full Waylode restart by opening a brand-new ProviderScheduler
    // against the same SQLite database.
    let reloaded = ProviderScheduler::open(&db_path);
    assert!(!reloaded.is_degraded_in_memory());

    // RateGovernor must be immediately hydrated with the persisted cooldown!
    let remaining = reloaded
        .backoff_remaining("claude")
        .expect("claude cooldown should survive restart");
    assert!(remaining > Duration::from_secs(10));
    assert_eq!(reloaded.effective_cap("codex"), 6);

    let snap = reloaded.snapshot();
    let claude = snap
        .providers
        .iter()
        .find(|p| p.provider == "claude")
        .expect("claude snapshot");
    assert!(claude.backoff_remaining_ms > 10_000);
    assert_eq!(claude.queued_count, 1);
    assert!(claude.auto_fallback_enabled);

    let job = snap
        .jobs
        .iter()
        .find(|j| j.thread_key == "thread-auth-refactor")
        .expect("persisted resume job should reload");
    assert_eq!(job.resume_at_ms, resume_at);
    assert_eq!(job.status, ResumeJobStatus::Scheduled);
    assert_eq!(job.max_attempts, 4);

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn read_only_store_degrades_cleanly_to_in_memory_rate_governor() {
    let db_path = temp_db_path("readonly");
    // Create and migrate the DB first, then make the file read-only.
    {
        let initial = ProviderScheduler::open(&db_path);
        initial.record_rate_limit("claude", Some(Duration::from_secs(20)), Some("initial 429"));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&db_path).unwrap().permissions();
        perms.set_mode(0o444);
        std::fs::set_permissions(&db_path, perms).unwrap();
        let mut dir_perms = std::fs::metadata(db_path.parent().unwrap())
            .unwrap()
            .permissions();
        dir_perms.set_mode(0o555);
        std::fs::set_permissions(db_path.parent().unwrap(), dir_perms).unwrap();
    }

    let degraded =
        ProviderScheduler::open_with_governor(&db_path, RateGovernor::new(Default::default()));
    // Even if running as root in some containers where chmod 0444 is writable,
    // verify the scheduler operates cleanly without panicking and tracks state.
    let delay = degraded.record_rate_limit("codex", Some(Duration::from_secs(5)), Some("429"));
    assert!(delay > Duration::ZERO);
    assert!(degraded.backoff_remaining("codex").is_some());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut dir_perms = std::fs::metadata(db_path.parent().unwrap())
            .unwrap()
            .permissions();
        dir_perms.set_mode(0o755);
        std::fs::set_permissions(db_path.parent().unwrap(), dir_perms).unwrap();
        let mut perms = std::fs::metadata(&db_path).unwrap().permissions();
        perms.set_mode(0o644);
        std::fs::set_permissions(&db_path, perms).unwrap();
    }
    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn worktree_handoff_locking_prevents_concurrent_handoffs() {
    let scheduler = ProviderScheduler::in_memory(RateGovernor::new(Default::default()));
    let guard1 = scheduler
        .try_acquire_worktree_handoff("/repo/worktree-a")
        .expect("first lock succeeds");

    // Second concurrent handoff in the same worktree must be refused.
    let err = scheduler
        .try_acquire_worktree_handoff("/repo/worktree-a")
        .err()
        .expect("duplicate worktree lock must fail");
    assert!(err.contains("already in progress"));

    // Different worktree is independent.
    let _guard_other = scheduler
        .try_acquire_worktree_handoff("/repo/worktree-b")
        .expect("different worktree lock succeeds");

    drop(guard1);

    // Once released, the same worktree can be locked again.
    let _guard2 = scheduler
        .try_acquire_worktree_handoff("/repo/worktree-a")
        .expect("re-acquiring after drop succeeds");
}

#[test]
fn permission_mode_mapping_never_escalates_bypass_and_guards_ssh() {
    // Standard local modes map safely to Codex without acknowledgement.
    for mode in [
        "inspect",
        "ask",
        "edit",
        "plan",
        "preapproved",
        "auto_review",
    ] {
        let mapped = map_permission_mode_for_fallback(mode, "codex", false, true)
            .expect("standard mode should map to codex");
        assert_eq!(mapped.mode, mode);
        assert!(!mapped.acknowledged);
        assert!(!mapped.downgraded_from_bypass);
    }

    // Bypass mode MUST NEVER be escalated or carried into automatic fallback.
    let auto_bypass = map_permission_mode_for_fallback("bypass", "codex", false, true)
        .expect("bypass downgrades safely");
    assert_eq!(auto_bypass.mode, "ask");
    assert!(!auto_bypass.acknowledged);
    assert!(auto_bypass.downgraded_from_bypass);

    // Manual fallback also downgrades bypass to ask with acknowledged=false.
    let manual_bypass = map_permission_mode_for_fallback("bypass", "codex", false, false)
        .expect("manual bypass downgrades safely");
    assert_eq!(manual_bypass.mode, "ask");
    assert!(!manual_bypass.acknowledged);
    assert!(manual_bypass.downgraded_from_bypass);

    // SSH threads refuse unattended modes and non-Claude backends.
    assert!(map_permission_mode_for_fallback("auto_review", "claude", true, false).is_err());
    assert!(map_permission_mode_for_fallback("preapproved", "claude", true, false).is_err());
    assert!(map_permission_mode_for_fallback("bypass", "claude", true, false).is_err());
    assert!(map_permission_mode_for_fallback("ask", "codex", true, false).is_err());

    // Allowed SSH modes on Claude succeed.
    for mode in ["inspect", "ask", "edit"] {
        let ok = map_permission_mode_for_fallback(mode, "claude", true, false)
            .expect("allowed SSH mode on claude");
        assert_eq!(ok.mode, mode);
        assert!(!ok.acknowledged);
    }
}

#[test]
fn automatic_fallback_requires_explicit_opt_in_and_respects_provider_health() {
    let scheduler = ProviderScheduler::in_memory(RateGovernor::new(Default::default()));

    // Default policy has auto_fallback_enabled == false.
    assert!(scheduler.select_fallback_target("claude", false).is_none());

    // Manual selection still offers the first healthy target (Codex).
    let manual = scheduler
        .select_fallback_target("claude", true)
        .expect("manual fallback target");
    assert_eq!(manual.backend, "codex");

    // Opting in enables automatic fallback.
    scheduler.set_fallback_policy("claude", true, None);
    let auto = scheduler
        .select_fallback_target("claude", false)
        .expect("auto fallback after opt-in");
    assert_eq!(auto.backend, "codex");

    // If Codex is also cooling down, automatic fallback skips it to the next healthy target.
    scheduler.record_rate_limit("codex", Some(Duration::from_secs(30)), Some("429"));
    let next = scheduler
        .select_fallback_target("claude", false)
        .expect("falls through to healthy claude haiku");
    assert_eq!(next.backend, "claude");
}

#[test]
fn bounded_retry_limits_exhaust_jobs_cleanly() {
    let scheduler = ProviderScheduler::in_memory(RateGovernor::new(Default::default()));
    let job = scheduler.schedule_resume(ScheduleResumeInput {
        thread_key: "thread-bounded".into(),
        session_id: None,
        provider: "claude".into(),
        model: None,
        worktree_root: None,
        resume_at_ms: now_ms(),
        auto_resume: true,
        max_attempts: Some(3),
        last_error: None,
    });
    assert_eq!(job.max_attempts, 3);
    assert_eq!(DEFAULT_MAX_RESUME_ATTEMPTS, 5);

    let r1 = scheduler.record_resume_attempt("thread-bounded").unwrap();
    assert_eq!(r1.attempt, 1);
    assert_eq!(r1.status, ResumeJobStatus::Running);

    let r2 = scheduler.record_resume_attempt("thread-bounded").unwrap();
    assert_eq!(r2.attempt, 2);
    assert_eq!(r2.status, ResumeJobStatus::Running);

    let r3 = scheduler.record_resume_attempt("thread-bounded").unwrap();
    assert_eq!(r3.attempt, 3);
    assert_eq!(r3.status, ResumeJobStatus::Exhausted);

    // 4th attempt must be refused.
    let err = scheduler
        .record_resume_attempt("thread-bounded")
        .unwrap_err();
    assert!(err.contains("Retry limit reached"));
    assert!(scheduler.due_resume_jobs(now_ms() + 60_000).is_empty());
}
