// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Host-side in-memory session allowlist for Mavi permission requests.
//!
//! A rule exists only after the person chose it on a request, covers what the
//! host derived from that request (never what the agent suggested), lives in
//! [`super::session::Session`]'s `Core`, and is gone when the thread ends.
//!
//! A rule only stands in for the person's Allow. A request it matches is still
//! put to Waylode's own checks, and one they refuse or remark on, or could not
//! judge, is the person's to answer. What a rule matches is read narrowly: any
//! part of a request that is not understood means that no rule covers it.

use super::approval_gate::{plain, Plain};
use super::session::MaviTarget;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

/// The programs and subcommands a rule can cover. Any other command, whatever
/// its arguments, is asked about each time.
const RULE_COMMANDS: &[(&str, &[&str])] = &[
    (
        "cargo",
        &[
            "test", "nextest", "check", "build", "clippy", "fmt", "bench", "doc",
        ],
    ),
    ("go", &["test", "build", "vet"]),
    ("swift", &["test", "build"]),
    ("npm", &["test"]),
    ("pnpm", &["test"]),
    ("yarn", &["test"]),
    ("bun", &["test"]),
    ("git", &["status", "diff", "log", "show", "blame"]),
];

/// Programs whose `run NAME` runs one of the project's named scripts. The name
/// is part of the rule.
const SCRIPT_RUNNERS: &[&str] = &["npm", "pnpm", "yarn", "bun"];

/// The options a rule covers. Options can choose another program, folder or
/// output file, so one that is not listed is asked about.
const RULE_OPTIONS: &[&str] = &[
    "--",
    "--all",
    "--all-features",
    "--all-targets",
    "--bin",
    "--bins",
    "--cached",
    "--check",
    "--doc",
    "--exact",
    "--example",
    "--examples",
    "--features",
    "--ignored",
    "--include-ignored",
    "--lib",
    "--locked",
    "--name-only",
    "--name-status",
    "--no-default-features",
    "--no-fail-fast",
    "--no-run",
    "--nocapture",
    "--offline",
    "--oneline",
    "--package",
    "--porcelain",
    "--quiet",
    "--release",
    "--short",
    "--skip",
    "--staged",
    "--stat",
    "--test",
    "--test-threads",
    "--tests",
    "--verbose",
    "--workspace",
    "-D",
    "-count",
    "-j",
    "-n",
    "-p",
    "-q",
    "-race",
    "-run",
    "-s",
    "-short",
    "-t",
    "-v",
];

/// The fields of a command request a rule understands. Another one that says
/// anything (that the sandbox is off, say) means no rule covers the request.
const COMMAND_FIELDS: &[&str] = &[
    "cmd",
    "command",
    "cwd",
    "description",
    "input_sha256",
    "kind",
    "locations",
    "method",
    "options",
    "raw_input",
    "run_in_background",
    "summary",
    "thread_id",
    "timeout",
    "title",
    "turn_id",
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
        let label = format!("Allow `{prefix}` with ordinary options in this workspace");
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
    fn matches(&self, tool: &str, asked: &Plain, target: &MaviTarget) -> bool {
        if self.tool != tool {
            return false;
        }
        match (self.kind, asked) {
            (SessionRuleKind::BashPrefix, Plain::Command(command)) => {
                bash_prefix_matches(&self.pattern, command)
            }
            (SessionRuleKind::PathPrefix, Plain::Files(files)) => files.iter().all(|file| {
                rule_path(file, target).is_some_and(|rel| path_prefix_matches(&self.pattern, &rel))
            }),
            _ => false,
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

    /// Whether `rule` is still active.
    pub(crate) fn holds(&self, rule: &SessionRule) -> bool {
        self.rules.iter().any(|active| active.id == rule.id)
    }

    /// The first active rule that covers a whole request line, if any does.
    pub(crate) fn match_line(
        &self,
        line: &Value,
        target: &MaviTarget,
        input_hidden: bool,
    ) -> Option<SessionRule> {
        if self.rules.is_empty() || !asked_in_the_ordinary_way(line) {
            return None;
        }
        let tool = line.pointer("/request/tool_name")?.as_str()?;
        self.match_request(tool, line.pointer("/request/input")?, target, input_hidden)
    }

    /// Returns the first active rule matching `(tool, input)` within `target`.
    pub(crate) fn match_request(
        &self,
        tool: &str,
        input: &Value,
        target: &MaviTarget,
        input_hidden: bool,
    ) -> Option<SessionRule> {
        if input_hidden {
            return None;
        }
        let asked = coverable(tool, input, target)?;
        self.rules
            .iter()
            .find(|rule| rule.matches(tool, &asked, target))
            .cloned()
    }
}

/// Whether a field is there and says something.
fn says(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false))
}

/// Whether the agent asks only because its mode has it ask. Claude Code also
/// says when a rule, a hook or a safety check of its own wants the person, or
/// when a path was held back: that question is not one a rule here answers. A
/// reason without its type is a hook's own words.
fn asked_in_the_ordinary_way(line: &Value) -> bool {
    let Some(request) = line.get("request").and_then(Value::as_object) else {
        return false;
    };
    let typed = matches!(
        request.get("decision_reason_type").and_then(Value::as_str),
        Some("mode" | "other")
    );
    request.iter().all(|(key, value)| {
        !says(value)
            || match key.as_str() {
                "decision_reason" | "decision_reason_type" => typed,
                "blocked_path" | "requires_user_interaction" => false,
                other => !other.starts_with("decision_reason"),
            }
    })
}

/// What a request asks for, when a rule can cover that kind of request at all.
///
/// A thread on an SSH host has no rules: nothing on this computer can judge
/// what it asks, or see where its paths lead.
fn coverable(tool: &str, input: &Value, target: &MaviTarget) -> Option<Plain> {
    let MaviTarget::Local { root } = target else {
        return None;
    };
    let holders = || [Some(input), input.get("raw_input")].into_iter().flatten();
    let elsewhere = holders()
        .filter_map(|from| from.get("cwd"))
        .any(|cwd| says(cwd) && !cwd.as_str().is_some_and(|cwd| same_folder(cwd, root)));
    if elsewhere {
        return None;
    }
    if tool == "Bash" {
        let understood = holders().all(|from| match from {
            Value::Null => true,
            Value::Object(fields) => fields
                .iter()
                .all(|(key, value)| !says(value) || COMMAND_FIELDS.contains(&key.as_str())),
            _ => false,
        });
        return plain("Bash", input)
            .filter(|asked| understood && matches!(asked, Plain::Command(_)));
    }
    if !is_edit_tool(tool) {
        return None;
    }
    // A list of changes, or another kind of request, can also delete or move.
    let more = holders().any(|from| {
        ["changes", "payload", "unread"]
            .iter()
            .any(|key| from.get(key).is_some_and(says))
            || from.get("kind").is_some_and(|kind| {
                says(kind)
                    && !matches!(
                        kind.as_str(),
                        Some("edit" | "write" | "patch" | "file_change")
                    )
            })
    });
    // The reader knows every editing tool as `Edit`.
    plain("Edit", input).filter(|asked| !more && matches!(asked, Plain::Files(_)))
}

fn same_folder(cwd: &str, root: &str) -> bool {
    Path::new(cwd) == Path::new(root)
        || matches!(
            (std::fs::canonicalize(cwd), std::fs::canonicalize(root)),
            (Ok(cwd), Ok(root)) if cwd == root
        )
}

/// Whether a rule for `prefix` covers `command`: only a command that would
/// itself be offered that rule.
pub(crate) fn bash_prefix_matches(prefix: &str, command: &str) -> bool {
    derive_bash_prefix(command).as_deref() == Some(prefix)
}

/// The rule offered for a command: one plain call of a listed program and
/// subcommand, with listed options and with arguments inside the workspace.
pub(crate) fn derive_bash_prefix(command: &str) -> Option<String> {
    // No quoting, expansion, operator or line break: what is read here is what
    // the shell runs.
    let plain_text = command.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, ' ' | '\t' | '_' | '-' | '.' | '/' | ':' | '=' | ',')
    });
    if !plain_text {
        return None;
    }
    let words: Vec<&str> = command.split_ascii_whitespace().collect();
    let (program, rest) = words.split_first()?;
    let (subcommand, rest) = rest.split_first()?;
    let (prefix, arguments) = if *subcommand == "run" && SCRIPT_RUNNERS.contains(program) {
        let (script, arguments) = rest.split_first()?;
        // A path here runs that file, not a script the project names.
        if script.starts_with('-') || script.contains(['/', '.', '=']) {
            return None;
        }
        (format!("{program} run {script}"), arguments)
    } else {
        RULE_COMMANDS
            .iter()
            .find(|(name, subcommands)| name == program && subcommands.contains(subcommand))?;
        (format!("{program} {subcommand}"), rest)
    };
    arguments
        .iter()
        .all(|word| covered_argument(word))
        .then_some(prefix)
}

fn covered_argument(word: &str) -> bool {
    let (option, value) = match word.split_once('=') {
        Some((option, value)) if word.starts_with('-') => (Some(option), value),
        _ if word.starts_with('-') => (Some(word), ""),
        _ => (None, word),
    };
    let known = option.is_none_or(|option| {
        RULE_OPTIONS.contains(&option)
            || (option.len() > 1 && option[1..].chars().all(|c| c.is_ascii_digit()))
    });
    known && !value.starts_with('/') && !value.split('/').any(|part| part == "..")
}

fn is_edit_tool(tool: &str) -> bool {
    matches!(tool, "Edit" | "Write" | "MultiEdit" | "NotebookEdit")
}

/// `raw` as a workspace-relative path with `/`, when a rule can cover it.
///
/// `None` outside the workspace, for a path that goes through a link, and for
/// anything in or named as a dot file: those configure Git, the agent and other
/// tools, and are asked about each time.
fn rule_path(raw: &str, target: &MaviTarget) -> Option<String> {
    let MaviTarget::Local { root } = target else {
        return None;
    };
    if raw.is_empty() || raw.trim() != raw || raw.chars().any(char::is_control) {
        return None;
    }
    if raw.contains('\\') && !cfg!(windows) {
        return None;
    }
    let rel = super::worktree::relative_text(root, raw).unwrap_or_else(|| raw.replace('\\', "/"));
    // Absolute and elsewhere; a drive is refused with the `:` below.
    if rel.starts_with('/') {
        return None;
    }
    let mut at = Path::new(root).to_path_buf();
    let mut parts: Vec<&str> = Vec::new();
    for part in rel.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part.starts_with('.') || part.contains([':', '~']) {
            return None;
        }
        at.push(part);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.file_type().is_symlink() => return None,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
        parts.push(part);
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The folder of a file, or the file itself at the top of the workspace, where
/// the folder would be all of it.
fn path_prefix_pattern(rel_path: &str) -> String {
    match rel_path.rsplit_once('/') {
        Some((folder, _)) => format!("{folder}/"),
        None => rel_path.to_owned(),
    }
}

fn path_prefix_matches(pattern: &str, rel_path: &str) -> bool {
    if pattern.ends_with('/') {
        rel_path.starts_with(pattern)
    } else {
        rel_path == pattern
    }
}

/// The rule the person is offered with a request, if a rule can cover it.
///
/// It comes from the request itself. The agent's own `permission_suggestions`
/// are not read: they can be wider than the call, or raise the thread's mode.
pub(crate) fn derive_candidate_rule(
    raw_line: &Value,
    target: &MaviTarget,
    input_hidden: bool,
) -> Option<SessionRulePreview> {
    if input_hidden || !asked_in_the_ordinary_way(raw_line) {
        return None;
    }
    let tool = raw_line.pointer("/request/tool_name")?.as_str()?;
    let input = raw_line.pointer("/request/input")?;
    let preview = match coverable(tool, input, target)? {
        Plain::Command(command) => SessionRulePreview::bash_prefix(derive_bash_prefix(&command)?),
        Plain::Files(files) => {
            let paths: Vec<String> = files
                .iter()
                .map(|file| rule_path(file, target))
                .collect::<Option<_>>()?;
            let pattern = path_prefix_pattern(paths.first()?);
            if !paths.iter().all(|path| path_prefix_matches(&pattern, path)) {
                return None;
            }
            SessionRulePreview::path_prefix(tool, pattern)
        }
    };
    // The page is only ever given redacted text.
    (crate::ledger::redact::full_text(&preview.pattern) == preview.pattern).then_some(preview)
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
        assert_eq!(
            r1.label,
            "Allow `cargo test` with ordinary options in this workspace"
        );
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

    fn line(tool: &str, input: Value) -> Value {
        json!({"type": "control_request", "request_id": "r",
               "request": {"subtype": "can_use_tool", "tool_name": tool, "input": input}})
    }

    fn offered(tool: &str, input: Value) -> Option<String> {
        derive_candidate_rule(&line(tool, input), &local_target(), false).map(|rule| rule.pattern)
    }

    #[test]
    fn a_command_rule_names_a_listed_command_and_nothing_wider() {
        for (command, rule) in [
            ("cargo test mavi::wire -- --nocapture", Some("cargo test")),
            (
                "cargo clippy --all-targets -- -D warnings",
                Some("cargo clippy"),
            ),
            ("go test ./...", Some("go test")),
            ("git log --oneline -20", Some("git log")),
            ("npm run lint", Some("npm run lint")),
            // Only a variable, a wrapper or an interpreter would be left.
            ("X=1 cargo test", None),
            ("time cargo test", None),
            ("python3 -c pass", None),
            ("node build.js", None),
            ("./cargo test", None),
            ("cargo --version", None),
            ("git -C /other status", None),
            ("git push origin main", None),
            ("npm run", None),
            ("bun run ./x.ts", None),
            // Options and arguments that point somewhere else.
            ("cargo test --config x", None),
            ("cargo test --manifest-path=../b/Cargo.toml", None),
            ("git diff --output=x", None),
            ("go test -exec prog", None),
            ("git diff /etc/hosts", None),
            ("cargo test ../other", None),
            ("cargo test $X", None),
            ("cargo test 'a b'", None),
            ("cargo test\nls", None),
        ] {
            assert_eq!(derive_bash_prefix(command).as_deref(), rule, "{command}");
        }
        assert!(!bash_prefix_matches("npm run lint", "npm run deploy"));
        assert!(!bash_prefix_matches("cargo test", "cargo build"));
    }

    #[test]
    fn a_command_request_with_more_in_it_than_its_command_has_no_rule() {
        let command = |more: Value| {
            let mut input = json!({"command": "cargo test"});
            for (key, value) in more.as_object().unwrap() {
                input[key.as_str()] = value.clone();
            }
            offered("Bash", input)
        };
        let rule = Some("cargo test".to_owned());
        assert_eq!(command(json!({})), rule);
        assert_eq!(
            command(json!({"description": "Test", "timeout": 5, "cwd": "/repo"})),
            rule
        );
        assert_eq!(command(json!({"dangerouslyDisableSandbox": false})), rule);
        for more in [
            json!({"dangerouslyDisableSandbox": true}),
            json!({"cwd": "/elsewhere"}),
            json!({"args": ["--lib"]}),
            json!({"raw_input": {"command": "cargo publish"}}),
            json!({"raw_input": {"cwd": "/elsewhere"}}),
            json!({"reason": "needs the network"}),
            json!({"unread": ["additionalPermissions"]}),
        ] {
            assert_eq!(command(more.clone()), None, "{more}");
        }
    }

    #[test]
    fn suggestions_of_the_agent_do_not_widen_a_rule() {
        let mut bash = line("Bash", json!({"command": "cargo test"}));
        bash["request"]["permission_suggestions"] = json!([{ "type": "addRules", "behavior": "allow",
            "rules": [{"toolName": "Bash", "ruleContent": "cargo:*"}] }]);
        let mut edit = line("Edit", json!({"file_path": "/repo/src/lib/a.ts"}));
        edit["request"]["permission_suggestions"] =
            json!([{ "type": "addDirectories", "directories": ["/repo/src"] }]);
        for (line, rule) in [(bash, "cargo test"), (edit, "src/lib/")] {
            let preview = derive_candidate_rule(&line, &local_target(), false).unwrap();
            assert_eq!(preview.pattern, rule);
        }
    }

    #[test]
    fn a_question_put_by_a_rule_or_a_hook_is_the_persons() {
        let mut rules = SessionAllowlist::default();
        rules.add(SessionRulePreview::bash_prefix("cargo test".into()));
        let asked = |fields: Value| {
            let mut line = line("Bash", json!({"command": "cargo test"}));
            for (key, value) in fields.as_object().unwrap() {
                line["request"][key.as_str()] = value.clone();
            }
            let matched = rules.match_line(&line, &local_target(), false).is_some();
            let offered = derive_candidate_rule(&line, &local_target(), false).is_some();
            assert_eq!(matched, offered, "{fields}");
            matched
        };
        assert!(asked(json!({})));
        assert!(asked(json!({"decision_reason_type": "other",
                             "decision_reason": "This command requires approval"})));
        for fields in [
            json!({"decision_reason_type": "rule"}),
            json!({"decision_reason_type": "hook", "decision_reason": "x"}),
            json!({"decision_reason_type": "safetyCheck"}),
            json!({"decision_reason": "a hook's words"}),
            json!({"decision_reason_code": "host_worded"}),
            json!({"blocked_path": "/etc"}),
        ] {
            assert!(!asked(fields.clone()), "{fields}");
        }
    }

    #[test]
    fn edit_rules_leave_out_dot_files_other_tools_and_other_places() {
        assert_eq!(
            offered("Write", json!({"file_path": "src/a.rs"})).as_deref(),
            Some("src/")
        );
        for path in [
            ".git/hooks/pre-commit",
            "src/.env",
            ".claude/settings.json",
            "C:/Windows/x",
            "/repository/a.rs",
            "/rep\u{e9}/a.rs",
            "src/../../x",
        ] {
            assert_eq!(offered("Edit", json!({"file_path": path})), None, "{path}");
        }
        // A separator on Windows; elsewhere part of a name, which is not read.
        assert_eq!(
            offered("Edit", json!({"file_path": "src/a\\b"})).as_deref(),
            cfg!(windows).then_some("src/a/")
        );
        assert_eq!(
            offered(
                "Edit",
                json!({"file_path": "src/a", "changes": [{"path": "src/a"}]})
            ),
            None
        );
        assert_eq!(
            offered(
                "Edit",
                json!({"kind": "delete", "raw_input": {"path": "src/a"}})
            ),
            None
        );

        let mut rules = SessionAllowlist::default();
        rules.add(SessionRulePreview::path_prefix("Edit", "src/".into()));
        let covers = |tool: &str, input: Value| {
            rules
                .match_request(tool, &input, &local_target(), false)
                .is_some()
        };
        assert!(covers("Edit", json!({"file_path": "/repo/src/b.rs"})));
        assert!(!covers("Write", json!({"file_path": "/repo/src/b.rs"})));
        assert!(!covers("Edit", json!({"file_path": "/repo/srcs/b.rs"})));
        assert!(!covers(
            "Edit",
            json!({"file_path": "/repo/src/.git/config"})
        ));
        assert!(!covers(
            "Edit",
            json!({"file_path": "/repo/src/b.rs", "raw_input": {"path": "/repo/other/c"}})
        ));
    }

    #[cfg(unix)]
    #[test]
    fn an_edit_rule_does_not_follow_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("src/out")).unwrap();
        let target = MaviTarget::Local {
            root: dir.path().to_string_lossy().into_owned(),
        };
        assert_eq!(rule_path("src/a.rs", &target).as_deref(), Some("src/a.rs"));
        assert_eq!(rule_path("src/out/a.rs", &target), None);
    }

    #[test]
    fn a_thread_over_ssh_has_no_rules() {
        let remote = MaviTarget::Ssh {
            host: "box".into(),
            dir: "/repo".into(),
            runner_id: None,
        };
        let line = line("Bash", json!({"command": "cargo test"}));
        assert!(derive_candidate_rule(&line, &remote, false).is_none());
        let mut rules = SessionAllowlist::default();
        rules.add(SessionRulePreview::bash_prefix("cargo test".into()));
        assert!(rules.match_line(&line, &remote, false).is_none());
    }
}
