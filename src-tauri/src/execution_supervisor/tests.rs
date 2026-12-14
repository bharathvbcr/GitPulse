//! Automated integration tests for the centralized execution supervisor and
//! persistent policy ledger covering Claude, Codex, ACP, and multi-child
//! orchestrated terminal trees.

use super::*;
use crate::insights::spend::{
    load_breaker_config_in_dir, save_breaker_config_in_dir, SpendBreakerConfig, SPEND_BREAKERS_FILE,
};
use crate::terminal::session_ledger::{NewSessionRow, SessionLedger, SESSION_LEDGER_FILE};
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

fn test_clock(start_ms: u64) -> (Arc<AtomicU64>, Arc<dyn Fn() -> u64 + Send + Sync>) {
    let now = Arc::new(AtomicU64::new(start_ms));
    let reader = Arc::clone(&now);
    let clock: Arc<dyn Fn() -> u64 + Send + Sync> = Arc::new(move || reader.load(Ordering::SeqCst));
    (now, clock)
}

struct TempDirGuard(std::path::PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "waylode-exec-sup-test-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn recording_control() -> (Arc<Mutex<Vec<ControlAction>>>, ControlCallback) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let log_clone = Arc::clone(&log);
    let cb: ControlCallback = Arc::new(move |action| {
        log_clone.lock().unwrap().push(action);
    });
    (log, cb)
}

#[test]
fn claude_session_turn_cap_and_approval_state_stall_immunity() {
    let (clock_val, clock) = test_clock(1_000_000);
    let sup =
        ExecutionSupervisor::with_clock(None, Arc::new(SessionLedger::in_memory()), 64, clock);
    let mut policy = GuardrailPolicy::default();
    policy.session_max_turns = Some(3);
    policy.stall_timeout_secs = 60;
    sup.update_policy(policy).unwrap();

    let (actions, ctrl) = recording_control();
    sup.register_session(SessionRegistration {
        session_id: "mavi-claude-1".into(),
        parent_session_id: None,
        agent_kind: SupervisedAgentKind::MaviClaude,
        launcher: "claude".into(),
        repo_path: Some("/repo".into()),
        ledger_row_id: None,
        control: Some(ctrl),
    });

    // Turn 1 starts, enters MaviPhase::Approval — must NOT stall even after 10 minutes!
    sup.emit(TelemetryEvent::TurnStarted {
        session_id: "mavi-claude-1".into(),
        turn: Some(1),
        at_ms: 1_000_000,
    });
    sup.emit(TelemetryEvent::ApprovalStateChanged {
        session_id: "mavi-claude-1".into(),
        waiting_approval: true,
        at_ms: 1_000_500,
    });
    sup.drain_telemetry();

    clock_val.store(1_000_500 + 600_000, Ordering::SeqCst);
    let stalled = sup.evaluate_watchdog_at(clock_val.load(Ordering::SeqCst));
    assert!(
        stalled.is_empty(),
        "session in interactive MaviPhase::Approval must never be cancelled as stalled"
    );
    assert!(actions.lock().unwrap().is_empty());

    // User approves -> back to Active, completes turns 1, 2, 3 -> hits turn cap (3/3).
    let t2 = 1_601_000;
    sup.emit(TelemetryEvent::ApprovalStateChanged {
        session_id: "mavi-claude-1".into(),
        waiting_approval: false,
        at_ms: t2,
    });
    sup.emit(TelemetryEvent::TurnCompleted {
        session_id: "mavi-claude-1".into(),
        turn: Some(1),
        cost_delta_usd: None,
        total_cost_usd: Some(0.25),
        at_ms: t2 + 100,
    });
    sup.emit(TelemetryEvent::TurnStarted {
        session_id: "mavi-claude-1".into(),
        turn: Some(2),
        at_ms: t2 + 200,
    });
    sup.emit(TelemetryEvent::TurnCompleted {
        session_id: "mavi-claude-1".into(),
        turn: Some(2),
        cost_delta_usd: None,
        total_cost_usd: Some(0.50),
        at_ms: t2 + 300,
    });
    sup.emit(TelemetryEvent::TurnStarted {
        session_id: "mavi-claude-1".into(),
        turn: Some(3),
        at_ms: t2 + 400,
    });
    sup.drain_telemetry();

    let tripped = sup.list_tripped();
    assert_eq!(tripped.len(), 1);
    assert_eq!(tripped[0].session_id, "mavi-claude-1");
    assert!(matches!(
        tripped[0].cause,
        TripCause::SessionTurnCap { turns: 3, cap: 3 }
    ));
    assert_eq!(actions.lock().unwrap().len(), 1);
    assert!(matches!(
        actions.lock().unwrap()[0],
        ControlAction::Interrupt { .. }
    ));
    assert!(sup.check_session_allowed("mavi-claude-1").is_err());
}

#[test]
fn codex_session_burn_rate_spike_triggers_interrupt() {
    let (_clock_val, clock) = test_clock(2_000_000);
    let sup =
        ExecutionSupervisor::with_clock(None, Arc::new(SessionLedger::in_memory()), 64, clock);
    let mut policy = GuardrailPolicy::default();
    policy.session_cap_usd = Some(50.0);
    policy.tree_cap_usd = Some(100.0);
    policy.daily_cap_usd = Some(100.0);
    policy.burn_rate_usd_per_min = Some(1.50);
    policy.burn_rate_window_secs = 60;
    sup.update_policy(policy).unwrap();

    let (actions, ctrl) = recording_control();
    sup.register_session(SessionRegistration {
        session_id: "mavi-codex-1".into(),
        parent_session_id: None,
        agent_kind: SupervisedAgentKind::MaviCodex,
        launcher: "codex".into(),
        repo_path: Some("/repo".into()),
        ledger_row_id: None,
        control: Some(ctrl),
    });

    // Emit $0.90 then $0.80 within 10 seconds -> $1.70/min > $1.50/min cap.
    sup.emit(TelemetryEvent::CostDelta {
        session_id: "mavi-codex-1".into(),
        delta_usd: 0.90,
        total_cost_usd: None,
        at_ms: 2_000_000,
    });
    sup.drain_telemetry();
    assert!(sup.list_tripped().is_empty());

    sup.emit(TelemetryEvent::CostDelta {
        session_id: "mavi-codex-1".into(),
        delta_usd: 0.80,
        total_cost_usd: None,
        at_ms: 2_010_000,
    });
    sup.drain_telemetry();

    let tripped = sup.list_tripped();
    assert_eq!(tripped.len(), 1);
    assert_eq!(tripped[0].agent_kind, SupervisedAgentKind::MaviCodex);
    assert!(matches!(tripped[0].cause, TripCause::BurnRateSpike { .. }));
    assert_eq!(actions.lock().unwrap().len(), 1);
}

#[test]
fn acp_session_repeated_tool_loop_and_pending_permission_immunity() {
    let (clock_val, clock) = test_clock(3_000_000);
    let sup =
        ExecutionSupervisor::with_clock(None, Arc::new(SessionLedger::in_memory()), 64, clock);
    let mut policy = GuardrailPolicy::default();
    policy.repeated_tool_threshold = 4;
    policy.repeated_tool_window = 8;
    policy.stall_timeout_secs = 30;
    sup.update_policy(policy).unwrap();

    let (actions, ctrl) = recording_control();
    sup.register_session(SessionRegistration {
        session_id: "acp-sess-1".into(),
        parent_session_id: None,
        agent_kind: SupervisedAgentKind::AcpDirect,
        launcher: "gemini-acp".into(),
        repo_path: Some("/repo".into()),
        ledger_row_id: None,
        control: Some(ctrl),
    });

    // Pending ACP permission keeps the watchdog from firing a false stall.
    sup.emit(TelemetryEvent::ApprovalStateChanged {
        session_id: "acp-sess-1".into(),
        waiting_approval: true,
        at_ms: 3_000_000,
    });
    sup.drain_telemetry();
    clock_val.store(3_000_000 + 120_000, Ordering::SeqCst);
    assert!(sup
        .evaluate_watchdog_at(clock_val.load(Ordering::SeqCst))
        .is_empty());

    // Permission resolved; agent now enters a repeated tool loop.
    sup.emit(TelemetryEvent::ApprovalStateChanged {
        session_id: "acp-sess-1".into(),
        waiting_approval: false,
        at_ms: 3_120_000,
    });
    let hash = hash_tool_call("read_file", &json!({ "path": "src/main.rs" }));
    for i in 0..4u64 {
        sup.emit(TelemetryEvent::ToolCall {
            session_id: "acp-sess-1".into(),
            tool_name: "read_file".into(),
            tool_hash: hash.clone(),
            at_ms: 3_120_100 + i * 50,
        });
    }
    sup.drain_telemetry();

    let tripped = sup.list_tripped();
    assert_eq!(tripped.len(), 1);
    assert!(matches!(
        tripped[0].cause,
        TripCause::RepeatedToolLoop {
            occurrences: 4,
            threshold: 4,
            ..
        }
    ));
    assert_eq!(actions.lock().unwrap().len(), 1);
    assert!(matches!(
        actions.lock().unwrap()[0],
        ControlAction::Cancel { .. }
    ));
}

#[test]
fn multi_child_terminal_tree_enforces_aggregate_spend_and_turn_caps_across_24_children() {
    let (_clock_val, clock) = test_clock(4_000_000);
    let sup =
        ExecutionSupervisor::with_clock(None, Arc::new(SessionLedger::in_memory()), 256, clock);
    let mut policy = GuardrailPolicy::default();
    // Individual caps are generous, but aggregate tree caps are tight!
    policy.session_cap_usd = Some(5.0);
    policy.tree_cap_usd = Some(6.0);
    policy.session_max_turns = Some(20);
    policy.tree_max_turns = Some(50);
    policy.daily_cap_usd = Some(100.0);
    policy.burn_rate_usd_per_min = None;
    sup.update_policy(policy).unwrap();

    let (parent_actions, parent_ctrl) = recording_control();
    sup.register_session(SessionRegistration {
        session_id: "parent-term".into(),
        parent_session_id: None,
        agent_kind: SupervisedAgentKind::OrchestratedTerminal,
        launcher: "claude".into(),
        repo_path: Some("/repo".into()),
        ledger_row_id: None,
        control: Some(parent_ctrl),
    });

    // Spawn 24 children across depth 1 (16) and depth 2 (8 grandchildren).
    let mut child_logs = Vec::new();
    for i in 0..24 {
        let parent_id = if i < 16 {
            "parent-term".to_owned()
        } else {
            format!("child-{}", i - 16)
        };
        let (log, ctrl) = recording_control();
        sup.register_session(SessionRegistration {
            session_id: format!("child-{i}"),
            parent_session_id: Some(parent_id),
            agent_kind: SupervisedAgentKind::OrchestratedTerminal,
            launcher: "claude".into(),
            repo_path: Some("/repo".into()),
            ledger_row_id: None,
            control: Some(ctrl),
        });
        child_logs.push(log);
    }

    // Each child spends $0.25 (well below individual $5.00 cap).
    // 24 * $0.25 = $6.00 -> hits tree_cap_usd ($6.00) on the 24th child!
    for i in 0..24 {
        sup.emit(TelemetryEvent::TurnCompleted {
            session_id: format!("child-{i}"),
            turn: Some(1),
            cost_delta_usd: Some(0.25),
            total_cost_usd: None,
            at_ms: 4_000_000 + (i as u64) * 100,
        });
    }
    sup.drain_telemetry();

    let tree = sup.inspect_tree("child-23");
    assert_eq!(tree.root_session_id, "parent-term");
    assert_eq!(tree.total_sessions, 25); // parent + 24 children
    assert_eq!(tree.combined_turns, 24);
    assert!((tree.combined_cost_usd - 6.0).abs() < 1e-6);
    assert!(tree.paused);

    // Every single session in the tree (parent + all 24 children) received a graceful interrupt!
    assert_eq!(parent_actions.lock().unwrap().len(), 1);
    for (idx, log) in child_logs.iter().enumerate() {
        assert_eq!(
            log.lock().unwrap().len(),
            1,
            "child-{idx} must receive interrupt when tree budget trips"
        );
    }
    // New child spawns under this tree are refused until overridden.
    assert!(sup.check_tree_allowed("parent-term").is_err());
    assert!(sup.check_tree_allowed("child-0").is_err());

    // Grant a tree-level budget override (+$4.00) and resume.
    let approval = sup
        .grant_override(GrantOverrideRequest {
            session_id: "parent-term".into(),
            trip_id: None,
            scope: OverrideScope::ExtraBudgetUsd {
                additional_usd: 4.0,
            },
            reason: "Approved extra budget to finish parallel fan-out".into(),
            approved_by: Some("user".into()),
        })
        .unwrap();
    let resumed = sup
        .resume_session("parent-term", Some(&approval.override_id))
        .unwrap();
    assert!(resumed.resumed_live);
    assert!(sup.check_tree_allowed("parent-term").is_ok());
    let tree_after = sup.inspect_tree("parent-term");
    assert!(!tree_after.paused);
    assert_eq!(tree_after.effective_tree_usd_cap, Some(10.0));
}

#[test]
fn silent_stall_watchdog_interrupts_active_session_and_persists_across_restart() {
    let dir = TempDirGuard::new("stall-restart");
    let ledger_path = dir.path().join(SESSION_LEDGER_FILE);
    let ledger = Arc::new(SessionLedger::open(&ledger_path));
    let row_id = ledger.record_spawn(NewSessionRow {
        terminal_id: "term-stall-1".into(),
        launcher: "claude".into(),
        native_id: Some("0d235a3d-03cf-44a9-ad04-effb59321456".into()),
        repo_path: "/repo".into(),
        start_dir: None,
        cwd: "/repo".into(),
        mode: Some("ask".into()),
        reopen_row_id: None,
        parent_row_id: None,
    });

    let (clock_val, clock) = test_clock(5_000_000);
    let sup1 = ExecutionSupervisor::with_clock(
        Some(dir.path().to_path_buf()),
        Arc::clone(&ledger),
        64,
        Arc::clone(&clock),
    );
    let mut policy = GuardrailPolicy::default();
    policy.stall_timeout_secs = 45;
    sup1.update_policy(policy).unwrap();

    let (actions, ctrl) = recording_control();
    sup1.register_session(SessionRegistration {
        session_id: "term-stall-1".into(),
        parent_session_id: None,
        agent_kind: SupervisedAgentKind::OrchestratedTerminal,
        launcher: "claude".into(),
        repo_path: Some("/repo".into()),
        ledger_row_id: Some(row_id.clone()),
        control: Some(ctrl),
    });
    sup1.emit(TelemetryEvent::TurnStarted {
        session_id: "term-stall-1".into(),
        turn: Some(1),
        at_ms: 5_000_000,
    });
    sup1.drain_telemetry();

    // Advance 50 seconds with zero heartbeats -> silent stall fires!
    clock_val.store(5_050_000, Ordering::SeqCst);
    let trips = sup1.evaluate_watchdog_at(5_050_000);
    assert_eq!(trips.len(), 1);
    assert!(matches!(
        trips[0].cause,
        TripCause::SilentStall {
            idle_secs: 50,
            timeout_secs: 45
        }
    ));
    assert_eq!(actions.lock().unwrap().len(), 1);
    drop(sup1);
    drop(ledger);

    // Simulate full application restart: reopen SessionLedger & ExecutionSupervisor from disk.
    let ledger2 = Arc::new(SessionLedger::open(&ledger_path));
    let sup2 = ExecutionSupervisor::with_clock(
        Some(dir.path().to_path_buf()),
        Arc::clone(&ledger2),
        64,
        clock,
    );

    // Paused state and trip cause are restored from the persistent policy ledger!
    let restored_tripped = sup2.list_tripped();
    assert_eq!(restored_tripped.len(), 1);
    assert_eq!(restored_tripped[0].session_id, "term-stall-1");
    assert_eq!(
        restored_tripped[0].ledger_row_id.as_deref(),
        Some(row_id.as_str())
    );
    assert!(!restored_tripped[0].live);
    assert!(matches!(
        restored_tripped[0].cause,
        TripCause::SilentStall { .. }
    ));

    // Attempting to resume without an override is refused.
    assert!(sup2.resume_session("term-stall-1", None).is_err());

    // User approves a scoped override and resumes seamlessly across the restart.
    let ov = sup2
        .grant_override(GrantOverrideRequest {
            session_id: "term-stall-1".into(),
            trip_id: Some(restored_tripped[0].trip_id.clone()),
            scope: OverrideScope::ExtendStallTimeout {
                additional_secs: 120,
            },
            reason: "Long build step expected".into(),
            approved_by: Some("user".into()),
        })
        .unwrap();
    let resumed = sup2
        .resume_session("term-stall-1", Some(&ov.override_id))
        .unwrap();
    assert!(resumed.restored_from_ledger);
    assert_eq!(resumed.ledger_row_id.as_deref(), Some(row_id.as_str()));
    assert!(sup2.list_tripped().is_empty());
    assert!(sup2.check_session_allowed("term-stall-1").is_ok());
}

#[test]
fn spend_breaker_config_migrates_backward_compatibly_into_policy_ledger() {
    let dir = TempDirGuard::new("spend-migrate");
    // Write a legacy spend-breakers.json before the unified policy ledger exists.
    let legacy = SpendBreakerConfig {
        enabled: true,
        daily_cap_usd: Some(42.0),
        session_cap_usd: Some(7.5),
    };
    std::fs::write(
        dir.path().join(SPEND_BREAKERS_FILE),
        serde_json::to_vec_pretty(&legacy).unwrap(),
    )
    .unwrap();

    // Opening PolicyLedgerStore migrates the legacy config automatically.
    let store = PolicyLedgerStore::open_in_dir(dir.path());
    assert!(store.data().migrated_from_spend_breakers);
    assert_eq!(store.policy().daily_cap_usd, Some(42.0));
    assert_eq!(store.policy().session_cap_usd, Some(7.5));
    assert!(dir.path().join(POLICY_LEDGER_FILE).is_file());

    // Legacy load_breaker_config_in_dir reads the migrated values.
    let loaded = load_breaker_config_in_dir(Some(dir.path()));
    assert_eq!(loaded, legacy);

    // Updating via legacy save_breaker_config_in_dir updates the unified policy ledger too.
    let updated = SpendBreakerConfig {
        enabled: true,
        daily_cap_usd: Some(60.0),
        session_cap_usd: Some(9.0),
    };
    save_breaker_config_in_dir(dir.path(), &updated).unwrap();
    let reopened = PolicyLedgerStore::open_in_dir(dir.path());
    assert_eq!(reopened.policy().daily_cap_usd, Some(60.0));
    assert_eq!(reopened.policy().session_cap_usd, Some(9.0));
}

#[test]
fn telemetry_sender_is_non_blocking_under_backpressure() {
    let (_clock_val, clock) = test_clock(6_000_000);
    // Tiny channel capacity = 4 to exercise overflow without blocking.
    let sup = ExecutionSupervisor::with_clock(None, Arc::new(SessionLedger::in_memory()), 4, clock);
    let tx = sup.telemetry();
    let mut accepted = 0usize;
    for i in 0..50 {
        if tx.try_emit(TelemetryEvent::Heartbeat {
            session_id: "burst-session".into(),
            at_ms: 6_000_000 + i,
            bytes: 128,
        }) {
            accepted += 1;
        }
    }
    assert_eq!(accepted, 4);
    assert_eq!(tx.dropped_count(), 46);
    assert_eq!(sup.drain_telemetry(), 4);
}
