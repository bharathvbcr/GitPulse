mod common;

use std::process::Command;
use waylode_lib::insights::spend::{
    evaluate_breakers_at, grant_breaker_waiver_in_dir, hook_refusal_in_dir,
    revoke_breaker_waiver_in_dir, save_breaker_config_at_in_dir,
    save_breaker_config_with_audit_in_dir, spend_summary_in_dir, validate_breaker_config,
    SpendBreakerConfig, SpendBreakerWaiveRequest, SpendBreakerWaiver, SpendWaiverScope,
    SPEND_AUDIT_ACTION_REVOKED, SPEND_AUDIT_ACTION_UPDATED, SPEND_AUDIT_ACTION_WAIVED,
};
use waylode_lib::ledger::ids::{iso8601_utc, now_millis};
use waylode_lib::ledger::{append, ActorKind, Draft, Outcome};
use waylode_lib::procguard::LockedSpawn;

fn init_temp_repo() -> (tempfile::TempDir, String) {
    let repo = tempfile::tempdir().unwrap();
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(repo.path())
        .status_locked()
        .expect("git init");
    assert!(status.success());
    common::trust_repo(repo.path());
    let canonical = repo
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    (repo, canonical)
}

#[test]
fn waivers_unblock_hooks_log_ledger_events_revoke_and_prune_expired() {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().unwrap();
    let (_repo, repo_str) = init_temp_repo();

    // Save tight solo caps ($1.00 daily, $0.50 session) with audit trail.
    let saved = save_breaker_config_with_audit_in_dir(
        dir.path(),
        &SpendBreakerConfig {
            enabled: true,
            daily_cap_usd: Some(1.0),
            session_cap_usd: Some(0.5),
            active_waivers: Vec::new(),
        },
        Some(&repo_str),
    )
    .unwrap();
    assert_eq!(saved.daily_cap_usd, Some(1.0));
    assert_eq!(saved.session_cap_usd, Some(0.5));

    // Record usage that exceeds both daily ($1.00) and session ($0.50) caps (~$1.35).
    append(Draft {
        repo_path: repo_str.clone(),
        action: "session.usage".into(),
        actor_kind: Some(ActorKind::Agent),
        actor_id: Some("claude".into()),
        session_id: Some("sess-waive".into()),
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

    // Hook refuses while tripped.
    let refusal = hook_refusal_in_dir(&repo_str, "sess-waive", Some(dir.path()))
        .expect("tripped breaker must refuse hook");
    assert!(refusal.contains("spend_breaker_tripped"), "{refusal}");

    // Grant a 30m daily snooze.
    let after_daily = grant_breaker_waiver_in_dir(
        dir.path(),
        &SpendBreakerWaiveRequest {
            repo_path: Some(repo_str.clone()),
            scope: SpendWaiverScope::Daily,
            session_id: None,
            duration_minutes: Some(30),
            until_end_of_utc_day: false,
            temp_cap_delta_usd: None,
            reason: Some("finish migration".into()),
        },
    )
    .unwrap();
    assert_eq!(after_daily.active_waivers.len(), 1);
    let daily_waiver_id = after_daily.active_waivers[0].id.clone();

    // Session cap still trips until waived.
    let still_refused = hook_refusal_in_dir(&repo_str, "sess-waive", Some(dir.path()))
        .expect("session cap must still refuse before session waiver");
    assert!(still_refused.contains("sess-waive"), "{still_refused}");

    // Grant a per-session waiver.
    let after_session = grant_breaker_waiver_in_dir(
        dir.path(),
        &SpendBreakerWaiveRequest {
            repo_path: Some(repo_str.clone()),
            scope: SpendWaiverScope::Session,
            session_id: Some("sess-waive".into()),
            duration_minutes: Some(60),
            until_end_of_utc_day: false,
            temp_cap_delta_usd: None,
            reason: Some("unblock edit".into()),
        },
    )
    .unwrap();
    assert_eq!(after_session.active_waivers.len(), 2);

    // Hook is immediately unblocked and summary reports waived=true, tripped=false.
    assert!(hook_refusal_in_dir(&repo_str, "sess-waive", Some(dir.path())).is_none());
    let waived_summary = spend_summary_in_dir(&repo_str, Some(dir.path()), None, None).unwrap();
    assert!(!waived_summary.breaker_status.tripped);
    assert!(waived_summary.breaker_status.waived);
    assert!(waived_summary.breaker_status.daily_waived);
    assert_eq!(
        waived_summary.breaker_status.waived_sessions,
        vec!["sess-waive"]
    );
    assert_eq!(waived_summary.breaker_status.active_waivers.len(), 2);

    // Revoke the daily waiver -> breaker re-arms immediately.
    let after_revoke =
        revoke_breaker_waiver_in_dir(dir.path(), &daily_waiver_id, Some(&repo_str)).unwrap();
    assert_eq!(after_revoke.active_waivers.len(), 1);
    assert!(hook_refusal_in_dir(&repo_str, "sess-waive", Some(dir.path())).is_some());

    // All three audit actions were written to the local repository ledger.
    let final_summary = spend_summary_in_dir(&repo_str, Some(dir.path()), None, None).unwrap();
    let actions: Vec<&str> = final_summary
        .recent_audit_events
        .iter()
        .map(|e| e.action.as_str())
        .collect();
    assert!(actions.contains(&SPEND_AUDIT_ACTION_UPDATED), "{actions:?}");
    assert!(actions.contains(&SPEND_AUDIT_ACTION_WAIVED), "{actions:?}");
    assert!(actions.contains(&SPEND_AUDIT_ACTION_REVOKED), "{actions:?}");

    // Expired waivers are ignored by evaluate_breakers_at and pruned on save.
    let now = now_millis();
    let expired = SpendBreakerWaiver {
        id: "wvr_expired".into(),
        scope: SpendWaiverScope::Daily,
        session_id: None,
        temp_cap_delta_usd: None,
        expires_at_utc: iso8601_utc(now.saturating_sub(60_000)),
        reason: None,
        created_at_utc: None,
    };
    let cfg_with_expired = SpendBreakerConfig {
        enabled: true,
        daily_cap_usd: Some(1.0),
        session_cap_usd: None,
        active_waivers: vec![expired],
    };
    let status = evaluate_breakers_at(&cfg_with_expired, 2.0, &[], None, now);
    assert!(status.daily_tripped);
    assert!(!status.waived);
    assert!(status.active_waivers.is_empty());

    let pruned = save_breaker_config_at_in_dir(dir.path(), &cfg_with_expired, now).unwrap();
    assert!(pruned.active_waivers.is_empty());
}

#[test]
fn daily_temp_cap_delta_raises_effective_cap_and_validation_enforces_bounds() {
    common::unmetered_spawns();
    let now = now_millis();
    let cfg = SpendBreakerConfig {
        enabled: true,
        daily_cap_usd: Some(25.0),
        session_cap_usd: None,
        active_waivers: vec![SpendBreakerWaiver {
            id: "wvr_bump".into(),
            scope: SpendWaiverScope::Daily,
            session_id: None,
            temp_cap_delta_usd: Some(10.0),
            expires_at_utc: iso8601_utc(now + 3_600_000),
            reason: Some("+$10 bump".into()),
            created_at_utc: None,
        }],
    };
    let under = evaluate_breakers_at(&cfg, 30.0, &[], None, now);
    assert!(!under.daily_tripped);
    assert!(under.waived);
    assert_eq!(under.effective_daily_cap_usd, Some(35.0));

    let over = evaluate_breakers_at(&cfg, 36.0, &[], None, now);
    assert!(over.daily_tripped);
    assert!(over.tripped);
    assert_eq!(over.effective_daily_cap_usd, Some(35.0));

    // Validation rejects out-of-range caps and waivers missing expiry/session_id.
    for bad in [
        SpendBreakerConfig {
            enabled: true,
            daily_cap_usd: Some(0.005),
            session_cap_usd: None,
            active_waivers: Vec::new(),
        },
        SpendBreakerConfig {
            enabled: true,
            daily_cap_usd: None,
            session_cap_usd: Some(100_001.0),
            active_waivers: Vec::new(),
        },
        SpendBreakerConfig {
            enabled: true,
            daily_cap_usd: Some(25.0),
            session_cap_usd: Some(5.0),
            active_waivers: vec![SpendBreakerWaiver {
                id: "wvr_bad_ts".into(),
                scope: SpendWaiverScope::Daily,
                session_id: None,
                temp_cap_delta_usd: None,
                expires_at_utc: "not-a-timestamp".into(),
                reason: None,
                created_at_utc: None,
            }],
        },
        SpendBreakerConfig {
            enabled: true,
            daily_cap_usd: Some(25.0),
            session_cap_usd: Some(5.0),
            active_waivers: vec![SpendBreakerWaiver {
                id: "wvr_missing_sid".into(),
                scope: SpendWaiverScope::Session,
                session_id: None,
                temp_cap_delta_usd: None,
                expires_at_utc: iso8601_utc(now + 60_000),
                reason: None,
                created_at_utc: None,
            }],
        },
    ] {
        assert!(validate_breaker_config(&bad).is_err());
    }
}
