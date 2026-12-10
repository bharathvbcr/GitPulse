//! `waylode routine <run|list> ...` headless CLI entrypoint.
//!
//! Executes saved Waylode routine templates from `dc-store` on trusted
//! repositories in isolated `gitpulse/` worktrees and exits with deterministic
//! status codes:
//! - 0: routine succeeded (or `list` succeeded)
//! - 1: routine execution failed, not found, or timed out
//! - 2: CLI usage error (handled in `cli/mod.rs`)
//! - 3: repository untrusted (fail-closed; no worktree created)

use serde_json::json;
use std::io::Write;
use waylode_lib::workbench::routines::{execute_routine, list_routines};
use waylode_lib::workbench::WorkbenchState;

pub fn run(routine_id: &str, json_out: bool, timeout_secs: Option<u64>) -> i32 {
    let state = WorkbenchState::default();
    let result = execute_routine(&state, routine_id, true, timeout_secs);
    match result {
        Ok(outcome) => {
            let code = if outcome.state == "exited" && outcome.exit_code.unwrap_or(0) == 0 {
                0
            } else {
                1
            };
            if json_out {
                let mut out = std::io::stdout().lock();
                let _ = writeln!(
                    out,
                    "{}",
                    json!({
                        "ok": code == 0,
                        "exit_code": code,
                        "result": outcome,
                    })
                );
            } else {
                let mut out = std::io::stdout().lock();
                let branch = outcome.branch.as_deref().unwrap_or("-");
                let _ = writeln!(
                    out,
                    "routine={} state={} task={} run={} branch={}",
                    outcome.routine_id, outcome.state, outcome.task_id, outcome.run_id, branch
                );
                if let Some(err) = &outcome.error {
                    let _ = writeln!(std::io::stderr().lock(), "waylode routine: {err}");
                }
            }
            code
        }
        Err(err) => {
            let code = if err.code == "repository_untrusted" {
                3
            } else {
                1
            };
            if json_out {
                let mut out = std::io::stdout().lock();
                let _ = writeln!(
                    out,
                    "{}",
                    json!({
                        "ok": false,
                        "exit_code": code,
                        "code": err.code,
                        "error": err.message,
                    })
                );
            } else {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "waylode routine: [{}] {}",
                    err.code,
                    err.message
                );
            }
            code
        }
    }
}

pub fn list(json_out: bool) -> i32 {
    let state = WorkbenchState::default();
    match list_routines(&state, None) {
        Ok(items) => {
            let mut out = std::io::stdout().lock();
            if json_out {
                let _ = writeln!(out, "{}", json!({ "ok": true, "items": items }));
            } else if items.is_empty() {
                let _ = writeln!(out, "No saved routines.");
            } else {
                for item in items {
                    let branch = item.branch_target.as_deref().unwrap_or("HEAD");
                    let _ = writeln!(
                        out,
                        "{}\t{}\t{}\t{}\t{}",
                        item.id, item.name, item.provider, branch, item.repository
                    );
                }
            }
            0
        }
        Err(err) => {
            if json_out {
                let _ = writeln!(
                    std::io::stdout().lock(),
                    "{}",
                    json!({ "ok": false, "code": err.code, "error": err.message })
                );
            } else {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "waylode routine list: [{}] {}",
                    err.code,
                    err.message
                );
            }
            1
        }
    }
}
