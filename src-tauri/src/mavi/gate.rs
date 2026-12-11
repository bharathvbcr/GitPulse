//! Shared in-process command safety gate and durable ledger audit trail for Mavi.
//!
//! Every Mavi thread (Claude local/SSH, Codex, and ACP) evaluates pending shell
//! commands through the same three-stage safety pipeline used by Claude CLI
//! `PreToolUse` hooks:
//!
//! 1. [`crate::hooks::signal_guard::run`] — blocks destructive process signals
//!    that reach live agent sessions or GitPulse.
//! 2. [`crate::hooks::load_gate::judge_with_steward`] — enforces host-load and
//!    Manvi steward throttling.
//! 3. [`crate::hooks::judge_command`] — evaluates repository-scoped and global
//!    Manvi command policy rules (such as `command.force_push`).
//!
//! Every approval verdict (`allow`, `deny`, or `policy_blocked`) is appended to
//! the durable SQLite ledger via [`crate::ledger::record_outcome`].

use crate::harness::{self, ScopedVerdict};
use crate::hooks::{
    command_gate_decision, judge_command, load_gate, signal_guard, HookInput, HookOutput,
    PermissionDecision, PRE_TOOL_USE,
};
use crate::ledger::{self, ActorKind, Draft, Outcome, Recorded};
use serde_json::{json, Value};

/// Ledger action recorded for every Mavi tool approval evaluation or answer.
pub(crate) const MAVI_APPROVAL_ACTION: &str = "mavi.approval";

/// Outcome of evaluating a pending Mavi tool approval against the shared gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GateVerdict {
    Allow {
        notice: Option<String>,
        rule: Option<String>,
        verdict_json: Option<String>,
    },
    Block {
        rule: String,
        reason: String,
        verdict_json: Option<String>,
    },
}

#[cfg(test)]
impl GateVerdict {
    pub(crate) fn is_blocked(&self) -> bool {
        matches!(self, GateVerdict::Block { .. })
    }
}

/// Extracts a shell command line from a Mavi tool approval payload, if the tool
/// executes a command. Returns `None` for non-command tools (such as `Edit` or
/// `Read`) when no command field is present.
pub(crate) fn extract_command(tool_name: &str, input: &Value) -> Option<String> {
    let candidates = [
        input.get("command"),
        input.pointer("/raw_input/command"),
        input.pointer("/raw_input/cmd"),
        input.get("cmd"),
    ];
    for candidate in candidates.into_iter().flatten() {
        if let Some(cmd) = command_value_to_string(candidate) {
            return Some(cmd);
        }
    }
    if is_shell_tool(tool_name) {
        if let Some(summary) = input
            .get("summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(summary.to_owned());
        }
    }
    None
}

fn is_shell_tool(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "bash" | "sh" | "shell" | "execute" | "command" | "commandexecution" | "run_command"
    )
}

fn command_value_to_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Value::Array(items) => {
            let parts: Vec<&str> = items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            (!parts.is_empty()).then(|| parts.join(" "))
        }
        _ => None,
    }
}

/// Evaluates a Mavi tool approval payload against the shared safety gate.
///
/// Non-command tools (where [`extract_command`] returns `None`) pass through
/// as `GateVerdict::Allow`, while still being eligible for durable ledger
/// recording when answered.
pub(crate) fn evaluate_tool_approval(
    cwd: &str,
    session_id: &str,
    tool_name: &str,
    input: &Value,
) -> GateVerdict {
    let Some(command) = extract_command(tool_name, input) else {
        return GateVerdict::Allow {
            notice: None,
            rule: None,
            verdict_json: None,
        };
    };
    evaluate_command(cwd, session_id, &command)
}

/// Evaluates a shell command in-process using `signal_guard::run`,
/// `load_gate::judge_with_steward`, and `hooks::judge_command`.
pub(crate) fn evaluate_command(cwd: &str, session_id: &str, command: &str) -> GateVerdict {
    evaluate_command_with(
        cwd,
        session_id,
        command,
        |c, cmd| judge_command(harness::Lane::Hook, c, cmd),
        || load_gate::gather_live(cwd),
        || load_gate::live_steward_throttle(cwd),
    )
}

/// Injectable version of [`evaluate_command`] for hermetic unit tests.
pub(crate) fn evaluate_command_with(
    cwd: &str,
    session_id: &str,
    command: &str,
    judge: impl FnOnce(&str, &str) -> ScopedVerdict,
    gather: impl FnOnce() -> load_gate::Gathered,
    unclassified_steward: impl FnOnce() -> Option<crate::harness::steward::ActiveThrottleRecord>,
) -> GateVerdict {
    let input = HookInput {
        hook_event_name: PRE_TOOL_USE.to_string(),
        session_id: session_id.to_string(),
        cwd: cwd.to_string(),
        tool_name: "Bash".to_string(),
        command: command.to_string(),
        ..HookInput::default()
    };

    let guard = signal_guard::run(&input);
    if signal_guard::refuses(&guard) {
        let reason = refusal_reason(&guard, "command refused by signal guard");
        let rule = "command.signal_guard".to_string();
        let verdict_json = serde_json::to_string(&json!({
            "status": "blocked",
            "rule": rule,
            "reason": reason,
            "target": command,
        }))
        .ok();
        return GateVerdict::Block {
            rule,
            reason,
            verdict_json,
        };
    }

    let load = load_gate::judge_with_steward(&input, gather, unclassified_steward);
    let judged = judge(&input.cwd, &input.command);
    let gate = command_gate_decision(&judged);
    let combined = load_gate::fold(signal_guard::combine(guard, gate), load);

    let verdict_json = serde_json::to_string(&judged.verdict).ok();
    if is_refused(&combined) {
        let rule = if judged.verdict.blocks() && !judged.verdict.rule.trim().is_empty() {
            judged.verdict.rule.clone()
        } else if is_refused_message(&combined, "load") || is_refused_message(&combined, "steward")
        {
            "host.load_gate".to_string()
        } else {
            "command.policy".to_string()
        };
        let reason = refusal_reason(&combined, "command refused by GitPulse policy");
        return GateVerdict::Block {
            rule,
            reason,
            verdict_json,
        };
    }

    let rule = (!judged.verdict.rule.trim().is_empty()).then(|| judged.verdict.rule.clone());
    GateVerdict::Allow {
        notice: combined
            .system_message
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        rule,
        verdict_json,
    }
}

fn is_refused(output: &HookOutput) -> bool {
    output.hook_specific_output.as_ref().is_some_and(|s| {
        matches!(
            s.permission_decision,
            Some(PermissionDecision::Deny | PermissionDecision::Ask)
        )
    })
}

fn is_refused_message(output: &HookOutput, needle: &str) -> bool {
    output
        .hook_specific_output
        .as_ref()
        .and_then(|s| s.permission_decision_reason.as_deref())
        .is_some_and(|r| r.to_ascii_lowercase().contains(needle))
}

fn refusal_reason(output: &HookOutput, fallback: &str) -> String {
    let base = output
        .hook_specific_output
        .as_ref()
        .and_then(|s| s.permission_decision_reason.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let note = output
        .system_message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (base, note) {
        (Some(b), Some(n)) => format!("{b}\n{n}"),
        (Some(b), None) => b.to_string(),
        (None, Some(n)) => n.to_string(),
        (None, None) => fallback.to_string(),
    }
}

/// Durable audit record for a Mavi approval decision or policy block.
pub(crate) struct AuditEntry<'a> {
    pub repo_path: &'a str,
    pub thread_id: &'a str,
    pub backend: &'a str,
    pub request_id: &'a str,
    pub tool_name: &'a str,
    pub command: Option<&'a str>,
    /// `"allow"`, `"deny"`, or `"policy_blocked"`.
    pub verdict: &'a str,
    pub rule: Option<&'a str>,
    pub reason: Option<&'a str>,
    pub verdict_json: Option<&'a str>,
    pub by_human: bool,
}

/// Writes one durable row to the repository SQLite ledger via
/// [`crate::ledger::record_outcome`].
pub(crate) fn record_verdict(entry: AuditEntry<'_>) -> Recorded {
    let outcome = match entry.verdict {
        "allow" => Outcome::Ok,
        _ => Outcome::Blocked,
    };
    let actor_kind = if entry.by_human {
        ActorKind::Human
    } else {
        ActorKind::System
    };
    let actor_id = if entry.by_human {
        "mavi-user".to_string()
    } else {
        format!("mavi-gate:{}", entry.backend)
    };
    let detail_json = serde_json::to_string(&json!({
        "source": "mavi_gate",
        "thread_id": entry.thread_id,
        "backend": entry.backend,
        "request_id": entry.request_id,
        "tool_name": entry.tool_name,
        "verdict": entry.verdict,
        "rule": entry.rule,
        "reason": entry.reason.map(dc_redact::redact_secrets),
        "command": entry.command.map(dc_redact::redact_secrets),
    }))
    .ok();
    let draft = Draft {
        repo_path: entry.repo_path.to_string(),
        worktree_path: Some(entry.repo_path.to_string()),
        actor_kind: Some(actor_kind),
        actor_id: Some(actor_id),
        session_id: Some(entry.thread_id.to_string()),
        action: MAVI_APPROVAL_ACTION.to_string(),
        object: Some(entry.tool_name.to_string()),
        outcome: Some(outcome),
        verdict_json: entry.verdict_json.map(str::to_string),
        detail_json,
        ..Default::default()
    };
    ledger::record_outcome(draft, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{PolicyStatus, PolicyVerdict};
    use crate::procguard::LockedSpawn;

    fn force_push_verdict(command: &str) -> ScopedVerdict {
        ScopedVerdict {
            bound: true,
            unscoped: None,
            verdict: PolicyVerdict {
                status: PolicyStatus::Blocked,
                checked: true,
                target: command.to_string(),
                rule: "command.force_push".to_string(),
                severity: "hard".to_string(),
                reason: "Force pushes are not allowed.".to_string(),
                demoted: String::new(),
                grant_id: String::new(),
                granted_by: String::new(),
                widened: String::new(),
                degraded: Vec::new(),
                task_id: String::new(),
                detail: String::new(),
                detail_code: String::new(),
            },
        }
    }

    fn allowed_verdict(command: &str) -> ScopedVerdict {
        ScopedVerdict {
            bound: true,
            unscoped: None,
            verdict: PolicyVerdict {
                status: PolicyStatus::Allowed,
                checked: true,
                target: command.to_string(),
                rule: String::new(),
                severity: String::new(),
                reason: String::new(),
                demoted: String::new(),
                grant_id: String::new(),
                granted_by: String::new(),
                widened: String::new(),
                degraded: Vec::new(),
                task_id: String::new(),
                detail: String::new(),
                detail_code: String::new(),
            },
        }
    }

    #[test]
    fn extract_command_reads_claude_codex_and_acp_shapes() {
        assert_eq!(
            extract_command("Bash", &json!({ "command": "git push --force" })).as_deref(),
            Some("git push --force")
        );
        assert_eq!(
            extract_command("Bash", &json!({ "command": ["git", "push", "--force"] })).as_deref(),
            Some("git push --force")
        );
        assert_eq!(
            extract_command(
                "Bash",
                &json!({ "raw_input": { "command": "rm -rf /tmp/demo" } })
            )
            .as_deref(),
            Some("rm -rf /tmp/demo")
        );
        assert_eq!(
            extract_command("Edit", &json!({ "file_path": "src/main.rs" })),
            None
        );
    }

    #[test]
    fn evaluate_command_blocks_force_push_rule() {
        let verdict = evaluate_command_with(
            "/tmp",
            "mavi-thread-1",
            "git push --force origin main",
            |_, cmd| force_push_verdict(cmd),
            load_gate::Gathered::calm,
            || None,
        );
        match verdict {
            GateVerdict::Block { rule, reason, .. } => {
                assert_eq!(rule, "command.force_push");
                assert!(
                    reason.contains("Force pushes") || reason.contains("command.force_push"),
                    "unexpected reason: {reason}"
                );
            }
            other => panic!("expected policy block, got {other:?}"),
        }
    }

    #[test]
    fn evaluate_command_allows_safe_command() {
        let verdict = evaluate_command_with(
            "/tmp",
            "mavi-thread-2",
            "git status",
            |_, cmd| allowed_verdict(cmd),
            load_gate::Gathered::calm,
            || None,
        );
        assert!(!verdict.is_blocked(), "expected allow, got {verdict:?}");
    }

    #[test]
    fn record_verdict_writes_durable_ledger_rows_for_block_and_answers() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path();
        let mut command = std::process::Command::new("git");
        assert!(crate::test_support::pin_git(&mut command)
            .args(["init", "-q"])
            .current_dir(repo)
            .status_locked()
            .unwrap()
            .success());
        let repo_str = repo.to_string_lossy().into_owned();

        let blocked = record_verdict(AuditEntry {
            repo_path: &repo_str,
            thread_id: "mavi-100",
            backend: "codex",
            request_id: "req-1",
            tool_name: "Bash",
            command: Some("git push --force"),
            verdict: "policy_blocked",
            rule: Some("command.force_push"),
            reason: Some("Force pushes are not allowed."),
            verdict_json: Some(r#"{"rule":"command.force_push","status":"blocked"}"#),
            by_human: false,
        });
        assert!(matches!(blocked, Recorded::Appended(_)), "{blocked:?}");

        let allowed = record_verdict(AuditEntry {
            repo_path: &repo_str,
            thread_id: "mavi-100",
            backend: "claude",
            request_id: "req-2",
            tool_name: "Bash",
            command: Some("git status"),
            verdict: "allow",
            rule: None,
            reason: None,
            verdict_json: None,
            by_human: true,
        });
        assert!(matches!(allowed, Recorded::Appended(_)), "{allowed:?}");

        let rows = ledger::tail(&repo_str, 0, 10).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].action, MAVI_APPROVAL_ACTION);
        assert_eq!(rows[0].session_id.as_deref(), Some("mavi-100"));
        assert_eq!(rows[0].object.as_deref(), Some("Bash"));
        assert_eq!(rows[0].outcome, "blocked");
        assert!(rows[0]
            .detail_json
            .as_deref()
            .unwrap_or("")
            .contains("command.force_push"));
        assert_eq!(rows[1].outcome, "ok");
        assert!(rows[1]
            .detail_json
            .as_deref()
            .unwrap_or("")
            .contains("\"verdict\":\"allow\""));
    }
}
