//! Manvi policy gate shim for Mavi permission requests.
//!
//! Every local Mavi thread — regardless of backend (`Claude`, `Codex`, or
//! `Acp`) — funnels tool approval prompts through `Signal::PermissionRequest`
//! and `Session::answer`. Evaluating `Bash` commands and file writes here on
//! `Lane::Hook` gives Codex and ACP threads the exact same 8-status Manvi
//! policy guarantees that Claude Code hooks enforce, while failing closed on
//! hard blocks and `gate_failed()` sidecar errors.

use crate::harness::{self, policy, Lane, PolicyStatus, PolicyVerdict};
use serde_json::Value;

/// What a Mavi permission request asks to execute or write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GateTarget {
    /// A shell command (`Bash` on Claude, command execution on Codex/ACP).
    Command(String),
    /// One or more file write targets (`Edit`, `Write`, `MultiEdit`,
    /// `NotebookEdit`, or Codex/ACP file change approvals).
    Files {
        paths: Vec<String>,
        op: &'static str,
    },
    /// Tools that do not execute shell commands or write files (e.g.
    /// `AskUserQuestion`, read-only tools).
    None,
}

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn command_from_value(value: Option<&Value>) -> Option<String> {
    let value = value?;
    if let Some(s) = value.as_str() {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    if let Some(arr) = value.as_array() {
        let parts: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
        if !parts.is_empty() {
            return Some(policy::render_command(&parts));
        }
    }
    None
}

fn push_unique(out: &mut Vec<String>, path: String) {
    if !path.is_empty() && !out.contains(&path) {
        out.push(path);
    }
}

fn extract_file_paths(input: &Value) -> Vec<String> {
    let mut paths = Vec::new();
    for key in ["file_path", "notebook_path", "path", "target_path"] {
        if let Some(p) = non_empty_str(input.get(key)) {
            push_unique(&mut paths, p);
        }
    }
    if let Some(raw) = input.get("raw_input") {
        for key in ["file_path", "notebook_path", "path", "target_path"] {
            if let Some(p) = non_empty_str(raw.get(key)) {
                push_unique(&mut paths, p);
            }
        }
    }
    if let Some(changes) = input.get("changes") {
        if let Some(map) = changes.as_object() {
            for key in map.keys() {
                let trimmed = key.trim();
                if !trimmed.is_empty() {
                    push_unique(&mut paths, trimmed.to_owned());
                }
            }
        } else if let Some(list) = changes.as_array() {
            for item in list {
                if let Some(p) =
                    non_empty_str(item.get("path")).or_else(|| non_empty_str(item.get("file_path")))
                {
                    push_unique(&mut paths, p);
                }
            }
        }
    }
    paths
}

/// Classifies a `can_use_tool` permission request from Claude, Codex, or ACP.
pub(crate) fn classify_permission_request(tool: &str, input: &Value) -> GateTarget {
    if tool == super::wire::ASK_TOOL {
        return GateTarget::None;
    }
    match tool {
        "Bash" => {
            let cmd = command_from_value(input.get("command"))
                .or_else(|| command_from_value(input.pointer("/raw_input/command")))
                .or_else(|| command_from_value(input.pointer("/raw_input/cmd")))
                .or_else(|| non_empty_str(input.get("summary")))
                .or_else(|| non_empty_str(input.get("title")));
            match cmd {
                Some(command) => GateTarget::Command(command),
                None => GateTarget::None,
            }
        }
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
            let paths = extract_file_paths(input);
            if paths.is_empty() {
                GateTarget::None
            } else {
                let op = if tool == "Write" { "write" } else { "modify" };
                GateTarget::Files { paths, op }
            }
        }
        _ => GateTarget::None,
    }
}

/// Evaluates one local Mavi permission request against Manvi on `Lane::Hook`.
///
/// Returns `None` for tools that neither run a shell command nor write a file.
pub(crate) fn evaluate_permission_request(
    root: &str,
    tool: &str,
    input: &Value,
) -> Option<PolicyVerdict> {
    match classify_permission_request(tool, input) {
        GateTarget::None => None,
        GateTarget::Command(command) => {
            Some(harness::check_command_in_scope(Lane::Hook, root, &command).verdict)
        }
        GateTarget::Files { paths, op } => {
            let mut worst: Option<PolicyVerdict> = None;
            for path in paths {
                let verdict = evaluate_file(root, &path, op);
                if should_refuse(&verdict) {
                    return Some(verdict);
                }
                if worst
                    .as_ref()
                    .is_none_or(|prev| status_rank(&verdict) > status_rank(prev))
                {
                    worst = Some(verdict);
                }
            }
            worst
        }
    }
}

fn evaluate_file(root: &str, path: &str, op: &str) -> PolicyVerdict {
    match harness::check_file_in_scope_on(Lane::Hook, root, path, op) {
        harness::FileScopeCheck::Judged(scoped) => scoped.verdict,
        harness::FileScopeCheck::Unbound { .. } => {
            policy::check_file_on(Lane::Hook, root, path, op, None)
        }
    }
}

fn status_rank(verdict: &PolicyVerdict) -> u8 {
    if verdict.blocks() {
        return 8;
    }
    if verdict.gate_failed() {
        return 7;
    }
    match verdict.status {
        PolicyStatus::Blocked => 8,
        PolicyStatus::Warned => 6,
        PolicyStatus::Degraded => 5,
        PolicyStatus::Widened => 4,
        PolicyStatus::Demoted => 3,
        PolicyStatus::Granted => 2,
        PolicyStatus::Unchecked => 1,
        PolicyStatus::Allowed => 0,
    }
}

/// True when `Session::answer` must refuse `Decision::Allow` and the host must
/// auto-deny the permission request.
///
/// `Unchecked` with `detail_code == "not_installed"` is intentionally *not*
/// refused so users without `manvi` installed can still approve manually while
/// seeing an explicit `Unchecked` badge.
pub(crate) fn should_refuse(verdict: &PolicyVerdict) -> bool {
    verdict.blocks() || verdict.gate_failed()
}

/// Human-readable refusal reason sent back to the agent and logged in the
/// timeline when Manvi refuses a permission request or fails closed.
pub(crate) fn refusal_message(verdict: &PolicyVerdict) -> String {
    if verdict.gate_failed() {
        let code = if verdict.detail_code.is_empty() {
            "unknown"
        } else {
            &verdict.detail_code
        };
        if verdict.detail.is_empty() {
            format!("Manvi policy gate failed closed [{code}]: Waylode refused this tool call.")
        } else {
            format!(
                "Manvi policy gate failed closed [{code}]: {}",
                verdict.detail
            )
        }
    } else if !verdict.rule.is_empty() && !verdict.reason.is_empty() {
        format!(
            "Blocked by Manvi policy rule {}: {}",
            verdict.rule, verdict.reason
        )
    } else if !verdict.rule.is_empty() {
        format!("Blocked by Manvi policy rule {}.", verdict.rule)
    } else if !verdict.reason.is_empty() {
        format!("Blocked by Manvi policy: {}", verdict.reason)
    } else {
        "Blocked by Manvi policy.".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_verdict(status: PolicyStatus) -> PolicyVerdict {
        PolicyVerdict {
            status,
            checked: status != PolicyStatus::Unchecked,
            target: "git push --force".into(),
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
        }
    }

    #[test]
    fn classifies_claude_codex_and_acp_permission_requests() {
        // Claude Bash
        assert_eq!(
            classify_permission_request("Bash", &json!({"command": "git push origin main"})),
            GateTarget::Command("git push origin main".into())
        );
        // Codex command array
        assert_eq!(
            classify_permission_request(
                "Bash",
                &json!({"command": ["git", "commit", "-m", "hi there"]})
            ),
            GateTarget::Command("git commit -m 'hi there'".into())
        );
        // ACP execute with raw_input
        assert_eq!(
            classify_permission_request(
                "Bash",
                &json!({"title": "run", "raw_input": {"command": "rm -rf /tmp/x"}})
            ),
            GateTarget::Command("rm -rf /tmp/x".into())
        );
        // Claude Edit
        assert_eq!(
            classify_permission_request("Edit", &json!({"file_path": "src/main.rs"})),
            GateTarget::Files {
                paths: vec!["src/main.rs".into()],
                op: "modify",
            }
        );
        // Claude Write
        assert_eq!(
            classify_permission_request("Write", &json!({"file_path": "src/new.rs"})),
            GateTarget::Files {
                paths: vec!["src/new.rs".into()],
                op: "write",
            }
        );
        // Codex fileChange approval with changes map
        assert_eq!(
            classify_permission_request(
                "Edit",
                &json!({"changes": {"src/a.rs": {"type": "update"}}})
            ),
            GateTarget::Files {
                paths: vec!["src/a.rs".into()],
                op: "modify",
            }
        );
        // ACP edit with raw_input path
        assert_eq!(
            classify_permission_request("Edit", &json!({"raw_input": {"path": "docs/MAVI.md"}})),
            GateTarget::Files {
                paths: vec!["docs/MAVI.md".into()],
                op: "modify",
            }
        );
        // AskUserQuestion is never gated
        assert_eq!(
            classify_permission_request("AskUserQuestion", &json!({"questions": []})),
            GateTarget::None
        );
    }

    #[test]
    fn refusal_rules_preserve_all_eight_statuses_and_distinguish_not_installed() {
        for status in [
            PolicyStatus::Allowed,
            PolicyStatus::Demoted,
            PolicyStatus::Granted,
            PolicyStatus::Widened,
            PolicyStatus::Degraded,
            PolicyStatus::Warned,
        ] {
            let v = sample_verdict(status);
            assert!(!should_refuse(&v), "{status:?} must not refuse");
        }

        let mut blocked = sample_verdict(PolicyStatus::Blocked);
        blocked.rule = "command.force_push".into();
        blocked.severity = "hard".into();
        blocked.reason = "Force push to main is forbidden.".into();
        assert!(should_refuse(&blocked));
        assert!(refusal_message(&blocked).contains("command.force_push"));

        let mut not_installed = sample_verdict(PolicyStatus::Unchecked);
        not_installed.detail_code = "not_installed".into();
        not_installed.detail = "manvi binary not found".into();
        assert!(!not_installed.gate_failed());
        assert!(
            !should_refuse(&not_installed),
            "absent manvi must remain manually answerable"
        );

        let mut timeout = sample_verdict(PolicyStatus::Unchecked);
        timeout.detail_code = "timeout".into();
        timeout.detail = "sidecar timed out".into();
        assert!(timeout.gate_failed());
        assert!(should_refuse(&timeout), "gate_failed() must fail closed");
        assert!(refusal_message(&timeout).contains("timeout"));
    }
}
