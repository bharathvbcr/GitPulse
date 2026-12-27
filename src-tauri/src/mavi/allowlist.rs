// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Host-side in-memory session allowlist for Mavi permission requests.
//!
//! Rules live only in `Session`'s `Core` for the duration of one live thread
//! and are cleared on exit. Matching requests are auto-approved with one-shot
//! `Decision::Allow` responses before entering `MaviPhase::Approval` without
//! mutating the thread's permission mode or forwarding `setMode` suggestions.

use super::session::MaviTarget;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The tool name for interactive user questions, which are never auto-approved.
const ASK_TOOL: &str = "AskUserQuestion";

/// Programs that are too broad or dangerous to use as a bare command prefix.
const DISALLOWED_BARE_PREFIXES: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "fish",
    "dash",
    "ksh",
    "cmd",
    "powershell",
    "pwsh",
    "sudo",
    "su",
    "doas",
    "env",
    "eval",
    "exec",
    "rm",
    "dd",
    "mkfs",
    "chmod",
    "chown",
];

/// CLI tools whose second token (when not a flag) scopes the subcommand.
const SUBCOMMAND_TOOLS: &[&str] = &[
    "cargo", "git", "npm", "bun", "pnpm", "yarn", "go", "docker", "kubectl", "python", "python3",
    "node", "uv", "rustup", "gh", "make", "just", "nix", "brew", "pip", "pip3", "npx",
];

/// What kind of matcher a session allowlist rule uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRuleKind {
    BashPrefix,
    PathPrefix,
}

/// Host-derived candidate rule preview attached to an open permission request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRulePreview {
    pub tool: String,
    pub kind: SessionRuleKind,
    pub pattern: String,
    pub label: String,
}

impl SessionRulePreview {
    pub(crate) fn bash_prefix(prefix: String) -> Self {
        let label = format!("Allow Bash commands starting with `{prefix}`");
        Self {
            tool: "Bash".to_owned(),
            kind: SessionRuleKind::BashPrefix,
            pattern: prefix,
            label,
        }
    }

    pub(crate) fn path_prefix(tool: &str, pattern: String) -> Self {
        let label = if pattern.ends_with('/') {
            format!("Allow {tool} under {pattern}")
        } else {
            format!("Allow {tool} on {pattern}")
        };
        Self {
            tool: tool.to_owned(),
            kind: SessionRuleKind::PathPrefix,
            pattern,
            label,
        }
    }
}

/// One active rule in a session's in-memory allowlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRule {
    pub id: String,
    pub tool: String,
    pub kind: SessionRuleKind,
    pub pattern: String,
    pub label: String,
}

impl SessionRule {
    fn matches(&self, tool: &str, input: &Value, target: &MaviTarget) -> bool {
        if tool == ASK_TOOL || self.tool != tool {
            return false;
        }
        match self.kind {
            SessionRuleKind::BashPrefix => {
                let Some(cmd) = extract_bash_command(input) else {
                    return false;
                };
                bash_prefix_matches(&self.pattern, &cmd)
            }
            SessionRuleKind::PathPrefix => {
                let paths = extract_edit_paths(input);
                if paths.is_empty() {
                    return false;
                }
                paths.iter().all(|path| {
                    normalize_workspace_relative(path, target)
                        .is_some_and(|rel| path_prefix_matches(&self.pattern, &rel))
                })
            }
        }
    }
}

/// In-memory per-session allowlist stored in `Session`'s `Core`.
#[derive(Debug, Default)]
pub(crate) struct SessionAllowlist {
    next_id: u64,
    rules: Vec<SessionRule>,
}

impl SessionAllowlist {
    /// Adds `preview` as an active rule, returning the existing rule if an
    /// identical `(tool, kind, pattern)` rule is already active.
    pub(crate) fn add(&mut self, preview: SessionRulePreview) -> SessionRule {
        if let Some(existing) = self.rules.iter().find(|r| {
            r.tool == preview.tool && r.kind == preview.kind && r.pattern == preview.pattern
        }) {
            return existing.clone();
        }
        self.next_id += 1;
        let rule = SessionRule {
            id: format!("rule-{}", self.next_id),
            tool: preview.tool,
            kind: preview.kind,
            pattern: preview.pattern,
            label: preview.label,
        };
        self.rules.push(rule.clone());
        rule
    }

    /// Removes one rule by id. Returns whether a rule was removed.
    pub(crate) fn revoke(&mut self, rule_id: &str) -> bool {
        let before = self.rules.len();
        self.rules.retain(|r| r.id != rule_id);
        self.rules.len() != before
    }

    /// Removes all active rules.
    pub(crate) fn clear(&mut self) {
        self.rules.clear();
    }

    /// Snapshot of all active rules in insertion order.
    pub(crate) fn rules(&self) -> Vec<SessionRule> {
        self.rules.clone()
    }

    /// Returns the first active rule matching `(tool, input)` within `target`,
    /// or `None` when no rule matches or guardrails forbid auto-approval.
    pub(crate) fn match_request(
        &self,
        tool: &str,
        input: &Value,
        target: &MaviTarget,
        input_hidden: bool,
    ) -> Option<SessionRule> {
        if input_hidden || tool == ASK_TOOL {
            return None;
        }
        self.rules
            .iter()
            .find(|rule| rule.matches(tool, input, target))
            .cloned()
    }
}

/// Returns `true` when `command` contains shell chaining, piping, redirection,
/// subshell, command substitution, backgrounding, or newline metacharacters.
pub(crate) fn has_unsafe_shell_syntax(command: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return true;
    }
    trimmed.contains("&&")
        || trimmed.contains("||")
        || trimmed.contains("$(")
        || trimmed.contains("${")
        || trimmed.chars().any(|ch| {
            matches!(
                ch,
                ';' | '|' | '`' | '<' | '>' | '(' | ')' | '&' | '\n' | '\r' | '\0'
            )
        })
}

/// Returns `true` if `command` is safe (no shell operators) and starts with
/// `prefix` at a token boundary.
pub(crate) fn bash_prefix_matches(prefix: &str, command: &str) -> bool {
    let prefix = prefix.trim();
    let command = command.trim();
    if prefix.is_empty()
        || command.is_empty()
        || has_unsafe_shell_syntax(prefix)
        || has_unsafe_shell_syntax(command)
    {
        return false;
    }
    if command == prefix {
        return true;
    }
    command
        .strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with([' ', '\t']))
}

/// Derives a deterministic, safe command prefix from a `Bash` command string.
pub(crate) fn derive_bash_prefix(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() || has_unsafe_shell_syntax(trimmed) {
        return None;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let first = *tokens.first()?;
    let base = first.rsplit('/').next().unwrap_or(first);
    if DISALLOWED_BARE_PREFIXES.contains(&base) {
        return None;
    }
    if tokens.len() >= 2 && SUBCOMMAND_TOOLS.contains(&base) && !tokens[1].starts_with('-') {
        let prefix = format!("{} {}", tokens[0], tokens[1]);
        return (!has_unsafe_shell_syntax(&prefix)).then_some(prefix);
    }
    Some(first.to_owned())
}

fn is_edit_tool(tool: &str) -> bool {
    matches!(tool, "Edit" | "Write" | "MultiEdit" | "NotebookEdit")
}

/// Extracts a `Bash` command line from tool input, failing closed if separate
/// argument arrays are present alongside the command.
fn extract_bash_command(input: &Value) -> Option<String> {
    let raw = input.get("raw_input");
    for holder in [Some(input), raw].into_iter().flatten() {
        for key in ["args", "argv", "arguments"] {
            if let Some(val) = holder.get(key) {
                if !val.is_null() && !val.as_array().is_some_and(Vec::is_empty) {
                    return None;
                }
            }
        }
    }
    for (holder, key) in [(Some(input), "command"), (raw, "command"), (raw, "cmd")] {
        let Some(val) = holder.and_then(|h| h.get(key)) else {
            continue;
        };
        if let Some(s) = val.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        } else if let Some(items) = val.as_array() {
            let parts: Option<Vec<&str>> = items.iter().map(Value::as_str).collect();
            if let Some(parts) = parts {
                if !parts.is_empty() {
                    return Some(parts.join(" "));
                }
            }
        }
    }
    None
}

/// Extracts all file paths referenced by an edit/write tool input.
fn extract_edit_paths(input: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let raw = input.get("raw_input");
    for holder in [Some(input), raw].into_iter().flatten() {
        for key in ["file_path", "path", "notebook_path"] {
            if let Some(s) = holder.get(key).and_then(Value::as_str) {
                let trimmed = s.trim();
                if !trimmed.is_empty() && !out.iter().any(|p| p == trimmed) {
                    out.push(trimmed.to_owned());
                }
            }
        }
        if let Some(changes) = holder.get("changes").and_then(Value::as_array) {
            for item in changes {
                if let Some(s) = item.as_str() {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() && !out.iter().any(|p| p == trimmed) {
                        out.push(trimmed.to_owned());
                    }
                }
            }
        }
    }
    out
}

/// Normalizes `raw_path` into a clean workspace-relative slash path, returning
/// `None` if it escapes the workspace or contains `..` traversal components.
pub(crate) fn normalize_workspace_relative(raw_path: &str, target: &MaviTarget) -> Option<String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let normalized = trimmed.replace('\\', "/");
    let rel = if normalized.starts_with('/') {
        match target {
            MaviTarget::Local { root } => {
                if let Some(r) = super::worktree::relative_text(root, trimmed) {
                    r.replace('\\', "/")
                } else {
                    let norm_root = root.replace('\\', "/");
                    let norm_root = norm_root.trim_end_matches('/');
                    let stripped = normalized.strip_prefix(norm_root)?;
                    if stripped.is_empty() {
                        return None;
                    }
                    stripped.strip_prefix('/')?.to_owned()
                }
            }
            MaviTarget::Ssh { dir, .. } => {
                let norm_dir = dir.replace('\\', "/");
                let norm_dir = norm_dir.trim_end_matches('/');
                let stripped = normalized.strip_prefix(norm_dir)?;
                if stripped.is_empty() {
                    return None;
                }
                stripped.strip_prefix('/')?.to_owned()
            }
        }
    } else {
        normalized
    };

    let mut clean_parts: Vec<&str> = Vec::new();
    for part in rel.split('/') {
        match part {
            "" | "." => continue,
            ".." => return None,
            other => clean_parts.push(other),
        }
    }
    if clean_parts.is_empty() {
        return None;
    }
    Some(clean_parts.join("/"))
}

fn path_prefix_pattern(rel_path: &str, is_dir: bool) -> Option<String> {
    let cleaned = rel_path.trim_matches('/');
    if cleaned.is_empty() {
        return None;
    }
    if is_dir {
        Some(format!("{cleaned}/"))
    } else if let Some((parent, _)) = cleaned.rsplit_once('/') {
        if parent.is_empty() {
            Some(cleaned.to_owned())
        } else {
            Some(format!("{parent}/"))
        }
    } else {
        // Root-level file: scope to that exact file rather than the entire repo.
        Some(cleaned.to_owned())
    }
}

fn path_prefix_matches(pattern: &str, rel_path: &str) -> bool {
    if pattern.ends_with('/') {
        rel_path.starts_with(pattern)
    } else {
        rel_path == pattern
    }
}

/// Derives a candidate session rule preview from an incoming raw permission
/// request, preferring safe `addRules` / `addDirectories` suggestions (never
/// `setMode`) and falling back to deterministic derivation from tool + input.
pub(crate) fn derive_candidate_rule(
    raw_line: &Value,
    target: &MaviTarget,
    input_hidden: bool,
) -> Option<SessionRulePreview> {
    if input_hidden {
        return None;
    }
    let tool = raw_line.pointer("/request/tool_name")?.as_str()?;
    if tool == ASK_TOOL {
        return None;
    }
    let input = raw_line.pointer("/request/input")?;

    if let Some(suggestions) = raw_line
        .pointer("/request/permission_suggestions")
        .and_then(Value::as_array)
    {
        for suggestion in suggestions {
            let kind = suggestion
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            // Never apply or derive from `setMode` suggestions.
            if kind == "setMode" {
                continue;
            }
            if kind == "addRules" {
                let behavior = suggestion
                    .get("behavior")
                    .and_then(Value::as_str)
                    .unwrap_or("allow");
                if behavior != "allow" {
                    continue;
                }
                let Some(rules) = suggestion.get("rules").and_then(Value::as_array) else {
                    continue;
                };
                for rule in rules {
                    let Some(rule_tool) = rule.get("toolName").and_then(Value::as_str) else {
                        continue;
                    };
                    if rule_tool != tool {
                        continue;
                    }
                    let Some(content) = rule.get("ruleContent").and_then(Value::as_str) else {
                        continue;
                    };
                    if tool == "Bash" {
                        let prefix = content
                            .trim()
                            .trim_end_matches(":*")
                            .trim_end_matches(" *")
                            .trim_end_matches('*')
                            .trim();
                        if !prefix.is_empty()
                            && !has_unsafe_shell_syntax(prefix)
                            && extract_bash_command(input)
                                .is_some_and(|cmd| bash_prefix_matches(prefix, &cmd))
                        {
                            return Some(SessionRulePreview::bash_prefix(prefix.to_owned()));
                        }
                    } else if is_edit_tool(tool) {
                        let trimmed = content.trim();
                        let is_dir = trimmed.ends_with('/')
                            || trimmed.ends_with("/**")
                            || trimmed.ends_with("/*");
                        let raw_target = trimmed
                            .trim_end_matches("/**")
                            .trim_end_matches("/*")
                            .trim_end_matches('*');
                        if let Some(rel) = normalize_workspace_relative(raw_target, target) {
                            if let Some(pattern) = path_prefix_pattern(&rel, is_dir) {
                                let paths = extract_edit_paths(input);
                                if !paths.is_empty()
                                    && paths.iter().all(|p| {
                                        normalize_workspace_relative(p, target)
                                            .is_some_and(|r| path_prefix_matches(&pattern, &r))
                                    })
                                {
                                    return Some(SessionRulePreview::path_prefix(tool, pattern));
                                }
                            }
                        }
                    }
                }
            } else if kind == "addDirectories" && is_edit_tool(tool) {
                if let Some(dirs) = suggestion.get("directories").and_then(Value::as_array) {
                    let paths = extract_edit_paths(input);
                    for dir in dirs.iter().filter_map(Value::as_str) {
                        if let Some(rel) = normalize_workspace_relative(dir, target) {
                            if let Some(pattern) = path_prefix_pattern(&rel, true) {
                                if !paths.is_empty()
                                    && paths.iter().all(|p| {
                                        normalize_workspace_relative(p, target)
                                            .is_some_and(|r| path_prefix_matches(&pattern, &r))
                                    })
                                {
                                    return Some(SessionRulePreview::path_prefix(tool, pattern));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Deterministic host fallback when no safe suggestion matched.
    if tool == "Bash" {
        let cmd = extract_bash_command(input)?;
        let prefix = derive_bash_prefix(&cmd)?;
        if bash_prefix_matches(&prefix, &cmd) {
            return Some(SessionRulePreview::bash_prefix(prefix));
        }
        return None;
    }

    if is_edit_tool(tool) {
        let paths = extract_edit_paths(input);
        let mut rels = Vec::with_capacity(paths.len());
        for p in &paths {
            rels.push(normalize_workspace_relative(p, target)?);
        }
        let first = rels.first()?;
        let pattern = path_prefix_pattern(first, false)?;
        if rels.iter().all(|r| path_prefix_matches(&pattern, r)) {
            return Some(SessionRulePreview::path_prefix(tool, pattern));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn local_target() -> MaviTarget {
        MaviTarget::Local {
            root: "/repo".to_owned(),
        }
    }

    #[test]
    fn bash_prefix_rejects_shell_operators_and_compound_commands() {
        assert!(bash_prefix_matches("cargo test", "cargo test"));
        assert!(bash_prefix_matches(
            "cargo test",
            "cargo test mavi::session"
        ));
        assert!(!bash_prefix_matches("cargo test", "cargo test-extra"));
        assert!(!bash_prefix_matches(
            "cargo test",
            "cargo test && rm -rf /tmp/x"
        ));
        assert!(!bash_prefix_matches("cargo test", "cargo test || true"));
        assert!(!bash_prefix_matches("cargo test", "cargo test; ls"));
        assert!(!bash_prefix_matches("cargo test", "cargo test | cat"));
        assert!(!bash_prefix_matches("cargo test", "cargo test $(whoami)"));
        assert!(!bash_prefix_matches("cargo test", "cargo test `whoami`"));
        assert!(!bash_prefix_matches("cargo test", "cargo test > /tmp/out"));
        assert!(!bash_prefix_matches("cargo test", "(cargo test)"));
    }

    #[test]
    fn derives_bash_and_edit_rules_and_ignores_set_mode_suggestions() {
        let target = local_target();
        let req_with_set_mode = json!({
            "type": "control_request",
            "request_id": "r1",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Edit",
                "input": { "file_path": "/repo/src/lib/mavi/reduce.ts" },
                "permission_suggestions": [
                    { "type": "setMode", "mode": "acceptEdits", "destination": "session" }
                ]
            }
        });
        let preview = derive_candidate_rule(&req_with_set_mode, &target, false).unwrap();
        assert_eq!(preview.tool, "Edit");
        assert_eq!(preview.kind, SessionRuleKind::PathPrefix);
        assert_eq!(preview.pattern, "src/lib/mavi/");

        let req_with_add_rules = json!({
            "type": "control_request",
            "request_id": "r2",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "input": { "command": "cargo test mavi::session" },
                "permission_suggestions": [
                    { "type": "setMode", "mode": "bypassPermissions" },
                    {
                        "type": "addRules",
                        "behavior": "allow",
                        "rules": [{ "toolName": "Bash", "ruleContent": "cargo test:*" }]
                    }
                ]
            }
        });
        let preview = derive_candidate_rule(&req_with_add_rules, &target, false).unwrap();
        assert_eq!(preview.tool, "Bash");
        assert_eq!(preview.kind, SessionRuleKind::BashPrefix);
        assert_eq!(preview.pattern, "cargo test");
    }

    #[test]
    fn refuses_ask_user_question_hidden_input_and_outside_workspace() {
        let target = local_target();
        let ask = json!({
            "request": {
                "tool_name": "AskUserQuestion",
                "input": { "questions": [] }
            }
        });
        assert!(derive_candidate_rule(&ask, &target, false).is_none());

        let hidden = json!({
            "request": {
                "tool_name": "Bash",
                "input": { "command": "cargo test" }
            }
        });
        assert!(derive_candidate_rule(&hidden, &target, true).is_none());

        let outside = json!({
            "request": {
                "tool_name": "Edit",
                "input": { "file_path": "/etc/passwd" }
            }
        });
        assert!(derive_candidate_rule(&outside, &target, false).is_none());

        let traversal = json!({
            "request": {
                "tool_name": "Write",
                "input": { "file_path": "../secret.txt" }
            }
        });
        assert!(derive_candidate_rule(&traversal, &target, false).is_none());
    }

    #[test]
    fn allowlist_matches_deduplicates_revokes_and_clears() {
        let target = local_target();
        let mut list = SessionAllowlist::default();
        let r1 = list.add(SessionRulePreview::bash_prefix("cargo test".into()));
        let r1_dup = list.add(SessionRulePreview::bash_prefix("cargo test".into()));
        assert_eq!(r1.id, r1_dup.id);
        assert_eq!(list.rules().len(), 1);

        assert!(list
            .match_request(
                "Bash",
                &json!({"command": "cargo test --lib"}),
                &target,
                false
            )
            .is_some());
        assert!(list
            .match_request(
                "Bash",
                &json!({"command": "cargo test && rm -rf /tmp/x"}),
                &target,
                false
            )
            .is_none());
        assert!(list
            .match_request("Bash", &json!({"command": "cargo test"}), &target, true)
            .is_none());

        assert!(list.revoke(&r1.id));
        assert!(list
            .match_request("Bash", &json!({"command": "cargo test"}), &target, false)
            .is_none());
    }
}
