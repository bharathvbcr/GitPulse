//! Host-owned in-memory session approval rules for Mavi.
//!
//! Rules live only in process memory for the active session, never persist to
//! disk, and never send `updatedPermissions` or `setMode` over the agent
//! control stream. Before any matching rule auto-answers a request on a local
//! thread, the session checks `harness::policy::check_command` or `check_file`
//! so hard policy blocks are never bypassed.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

use super::wire::ASK_TOOL;

/// The most active session rules one session may hold at once.
pub(crate) const MAX_SESSION_RULES: usize = 64;

/// Strict read-only `git` subcommands eligible for `read_only_command` rules.
const READ_ONLY_GIT_SUBCOMMANDS: &[&str] = &[
    "status",
    "diff",
    "log",
    "branch",
    "show",
    "rev-parse",
    "ls-files",
];

/// Strict read-only standalone utilities eligible for `read_only_command` rules.
const READ_ONLY_BINARIES: &[&str] = &[
    "ls", "pwd", "wc", "head", "tail", "cat", "rg", "grep", "stat", "file", "which", "find",
];

/// Scope of one host-owned session approval rule.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SessionRuleScope {
    /// Exact tool name (e.g. `mcp__server__tool`, `WebSearch`, `Task`, `Agent`).
    ExactTool,
    /// Lowercase normalized host extracted from a `WebFetch` URL.
    DomainHost,
    /// Normalized directory/path prefix for file-oriented tools (`Read`, `Grep`, `Glob`, `Edit`, `Write`, ...).
    FilePrefix,
    /// Exact normalized argv for a single `Bash` command with no shell chaining/redirection/substitution.
    ExactCommand,
    /// Strict read-only `Bash` command family (e.g. `git status`, `git diff`, `rg`, `ls`) with no chaining/redirection/substitution.
    ReadOnlyCommand,
}

impl SessionRuleScope {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "exact_tool" => Some(Self::ExactTool),
            "domain_host" => Some(Self::DomainHost),
            "file_prefix" => Some(Self::FilePrefix),
            "exact_command" => Some(Self::ExactCommand),
            "read_only_command" => Some(Self::ReadOnlyCommand),
            _ => None,
        }
    }
}

/// One active host-owned session rule surfaced to the page for inspection and revocation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MaviSessionRule {
    pub id: String,
    pub tool: String,
    pub scope: SessionRuleScope,
    pub pattern: String,
    pub label: String,
    pub created_at_ms: u64,
    pub hit_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RuleKey {
    tool: String,
    scope: SessionRuleScope,
    pattern: String,
}

/// In-memory ledger of scoped session rules owned by one `Session`.
#[derive(Default)]
pub(crate) struct SessionRuleLedger {
    rules: Vec<MaviSessionRule>,
    index: HashMap<RuleKey, usize>,
    next_id: u64,
}

impl SessionRuleLedger {
    pub(crate) fn len(&self) -> usize {
        self.rules.len()
    }

    pub(crate) fn list(&self) -> Vec<MaviSessionRule> {
        self.rules.clone()
    }

    pub(crate) fn clear(&mut self) -> usize {
        let count = self.rules.len();
        self.rules.clear();
        self.index.clear();
        count
    }

    pub(crate) fn revoke(&mut self, rule_id: &str) -> bool {
        let Some(pos) = self.rules.iter().position(|r| r.id == rule_id) else {
            return false;
        };
        self.rules.remove(pos);
        self.rebuild_index();
        true
    }

    pub(crate) fn contains_id(&self, rule_id: &str) -> bool {
        self.rules.iter().any(|r| r.id == rule_id)
    }

    pub(crate) fn record_hit(&mut self, rule_id: &str) -> Option<MaviSessionRule> {
        let rule = self.rules.iter_mut().find(|r| r.id == rule_id)?;
        rule.hit_count += 1;
        Some(rule.clone())
    }

    /// Validates and derives a rule from a host-held `(tool, input)` without inserting it.
    pub(crate) fn derive_for_request(
        tool: &str,
        input: &Value,
        hidden: bool,
        scope: SessionRuleScope,
        local_root: Option<&str>,
    ) -> Result<(String, String), String> {
        if hidden {
            return Err(
                "Requests whose input was withheld cannot create a session rule.".to_owned(),
            );
        }
        if tool.is_empty() || tool == ASK_TOOL {
            return Err(format!("{ASK_TOOL} requests cannot create a session rule."));
        }
        match scope {
            SessionRuleScope::ExactTool => {
                if tool == "Bash" {
                    return Err(
                        "Bash commands require an exact command or read-only command scope."
                            .to_owned(),
                    );
                }
                let pattern = tool.to_owned();
                let label = if let Some(pretty) = format_mcp_tool(tool) {
                    format!("MCP {pretty}")
                } else {
                    tool.to_owned()
                };
                Ok((pattern, label))
            }
            SessionRuleScope::DomainHost => {
                if tool != "WebFetch" {
                    return Err("Domain host rules apply only to WebFetch requests.".to_owned());
                }
                let url = input
                    .get("url")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "WebFetch request has no URL.".to_owned())?;
                let host = normalize_domain_host(url)?;
                let label = format!("WebFetch on {host}");
                Ok((host, label))
            }
            SessionRuleScope::FilePrefix => {
                let raw_path = extract_tool_path(input)
                    .ok_or_else(|| format!("{tool} request has no file path to scope."))?;
                let prefix = normalize_file_prefix(raw_path, local_root)?;
                let label = format!("{tool} under {prefix}");
                Ok((prefix, label))
            }
            SessionRuleScope::ExactCommand => {
                if tool != "Bash" {
                    return Err("Exact command rules apply only to Bash requests.".to_owned());
                }
                let raw = input
                    .get("command")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Bash request has no command.".to_owned())?;
                let normalized = normalize_exact_bash_command(raw)?;
                let label = format!("Bash `{normalized}`");
                Ok((normalized, label))
            }
            SessionRuleScope::ReadOnlyCommand => {
                if tool != "Bash" {
                    return Err("Read-only command rules apply only to Bash requests.".to_owned());
                }
                let raw = input
                    .get("command")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Bash request has no command.".to_owned())?;
                let family = normalize_read_only_bash_family(raw)?;
                let label = format!("Read-only Bash `{family}`");
                Ok((family, label))
            }
        }
    }

    /// Inserts (or deduplicates) a rule derived from the host-held `(tool, input)`.
    pub(crate) fn add_for_request(
        &mut self,
        tool: &str,
        input: &Value,
        hidden: bool,
        scope: SessionRuleScope,
        local_root: Option<&str>,
        now_ms: u64,
    ) -> Result<MaviSessionRule, String> {
        let (pattern, label) = Self::derive_for_request(tool, input, hidden, scope, local_root)?;
        let key = RuleKey {
            tool: tool.to_owned(),
            scope,
            pattern: pattern.clone(),
        };
        if let Some(&idx) = self.index.get(&key) {
            return Ok(self.rules[idx].clone());
        }
        if self.rules.len() >= MAX_SESSION_RULES {
            return Err(format!(
                "At most {MAX_SESSION_RULES} session rules can be active at once. Revoke one first."
            ));
        }
        self.next_id += 1;
        let rule = MaviSessionRule {
            id: format!("rule-{}", self.next_id),
            tool: tool.to_owned(),
            scope,
            pattern,
            label,
            created_at_ms: now_ms,
            hit_count: 0,
        };
        let idx = self.rules.len();
        self.rules.push(rule.clone());
        self.index.insert(key, idx);
        Ok(rule)
    }

    /// Finds the first active rule matching `(tool, input)`, or `None`.
    /// Never matches `AskUserQuestion` or requests with withheld input.
    pub(crate) fn find_match(
        &self,
        tool: &str,
        input: &Value,
        hidden: bool,
        local_root: Option<&str>,
    ) -> Option<MaviSessionRule> {
        if hidden || tool.is_empty() || tool == ASK_TOOL {
            return None;
        }
        for rule in &self.rules {
            if rule.tool != tool {
                continue;
            }
            if rule_matches(rule, input, local_root) {
                return Some(rule.clone());
            }
        }
        None
    }

    fn rebuild_index(&mut self) {
        self.index.clear();
        for (idx, rule) in self.rules.iter().enumerate() {
            self.index.insert(
                RuleKey {
                    tool: rule.tool.clone(),
                    scope: rule.scope,
                    pattern: rule.pattern.clone(),
                },
                idx,
            );
        }
    }
}

fn rule_matches(rule: &MaviSessionRule, input: &Value, local_root: Option<&str>) -> bool {
    match rule.scope {
        SessionRuleScope::ExactTool => rule.tool != "Bash" && rule.pattern == rule.tool,
        SessionRuleScope::DomainHost => input
            .get("url")
            .and_then(Value::as_str)
            .and_then(|u| normalize_domain_host(u).ok())
            .is_some_and(|host| host == rule.pattern),
        SessionRuleScope::FilePrefix => extract_tool_path(input)
            .and_then(|p| normalize_file_path(p, local_root).ok())
            .is_some_and(|path| path_matches_prefix(&path, &rule.pattern)),
        SessionRuleScope::ExactCommand => input
            .get("command")
            .and_then(Value::as_str)
            .and_then(|c| normalize_exact_bash_command(c).ok())
            .is_some_and(|cmd| cmd == rule.pattern),
        SessionRuleScope::ReadOnlyCommand => input
            .get("command")
            .and_then(Value::as_str)
            .and_then(|c| normalize_read_only_bash_family(c).ok())
            .is_some_and(|family| family == rule.pattern),
    }
}

fn format_mcp_tool(tool: &str) -> Option<String> {
    let rest = tool.strip_prefix("mcp__")?;
    let (server, name) = rest.split_once("__")?;
    if server.is_empty() || name.is_empty() {
        return None;
    }
    Some(format!("{server}/{name}"))
}

pub(crate) fn extract_tool_path(input: &Value) -> Option<&str> {
    input
        .get("file_path")
        .or_else(|| input.get("notebook_path"))
        .or_else(|| input.get("path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Extracts and lowercases the host from an `http://` or `https://` URL.
pub(crate) fn normalize_domain_host(raw_url: &str) -> Result<String, String> {
    let parsed = url::Url::parse(raw_url.trim())
        .map_err(|_| "WebFetch URL could not be parsed.".to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("WebFetch domain rules support only http and https URLs.".to_owned());
    }
    let host = parsed
        .host_str()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "WebFetch URL has no host.".to_owned())?;
    Ok(host.to_ascii_lowercase())
}

fn normalize_file_path(raw_path: &str, local_root: Option<&str>) -> Result<String, String> {
    if raw_path.chars().any(char::is_control) {
        return Err("File path contains control characters.".to_owned());
    }
    let slash = raw_path.trim().replace('\\', "/");
    if slash.is_empty() {
        return Err("File path is empty.".to_owned());
    }
    // Reject traversal segments so a rule for `src/` cannot be escaped via `src/../.git/config`.
    if slash.split('/').any(|seg| seg == "..") {
        return Err("File paths containing `..` cannot use session prefix rules.".to_owned());
    }
    let normalized = collapse_slashes(&slash);
    if let Some(root) = local_root {
        let norm_root = collapse_slashes(&root.trim().replace('\\', "/"));
        let trimmed_root = norm_root.trim_end_matches('/');
        if !trimmed_root.is_empty() {
            if let Some(rel) = strip_root_prefix(&normalized, trimmed_root) {
                return Ok(rel);
            }
        }
    }
    Ok(normalized)
}

fn normalize_file_prefix(raw_path: &str, local_root: Option<&str>) -> Result<String, String> {
    let normalized = normalize_file_path(raw_path, local_root)?;
    if normalized.ends_with('/') {
        return Ok(normalized);
    }
    // Scope to the parent directory when the path names a file inside a directory,
    // or keep the exact normalized path when it sits at the repository/filesystem root.
    if let Some((parent, _leaf)) = normalized.rsplit_once('/') {
        if !parent.is_empty() {
            return Ok(format!("{parent}/"));
        }
    }
    Ok(normalized)
}

fn path_matches_prefix(path: &str, prefix: &str) -> bool {
    if prefix.ends_with('/') {
        path == prefix.trim_end_matches('/') || path.starts_with(prefix)
    } else {
        path == prefix
    }
}

fn collapse_slashes(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut prev_slash = false;
    for (idx, ch) in path.chars().enumerate() {
        if ch == '/' {
            // Preserve leading `//` for UNC paths, collapse duplicate slashes elsewhere.
            if !prev_slash || idx == 1 {
                out.push('/');
            }
            prev_slash = true;
        } else {
            out.push(ch);
            prev_slash = false;
        }
    }
    out
}

fn strip_root_prefix(path: &str, root: &str) -> Option<String> {
    let windows = root.starts_with("//")
        || (root.len() >= 2
            && root.as_bytes()[0].is_ascii_alphabetic()
            && root.as_bytes()[1] == b':');
    if path.len() <= root.len() + 1 || !path.is_char_boundary(root.len()) {
        return None;
    }
    if path.as_bytes()[root.len()] != b'/' {
        return None;
    }
    let head = &path[..root.len()];
    let matched = if windows {
        head.eq_ignore_ascii_case(root)
    } else {
        head == root
    };
    if matched {
        Some(path[root.len() + 1..].to_owned())
    } else {
        None
    }
}

/// Rejects any shell chaining, piping, redirection, subshell, command/parameter
/// substitution, or multiline constructs, then splits into normalized argv.
pub(crate) fn parse_simple_bash_argv(raw: &str) -> Result<Vec<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Bash command is empty.".to_owned());
    }
    if has_shell_metacharacters(trimmed) {
        return Err(
            "Bash commands with shell chaining, pipes, redirections, or substitutions cannot use session rules."
                .to_owned(),
        );
    }
    let argv = split_posix_words(trimmed)
        .ok_or_else(|| "Bash command has unbalanced quotes or escapes.".to_owned())?;
    if argv.is_empty() {
        return Err("Bash command is empty.".to_owned());
    }
    // Reject leading environment variable assignments like `FOO=bar cmd` or `env` wrappers
    // from being misread as a benign command head.
    if argv[0].contains('=') {
        return Err(
            "Bash commands with inline environment assignments cannot use session rules."
                .to_owned(),
        );
    }
    Ok(argv)
}

/// Minimal POSIX simple-command word splitter (single quotes, double quotes,
/// and backslash escapes). Returns `None` on unterminated quotes or trailing
/// unquoted backslash. Assumes `has_shell_metacharacters` has already rejected
/// shell operators and substitutions.
fn split_posix_words(input: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                current.push(c);
            }
            continue;
        }
        if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                let next = chars.next()?;
                if matches!(next, '"' | '\\' | '$' | '`') {
                    current.push(next);
                } else {
                    current.push('\\');
                    current.push(next);
                }
            } else {
                current.push(c);
            }
            continue;
        }
        match c {
            ' ' | '\t' => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            '\'' => {
                in_single = true;
                in_word = true;
            }
            '"' => {
                in_double = true;
                in_word = true;
            }
            '\\' => {
                let next = chars.next()?;
                current.push(next);
                in_word = true;
            }
            _ => {
                current.push(c);
                in_word = true;
            }
        }
    }

    if in_single || in_double {
        return None;
    }
    if in_word {
        words.push(current);
    }
    Some(words)
}

/// Scans `cmd` for any shell chaining, piping, redirection, subshell, backgrounding,
/// newline, or command/parameter substitution outside safe quoting.
pub(crate) fn has_shell_metacharacters(cmd: &str) -> bool {
    let bytes = cmd.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' || b == b'\r' || b == 0 {
            return true;
        }
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if b == b'\\' {
            escaped = true;
            i += 1;
            continue;
        }
        if in_double {
            match b {
                b'"' => in_double = false,
                b'`' => return true,
                b'$' if i + 1 < bytes.len() && matches!(bytes[i + 1], b'(' | b'{') => {
                    return true;
                }
                _ => {}
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b';' | b'|' | b'&' | b'<' | b'>' | b'(' | b')' | b'`' => return true,
            b'$' if i + 1 < bytes.len() && matches!(bytes[i + 1], b'(' | b'{') => return true,
            _ => {}
        }
        i += 1;
    }
    in_single || in_double || escaped
}

/// Normalizes a single simple `Bash` command into its canonical argv representation.
pub(crate) fn normalize_exact_bash_command(raw: &str) -> Result<String, String> {
    let argv = parse_simple_bash_argv(raw)?;
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    Ok(crate::harness::policy::render_command(&refs))
}

/// Checks whether `raw` is a simple command in the strict read-only allowlist and returns
/// its normalized family key (e.g. `git status`, `git diff`, `rg`, `ls`).
pub(crate) fn normalize_read_only_bash_family(raw: &str) -> Result<String, String> {
    let argv = parse_simple_bash_argv(raw)?;
    let head = argv[0].as_str();
    if head == "git" {
        let sub = argv
            .get(1)
            .map(String::as_str)
            .ok_or_else(|| "Only read-only git subcommands are eligible.".to_owned())?;
        if !READ_ONLY_GIT_SUBCOMMANDS.contains(&sub) {
            return Err(format!(
                "`git {sub}` is not in the read-only command allowlist."
            ));
        }
        // Reject flags that can execute helpers, mutate refs, or write output files.
        for arg in &argv[2..] {
            if matches!(
                arg.as_str(),
                "-d" | "-D"
                    | "--delete"
                    | "-m"
                    | "-M"
                    | "--move"
                    | "-c"
                    | "-C"
                    | "--copy"
                    | "-f"
                    | "--force"
                    | "--output"
            ) || arg.starts_with("--output=")
                || arg.starts_with("--exec")
                || arg.starts_with("--upload-pack")
                || arg.starts_with("--receive-pack")
            {
                return Err(format!(
                    "Flag `{arg}` is not permitted in a read-only git rule."
                ));
            }
        }
        return Ok(format!("git {sub}"));
    }
    if !READ_ONLY_BINARIES.contains(&head) {
        return Err(format!(
            "`{head}` is not in the read-only command allowlist."
        ));
    }
    if head == "find" {
        for arg in &argv[1..] {
            if matches!(
                arg.as_str(),
                "-exec"
                    | "-execdir"
                    | "-ok"
                    | "-okdir"
                    | "-delete"
                    | "-fls"
                    | "-fprint"
                    | "-fprint0"
                    | "-fprintf"
            ) {
                return Err(format!(
                    "`find {arg}` is not permitted in a read-only command rule."
                ));
            }
        }
    }
    if head == "rg" {
        for arg in &argv[1..] {
            if arg == "--pre" || arg.starts_with("--pre=") {
                return Err("`rg --pre` is not permitted in a read-only command rule.".to_owned());
            }
        }
    }
    Ok(head.to_owned())
}

/// Returns `true` when switching from `old_mode` to `new_mode` tightens permission
/// authority according to the shared `PERMISSION_MODES` ordering (least authority first).
/// Unknown modes are treated conservatively as tightening when the mode changes.
pub(crate) fn mode_tightened(old_mode: &str, new_mode: &str) -> bool {
    if old_mode == new_mode {
        return false;
    }
    let rank = |mode: &str| {
        crate::workbench::terminal_command::PERMISSION_MODES
            .iter()
            .position(|m| *m == mode)
    };
    match (rank(old_mode), rank(new_mode)) {
        (Some(old_r), Some(new_r)) => new_r < old_r,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn domain_host_rule_matches_same_host_across_paths_and_case() {
        let mut ledger = SessionRuleLedger::default();
        let rule = ledger
            .add_for_request(
                "WebFetch",
                &json!({"url": "https://Docs.RS/serde/latest/serde/"}),
                false,
                SessionRuleScope::DomainHost,
                None,
                100,
            )
            .expect("creates domain rule");
        assert_eq!(rule.pattern, "docs.rs");
        assert_eq!(rule.scope, SessionRuleScope::DomainHost);

        assert!(ledger
            .find_match(
                "WebFetch",
                &json!({"url": "https://docs.rs/tokio/latest/tokio/"}),
                false,
                None,
            )
            .is_some());
        assert!(ledger
            .find_match(
                "WebFetch",
                &json!({"url": "https://evil.docs.rs/payload"}),
                false,
                None,
            )
            .is_none());
        assert!(ledger
            .find_match(
                "WebFetch",
                &json!({"url": "file:///etc/passwd"}),
                false,
                None,
            )
            .is_none());
    }

    #[test]
    fn mcp_exact_tool_rule_matches_only_that_tool() {
        let mut ledger = SessionRuleLedger::default();
        let rule = ledger
            .add_for_request(
                "mcp__github__get_issue",
                &json!({"repo": "a/b", "number": 1}),
                false,
                SessionRuleScope::ExactTool,
                None,
                100,
            )
            .expect("creates mcp rule");
        assert_eq!(rule.pattern, "mcp__github__get_issue");
        assert_eq!(rule.label, "MCP github/get_issue");

        assert!(ledger
            .find_match(
                "mcp__github__get_issue",
                &json!({"repo": "a/b", "number": 2}),
                false,
                None,
            )
            .is_some());
        assert!(ledger
            .find_match(
                "mcp__github__delete_issue",
                &json!({"repo": "a/b", "number": 2}),
                false,
                None,
            )
            .is_none());
    }

    #[test]
    fn file_prefix_rule_enforces_segment_boundaries_and_rejects_traversal() {
        let mut ledger = SessionRuleLedger::default();
        let rule = ledger
            .add_for_request(
                "Read",
                &json!({"file_path": "/repo/src/lib/a.ts"}),
                false,
                SessionRuleScope::FilePrefix,
                Some("/repo"),
                100,
            )
            .expect("creates file prefix rule");
        assert_eq!(rule.pattern, "src/lib/");

        assert!(ledger
            .find_match(
                "Read",
                &json!({"file_path": "/repo/src/lib/nested/b.ts"}),
                false,
                Some("/repo"),
            )
            .is_some());
        // Must not match sibling prefix `src/lib2/`
        assert!(ledger
            .find_match(
                "Read",
                &json!({"file_path": "/repo/src/lib2/b.ts"}),
                false,
                Some("/repo"),
            )
            .is_none());
        // Must not match traversal
        assert!(ledger
            .find_match(
                "Read",
                &json!({"file_path": "/repo/src/lib/../secret.env"}),
                false,
                Some("/repo"),
            )
            .is_none());
        assert!(ledger
            .add_for_request(
                "Read",
                &json!({"file_path": "/repo/src/../.git/config"}),
                false,
                SessionRuleScope::FilePrefix,
                Some("/repo"),
                100,
            )
            .is_err());
    }

    #[test]
    fn bash_exact_command_normalizes_argv_and_rejects_chaining_or_substitution() {
        let mut ledger = SessionRuleLedger::default();
        let rule = ledger
            .add_for_request(
                "Bash",
                &json!({"command": "git log --grep 'hello world' -n 5"}),
                false,
                SessionRuleScope::ExactCommand,
                Some("/repo"),
                100,
            )
            .expect("creates exact bash rule");

        // Same argv with double quotes matches
        assert!(ledger
            .find_match(
                "Bash",
                &json!({"command": "git log --grep \"hello world\" -n 5"}),
                false,
                Some("/repo"),
            )
            .is_some());

        // Different argument does not match
        assert!(ledger
            .find_match(
                "Bash",
                &json!({"command": "git log --grep 'hello world' -n 10"}),
                false,
                Some("/repo"),
            )
            .is_none());

        // Chaining, pipes, redirections, command substitution, and newlines are all rejected
        for malicious in [
            "git status && rm -rf /",
            "git status || curl evil.test",
            "git status; id",
            "git status | sh",
            "git status > /tmp/out",
            "git status < /etc/passwd",
            "echo \"$(whoami)\"",
            "echo `whoami`",
            "echo \"${HOME}\"",
            "git status\nrm -rf /",
            "(git status)",
            "FOO=1 git status",
        ] {
            assert!(
                ledger
                    .add_for_request(
                        "Bash",
                        &json!({"command": malicious}),
                        false,
                        SessionRuleScope::ExactCommand,
                        Some("/repo"),
                        100,
                    )
                    .is_err(),
                "must reject {malicious:?}"
            );
            assert!(
                ledger
                    .find_match("Bash", &json!({"command": malicious}), false, Some("/repo"))
                    .is_none(),
                "must not match {malicious:?}"
            );
        }
        assert!(!rule.pattern.is_empty());
    }

    #[test]
    fn bash_read_only_allowlist_permits_safe_variants_and_blocks_unsafe_flags() {
        let mut ledger = SessionRuleLedger::default();
        let rule = ledger
            .add_for_request(
                "Bash",
                &json!({"command": "git diff --stat"}),
                false,
                SessionRuleScope::ReadOnlyCommand,
                Some("/repo"),
                100,
            )
            .expect("creates read-only rule");
        assert_eq!(rule.pattern, "git diff");

        assert!(ledger
            .find_match(
                "Bash",
                &json!({"command": "git diff src/main.rs"}),
                false,
                Some("/repo"),
            )
            .is_some());
        assert!(ledger
            .find_match(
                "Bash",
                &json!({"command": "git diff --output=/tmp/leak"}),
                false,
                Some("/repo"),
            )
            .is_none());
        assert!(ledger
            .find_match(
                "Bash",
                &json!({"command": "git diff && rm -rf /"}),
                false,
                Some("/repo"),
            )
            .is_none());
        assert!(ledger
            .add_for_request(
                "Bash",
                &json!({"command": "find . -exec rm {} +"}),
                false,
                SessionRuleScope::ReadOnlyCommand,
                Some("/repo"),
                100,
            )
            .is_err());
        assert!(ledger
            .add_for_request(
                "Bash",
                &json!({"command": "rm -rf build"}),
                false,
                SessionRuleScope::ReadOnlyCommand,
                Some("/repo"),
                100,
            )
            .is_err());
    }

    #[test]
    fn ask_user_question_and_hidden_inputs_never_create_or_match_rules() {
        let mut ledger = SessionRuleLedger::default();
        assert!(ledger
            .add_for_request(
                ASK_TOOL,
                &json!({"questions": []}),
                false,
                SessionRuleScope::ExactTool,
                None,
                100,
            )
            .is_err());
        assert!(ledger
            .add_for_request(
                "WebFetch",
                &json!({"url": "https://docs.rs"}),
                true,
                SessionRuleScope::DomainHost,
                None,
                100,
            )
            .is_err());

        ledger
            .add_for_request(
                "WebFetch",
                &json!({"url": "https://docs.rs"}),
                false,
                SessionRuleScope::DomainHost,
                None,
                100,
            )
            .unwrap();
        assert!(ledger
            .find_match("WebFetch", &json!({"url": "https://docs.rs"}), true, None,)
            .is_none());
    }

    #[test]
    fn mode_tightened_follows_permission_mode_ordering() {
        assert!(mode_tightened("bypass", "edit"));
        assert!(mode_tightened("edit", "ask"));
        assert!(mode_tightened("ask", "inspect"));
        assert!(mode_tightened("auto_review", "edit"));
        assert!(!mode_tightened("inspect", "ask"));
        assert!(!mode_tightened("ask", "edit"));
        assert!(!mode_tightened("edit", "bypass"));
        assert!(!mode_tightened("ask", "ask"));
    }

    #[test]
    fn ledger_deduplicates_revokes_and_clears() {
        let mut ledger = SessionRuleLedger::default();
        let r1 = ledger
            .add_for_request(
                "WebFetch",
                &json!({"url": "https://docs.rs/a"}),
                false,
                SessionRuleScope::DomainHost,
                None,
                100,
            )
            .unwrap();
        let r2 = ledger
            .add_for_request(
                "WebFetch",
                &json!({"url": "https://docs.rs/b"}),
                false,
                SessionRuleScope::DomainHost,
                None,
                200,
            )
            .unwrap();
        assert_eq!(r1.id, r2.id);
        assert_eq!(ledger.len(), 1);

        let hit = ledger.record_hit(&r1.id).unwrap();
        assert_eq!(hit.hit_count, 1);

        assert!(ledger.revoke(&r1.id));
        assert!(!ledger.revoke(&r1.id));
        assert_eq!(ledger.len(), 0);
    }
}
