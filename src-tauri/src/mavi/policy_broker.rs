//! Centralized Mavi policy broker.
//!
//! Enforces one backend-agnostic policy boundary across local Claude, Codex,
//! and ACP Mavi sessions:
//!
//! 1. **Launch-time gating**:
//!    - Local Claude launches inject `waylode-hook` (`PreToolUse`) via
//!      [`crate::workbench::terminal_command::with_launch_flags`].
//!    - Local Codex and ACP launches attach a Waylode-managed command-gate
//!      shell wrapper (`SHELL` + `WAYLODE_MAVI_SHELL_GATE`) backed by
//!      `waylode-hook command-gate`.
//!    - **Strict fail-closed fallback**: if `waylode-hook` or the command-gate
//!      wrapper cannot be initialized, unattended modes (`auto_review`,
//!      `preapproved`, `bypass`) are refused.
//! 2. **Interactive permission evaluation**:
//!    - Every permission request (`can_use_tool`) is normalized into a
//!      [`CanonicalApprovalPayload`] carrying typed `command`, `argv`,
//!      `file_path`, `risk_verdict`, `total_bytes`, and `redacted` metadata.
//!    - Every interactive request is evaluated through
//!      [`crate::harness::judge_command`] (for shell commands) and
//!      [`crate::harness::check_file`] (for file mutations) so verdicts are
//!      recorded in the ledger and attached to the approval payload.

use crate::harness::{self, PolicyStatus, PolicyVerdict};
use crate::mavi::session::MaviTarget;
use crate::workbench::claude_hook::{self, HookInjection};
use crate::workbench::terminal_command::{self, LaunchOptions};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Modes that let an agent execute actions without per-step human approval.
pub(crate) const UNATTENDED_MODES: [&str; 3] = ["auto_review", "preapproved", "bypass"];

/// Environment variables injected into Codex and ACP local launches when the
/// Waylode command-gate wrapper is attached.
pub const ENV_POLICY_GATE: &str = "WAYLODE_MAVI_POLICY_GATE";
pub const ENV_POLICY_REPO: &str = "WAYLODE_MAVI_POLICY_REPO";
pub const ENV_SHELL_GATE: &str = "WAYLODE_MAVI_SHELL_GATE";
pub const ENV_REAL_SHELL: &str = "WAYLODE_REAL_SHELL";
pub const ENV_HOOK_PATH: &str = "WAYLODE_HOOK_PATH";

/// Returns `true` for modes that execute commands without interactive prompts.
pub fn is_unattended_mode(mode: &str) -> bool {
    UNATTENDED_MODES.contains(&mode.trim())
}

/// Refusal message when an unattended mode is requested but the local policy
/// gate (`waylode-hook` or command-gate wrapper) could not be initialized.
pub fn unattended_gate_refusal(mode: &str, reason: &str) -> String {
    format!(
        "Cannot start Mavi in unattended mode '{mode}' without Waylode's command gate: {reason}"
    )
}

/// Structured policy risk verdict attached to every canonical approval payload
/// and to `mavi_answered` timeline notes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRiskVerdict {
    pub status: PolicyStatus,
    pub checked: bool,
    pub target: String,
    pub rule: String,
    pub severity: String,
    pub reason: String,
    pub detail: String,
    pub detail_code: String,
    pub high_risk: bool,
    pub blocks: bool,
}

impl ApprovalRiskVerdict {
    pub fn from_policy_verdict(verdict: &PolicyVerdict) -> Self {
        let blocks = verdict.blocks() || verdict.gate_failed();
        let high_risk = blocks
            || matches!(
                verdict.status,
                PolicyStatus::Blocked
                    | PolicyStatus::Warned
                    | PolicyStatus::Degraded
                    | PolicyStatus::Demoted
            )
            || matches!(
                verdict.severity.to_ascii_lowercase().as_str(),
                "high" | "critical" | "error"
            );
        Self {
            status: verdict.status,
            checked: verdict.checked,
            target: verdict.target.clone(),
            rule: verdict.rule.clone(),
            severity: verdict.severity.clone(),
            reason: verdict.reason.clone(),
            detail: verdict.detail.clone(),
            detail_code: verdict.detail_code.clone(),
            high_risk,
            blocks,
        }
    }

    pub fn clean(target: impl Into<String>) -> Self {
        Self {
            status: PolicyStatus::Allowed,
            checked: true,
            target: target.into(),
            rule: String::new(),
            severity: String::new(),
            reason: String::new(),
            detail: String::new(),
            detail_code: String::new(),
            high_risk: false,
            blocks: false,
        }
    }

    pub fn unchecked(
        target: impl Into<String>,
        detail_code: impl Into<String>,
        detail: impl Into<String>,
        high_risk: bool,
    ) -> Self {
        Self {
            status: PolicyStatus::Unchecked,
            checked: false,
            target: target.into(),
            rule: String::new(),
            severity: if high_risk {
                "high".into()
            } else {
                String::new()
            },
            reason: String::new(),
            detail: detail.into(),
            detail_code: detail_code.into(),
            high_risk,
            blocks: false,
        }
    }

    pub fn blocked_destructive(target: impl Into<String>, rule: &str, reason: &str) -> Self {
        Self {
            status: PolicyStatus::Blocked,
            checked: true,
            target: target.into(),
            rule: rule.to_owned(),
            severity: "high".to_owned(),
            reason: reason.to_owned(),
            detail: String::new(),
            detail_code: String::new(),
            high_risk: true,
            blocks: true,
        }
    }

    /// Human-readable refusal message when `self.blocks` is true.
    pub fn refusal_message(&self) -> String {
        if !self.reason.is_empty() {
            if self.rule.is_empty() {
                format!("Blocked by Mavi policy broker: {}", self.reason)
            } else {
                format!(
                    "Blocked by Mavi policy broker [{}]: {}",
                    self.rule, self.reason
                )
            }
        } else if !self.detail.is_empty() {
            format!("Blocked by Mavi policy broker: {}", self.detail)
        } else {
            "Blocked by Mavi policy broker.".to_owned()
        }
    }
}

/// Canonical backend-agnostic approval payload attached to every Mavi
/// `can_use_tool` permission request under `request.mavi_approval`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanonicalApprovalPayload {
    pub tool_name: String,
    pub command: Option<String>,
    pub argv: Option<Vec<String>>,
    pub file_path: Option<String>,
    pub risk_verdict: ApprovalRiskVerdict,
    pub total_bytes: usize,
    pub redacted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidden_reason: Option<String>,
}

/// Extracted canonical fields from any backend's tool input (Claude, Codex, ACP).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractedApprovalFields {
    pub command: Option<String>,
    pub argv: Option<Vec<String>>,
    pub file_path: Option<String>,
}

/// Extracts canonical `command`, `argv`, and `file_path` fields from Claude,
/// Codex, or ACP permission request inputs.
pub fn extract_canonical_fields(tool_name: &str, input: &Value) -> ExtractedApprovalFields {
    let mut out = ExtractedApprovalFields::default();

    let raw_input = input.get("raw_input");

    // 1. argv extraction (`argv` or `args`, top-level or inside `raw_input`).
    let argv_val = input
        .get("argv")
        .or_else(|| input.get("args"))
        .or_else(|| raw_input.and_then(|r| r.get("argv").or_else(|| r.get("args"))));
    if let Some(arr) = argv_val.and_then(Value::as_array) {
        let parsed: Vec<String> = arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        if !parsed.is_empty() {
            out.argv = Some(parsed);
        }
    }

    // 2. command extraction (`command` or `cmd`, top-level or inside `raw_input`).
    let cmd_val = input
        .get("command")
        .or_else(|| input.get("cmd"))
        .or_else(|| raw_input.and_then(|r| r.get("command").or_else(|| r.get("cmd"))));
    match cmd_val {
        Some(Value::String(s)) if !s.trim().is_empty() => {
            out.command = Some(s.clone());
        }
        Some(Value::Array(arr)) => {
            let parts: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            if !parts.is_empty() {
                if out.argv.is_none() {
                    out.argv = Some(parts.clone());
                }
                let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
                out.command = Some(harness::render_command(&refs));
            }
        }
        _ => {}
    }

    // If `argv` was present without `command`, render `command` from `argv`.
    if out.command.is_none() {
        if let Some(argv) = &out.argv {
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            out.command = Some(harness::render_command(&refs));
        }
    }

    // If `command` was present without `argv`, split into shell words for argv.
    if out.argv.is_none() {
        if let Some(cmd) = &out.command {
            let split = split_shell_words(cmd);
            if !split.is_empty() {
                out.argv = Some(split);
            }
        }
    }

    // 3. file_path extraction for file-mutation tools.
    let path_val = input
        .get("file_path")
        .or_else(|| input.get("notebook_path"))
        .or_else(|| input.get("path"))
        .or_else(|| {
            raw_input.and_then(|r| {
                r.get("file_path")
                    .or_else(|| r.get("notebook_path"))
                    .or_else(|| r.get("path"))
            })
        })
        .or_else(|| {
            input
                .get("changes")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|entry| {
                    entry
                        .get("path")
                        .or_else(|| entry.get("file_path"))
                        .or_else(|| entry.get("filePath"))
                })
        });
    if let Some(path) = path_val
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        out.file_path = Some(path.to_owned());
    } else if matches!(tool_name, "Edit" | "Write" | "MultiEdit" | "NotebookEdit") {
        if let Some(first) = input
            .get("files")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            out.file_path = Some(first.to_owned());
        }
    }

    out
}

/// Minimal POSIX-like word splitter for deriving `argv` from a command string.
fn split_shell_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for ch in command.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' if !in_single => escaped = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            c if c.is_whitespace() && !in_single && !in_double => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// Built-in destructive-command guardrail applied when the external MANVI
/// harness sidecar is not installed (`Unchecked` / `not_installed`).
///
/// Ensures destructive commands (`rm -rf /`, `git push --force`, `git reset --hard`,
/// `mkfs`, `dd of=/dev/...`, `curl ... | sh`, etc.) are blocked consistently
/// across Claude, Codex, and ACP even without the optional external sidecar.
pub fn detect_destructive_command(command: &str) -> Option<(&'static str, &'static str)> {
    let normalized = command.trim();
    if normalized.is_empty() {
        return None;
    }
    let lower = normalized.to_ascii_lowercase();
    let tokens: Vec<&str> = lower.split_whitespace().collect();

    // Check `rm` with recursive + force flags targeting root, home, or wildcard.
    for (idx, tok) in tokens.iter().enumerate() {
        if *tok == "rm" || tok.ends_with("/rm") {
            let mut has_r = false;
            let mut has_f = false;
            let mut dangerous_target = false;
            for arg in &tokens[idx + 1..] {
                if *arg == "&&" || *arg == ";" || *arg == "||" || *arg == "|" {
                    break;
                }
                if arg.starts_with("--") {
                    if *arg == "--recursive" {
                        has_r = true;
                    } else if *arg == "--force" {
                        has_f = true;
                    }
                } else if arg.starts_with('-') && arg.len() > 1 {
                    if arg.contains('r') {
                        has_r = true;
                    }
                    if arg.contains('f') {
                        has_f = true;
                    }
                } else if matches!(
                    *arg,
                    "/" | "/*" | "~" | "~/" | "$home" | "${home}" | "." | ".." | "*"
                ) || arg.starts_with("/etc")
                    || arg.starts_with("/usr")
                    || arg.starts_with("/var")
                    || arg.starts_with("/bin")
                    || arg.starts_with("/System")
                {
                    dangerous_target = true;
                }
            }
            if has_r && has_f && dangerous_target {
                return Some((
                    "mavi.destructive_rm",
                    "Recursive forced deletion of a critical or broad path is blocked.",
                ));
            }
            if has_r && has_f {
                return Some((
                    "mavi.destructive_rm",
                    "Recursive forced deletion (`rm -rf`) is blocked by Mavi's policy broker.",
                ));
            }
        }
    }

    // Force push to git remote.
    if lower.contains("git ") && lower.contains(" push ") {
        let has_force = tokens.iter().any(|t| {
            *t == "--force" || *t == "-f" || *t == "--force-with-lease" || t.starts_with("--force=")
        });
        if has_force {
            return Some((
                "mavi.git_force_push",
                "Force-pushing Git history is blocked by Mavi's policy broker.",
            ));
        }
    }

    // Destructive git reset / clean.
    if lower.contains("git ")
        && (lower.contains("reset --hard")
            || lower.contains("clean -f")
            || lower.contains("clean -fd")
            || lower.contains("clean -fx"))
    {
        return Some((
            "mavi.git_destructive_reset",
            "Destructive Git reset/clean that discards uncommitted work is blocked.",
        ));
    }

    // Disk/filesystem wipe or raw device overwrite.
    if tokens
        .iter()
        .any(|t| *t == "mkfs" || t.starts_with("mkfs.") || *t == "wipefs")
        || (lower.contains("dd ") && lower.contains("of=/dev/"))
    {
        return Some((
            "mavi.destructive_disk_op",
            "Raw disk or filesystem overwrite command is blocked.",
        ));
    }

    // Remote script piped straight into a shell.
    if (lower.contains("curl ") || lower.contains("wget "))
        && (lower.contains("| sh")
            || lower.contains("| bash")
            || lower.contains("| zsh")
            || lower.contains("|sh")
            || lower.contains("|bash"))
    {
        return Some((
            "mavi.remote_pipe_shell",
            "Piping remote content directly into a shell is blocked.",
        ));
    }

    None
}

/// Evaluates a permission request through the centralized policy broker:
/// - Shell commands go through [`harness::judge_command`] (recording the
///   verdict in the ledger) plus the built-in destructive guardrail when the
///   external MANVI sidecar is absent.
/// - File mutations go through [`harness::check_file`].
pub fn evaluate_permission_request(
    target: &MaviTarget,
    tool_name: &str,
    input: &Value,
) -> ApprovalRiskVerdict {
    if tool_name == super::wire::ASK_TOOL {
        return ApprovalRiskVerdict::clean(tool_name);
    }

    let fields = extract_canonical_fields(tool_name, input);

    let root = match target {
        MaviTarget::Local { root } => root.as_str(),
        MaviTarget::Ssh { .. } => {
            if let Some(cmd) = &fields.command {
                if let Some((rule, reason)) = detect_destructive_command(cmd) {
                    return ApprovalRiskVerdict::blocked_destructive(cmd.clone(), rule, reason);
                }
            }
            return ApprovalRiskVerdict::unchecked(
                fields
                    .command
                    .or(fields.file_path)
                    .unwrap_or_else(|| tool_name.to_owned()),
                "remote_ssh",
                "Waylode's local harness policy does not run on remote SSH hosts.",
                false,
            );
        }
    };

    // Shell command evaluation via `harness::judge_command`.
    if let Some(cmd) = &fields.command {
        let argv_owned: Vec<String> = fields
            .argv
            .clone()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| vec!["sh".to_owned(), "-c".to_owned(), cmd.clone()]);
        let argv_refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let harness_verdict = match harness::judge_command(root, &argv_refs) {
            Ok(v) => ApprovalRiskVerdict::from_policy_verdict(&v),
            Err(err) => ApprovalRiskVerdict::unchecked(cmd.clone(), "no_checkout", err, false),
        };
        if harness_verdict.blocks {
            return harness_verdict;
        }
        // When the external harness sidecar is not installed, still enforce
        // the built-in destructive-command guardrail so destructive commands
        // are never silently allowed.
        if !harness_verdict.checked {
            if let Some((rule, reason)) = detect_destructive_command(cmd) {
                return ApprovalRiskVerdict::blocked_destructive(cmd.clone(), rule, reason);
            }
        }
        return harness_verdict;
    }

    // File-mutation evaluation via `harness::check_file`.
    let is_file_mutation = matches!(tool_name, "Edit" | "Write" | "MultiEdit" | "NotebookEdit");
    if is_file_mutation {
        if let Some(file_path) = &fields.file_path {
            let op = match tool_name {
                "Write" => "write",
                _ => "modify",
            };
            let verdict = harness::check_file(root, file_path, op, None);
            return ApprovalRiskVerdict::from_policy_verdict(&verdict);
        }
    }

    ApprovalRiskVerdict::clean(tool_name)
}

/// Enforces the centralized policy broker on interactive `Session::answer`.
///
/// Always evaluates the request and returns the structured verdict. When
/// `decision == Decision::Allow` and the verdict blocks (or the gate failed),
/// returns `Err(refusal_message)` so the tool call is never forwarded as Allow.
pub(crate) fn enforce_answer_policy(
    target: &MaviTarget,
    tool_name: &str,
    input: &Value,
    decision: super::wire::Decision,
) -> Result<ApprovalRiskVerdict, (ApprovalRiskVerdict, String)> {
    let verdict = evaluate_permission_request(target, tool_name, input);
    if decision == super::wire::Decision::Allow && verdict.blocks {
        let msg = verdict.refusal_message();
        return Err((verdict, msg));
    }
    Ok(verdict)
}

/// Builds a [`CanonicalApprovalPayload`] for an incoming permission request.
pub fn build_canonical_approval(
    target: &MaviTarget,
    tool_name: &str,
    raw_input: &Value,
    total_bytes: usize,
    redacted: bool,
    hidden_reason: Option<String>,
) -> CanonicalApprovalPayload {
    let fields = extract_canonical_fields(tool_name, raw_input);
    let risk_verdict = evaluate_permission_request(target, tool_name, raw_input);
    CanonicalApprovalPayload {
        tool_name: tool_name.to_owned(),
        command: fields.command,
        argv: fields.argv,
        file_path: fields.file_path,
        risk_verdict,
        total_bytes,
        redacted,
        hidden_reason,
    }
}

/// Injects `claude_hook::for_launch("claude")` into local Claude launch
/// arguments via [`terminal_command::with_launch_flags`].
///
/// Enforces strict fail-closed fallback: if `waylode-hook` cannot be resolved,
/// unattended modes (`auto_review`, `preapproved`, `bypass`) are refused.
pub fn prepare_claude_launch(mode: &str, args: Vec<String>) -> Result<Vec<String>, String> {
    let hook = claude_hook::for_launch("claude");
    prepare_claude_launch_with_hook(mode, args, &hook)
}

/// Testable core of [`prepare_claude_launch`] taking an explicit
/// [`HookInjection`].
pub(crate) fn prepare_claude_launch_with_hook(
    mode: &str,
    args: Vec<String>,
    hook: &HookInjection,
) -> Result<Vec<String>, String> {
    match hook {
        HookInjection::Inject(path) => {
            let options = LaunchOptions {
                hook: Some(path.as_path()),
                ..LaunchOptions::default()
            };
            let with_flags =
                terminal_command::with_launch_flags(Some("claude"), &options, Some(args))?;
            Ok(with_flags.unwrap_or_default())
        }
        HookInjection::BinaryMissing(reason) => {
            if is_unattended_mode(mode) {
                return Err(unattended_gate_refusal(mode, reason));
            }
            Ok(args)
        }
        HookInjection::NotApplicable => {
            if is_unattended_mode(mode) {
                return Err(unattended_gate_refusal(
                    mode,
                    "waylode-hook is not applicable for this launch",
                ));
            }
            Ok(args)
        }
    }
}

/// Result of preparing the Waylode-managed command-gate wrapper for local
/// Codex or ACP launches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandGateWrapper {
    pub wrapper_path: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
}

/// Prepares the Waylode-managed command-gate wrapper for a local Codex or ACP
/// session.
///
/// Enforces strict fail-closed fallback: if `waylode-hook` cannot be found or
/// the wrapper script cannot be created, unattended modes (`auto_review`,
/// `preapproved`, `bypass`) are refused.
pub fn prepare_command_gate_wrapper(
    repo_root: &str,
    mode: &str,
) -> Result<CommandGateWrapper, String> {
    let hook = claude_hook::for_launch("claude");
    let wrapper_dir = default_wrapper_dir();
    prepare_command_gate_wrapper_with(repo_root, mode, &hook, &wrapper_dir)
}

fn default_wrapper_dir() -> PathBuf {
    std::env::temp_dir().join("waylode-mavi-policy-gate")
}

/// Testable core of [`prepare_command_gate_wrapper`].
pub(crate) fn prepare_command_gate_wrapper_with(
    repo_root: &str,
    mode: &str,
    hook: &HookInjection,
    wrapper_dir: &Path,
) -> Result<CommandGateWrapper, String> {
    let hook_path = match hook {
        HookInjection::Inject(path) => path.clone(),
        HookInjection::BinaryMissing(reason) => {
            if is_unattended_mode(mode) {
                return Err(unattended_gate_refusal(mode, reason));
            }
            return Ok(CommandGateWrapper {
                wrapper_path: None,
                env: BTreeMap::new(),
            });
        }
        HookInjection::NotApplicable => {
            if is_unattended_mode(mode) {
                return Err(unattended_gate_refusal(
                    mode,
                    "waylode-hook is not available for this launch",
                ));
            }
            return Ok(CommandGateWrapper {
                wrapper_path: None,
                env: BTreeMap::new(),
            });
        }
    };

    let wrapper_path = match ensure_shell_gate_wrapper(wrapper_dir) {
        Ok(path) => path,
        Err(reason) => {
            if is_unattended_mode(mode) {
                return Err(unattended_gate_refusal(mode, &reason));
            }
            log::warn!(
                target: "mavi",
                "Mavi command-gate wrapper unavailable for interactive session: {reason}"
            );
            return Ok(CommandGateWrapper {
                wrapper_path: None,
                env: BTreeMap::new(),
            });
        }
    };

    let real_shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty() && Path::new(s) != wrapper_path.as_path())
        .unwrap_or_else(|| "/bin/sh".to_owned());

    let mut env = BTreeMap::new();
    env.insert(ENV_POLICY_GATE.to_owned(), "1".to_owned());
    env.insert(ENV_POLICY_REPO.to_owned(), repo_root.to_owned());
    env.insert(
        ENV_HOOK_PATH.to_owned(),
        hook_path.to_string_lossy().into_owned(),
    );
    env.insert(
        ENV_SHELL_GATE.to_owned(),
        wrapper_path.to_string_lossy().into_owned(),
    );
    env.insert(ENV_REAL_SHELL.to_owned(), real_shell);
    #[cfg(unix)]
    env.insert(
        "SHELL".to_owned(),
        wrapper_path.to_string_lossy().into_owned(),
    );

    Ok(CommandGateWrapper {
        wrapper_path: Some(wrapper_path),
        env,
    })
}

/// Validates an ACP mode (matching Claude and Codex: `bypass` requires
/// `acknowledged == true`, and only `bypass` takes an acknowledgement).
pub fn validate_acp_mode(mode: &str, acknowledged: bool) -> Result<(), String> {
    let mode = mode.trim();
    if mode == "bypass" && !acknowledged {
        return Err("Bypass mode requires explicit acknowledgement.".into());
    }
    if mode != "bypass" && acknowledged {
        return Err("Only bypass mode takes an acknowledgement.".into());
    }
    match mode {
        "inspect" | "ask" | "plan" | "edit" | "preapproved" | "auto_review" | "bypass" => Ok(()),
        other => Err(format!("Unsupported permission mode for ACP: {other}")),
    }
}

/// POSIX shell wrapper script invoked via `SHELL` by local Codex / ACP
/// sessions. When called with `-c <cmd>` (or `-lc <cmd>`), it sends a
/// `PreToolUse`/`Bash` hook payload to `$WAYLODE_HOOK_PATH command-gate` and
/// blocks execution (exit 126) if the hook denies the command.
const SHELL_GATE_SCRIPT: &str = r#"#!/bin/sh
set -eu
REAL_SHELL="${WAYLODE_REAL_SHELL:-/bin/sh}"
HOOK_BIN="${WAYLODE_HOOK_PATH:-}"
REPO_DIR="${WAYLODE_MAVI_POLICY_REPO:-$PWD}"

if [ -n "$HOOK_BIN" ] && [ -x "$HOOK_BIN" ] && [ "$#" -ge 2 ]; then
  CMD=""
  case "$1" in
    -c|-lc|-cl)
      CMD="$2"
      ;;
  esac
  if [ -n "$CMD" ]; then
    ESCAPED_CMD=$(printf '%s' "$CMD" | sed 's/\\/\\\\/g; s/"/\\"/g' | tr '\n' ' ')
    ESCAPED_CWD=$(printf '%s' "$REPO_DIR" | sed 's/\\/\\\\/g; s/"/\\"/g')
    PAYLOAD="{\"hook_event_name\":\"PreToolUse\",\"tool_name\":\"Bash\",\"cwd\":\"${ESCAPED_CWD}\",\"tool_input\":{\"command\":\"${ESCAPED_CMD}\"}}"
    DECISION=$(printf '%s' "$PAYLOAD" | "$HOOK_BIN" command-gate 2>/dev/null || true)
    case "$DECISION" in
      *'"permissionDecision":"deny"'*|*'"permissionDecision": "deny"'*)
        printf 'Blocked by Waylode Mavi command gate: %s\n' "$CMD" >&2
        exit 126
        ;;
    esac
  fi
fi

exec "$REAL_SHELL" "$@"
"#;

fn ensure_shell_gate_wrapper(dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("could not create command-gate directory: {e}"))?;
    let path = dir.join("waylode-mavi-shell-gate.sh");
    let needs_write = std::fs::read_to_string(&path)
        .map(|existing| existing != SHELL_GATE_SCRIPT)
        .unwrap_or(true);
    if needs_write {
        std::fs::write(&path, SHELL_GATE_SCRIPT)
            .map_err(|e| format!("could not write command-gate wrapper: {e}"))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("could not chmod command-gate wrapper: {e}"))?;
    }
    Ok(path)
}

/// Serializes `canonical` into a `serde_json::Value` suitable for attaching to
/// `request.mavi_approval`.
pub fn canonical_to_value(canonical: &CanonicalApprovalPayload) -> Value {
    serde_json::to_value(canonical).unwrap_or_else(|_| json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_launch_injects_pretooluse_hook_via_with_launch_flags() {
        let dir = tempfile::tempdir().unwrap();
        let fake_hook = dir.path().join("waylode-hook");
        std::fs::write(&fake_hook, "#!/bin/sh\nexit 0\n").unwrap();
        let hook = HookInjection::Inject(fake_hook.clone());

        let base_args = vec![
            "--permission-mode".to_owned(),
            "manual".to_owned(),
            "-p".to_owned(),
        ];
        let out = prepare_claude_launch_with_hook("ask", base_args, &hook).unwrap();
        let settings_idx = out
            .iter()
            .position(|a| a == "--settings")
            .expect("--settings must be injected");
        let settings_json: Value = serde_json::from_str(&out[settings_idx + 1]).unwrap();
        let pre_tool_use = settings_json
            .pointer("/hooks/PreToolUse")
            .and_then(Value::as_array)
            .expect("PreToolUse hook must be present");
        assert!(!pre_tool_use.is_empty());
        assert!(out[settings_idx + 1].contains(&fake_hook.to_string_lossy().into_owned()));
    }

    #[test]
    fn unattended_modes_fail_closed_when_hook_is_missing_for_all_backends() {
        let missing = HookInjection::BinaryMissing("waylode-hook not found".into());
        let dir = tempfile::tempdir().unwrap();

        for mode in UNATTENDED_MODES {
            // Claude
            let claude_err =
                prepare_claude_launch_with_hook(mode, vec!["-p".into()], &missing).unwrap_err();
            assert!(
                claude_err.contains("unattended mode"),
                "Claude must refuse {mode}: {claude_err}"
            );

            // Codex / ACP wrapper
            let wrapper_err =
                prepare_command_gate_wrapper_with("/tmp/repo", mode, &missing, dir.path())
                    .unwrap_err();
            assert!(
                wrapper_err.contains("unattended mode"),
                "Codex/ACP must refuse {mode}: {wrapper_err}"
            );
        }

        // Interactive modes still succeed without failing closed.
        for mode in ["inspect", "ask", "edit"] {
            assert!(prepare_claude_launch_with_hook(mode, vec!["-p".into()], &missing).is_ok());
            assert!(
                prepare_command_gate_wrapper_with("/tmp/repo", mode, &missing, dir.path()).is_ok()
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn command_gate_wrapper_blocks_destructive_commands_and_allows_safe_commands() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        let dir = tempfile::tempdir().unwrap();
        let fake_hook = dir.path().join("waylode-hook");
        // Fake waylode-hook: denies any command containing `rm -rf`, allows others.
        std::fs::write(
            &fake_hook,
            "#!/bin/sh\nBODY=$(cat)\ncase \"$BODY\" in *\"rm -rf\"*) printf '{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"deny\"}}' ;; *) exit 0 ;; esac\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_hook, std::fs::Permissions::from_mode(0o700)).unwrap();

        let hook = HookInjection::Inject(fake_hook);
        let wrapper = prepare_command_gate_wrapper_with(
            dir.path().to_str().unwrap(),
            "bypass",
            &hook,
            dir.path(),
        )
        .unwrap();
        let wrapper_path = wrapper.wrapper_path.expect("wrapper script created");

        // Safe command executes through the wrapper.
        let ok_out = Command::new(&wrapper_path)
            .args(["-c", "echo safe-command"])
            .envs(&wrapper.env)
            .output()
            .unwrap();
        assert!(ok_out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&ok_out.stdout).trim(),
            "safe-command"
        );

        // Destructive command is blocked with exit code 126.
        let blocked_out = Command::new(&wrapper_path)
            .args(["-c", "rm -rf /tmp/should-never-run"])
            .envs(&wrapper.env)
            .output()
            .unwrap();
        assert_eq!(blocked_out.status.code(), Some(126));
        assert!(String::from_utf8_lossy(&blocked_out.stderr)
            .contains("Blocked by Waylode Mavi command gate"));
    }

    #[test]
    fn extracts_canonical_fields_across_claude_codex_and_acp_shapes() {
        // Claude Bash
        let claude = extract_canonical_fields("Bash", &json!({ "command": "git status -s" }));
        assert_eq!(claude.command.as_deref(), Some("git status -s"));
        assert_eq!(
            claude.argv,
            Some(vec!["git".into(), "status".into(), "-s".into()])
        );

        // ACP execute nested under raw_input
        let acp = extract_canonical_fields(
            "Bash",
            &json!({ "title": "Run tests", "raw_input": { "cmd": "cargo test --lib" } }),
        );
        assert_eq!(acp.command.as_deref(), Some("cargo test --lib"));
        assert_eq!(
            acp.argv,
            Some(vec!["cargo".into(), "test".into(), "--lib".into()])
        );

        // Codex fileChange
        let codex_edit = extract_canonical_fields(
            "Edit",
            &json!({ "changes": [{ "path": "src/main.rs", "kind": "modify" }] }),
        );
        assert_eq!(codex_edit.file_path.as_deref(), Some("src/main.rs"));
    }

    #[test]
    fn blocks_destructive_commands_in_interactive_answer_evaluation() {
        let target = MaviTarget::Local {
            root: "/tmp/nonexistent-repo".into(),
        };
        let input = json!({ "command": "rm -rf /" });
        let err =
            enforce_answer_policy(&target, "Bash", &input, super::super::wire::Decision::Allow)
                .expect_err("destructive command must be blocked on Allow");
        assert!(err.0.blocks);
        assert!(err.0.high_risk);
        assert!(err.1.contains("Blocked by Mavi policy broker"));

        // Deny is always permitted.
        let deny =
            enforce_answer_policy(&target, "Bash", &input, super::super::wire::Decision::Deny)
                .expect("Deny must be allowed even on destructive commands");
        assert!(deny.blocks);
    }
}
