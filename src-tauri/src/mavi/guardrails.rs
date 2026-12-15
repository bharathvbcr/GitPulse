//! Guardrail coordinator for local Mavi sessions.
//!
//! Centralizes Mavi's integration with the canonical safety subsystems without
//! duplicating any rule or algorithm:
//! - Turn checkpoints via [`crate::engine::turn_checkpoint::capture_turn_checkpoint`]
//!   and [`crate::ledger::record_turn_checkpoint_event`].
//! - Spend ledger persistence (`session.usage`, [`crate::ingest::transcript::USAGE`])
//!   and fail-closed spend circuit breaker checks via
//!   [`crate::insights::spend::hook_refusal_for_target`].
//! - Collision Radar checks via [`crate::insights::collision_for_path_memoized`]
//!   and claim tracking via [`crate::insights::claims::record_observed`] and
//!   [`crate::insights::claims::release_file_claims`].

use super::session::{now_ms, MaviBackend};
use super::worktree;
use crate::engine::turn_checkpoint::{
    capture_turn_checkpoint, CaptureConfig, CaptureRequest, TurnEvent,
};
use crate::ingest::transcript::USAGE as SESSION_USAGE_ACTION;
use crate::insights::{claims, collision_for_path_memoized, spend};
use crate::ledger::{self, ActorKind, Draft, Outcome};
use crate::tool_config;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Context for a local Mavi turn or tool action.
#[derive(Debug, Clone)]
pub(crate) struct TurnContext<'a> {
    pub session_id: &'a str,
    pub conversation_id: Option<&'a str>,
    pub backend: MaviBackend,
    pub root: &'a str,
    pub turn: u32,
    pub model: Option<&'a str>,
}

impl<'a> TurnContext<'a> {
    /// Canonical session identifier used for spend breakers, claims, and checkpoints.
    pub(crate) fn effective_session_id(&self) -> &'a str {
        self.conversation_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.session_id)
    }
}

/// Extracted token usage for a single turn or Codex usage update.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UsageSnapshot {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub model: Option<String>,
    pub cost_usd: Option<f64>,
}

impl UsageSnapshot {
    pub(crate) fn has_tokens(&self) -> bool {
        self.input_tokens > 0
            || self.output_tokens > 0
            || self.cache_read_tokens > 0
            || self.cache_creation_tokens > 0
    }
}

/// Structured refusal or collision warning emitted as `mavi_guardrail_refusal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GuardrailRefusal {
    /// `"spend_breaker"` or `"collision"`.
    pub kind: &'static str,
    pub reason: String,
    pub path: Option<String>,
    pub tool: Option<String>,
    /// True when the action already occurred (e.g. observed file edit) rather
    /// than being blocked pre-execution.
    pub advisory: bool,
}

impl GuardrailRefusal {
    pub(crate) fn to_event_payload(&self) -> Value {
        json!({
            "kind": self.kind,
            "reason": self.reason,
            "path": self.path,
            "tool": self.tool,
            "advisory": self.advisory,
            "at": now_ms(),
        })
    }
}

/// Injectable guardrail coordinator for [`super::session::Session`].
pub(crate) trait MaviGuardrailCoordinator: Send + Sync {
    /// Checks spend breakers before starting a turn. Returns `Some(refusal)` to block.
    fn check_before_turn(&self, ctx: &TurnContext<'_>) -> Option<GuardrailRefusal>;

    /// Captures a canonical turn checkpoint and records its ledger event when
    /// `turn_checkpoints.enabled` is true.
    fn capture_turn_checkpoint(&self, ctx: &TurnContext<'_>, event: TurnEvent);

    /// Persists a canonical `session.usage` ledger row.
    fn record_usage(&self, ctx: &TurnContext<'_>, usage: &UsageSnapshot);

    /// Checks spend breakers and Collision Radar before approving a tool call.
    /// Returns `Some(refusal)` to block approval.
    fn check_before_tool_approval(
        &self,
        ctx: &TurnContext<'_>,
        tool: &str,
        input: &Value,
    ) -> Option<GuardrailRefusal>;

    /// Runs Collision Radar on an observed file edit and records an `Observed`
    /// claim in `file-claims.jsonl`. Returns an advisory refusal if another
    /// session holds a colliding edit.
    fn on_file_edit(&self, ctx: &TurnContext<'_>, file_path: &str) -> Option<GuardrailRefusal>;

    /// Releases all file claims held by this session on exit.
    fn release_claims(
        &self,
        root: &str,
        session_id: &str,
        conversation_id: Option<&str>,
        touched: &[String],
    );
}

/// Production [`MaviGuardrailCoordinator`] delegating to the canonical
/// `turn_checkpoint`, `ledger`, `insights::spend`, `insights::collision_memo`,
/// and `insights::claims` modules.
#[derive(Default)]
pub(crate) struct DefaultMaviGuardrailCoordinator {
    /// Optional override for the spend breaker config directory (tests only).
    config_dir: Option<PathBuf>,
    /// Optional override for `turn_checkpoints.enabled` (tests only).
    turn_checkpoints_override: Option<bool>,
}

impl DefaultMaviGuardrailCoordinator {
    pub(crate) fn shared() -> Arc<dyn MaviGuardrailCoordinator> {
        Arc::new(Self::default())
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        config_dir: Option<PathBuf>,
        turn_checkpoints_override: Option<bool>,
    ) -> Arc<dyn MaviGuardrailCoordinator> {
        Arc::new(Self {
            config_dir,
            turn_checkpoints_override,
        })
    }

    fn turn_checkpoints_enabled(&self) -> bool {
        self.turn_checkpoints_override
            .unwrap_or_else(|| tool_config::turn_checkpoint_settings().enabled)
    }

    fn check_spend(&self, root: &str, file_path: &str, session_id: &str) -> Option<String> {
        match &self.config_dir {
            Some(dir) => spend::hook_refusal_for_target_in_dir(
                root,
                file_path,
                session_id,
                Some(dir.as_path()),
            ),
            None => spend::hook_refusal_for_target(root, file_path, session_id),
        }
    }

    fn check_collision(
        &self,
        root: &str,
        file_path: &str,
        session_id: &str,
        tool: Option<&str>,
        advisory: bool,
    ) -> Option<GuardrailRefusal> {
        let rel = worktree::relative_text(root, file_path).unwrap_or_else(|| file_path.to_owned());
        if rel.trim().is_empty() {
            return None;
        }
        let memo = collision_for_path_memoized(root, &rel);
        let risk = &memo.risk;
        let wanted = claims::normalize_rel(&rel).unwrap_or_else(|_| rel.clone());
        let sidecar_claims = claims::read_unified(Path::new(root), now_ms())
            .map(|read| read.rows)
            .unwrap_or_default();
        let other_claim = risk
            .file_claims
            .iter()
            .chain(sidecar_claims.iter())
            .find(|claim| {
                let path_matches = claim.path == wanted || claim.path == rel;
                if !path_matches {
                    return false;
                }
                let same_session = claim.session_id.as_deref().is_some_and(|s| s == session_id);
                let same_worktree = claim.worktree == root;
                !same_session && (!same_worktree || claim.session_id.is_some())
            });
        if risk.overlapping_files > 0
            || !risk.items.is_empty()
            || risk.shared_worktree_files > 0
            || !risk.shared_worktrees.is_empty()
            || other_claim.is_some()
        {
            let detail = if let Some(item) = risk.items.first() {
                format!(
                    "Collision Radar detected concurrent edits to '{}' across {} worktree(s).",
                    item.path,
                    item.worktrees.len().max(2)
                )
            } else if let Some(claim) = other_claim {
                let holder = claim
                    .session_id
                    .as_deref()
                    .or(claim.run_id.as_deref())
                    .unwrap_or("another session");
                format!(
                    "Collision Radar detected an active file claim on '{}' held by {} ({}).",
                    claim.path, holder, claim.worktree
                )
            } else {
                format!(
                    "Collision Radar detected concurrent edits to '{}' in another active session.",
                    rel
                )
            };
            return Some(GuardrailRefusal {
                kind: "collision",
                reason: detail,
                path: Some(rel),
                tool: tool.map(str::to_owned),
                advisory,
            });
        }
        None
    }
}

impl MaviGuardrailCoordinator for DefaultMaviGuardrailCoordinator {
    fn check_before_turn(&self, ctx: &TurnContext<'_>) -> Option<GuardrailRefusal> {
        let sid = ctx.effective_session_id();
        self.check_spend(ctx.root, "", sid)
            .map(|reason| GuardrailRefusal {
                kind: "spend_breaker",
                reason,
                path: None,
                tool: None,
                advisory: false,
            })
    }

    fn capture_turn_checkpoint(&self, ctx: &TurnContext<'_>, event: TurnEvent) {
        if !self.turn_checkpoints_enabled() {
            return;
        }
        let sid = ctx.effective_session_id();
        let label = format!("mavi-turn-{}", ctx.turn);
        let cfg = CaptureConfig::production();
        let result = capture_turn_checkpoint(
            ctx.root,
            &CaptureRequest {
                event,
                session_id: Some(sid),
                label: Some(&label),
            },
            &cfg,
        );
        ledger::record_turn_checkpoint_event(
            ctx.root,
            Some(sid),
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
                "cap_bytes": result.omissions.cap_bytes,
                "found_bytes": result.omissions.found_bytes,
                "pruned": result.pruned,
                "prune_error": result.prune_error,
            }),
            cfg.now_ms,
        );
    }

    fn record_usage(&self, ctx: &TurnContext<'_>, usage: &UsageSnapshot) {
        if !usage.has_tokens() {
            return;
        }
        let sid = ctx.effective_session_id();
        let model = usage
            .model
            .as_deref()
            .or(ctx.model)
            .map(str::trim)
            .filter(|m| !m.is_empty());
        let actor_id = match ctx.backend {
            MaviBackend::Claude => "claude",
            MaviBackend::Codex => "codex",
            MaviBackend::Acp => "mavi",
        };
        let mut detail = json!({
            "source": "mavi",
            "usage": {
                "input": usage.input_tokens,
                "output": usage.output_tokens,
                "cache_read": usage.cache_read_tokens,
                "cache_creation": usage.cache_creation_tokens,
            }
        });
        if let Some(m) = model {
            detail["model"] = json!(m);
        }
        if let Some(cost) = usage.cost_usd.filter(|c| c.is_finite() && *c >= 0.0) {
            detail["cost_usd"] = json!(cost);
        }
        let _ = ledger::record(Draft {
            repo_path: ctx.root.to_owned(),
            worktree_path: Some(ctx.root.to_owned()),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some(actor_id.to_owned()),
            session_id: Some(sid.to_owned()),
            action: SESSION_USAGE_ACTION.to_owned(),
            object: model.map(str::to_owned),
            outcome: Some(Outcome::Ok),
            detail_json: Some(detail.to_string()),
            ..Default::default()
        });
    }

    fn check_before_tool_approval(
        &self,
        ctx: &TurnContext<'_>,
        tool: &str,
        input: &Value,
    ) -> Option<GuardrailRefusal> {
        let sid = ctx.effective_session_id();
        let target_path = extract_tool_file_path(input).unwrap_or("");
        if let Some(reason) = self.check_spend(ctx.root, target_path, sid) {
            return Some(GuardrailRefusal {
                kind: "spend_breaker",
                reason,
                path: (!target_path.is_empty()).then(|| target_path.to_owned()),
                tool: Some(tool.to_owned()),
                advisory: false,
            });
        }
        if is_mutating_file_tool(tool) && !target_path.is_empty() {
            if let Some(refusal) =
                self.check_collision(ctx.root, target_path, sid, Some(tool), false)
            {
                return Some(refusal);
            }
            let rel = worktree::relative_text(ctx.root, target_path)
                .unwrap_or_else(|| target_path.to_owned());
            if !rel.trim().is_empty() {
                let _ = claims::record_observed(Path::new(ctx.root), sid, &rel, ctx.root, now_ms());
            }
        }
        None
    }

    fn on_file_edit(&self, ctx: &TurnContext<'_>, file_path: &str) -> Option<GuardrailRefusal> {
        let sid = ctx.effective_session_id();
        let rel =
            worktree::relative_text(ctx.root, file_path).unwrap_or_else(|| file_path.to_owned());
        if rel.trim().is_empty() {
            return None;
        }
        let collision = self.check_collision(ctx.root, &rel, sid, None, true);
        let _ = claims::record_observed(Path::new(ctx.root), sid, &rel, ctx.root, now_ms());
        collision
    }

    fn release_claims(
        &self,
        root: &str,
        session_id: &str,
        conversation_id: Option<&str>,
        touched: &[String],
    ) {
        if touched.is_empty() {
            return;
        }
        let mut holders: Vec<&str> = Vec::with_capacity(2);
        if !session_id.trim().is_empty() {
            holders.push(session_id.trim());
        }
        if let Some(conv) = conversation_id.map(str::trim).filter(|s| !s.is_empty()) {
            if !holders.contains(&conv) {
                holders.push(conv);
            }
        }
        let _ = claims::release_file_claims(Path::new(root), &holders, touched, now_ms());
    }
}

pub(crate) fn is_mutating_file_tool(tool: &str) -> bool {
    matches!(
        tool,
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "apply_patch"
    )
}

pub(crate) fn extract_tool_file_path(input: &Value) -> Option<&str> {
    input
        .get("file_path")
        .or_else(|| input.get("notebook_path"))
        .or_else(|| input.get("path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn token_u64(val: &Value) -> u64 {
    if let Some(u) = val.as_u64() {
        return u;
    }
    if let Some(f) = val.as_f64() {
        if f.is_finite() && f > 0.0 {
            return f.ceil().clamp(0.0, u64::MAX as f64) as u64;
        }
    }
    0
}

fn read_usage_obj(obj: &Value) -> (u64, u64, u64, u64) {
    let input = obj
        .get("input_tokens")
        .or_else(|| obj.get("inputTokens"))
        .or_else(|| obj.get("input"))
        .map(token_u64)
        .unwrap_or(0);
    let output = obj
        .get("output_tokens")
        .or_else(|| obj.get("outputTokens"))
        .or_else(|| obj.get("output"))
        .map(token_u64)
        .unwrap_or(0);
    let cache_read = obj
        .get("cache_read_input_tokens")
        .or_else(|| obj.get("cacheReadInputTokens"))
        .or_else(|| obj.get("cached_input_tokens"))
        .or_else(|| obj.get("cachedInputTokens"))
        .or_else(|| obj.get("cache_read"))
        .map(token_u64)
        .unwrap_or(0);
    let cache_creation = obj
        .get("cache_creation_input_tokens")
        .or_else(|| obj.get("cacheCreationInputTokens"))
        .or_else(|| obj.get("cache_creation"))
        .map(token_u64)
        .unwrap_or(0);
    (input, output, cache_read, cache_creation)
}

/// Extracts token usage from a Claude `result` line (`Signal::TurnEnded`).
pub(crate) fn usage_from_turn_result(value: &Value) -> Option<UsageSnapshot> {
    let cost_usd = value.get("total_cost_usd").and_then(Value::as_f64);
    let mut model = value
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    if let Some(usage) = value.get("usage") {
        let (input, output, cache_read, cache_creation) = read_usage_obj(usage);
        let snap = UsageSnapshot {
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache_read,
            cache_creation_tokens: cache_creation,
            model: model.clone(),
            cost_usd,
        };
        if snap.has_tokens() {
            return Some(snap);
        }
    }

    if let Some(map) = value.get("modelUsage").and_then(Value::as_object) {
        let mut input = 0u64;
        let mut output = 0u64;
        let mut cache_read = 0u64;
        let mut cache_creation = 0u64;
        for (model_name, entry) in map {
            if model.is_none() && !model_name.trim().is_empty() {
                model = Some(model_name.clone());
            }
            let (i, o, cr, cc) = read_usage_obj(entry);
            input = input.saturating_add(i);
            output = output.saturating_add(o);
            cache_read = cache_read.saturating_add(cr);
            cache_creation = cache_creation.saturating_add(cc);
        }
        let snap = UsageSnapshot {
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cache_read,
            cache_creation_tokens: cache_creation,
            model,
            cost_usd,
        };
        if snap.has_tokens() {
            return Some(snap);
        }
    }

    None
}

/// Extracts token usage from a `mavi_codex_usage` line.
pub(crate) fn usage_from_codex_line(value: &Value) -> Option<UsageSnapshot> {
    let cost_usd = value.get("cost_usd").and_then(Value::as_f64);
    let raw = value.get("token_usage")?;
    let target = raw
        .get("last")
        .or_else(|| raw.get("last_token_usage"))
        .or_else(|| raw.get("total"))
        .or_else(|| raw.get("total_token_usage"))
        .unwrap_or(raw);
    let (input, output, cache_read, cache_creation) = read_usage_obj(target);
    let model = raw
        .get("model")
        .or_else(|| value.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let snap = UsageSnapshot {
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: cache_read,
        cache_creation_tokens: cache_creation,
        model,
        cost_usd,
    };
    snap.has_tokens().then_some(snap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::turn_checkpoint::list_turn_checkpoints;
    use crate::insights::spend::{save_breaker_config_in_dir, SpendBreakerConfig};
    use std::sync::Mutex;

    fn init_repo() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        crate::test_support::git_in(dir.path(), &["init", "-q"]);
        crate::test_support::git_in(dir.path(), &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(dir.path(), &["config", "user.name", "Test User"]);
        std::fs::write(dir.path().join("hello.txt"), "initial\n").unwrap();
        crate::test_support::git_in(dir.path(), &["add", "hello.txt"]);
        crate::test_support::git_in(dir.path(), &["commit", "-q", "-m", "init"]);
        crate::test_support::trust_repo(dir.path());
        let root = dir
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        (dir, root)
    }

    #[test]
    fn real_coordinator_captures_turn_checkpoints_at_start_and_end_when_enabled() {
        let (_dir, root) = init_repo();
        let coord = DefaultMaviGuardrailCoordinator::for_test(None, Some(true));
        let ctx = TurnContext {
            session_id: "mavi-test-1",
            conversation_id: None,
            backend: MaviBackend::Claude,
            root: &root,
            turn: 1,
            model: Some("claude-sonnet-4-6"),
        };

        coord.capture_turn_checkpoint(&ctx, TurnEvent::TurnStart);
        std::fs::write(Path::new(&root).join("hello.txt"), "edited\n").unwrap();
        coord.capture_turn_checkpoint(&ctx, TurnEvent::TurnEnd);

        let listed = list_turn_checkpoints(&root, 10).expect("list checkpoints");
        assert!(
            listed.entries.len() >= 2,
            "expected start and end checkpoints, got {}",
            listed.entries.len()
        );
    }

    #[test]
    fn real_coordinator_records_session_usage_and_trips_spend_breaker() {
        let (_dir, root) = init_repo();
        let cfg_dir = tempfile::tempdir().unwrap();
        save_breaker_config_in_dir(
            cfg_dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(0.50),
                session_cap_usd: Some(0.25),
            },
        )
        .unwrap();

        let coord = DefaultMaviGuardrailCoordinator::for_test(
            Some(cfg_dir.path().to_path_buf()),
            Some(false),
        );
        let ctx = TurnContext {
            session_id: "mavi-spend-1",
            conversation_id: None,
            backend: MaviBackend::Claude,
            root: &root,
            turn: 1,
            model: Some("claude-sonnet-4-6"),
        };

        assert!(coord.check_before_turn(&ctx).is_none());

        // Persist a usage snapshot that exceeds both caps.
        coord.record_usage(
            &ctx,
            &UsageSnapshot {
                input_tokens: 200_000,
                output_tokens: 50_000,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                model: Some("claude-sonnet-4-6".into()),
                cost_usd: Some(1.35),
            },
        );

        let turn_refusal = coord
            .check_before_turn(&ctx)
            .expect("spend breaker must block turn after cap exceeded");
        assert_eq!(turn_refusal.kind, "spend_breaker");
        assert!(
            turn_refusal.reason.contains("spend_breaker_tripped"),
            "{}",
            turn_refusal.reason
        );

        let tool_refusal = coord
            .check_before_tool_approval(
                &ctx,
                "Edit",
                &json!({ "file_path": format!("{root}/hello.txt") }),
            )
            .expect("spend breaker must block tool approval");
        assert_eq!(tool_refusal.kind, "spend_breaker");
    }

    #[test]
    fn real_coordinator_detects_collision_records_observed_claim_and_releases_on_exit() {
        let (_dir, root) = init_repo();
        let coord = DefaultMaviGuardrailCoordinator::for_test(None, Some(false));
        let ctx = TurnContext {
            session_id: "mavi-sess-a",
            conversation_id: None,
            backend: MaviBackend::Claude,
            root: &root,
            turn: 1,
            model: None,
        };

        // No collision initially; checking before tool approval records an Observed claim.
        assert!(coord
            .check_before_tool_approval(&ctx, "Edit", &json!({ "file_path": "hello.txt" }))
            .is_none());

        // A second session editing the same file sees the collision!
        let other_ctx = TurnContext {
            session_id: "mavi-sess-b",
            conversation_id: None,
            backend: MaviBackend::Codex,
            root: &root,
            turn: 1,
            model: None,
        };
        let refusal = coord
            .check_before_tool_approval(&other_ctx, "Edit", &json!({ "file_path": "hello.txt" }))
            .expect("second session must see collision on claimed file");
        assert_eq!(refusal.kind, "collision");
        assert_eq!(refusal.path.as_deref(), Some("hello.txt"));

        // Releasing session A's claims clears the collision for session B.
        coord.release_claims(&root, "mavi-sess-a", None, &["hello.txt".to_string()]);
        assert!(coord
            .check_before_tool_approval(&other_ctx, "Edit", &json!({ "file_path": "hello.txt" }))
            .is_none());
    }

    #[test]
    fn extracts_usage_from_claude_result_and_codex_usage_lines() {
        let claude = json!({
            "type": "result",
            "subtype": "success",
            "total_cost_usd": 0.12,
            "usage": {
                "input_tokens": 1200,
                "output_tokens": 300,
                "cache_read_input_tokens": 500,
                "cache_creation_input_tokens": 100
            }
        });
        let snap = usage_from_turn_result(&claude).expect("claude usage");
        assert_eq!(snap.input_tokens, 1200);
        assert_eq!(snap.output_tokens, 300);
        assert_eq!(snap.cache_read_tokens, 500);
        assert_eq!(snap.cache_creation_tokens, 100);

        let codex = json!({
            "type": "mavi_codex_usage",
            "cost_usd": 0.05,
            "token_usage": {
                "last": {
                    "input_tokens": 800,
                    "output_tokens": 150,
                    "cached_input_tokens": 200
                }
            }
        });
        let snap = usage_from_codex_line(&codex).expect("codex usage");
        assert_eq!(snap.input_tokens, 800);
        assert_eq!(snap.output_tokens, 150);
        assert_eq!(snap.cache_read_tokens, 200);
    }

    /// Mock coordinator verifying trait ergonomics for Session tests.
    #[derive(Default)]
    pub(crate) struct RecordingCoordinator {
        pub events: Mutex<Vec<String>>,
        pub block_turn: Mutex<Option<GuardrailRefusal>>,
        pub block_tool: Mutex<Option<GuardrailRefusal>>,
    }

    impl MaviGuardrailCoordinator for RecordingCoordinator {
        fn check_before_turn(&self, _ctx: &TurnContext<'_>) -> Option<GuardrailRefusal> {
            self.events.lock().unwrap().push("check_before_turn".into());
            self.block_turn.lock().unwrap().clone()
        }

        fn capture_turn_checkpoint(&self, _ctx: &TurnContext<'_>, event: TurnEvent) {
            self.events
                .lock()
                .unwrap()
                .push(format!("checkpoint:{}", event.as_str()));
        }

        fn record_usage(&self, _ctx: &TurnContext<'_>, usage: &UsageSnapshot) {
            self.events.lock().unwrap().push(format!(
                "usage:{}:{}",
                usage.input_tokens, usage.output_tokens
            ));
        }

        fn check_before_tool_approval(
            &self,
            _ctx: &TurnContext<'_>,
            tool: &str,
            _input: &Value,
        ) -> Option<GuardrailRefusal> {
            self.events
                .lock()
                .unwrap()
                .push(format!("check_tool:{tool}"));
            self.block_tool.lock().unwrap().clone()
        }

        fn on_file_edit(
            &self,
            _ctx: &TurnContext<'_>,
            file_path: &str,
        ) -> Option<GuardrailRefusal> {
            self.events
                .lock()
                .unwrap()
                .push(format!("file_edit:{file_path}"));
            None
        }

        fn release_claims(
            &self,
            _root: &str,
            _session_id: &str,
            _conversation_id: Option<&str>,
            touched: &[String],
        ) {
            self.events
                .lock()
                .unwrap()
                .push(format!("release:{}", touched.len()));
        }
    }
}
