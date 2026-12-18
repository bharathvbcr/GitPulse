//! Headless integration tests for [`waylode_lib::doctor_summary`].
//!
//! Verifies two-phase remediation plan binding, stale/mismatched plan
//! rejection, fail-closed native confirmation handling, and target-scoped
//! execution without touching unlisted processes or MCP servers.

use std::cell::{Cell, RefCell};
use waylode_lib::doctor_summary::{
    apply_doctor_fix_plan_with, apply_mcp_config_target, assemble_fix_plan, compute_plan_digest,
    inspect_mcp_configs, DoctorFixPlan, DoctorMcpConfigTarget, DoctorStaleProcessTarget,
    WaylodeDoctorSummary,
};
use waylode_lib::procguard::sandbox::{SandboxBackend, SandboxSupport};

fn sample_summary() -> WaylodeDoctorSummary {
    WaylodeDoctorSummary {
        ok: true,
        binaries: Vec::new(),
        stale_processes: Vec::new(),
        mcp_duplicates: Vec::new(),
        sandbox: SandboxSupport {
            available: true,
            backend: SandboxBackend::Unsupported,
            executable: None,
            detail: "test sandbox".to_string(),
        },
        warnings: Vec::new(),
        missing_binaries: Vec::new(),
        fixable_count: 0,
    }
}

fn sample_plan() -> DoctorFixPlan {
    assemble_fix_plan(
        vec![DoctorStaleProcessTarget {
            pid: 4242,
            binary_id: "waylode-mcp".to_string(),
            binary_path: "/usr/local/bin/waylode-mcp".to_string(),
            command: "/usr/local/bin/waylode-mcp".to_string(),
            started_epoch_secs: 1_700_000_000,
            binary_mtime_epoch_secs: 1_700_000_600,
        }],
        vec![DoctorMcpConfigTarget {
            host: "cursor".to_string(),
            config_path: "/tmp/example/.cursor/mcp.json".to_string(),
            server_names: vec!["waylode".to_string()],
            detail: "co-installed devmap detected; waylode missing WAYLODE_MCP_NO_DEVMAP=1"
                .to_string(),
        }],
    )
}

#[test]
fn refuses_empty_plan_without_asking() {
    let empty = assemble_fix_plan(Vec::new(), Vec::new());
    let asked = Cell::new(false);
    let result = apply_doctor_fix_plan_with(
        &empty,
        || empty.clone(),
        |_| unreachable!("must not terminate processes"),
        |_| unreachable!("must not edit files"),
        sample_summary,
        &|_, _| {
            asked.set(true);
            true
        },
    );
    assert!(result.is_err());
    assert!(!asked.get());
}

#[test]
fn refuses_stale_or_mismatched_plan_before_confirm_and_without_mutating() {
    let previewed = sample_plan();
    let mut drifted = previewed.clone();
    drifted.stale_processes[0].pid = 9999;
    drifted.digest = compute_plan_digest(&drifted.stale_processes, &drifted.mcp_configs);

    let asked = Cell::new(false);
    let mutated = Cell::new(false);
    let result = apply_doctor_fix_plan_with(
        &previewed,
        || drifted.clone(),
        |_| {
            mutated.set(true);
            Ok(String::new())
        },
        |_| {
            mutated.set(true);
            Ok(String::new())
        },
        sample_summary,
        &|_, _| {
            asked.set(true);
            true
        },
    );

    let err = result.expect_err("mismatched plan must be rejected");
    assert!(err.contains("stale or mismatched"));
    assert!(
        !asked.get(),
        "must reject before opening native confirmation"
    );
    assert!(!mutated.get(), "must not mutate processes or files");
}

#[test]
fn declined_native_confirmation_mutates_nothing() {
    let plan = sample_plan();
    let prompt_seen = RefCell::new(String::new());
    let mutated = Cell::new(false);

    let result = apply_doctor_fix_plan_with(
        &plan,
        || plan.clone(),
        |_| {
            mutated.set(true);
            Ok(String::new())
        },
        |_| {
            mutated.set(true);
            Ok(String::new())
        },
        sample_summary,
        &|_title, body| {
            *prompt_seen.borrow_mut() = body.to_string();
            false
        },
    );

    let err = result.expect_err("declined confirmation must fail");
    assert!(err.contains("cancelled"));
    assert!(!mutated.get());
    let prompt = prompt_seen.borrow();
    assert!(prompt.contains("4242"));
    assert!(prompt.contains("/usr/local/bin/waylode-mcp"));
    assert!(prompt.contains("/tmp/example/.cursor/mcp.json"));
}

#[test]
fn approved_plan_applies_exact_targets_only_and_updates_mcp_config_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let cursor_dir = dir.path().join(".cursor");
    std::fs::create_dir_all(&cursor_dir).unwrap();
    let mcp_path = cursor_dir.join("mcp.json");
    std::fs::write(
        &mcp_path,
        serde_json::json!({
            "mcpServers": {
                "devmap": { "command": "devmap", "args": ["mcp"] },
                "waylode": { "command": "waylode-mcp" },
                "other": { "command": "other-mcp" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let (checks, mcp_targets) = inspect_mcp_configs(dir.path(), true);
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].status, "missing_env");
    assert_eq!(mcp_targets.len(), 1);

    let plan = assemble_fix_plan(
        vec![DoctorStaleProcessTarget {
            pid: 4242,
            binary_id: "waylode-mcp".to_string(),
            binary_path: "/usr/local/bin/waylode-mcp".to_string(),
            command: "/usr/local/bin/waylode-mcp".to_string(),
            started_epoch_secs: 1_700_000_000,
            binary_mtime_epoch_secs: 1_700_000_600,
        }],
        mcp_targets,
    );

    let mut killed_pids = Vec::new();
    let outcome = apply_doctor_fix_plan_with(
        &plan,
        || plan.clone(),
        |proc_target| {
            killed_pids.push(proc_target.pid);
            Ok(format!("sent SIGTERM to {}", proc_target.pid))
        },
        apply_mcp_config_target,
        sample_summary,
        &|title, body| {
            assert_eq!(title, "Apply Waylode Doctor fixes?");
            assert!(body.contains("4242"));
            assert!(body.contains(&mcp_path.to_string_lossy().into_owned()));
            true
        },
    )
    .expect("approved plan should succeed");

    assert_eq!(killed_pids, vec![4242]);
    assert_eq!(outcome.applied.len(), 2);

    let updated: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(
        updated["mcpServers"]["waylode"]["env"]["WAYLODE_MCP_NO_DEVMAP"],
        serde_json::json!("1")
    );
    assert!(
        updated["mcpServers"]["other"].get("env").is_none(),
        "unlisted MCP servers must not be modified"
    );
}
