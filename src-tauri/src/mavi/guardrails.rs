//! Thin adapter delegating local Mavi sessions to GitPulse's canonical
//! workbench guardrail and run-tracking owners:
//! - Turn checkpoints: `engine::turn_checkpoint` + `ledger::record_turn_checkpoint_event`
//! - Spend usage & circuit breakers: `ingest::transcript::USAGE` + `insights::spend`
//! - Collision Radar & observed claims: `insights::collision_for_path_memoized` + `insights::claims`
//! - CI Watch run lifecycle: `workbench::WorkbenchState` / `dc_store`
//!
//! Remote SSH targets (`MaviTarget::Ssh`) are skipped for all local-only git,
//! claim, spend, and workbench operations.

use super::session::{MaviBackend, MaviTarget};
use crate::engine::turn_checkpoint::{
    capture_turn_checkpoint, CaptureConfig, CaptureRequest, CaptureResult, TurnEvent,
};
use crate::ledger::{self, ActorKind, Draft, Outcome};
use crate::workbench::{self, intake, terminal_launch, WorkbenchState};
use serde_json::{json, Value};
use std::path::Path;

/// Collision warning surfaced to a Mavi session when another worktree or
/// session/run holds a conflicting edit or claim on the same path.
#[derive(Debug, Clone)]
pub(crate) struct CollisionNotice {
    pub path: String,
    pub worktrees_involved: u32,
    pub overlapping_files: u32,
    pub other_claims: usize,
    pub message: String,
}

/// Extracted token counts and optional explicit USD delta for one usage event.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct UsageSample {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_creation: u64,
    pub cost_usd: Option<f64>,
}

impl UsageSample {
    pub(crate) fn is_empty(&self) -> bool {
        self.input == 0
            && self.output == 0
            && self.cache_read == 0
            && self.cache_creation == 0
            && !self
                .cost_usd
                .is_some_and(|cost| cost.is_finite() && cost > 0.0)
    }
}

/// Handle to a local Mavi session's registered `dc_store` workbench run so
/// session exit marks it finished and `workbench::ci_watch` tracks its branch.
#[derive(Clone)]
pub(crate) struct WorkbenchRunHandle {
    workbench: WorkbenchState,
    run_id: String,
    owner_id: String,
    session_id: String,
}

impl WorkbenchRunHandle {
    /// Marks the registered run as `exited` in `dc_store`.
    pub(crate) fn finish(&self, ok: bool, reason: &str) {
        let exit_code: i64 = if ok { 0 } else { 1 };
        let reason = if reason.trim().is_empty() {
            if ok {
                "Mavi session ended cleanly."
            } else {
                "Mavi session ended with an error."
            }
        } else {
            reason.trim()
        };
        let _ = self.workbench.with_store(|store| {
            let current =
                workbench::query(store, "runs.get", &json!({ "id": self.run_id }).to_string())?;
            let state = current["item"]["state"].as_str().unwrap_or_default();
            if !matches!(state, "starting" | "running" | "unresolved") {
                return Ok(Value::Null);
            }
            let expected_revision = current["item"]["revision"].as_i64().unwrap_or(0);
            let outcome = if state == "starting" && !ok {
                "failed"
            } else {
                "exited"
            };
            let mut payload = json!({
                "id": self.run_id,
                "request_id": format!("{}-finish", self.run_id),
                "expected_revision": expected_revision,
                "owner_id": self.owner_id,
                "session_id": self.session_id,
                "outcome": outcome,
                "reason": reason,
            });
            if outcome == "exited" {
                payload["exit_code"] = json!(exit_code);
            }
            workbench::query(store, "runs.finish", &payload.to_string())
        });
    }
}

fn backend_actor_name(backend: MaviBackend) -> &'static str {
    match backend {
        MaviBackend::Claude => "claude",
        MaviBackend::Codex => "codex",
        MaviBackend::Acp => "acp",
    }
}

fn turn_checkpoints_enabled(config_dir: Option<&Path>) -> bool {
    match config_dir {
        Some(dir) => crate::tool_config::turn_checkpoint_settings_in(dir).enabled,
        None => crate::tool_config::turn_checkpoint_settings().enabled,
    }
}

/// Captures a canonical `refs/gitpulse/turns/` checkpoint and records its
/// ledger event when `turn_checkpoints.enabled` is true. Skips SSH targets and
/// does nothing when turn checkpoints are disabled.
pub(crate) fn capture_turn_checkpoint_if_enabled(
    target: &MaviTarget,
    session_id: &str,
    event: TurnEvent,
    label: Option<&str>,
    now_ms: u64,
    config_dir: Option<&Path>,
) -> Option<CaptureResult> {
    let MaviTarget::Local { root } = target else {
        return None;
    };
    if !turn_checkpoints_enabled(config_dir) {
        return None;
    }
    let cfg = CaptureConfig::production();
    let result = capture_turn_checkpoint(
        root,
        &CaptureRequest {
            event,
            session_id: Some(session_id),
            label,
        },
        &cfg,
    );
    ledger::record_turn_checkpoint_event(
        root,
        Some(session_id),
        result.event.as_str(),
        result.outcome.as_str(),
        result.reason.as_deref(),
        result.ref_name.as_deref(),
        result.head.as_deref(),
        &json!({
            "untracked_found": result.omissions.untracked_found,
            "untracked_admitted": result.omissions.untracked_admitted,
            "untracked_omitted": result.omissions.untracked_omitted(),
            "env_files": result.omissions.env_files,
            "secret_flagged": result.omissions.secret_flagged,
            "unreadable_or_special": result.omissions.unreadable_or_special,
            "too_large": result.omissions.too_large,
            "nested_repos": result.omissions.nested_repos,
            "tool_state": result.omissions.tool_state,
            "wholesale": result.omissions.wholesale,
            "wholesale_detail": result.omissions.wholesale_detail,
            "cap_files": result.omissions.cap_files,
        }),
        now_ms,
    );
    Some(result)
}

/// Enforces the canonical spend circuit breaker for a local Mavi session.
/// Returns `Some(reason)` when a cap trips or when an enabled breaker cannot
/// read spend state (fail-closed). Skips SSH targets.
pub(crate) fn spend_refusal(
    target: &MaviTarget,
    file_path: &str,
    session_id: &str,
    config_dir: Option<&Path>,
) -> Option<String> {
    let MaviTarget::Local { root } = target else {
        return None;
    };
    match config_dir {
        Some(dir) => crate::insights::spend::hook_refusal_for_target_in_dir(
            root,
            file_path,
            session_id,
            Some(dir),
        ),
        None => crate::insights::spend::hook_refusal_for_target(root, file_path, session_id),
    }
}

fn u64_at(obj: &Value, keys: &[&str]) -> u64 {
    for key in keys {
        if let Some(v) = obj.get(*key) {
            if let Some(u) = v.as_u64() {
                return u;
            }
            if let Some(f) = v.as_f64() {
                if f.is_finite() && f > 0.0 {
                    return f.round().clamp(0.0, u64::MAX as f64) as u64;
                }
            }
        }
    }
    0
}

fn extract_token_counts(obj: &Value) -> (u64, u64, u64, u64) {
    let input = u64_at(obj, &["input_tokens", "inputTokens", "input"]);
    let output = u64_at(obj, &["output_tokens", "outputTokens", "output"]);
    let cache_read = u64_at(
        obj,
        &[
            "cache_read_input_tokens",
            "cacheReadInputTokens",
            "cached_input_tokens",
            "cachedInputTokens",
            "cache_read",
        ],
    );
    let cache_creation = u64_at(
        obj,
        &[
            "cache_creation_input_tokens",
            "cacheCreationInputTokens",
            "cache_creation",
        ],
    );
    (input, output, cache_read, cache_creation)
}

/// Extracts token usage and USD delta from a Claude `result` line or a
/// `mavi_codex_usage` line.
pub(crate) fn extract_usage_sample(value: &Value, delta_cost_usd: Option<f64>) -> UsageSample {
    let usage_obj = value
        .get("usage")
        .or_else(|| value.pointer("/token_usage/last"))
        .or_else(|| value.pointer("/token_usage/total"))
        .or_else(|| value.get("token_usage"));
    let (input, output, cache_read, cache_creation) = usage_obj
        .filter(|v| v.is_object())
        .map(extract_token_counts)
        .unwrap_or((0, 0, 0, 0));
    UsageSample {
        input,
        output,
        cache_read,
        cache_creation,
        cost_usd: delta_cost_usd.filter(|c| c.is_finite() && *c > 0.0),
    }
}

/// Appends a canonical `session.usage` ledger row (`ingest::transcript::USAGE`)
/// for a local Mavi turn or Codex usage update. Skips SSH targets.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_usage(
    target: &MaviTarget,
    session_id: &str,
    backend: MaviBackend,
    model: Option<&str>,
    turn: u32,
    sample: UsageSample,
    now_ms: u64,
) -> Option<i64> {
    let MaviTarget::Local { root } = target else {
        return None;
    };
    if sample.is_empty() {
        return None;
    }
    let (anchor, worktree, resolved_task, stamp) = ledger::op_log_context(root, None, now_ms);
    let mut detail = json!({
        "source": "mavi",
        "backend": backend_actor_name(backend),
        "turn": turn,
        "usage": {
            "input": sample.input,
            "output": sample.output,
            "cache_read": sample.cache_read,
            "cache_creation": sample.cache_creation,
        },
    });
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        detail["model"] = json!(m);
    }
    if let Some(cost) = sample.cost_usd {
        detail["cost_usd"] = json!(cost);
    }
    let detail_json = serde_json::to_string(&detail).ok();
    ledger::record(Draft {
        repo_path: anchor,
        worktree_path: worktree,
        actor_kind: Some(ActorKind::Agent),
        actor_id: Some(backend_actor_name(backend).to_string()),
        session_id: Some(session_id.to_string()),
        task_id: resolved_task,
        action: crate::ingest::transcript::USAGE.to_string(),
        object: Some(format!("mavi:{session_id}:turn:{turn}")),
        outcome: Some(Outcome::Ok),
        detail_json,
        event_stamp: Some(stamp),
        ..Default::default()
    })
}

/// Checks Collision Radar (`insights::collision_for_path_memoized`) for
/// `rel_path` in a local worktree, records an `Observed` file claim via
/// `insights::claims::record_observed`, and returns a warning notice when a
/// collision with another worktree or another session/run is detected.
pub(crate) fn check_collision_and_claim(
    target: &MaviTarget,
    session_id: &str,
    rel_path: &str,
    now_ms: u64,
) -> Option<CollisionNotice> {
    let MaviTarget::Local { root } = target else {
        return None;
    };
    let trimmed = rel_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let memo = crate::insights::collision_for_path_memoized(root, trimmed);
    let other_claims = memo
        .risk
        .file_claims
        .iter()
        .filter(|claim| claim.session_id.as_deref() != Some(session_id))
        .count();
    let _ = crate::insights::claims::record_observed(
        Path::new(root),
        session_id,
        trimmed,
        root,
        now_ms,
    );
    if memo.risk.overlapping_files > 0 || !memo.risk.items.is_empty() || other_claims > 0 {
        let message = if memo.risk.overlapping_files > 0 && other_claims > 0 {
            format!(
                "Collision Radar: {trimmed} overlaps across {} worktree(s) and has {other_claims} active claim(s) from another session.",
                memo.risk.worktrees_involved.max(2)
            )
        } else if memo.risk.overlapping_files > 0 || !memo.risk.items.is_empty() {
            format!(
                "Collision Radar: {trimmed} already has uncommitted changes in another worktree."
            )
        } else {
            format!(
                "Collision Radar: {trimmed} is claimed by {other_claims} other active session(s)."
            )
        };
        return Some(CollisionNotice {
            path: trimmed.to_string(),
            worktrees_involved: memo.risk.worktrees_involved,
            overlapping_files: memo.risk.overlapping_files,
            other_claims,
            message,
        });
    }
    None
}

/// Releases all `Observed` file claims held by `session_id` on `files` in a
/// local worktree when the Mavi session exits.
pub(crate) fn release_claims(target: &MaviTarget, session_id: &str, files: &[String], now_ms: u64) {
    let MaviTarget::Local { root } = target else {
        return;
    };
    if files.is_empty() {
        return;
    }
    let _ =
        crate::insights::claims::release_file_claims(Path::new(root), &[session_id], files, now_ms);
}

/// Registers a local Mavi worktree session as an active run in `dc_store` so
/// `workbench::ci_watch` tracks CI on its `refs/heads/gitpulse/mavi-<slug>`
/// branch automatically.
pub(crate) fn register_local_run(
    workbench: &WorkbenchState,
    target: &MaviTarget,
    session_id: &str,
    backend: MaviBackend,
    mode: &str,
    started_at_ms: u64,
) -> Option<WorkbenchRunHandle> {
    let MaviTarget::Local { root } = target else {
        return None;
    };
    let local = intake::resolve(root).ok()?;
    let checkout = terminal_launch::checkout(root).ok()?;
    let run_id = format!("mavi-run-{session_id}");
    let task_id = format!("mavi-task-{session_id}");
    let owner_id = format!("mavi-host-{}", std::process::id());
    let provider = backend_actor_name(backend);
    let permission_mode = if mode.trim().is_empty() {
        "ask"
    } else {
        mode.trim()
    };
    let process_id = std::process::id().max(1);
    let process_start = format!("mavi-{started_at_ms}");

    let registered = workbench.with_store(|store| {
        let reg = intake::register(
            store,
            &local,
            &format!("repo-{session_id}"),
            &format!("mavi-repo-{session_id}"),
        )?;
        let repository = &reg["repository"];
        let repository_id = repository["id"].as_str().ok_or_else(|| {
            workbench::WorkbenchError::new("store_error", "Missing repository id.")
        })?;
        let repository_revision = repository["revision"].as_i64().unwrap_or(1);

        let task_resp = workbench::query(
            store,
            "items.put",
            &json!({
                "id": task_id,
                "request_id": format!("mavi-task-{session_id}"),
                "expected_revision": 0,
                "title": format!("Mavi session {session_id}"),
                "repository_ids": [repository_id],
                "primary_repository_id": repository_id,
            })
            .to_string(),
        )?;
        let source_revision = task_resp["item"]["revision"].as_i64().unwrap_or(1);

        let mut prepare = json!({
            "id": run_id,
            "request_id": format!("mavi-prepare-{session_id}"),
            "expected_revision": 0,
            "kind": "external_terminal",
            "task_id": task_id,
            "source_revision": source_revision,
            "repository_id": repository_id,
            "repository_revision": repository_revision,
            "provider": provider,
            "permission_mode": permission_mode,
            "cwd": checkout.cwd,
            "git_dir": checkout.git_dir,
            "git_common_dir": checkout.git_common_dir,
            "head_oid": checkout.head_oid,
            "max_active_runs": 64,
            "skip_checkout_occupancy": true,
        });
        if let Some(head_ref) = &checkout.head_ref {
            prepare["head_ref"] = json!(head_ref);
        }
        let prepared = workbench::query(store, "runs.prepare", &prepare.to_string())?;
        let prep_rev = prepared["item"]["revision"].as_i64().unwrap_or(1);

        let claimed = workbench::query(
            store,
            "runs.claim",
            &json!({
                "id": run_id,
                "request_id": format!("mavi-claim-{session_id}"),
                "expected_revision": prep_rev,
                "owner_id": owner_id,
                "session_id": session_id,
                "kind": "external_terminal",
            })
            .to_string(),
        )?;
        let claim_rev = claimed["item"]["revision"].as_i64().unwrap_or(2);

        workbench::query(
            store,
            "runs.started",
            &json!({
                "id": run_id,
                "request_id": format!("mavi-started-{session_id}"),
                "expected_revision": claim_rev,
                "owner_id": owner_id,
                "session_id": session_id,
                "process_id": process_id,
                "process_start": process_start,
            })
            .to_string(),
        )
    });

    match registered {
        Ok(_) => Some(WorkbenchRunHandle {
            workbench: workbench.clone(),
            run_id,
            owner_id,
            session_id: session_id.to_string(),
        }),
        Err(err) => {
            log::warn!(
                target: "mavi",
                "could not register Mavi workbench run for {session_id}: {}: {}",
                err.code,
                err.message
            );
            None
        }
    }
}
