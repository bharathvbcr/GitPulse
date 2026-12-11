//! Pull request mutation guard for `waylode-hook command-gate`.
//!
//! Blocks unapproved raw `gh pr merge` and `gh pr close` shell commands when no
//! explicit approval token (`WAYLODE_PR_APPROVAL_RECEIPT` and
//! `WAYLODE_PR_PLAN_HASH`) is present, and unconditionally blocks `--admin`
//! branch-protection bypasses. Approved plan executions via
//! `waylode-worktree pr apply` or explicitly token-authorized commands pass.

use super::{HookInput, HookOutput, HookSpecificOutput, PermissionDecision, PRE_TOOL_USE};
use std::collections::HashMap;

pub const APPROVAL_RECEIPT_ENV: &str = "WAYLODE_PR_APPROVAL_RECEIPT";
pub const PLAN_HASH_ENV: &str = "WAYLODE_PR_PLAN_HASH";

/// Evaluates a hook input and returns a Deny [`HookOutput`] if the command
/// attempts an unapproved raw `gh pr merge` / `gh pr close` or `--admin` bypass.
pub fn run(input: &HookInput) -> HookOutput {
    let process_env = |key: &str| std::env::var(key).ok();
    run_with_env(input, &process_env)
}

pub(crate) fn run_with_env(
    input: &HookInput,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> HookOutput {
    let cmd = input.command.trim();
    if cmd.is_empty() {
        return HookOutput::default();
    }
    match evaluate_command(cmd, env_lookup) {
        None => HookOutput::default(),
        Some(reason) => HookOutput {
            hook_specific_output: Some(HookSpecificOutput {
                hook_event_name: PRE_TOOL_USE.to_string(),
                permission_decision: Some(PermissionDecision::Deny),
                permission_decision_reason: Some(reason),
                additional_context: None,
            }),
            system_message: None,
        },
    }
}

/// Returns `true` when `output` is a hard `Deny` from this guard.
pub fn refuses(output: &HookOutput) -> bool {
    output
        .hook_specific_output
        .as_ref()
        .is_some_and(|s| s.permission_decision == Some(PermissionDecision::Deny))
}

fn evaluate_command(command: &str, env_lookup: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let segments = split_shell_segments(command);
    // Track exported env assignments earlier in the same shell command line.
    let mut exported_env: HashMap<String, String> = HashMap::new();

    for segment in segments {
        let tokens = tokenize_segment(&segment);
        if tokens.is_empty() {
            continue;
        }
        // Handle `export KEY=VAL ...`
        if tokens[0] == "export" {
            for tok in &tokens[1..] {
                if let Some((k, v)) = parse_env_assignment(tok) {
                    exported_env.insert(k.to_string(), v.to_string());
                }
            }
            continue;
        }

        // Collect inline env assignments and skip wrappers (`env`, `command`, `exec`, `nohup`).
        let mut inline_env = exported_env.clone();
        let mut idx = 0usize;
        while idx < tokens.len() {
            let tok = tokens[idx].as_str();
            if let Some((k, v)) = parse_env_assignment(tok) {
                inline_env.insert(k.to_string(), v.to_string());
                idx += 1;
                continue;
            }
            if matches!(tok, "env" | "command" | "exec" | "nohup") {
                idx += 1;
                continue;
            }
            break;
        }
        if idx >= tokens.len() {
            continue;
        }

        let prog = program_basename(&tokens[idx]);
        if prog != "gh" {
            continue;
        }

        let Some(sub) = parse_gh_pr_mutation(&tokens[idx + 1..]) else {
            continue;
        };

        if sub.has_admin {
            return Some(
                "Blocked by Waylode PR mutation guard: `gh pr merge --admin` is forbidden. \
                 Use `waylode_pr_plan_dry_run` and `waylode_pr_execute_plan` without `--admin`."
                    .to_string(),
            );
        }

        let receipt = inline_env
            .get(APPROVAL_RECEIPT_ENV)
            .cloned()
            .or_else(|| env_lookup(APPROVAL_RECEIPT_ENV))
            .unwrap_or_default();
        let plan_hash = inline_env
            .get(PLAN_HASH_ENV)
            .cloned()
            .or_else(|| env_lookup(PLAN_HASH_ENV))
            .unwrap_or_default();

        if receipt.trim().is_empty() || plan_hash.trim().is_empty() {
            return Some(format!(
                "Blocked by Waylode PR mutation guard: raw `gh pr {}` requires an explicit \
                 approval token ({APPROVAL_RECEIPT_ENV} and {PLAN_HASH_ENV}). \
                 Generate a hash-pinned plan with `waylode_pr_plan_dry_run` (or \
                 `waylode-worktree pr dry-run --json`), get owner approval, and run \
                 `waylode_pr_execute_plan` or `waylode-worktree pr apply --plan-hash <hash> \
                 --approval-receipt <receipt>`.",
                sub.action
            ));
        }
    }

    None
}

struct GhPrMutation {
    action: &'static str,
    has_admin: bool,
}

fn parse_gh_pr_mutation(args: &[String]) -> Option<GhPrMutation> {
    let mut i = 0usize;
    // Skip global gh flags that precede `pr` (e.g. `-R owner/repo`, `--repo owner/repo`, `--hostname host`).
    while i < args.len() {
        let tok = args[i].as_str();
        if tok == "-R" || tok == "--repo" || tok == "--hostname" || tok == "-h" {
            i += 2;
            continue;
        }
        if tok.starts_with("--repo=") || tok.starts_with("--hostname=") || tok.starts_with("-R") {
            i += 1;
            continue;
        }
        break;
    }
    if i + 1 >= args.len() || args[i] != "pr" {
        return None;
    }
    let action = match args[i + 1].as_str() {
        "merge" => "merge",
        "close" => "close",
        _ => return None,
    };
    let has_admin = args[i + 2..]
        .iter()
        .any(|a| a == "--admin" || a.starts_with("--admin="));
    Some(GhPrMutation { action, has_admin })
}

fn program_basename(token: &str) -> &str {
    token
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(token)
        .strip_suffix(".exe")
        .unwrap_or_else(|| token.rsplit(['/', '\\']).next().unwrap_or(token))
}

fn parse_env_assignment(tok: &str) -> Option<(&str, &str)> {
    let (k, v) = tok.split_once('=')?;
    if k.is_empty()
        || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        || k.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some((k, v))
}

/// Splits a shell command line into simple command segments on unquoted `;`,
/// `&&`, `||`, `|`, and newlines.
fn split_shell_segments(cmd: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut cur = String::new();
    let mut chars = cmd.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    while let Some(c) = chars.next() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        if c == '\\' && !in_single {
            escaped = true;
            cur.push(c);
            continue;
        }
        if c == '\'' && !in_double {
            in_single = !in_single;
            cur.push(c);
            continue;
        }
        if c == '"' && !in_single {
            in_double = !in_double;
            cur.push(c);
            continue;
        }
        if !in_single && !in_double {
            match c {
                ';' | '\n' => {
                    if !cur.trim().is_empty() {
                        segments.push(std::mem::take(&mut cur));
                    }
                    continue;
                }
                '&' if chars.peek() == Some(&'&') => {
                    chars.next();
                    if !cur.trim().is_empty() {
                        segments.push(std::mem::take(&mut cur));
                    }
                    continue;
                }
                '|' => {
                    if chars.peek() == Some(&'|') {
                        chars.next();
                    }
                    if !cur.trim().is_empty() {
                        segments.push(std::mem::take(&mut cur));
                    }
                    continue;
                }
                _ => {}
            }
        }
        cur.push(c);
    }
    if !cur.trim().is_empty() {
        segments.push(cur);
    }
    segments
}

fn tokenize_segment(seg: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for c in seg.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        if c == '\\' && !in_single {
            escaped = true;
            continue;
        }
        if c == '\'' && !in_double {
            in_single = !in_single;
            continue;
        }
        if c == '"' && !in_single {
            in_double = !in_double;
            continue;
        }
        if !in_single && !in_double && c.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            continue;
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bash_input(cmd: &str) -> HookInput {
        HookInput {
            hook_event_name: PRE_TOOL_USE.to_string(),
            cwd: "/tmp".to_string(),
            tool_name: "Bash".to_string(),
            command: cmd.to_string(),
            ..Default::default()
        }
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn blocks_unapproved_raw_gh_pr_merge_and_close() {
        for cmd in [
            "gh pr merge 42 --squash",
            "gh pr close 42 --comment duplicate",
            "git fetch origin && gh pr merge 99 --merge",
            "/usr/local/bin/gh -R owner/repo pr merge 7 --rebase",
            "env FOO=bar gh pr close 15",
        ] {
            let out = run_with_env(&bash_input(cmd), &no_env);
            assert!(refuses(&out), "expected refusal for: {cmd}");
        }
    }

    #[test]
    fn blocks_admin_even_with_approval_tokens() {
        let cmd = "WAYLODE_PR_APPROVAL_RECEIPT=ok-1234 WAYLODE_PR_PLAN_HASH=abc123 gh pr merge 42 --squash --admin";
        let out = run_with_env(&bash_input(cmd), &no_env);
        assert!(refuses(&out), "--admin must always be refused");
    }

    #[test]
    fn allows_approved_plan_executions_and_read_only_gh() {
        for cmd in [
            "waylode-worktree pr apply --plan-hash abc123 --approval-receipt owner-ok",
            "waylode-worktree pr cluster --json",
            "gh pr list --state open",
            "gh pr view 42 --json headRefOid",
            "WAYLODE_PR_APPROVAL_RECEIPT=owner-1234 WAYLODE_PR_PLAN_HASH=deadbeef gh pr merge 42 --squash --match-head-commit 1234567",
            "export WAYLODE_PR_APPROVAL_RECEIPT=owner-1234 WAYLODE_PR_PLAN_HASH=deadbeef && gh pr close 43",
        ] {
            let out = run_with_env(&bash_input(cmd), &no_env);
            assert!(!refuses(&out), "should allow: {cmd}");
        }
    }
}
