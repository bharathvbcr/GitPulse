// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration with the MANVI coding-agent harness.
//!
//! Waylode embeds MANVI the way its host plane is meant to be embedded: as a
//! `manvi serve` child speaking NDJSON over stdio. Three of its planes are
//! used — the command gate and the write gate guard every mutating Git action,
//! and the local-LLM plane (capability probing, token budgeting, completion
//! parsing) backs the AI features in `crate::ai`.
//!
//! Everything here degrades: with no harness installed Waylode still commits,
//! pushes and rebases, and every unguarded action is reported as unguarded.

pub(crate) mod absence_memo;
pub(crate) mod anthropic_account;
pub mod approval_ticket;
pub(crate) mod branch_protection;
pub(crate) mod claude_key;
pub use claude_key::declare_headless_key_owner;
mod git_program;
pub mod host_command;
pub(crate) mod host_route;
pub mod hosted;
#[cfg(test)]
pub(crate) mod same_folder;
// Only the macOS Keychain drivers ask it; its tests run on any Unix.
#[cfg(any(target_os = "macos", all(test, unix)))]
pub(crate) mod login_keychain;
pub mod manvi_use;
pub mod policy;
pub mod protocol;
pub(crate) mod removal;
pub(crate) mod review;
mod scratch;
#[cfg(all(test, unix))]
mod scratch_attack_tests;
pub mod sidecar;
pub mod steward;

#[cfg(all(test, unix))]
mod concurrent_tests;
#[cfg(all(test, unix))]
mod not_used_tests;

use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub(crate) use git_program::{is_git_program, normalized_program};
pub use host_command::{GateArgv, HostCommand};
pub(crate) use host_route::{HostRoute, McpTool};
pub use policy::{
    check_command, check_command_allowing, check_file, render_command, HostScope, PolicyStatus,
    PolicyVerdict,
};
pub(crate) use policy::{strictest_verdict, VerdictFold};
pub use protocol::{
    HelloResult, PrepareResult, ProbeResult, ScanModel, ScanResult, ScanServer, SettleResult,
};
pub(crate) use sidecar::Lane;
pub use sidecar::{HarnessError, DEFAULT_CALL_TIMEOUT};

/// What the UI shows about the harness.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessStatus {
    pub available: bool,
    /// Absolute path of the binary in use, empty when none was found.
    pub binary: String,
    pub protocol: i64,
    pub posture: String,
    pub ops: Vec<String>,
    /// Empty when available; otherwise why not.
    pub error: String,
    pub error_code: String,
}

static HARNESS_PROBE_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl HarnessStatus {
    /// Total number of `HarnessStatus::probe()` executions in this process.
    /// Used by regression tests and benchmarks to verify probe deduplication.
    pub fn probe_call_count() -> u64 {
        HARNESS_PROBE_CALLS.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn probe() -> Self {
        HARNESS_PROBE_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match sidecar::handshake() {
            Ok((binary, hello)) => HarnessStatus {
                available: true,
                binary,
                protocol: hello.protocol,
                posture: hello.posture,
                ops: hello.ops,
                error: String::new(),
                error_code: String::new(),
            },
            Err(e) => HarnessStatus {
                available: false,
                binary: sidecar::resolve_binary().unwrap_or_default(),
                protocol: 0,
                posture: String::new(),
                ops: Vec::new(),
                error: e.message(),
                error_code: e.code().to_string(),
            },
        }
    }
}

/// The single gate seam for guarded Git actions.
///
/// Every mutating command goes through here and nowhere else: `argv` is
/// rendered the way a shell would show it ([`render_command`]) so the
/// command gate judges the command the client actually runs, a blocking
/// verdict becomes the rendered refusal (`Err`), and otherwise the
/// [`PolicyVerdict`] is handed back so the caller can report an action that
/// ran unchecked when no harness is installed — which is never rendered as
/// an approval.
///
/// This used to exist twice (a generic closure-taking variant here, and a
/// private reimplementation in `commands`); this signature is the canonical
/// one both now share.
pub fn guard_command(repo_path: &str, argv: &[&str]) -> Result<PolicyVerdict, String> {
    guard_command_allowing(repo_path, argv, &[])
}

/// [`guard_command`] carrying a signed, single-use human approval ticket for a
/// remote PR mutation. Local fail-closed guards (`review::gate`,
/// `branch_protection::gate_argv`) still run first and are never waived.
pub fn guard_command_with_ticket(
    repo_path: &str,
    argv: &[&str],
    ticket: &approval_ticket::ApprovalTicket,
) -> Result<PolicyVerdict, String> {
    judge_marked_with_ticket(repo_path, repo_path, argv, &[], None, Some(ticket)).and_then(gated)
}

/// [`guard_command`] for a gate closure: judges the whole line `argv` stands
/// for, whether or not its words name the program.
pub fn guard_argv(repo_path: &str, argv: &GateArgv<'_>) -> Result<PolicyVerdict, String> {
    gated(judge_marked(
        repo_path,
        argv.root(repo_path)?,
        &argv.full(),
        &[],
        None,
    )?)
}

/// Guards a command while declaring an allowlist for it.
///
/// The local CI runner is the caller this exists for. It used to bypass the
/// gate entirely — every `npm test` and `cargo clippy` it spawned ran
/// unjudged and unrecorded, which is a privileged unlogged execution path in a
/// product whose claim is to be the trust boundary between agents and the
/// repository. Declaring the step it is about to run lets the harness answer
/// cleanly instead of demoting a `command.not_allowed` on every step.
pub(crate) fn guard_command_allowing(
    repo_path: &str,
    argv: &[&str],
    allowed: &[String],
) -> Result<PolicyVerdict, String> {
    judge_marked(repo_path, repo_path, argv, allowed, None).and_then(gated)
}

/// [`guard_command`] for the pull request and issue actions. A refusal under one
/// of Manvi's two rules for changes to GitHub also carries the rule, so that the
/// app can say what happened without reading the text.
pub(crate) fn guard_command_naming_rule(
    repo_path: &str,
    argv: &[&str],
) -> Result<PolicyVerdict, CommandError> {
    guard_ticketed_command_naming_rule(repo_path, argv, None)
}

/// [`guard_command_naming_rule`] with the approval ticket signed for the action,
/// when there is one. Every local check runs as it does without a ticket.
pub(crate) fn guard_ticketed_command_naming_rule(
    repo_path: &str,
    argv: &[&str],
    ticket: Option<&approval_ticket::ApprovalTicket>,
) -> Result<PolicyVerdict, CommandError> {
    let verdict = judge_marked_with_ticket(repo_path, repo_path, argv, &[], None, ticket)?;
    if verdict.checked && verdict.blocks() && is_github_change_rule(&verdict.rule) {
        return Err(CommandError::typed_with_detail(
            crate::ipc_error::IpcErrorKind::Unclassified,
            verdict.refusal(),
            serde_json::json!({ "manvi_rule": verdict.rule }),
        ));
    }
    Ok(gated(verdict)?)
}

fn is_github_change_rule(rule: &str) -> bool {
    matches!(rule, "command.not_allowed" | "command.remote_pr_mutation")
}

/// Records a review-gate refusal reached outside [`guard_command`] and returns
/// the refusal it renders, as [`guard_command`] would have.
///
/// For the pull request merge gate, which learns the head branch a `gh pr
/// merge` lands from its preflight rather than from the command line: the
/// refusal is still a gate decision, so it is written to the ledger like one.
pub(crate) fn record_review_refusal(
    repo_path: &str,
    argv: &[&str],
    refused: &PolicyVerdict,
) -> String {
    let command = render_command(argv);
    let address = settled(|| crate::ledger::bindings::repository_address(repo_path));
    let action = crate::ledger::action_for_argv(argv);
    record_gate(
        repo_path,
        address.as_ref().ok(),
        &action,
        &command,
        serde_json::to_string(argv).ok(),
        refused,
        None,
    );
    refused.refusal()
}

/// [`guard_command`] that hands back the recorded verdict instead of turning a
/// refusal or a gate that could not run into an `Err`.
///
/// For the one caller that must degrade differently on the two: the
/// `WorktreeCreate` hook (`hooks::worktree`), which replaces Claude Code's own
/// `git worktree add`. A rule that fired is honoured there exactly as here; a
/// gate that could not run must not cost the agent a worktree plain git would
/// have made. The ledger row is written either way, before this returns, so
/// the caller cannot act on a verdict nobody recorded. The caller owns the
/// rest of [`gated`]'s contract: act on nothing that [`PolicyVerdict::blocks`],
/// and say so when [`PolicyVerdict::gate_failed`].
///
/// `Err` only when there is no checkout to judge the command under.
pub fn judge_command(repo_path: &str, argv: &[&str]) -> Result<PolicyVerdict, String> {
    judge_marked(repo_path, repo_path, argv, &[], None)
}

/// The one body behind every judged line. `mark` says the line is a command
/// Waylode built and is about to run; see [`host_route`].
///
/// `root` is the checkout the command runs in, which is what the harness judges
/// it under. `repo_path` is the repository the request is for: it owns the scope
/// and the ledger row. They differ when a landing works in another checkout.
fn judge_marked(
    repo_path: &str,
    root: &str,
    argv: &[&str],
    allowed: &[String],
    mark: Option<&host_route::Mark<'_>>,
) -> Result<PolicyVerdict, String> {
    judge_marked_with_ticket(repo_path, root, argv, allowed, mark, None)
}

fn judge_marked_with_ticket(
    repo_path: &str,
    root: &str,
    argv: &[&str],
    allowed: &[String],
    mark: Option<&host_route::Mark<'_>>,
    ticket: Option<&approval_ticket::ApprovalTicket>,
) -> Result<PolicyVerdict, String> {
    let command = render_command(argv);
    // Resolved once: the scope this action is judged under and the ledger row
    // that records the judgement are addressed by the same answer.
    let address = settled(|| crate::ledger::bindings::repository_address(repo_path));
    if let Err(refused) = review::gate(repo_path, argv) {
        let action = crate::ledger::action_for_argv(argv);
        record_gate(
            repo_path,
            address.as_ref().ok(),
            &action,
            &command,
            serde_json::to_string(argv).ok(),
            &refused,
            mark,
        );
        return Ok(*refused);
    }
    if let Some(refused) = branch_protection::gate_argv(repo_path, argv, &command) {
        let action = crate::ledger::action_for_argv(argv);
        record_gate(
            repo_path,
            address.as_ref().ok(),
            &action,
            &command,
            serde_json::to_string(argv).ok(),
            &refused,
            mark,
        );
        return Ok(refused);
    }
    let verdict = match scope_at(&address) {
        Ok(scope) => match ticket {
            Some(ticket) => {
                policy::check_command_with_ticket(root, &command, scope.as_ref(), allowed, ticket)
            }
            None => policy::check_own_command(root, &command, scope.as_ref(), allowed, mark),
        },
        Err(failure) if failure.kind == ScopeFailureKind::Missing => {
            return Err(failure.missing_checkout(&command));
        }
        Err(failure) => failure.verdict(&command),
    };
    let action = crate::ledger::action_for_argv(argv);
    let argv_json = serde_json::to_string(argv).ok();
    record_gate(
        repo_path,
        address.as_ref().ok(),
        &action,
        &command,
        argv_json,
        &verdict,
        mark,
    );
    Ok(verdict)
}

/// Judges a command line against this checkout's bound task scope, recording
/// nothing.
///
/// The agent hook's entry to the gate (`hooks::run_command_gate`). It turns a
/// binding into a scope through the same [`scope_from_binding`] that
/// [`guard_command`] uses, so an agent's Bash call and GitPulse's own guarded
/// action are measured against one declaration — including the fail-closed
/// answer when a binding names a task whose scope cannot be read. The binding
/// itself is read with [`resolve_binding_readonly`], since the hook is a fresh
/// process per tool call and must not create, secure or migrate the ledger. It
/// does not write a ledger row: the hook runs on every Bash call an agent
/// makes, and the gate rows record GitPulse's own actions, which an agent's
/// shell is not.
///
/// [`resolve_binding_readonly`]: crate::ledger::bindings::resolve_binding_readonly
///
/// One case is not failed closed here, where [`guard_command`] would: a
/// repository GitPulse is not trusted in. Resolving a binding runs Git, which
/// the trust gate refuses there, and a binding can only have been made through
/// a trusted path — so an untrusted checkout has no scope GitPulse may read,
/// and failing closed would refuse every command an agent runs in every
/// repository the person never opened in GitPulse. It is judged without a
/// scope, exactly as before scopes reached the hook — but not silently: the
/// answer carries [`UNSCOPED_UNTRUSTED`], so a reader can tell "no task is
/// bound here" from "GitPulse could not look". `guard_command` keeps failing
/// closed because the app never acts in an untrusted repository.
///
/// A checkout that vanished between finding its root and resolving its binding
/// is judged without a scope too: there is no binding to read, and the command
/// will meet a missing directory on its own.
///
/// Whether a scope was declared comes back beside the verdict, because the
/// verdict cannot say: a command decision carries either the declared task's
/// id or the harness's `host-scope` placeholder (always the placeholder from a
/// `manvi` older than the scope allowlist fix), so its task id is no evidence of
/// a binding.
///
/// `lane` is the sidecar that answers: the hook process's own one-shot child
/// ([`Lane::Shared`]) or the app's long-lived hook child ([`Lane::Hook`], via
/// `hooks::serve_gate`). It is the one body both run, so they cannot disagree
/// about what a scope is.
pub(crate) fn check_command_in_scope(lane: Lane, repo_path: &str, command: &str) -> ScopedVerdict {
    command_in_scope(lane, repo_path, repo_path, command, false)
}

/// [`check_command_in_scope`] for a line an agent typed in a shell that stands
/// in `cwd`, a folder of the checkout: a relative `cd` on the line starts
/// there, and a bound task's non-empty `allowed_commands` is enforced, in this
/// checkout and in any bound sibling a `git -C` clause reaches. See
/// [`policy::check_agent_command_on`].
pub(crate) fn check_agent_command_in_scope(
    lane: Lane,
    repo_path: &str,
    cwd: &str,
    command: &str,
) -> ScopedVerdict {
    command_in_scope(lane, repo_path, cwd, command, true)
}

fn command_in_scope(
    lane: Lane,
    repo_path: &str,
    cwd: &str,
    command: &str,
    agent: bool,
) -> ScopedVerdict {
    if let Some(found) = command_protected_write_target(repo_path, command) {
        // A file that was found says more than that not all could be checked.
        let kind = match command_write_target(repo_path, command, &OWN_SETTINGS) {
            Some(Found::File(_, label)) => label,
            _ => found.kind(),
        };
        return ScopedVerdict {
            bound: false,
            unscoped: None,
            verdict: protected_agent_write_verdict(command, kind),
        };
    }
    if let Some(refused) = branch_protection::gate_shell_command(cwd, command) {
        return ScopedVerdict {
            bound: false,
            unscoped: None,
            verdict: refused,
        };
    }
    let ask_on = |root: &str, line: &str, scope: Option<&HostScope>| {
        if agent {
            policy::check_agent_command_on(lane, root, line, scope)
        } else {
            policy::check_command_on(lane, root, line, scope, &[])
        }
    };
    let ask = |scope: Option<&HostScope>| ask_on(repo_path, command, scope);
    let caller = match hook_scope(repo_path) {
        HookScope::Declared(scope) => ScopedVerdict {
            bound: true,
            unscoped: None,
            verdict: ask(Some(&scope)),
        },
        HookScope::Unbound => ScopedVerdict {
            bound: false,
            unscoped: None,
            verdict: ask(None),
        },
        HookScope::Untrusted => ScopedVerdict {
            bound: false,
            unscoped: Some(UNSCOPED_UNTRUSTED),
            verdict: ask(None),
        },
        HookScope::Unresolved(failure) => ScopedVerdict {
            bound: true,
            unscoped: None,
            verdict: failure.verdict(command),
        },
    };
    if caller.verdict.gate_failed()
        || (caller.verdict.blocks() && !caller.verdict.is_unreadable_construct())
    {
        return caller;
    }
    if caller.bound {
        if let Some(clause) = unresolved_git_c(command) {
            return ScopedVerdict {
                bound: true,
                unscoped: None,
                verdict: unresolved_git_c_verdict(command, clause, &caller.verdict.task_id),
            };
        }
    }
    for entry in sibling_git_clauses(Path::new(repo_path), command) {
        let (sibling_root, rewritten_cmd) = match entry {
            SiblingGitClause::Judged(root, rewritten_cmd) => (root, rewritten_cmd),
            SiblingGitClause::Subdirectory(clause) => {
                if caller.bound {
                    return ScopedVerdict {
                        bound: true,
                        unscoped: None,
                        verdict: sibling_subdirectory_git_c_verdict(
                            command,
                            clause,
                            &caller.verdict.task_id,
                        ),
                    };
                }
                continue;
            }
        };
        let Some(sib_str) = sibling_root.to_str() else {
            continue;
        };
        match hook_scope(sib_str) {
            HookScope::Declared(sib_scope) => {
                let sib_verdict = ask_on(sib_str, &rewritten_cmd, Some(&sib_scope));
                let real_sibling_block = sib_verdict.blocks()
                    && (!caller.verdict.blocks() || !sib_verdict.is_unreadable_construct());
                if real_sibling_block || sib_verdict.status == PolicyStatus::Unchecked {
                    return ScopedVerdict {
                        bound: true,
                        unscoped: None,
                        verdict: sib_verdict,
                    };
                }
            }
            HookScope::Unresolved(failure) => {
                return ScopedVerdict {
                    bound: true,
                    unscoped: None,
                    verdict: failure.verdict(command),
                };
            }
            HookScope::Unbound | HookScope::Untrusted => {}
        }
    }
    caller
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QuoteState {
    None,
    Single,
    Double,
    AnsiC,
}

struct ShellToken<'a> {
    raw: &'a str,
    text: String,
    quoted: bool,
    expands: bool,
    is_redirect: bool,
    /// How many `)` at its end stand outside the quotes and close a subshell:
    /// one in `(cd 'a b')`, none in `$(date)`, `\)` or `')'`.
    closing: usize,
}

impl ShellToken<'_> {
    /// The word itself, without the brackets that close a subshell behind it.
    fn word(&self) -> &str {
        &self.text[..self.text.len() - self.closing]
    }

    /// Whether this is a redirection and `before` the `{name}` written right
    /// in front of it, which gets the descriptor's number.
    fn takes_as_descriptor(&self, before: &ShellToken<'_>) -> bool {
        let name = before
            .raw
            .strip_prefix('{')
            .and_then(|raw| raw.strip_suffix('}'));
        self.is_redirect
            && std::ptr::eq(before.raw.as_bytes().as_ptr_range().end, self.raw.as_ptr())
            && name.is_some_and(|name| {
                !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
    }
}

/// The index behind the token at `at`, and behind the target of a redirection.
/// In `2>&1>file` and `2> >(cat)` the next redirection has the target.
fn past(tokens: &[ShellToken<'_>], at: usize) -> usize {
    let target = tokens[at].is_redirect && tokens.get(at + 1).is_some_and(|tok| !tok.is_redirect);
    at + 1 + usize::from(target)
}

/// The words of a clause without its redirections and the `)` of a subshell.
fn words_of<'a>(tokens: &'a [ShellToken<'_>]) -> Vec<&'a str> {
    let mut words = Vec::new();
    let mut idx = 0;
    while let Some(tok) = tokens.get(idx) {
        idx = past(tokens, idx);
        let word = tok.word();
        if tokens
            .get(idx)
            .is_some_and(|next| next.takes_as_descriptor(tok))
        {
            continue;
        }
        if !tok.is_redirect && (tok.quoted || !word.is_empty()) {
            words.push(word);
        }
    }
    words
}

struct GitInvocation<'a> {
    tokens: Vec<ShellToken<'a>>,
    c_args: Vec<(usize, Option<usize>, String, bool)>,
    dir_overrides: bool,
}

fn split_shell_clauses(command: &str) -> Vec<&str> {
    let bytes = command.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut quote = QuoteState::None;
    let mut iter = command.char_indices().peekable();

    while let Some((i, ch)) = iter.next() {
        match quote {
            QuoteState::Single => {
                if ch == '\'' {
                    quote = QuoteState::None;
                }
            }
            QuoteState::AnsiC => {
                if ch == '\\' {
                    let _ = iter.next();
                } else if ch == '\'' {
                    quote = QuoteState::None;
                }
            }
            QuoteState::Double => {
                if ch == '\\' {
                    let _ = iter.next();
                } else if ch == '"' {
                    quote = QuoteState::None;
                }
            }
            QuoteState::None => match ch {
                '\\' => {
                    let _ = iter.next();
                }
                '$' if bytes.get(i + 1) == Some(&b'\'') => {
                    let _ = iter.next();
                    quote = QuoteState::AnsiC;
                }
                '\'' => quote = QuoteState::Single,
                '"' => quote = QuoteState::Double,
                ';' | '\n' => {
                    let slice = command[start..i].trim();
                    if !slice.is_empty() {
                        parts.push(slice);
                    }
                    start = i + ch.len_utf8();
                }
                '|' => {
                    if bytes.get(i + 1) == Some(&b'|') {
                        let _ = iter.next();
                        let slice = command[start..i].trim();
                        if !slice.is_empty() {
                            parts.push(slice);
                        }
                        start = i + 2;
                    } else if i > 0 && bytes[i - 1] == b'>' {
                        // `>|` clobber redirection, not a pipe boundary.
                    } else {
                        let slice = command[start..i].trim();
                        if !slice.is_empty() {
                            parts.push(slice);
                        }
                        start = i + 1;
                    }
                }
                '&' => {
                    if bytes.get(i + 1) == Some(&b'&') {
                        let _ = iter.next();
                        let slice = command[start..i].trim();
                        if !slice.is_empty() {
                            parts.push(slice);
                        }
                        start = i + 2;
                    } else if i > 0 && (bytes[i - 1] == b'>' || bytes[i - 1] == b'<') {
                        // `>&` / `<&` descriptor duplication.
                    } else if bytes.get(i + 1) == Some(&b'>') {
                        let _ = iter.next();
                        if bytes.get(i + 2) == Some(&b'>') {
                            let _ = iter.next();
                        }
                    } else {
                        let slice = command[start..i].trim();
                        if !slice.is_empty() {
                            parts.push(slice);
                        }
                        start = i + 1;
                    }
                }
                _ => {}
            },
        }
    }
    let tail = command[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn scan_shell_tokens(clause: &str) -> Vec<ShellToken<'_>> {
    let bytes = clause.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    let n = bytes.len();

    while i < n {
        while i < n && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
        }
        if i >= n {
            break;
        }
        // Check standalone redirection operators starting at an unquoted boundary.
        if bytes[i] == b'&' && i + 1 < n && bytes[i + 1] == b'>' {
            let start = i;
            i += if i + 2 < n && bytes[i + 2] == b'>' {
                3
            } else {
                2
            };
            let raw = &clause[start..i];
            tokens.push(ShellToken {
                raw,
                text: raw.to_string(),
                quoted: false,
                expands: false,
                is_redirect: true,
                closing: 0,
            });
            continue;
        }
        if bytes[i] == b'<' || bytes[i] == b'>' {
            let start = i;
            i = advance_redirection_op(bytes, i);
            let raw = &clause[start..i];
            tokens.push(ShellToken {
                raw,
                text: raw.to_string(),
                quoted: false,
                expands: false,
                is_redirect: true,
                closing: 0,
            });
            continue;
        }

        let start = i;
        let mut text = String::new();
        let mut quote = QuoteState::None;
        let mut quoted = false;
        let mut expands = false;
        let mut all_unquoted_digits = true;
        let mut open_brackets = 0usize;
        let mut closing = 0usize;

        while i < n {
            let b = bytes[i];
            if quote == QuoteState::None && b == b'&' && bytes.get(i + 1) == Some(&b'>') {
                break;
            }
            // Right after a closing quote too: that bracket is not in the name.
            if quote == QuoteState::None && !matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'<' | b'>')
            {
                // One opened in this word, as in `$(pwd)/a`, is closed first.
                let closes_subshell = b == b')' && open_brackets == 0;
                match b {
                    b'(' => open_brackets += 1,
                    b')' => open_brackets = open_brackets.saturating_sub(1),
                    _ => {}
                }
                closing = if closes_subshell { closing + 1 } else { 0 };
            }
            match quote {
                QuoteState::Single => {
                    all_unquoted_digits = false;
                    if b == b'\'' {
                        quote = QuoteState::None;
                    } else {
                        let ch = clause[i..].chars().next().unwrap();
                        text.push(ch);
                        i += ch.len_utf8();
                        continue;
                    }
                    i += 1;
                }
                QuoteState::AnsiC => {
                    all_unquoted_digits = false;
                    if b == b'\\' && i + 1 < n {
                        let next_ch = clause[i + 1..].chars().next().unwrap();
                        text.push(next_ch);
                        i += 1 + next_ch.len_utf8();
                        continue;
                    } else if b == b'\'' {
                        quote = QuoteState::None;
                    } else {
                        let ch = clause[i..].chars().next().unwrap();
                        text.push(ch);
                        i += ch.len_utf8();
                        continue;
                    }
                    i += 1;
                }
                QuoteState::Double => {
                    all_unquoted_digits = false;
                    if b == b'\\' && i + 1 < n {
                        let next_b = bytes[i + 1];
                        if matches!(next_b, b'"' | b'\\' | b'$' | b'`') {
                            text.push(next_b as char);
                            i += 2;
                            continue;
                        }
                    }
                    if b == b'"' {
                        quote = QuoteState::None;
                        i += 1;
                    } else {
                        if b == b'$' || b == b'`' {
                            expands = true;
                        }
                        let ch = clause[i..].chars().next().unwrap();
                        text.push(ch);
                        i += ch.len_utf8();
                    }
                }
                QuoteState::None => {
                    if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                        break;
                    }
                    if b == b'<' || b == b'>' {
                        if all_unquoted_digits {
                            i = advance_redirection_op(bytes, i);
                            let raw = &clause[start..i];
                            tokens.push(ShellToken {
                                raw,
                                text: raw.to_string(),
                                quoted: false,
                                expands: false,
                                is_redirect: true,
                                closing: 0,
                            });
                            break;
                        }
                        break;
                    }
                    if b == b'\\' && i + 1 < n {
                        all_unquoted_digits = false;
                        quoted = true;
                        let next_ch = clause[i + 1..].chars().next().unwrap();
                        text.push(next_ch);
                        i += 1 + next_ch.len_utf8();
                    } else if b == b'$' && i + 1 < n && bytes[i + 1] == b'\'' {
                        all_unquoted_digits = false;
                        quoted = true;
                        quote = QuoteState::AnsiC;
                        i += 2;
                    } else if b == b'\'' {
                        all_unquoted_digits = false;
                        quoted = true;
                        quote = QuoteState::Single;
                        i += 1;
                    } else if b == b'"' {
                        all_unquoted_digits = false;
                        quoted = true;
                        quote = QuoteState::Double;
                        i += 1;
                    } else {
                        if !b.is_ascii_digit() {
                            all_unquoted_digits = false;
                        }
                        if matches!(b, b'$' | b'`' | b'*' | b'?' | b'[')
                            || (i == start && b == b'~')
                        {
                            expands = true;
                        }
                        let ch = clause[i..].chars().next().unwrap();
                        text.push(ch);
                        i += ch.len_utf8();
                    }
                }
            }
        }
        // Only push if loop ended on a normal word (fd-prefixed redirect already pushed above).
        if i > start
            && !tokens.last().is_some_and(|t| {
                t.is_redirect && std::ptr::eq(t.raw.as_ptr(), bytes[start..].as_ptr())
            })
        {
            tokens.push(ShellToken {
                raw: &clause[start..i],
                text,
                quoted,
                expands,
                is_redirect: false,
                closing,
            });
        }
    }
    tokens
}

fn advance_redirection_op(bytes: &[u8], i: usize) -> usize {
    let n = bytes.len();
    match bytes[i] {
        b'<' => {
            if i + 2 < n && bytes[i + 1] == b'<' && (bytes[i + 2] == b'<' || bytes[i + 2] == b'-') {
                i + 3
            } else if i + 1 < n && matches!(bytes[i + 1], b'<' | b'&' | b'>') {
                i + 2
            } else {
                i + 1
            }
        }
        b'>' => {
            if i + 1 < n && matches!(bytes[i + 1], b'>' | b'|' | b'&') {
                i + 2
            } else {
                i + 1
            }
        }
        _ => i + 1,
    }
}

fn is_assignment_word(word: &str) -> bool {
    let Some(eq) = word.find('=') else {
        return false;
    };
    if eq == 0 {
        return false;
    }
    word[..eq]
        .chars()
        .enumerate()
        .all(|(i, c)| c == '_' || c.is_alphabetic() || (i > 0 && c.is_ascii_digit()))
}

fn is_git_command_word(tok: &ShellToken<'_>) -> bool {
    !tok.expands && is_git_program(&tok.text)
}

fn is_git_dir_env_assignment(word: &str) -> bool {
    word.starts_with("GIT_DIR=") || word.starts_with("GIT_WORK_TREE=")
}

fn is_core_worktree_config(spec: &str) -> bool {
    let key = spec.split('=').next().unwrap_or("");
    key.eq_ignore_ascii_case("core.worktree")
}

fn parse_git_invocation(clause: &str) -> Option<GitInvocation<'_>> {
    let tokens = scan_shell_tokens(clause);
    let at = locate_git(&tokens)?;
    let (c_args, dir_overrides) = git_c_args_and_overrides(&tokens, at);
    if c_args.is_empty() && !dir_overrides {
        return None;
    }
    Some(GitInvocation {
        tokens,
        c_args,
        dir_overrides,
    })
}

/// A folder named in a shell line, as the program started from it gets it. Git
/// Bash on Windows, the shell agents run there, spells `C:\repo` as `/c/repo`
/// (Cygwin as `/cygdrive/c/repo`) and rewrites it for a native program such as
/// git; read as it stands it is a folder that does not exist.
fn shell_dir(dir: &str, windows: bool) -> std::borrow::Cow<'_, str> {
    windows
        .then(|| drive_path(dir.strip_prefix("/cygdrive").unwrap_or(dir)))
        .flatten()
        .map_or(dir.into(), Into::into)
}

/// `/c/repo` as `c:/repo`.
fn drive_path(path: &str) -> Option<String> {
    let mut parts = path.splitn(3, '/');
    let (Some(""), Some(drive), path) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    (drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic())
        .then(|| format!("{drive}:/{}", path.unwrap_or_default()))
}

/// The paths below a drive that `path` names in one of the shells of Windows:
/// Git Bash writes `/c`, Cygwin `/cygdrive/c` and WSL `/mnt/c`.
fn drive_readings(path: &str) -> impl Iterator<Item = String> + '_ {
    ["", "/cygdrive", "/mnt"]
        .into_iter()
        .filter_map(move |mount| drive_path(path.strip_prefix(mount)?))
}

/// `(flag index, value index when separate, value, value expands)` for one `-C` flag.
type GitCArgTuple = (usize, Option<usize>, String, bool);

/// The `-C` global options of the git word at `at`: (flag index, value index
/// when separate, value, value expands), plus whether `--git-dir`,
/// `--work-tree`, `GIT_DIR=`, `GIT_WORK_TREE=`, or `-c core.worktree=`
/// overrides are present.
fn git_c_args_and_overrides(tokens: &[ShellToken<'_>], at: usize) -> (Vec<GitCArgTuple>, bool) {
    let mut c_args = Vec::new();
    let mut dir_overrides = tokens[..at].iter().any(|tok| {
        !tok.is_redirect
            && !tok.raw.starts_with(['\'', '"', '\\'])
            && is_git_dir_env_assignment(&tok.text)
    }) || {
        // Also catch `env "GIT_DIR=..." git ...` where a wrapper passes the env assignment.
        let pos = command_position(tokens);
        pos < at
            && tokens[pos..at]
                .iter()
                .any(|tok| !tok.is_redirect && is_git_dir_env_assignment(&tok.text))
    };
    let mut i = at + 1;
    while i < tokens.len() {
        let tok = &tokens[i];
        if tok.is_redirect {
            i = past(tokens, i);
            continue;
        }
        if tok.text == "--" || tok.text == "-" || !tok.text.starts_with('-') {
            break;
        }
        let next = match tok.text.as_str() {
            "-C" => {
                if i + 1 < tokens.len() {
                    c_args.push((
                        i,
                        Some(i + 1),
                        shell_dir(&tokens[i + 1].text, cfg!(windows)).into_owned(),
                        tokens[i + 1].expands,
                    ));
                    i + 2
                } else {
                    i + 1
                }
            }
            opt if opt.starts_with("-C") && opt.len() > 2 => {
                let dir = shell_dir(&opt[2..], cfg!(windows)).into_owned();
                c_args.push((i, None, dir, tok.expands));
                i + 1
            }
            "--git-dir" | "--work-tree" => {
                dir_overrides = true;
                if i + 1 < tokens.len() {
                    i + 2
                } else {
                    i + 1
                }
            }
            opt if opt.starts_with("--git-dir=") || opt.starts_with("--work-tree=") => {
                dir_overrides = true;
                i + 1
            }
            "-c" | "--config-env" => {
                if i + 1 < tokens.len() {
                    if is_core_worktree_config(&tokens[i + 1].text) {
                        dir_overrides = true;
                    }
                    i + 2
                } else {
                    i + 1
                }
            }
            opt if opt.starts_with("-c") && opt.len() > 2 => {
                if is_core_worktree_config(&opt[2..]) {
                    dir_overrides = true;
                }
                i + 1
            }
            opt if opt.starts_with("--config-env=") => {
                if let Some(rest) = opt.strip_prefix("--config-env=") {
                    if is_core_worktree_config(rest) {
                        dir_overrides = true;
                    }
                }
                i + 1
            }
            "--namespace" | "--super-prefix" | "--attr-source" => {
                if i + 1 < tokens.len() {
                    i + 2
                } else {
                    i + 1
                }
            }
            _ => i + 1,
        };
        i = next;
    }
    (c_args, dir_overrides)
}

/// The rule a `-C` that cannot be attributed to a git invocation is refused under.
pub(crate) const GIT_C_UNRESOLVED: &str = "git.c_unresolved";

/// Commands that run the command following them, after options of their own
/// (so `git` after one is in command position). Mirrors DevCouncil's
/// `commandWrappers` (backend/go_orchestrator/policy/command_harnessonly.go,
/// read at 63ca82ea6fe7), whose `argumentWrappers` (command_argwrites.go) is a
/// subset. A wrapper's options take arguments of an arity this reader cannot
/// know (`sudo -u x`, `timeout -s KILL 5`, `nice -n 5`), so like DevCouncil it
/// does not guess which word is the command: after a wrapper, the first later
/// word that is git is taken as the command.
const COMMAND_WRAPPERS: &[&str] = &[
    "env",
    "nice",
    "ionice",
    "time",
    "command",
    "exec",
    "builtin",
    "nohup",
    "setsid",
    "sudo",
    "doas",
    "xargs",
    "timeout",
    "stdbuf",
    "flock",
    "chronic",
    "caffeinate",
    "watch",
    "parallel",
    "-exec",
    "-execdir",
    "-ok",
    "-okdir",
    "chrt",
    "taskset",
    "unbuffer",
];

fn is_command_wrapper(tok: &ShellToken<'_>) -> bool {
    if tok.expands {
        return false;
    }
    let name = tok.text.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = name.to_lowercase();
    COMMAND_WRAPPERS.contains(&name.strip_suffix(".exe").unwrap_or(&name))
}

/// The index of the first word of the command the shell would run: past
/// assignments, redirections and reserved words.
fn command_position(tokens: &[ShellToken<'_>]) -> usize {
    let mut at = 0usize;
    while at < tokens.len() {
        let tok = &tokens[at];
        if tok.is_redirect {
            at = past(tokens, at);
            continue;
        }
        // By what is written: in `NAME="a b"` the name stands outside the quotes.
        if is_assignment_word(tok.raw)
            || (!tok.quoted
                && matches!(
                    tok.text.as_str(),
                    "if" | "elif"
                        | "while"
                        | "until"
                        | "do"
                        | "then"
                        | "else"
                        | "!"
                        | "time"
                        | "{"
                        | "("
                        | "command"
                        | "builtin"
                        | "noglob"
                ))
        {
            at += 1;
            continue;
        }
        break;
    }
    at
}

/// The index of the word the shell would run as git in one clause, or None.
///
/// Assignments, redirections, reserved words and [`COMMAND_WRAPPERS`] come
/// first; a git word anywhere else (an argument of `echo`, a quoted command
/// line) is not found here on purpose — the caller decides what an unreadable
/// `-C` means (see [`unresolved_git_c`]).
fn locate_git(tokens: &[ShellToken<'_>]) -> Option<usize> {
    let at = command_position(tokens);

    let first = tokens.get(at)?;
    if is_git_command_word(first) {
        return Some(at);
    }
    if !is_command_wrapper(first) {
        return None;
    }
    // A git word that is an option's argument (`sudo -u git git -C …`, `env -u
    // git git -C …`) must not hide the real one: of the git words after the
    // wrapper, take the first that carries a `-C`, else the first. Choosing a
    // git that has a -C only ever adds a judgement (the sibling scope, or the
    // refusal) for a command the first-git reading passed on unjudged.
    let mut first = None;
    let mut j = at + 1;
    while j < tokens.len() {
        if tokens[j].is_redirect {
            j = past(tokens, j);
            continue;
        }
        if is_git_command_word(&tokens[j]) {
            let (c_args, dir_overrides) = git_c_args_and_overrides(tokens, j);
            if !c_args.is_empty() || dir_overrides {
                return Some(j);
            }
            first.get_or_insert(j);
        }
        j += 1;
    }
    first
}

fn is_dash_c_text(word: &str) -> bool {
    word.starts_with("-C")
}

/// A word made only of ASCII digits: the count of a search's `-C<n>` context
/// flag, never a directory git could be pointed at by this reader.
fn is_context_count(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit())
}

/// How far into nested shell scripts (`bash -c "bash -c '…'"`) the -C reader
/// follows. A script nested deeper that contains an evaluator is refused: a
/// check that could not finish must not read as one that passed.
const MAX_SCRIPT_DEPTH: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Evaluator {
    /// `eval`: its arguments are joined into one script.
    Eval,
    /// A shell, `su` or `script`: the argument of its `-c` is a script.
    Shell,
}

fn evaluator_of(tok: &ShellToken<'_>) -> Option<Evaluator> {
    let name = tok.text.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = name.to_lowercase();
    match name.strip_suffix(".exe").unwrap_or(&name) {
        "eval" => Some(Evaluator::Eval),
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "su" | "script" => Some(Evaluator::Shell),
        _ => None,
    }
}

/// The first shell evaluator in command position: the command word itself, or
/// one behind a [`COMMAND_WRAPPERS`] word (`env bash -c …`, `xargs sh -c …`,
/// `find -exec sh -c …`). A word like `sh` that is only an argument
/// (`echo sh -c …`) is not one.
fn locate_evaluator(tokens: &[ShellToken<'_>]) -> Option<(usize, Evaluator)> {
    let start = command_position(tokens);
    let mut armed = false;
    let mut j = start;
    while j < tokens.len() {
        let tok = &tokens[j];
        if tok.is_redirect {
            j = past(tokens, j);
            continue;
        }
        if j == start {
            armed = true;
        }
        if armed {
            if let Some(kind) = evaluator_of(tok) {
                return Some((j, kind));
            }
        }
        armed = is_command_wrapper(tok) || (armed && j != start);
        j += 1;
    }
    None
}

/// The script string an evaluator runs: the argument of its `-c` (also inside
/// a short-option cluster such as `-lc`) for a shell, `su` or `script`, or
/// everything after `eval`. None when it runs a script file or reads stdin.
fn script_of(tokens: &[ShellToken<'_>], at: usize, kind: Evaluator) -> Option<String> {
    match kind {
        Evaluator::Eval => {
            let words = words_of(&tokens[at + 1..]);
            (!words.is_empty()).then(|| words.join(" "))
        }
        Evaluator::Shell => (at + 1..tokens.len()).find_map(|k| {
            let flag = tokens[k].text.as_str();
            let cluster = flag.starts_with('-')
                && !flag.starts_with("--")
                && flag.len() > 1
                && flag[1..].chars().all(char::is_alphabetic)
                && flag.contains('c');
            if !(cluster || flag == "--command") {
                return None;
            }
            // `bash -c -- 'script'`: a lone `--` ends the options, the script follows.
            let next = match tokens.get(k + 1) {
                Some(tok) if tok.text == "--" => tokens.get(k + 2),
                other => other,
            };
            next.map(|tok| tok.text.clone())
        }),
    }
}

/// How deeply nested a command body [`exact_shell_clauses`] still reads.
const MAX_BODY_DEPTH: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClauseReading {
    /// Read with substitutions, quotes and heredocs nested as the shell does.
    Exact,
    /// A piece [`split_shell_clauses`] cut; it may be text the shell never runs.
    Split,
    /// A command body nested past [`MAX_BODY_DEPTH`], not read further.
    TooDeep,
}

#[derive(Debug, Clone, Copy)]
struct ShellClause<'a> {
    text: &'a str,
    reading: ClauseReading,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyKind {
    /// `( … )` or `$( … )`, closed by its parenthesis.
    Paren,
    /// The whole text, or a backtick body: ends at `limit`.
    Bounded,
    /// The text of a heredoc the shell expands: no commands of its own, only
    /// the substitutions in it.
    HeredocText,
}

struct OpenBody {
    kind: BodyKind,
    quote: QuoteState,
    start: usize,
    limit: usize,
    /// Where reading goes on once `limit` is reached.
    resume: usize,
    clause_start: usize,
    /// Where a separator inside an unquoted nested body cut the clause, as
    /// [`split_shell_clauses`] cuts it.
    cut: Option<usize>,
}

impl OpenBody {
    fn new(kind: BodyKind, start: usize, limit: usize, resume: usize) -> Self {
        Self {
            kind,
            quote: QuoteState::None,
            start,
            limit,
            resume,
            clause_start: start,
            cut: None,
        }
    }
}

struct Heredoc {
    delimiter: String,
    /// `<<'EOF'`, `<<"EOF"` or `<<\EOF`: the shell expands nothing in the text.
    quoted: bool,
    strip_tabs: bool,
}

/// The heredoc whose `<<` is at `at`, and the index behind its delimiter.
fn heredoc_at(text: &str, at: usize, limit: usize) -> Option<(Heredoc, usize)> {
    let bytes = &text.as_bytes()[..limit];
    let mut i = at + 2;
    let strip_tabs = bytes.get(i) == Some(&b'-');
    i += usize::from(strip_tabs);
    while matches!(bytes.get(i), Some(b' ' | b'\t')) {
        i += 1;
    }
    let mut delimiter = Vec::new();
    let mut quoted = false;
    let mut quote = None;
    while let Some(&b) = bytes.get(i) {
        match quote {
            Some(open) if b == open => quote = None,
            Some(_) => delimiter.push(b),
            None => match b {
                b'\'' | b'"' => {
                    quoted = true;
                    quote = Some(b);
                }
                b'\\' => {
                    quoted = true;
                    i += 1;
                    delimiter.extend(bytes.get(i));
                }
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b'(' | b')' | b'<' | b'>'
                | b'`' => break,
                _ => delimiter.push(b),
            },
        }
        i += 1;
    }
    let delimiter = String::from_utf8(delimiter).ok()?;
    (quoted || !delimiter.is_empty()).then_some((
        Heredoc {
            delimiter,
            quoted,
            strip_tabs,
        },
        i.min(limit),
    ))
}

/// Where the heredoc text starting at `from` ends, and the end of its
/// delimiter line. None when no line closes it: what follows is then read as
/// commands rather than dropped.
fn heredoc_text_end(
    text: &str,
    from: usize,
    limit: usize,
    heredoc: &Heredoc,
) -> Option<(usize, usize)> {
    let mut at = from;
    for line in text[from..limit].split('\n') {
        let mut shown = line.strip_suffix('\r').unwrap_or(line);
        if heredoc.strip_tabs {
            shown = shown.trim_start_matches('\t');
        }
        if shown == heredoc.delimiter {
            return Some((at, at + line.len()));
        }
        at += line.len() + 1;
    }
    None
}

/// Every clause the shell runs from `text`, in order: those written plainly
/// and those of the command bodies they embed. A body is an unquoted subshell
/// `( … )`, or a substitution `$( … )` or `` ` … ` ``, unquoted, inside double
/// quotes or in the text of a heredoc with an unquoted delimiter. The shell
/// runs each in the clause's own directory, so a `git -C` in one reaches the
/// same checkout as one written plainly. Comments and other heredoc text are
/// not commands and are left out.
fn exact_shell_clauses(text: &str) -> Vec<ShellClause<'_>> {
    fn end_clause<'a>(
        text: &'a str,
        body: &OpenBody,
        depth: usize,
        end: usize,
        out: &mut Vec<ShellClause<'a>>,
    ) {
        if body.kind == BodyKind::HeredocText || depth > MAX_BODY_DEPTH {
            return;
        }
        let clause = text[body.clause_start..body.cut.unwrap_or(end)].trim();
        if !clause.is_empty() {
            out.push(ShellClause {
                text: clause,
                reading: ClauseReading::Exact,
            });
        }
    }

    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut heredocs: Vec<Heredoc> = Vec::new();
    let mut open = vec![OpenBody::new(
        BodyKind::Bounded,
        0,
        bytes.len(),
        bytes.len(),
    )];
    let mut i = 0usize;
    loop {
        let depth = open.len();
        let Some(body) = open.last_mut() else {
            break;
        };
        let limit = body.limit;
        let closes = i < limit
            && bytes[i] == b')'
            && body.kind == BodyKind::Paren
            && body.quote == QuoteState::None;
        if i >= limit || closes {
            let end = i.min(limit);
            let next = if closes { i + 1 } else { body.resume };
            end_clause(text, body, depth, end, &mut out);
            if depth == MAX_BODY_DEPTH + 1 {
                out.push(ShellClause {
                    text: &text[body.start..end],
                    reading: ClauseReading::TooDeep,
                });
            }
            open.pop();
            i = next;
            continue;
        }

        let b = bytes[i];
        let next = bytes[..limit].get(i + 1).copied();
        if matches!(body.quote, QuoteState::Single | QuoteState::AnsiC) {
            if b == b'\\' && body.quote == QuoteState::AnsiC {
                i += 1;
            } else if b == b'\'' {
                body.quote = QuoteState::None;
            }
            i += 1;
            continue;
        }
        let plain = body.quote == QuoteState::None && body.kind != BodyKind::HeredocText;
        if b == b'\\' {
            i += 2;
            continue;
        }
        if (b == b'$' && next == Some(b'(')) || (plain && b == b'(') {
            let start = i + if b == b'$' { 2 } else { 1 };
            open.push(OpenBody::new(BodyKind::Paren, start, limit, limit));
            i = start;
            continue;
        }
        if b == b'`' {
            let start = i + 1;
            let mut end = start;
            while end < limit && bytes[end] != b'`' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            let end = end.min(limit);
            let resume = (end + 1).min(limit);
            open.push(OpenBody::new(BodyKind::Bounded, start, end, resume));
            i = start;
            continue;
        }
        if b == b'"' && body.kind != BodyKind::HeredocText {
            body.quote = if plain {
                QuoteState::Double
            } else {
                QuoteState::None
            };
        }
        if !plain {
            i += 1;
            continue;
        }

        let prev = (i > body.start).then(|| bytes[i - 1]);
        let comment = b == b'#'
            && prev.is_none_or(|p| p.is_ascii_whitespace() || matches!(p, b';' | b'|' | b'&'));
        let separator = match b {
            b';' | b'\n' => true,
            // `>|`, `>&`, `<&` and `&>` are redirections.
            b'|' => prev != Some(b'>'),
            b'&' => !matches!(prev, Some(b'>' | b'<')) && next != Some(b'>'),
            _ => comment,
        };
        if separator {
            end_clause(text, &open[depth - 1], depth, i, &mut out);
            for outer in open[..depth - 1].iter_mut().rev() {
                if outer.quote != QuoteState::None || outer.kind == BodyKind::HeredocText {
                    break;
                }
                outer.cut.get_or_insert(i);
            }
            i = if comment {
                text[i..limit].find('\n').map_or(limit, |at| i + at)
            } else {
                i + 1
            };
            let mut texts = Vec::new();
            if b == b'\n' {
                for heredoc in heredocs.drain(..) {
                    if let Some((end, resume)) = heredoc_text_end(text, i, limit, &heredoc) {
                        if !heredoc.quoted {
                            texts.push((i, end));
                        }
                        // The next heredoc's text starts on the line after.
                        i = (resume + 1).min(limit);
                    }
                }
            }
            let body = &mut open[depth - 1];
            body.clause_start = i;
            body.cut = None;
            // Each text hands on to the next one, the last to the clause behind.
            for (start, end) in texts.into_iter().rev() {
                open.push(OpenBody::new(BodyKind::HeredocText, start, end, i));
                i = start;
            }
            continue;
        }
        match b {
            b'\'' => {
                body.quote = if prev == Some(b'$') {
                    QuoteState::AnsiC
                } else {
                    QuoteState::Single
                };
            }
            b'<' if next == Some(b'<') => {
                if bytes[..limit].get(i + 2) == Some(&b'<') {
                    i += 3;
                    continue;
                }
                if let Some((heredoc, behind)) = heredoc_at(text, i, limit) {
                    heredocs.push(heredoc);
                    i = behind;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let base = text.as_ptr() as usize;
    out.sort_by_key(|clause| {
        let start = clause.text.as_ptr() as usize - base;
        (start, std::cmp::Reverse(clause.text.len()))
    });
    out
}

/// The clauses [`exact_shell_clauses`] reads, then the pieces only
/// [`split_shell_clauses`] finds, such as the lines of a script fed to a shell
/// through a heredoc.
fn shell_clauses_with_embedded(command: &str) -> Vec<ShellClause<'_>> {
    let mut out = exact_shell_clauses(command);
    let exact: std::collections::HashSet<&str> = out.iter().map(|clause| clause.text).collect();
    let split: Vec<_> = split_shell_clauses(command)
        .into_iter()
        .filter(|piece| !exact.contains(piece))
        .map(|text| ShellClause {
            text,
            reading: ClauseReading::Split,
        })
        .collect();
    out.extend(split);
    out
}

/// Whether one clause carries a `-C` that no located git invocation accounts
/// for. `in_script` is true for a clause read out of a string an evaluator
/// runs, where even a located `git -C` is refused: [`sibling_git_clauses`]
/// resolves the target of a clause it can see, not one inside a string.
fn clause_has_unresolved_git_c(clause: ShellClause<'_>, in_script: bool, depth: usize) -> bool {
    let ShellClause {
        text: clause,
        reading,
    } = clause;
    if reading == ClauseReading::TooDeep {
        // Refused when it could name git or a `-C`, rather than left unread.
        let lower = clause.to_ascii_lowercase();
        return lower.contains("git") || lower.contains("-c");
    }
    let tokens = scan_shell_tokens(clause);
    if locate_git(&tokens).is_some() {
        return parse_git_invocation(clause).is_some_and(|inv| in_script || inv.dir_overrides);
    }
    // Unquoted words only: a quoted "git -C" is text being searched for or
    // printed, not a command. A command word that expands (`$GIT`, `"$GIT"`,
    // `${GIT:-git}`, `$(which git)`) may be git once the shell has run it, so
    // it arms the scan as an unquoted git word does. Not in a piece that may
    // be heredoc text.
    let cmd_pos = command_position(&tokens);
    let expanding_cmd = reading == ClauseReading::Exact
        && tokens
            .get(cmd_pos)
            .is_some_and(|tok| tok.expands && tok.raw.contains(['$', '`']));
    let mut seen_git = false;
    let mut seen_dir_env = false;
    // A bare `-C` was read after git; the next word says whether it is a
    // search's context flag (`-C 3`) or git's -C aimed at a directory.
    let mut bare_c = false;
    let mut bare_small_c = false;
    for (idx, tok) in tokens
        .iter()
        .enumerate()
        .filter(|(_, tok)| !tok.is_redirect)
    {
        if expanding_cmd && idx == cmd_pos {
            seen_git = true;
            continue;
        }
        if tok.quoted {
            if bare_c {
                return true;
            }
            if bare_small_c && is_core_worktree_config(&tok.text) {
                return true;
            }
            bare_small_c = false;
            continue;
        }
        for word in tok.text.split_whitespace() {
            if std::mem::take(&mut bare_small_c) {
                if is_core_worktree_config(word) {
                    return true;
                }
                continue;
            }
            if std::mem::take(&mut bare_c) {
                if is_context_count(word) {
                    continue;
                }
                return true;
            }
            if !seen_git && is_git_dir_env_assignment(word) {
                seen_dir_env = true;
                continue;
            }
            if seen_git {
                if is_dash_c_text(word) {
                    match word.strip_prefix("-C") {
                        Some("") => bare_c = true,
                        Some(rest) if is_context_count(rest) => {}
                        _ => return true,
                    }
                    continue;
                }
                if word == "--git-dir"
                    || word == "--work-tree"
                    || word.starts_with("--git-dir=")
                    || word.starts_with("--work-tree=")
                {
                    return true;
                }
                if word == "-c" || word == "--config-env" {
                    bare_small_c = true;
                    continue;
                }
                if let Some(rest) = word
                    .strip_prefix("-c")
                    .or_else(|| word.strip_prefix("--config-env="))
                {
                    if is_core_worktree_config(rest) {
                        return true;
                    }
                }
            }
            if is_git_program(word) {
                if seen_dir_env {
                    return true;
                }
                seen_git = true;
            }
        }
    }
    if bare_c {
        return true;
    }
    let Some((at, kind)) = locate_evaluator(&tokens) else {
        return false;
    };
    let Some(script) = script_of(&tokens, at, kind) else {
        return false;
    };
    depth >= MAX_SCRIPT_DEPTH
        || shell_clauses_with_embedded(&script)
            .into_iter()
            .any(|inner| clause_has_unresolved_git_c(inner, true, depth + 1))
}

/// A clause with a `-C` that no located git invocation accounts for:
///
/// - unquoted `git` then `-C…` where git is not the command (`echo git -C ../x`,
///   a wrapper not in [`COMMAND_WRAPPERS`]), and
/// - a script string run by a shell evaluator (`bash -c '…'`, `sh -lc "…"`,
///   `eval "…"`, also behind a wrapper) that holds a git `-C`, located or not.
///
/// Such a `-C` may be aimed at another worktree whose scope was never
/// consulted, so a bound caller is refused rather than judged against its own
/// scope. A clause git is located in is left to [`sibling_git_clauses`]. A quoted
/// string that no evaluator runs (`rg -n "git -C" src`, `echo "git -C <dir>"`), a
/// `-C` before any git word (`grep -C 3 git f`) and one after git's subcommand
/// (`git log -C`) are not this case. A digits-only `-C` argument after an
/// unquoted git word (`rg -n git -C2 src`, `grep -rn git -C 3 src`) is read as a
/// search context flag, accepting that a git `-C` aimed at a directory named
/// only with digits, behind an unknown wrapper, is not caught.
fn unresolved_git_c(command: &str) -> Option<&str> {
    shell_clauses_with_embedded(command)
        .into_iter()
        .find(|clause| clause_has_unresolved_git_c(*clause, false, 0))
        .map(|clause| clause.text)
}

fn unresolved_git_c_verdict(command: &str, clause: &str, task_id: &str) -> PolicyVerdict {
    let shown: String = clause.trim().chars().take(120).collect();
    PolicyVerdict {
        status: PolicyStatus::Blocked,
        checked: false,
        target: command.to_string(),
        rule: GIT_C_UNRESOLVED.to_string(),
        severity: "hard".to_string(),
        reason: format!(
            "`-C` appears in `{shown}` but the git invocation it belongs to could not be \
             located, so the checkout it points at cannot be judged against its own task scope."
        ),
        demoted: String::new(),
        grant_id: String::new(),
        granted_by: String::new(),
        widened: String::new(),
        degraded: Vec::new(),
        task_id: task_id.to_string(),
        detail:
            "GitPulse refused before asking the harness: run git directly, or as `env git -C …`, \
                 so the target worktree can be resolved."
                .to_string(),
        detail_code: "git_c_unresolved".to_string(),
        ticket_id: String::new(),
        key_id: String::new(),
    }
}

/// The refusal for a `git -C` that lands in a subdirectory of another
/// registered worktree. Dropping the `-C` to ask that worktree's scope would
/// re-anchor the command's relative paths at its root, so the command is
/// refused rather than judged as a different one.
fn sibling_subdirectory_git_c_verdict(command: &str, clause: &str, task_id: &str) -> PolicyVerdict {
    let shown: String = clause.trim().chars().take(120).collect();
    PolicyVerdict {
        reason: format!(
            "`-C` in `{shown}` points inside another worktree but not at its root, so the \
             command cannot be judged against that worktree's task scope."
        ),
        detail: "GitPulse refused before asking the harness: point `git -C` at the worktree \
                 root and name paths relative to it."
            .to_string(),
        ..unresolved_git_c_verdict(command, clause, task_id)
    }
}

pub(crate) fn has_divergent_relative_git_c(cwd: &Path, repo_root: &Path, command: &str) -> bool {
    let (Ok(canon_cwd), Ok(canon_root)) = (cwd.canonicalize(), repo_root.canonicalize()) else {
        return false;
    };
    if canon_cwd == canon_root {
        return false;
    }
    // A directory inside the caller's own checkout is no worktree to this
    // reader, as before; one inside another registered worktree is that
    // worktree's.
    let resolve = |from: &Path, val: &str| {
        crate::repository_trust::resolve_registered_worktree_containing(&canon_root, from, val)
            .filter(|next| next.target == next.root || next.root != canon_root)
    };
    for ShellClause { text: clause, .. } in shell_clauses_with_embedded(command) {
        let Some(inv) = parse_git_invocation(clause) else {
            continue;
        };
        if inv.dir_overrides {
            continue;
        }
        let mut cur_root = canon_root.clone();
        let mut cur_cwd = canon_cwd.clone();
        for (_, _, val, expands) in inv.c_args {
            if expands {
                break;
            }
            if Path::new(&val).is_absolute() {
                if let Some(next) = resolve(&cur_root, &val) {
                    cur_root = next.target.clone();
                    cur_cwd = next.target;
                    continue;
                }
                break;
            }
            let via_root = resolve(&cur_root, &val);
            let via_cwd = resolve(&cur_cwd, &val);
            if via_root.as_ref().map(|next| &next.root) != via_cwd.as_ref().map(|next| &next.root) {
                return true;
            }
            match (via_root, via_cwd) {
                (Some(by_root), Some(by_cwd)) => {
                    cur_root = by_root.target;
                    cur_cwd = by_cwd.target;
                }
                _ => break,
            }
        }
    }
    false
}

/// One `git -C` clause that leaves the caller's checkout for another
/// registered worktree.
enum SiblingGitClause<'a> {
    /// `-C` resolves to the worktree's root: the root, and the clause with the
    /// `-C` dropped, to be judged against that worktree's scope.
    Judged(PathBuf, String),
    /// `-C` lands in a subdirectory of the worktree. Dropping it would
    /// re-anchor the clause's relative paths at the root, so the clause is
    /// refused for a bound caller instead of judged as a different command.
    Subdirectory(&'a str),
}

fn sibling_git_clauses<'a>(caller_root: &Path, command: &'a str) -> Vec<SiblingGitClause<'a>> {
    let Ok(canon_caller) = caller_root.canonicalize() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for ShellClause { text: clause, .. } in shell_clauses_with_embedded(command) {
        let Some(inv) = parse_git_invocation(clause) else {
            continue;
        };
        if inv.dir_overrides {
            continue;
        }
        // Each `-C` is read from the directory the one before it left git in,
        // which may be a subdirectory (`-C ../wt-b/src -C ..`).
        let mut cur = canon_caller.clone();
        let mut cur_dir = canon_caller.clone();
        let mut omit = vec![false; inv.tokens.len()];
        let mut resolved_all = true;
        for (flag_idx, val_idx, val, expands) in &inv.c_args {
            if *expands {
                resolved_all = false;
                break;
            }
            let Some(next) = crate::repository_trust::resolve_registered_worktree_containing(
                &canon_caller,
                &cur_dir,
                val,
            ) else {
                resolved_all = false;
                break;
            };
            omit[*flag_idx] = true;
            if let Some(vi) = val_idx {
                omit[*vi] = true;
            }
            cur = next.root;
            cur_dir = next.target;
        }
        if !resolved_all || cur == canon_caller {
            continue;
        }
        if cur_dir != cur {
            out.push(SiblingGitClause::Subdirectory(clause));
            continue;
        }
        let mut idx = 0usize;
        while idx < inv.tokens.len() {
            if inv.tokens[idx].is_redirect {
                omit[idx] = true;
                if idx + 1 < inv.tokens.len() {
                    omit[idx + 1] = true;
                }
                idx += 2;
                continue;
            }
            idx += 1;
        }
        let rewritten: Vec<&str> = inv
            .tokens
            .iter()
            .enumerate()
            .filter_map(|(i, tok)| if omit[i] { None } else { Some(tok.raw) })
            .collect();
        if !rewritten.is_empty() {
            out.push(SiblingGitClause::Judged(cur, rewritten.join(" ")));
        }
    }
    out
}

/// Judges one write by an agent's file tool against this checkout's bound task
/// scope, recording nothing.
///
/// The file-tool hook's entry to the gate, resolved through the same
/// [`hook_scope`] as [`check_command_in_scope`] — so `echo x > f`, `sed -i … f`
/// and an Edit of `f` are measured against one declaration. Before this, the
/// Edit/Write hook checked collisions only, and the most common way an agent
/// writes a file was fenced by nothing.
///
/// An unbound checkout is not sent to the harness at all. There is no scope to
/// fence, and the file tools run far more often than anything else an agent
/// does; asking would add a sidecar round trip to every edit for an answer
/// (`task.absent`, demoted) that cannot change what the hook says.
/// The rule an agent write to `.git/hooks/*`, `.mcp.json`,
/// `.claude/settings*.json` or `.codex` is refused under.
pub(crate) const SECURITY_PROTECTED_PATH: &str = "security.protected_path";

fn normalize_slash_components(path: &Path) -> Vec<String> {
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !parts.is_empty() {
                    parts.pop();
                }
            }
            std::path::Component::Normal(s) => {
                parts.push(s.to_string_lossy().replace('\\', "/"));
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {}
        }
    }
    parts
}

/// Resolves symlinks (including dangling symlinks) component-by-component up to
/// 40 hops and canonicalizes the deepest existing ancestor so platform aliases
/// like `/var` vs `/private/var` match consistently.
pub(crate) fn resolve_existing_prefix_and_tail(path: &Path) -> PathBuf {
    resolve_existing_prefix_and_tail_inner(path).0
}

/// Like [`resolve_existing_prefix_and_tail`], but returns `None` if symlink
/// resolution exceeds the 40-hop limit or a symlink cannot be read, allowing
/// security-sensitive callers (such as capability grant checks) to fail closed.
pub(crate) fn resolve_existing_prefix_and_tail_checked(path: &Path) -> Option<PathBuf> {
    let (resolved, ok) = resolve_existing_prefix_and_tail_inner(path);
    ok.then_some(resolved)
}

fn resolve_existing_prefix_and_tail_inner(path: &Path) -> (PathBuf, bool) {
    // Follow symlinks (including dangling symlinks) component-by-component up to 40 hops,
    // then canonicalize the deepest existing ancestor so `/var` vs `/private/var` matches.
    let mut cur = PathBuf::new();
    let mut remaining: Vec<std::ffi::OsString> = path
        .components()
        .filter_map(|c| match c {
            std::path::Component::RootDir => {
                cur.push(std::path::MAIN_SEPARATOR_STR);
                None
            }
            std::path::Component::Prefix(p) => {
                cur.push(p.as_os_str());
                None
            }
            std::path::Component::CurDir => None,
            std::path::Component::ParentDir => Some(std::ffi::OsString::from("..")),
            std::path::Component::Normal(s) => Some(s.to_os_string()),
        })
        .collect();
    remaining.reverse();

    let mut hops = 0usize;
    let mut ok = true;
    while let Some(seg) = remaining.pop() {
        if seg == ".." {
            if cur.as_os_str().is_empty() || cur.ends_with("..") {
                cur.push("..");
            } else {
                cur.pop();
            }
            continue;
        }
        cur.push(&seg);
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                if hops >= 40 {
                    ok = false;
                    break;
                }
                match std::fs::read_link(&cur) {
                    Ok(target) => {
                        hops += 1;
                        if target.is_absolute() {
                            cur = PathBuf::new();
                        } else {
                            cur.pop();
                        }
                        let mut expanded: Vec<std::ffi::OsString> = target
                            .components()
                            .filter_map(|c| match c {
                                std::path::Component::RootDir => {
                                    cur.push(std::path::MAIN_SEPARATOR_STR);
                                    None
                                }
                                std::path::Component::Prefix(p) => {
                                    cur.push(p.as_os_str());
                                    None
                                }
                                std::path::Component::CurDir => None,
                                std::path::Component::ParentDir => {
                                    Some(std::ffi::OsString::from(".."))
                                }
                                std::path::Component::Normal(s) => Some(s.to_os_string()),
                            })
                            .collect();
                        expanded.reverse();
                        remaining.extend(expanded);
                    }
                    // Not followed, but the rest of the path is still walked: a
                    // caller that ignores `ok` must not lose the segments below.
                    Err(_) => ok = false,
                }
            }
        }
    }

    let mut tail = Vec::new();
    let mut probe = cur.clone();
    let resolved = loop {
        if let Ok(canon) = probe.canonicalize() {
            let mut resolved = canon;
            for seg in tail.into_iter().rev() {
                resolved.push(seg);
            }
            break resolved;
        }
        let Some(name) = probe.file_name().map(|s| s.to_os_string()) else {
            break cur;
        };
        tail.push(name);
        if !probe.pop() {
            break cur;
        }
    };
    (resolved, ok)
}

/// Longest word [`brace_expand_word`] will expand, and the most words it will produce
/// (intermediate ones counted). A word past either is not expanded at all.
const BRACE_EXPANSION_MAX_WORD_BYTES: usize = 4096;
const BRACE_EXPANSION_MAX_WORDS: usize = 256;

/// The reason given for a word whose brace pattern is too large to expand within budget.
const PROTECTED_KIND_UNCHECKABLE_BRACES: &str =
    "a brace pattern too large to check against the protected paths";

/// The reason given for a command past [`MAX_ARRIVALS`] or [`MAX_FOLDER_BYTES`].
const PROTECTED_KIND_TOO_MANY_ARRIVALS: &str =
    "more copied or moved files, or a longer folder path, than can be checked against the \
     protected paths";

/// The words the shell's brace expansion makes of `word`, done on the whole word so that a
/// group spanning a `/` (`.git/{hooks/pre-commit,y}`, `{.git/hooks,foo}/x`) is read as the
/// paths it becomes. A sequence group (`{a..c}`, `{1..3}`) becomes `*`, which covers every
/// name it can produce (letters and digits only, so never a `/` or a leading `.`). A group
/// that is neither a list nor a sequence stays literal, as in the shell.
///
/// `None` when the word is longer than [`BRACE_EXPANSION_MAX_WORD_BYTES`] or would take more
/// than [`BRACE_EXPANSION_MAX_WORDS`] words: the cross product of a few groups is exponential
/// in a word the agent chose, so past the budget the caller refuses the word rather than
/// spend the gate's time on it.
fn brace_expand_word(word: &str) -> Option<Vec<String>> {
    /// Whether the inside of a comma-less group is a sequence: `a..e`, `1..10`, `1..10..2`.
    fn is_sequence(body: &str) -> bool {
        let is_int = |s: &str| {
            let digits = s.strip_prefix(['-', '+']).unwrap_or(s);
            !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
        };
        let is_letter = |s: &str| s.len() == 1 && s.as_bytes()[0].is_ascii_alphabetic();
        let parts: Vec<&str> = body.split("..").collect();
        matches!(parts.len(), 2 | 3)
            && ((is_int(parts[0]) && is_int(parts[1]))
                || (is_letter(parts[0]) && is_letter(parts[1])))
            && parts.get(2).is_none_or(|step| is_int(step))
    }

    /// The first group of `word` the shell would expand: its `{`, its `}`, and the commas
    /// between them at its own depth (none for a sequence). One pass.
    fn first_group(word: &str) -> Option<(usize, usize, Vec<usize>)> {
        let bytes = word.as_bytes();
        let mut open: Vec<(usize, Vec<usize>)> = Vec::new();
        let mut best: Option<(usize, usize, Vec<usize>)> = None;
        for (idx, &b) in bytes.iter().enumerate() {
            match b {
                b'{' => open.push((idx, Vec::new())),
                b',' => {
                    if let Some((_, commas)) = open.last_mut() {
                        commas.push(idx);
                    }
                }
                b'}' => {
                    let Some((start, commas)) = open.pop() else {
                        continue;
                    };
                    let expands = !commas.is_empty() || is_sequence(&word[start + 1..idx]);
                    if expands && best.as_ref().is_none_or(|(at, _, _)| start < *at) {
                        best = Some((start, idx, commas));
                    }
                    // An outermost group that expands is the leftmost one that can.
                    if open.is_empty() && best.is_some() {
                        return best;
                    }
                }
                _ => {}
            }
        }
        best
    }

    if !word.contains('{') {
        return Some(vec![word.to_string()]);
    }
    if word.len() > BRACE_EXPANSION_MAX_WORD_BYTES {
        return None;
    }
    let mut made = 1usize;
    let mut pending = vec![word.to_string()];
    let mut done = Vec::new();
    while let Some(current) = pending.pop() {
        let Some((start, end, commas)) = first_group(&current) else {
            done.push(current);
            continue;
        };
        let prefix = &current[..start];
        let suffix = &current[end + 1..];
        if commas.is_empty() {
            made += 1;
            if made > BRACE_EXPANSION_MAX_WORDS {
                return None;
            }
            pending.push(format!("{prefix}*{suffix}"));
            continue;
        }
        made += commas.len() + 1;
        if made > BRACE_EXPANSION_MAX_WORDS {
            return None;
        }
        let mut from = start + 1;
        for cut in commas.iter().copied().chain(std::iter::once(end)) {
            pending.push(format!("{prefix}{}{suffix}", &current[from..cut]));
            from = cut + 1;
        }
    }
    Some(done)
}

/// The directory a `cp`/`mv`/`ln`/`install` short-flag word names with `-t`: `Some(Some(dir))`
/// for `-t<dir>` or a bundle such as `-rt<dir>`, `Some(None)` when the bundle ends in `t` and
/// the directory is the next word, `None` when the word holds no `-t`.
fn attached_target_dir(arg: &str) -> Option<Option<&str>> {
    let flags = arg.strip_prefix('-')?;
    if flags.is_empty() || flags.starts_with('-') {
        return None;
    }
    for (idx, ch) in flags.char_indices() {
        if ch == 't' {
            let rest = &flags[idx + 1..];
            return Some((!rest.is_empty()).then_some(rest));
        }
        // Letters that take no value; any other may own the rest of the word.
        if !matches!(
            ch,
            'r' | 'R'
                | 'f'
                | 'i'
                | 'n'
                | 'p'
                | 'a'
                | 'v'
                | 'u'
                | 'l'
                | 's'
                | 'L'
                | 'P'
                | 'H'
                | 'd'
                | 'b'
                | 'x'
        ) {
            return None;
        }
    }
    None
}

/// What a refused write to Waylode's own settings is called.
const WAYLODE_SETTINGS: &str = "Waylode's own settings";

/// What a refused change to Manvi's user config, or to the model in it, is called.
const MANVI_SETTINGS: &str = "Manvi's own settings";

/// The folders Manvi's `manvi/config.yaml` stands in, as a path or a command
/// line spells them.
const MANVI_FOLDER_PARENTS: [&str; 8] = [
    "application support",
    ".config",
    "roaming",
    "$appdata",
    "${appdata}",
    "%appdata%",
    "$xdg_config_home",
    "${xdg_config_home}",
];

/// The variable that moves Manvi's user config.
const MANVI_USER_CONFIG_ENV: &str = "MANVI_USER_CONFIG";

/// Whether `parts` name Manvi's user config, which holds the person's choice of
/// model: by its usual places, by the variable that moves it, or by where this
/// process's environment puts it.
fn manvi_settings_target(parts: &[String], is: NameMatch) -> Option<&'static str> {
    let last = parts.last()?;
    let named = last.eq_ignore_ascii_case(&format!("${MANVI_USER_CONFIG_ENV}"))
        || last.eq_ignore_ascii_case(&format!("${{{MANVI_USER_CONFIG_ENV}}}"))
        || std::env::var_os(MANVI_USER_CONFIG_ENV).is_some_and(|path| {
            spellings_of(Path::new(&path))
                .iter()
                .any(|file| file.len() == parts.len() && starts_with_ignoring_case(parts, file))
        });
    // A pattern that names neither the folder nor the file, such as
    // `.config/*/*` in a project, is any program's.
    let names = |part: &str| part.chars().any(char::is_alphanumeric);
    let usual = matches!(parts, [.., parent, manvi, file]
        if is(file, "config.yaml")
            && is(manvi, "manvi")
            && (parent.starts_with(['$', '%']) || names(manvi) || names(file))
            && MANVI_FOLDER_PARENTS.iter().any(|name| parent.eq_ignore_ascii_case(name)));
    // The folders as this process finds them, also where a pattern leads there.
    let found = || {
        is(last, "config.yaml")
            && manvi_folders().iter().any(|folder| {
                parts.len() == folder.len() + 1 && starts_with_ignoring_case(parts, folder)
            })
    };
    let patterned = || {
        led_by_pattern(
            parts,
            is,
            &manvi_folders(),
            &|end| matches!(parts.get(end..), Some([file]) if is(file, "config.yaml")),
        )
    };
    (named || usual || found() || patterned()).then_some(MANVI_SETTINGS)
}

/// Where Manvi's user config folder is or may be, by this process's variables
/// and by the usual paths under the home folder however it is written.
fn manvi_folders() -> Vec<Vec<String>> {
    let base = |name: &str| crate::env_compat::absolute_base(std::env::var_os(name));
    let mut folders: Vec<Vec<String>> = ["XDG_CONFIG_HOME", "APPDATA"]
        .into_iter()
        .filter_map(base)
        .flat_map(|dir| spellings_of(&dir.join("manvi")))
        .collect();
    let homes = ["~", "$HOME", "${HOME}"]
        .into_iter()
        .map(|written| vec![written.to_owned()])
        .chain(base("HOME").map(|home| normalize_slash_components(&home)));
    for home in homes {
        for below in [&["Library", "Application Support"][..], &[".config"]] {
            let mut folder = home.clone();
            folder.extend(below.iter().map(|part| (*part).to_owned()));
            folder.push("manvi".to_owned());
            folders.push(folder);
        }
    }
    folders
}

/// Whether the clause runs `manvi use` with a model to use (`manvi global` is
/// the same command). Showing the choice, `manvi use` or `manvi use --json`, is
/// not a change.
fn changes_manvi_model(tokens: &[ShellToken<'_>]) -> bool {
    let is_manvi = |tok: &ShellToken<'_>| {
        let name = tok.text.rsplit(['/', '\\']).next().unwrap_or_default();
        let name = name.to_ascii_lowercase();
        name.strip_suffix(".exe").unwrap_or(&name) == "manvi"
    };
    let start = command_position(tokens);
    let Some(first) = tokens.get(start) else {
        return false;
    };
    // After a wrapper, whose options take words of their own, the program is the
    // first later word that is Manvi.
    let program_after = |from: usize| {
        tokens[from..]
            .iter()
            .position(is_manvi)
            .map(|found| from + found)
    };
    let at = if is_manvi(first) {
        Some(start)
    } else if is_command_wrapper(first) {
        program_after(start + 1)
    } else {
        // `find … -exec manvi use cloud`
        tokens
            .iter()
            .position(|tok| matches!(tok.word(), "-exec" | "-execdir" | "-ok" | "-okdir"))
            .and_then(|flag| program_after(flag + 1))
    };
    let Some(at) = at else {
        return false;
    };
    let words = words_of(&tokens[at + 1..]);
    let mut words = words.iter().skip_while(|word| word.starts_with('-'));
    if !matches!(words.next(), Some(&("use" | "global"))) {
        return false;
    }
    // A mode that is written, one the shell or `xargs` still has to supply.
    words.any(|word| matches!(*word, "cloud" | "local" | "bedrock"))
        || tokens[at + 1..]
            .iter()
            .any(|tok| tok.expands && !tok.is_redirect)
        || tokens[..at]
            .iter()
            .any(|tok| tok.word().rsplit('/').next() == Some("xargs"))
}

/// Files in Waylode's data folders that say what an agent may do or spend, or
/// where its work runs: `tools.json` (tool families, custom launchers, agent
/// permissions), isolation, spend limits, task sources and runners. `policy.json`
/// is judged beside them.
const WAYLODE_SETTINGS_FILES: [&str; 6] = [
    "tools.json",
    "isolation-policy.json",
    "spend-breakers.json",
    "external-sources.json",
    "runners.json",
    "cloud-vms.json",
];

/// Folders there of what the person has approved or trusts.
const WAYLODE_APPROVAL_FOLDERS: [&str; 5] = [
    "repository-trust-v1",
    "worktree-hook-approvals-v1",
    "runner-approvals-v1",
    "runner-ssh-configs",
    "runner-known-hosts",
];

/// The folders a `waylode` or `gitpulse` data folder stands directly in, as a
/// path or a command line spells them. `.local/state` is judged beside them.
const WAYLODE_FOLDER_PARENTS: [&str; 12] = [
    "application support",
    ".config",
    "roaming",
    "programdata",
    "etc",
    "$appdata",
    "${appdata}",
    "%appdata%",
    "$xdg_config_home",
    "${xdg_config_home}",
    "$xdg_state_home",
    "${xdg_state_home}",
];

/// How a component of a path is held against a name: as it is written, or as
/// the pattern a shell would expand.
type NameMatch = fn(&str, &str) -> bool;

/// Whether `parts` name one of Waylode's own settings: by the usual names of its
/// data folders, by the variables that move them, or by where this process finds
/// them now (`WAYLODE_HOME`, the folder overrides and `WAYLODE_TOOL_CONFIG`).
fn waylode_settings_target(parts: &[String], is: NameMatch) -> Option<&'static str> {
    if names_the_tool_config(parts) {
        return Some(WAYLODE_SETTINGS);
    }
    let file = |part: &String| {
        WAYLODE_SETTINGS_FILES.iter().any(|name| is(part, name)) || is(part, "policy.json")
    };
    let folder = |part: &String| WAYLODE_APPROVAL_FOLDERS.iter().any(|name| is(part, name));
    // Cheap first: most paths name none of these, and the rest reads the disk.
    if !parts.iter().any(folder) && !parts.last().is_some_and(file) {
        return None;
    }
    // A folder's own name is compared as written: `*` would stand for any of
    // them, in any project. See `led_by_pattern` for patterns there.
    let literal = |part: &str, name: &str| part.eq_ignore_ascii_case(name);
    let inside = |end: usize| match parts.get(end..).unwrap_or_default() {
        [name] => file(name) || folder(name),
        [managed, name] if is(managed, "managed") => is(name, "policy.json"),
        [name, ..] => folder(name),
        [] => false,
    };
    let spelled = (0..parts.len()).any(|at| {
        let part = &parts[at];
        let variable = |name: &str| {
            part.eq_ignore_ascii_case(&format!("${name}"))
                || part.eq_ignore_ascii_case(&format!("${{{name}}}"))
        };
        if variable("WAYLODE_CONFIG_DIR") || variable("WAYLODE_STATE_DIR") {
            return inside(at + 1);
        }
        if variable("WAYLODE_HOME") {
            return parts
                .get(at + 1)
                .is_some_and(|next| is(next, "config") || is(next, "state"))
                && inside(at + 2);
        }
        let named = |name: &str| {
            literal(part, name)
                || (at > 0 && parts[at - 1].starts_with(['$', '%']) && is(part, name))
        };
        let waylode = named("waylode") || named("gitpulse");
        let parent = |back: usize, name: &str| at >= back && literal(&parts[at - back], name);
        waylode
            && (WAYLODE_FOLDER_PARENTS.iter().any(|name| parent(1, name))
                || (parent(2, ".local") && parent(1, "state")))
            && inside(at + 1)
    });
    let found_now = || {
        [
            crate::path_layout::config_dir(),
            crate::path_layout::state_dir(),
            crate::tool_config::legacy_config_dir(),
        ]
        .into_iter()
        .flatten()
        .flat_map(|dir| spellings_of(&dir))
        .any(|dir| starts_with_ignoring_case(parts, &dir) && inside(dir.len()))
    };
    (spelled || found_now() || led_by_pattern(parts, is, &data_folders(), &inside))
        .then_some(WAYLODE_SETTINGS)
}

/// Whether a pattern in `parts` can expand into a data folder: only where what
/// is written before it is the beginning of that folder's path. So
/// `~/.config/way*/tools.json` can, and `dist/*/*/*` in a project cannot.
fn led_by_pattern(
    parts: &[String],
    is: NameMatch,
    folders: &[Vec<String>],
    inside: &dyn Fn(usize) -> bool,
) -> bool {
    let fixed = parts.iter().position(|part| part.contains(['*', '?', '[']));
    // A pattern from the first component on has no beginning to go by.
    if fixed.is_none_or(|at| at == 0) {
        return false;
    }
    folders.iter().any(|folder| {
        parts.len() > folder.len()
            && parts.iter().zip(folder).all(|(part, name)| is(part, name))
            && inside(folder.len())
    })
}

/// Where Waylode's data folders are or may be: as this process finds them, and
/// by the usual paths under the home folder however it is written.
fn data_folders() -> Vec<Vec<String>> {
    let mut folders: Vec<Vec<String>> = [
        crate::path_layout::config_dir(),
        crate::path_layout::state_dir(),
        crate::tool_config::legacy_config_dir(),
    ]
    .into_iter()
    .flatten()
    .flat_map(|dir| spellings_of(&dir))
    .collect();
    let home = crate::env_compat::absolute_base(std::env::var_os("HOME"));
    let homes = ["~", "$HOME", "${HOME}"]
        .into_iter()
        .map(|written| vec![written.to_owned()])
        .chain(home.map(|home| normalize_slash_components(&home)));
    for home in homes {
        for below in [
            &["Library", "Application Support"][..],
            &[".config"],
            &[".local", "state"],
        ] {
            for name in ["waylode", "gitpulse"] {
                let mut folder = home.clone();
                folder.extend(below.iter().map(|part| (*part).to_owned()));
                folder.push(name.to_owned());
                folders.push(folder);
            }
        }
    }
    folders
}

/// Whether `parts` are the settings file a variable points Waylode at, whatever
/// it is called.
fn names_the_tool_config(parts: &[String]) -> bool {
    use crate::tool_config::{LEGACY_TOOL_CONFIG_ENV, TOOL_CONFIG_ENV};
    let written = parts.last().is_some_and(|last| {
        [TOOL_CONFIG_ENV, LEGACY_TOOL_CONFIG_ENV]
            .iter()
            .any(|name| *last == format!("${name}") || *last == format!("${{{name}}}"))
    });
    written
        || (std::env::var_os(TOOL_CONFIG_ENV)
            .or_else(|| std::env::var_os(LEGACY_TOOL_CONFIG_ENV))
            .is_some()
            && crate::tool_config::config_path().is_ok_and(|path| {
                spellings_of(&path)
                    .iter()
                    .any(|file| file.len() == parts.len() && starts_with_ignoring_case(parts, file))
            }))
}

/// `path` as written and with its links followed, each as components.
fn spellings_of(path: &Path) -> [Vec<String>; 2] {
    [
        normalize_slash_components(path),
        normalize_slash_components(&resolve_existing_prefix_and_tail(path)),
    ]
}

fn starts_with_ignoring_case(parts: &[String], prefix: &[String]) -> bool {
    parts.len() >= prefix.len()
        && parts
            .iter()
            .zip(prefix)
            .all(|(part, expected)| part.eq_ignore_ascii_case(expected))
}

/// The refusal of a write to Waylode's own settings by a file tool, wherever the
/// file is: they lie outside every checkout, where nothing else looks.
pub(crate) fn waylode_settings_write(cwd: &str, file_path: &str) -> Option<PolicyVerdict> {
    protected_target_by(cwd, file_path, own_settings_target)
        .filter(|label| [WAYLODE_SETTINGS, MANVI_SETTINGS].contains(label))
        .map(|label| protected_agent_write_verdict(file_path, label))
}

/// [`waylode_settings_write`] for a command line: whether any file it writes is
/// one of them, whatever else it writes. A line past the bounds on the check is
/// refused.
pub(crate) fn waylode_settings_command(cwd: &str, command: &str) -> Option<PolicyVerdict> {
    let kind = match command_write_target(cwd, command, &OWN_SETTINGS)? {
        Found::File(_, label) => label,
        Found::Unchecked(why) => why,
    };
    Some(protected_agent_write_verdict(command, kind))
}

/// Why a command line is refused.
enum Found {
    /// It writes this protected file, or takes it away, and what that file is
    /// protected as.
    File(String, &'static str),
    /// It is past a bound on the check.
    Unchecked(&'static str),
}

impl Found {
    fn kind(&self) -> &str {
        match self {
            Self::File(word, _) => word,
            Self::Unchecked(why) => why,
        }
    }
}

/// Names what a path, as components, is protected as. The flag says that they
/// start at the repository's root.
type Judge = fn(&[String], bool) -> Option<&'static str>;

/// Which files a command line is searched for.
struct Protected {
    /// For a word taken as it is written.
    written: Judge,
    /// For a word whose pattern characters the shell expands.
    in_command: Judge,
}

const EVERY_PROTECTED: Protected = Protected {
    written: components_match_protected_target,
    in_command: command_word_target,
};

/// Only Waylode's own settings.
const OWN_SETTINGS: Protected = Protected {
    written: own_settings_target,
    in_command: |parts, repo_relative| {
        own_settings_target(parts, repo_relative).or_else(|| own_settings_pattern(parts))
    },
};

impl Protected {
    fn find_written(&self, repo_path: &str, word: &str) -> Option<Found> {
        Self::find(repo_path, word, self.written)
    }

    fn find_in_command(&self, repo_path: &str, word: &str) -> Option<Found> {
        Self::find(repo_path, word, self.in_command)
    }

    fn find(repo_path: &str, word: &str, judge: Judge) -> Option<Found> {
        Some(match protected_target_by(repo_path, word, judge)? {
            why @ PROTECTED_KIND_UNCHECKABLE_BRACES => Found::Unchecked(why),
            label => Found::File(word.to_string(), label),
        })
    }
}

fn own_settings_target(parts: &[String], _repo_relative: bool) -> Option<&'static str> {
    let is: NameMatch = |part, name| part.eq_ignore_ascii_case(name);
    waylode_settings_target(parts, is).or_else(|| manvi_settings_target(parts, is))
}

/// [`own_settings_target`] for `parts` with `*`, `?` or `[` in them.
fn own_settings_pattern(parts: &[String]) -> Option<&'static str> {
    parts
        .iter()
        .any(|part| part.contains(['*', '?', '[']))
        .then(|| {
            waylode_settings_target(parts, shell_pattern_matches)
                .or_else(|| manvi_settings_target(parts, shell_pattern_matches))
        })
        .flatten()
}

/// What Waylode keeps in a repository's Git folder and decides by: who an agent is, which limits it
/// accepted, who checked what it said, and the keys its records are checked with. The names a write
/// is refused under.
const WAYLODE_LANE_RECORDS: &str = ".git/gitpulse/lanes/{handoffs,peers,statements}.json";
const WAYLODE_KEYS: &str = ".git/gitpulse/*.key";

/// One of those files. What the folder above them is called is not asked: the Git folder of a bare
/// repository has any name.
fn waylode_state_target(parts: &[String], is: NameMatch) -> Option<&'static str> {
    match parts {
        [.., own, lanes, file]
            if is(own, "gitpulse")
                && is(lanes, "lanes")
                && ["handoffs.json", "peers.json", "statements.json"]
                    .iter()
                    .any(|name| is(file, name)) =>
        {
            Some(WAYLODE_LANE_RECORDS)
        }
        [.., own, file]
            if is(own, "gitpulse") && (is(file, "trace.key") || is(file, "campaign.key")) =>
        {
            Some(WAYLODE_KEYS)
        }
        _ => None,
    }
}

/// [`waylode_state_target`] for `parts` with `*`, `?` or `[` in them, below a Git folder: in a
/// project's own folders `*/*/*.json` is the project's.
fn waylode_state_pattern(parts: &[String]) -> Option<&'static str> {
    let git = parts
        .iter()
        .position(|part| shell_pattern_matches(part, ".git"))?;
    let below = &parts[git..];
    if !below.iter().any(|part| part.contains(['*', '?', '['])) {
        return None;
    }
    // `**` may stand for both folders between.
    let spelled: Vec<String> = below
        .iter()
        .flat_map(|part| vec![part.clone(); if part == "**" { 2 } else { 1 }])
        .collect();
    waylode_state_target(&spelled, shell_pattern_matches)
}

fn components_match_protected_target(
    parts: &[String],
    repo_relative: bool,
) -> Option<&'static str> {
    if parts.is_empty() {
        return None;
    }
    if let Some(hit) = own_settings_target(parts, repo_relative) {
        return Some(hit);
    }
    let named: NameMatch = |part, name| part.eq_ignore_ascii_case(name);
    if let Some(hit) = waylode_state_target(parts, named) {
        return Some(hit);
    }
    // `.git/hooks` or `.git/hooks/*` anywhere in path (covers repo, submodules, linked worktree hooks).
    for win in parts.windows(2) {
        if win[0].eq_ignore_ascii_case(".git") && win[1].eq_ignore_ascii_case("hooks") {
            return Some(".git/hooks/*");
        }
    }
    // `.claude/settings*.json` in `.claude` directory.
    for win in parts.windows(2) {
        if win[0].eq_ignore_ascii_case(".claude") {
            let lower = win[1].to_ascii_lowercase();
            if lower.starts_with("settings") && lower.ends_with(".json") {
                return Some(".claude/settings*.json");
            }
        }
    }
    // `.mcp.json` at repository root (avoid blocking e.g. `plugins/waylode/.mcp.json`).
    if repo_relative && parts.len() == 1 && parts[0].eq_ignore_ascii_case(".mcp.json") {
        return Some(".mcp.json");
    }
    // Codex's folder in the repository, and elsewhere its configuration and
    // hooks: Codex keeps worktrees under `~/.codex`, whose files are not its
    // settings.
    let codex = |part: &String| part.eq_ignore_ascii_case(".codex");
    if repo_relative && parts.iter().any(codex) {
        return Some(".codex");
    }
    for win in parts.windows(2) {
        if codex(&win[0])
            && (win[1].eq_ignore_ascii_case("config.toml")
                || win[1].eq_ignore_ascii_case("hooks.json"))
        {
            return Some(".codex");
        }
    }
    // `.waylode/ci.toml`, `.waylode/hooks.*`, `.waylode/capability-grants.json`,
    // `.gitpulse/hooks.toml`, `.gitpulse/hooks.json`, `.devcouncil/harness-grants.json`
    // (declarative CI / hook / grant-ledger configs must not be modified by agents).
    for win in parts.windows(2) {
        if win[0].eq_ignore_ascii_case(".waylode") {
            let lower = win[1].to_ascii_lowercase();
            if lower == "capability-grants.json" {
                return Some(".waylode/capability-grants.json");
            }
            if lower == "ci.toml" || lower.starts_with("hooks.") {
                return Some(".waylode/ci.toml");
            }
        }
        if win[0].eq_ignore_ascii_case(".gitpulse") {
            let lower = win[1].to_ascii_lowercase();
            if lower == "ci.toml" || lower.starts_with("hooks.") {
                return Some(".gitpulse/hooks.*");
            }
        }
        if win[0].eq_ignore_ascii_case(".devcouncil")
            && win[1].eq_ignore_ascii_case("harness-grants.json")
        {
            return Some(".devcouncil/harness-grants.json");
        }
    }
    None
}

/// Whether the repository-relative `path` is one of agents' settings files:
/// what the command check keeps agents from writing.
pub(crate) fn is_agent_settings_path(path: &str) -> bool {
    let parts: Vec<String> = path.split('/').map(str::to_owned).collect();
    components_match_protected_target(&parts, true).is_some()
}

fn is_protected_agent_write_path(repo_path: &str, file_path: &str) -> Option<&'static str> {
    protected_target_by(repo_path, file_path, components_match_protected_target)
}

/// [`components_match_protected_target`] for a word of a command line, where the
/// shell expands pattern characters: a pattern that could name a protected file
/// is one too. A path given to a file tool is taken as written.
fn command_word_target(parts: &[String], repo_relative: bool) -> Option<&'static str> {
    components_match_protected_target(parts, repo_relative)
        .or_else(|| pattern_reaches_protected_target(parts, repo_relative))
}

/// The protected files a pattern is held against, by folder: those the programs
/// read, fewer than the names a literal path is refused under. Git's hooks,
/// where any name counts, are judged apart.
const PATTERN_PROTECTED_FILES: [(&str, &[&str]); 5] = [
    (".claude", &["settings.json", "settings.local.json"]),
    (".codex", &["config.toml", "hooks.json"]),
    (
        ".waylode",
        &[
            "capability-grants.json",
            "ci.toml",
            "hooks.toml",
            "hooks.json",
        ],
    ),
    (".gitpulse", &["ci.toml", "hooks.toml", "hooks.json"]),
    (".devcouncil", &["harness-grants.json"]),
];

/// Whether `parts`, with `*`, `?` or `[` in them, could name one of those files,
/// something in a `.git/hooks` or the `.mcp.json` at the repository root. A
/// pattern deeper in one of the named folders reaches none of its files.
fn pattern_reaches_protected_target(parts: &[String], repo_relative: bool) -> Option<&'static str> {
    let is_pattern = |part: &String| part.contains(['*', '?', '[']);
    if let Some(hit) = own_settings_pattern(parts).or_else(|| waylode_state_pattern(parts)) {
        return Some(hit);
    }
    let hooks = parts.windows(2).position(|pair| {
        shell_pattern_matches(&pair[0], ".git") && shell_pattern_matches(&pair[1], "hooks")
    });
    if hooks.is_some_and(|at| parts[at..].iter().any(is_pattern)) {
        return Some(".git/hooks/*");
    }
    // Leading `**` components may stand for no folder at all.
    let skipped = parts.iter().position(|part| part != "**")?;
    let (last, folders) = parts[skipped..].split_last()?;
    if repo_relative && folders.is_empty() {
        return ((skipped > 0 || is_pattern(last)) && shell_pattern_matches(last, ".mcp.json"))
            .then_some(".mcp.json");
    }
    // `**` may stand for no folder at all.
    let at = folders.iter().rposition(|part| part != "**")?;
    let folder = &folders[at];
    if at + 1 == folders.len() && !is_pattern(folder) && !is_pattern(last) {
        return None;
    }
    PATTERN_PROTECTED_FILES
        .iter()
        .find(|(name, files)| {
            shell_pattern_matches(folder, name)
                && files.iter().any(|file| shell_pattern_matches(last, file))
        })
        .map(|(name, _)| *name)
        .or_else(|| {
            (shell_pattern_matches(folder, ".claude") && pattern_reaches_a_settings_file(last))
                .then_some(".claude/settings*.json")
        })
}

/// Whether `pattern` could name a `settings*.json`, the family a literal path is
/// refused under: some leading part of it matches `settings`, and it ends `.json`.
fn pattern_reaches_a_settings_file(pattern: &str) -> bool {
    // A longer pattern has been counted as matching already.
    if pattern.len() > MAX_PATTERN_BYTES {
        return true;
    }
    let pattern = pattern.to_ascii_lowercase();
    pattern.strip_suffix(".json").is_some_and(|stem| {
        stem.char_indices()
            .any(|(at, c)| shell_pattern_matches(&stem[..at + c.len_utf8()], "settings"))
    })
}

/// Bounds on the work one command can ask for. The hook has a time limit, and a
/// check that runs out of it decides nothing.
const MAX_PATTERN_BYTES: usize = 256;
const MAX_CLASS_NAME: usize = 16;
/// Files a command's copies and moves may bring into folders, and the longest
/// folder they are judged in. Past either, the command is refused.
const MAX_ARRIVALS: usize = 1024;
const MAX_FOLDER_BYTES: usize = 1024;

#[cfg(test)]
thread_local! {
    /// Steps of pattern matching on this thread, for tests of its bounds.
    static PATTERN_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn count_pattern_steps(_steps: usize) {
    #[cfg(test)]
    PATTERN_STEPS.with(|total| total.set(total.get() + _steps));
}

/// Whether the shell pattern `pattern` matches `name`, without regard to case.
/// A bracket expression counts as any one character. No wildcard or bracket
/// matches the dot a name starts with.
fn shell_pattern_matches(pattern: &str, name: &str) -> bool {
    if name.starts_with('.') && !pattern.starts_with('.') {
        return false;
    }
    // No file name is this long. A longer pattern counts as matching, so that
    // matching stays cheap and errs towards refusing.
    if pattern.len() > MAX_PATTERN_BYTES {
        return true;
    }
    let pattern: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let name: Vec<char> = name.to_ascii_lowercase().chars().collect();
    // The pattern is read once, so that going back to a `*` costs no new search
    // for the end of a bracket expression.
    let last_close = pattern.iter().rposition(|c| *c == ']');
    let mut items = Vec::with_capacity(pattern.len());
    let mut at = 0;
    while let Some(&c) = pattern.get(at) {
        count_pattern_steps(1);
        let mut next = at + 1;
        items.push(match c {
            '*' => PatternItem::Star,
            '?' => PatternItem::Any,
            // With no `]` further on there is no end to look for.
            '[' => match last_close
                .filter(|close| *close > next)
                .and_then(|_| bracket_end(&pattern, at))
            {
                Some(end) => {
                    next = end + 1;
                    PatternItem::Any
                }
                None => PatternItem::Char('['),
            },
            c => PatternItem::Char(c),
        });
        at = next;
    }
    let (mut p, mut n) = (0, 0);
    // Where the last `*` stands, and how far into the name it has reached.
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        count_pattern_steps(1);
        let matched = match items.get(p) {
            Some(PatternItem::Star) => {
                star = Some((p, n));
                p += 1;
                continue;
            }
            Some(PatternItem::Any) => true,
            Some(PatternItem::Char(c)) => *c == name[n],
            None => false,
        };
        if matched {
            p += 1;
            n += 1;
        } else if let Some((at, reached)) = star {
            star = Some((at, reached + 1));
            p = at + 1;
            n = reached + 1;
        } else {
            return false;
        }
    }
    items[p..]
        .iter()
        .all(|item| matches!(item, PatternItem::Star))
}

/// One step of a shell pattern: `*`, one character of any kind, or this one.
enum PatternItem {
    Star,
    Any,
    Char(char),
}

/// The index of the `]` closing the bracket expression that opens at `open`. A
/// `]` first in it, or ending a `[:class:]` inside it, does not close it.
fn bracket_end(pattern: &[char], open: usize) -> Option<usize> {
    let mut at = open + 1;
    if matches!(pattern.get(at), Some('!' | '^')) {
        at += 1;
    }
    if pattern.get(at) == Some(&']') {
        at += 1;
    }
    while let Some(c) = pattern.get(at) {
        count_pattern_steps(1);
        match (c, pattern.get(at + 1)) {
            (']', _) => return Some(at),
            ('[', Some(&mark @ (':' | '.' | '='))) => {
                // Class names are short. Not looking further keeps this linear.
                let inner = pattern.get(at + 2..)?;
                let inner = &inner[..inner.len().min(MAX_CLASS_NAME)];
                count_pattern_steps(inner.len());
                match inner.windows(2).position(|pair| pair == [mark, ']']) {
                    Some(found) => at += found + 4,
                    None => at += 1,
                }
            }
            _ => at += 1,
        }
    }
    None
}

fn protected_target_by(repo_path: &str, file_path: &str, judge: Judge) -> Option<&'static str> {
    let trimmed = file_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.contains('{') {
        return protected_word_by(repo_path, trimmed, judge);
    }
    // The word as written (a file may be named with braces), then what the shell makes of it.
    if let Some(hit) = protected_word_by(repo_path, trimmed, judge) {
        return Some(hit);
    }
    let Some(words) = brace_expand_word(trimmed) else {
        return Some(PROTECTED_KIND_UNCHECKABLE_BRACES);
    };
    words
        .iter()
        .find_map(|word| protected_word_by(repo_path, word, judge))
}

/// [`protected_target_by`] for one word whose braces, if any, are literal.
fn protected_word_by(repo_path: &str, trimmed: &str, judge: Judge) -> Option<&'static str> {
    let normalized_raw = trimmed.replace('\\', "/");
    // Which shell reads the word is not known, and as it is written it can name
    // a folder too. Every place it may mean is judged.
    cfg!(windows)
        .then(|| {
            drive_readings(&normalized_raw)
                .find_map(|meant| protected_path_by(repo_path, &meant, judge))
        })
        .flatten()
        .or_else(|| protected_path_by(repo_path, &normalized_raw, judge))
}

/// [`protected_word_by`] for a path with forward slashes only.
fn protected_path_by(repo_path: &str, written: &str, judge: Judge) -> Option<&'static str> {
    let repo = Path::new(repo_path);
    // On Windows a path can start at the root of the repository's drive without
    // naming the drive. It is no path below the repository.
    let rooted = Path::new(written);
    let on_drive = (rooted.has_root() && !rooted.is_absolute()).then(|| repo.join(rooted));
    let raw_path = on_drive.as_deref().unwrap_or(rooted);

    let joined = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        repo.join(raw_path)
    };

    // 1. Lexical check relative to repo_path when inside repo_path (or already relative).
    if !raw_path.is_absolute() {
        let mut stack: Vec<String> = Vec::new();
        let mut escaped = false;
        for comp in raw_path.components() {
            match comp {
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    if stack.pop().is_none() {
                        escaped = true;
                        break;
                    }
                }
                std::path::Component::Normal(s) => {
                    stack.push(s.to_string_lossy().into_owned());
                }
                std::path::Component::RootDir | std::path::Component::Prefix(_) => {}
            }
        }
        if !escaped {
            if let Some(hit) = judge(&stack, true) {
                return Some(hit);
            }
        }
    } else if let Ok(rel) = raw_path.strip_prefix(repo) {
        let rel_parts = normalize_slash_components(rel);
        if let Some(hit) = judge(&rel_parts, true) {
            return Some(hit);
        }
    } else {
        let abs_parts = normalize_slash_components(raw_path);
        if let Some(hit) = judge(&abs_parts, false) {
            return Some(hit);
        }
    }

    // 2. Symlink-resolved check against canonicalized repo_path when available on disk.
    let resolved_target = resolve_existing_prefix_and_tail(&joined);
    if let Ok(canon_repo) = repo.canonicalize() {
        if let Ok(rel) = resolved_target.strip_prefix(&canon_repo) {
            let rel_parts = normalize_slash_components(rel);
            if let Some(hit) = judge(&rel_parts, true) {
                return Some(hit);
            }
        }
    }
    let resolved_parts = normalize_slash_components(&resolved_target);
    judge(&resolved_parts, false)
}

fn protected_agent_write_verdict(target: &str, kind: &str) -> PolicyVerdict {
    let who = match kind {
        WAYLODE_SETTINGS => {
            ". A person changes them, in Settings > Agents or by editing the file themselves"
        }
        MANVI_SETTINGS => {
            ". A person changes them, in Waylode's Manvi pane or with `manvi use` in their own terminal"
        }
        _ => "",
    };
    let instead = match kind {
        PROTECTED_KIND_UNCHECKABLE_BRACES => Some("Write the names out"),
        PROTECTED_KIND_TOO_MANY_ARRIVALS => Some("Split the command, or use a shorter path"),
        _ => None,
    };
    let (reason, detail) = match instead {
        Some(instead) => (
            format!("Refusing agent write that has {kind}. {instead}: `{target}`"),
            "Waylode refuses an automated write that it cannot check in full.".to_string(),
        ),
        None => (
            format!(
                "Refusing agent write to protected configuration/hook surface ({kind}): \
                 `{target}`{who}"
            ),
            format!(
                "GitPulse blocks automated writes to `{kind}` to prevent hook or MCP/settings \
                 escalation."
            ),
        ),
    };
    PolicyVerdict {
        status: PolicyStatus::Blocked,
        checked: true,
        target: target.to_string(),
        rule: SECURITY_PROTECTED_PATH.to_string(),
        severity: "hard".to_string(),
        reason,
        demoted: String::new(),
        grant_id: String::new(),
        granted_by: String::new(),
        widened: String::new(),
        degraded: Vec::new(),
        task_id: String::new(),
        detail,
        detail_code: "protected_path".to_string(),
        ticket_id: String::new(),
        key_id: String::new(),
    }
}

/// The arguments of `sed` that name files: not an option, and not the script,
/// whether that stands first or behind `-e` or `-f`.
fn sed_file_args<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut files = Vec::new();
    let mut script_given = false;
    let mut at = 0usize;
    while let Some(&arg) = args.get(at) {
        at += 1;
        if let Some(long) = arg.strip_prefix("--") {
            if long == "expression" || long == "file" {
                script_given = true;
                at += 1;
            } else if long.starts_with("expression=") || long.starts_with("file=") {
                script_given = true;
            }
        } else if arg.starts_with("-i") {
            // BSD sed takes the backup suffix as a word of its own, often empty.
            let suffix = |next: &&str| {
                next.is_empty() || (next.starts_with('.') && !next.contains(['/', '*', '?', '[']))
            };
            if arg == "-i" && args.get(at).is_some_and(suffix) {
                at += 1;
            }
        } else if let Some(flags) = arg.strip_prefix('-').filter(|flags| !flags.is_empty()) {
            if let Some(found) = flags.find(['e', 'f']) {
                script_given = true;
                // `-e SCRIPT`, not `-eSCRIPT`.
                if found + 1 == flags.len() {
                    at += 1;
                }
            }
        } else if !arg.is_empty() {
            files.push(arg);
        }
    }
    if !script_given && !files.is_empty() {
        files.remove(0);
    }
    files
}

/// The first file `clause` writes or takes away that is one of `files`.
fn clause_protected_write_target(
    repo_path: &str,
    clause: &str,
    depth: usize,
    arrivals: &mut usize,
    files: &Protected,
) -> Option<Found> {
    let tokens = scan_shell_tokens(clause.trim_start_matches(['(', ' ', '\t']));

    // 1. Output redirections (`>`, `>>`, `>|`, `&>`, `&>>`, `>&`, `1>`, `2>`, ...). What
    // `2>&1` names is no protected path.
    let mut idx = 0usize;
    while idx < tokens.len() {
        let tok = &tokens[idx];
        if tok.is_redirect && tok.text.contains('>') {
            if let Some(next) = tokens.get(idx + 1) {
                let found = files.find_in_command(repo_path, next.word());
                if found.is_some() {
                    return found;
                }
            }
        }
        idx = past(&tokens, idx);
    }

    // Changing the model Manvi uses writes its user config without naming it.
    if changes_manvi_model(&tokens) {
        return Some(Found::File(clause.trim().to_string(), MANVI_SETTINGS));
    }

    // 2. File-mutating commands in command position (past assignments & COMMAND_WRAPPERS).
    let mut at = command_position(&tokens);
    while at < tokens.len() && is_command_wrapper(&tokens[at]) {
        at += 1;
        while at < tokens.len() && (tokens[at].is_redirect || tokens[at].text.starts_with('-')) {
            at = past(&tokens, at);
        }
    }
    if at < tokens.len() {
        let cmd_name = tokens[at]
            .text
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let args = words_of(&tokens[at + 1..]);
        let find = |word: &str| files.find_in_command(repo_path, word);
        let candidate = match cmd_name.as_str() {
            "tee" | "touch" | "truncate" | "rm" | "rmdir" => args
                .iter()
                .filter(|a| !a.starts_with('-'))
                .find_map(|a| find(a)),
            "chmod" | "chown" => args
                .iter()
                .filter(|a| !a.starts_with('-'))
                .skip(1)
                .find_map(|a| find(a)),
            "cp" | "mv" | "ln" | "install" => {
                // Destination can be last positional arg or `-t <dir>`, `-t<dir>`, a bundle
                // such as `-rt<dir>`, or `--target-directory=<dir>`.
                let mut target_dir: Option<&str> = None;
                let mut pos_args = Vec::new();
                let mut k = 0usize;
                while k < args.len() {
                    if args[k] == "-t" || args[k] == "--target-directory" {
                        target_dir = args.get(k + 1).copied();
                        k += 2;
                        continue;
                    }
                    if let Some(dir) = args[k].strip_prefix("--target-directory=") {
                        target_dir = Some(dir);
                        k += 1;
                        continue;
                    }
                    match attached_target_dir(args[k]) {
                        Some(Some(dir)) => {
                            target_dir = Some(dir);
                            k += 1;
                            continue;
                        }
                        Some(None) => {
                            target_dir = args.get(k + 1).copied();
                            k += 2;
                            continue;
                        }
                        None => {}
                    }
                    if !args[k].starts_with('-') {
                        pos_args.push(args[k]);
                    }
                    k += 1;
                }
                // Into a folder, each source arrives under its own name.
                let mut arrives_protected = |dir: &str, sources: &[&str]| {
                    if sources.is_empty() {
                        return None;
                    }
                    *arrivals = arrivals.saturating_add(sources.len());
                    if *arrivals > MAX_ARRIVALS || dir.len() > MAX_FOLDER_BYTES {
                        return Some(Found::Unchecked(PROTECTED_KIND_TOO_MANY_ARRIVALS));
                    }
                    sources
                        .iter()
                        .filter_map(|src| {
                            let src = src.replace('\\', "/");
                            let name = Path::new(&src).file_name()?;
                            Some(Path::new(dir).join(name).to_string_lossy().into_owned())
                        })
                        .find_map(|dest| find(&dest))
                };
                let (written, sources) = match (target_dir, pos_args.split_last()) {
                    (Some(dir), _) => (arrives_protected(dir, &pos_args), &pos_args[..]),
                    (None, Some((dest, sources))) => (
                        find(dest).or_else(|| arrives_protected(dest, sources)),
                        sources,
                    ),
                    (None, None) => (None, &[][..]),
                };
                // A move takes its sources away, as `rm` does.
                written.or_else(|| {
                    (cmd_name == "mv")
                        .then(|| sources.iter().find_map(|src| find(src)))
                        .flatten()
                })
            }
            "dd" => args
                .iter()
                .filter_map(|a| a.strip_prefix("of="))
                .find_map(find),
            "sed"
                if args.iter().any(|a| {
                    *a == "-i"
                        || a.starts_with("-i")
                        || *a == "--in-place"
                        || a.starts_with("--in-place=")
                }) =>
            {
                // Every word as written, and the files as patterns too: the
                // script is full of characters that are not one.
                args.iter()
                    .filter(|a| !a.starts_with('-'))
                    .find_map(|a| files.find_written(repo_path, a))
                    .or_else(|| sed_file_args(&args).into_iter().find_map(find))
            }
            _ => None,
        };
        if candidate.is_some() {
            return candidate;
        }
    }

    // 3. Recurse into evaluated scripts (`bash -c '...'`, `sh -c "..."`, `eval "..."`).
    if depth < MAX_SCRIPT_DEPTH {
        if let Some((eval_at, kind)) = locate_evaluator(&tokens) {
            if let Some(script) = script_of(&tokens, eval_at, kind) {
                for inner in split_shell_clauses(&script) {
                    let hit =
                        clause_protected_write_target(repo_path, inner, depth + 1, arrivals, files);
                    if hit.is_some() {
                        return hit;
                    }
                }
            }
        }
    }
    None
}

/// The first file `command` writes or takes away that is one of `files`.
fn command_write_target(repo_path: &str, command: &str, files: &Protected) -> Option<Found> {
    let mut arrivals = 0usize;
    split_shell_clauses(command).into_iter().find_map(|clause| {
        clause_protected_write_target(repo_path, clause, 0, &mut arrivals, files)
    })
}

fn command_protected_write_target(repo_path: &str, command: &str) -> Option<Found> {
    command_write_target(repo_path, command, &EVERY_PROTECTED)
}

pub(crate) fn check_file_in_scope(repo_path: &str, file_path: &str, op: &str) -> FileScopeCheck {
    if op != "read" {
        if let Some(kind) = is_protected_agent_write_path(repo_path, file_path) {
            return FileScopeCheck::Judged(Box::new(ScopedVerdict {
                bound: false,
                unscoped: None,
                verdict: protected_agent_write_verdict(file_path, kind),
            }));
        }
    }
    match hook_scope(repo_path) {
        HookScope::Declared(scope) => FileScopeCheck::Judged(Box::new(ScopedVerdict {
            bound: true,
            unscoped: None,
            verdict: check_file(repo_path, file_path, op, Some(&scope)),
        })),
        HookScope::Unbound => FileScopeCheck::Unbound { unscoped: None },
        HookScope::Untrusted => FileScopeCheck::Unbound {
            unscoped: Some(UNSCOPED_UNTRUSTED),
        },
        HookScope::Unresolved(failure) => FileScopeCheck::Judged(Box::new(ScopedVerdict {
            bound: true,
            unscoped: None,
            verdict: failure.verdict(file_path),
        })),
    }
}

/// The rule a task-bound session's write into another checkout is refused under.
pub(crate) const SCOPE_OTHER_CHECKOUT: &str = "scope.other_checkout";

/// Judges one write by a session rooted at `session_root` into a file that
/// belongs to a different checkout, `owner_root`, where `owner_target` is the
/// file's path inside it.
///
/// A task scope is a list of paths inside the checkout the task is bound to, so
/// it never authorises a file in another checkout, and the same repo-relative
/// spelling in the plan must not be read as if it did. With `same_family` (the
/// two checkouts share one repository: the main checkout and its linked
/// worktrees) a session bound to a declared scope is therefore refused outright,
/// and one whose binding could not be resolved is refused as
/// [`TASK_SCOPE_UNAVAILABLE`] (it fails closed, as the in-checkout path does).
/// Otherwise, and for a file in an unrelated repository, the write is judged
/// against the owning checkout's own binding by [`check_file_in_scope`]; a
/// session binding says nothing about another repository's files.
pub(crate) fn check_file_in_other_checkout(
    session_root: &str,
    owner_root: &str,
    owner_target: &str,
    same_family: bool,
    nested_in_session: Option<&str>,
    op: &str,
) -> FileScopeCheck {
    if op != "read" {
        if let Some(kind) = is_protected_agent_write_path(owner_root, owner_target) {
            return FileScopeCheck::Judged(Box::new(ScopedVerdict {
                bound: false,
                unscoped: None,
                verdict: protected_agent_write_verdict(owner_target, kind),
            }));
        }
    }
    // A repository nested under the session's checkout (a submodule or an
    // independent clone) used to be judged by the session's own plan at its
    // path there. It still is, first, so owning it separately can only add a
    // refusal; the owner's own binding is then asked as well.
    if let (false, Some(nested)) = (same_family, nested_in_session) {
        if let FileScopeCheck::Judged(judged) = check_file_in_scope(session_root, nested, op) {
            if judged.verdict.blocks() || judged.verdict.gate_failed() {
                return FileScopeCheck::Judged(judged);
            }
        }
    }
    if same_family {
        match hook_scope(session_root) {
            HookScope::Declared(scope) => {
                let verdict = PolicyVerdict {
                    status: PolicyStatus::Blocked,
                    checked: false,
                    target: owner_target.to_string(),
                    rule: SCOPE_OTHER_CHECKOUT.to_string(),
                    severity: "hard".to_string(),
                    reason: format!(
                        "Task {} authorizes changes inside {session_root} only; {owner_target} \
                         belongs to the checkout at {owner_root}, which is outside its scope",
                        scope.task_id
                    ),
                    demoted: String::new(),
                    grant_id: String::new(),
                    granted_by: String::new(),
                    widened: String::new(),
                    degraded: Vec::new(),
                    task_id: scope.task_id,
                    detail: "GitPulse refused before asking the harness: the write targets \
                             another checkout of this repository."
                        .to_string(),
                    detail_code: "other_checkout".to_string(),
                    ticket_id: String::new(),
                    key_id: String::new(),
                };
                return FileScopeCheck::Judged(Box::new(ScopedVerdict {
                    bound: true,
                    unscoped: None,
                    verdict,
                }));
            }
            HookScope::Unresolved(failure) => {
                return FileScopeCheck::Judged(Box::new(ScopedVerdict {
                    bound: true,
                    unscoped: None,
                    verdict: failure.verdict(owner_target),
                }));
            }
            HookScope::Unbound | HookScope::Untrusted => {}
        }
    }
    check_file_in_scope(owner_root, owner_target, op)
}

/// What [`check_file_in_scope`] established.
#[derive(Debug, Clone)]
pub(crate) enum FileScopeCheck {
    /// No task scope applies, so the harness was not asked. `unscoped` says
    /// why when that is not simply "no task is bound here".
    Unbound { unscoped: Option<&'static str> },
    /// The write was measured against a declared scope, or refused because the
    /// declared scope could not be read.
    Judged(Box<ScopedVerdict>),
}

/// Why the hook judged a checkout without a scope it could not rule out.
pub(crate) const UNSCOPED_UNTRUSTED: &str = "unscoped: repository not trusted";

/// The scope the agent hook measures against, resolved by [`hook_scope`] and
/// sorted by how each outcome degrades on the hook's side of the gate.
enum HookScope {
    Declared(HostScope),
    /// No binding, or no checkout left on disk to hold one.
    Unbound,
    /// GitPulse is not trusted here, so no binding could be looked up.
    Untrusted,
    /// A binding exists, or could not be ruled out, and its scope could not be
    /// produced.
    Unresolved(ScopeFailure),
}

fn hook_scope(repo_path: &str) -> HookScope {
    let binding =
        settled(|| crate::ledger::bindings::resolve_binding_readonly(repo_path, repo_path));
    match scope_from_binding(binding) {
        Ok(Some(scope)) => HookScope::Declared(scope),
        Ok(None) => HookScope::Unbound,
        Err(failure) => match failure.kind {
            ScopeFailureKind::Untrusted => HookScope::Untrusted,
            ScopeFailureKind::Missing => HookScope::Unbound,
            ScopeFailureKind::Broken => HookScope::Unresolved(failure),
        },
    }
}

/// A verdict and whether it was measured against a declared task scope.
#[derive(Debug, Clone)]
pub(crate) struct ScopedVerdict {
    pub verdict: PolicyVerdict,
    /// True when the checkout is bound to a task, or a binding could not be
    /// ruled out. Never inferred from `verdict.task_id`.
    pub bound: bool,
    /// Set when the verdict was reached without a scope that might exist —
    /// [`UNSCOPED_UNTRUSTED`] — so the answer can say so rather than read as
    /// an unbound checkout's.
    pub unscoped: Option<&'static str>,
}

/// Evaluates one file write, on the same terms as [`guard_command`].
pub(crate) fn guard_file(
    repo_path: &str,
    file_path: &str,
    op: &str,
) -> Result<PolicyVerdict, String> {
    let action = format!("file.{}", if op.is_empty() { "write" } else { op });
    let address = settled(|| crate::ledger::bindings::repository_address(repo_path));
    let scope = match scope_at(&address) {
        Ok(scope) => scope,
        Err(failure) if failure.kind == ScopeFailureKind::Missing => {
            return Err(failure.missing_checkout(file_path));
        }
        Err(failure) => {
            let verdict = failure.verdict(file_path);
            record_gate(
                repo_path,
                address.as_ref().ok(),
                &action,
                file_path,
                None,
                &verdict,
                None,
            );
            return gated(verdict);
        }
    };
    let verdict = check_file(repo_path, file_path, op, scope.as_ref());
    record_gate(
        repo_path,
        address.as_ref().ok(),
        &action,
        file_path,
        None,
        &verdict,
        None,
    );
    gated(verdict)
}

/// How many file checks [`guard_files`] keeps in flight at once. The sidecar
/// correlates replies by id, so overlapping calls proceed side by side; the cap
/// keeps one rename from queueing thousands of requests behind each other.
#[cfg(test)]
const GUARD_FILES_CONCURRENCY: usize = 8;

/// Evaluates `op` on each of `files`, one verdict per file, in order — exactly
/// what calling [`guard_file`] on each in turn answers, in less time.
///
/// The scope is resolved once instead of once per file, and the checks go to
/// the sidecar [`GUARD_FILES_CONCURRENCY`] at a time. The verdicts are then
/// recorded and gated in order: the first file whose verdict refuses (or that
/// could not be checked) ends the walk with the same `Err` `guard_file` would
/// have returned for it, and nothing after it is recorded. Workers stop taking
/// new files once one refuses, so a dead or refusing sidecar costs a handful of
/// timeouts, not one per file.
///
/// A scope that cannot be resolved blocks every file alike; that case hands
/// the list to [`guard_file`] unchanged so its classification is the one used.
#[cfg(all(test, unix))]
pub(crate) fn guard_files(
    repo_path: &str,
    files: &[&str],
    op: &str,
) -> Result<Vec<PolicyVerdict>, String> {
    guard_files_with(repo_path, files, op, GUARD_FILES_CONCURRENCY)
}

/// [`guard_files`] with `workers` checks in flight. Production always runs
/// [`GUARD_FILES_CONCURRENCY`]; the count is a parameter so a test drives the
/// same concurrent path, not a one-worker stand-in.
#[cfg(test)]
fn guard_files_with(
    repo_path: &str,
    files: &[&str],
    op: &str,
    workers: usize,
) -> Result<Vec<PolicyVerdict>, String> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let address = settled(|| crate::ledger::bindings::repository_address(repo_path));
    let scope = match scope_at(&address) {
        Ok(scope) => scope,
        Err(_) => return files.iter().map(|f| guard_file(repo_path, f, op)).collect(),
    };
    let action = format!("file.{}", if op.is_empty() { "write" } else { op });

    // The test build's one fake sidecar is guarded by a lock that only the
    // thread that took it may re-enter (see `sidecar::test_serial`). This
    // thread blocks until every worker is done, so it lends what it holds to
    // them; without a lend a worker would wait on its own spawner.
    #[cfg(test)]
    let lent = sidecar::test_serial_held_here();
    let judged = judge_in_order(
        files,
        workers,
        |file| {
            #[cfg(test)]
            let _lent = sidecar::lend_test_serial(lent);
            check_file(repo_path, file, op, scope.as_ref())
        },
        |verdict| verdict.blocks() || verdict.gate_failed(),
    );

    let mut verdicts = Vec::with_capacity(files.len());
    for (file, verdict) in files.iter().zip(judged) {
        let verdict =
            verdict.ok_or_else(|| format!("No policy verdict was produced for {file}"))?;
        record_gate(
            repo_path,
            address.as_ref().ok(),
            &action,
            file,
            None,
            &verdict,
            None,
        );
        verdicts.push(gated(verdict)?);
    }
    Ok(verdicts)
}

/// Runs `check` on every file with up to `workers` in flight, claiming files in
/// order, and stops claiming once a result satisfies `refuses`.
///
/// Slot `i` holds the result for `files[i]`, or `None` if it was never
/// claimed. Because files are claimed in order and every worker finishes
/// before this returns, every slot before the first refusing one is `Some`.
#[cfg(test)]
fn judge_in_order<V: Send>(
    files: &[&str],
    workers: usize,
    check: impl Fn(&str) -> V + Sync,
    refuses: impl Fn(&V) -> bool + Sync,
) -> Vec<Option<V>> {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;

    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let slots: Vec<Mutex<Option<V>>> = files.iter().map(|_| Mutex::new(None)).collect();
    let work = || loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let index = next.fetch_add(1, Ordering::AcqRel);
        let Some(file) = files.get(index) else {
            return;
        };
        let result = check(file);
        if refuses(&result) {
            stop.store(true, Ordering::Release);
        }
        *slots[index]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(result);
    };
    let workers = workers.clamp(1, files.len().max(1));
    if workers == 1 {
        work();
    } else {
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(work);
            }
        });
    }
    slots
        .into_iter()
        .map(|slot| {
            slot.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        })
        .collect()
}

/// Test-only door to [`judge_in_order`] and [`GUARD_FILES_CONCURRENCY`], so the
/// hub-rename benchmark drives the fan-out production uses for rewrites with
/// its own counting check instead of a copy of it. Never refuses early.
#[cfg(test)]
pub(crate) fn judge_files_for_bench<V: Send>(
    files: &[&str],
    workers: usize,
    check: impl Fn(&str) -> V + Sync,
) -> Vec<Option<V>> {
    judge_in_order(files, workers, check, |_| false)
}

/// The worker count [`guard_files`] runs in production.
#[cfg(test)]
pub(crate) const fn production_guard_workers() -> usize {
    GUARD_FILES_CONCURRENCY
}

/// Test-only door to [`guard_files_with`], so the live-sidecar benchmark runs
/// the production walk (scope once, judge, record, gate) at a chosen worker
/// count.
#[cfg(test)]
pub(crate) fn guard_files_with_workers_for_bench(
    repo_path: &str,
    files: &[&str],
    op: &str,
    workers: usize,
) -> Result<Vec<PolicyVerdict>, String> {
    guard_files_with(repo_path, files, op, workers)
}

/// Test-only: the sidecar round trip alone. Resolves the scope once, then
/// times every [`check_file`] call (no ledger record, no gating) on `workers`
/// threads, returning each file's duration and verdict in order, and the byte
/// size of the declared scope every request carries (0 when unbound). A check
/// that could not run is an `Err`, never a duration.
#[cfg(test)]
pub(crate) fn time_file_checks_for_bench(
    repo_path: &str,
    files: &[&str],
    op: &str,
    workers: usize,
) -> Result<(Vec<(std::time::Duration, PolicyVerdict)>, usize), String> {
    let address = settled(|| crate::ledger::bindings::repository_address(repo_path));
    let scope = scope_at(&address).map_err(|failure| failure.reason)?;
    let scope_bytes = scope.as_ref().map_or(0, |scope| {
        serde_json::to_vec(scope).map_or(0, |bytes| bytes.len())
    });
    let lent = sidecar::test_serial_held_here();
    let timed = judge_in_order(
        files,
        workers,
        |file| {
            let _lent = sidecar::lend_test_serial(lent);
            let started = std::time::Instant::now();
            let verdict = check_file(repo_path, file, op, scope.as_ref());
            (started.elapsed(), verdict)
        },
        |_| false,
    );
    let each = timed
        .into_iter()
        .zip(files)
        .map(|(slot, file)| match slot {
            Some((_, verdict)) if verdict.gate_failed() => {
                Err(format!("the sidecar could not judge {file}"))
            }
            Some(judged) => Ok(judged),
            None => Err(format!("{file} was never judged")),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((each, scope_bytes))
}

/// Test-only: a sidecar counted from outside. A `manvi` wrapper that appends
/// one line to `log` every time the sidecar process starts, then becomes the
/// real binary (`exec`, so the pid is the sidecar's). Returns the script path.
#[cfg(all(test, unix))]
pub(crate) fn counting_manvi_wrapper(
    dir: &std::path::Path,
    real: &str,
    log: &std::path::Path,
) -> String {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join("counting-manvi");
    let body = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$$\" >> '{}'\nexec '{}' \"$@\"\n",
        log.display(),
        real
    );
    std::fs::write(&script, body).expect("write the counting wrapper");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("make the counting wrapper executable");
    script.to_string_lossy().into_owned()
}

/// The task scope this checkout is working under, if it is bound to one.
///
/// Two lookups, both cheap and both allowed to come back empty:
///
/// 1. the ledger, for the binding recorded when the worktree was bound;
/// 2. DevCouncil's store, for that task's declared scope.
///
/// Returning `None` is the ordinary case — most checkouts are bound to no
/// task — and it reproduces exactly the behaviour that existed before scopes:
/// the ladder stops at `task.absent` and the host posture demotes it.
///
/// A binding that resolves to a task the store cannot produce is a hard local
/// failure. Treating it as `None` would silently turn a scoped checkout into an
/// unbound one; inventing an empty scope would misreport the dependency outage
/// as a valid plan. The explicit error blocks before either ambiguity reaches
/// the sidecar.
///
/// That block is GitPulse's, not the harness's, and the verdict says so with
/// `checked: false`: the harness was never asked. It used to claim
/// `checked: true` and render as "Blocked by the MANVI harness", which blamed
/// MANVI for a lookup GitPulse could not complete — on a worktree that had
/// merely been deleted, among others.
#[derive(Debug)]
struct ScopeFailure {
    task_id: String,
    reason: String,
    kind: ScopeFailureKind,
}

/// Why a scope could not be resolved. The kinds degrade differently, so they are
/// told apart where the failure is first seen rather than re-parsed later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeFailureKind {
    /// GitPulse is not trusted in this repository, so the binding was never
    /// looked up — not because a binding is broken.
    Untrusted,
    /// The checkout is not on disk any more (removed or moved). There is no
    /// binding to enforce and no directory for the action to run in.
    Missing,
    /// A binding exists, or could not be ruled out, and its scope could not be
    /// produced. The case the fail-closed rule exists for.
    Broken,
}

/// The rule a scope failure is reported under.
pub(crate) const TASK_SCOPE_UNAVAILABLE: &str = "task.scope_unavailable";

impl ScopeFailure {
    fn verdict(self, target: &str) -> PolicyVerdict {
        PolicyVerdict {
            status: PolicyStatus::Blocked,
            checked: false,
            target: target.to_string(),
            rule: TASK_SCOPE_UNAVAILABLE.to_string(),
            severity: "hard".to_string(),
            reason: self.reason,
            demoted: String::new(),
            grant_id: String::new(),
            granted_by: String::new(),
            widened: String::new(),
            degraded: Vec::new(),
            task_id: self.task_id,
            detail: "GitPulse refused before asking the harness: the task scope this \
                     checkout is bound to could not be resolved."
                .to_string(),
            detail_code: "scope_unavailable".to_string(),
            ticket_id: String::new(),
            key_id: String::new(),
        }
    }

    /// The error for an action aimed at a checkout that no longer exists.
    ///
    /// Not a policy verdict and not recorded: nothing was judged, the action
    /// cannot run in a directory that is gone, and a ledger row would have to
    /// be written under that same missing path — which is how a deleted
    /// worktree used to add a `mkdir_failed` warning to every refused action.
    fn missing_checkout(self, target: &str) -> String {
        log::info!(target: "harness", "refused an action on a missing checkout: {}", self.reason);
        format!(
            "This checkout no longer exists on disk — it was removed or moved — so GitPulse \
             did not run this.\n  target: {target}\n  detail: {}",
            self.reason
        )
    }
}

/// Longest a gate decision may already have spent on its first binding lookup
/// and still look again, counted from the start of that lookup.
const GATE_DEFERRAL_RETRY_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

/// A binding lookup, asked once more if the spawn gate deferred the Git read
/// behind it.
///
/// A deferral means GitPulse could not look, so the gate refuses on it rather
/// than judge an unread scope. Refusing on the first one turned a transient
/// load spike into hard blocks: 7 of 200 bus sends from eight concurrent
/// `gitpulse-mcp` processes were refused this way on Windows CI. One bounded
/// retry, shared with the MCP read tools; a second deferral still refuses.
/// Only the lookup is repeated, never the action it gates.
fn settled<T>(
    read: impl FnMut() -> Result<T, crate::ledger::LedgerError>,
) -> Result<T, crate::ledger::LedgerError> {
    crate::engine::process::deferral_retry::with_production_retry_window(
        GATE_DEFERRAL_RETRY_WINDOW,
        |retry| settle(read, retry),
    )
}

/// [`settled`] with the retry's clock, sleep and jitter supplied.
fn settle<T>(
    read: impl FnMut() -> Result<T, crate::ledger::LedgerError>,
    retry: &crate::engine::process::deferral_retry::DeferralRetry<'_>,
) -> Result<T, crate::ledger::LedgerError> {
    crate::engine::process::deferral_retry::retry_once_on_deferral(
        read,
        |result| {
            result
                .as_ref()
                .is_err_and(|error| error.code == crate::ledger::bindings::DEFERRED_WORKTREE)
        },
        retry,
    )
}

/// The scope at a family address the app's gate resolved for this action.
///
/// A failed resolution is classified exactly as a failed binding lookup, which
/// is what it was: the address is the first half of every binding lookup.
fn scope_at(
    address: &Result<crate::ledger::bindings::BindingAddress, crate::ledger::LedgerError>,
) -> Result<Option<HostScope>, ScopeFailure> {
    scope_from_binding(
        address
            .clone()
            .and_then(|address| crate::ledger::bindings::binding_at(&address)),
    )
}

/// Turns a binding lookup into the scope it declares.
///
/// The one owner of that step for both callers: the app's gate, which looks
/// the binding up at the address it resolved ([`scope_at`]), and the agent
/// hook, which looks it up read-only ([`hook_scope`]).
fn scope_from_binding(
    binding: Result<Option<crate::ledger::bindings::ResolvedBinding>, crate::ledger::LedgerError>,
) -> Result<Option<HostScope>, ScopeFailure> {
    let binding = binding.map_err(|error| {
        let kind = match error.code {
            "untrusted_worktree" => ScopeFailureKind::Untrusted,
            crate::ledger::bindings::MISSING_WORKTREE => ScopeFailureKind::Missing,
            _ => ScopeFailureKind::Broken,
        };
        ScopeFailure {
            task_id: String::new(),
            kind,
            reason: format!("could not resolve this worktree's task binding: {error}"),
        }
    })?;
    let Some(binding) = binding else {
        return Ok(None);
    };
    let scope = crate::tasks::scope(&binding.anchor, &binding.task_id)
        .map_err(|error| ScopeFailure {
            task_id: binding.task_id.clone(),
            kind: ScopeFailureKind::Broken,
            reason: format!("could not read the bound task's scope: {error}"),
        })?
        .ok_or_else(|| ScopeFailure {
            task_id: binding.task_id.clone(),
            kind: ScopeFailureKind::Broken,
            reason: "the bound task's scope is no longer available".to_string(),
        })?;
    Ok(Some(HostScope {
        task_id: scope.id,
        // The union the gate measures against: what the planner authorised
        // plus what the executor argued into its own scope. They stay
        // distinguishable in the store, and the harness reports a write
        // authorised by the second half as `widened` rather than clean.
        planned_files: scope
            .planned_files
            .into_iter()
            .chain(scope.agent_appended_files)
            .collect(),
        forbidden_changes: scope.forbidden_changes,
        worktree: binding.worktree,
        allowed_commands: scope.allowed_commands,
    }))
}

/// Writes one gate decision to the ledger.
///
/// This is the seam every guarded mutation already passes through, which is
/// what makes the record complete without touching the thirty-six call sites
/// above it. `repoStore.runMutating()` on the frontend covers only about four
/// fifths of the writes — worktree operations, `cmd_write_file_content`,
/// `cmd_restack`, interactive rebase and the PTY all reach Git without it — so
/// hooking the frontend seam instead would have recorded a history that looked
/// complete and was not.
///
/// # What `outcome` means on these rows
///
/// A gate row records what became of the *request*, at the moment the gate
/// answered:
///
/// * `blocked` — the gate refused, or could not run when it should have.
///   GitPulse did not perform the action. This is a complete and final fact.
/// * `ok` — the gate permitted it, and the action was about to run.
///
/// An `ok` gate row is therefore **not** a claim that the operation succeeded;
/// it is a claim that it was authorised. Rows carrying `{"phase":"gate"}` in
/// `detail_json` say so explicitly, so a consumer counting successful commits
/// cannot mistake an authorisation for a result. Completion rows, which do
/// carry the operation's own outcome, are written by the callers that observe
/// it and are absent from this build — the distinction is recorded here rather
/// than left for a reader to infer.
///
/// `address` is the family address the caller resolved for this action, or
/// `None` when it could not be resolved; the row then goes to `repo_path`.
fn record_gate(
    repo_path: &str,
    address: Option<&crate::ledger::bindings::BindingAddress>,
    action: &str,
    target: &str,
    argv_json: Option<String>,
    verdict: &PolicyVerdict,
    mark: Option<&host_route::Mark<'_>>,
) {
    use crate::ledger::{ActorKind, Draft, Outcome};

    // Which route marked the command, and whether that is what allowed it:
    // `verdict_json` carries Manvi's own words for the same thing.
    let mut detail_obj = match mark {
        Some(mark) => serde_json::json!({
            "phase": "gate",
            "marked_by": mark.route(),
            "host_action": verdict.is_host_action(),
        }),
        None => serde_json::json!({ "phase": "gate" }),
    };
    if !verdict.ticket_id.is_empty() {
        detail_obj["ticket_id"] = serde_json::Value::String(verdict.ticket_id.clone());
    }
    if !verdict.key_id.is_empty() {
        detail_obj["key_id"] = serde_json::Value::String(verdict.key_id.clone());
    }
    let detail = detail_obj.to_string();

    // A refusal and a gate that could not run are both "this did not happen".
    // `gated` turns each into an `Err`, and the ledger must agree with it —
    // otherwise the history would show an authorised action the app refused.
    let blocked = verdict.blocks() || verdict.gate_failed();

    let ledger_repo = address
        .map(|address| address.anchor.clone())
        .unwrap_or_else(|| repo_path.to_string());
    let worktree_path = address
        .and_then(|address| (address.worktree != address.anchor).then(|| address.worktree.clone()));

    crate::ledger::record(Draft {
        repo_path: ledger_repo,
        worktree_path,
        // Taken from the verdict rather than looked up again: the ledger must
        // record the task the gate actually measured against, not the one a
        // second lookup would find now.
        task_id: Some(verdict.task_id.clone()).filter(|t| !t.is_empty()),
        action: action.to_string(),
        object: Some(target.to_string()),
        argv_json,
        // The human at the keyboard is the actor for everything that reaches
        // this seam today. Agent attribution arrives with transcript ingest;
        // until then, claiming `Agent` here would be a guess written to disk.
        actor_kind: Some(ActorKind::Human),
        outcome: Some(if blocked {
            Outcome::Blocked
        } else {
            Outcome::Ok
        }),
        verdict_json: serde_json::to_string(verdict).ok(),
        detail_json: Some(detail),
        ..Default::default()
    });
}

/// The single place a verdict becomes permission to act.
///
/// Two things refuse here, and the second is the one that is easy to miss. A
/// rule firing is obvious. A gate that *could not run* is not: an unchecked
/// verdict does not block, so before this seam refused it, a busy or wedged
/// sidecar let `git push --force` straight through while the UI recorded it as
/// merely "unguarded" — the check that could not run reporting exactly what a
/// check that ran and passed reports. See [`PolicyVerdict::gate_failed`] for
/// why a missing harness is the only unchecked verdict that may proceed.
fn gated(verdict: PolicyVerdict) -> Result<PolicyVerdict, String> {
    if verdict.blocks() {
        return Err(verdict.refusal());
    }
    if verdict.gate_failed() {
        return Err(verdict.gate_failure());
    }
    Ok(verdict)
}

#[cfg(test)]
mod ledger_seam_tests {
    use super::*;

    /// Every guarded mutation reaches the ledger, whatever the gate said.
    ///
    /// This drives the real seam rather than the ledger API, because the claim
    /// being tested is about coverage: that a mutation cannot reach Git without
    /// leaving a durable record. Testing `ledger::append` directly would prove
    /// the ledger works and nothing about whether it is wired to anything.
    ///
    /// It passes with or without a MANVI harness installed. With one, the row
    /// carries the harness's verdict; without one, it carries an `unchecked`
    /// verdict — and recording *that* is the point, since an action that ran
    /// with no gate is exactly what a history must not omit.
    #[test]
    fn a_guarded_command_leaves_a_durable_row() {
        // Serialized with every other sidecar-touching test: this reaches the
        // one process-global slot, so a fake installed elsewhere would answer
        // these requests instead of the real resolution path.
        let _serial = sidecar::test_serial();
        let dir = tempfile::tempdir().expect("tempdir");
        let repo_buf = dir
            .path()
            .canonicalize()
            .unwrap_or_else(|_| dir.path().to_path_buf());
        let repo = repo_buf.to_str().expect("utf8 path");

        let before = crate::ledger::latest_cursor(repo).expect("cursor");
        let _ = guard_command(repo, &["git", "commit", "-m", "hello"]);
        let after = crate::ledger::latest_cursor(repo).expect("cursor");
        assert!(after > before, "the guard seam recorded nothing");

        let events = crate::ledger::tail(repo, before, 10).expect("tail");
        assert_eq!(events.len(), 1, "exactly one row per guarded command");
        let row = &events[0];

        assert_eq!(row.action, "git.commit", "the verb comes from argv");
        assert_eq!(row.repo_path, repo);
        assert_eq!(
            row.argv_json.as_deref(),
            Some(r#"["git","commit","-m","hello"]"#),
            "the argv is recorded as sent"
        );
        assert!(
            row.verdict_json.is_some(),
            "a row with no verdict at all would read as an unjudged action"
        );
        assert_eq!(
            row.detail_json.as_deref(),
            Some(r#"{"phase":"gate"}"#),
            "a gate row must say so, or an `ok` on it reads as a completed commit"
        );
        // Whatever the harness said, the row's outcome must agree with whether
        // the action was allowed to proceed.
        assert!(
            matches!(row.outcome.as_str(), "ok" | "blocked"),
            "unexpected outcome {:?}",
            row.outcome
        );
    }

    /// The verdict-returning entry the worktree hook uses records exactly as
    /// the guard does, before it answers: a caller that degrades differently
    /// on a failed gate still cannot act on an unrecorded judgement.
    #[test]
    fn a_judged_command_leaves_a_durable_row_before_it_answers() {
        let _serial = sidecar::test_serial();
        let dir = tempfile::tempdir().expect("tempdir");
        let repo_buf = dir
            .path()
            .canonicalize()
            .unwrap_or_else(|_| dir.path().to_path_buf());
        let repo = repo_buf.to_str().expect("utf8 path");
        let argv = ["git", "worktree", "add", "-b", "worktree-x", "/tmp/x"];

        let before = crate::ledger::latest_cursor(repo).expect("cursor");
        let verdict = judge_command(repo, &argv).expect("a checkout to judge under");
        let events = crate::ledger::tail(repo, before, 10).expect("tail");
        assert_eq!(events.len(), 1, "exactly one row per judged command");
        let row = &events[0];
        assert_eq!(row.action, "git.worktree");
        assert_eq!(
            row.argv_json.as_deref(),
            Some(serde_json::to_string(&argv).unwrap().as_str())
        );
        // The row and the answer agree on whether the command may run.
        assert_eq!(row.outcome == "blocked", verdict.blocks(), "{row:?}");
        // And `guard_command` is still this plus `gated`.
        assert_eq!(guard_command(repo, &argv).is_ok(), gated(verdict).is_ok());
    }

    /// What a gate closure is handed changes nothing about the judgement: a
    /// typed command, in either shape and vouched for or not, gets the verdict
    /// and the row its plain line gets.
    #[test]
    fn a_typed_command_is_judged_and_recorded_exactly_as_its_plain_line() {
        let _serial = sidecar::test_serial();
        let dir = tempfile::tempdir().expect("tempdir");
        let repo_buf = dir
            .path()
            .canonicalize()
            .unwrap_or_else(|_| dir.path().to_path_buf());
        let repo = repo_buf.to_str().expect("utf8 path");
        let oid = "0123456789abcdef0123456789abcdef01234567";
        // What a judgement leaves behind, less the fields that differ between
        // any two rows (cursor, id, time).
        let judged = |judge: &dyn Fn() -> Result<PolicyVerdict, String>| {
            let before = crate::ledger::latest_cursor(repo).expect("cursor");
            let answer = judge().map(|verdict| serde_json::to_value(verdict).unwrap());
            let events = crate::ledger::tail(repo, before, 10).expect("tail");
            assert_eq!(events.len(), 1, "exactly one row per judgement");
            let row = &events[0];
            (
                answer,
                row.action.clone(),
                row.object.clone(),
                row.argv_json.clone(),
                row.outcome.clone(),
                row.verdict_json.clone(),
                row.detail_json.clone(),
            )
        };

        let commands = [
            HostCommand::git(["update-ref"])
                .reference("refs/heads/main")
                .oid(oid)
                .oid(oid),
            HostCommand::git(["worktree", "remove"])
                .word_if(true, "--force")
                .path("/tmp/a lane"),
            HostCommand::git(["commit-tree"])
                .oid(oid)
                .text_for("-m", "it's a $(message)"),
            HostCommand::git(["push"])
                .reference("origin")
                .reference("--force"),
        ];
        assert!(!commands[3].vouched(), "the unvouched case is covered too");
        for command in &commands {
            let words: Vec<&str> = command.iter().map(String::as_str).collect();
            let plain = judged(&|| guard_command(repo, &words));
            assert_eq!(judged(&|| guard_argv(repo, &command.line())), plain);
            assert_eq!(judged(&|| guard_argv(repo, &command.args())), plain);
            assert_eq!(
                judged(&|| guard_argv(repo, &GateArgv::plain_args(&words[1..]))),
                plain
            );
        }
    }

    /// A file write is recorded under its own operation, not a git verb.
    #[test]
    fn a_guarded_file_write_records_its_operation() {
        // Serialized with every other sidecar-touching test: this reaches the
        // one process-global slot, so a fake installed elsewhere would answer
        // these requests instead of the real resolution path.
        let _serial = sidecar::test_serial();
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().to_str().expect("utf8 path");

        let before = crate::ledger::latest_cursor(repo).expect("cursor");
        let _ = guard_file(repo, "src/lib.rs", "modify");
        let events = crate::ledger::tail(repo, before, 10).expect("tail");

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].action, "file.modify");
        assert_eq!(events[0].object.as_deref(), Some("src/lib.rs"));
    }

    /// An unspecified operation is recorded as `write`, matching the harness's
    /// own reading of an empty op — not dropped, and not guessed at.
    #[test]
    fn an_unspecified_file_operation_is_recorded_as_a_write() {
        // Serialized with every other sidecar-touching test: this reaches the
        // one process-global slot, so a fake installed elsewhere would answer
        // these requests instead of the real resolution path.
        let _serial = sidecar::test_serial();
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().to_str().expect("utf8 path");
        let before = crate::ledger::latest_cursor(repo).expect("cursor");
        let _ = guard_file(repo, "x.txt", "");
        let events = crate::ledger::tail(repo, before, 10).expect("tail");
        assert_eq!(events[0].action, "file.write");
    }

    #[test]
    fn a_non_git_command_is_not_filed_under_a_git_verb() {
        // Serialized with every other sidecar-touching test: this reaches the
        // one process-global slot, so a fake installed elsewhere would answer
        // these requests instead of the real resolution path.
        let _serial = sidecar::test_serial();
        // `command.run` rather than a fabricated `git.*`: a mutation this build
        // does not recognise must still be recorded, and must not claim to be
        // something it is not.
        assert_eq!(
            crate::ledger::action_for_argv(&["cargo", "test"]),
            "command.run"
        );
        assert_eq!(crate::ledger::action_for_argv(&["git"]), "command.run");
        assert_eq!(crate::ledger::action_for_argv(&[]), "command.run");
        assert_eq!(
            crate::ledger::action_for_argv(&["git", "commit"]),
            "git.commit"
        );
        // A subcommand carrying separators still yields a legal action name,
        // because the event schema constrains the shape.
        assert_eq!(
            crate::ledger::action_for_argv(&["git", "cherry-pick"]),
            "git.cherry_pick"
        );
    }

    #[test]
    fn approval_ticket_verdict_is_recorded_in_local_ledger() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().to_str().expect("utf8 path");
        let before = crate::ledger::latest_cursor(repo).expect("cursor");

        let cmd = "gh pr merge 42 --squash --match-head-commit 0123456789abcdef0123456789abcdef01234567 -R acme/gitpulse";
        let verdict = PolicyVerdict::from_decision(
            cmd,
            protocol::RawDecision {
                action: "allow".to_string(),
                rule: String::new(),
                severity: "none".to_string(),
                reason: "allowed by signed approval ticket tkt_audit123 (key deadbeef01234567)"
                    .to_string(),
                target: cmd.to_string(),
                task_id: String::new(),
                demoted: String::new(),
                grant_id: String::new(),
                granted_by: String::new(),
                widened: String::new(),
                degraded: Vec::new(),
                ticket_id: "tkt_audit123".to_string(),
                key_id: "deadbeef01234567".to_string(),
            },
        );

        record_gate(repo, None, "command.run", cmd, None, &verdict, None);

        let events = crate::ledger::tail(repo, before, 10).expect("tail");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].outcome, "ok");
        let detail: serde_json::Value =
            serde_json::from_str(events[0].detail_json.as_deref().expect("detail_json"))
                .expect("parse detail_json");
        assert_eq!(detail["ticket_id"], "tkt_audit123");
        assert_eq!(detail["key_id"], "deadbeef01234567");
        let verdict_json: serde_json::Value =
            serde_json::from_str(events[0].verdict_json.as_deref().expect("verdict_json"))
                .expect("parse verdict_json");
        assert_eq!(verdict_json["ticket_id"], "tkt_audit123");
        assert_eq!(verdict_json["key_id"], "deadbeef01234567");
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    use crate::test_support::git_in;

    fn git_repo() -> tempfile::TempDir {
        let main = tempfile::tempdir().expect("main checkout");
        git_in(main.path(), &["init", "-b", "main"]);
        std::fs::write(main.path().join("seed.txt"), "seed").expect("seed repository");
        git_in(main.path(), &["add", "seed.txt"]);
        git_in(main.path(), &["commit", "-m", "seed"]);
        main
    }

    fn linked_repo() -> (tempfile::TempDir, tempfile::TempDir, String) {
        let main = git_repo();
        let parent = tempfile::tempdir().expect("worktree parent");
        let worktree = parent.path().join("task-worktree");
        git_in(
            main.path(),
            &[
                "worktree",
                "add",
                "--detach",
                worktree.to_str().expect("utf8 worktree path"),
            ],
        );
        crate::test_support::trust_repo(&worktree);
        let worktree = worktree
            .canonicalize()
            .expect("canonical worktree")
            .to_string_lossy()
            .into_owned();
        (main, parent, worktree)
    }

    /// The scope the app's gate computes for `repo`: one family resolution,
    /// then the binding at that address.
    fn scope_for(repo: &str) -> Result<Option<HostScope>, ScopeFailure> {
        scope_at(&settled(|| {
            crate::ledger::bindings::repository_address(repo)
        }))
    }

    /// Worktree listings of `cwd` read while `f` ran, in-process or by git.
    #[cfg(unix)]
    fn family_resolutions<T>(cwd: &str, f: impl FnOnce() -> T) -> (T, usize) {
        let cwd = std::path::Path::new(cwd);
        use crate::engine::worktree::read_log;
        let listings = || read_log::reads_of(read_log::Kind::Listing, cwd);
        let before = listings();
        let value = f();
        (value, listings() - before)
    }

    /// One gated action resolves its worktree family once. The scope lookup
    /// and the ledger row each used to resolve it — a `git worktree list` and
    /// a consolidation pass apiece — so every guarded command or write paid
    /// two.
    #[cfg(unix)]
    #[test]
    fn a_gated_action_resolves_its_family_once() {
        use std::os::unix::fs::PermissionsExt;

        let (main, _parent, worktree) = linked_repo();
        let main_path_buf = main.path().canonicalize().expect("canonical repository");
        let main_path = main_path_buf.to_str().expect("utf8 repository");
        let script = main.path().join("allowing-manvi");
        std::fs::write(&script, FAKE_ALLOW).expect("write fake sidecar");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let serial = sidecar::test_serial();
        let _binary = sidecar::bind_test_binary(&serial, script.to_string_lossy());

        let before = crate::ledger::latest_cursor(main_path).expect("family cursor");
        let (written, resolutions) = family_resolutions(&worktree, || {
            guard_file(&worktree, "src/planned.rs", "modify")
        });
        written.expect("allowed write");
        assert_eq!(
            resolutions, 1,
            "a guarded write resolved its family {resolutions} times"
        );

        // The first action authenticated this family with Git and it is
        // remembered while the registry is unchanged, so the second asks Git
        // no more: "at most once", never twice.
        let (ran, resolutions) =
            family_resolutions(&worktree, || guard_command(&worktree, &["git", "status"]));
        ran.expect("allowed command");
        assert!(
            resolutions <= 1,
            "a guarded command resolved its family {resolutions} times"
        );

        // Still recorded once each, in the family ledger, under the checkout.
        let events = crate::ledger::tail(main_path, before, 10).expect("family tail");
        assert_eq!(events.len(), 2, "{events:?}");
        assert!(events
            .iter()
            .all(|event| event.worktree_path.as_deref() == Some(worktree.as_str())));
    }

    /// The hook's scope comes from the read-only binding lookup: a bound
    /// checkout still declares its scope, and no read-write ledger open — the
    /// chmod pass, WAL pragmas and schema DDL — happens to find it.
    #[test]
    fn the_hook_scope_is_read_without_opening_the_ledger_for_writing() {
        let dir = git_repo();
        let repo_path = dir.path().canonicalize().expect("canonical repository");
        let repo = repo_path.to_str().expect("utf8");
        let db = crate::tasks::store_path(repo);
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let store = dc_store::Store::open(&db).unwrap();
        crate::tasks::plant_task::plant(
            &store,
            "TASK-HOOK",
            "in_progress",
            r#"{"planned_files":[{"path":"src/planned.rs","allowed_change":"modify"}]}"#,
        );
        crate::ledger::bindings::bind(repo, repo, "TASK-HOOK").expect("bind");
        // A hook is a fresh process: nothing cached.
        crate::ledger::tests_support::reset_registry_for(repo);
        let opens = crate::ledger::tests_support::write_opens();

        let HookScope::Declared(scope) = hook_scope(repo) else {
            panic!("a bound checkout must declare its scope to the hook");
        };
        assert_eq!(scope.task_id, "TASK-HOOK");
        assert_eq!(scope.planned_files, ["src/planned.rs"]);
        assert_eq!(
            crate::ledger::tests_support::write_opens(),
            opens,
            "the hook opened the ledger read-write to read a binding"
        );
    }

    /// The hook sorts the read-only lookup's failures exactly as before:
    /// untrusted is judged unscoped (and says so), a missing checkout has no
    /// binding, and history it cannot rule out fails closed.
    #[test]
    fn the_hook_scope_sorts_each_failure_as_before() {
        let (main, _parent, worktree) = linked_repo();
        let main_path_buf = main.path().canonicalize().expect("canonical repository");
        let main_path = main_path_buf.to_str().expect("utf8 repository");

        // Legacy sibling history the anchor has not imported, holding a row
        // that could still set a binding: Broken. (A row that cannot — a
        // commit — no longer refuses; see `ledger::bindings::readonly_tests`.)
        crate::ledger::append(crate::ledger::Draft {
            repo_path: worktree.clone(),
            worktree_path: Some(worktree.clone()),
            object: Some(worktree.clone()),
            action: crate::ledger::bindings::UNBIND.to_string(),
            actor_kind: Some(crate::ledger::ActorKind::Human),
            outcome: Some(crate::ledger::Outcome::Ok),
            ..Default::default()
        })
        .expect("legacy sibling row");
        assert!(matches!(hook_scope(&worktree), HookScope::Unresolved(_)));

        // Consolidated by GitPulse: unbound again.
        crate::ledger::bindings::repository_address(main_path).expect("consolidate");
        assert!(matches!(hook_scope(&worktree), HookScope::Unbound));

        // Untrusted.
        crate::repository_trust::revoke(main_path).expect("revoke");
        assert!(matches!(hook_scope(&worktree), HookScope::Untrusted));
        crate::test_support::trust_repo(main.path());

        // Missing. The legacy row above opened the worktree's own ledger, and
        // this process keeps that connection. Unix deletes a directory under an
        // open file and drops the connection later; Windows refuses the delete
        // while the handle is open (os error 32), so it is released first.
        crate::ledger::tests_support::reset_registry_for(&worktree);
        crate::test_support::remove_dir_all_retrying(Path::new(&worktree))
            .expect("delete worktree");
        assert!(matches!(hook_scope(&worktree), HookScope::Unbound));
    }

    /// A `manvi serve` stand-in that answers the handshake, records every
    /// later request, and refuses with a scope verdict.
    #[cfg(unix)]
    const FAKE_RECORDER: &str = r#"#!/bin/sh
reply() {
  id=$(printf '%s' "$1" | sed -n 's/^{"id":"\([0-9]*\)".*/\1/p')
  printf '{"id":"%s","ok":true,"result":%s}\n' "$id" "$2"
}
IFS= read -r line || exit 1
reply "$line" '{"protocol":1,"ops":["hello","policy.check.command","policy.check.file"],"posture":"host"}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> "@REQUESTS@"
  reply "$line" '{"action":"deny","rule":"scope.unplanned","severity":"soft","reason":"outside the plan","target":"docs/elsewhere.md","task_id":"TASK-7","demoted":"","degraded":["repo_map.unavailable"]}'
done
"#;

    #[cfg(unix)]
    const FAKE_ALLOW: &str = r#"#!/bin/sh
reply() {
  id=$(printf '%s' "$1" | sed -n 's/^{"id":"\([0-9]*\)".*/\1/p')
  printf '{"id":"%s","ok":true,"result":%s}\n' "$id" "$2"
}
IFS= read -r line || exit 1
reply "$line" '{"protocol":1,"ops":["hello","policy.check.command","policy.check.file"],"posture":"host"}'
while IFS= read -r line; do
  reply "$line" '{"action":"allow","rule":"","severity":"","reason":"","target":"","task_id":"","demoted":"","degraded":[]}'
done
"#;

    /// GitPulse sends the declared scope on the wire, and keeps the task the
    /// harness answers with.
    ///
    /// Hermetic on purpose: it drives a recording fake sidecar rather than
    /// whatever `manvi` happens to be installed. An earlier version of this
    /// test used the real binary and passed against a build with no scope
    /// support at all — the verdict came back `task.absent`, which is not
    /// `Allowed`, so a weak assertion called it a success. The bar here is that
    /// the scope is provably on the wire.
    #[cfg(unix)]
    #[test]
    fn a_bound_worktree_sends_its_scope_and_keeps_the_task() {
        use std::os::unix::fs::PermissionsExt;

        let dir = git_repo();
        let repo_path = dir.path().canonicalize().expect("canonical repository");
        let repo = repo_path.to_str().expect("utf8");

        let db = crate::tasks::store_path(repo);
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let store = dc_store::Store::open(&db).unwrap();
        crate::tasks::plant_task::plant(
            &store,
            "TASK-7",
            "in_progress",
            r#"{"planned_files":[{"path":"src/planned.rs","allowed_change":"modify"}]}"#,
        );

        // Unbound, there is nothing to declare — the behaviour every existing
        // checkout keeps.
        assert!(
            scope_for(repo).expect("binding lookup").is_none(),
            "an unbound checkout declares nothing"
        );

        crate::ledger::bindings::bind(repo, repo, "TASK-7").expect("bind");
        let scope = scope_for(repo)
            .expect("binding lookup")
            .expect("a bound checkout declares its scope");
        assert_eq!(scope.task_id, "TASK-7");
        assert_eq!(scope.planned_files, vec!["src/planned.rs"]);
        assert_eq!(scope.worktree, repo);

        // A sidecar that records every request and refuses, so both halves of
        // the round trip are observable.
        let requests = dir.path().join("requests.ndjson");
        let script = dir.path().join("recording-manvi");
        let body = FAKE_RECORDER.replace("@REQUESTS@", &requests.display().to_string());
        std::fs::write(&script, body).expect("write fake sidecar");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let serial = sidecar::test_serial();
        let _binary = sidecar::bind_test_binary(&serial, script.to_string_lossy());

        // The hook learns the binding from here, never from the verdict's
        // task id, which may be the harness's `host-scope` placeholder.
        assert!(
            check_command_in_scope(Lane::Shared, repo, "ls").bound,
            "a bound checkout must report that it is bound"
        );
        std::fs::remove_file(&requests).ok();

        let before = crate::ledger::latest_cursor(repo).expect("cursor");
        let refused = guard_file(repo, "docs/elsewhere.md", "modify");
        assert!(
            refused.is_err(),
            "a denied write must not become permission to act"
        );

        // What went onto the wire.
        let sent = std::fs::read_to_string(&requests).unwrap_or_default();
        assert!(!sent.is_empty(), "no policy request reached the sidecar");
        let request: serde_json::Value =
            serde_json::from_str(sent.lines().next().unwrap()).expect("the request is JSON");
        let params = &request["params"];
        assert_eq!(
            params["scope"]["task_id"], "TASK-7",
            "the declared scope did not reach the harness: {params}"
        );
        assert_eq!(params["scope"]["planned_files"][0], "src/planned.rs");
        assert_eq!(params["scope"]["worktree"], repo);

        // And what came back was kept rather than dropped.
        let events = crate::ledger::tail(repo, before, 10).expect("tail");
        let row = events.last().expect("a row");
        assert_eq!(
            row.task_id.as_deref(),
            Some("TASK-7"),
            "the ledger row must name the task the gate measured against"
        );
        assert_eq!(row.outcome, "blocked", "a refused write is blocked, not ok");
        let verdict: PolicyVerdict =
            serde_json::from_str(row.verdict_json.as_deref().unwrap()).expect("verdict");
        assert_eq!(
            verdict.task_id, "TASK-7",
            "this end used to drop the task id"
        );
        assert_eq!(verdict.rule, "scope.unplanned");
        assert_eq!(verdict.status, PolicyStatus::Blocked);
    }

    /// A sidecar that answers the way `manvi serve` does at posture=host for a
    /// task listing `cargo test*`: a listed line is a clean allow, an unlisted
    /// one is refused when `enforce_allowlist` is sent and demoted when it is
    /// not. Every request it judged is logged.
    #[cfg(unix)]
    const FAKE_TASK_ALLOWLIST: &str = r#"#!/bin/sh
reply() {
  id=$(printf '%s' "$1" | sed -n 's/^{"id":"\([0-9]*\)".*/\1/p')
  printf '{"id":"%s","ok":true,"result":%s}\n' "$id" "$2"
}
IFS= read -r line || exit 1
reply "$line" '{"protocol":1,"ops":["hello","policy.check.command","policy.check.file"],"posture":"host"}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> "@REQUESTS@"
  case "$line" in
    *'"command":"cargo test'*) reply "$line" '{"action":"allow","rule":"","severity":"","reason":"","target":"","task_id":"TASK-LIST","demoted":"","degraded":[]}' ;;
    *'"enforce_allowlist":true'*) reply "$line" '{"action":"deny","rule":"command.not_allowed","severity":"soft","reason":"not listed","target":"x","task_id":"TASK-LIST","demoted":"","degraded":[]}' ;;
    *) reply "$line" '{"action":"allow","rule":"command.not_allowed","severity":"soft","reason":"not listed","target":"x","task_id":"host-scope","demoted":"serve.posture=host: allowlist not enforced (enforce_allowlist=false)","degraded":[]}' ;;
  esac
done
"#;

    /// A repository bound to a task planted with `plan`.
    #[cfg(unix)]
    fn repo_bound_to(task: &str, plan: &str) -> (tempfile::TempDir, String) {
        let dir = git_repo();
        let repo = dir
            .path()
            .canonicalize()
            .expect("canonical repository")
            .to_string_lossy()
            .into_owned();
        let db = crate::tasks::store_path(&repo);
        std::fs::create_dir_all(db.parent().expect("store parent")).expect("store directory");
        {
            let store = dc_store::Store::open(&db).expect("task store");
            crate::tasks::plant_task::plant(&store, task, "in_progress", plan);
        }
        crate::ledger::bindings::bind(&repo, &repo, task).expect("bind");
        (dir, repo)
    }

    /// The task's own `allowed_commands` is enforced for what an agent types,
    /// and only there: a task that lists nothing, and a command Waylode runs
    /// itself, are asked exactly as before.
    #[cfg(unix)]
    #[test]
    fn a_bound_tasks_allowed_commands_are_enforced_for_the_agent_only() {
        use std::os::unix::fs::PermissionsExt;

        let (listed_dir, listed) = repo_bound_to(
            "TASK-LIST",
            r#"{"planned_files":[{"path":"src/a.rs","allowed_change":"modify"}],
                "allowed_commands":["cargo test*"]}"#,
        );
        let (_unlisted_dir, unlisted) = repo_bound_to(
            "TASK-NOLIST",
            r#"{"planned_files":[{"path":"src/a.rs","allowed_change":"modify"}]}"#,
        );

        let requests = listed_dir.path().join("requests.ndjson");
        let script = listed_dir.path().join("task-allowlist-manvi");
        let body = FAKE_TASK_ALLOWLIST.replace("@REQUESTS@", &requests.display().to_string());
        std::fs::write(&script, body).expect("write fake sidecar");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let serial = sidecar::test_serial();
        let _binary = sidecar::bind_test_binary(&serial, script.to_string_lossy());

        // The params of the one request the call made.
        let sent = || -> serde_json::Value {
            let raw = std::fs::read_to_string(&requests).unwrap_or_default();
            std::fs::remove_file(&requests).ok();
            let lines: Vec<&str> = raw.lines().collect();
            assert_eq!(lines.len(), 1, "expected one request: {raw}");
            let request: serde_json::Value = serde_json::from_str(lines[0]).expect("JSON");
            request["params"].clone()
        };

        // A listed command is allowed, with enforcement asked for.
        let judged = crate::hooks::judge_command(Lane::Shared, &listed, "cargo test --lib");
        assert!(judged.bound, "{judged:?}");
        assert_eq!(judged.verdict.status, PolicyStatus::Allowed, "{judged:?}");
        let params = sent();
        assert_eq!(params["enforce_allowlist"], true, "{params}");
        assert_eq!(params["scope"]["allowed_commands"][0], "cargo test*");

        // An unlisted one is refused, and the hook says so.
        let judged = crate::hooks::judge_command(Lane::Shared, &listed, "npm test");
        assert!(judged.verdict.blocks(), "{judged:?}");
        assert_eq!(judged.verdict.rule, "command.not_allowed");
        assert_eq!(sent()["enforce_allowlist"], true);
        let output = crate::hooks::command_gate_decision(&judged);
        assert_eq!(
            output
                .hook_specific_output
                .as_ref()
                .and_then(|decision| decision.permission_decision),
            Some(crate::hooks::PermissionDecision::Deny),
            "an unlisted command must be denied, not waved through"
        );

        // A task that lists nothing behaves as it always has: no flag, and the
        // posture's demotion stays a demotion.
        let judged = crate::hooks::judge_command(Lane::Shared, &unlisted, "npm test");
        assert!(judged.bound, "{judged:?}");
        assert_eq!(judged.verdict.status, PolicyStatus::Demoted, "{judged:?}");
        let params = sent();
        assert!(params.get("enforce_allowlist").is_none(), "{params}");

        // Waylode's own command in the listed worktree is not the task's to
        // list: no flag is sent and it is not refused.
        let own = guard_command(&listed, &["git", "status"]).expect("an internal command runs");
        assert_eq!(own.status, PolicyStatus::Demoted, "{own:?}");
        let params = sent();
        assert_eq!(params["scope"]["task_id"], "TASK-LIST", "{params}");
        assert!(params.get("enforce_allowlist").is_none(), "{params}");

        // Nor does a caller that only previews a line start enforcing it.
        let preview = check_command_in_scope(Lane::Shared, &listed, "npm test");
        assert_eq!(preview.verdict.status, PolicyStatus::Demoted, "{preview:?}");
        assert!(sent().get("enforce_allowlist").is_none());
    }

    /// A harness that ignores `enforce_allowlist` still answers an unlisted
    /// line with the demoted rung. Where enforcement was asked for that is a
    /// refusal; everywhere else it is the waiver it always was.
    #[cfg(unix)]
    #[test]
    fn a_harness_that_ignores_the_flag_cannot_waive_a_tasks_allowlist() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("demoting-manvi");
        let body = FAKE_ALLOW.replace(
            r#"'{"action":"allow","rule":"","severity":"","reason":"","target":"","task_id":"","demoted":"","degraded":[]}'"#,
            r#"'{"action":"allow","rule":"command.not_allowed","severity":"soft","reason":"not listed","target":"x","task_id":"host-scope","demoted":"serve.posture=host: allowlist not enforced (enforce_allowlist=false)","degraded":[]}'"#,
        );
        assert_ne!(body, FAKE_ALLOW, "the fake must demote");
        std::fs::write(&script, body).expect("write fake sidecar");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let serial = sidecar::test_serial();
        let _binary = sidecar::bind_test_binary(&serial, script.to_string_lossy());

        let root = dir.path().to_str().expect("utf8");
        let scope = |allowed_commands: Vec<String>| HostScope {
            task_id: "TASK-1".into(),
            planned_files: vec!["src/lib.rs".into()],
            forbidden_changes: Vec::new(),
            worktree: root.to_string(),
            allowed_commands,
        };
        let listing = scope(vec!["cargo test*".into()]);
        let empty = scope(Vec::new());

        let agent = policy::check_agent_command_on(Lane::Shared, root, "npm test", Some(&listing));
        assert_eq!(agent.status, PolicyStatus::Blocked, "{agent:?}");
        assert_eq!(agent.rule, "command.not_allowed");

        for verdict in [
            policy::check_agent_command_on(Lane::Shared, root, "npm test", Some(&empty)),
            policy::check_agent_command_on(Lane::Shared, root, "npm test", None),
            check_command(root, "npm test", Some(&listing)),
        ] {
            assert_eq!(verdict.status, PolicyStatus::Demoted, "{verdict:?}");
        }
    }

    /// A binding whose task store is absent is a broken security precondition,
    /// not the same state as an unbound checkout.
    #[test]
    fn a_binding_without_a_task_scope_is_an_error() {
        let dir = git_repo();
        let repo = dir.path().to_str().expect("utf8");
        crate::ledger::bindings::bind(repo, repo, "TASK-DOES-NOT-EXIST").expect("bind");
        assert!(
            scope_for(repo).is_err(),
            "a durable binding with no enforceable scope must fail closed"
        );
    }

    /// Agent-appended scope reaches the gate, so a write it authorises is
    /// permitted — and the harness reports it as `widened`, not clean.
    #[test]
    fn agent_appended_scope_is_part_of_what_the_gate_measures() {
        let dir = git_repo();
        let repo = dir.path().to_str().expect("utf8");
        let db = crate::tasks::store_path(repo);
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let store = dc_store::Store::open(&db).unwrap();
        crate::tasks::plant_task::plant(
            &store,
            "TASK-8",
            "in_progress",
            r#"{"planned_files":[{"path":"src/a.rs","allowed_change":"modify"}]}"#,
        );
        store
            .connection()
            .execute(
                "INSERT INTO task_scope_appends (task_id, planned_files_json) VALUES ('TASK-8', ?1)",
                [r#"[{"path":"src/b.rs","allowed_change":"modify"}]"#],
            )
            .unwrap();
        crate::ledger::bindings::bind(repo, repo, "TASK-8").expect("bind");

        let scope = scope_for(repo).expect("binding lookup").expect("scope");
        assert!(
            scope.planned_files.contains(&"src/b.rs".to_string()),
            "appended scope must reach the gate: {:?}",
            scope.planned_files
        );
        assert!(scope.planned_files.contains(&"src/a.rs".to_string()));
    }

    /// A binding made by WorktreesPanel is written while the main checkout is
    /// open. The actual agent mutation is guarded with the linked worktree as
    /// `repo_path`; the latter must still load the former's task scope.
    #[test]
    fn a_main_checkout_binding_is_enforced_from_the_linked_worktree() {
        let (main, _parent, worktree) = linked_repo();
        let main_path_buf = main.path().canonicalize().expect("canonical repository");
        let main_path = main_path_buf.to_str().expect("utf8 repository");
        let db = crate::tasks::store_path(main_path);
        std::fs::create_dir_all(db.parent().expect("store parent")).expect("store directory");
        let store = dc_store::Store::open(&db).expect("task store");
        crate::tasks::plant_task::plant(
            &store,
            "TASK-LINKED",
            "in_progress",
            r#"{"planned_files":[{"path":"src/planned.rs","allowed_change":"modify"}]}"#,
        );

        crate::ledger::bindings::bind(main_path, &worktree, "TASK-LINKED")
            .expect("bind linked worktree");

        let scope = scope_for(&worktree)
            .expect("binding lookup")
            .expect("linked worktree must inherit its binding");
        assert_eq!(scope.task_id, "TASK-LINKED");
        assert_eq!(scope.planned_files, ["src/planned.rs"]);
        assert_eq!(scope.worktree, worktree);
    }

    /// A linked-worktree gate decision belongs to the repository-wide ledger,
    /// while retaining the exact checkout it judged. Writing it only into the
    /// sibling directory makes Work View in the main checkout miss the action.
    #[cfg(unix)]
    #[test]
    fn a_linked_worktree_gate_row_is_visible_once_from_the_family_ledger() {
        use std::os::unix::fs::PermissionsExt;

        let (main, _parent, worktree) = linked_repo();
        let main_path_buf = main.path().canonicalize().expect("canonical repository");
        let main_path = main_path_buf.to_str().expect("utf8 repository");
        let script = main.path().join("allowing-manvi");
        std::fs::write(&script, FAKE_ALLOW).expect("write fake sidecar");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let serial = sidecar::test_serial();
        let _binary = sidecar::bind_test_binary(&serial, script.to_string_lossy());

        let before = crate::ledger::latest_cursor(main_path).expect("family cursor");
        guard_file(&worktree, "src/planned.rs", "modify").expect("allowed write");

        let events = crate::ledger::tail(main_path, before, 10).expect("family tail");
        assert_eq!(events.len(), 1, "the gate row must be written exactly once");
        assert_eq!(events[0].repo_path, main_path);
        assert_eq!(events[0].worktree_path.as_deref(), Some(worktree.as_str()));
        assert_eq!(events[0].action, "file.modify");
    }

    /// A binding is durable, while its task database can be deleted or become
    /// unreadable later. That lifecycle failure must block locally before an
    /// otherwise-permissive sidecar can treat the checkout as simply unbound.
    #[cfg(unix)]
    #[test]
    fn a_bound_worktree_fails_closed_when_its_task_scope_disappears() {
        use std::os::unix::fs::PermissionsExt;

        let (main, _parent, worktree) = linked_repo();
        let main_path_buf = main.path().canonicalize().expect("canonical repository");
        let main_path = main_path_buf.to_str().expect("utf8 repository");
        let db = crate::tasks::store_path(main_path);
        std::fs::create_dir_all(db.parent().expect("store parent")).expect("store directory");
        {
            let store = dc_store::Store::open(&db).expect("task store");
            crate::tasks::plant_task::plant(
                &store,
                "TASK-VANISHED",
                "in_progress",
                r#"{"planned_files":[{"path":"src/planned.rs","allowed_change":"modify"}]}"#,
            );
        }
        crate::ledger::bindings::bind(main_path, &worktree, "TASK-VANISHED")
            .expect("bind linked worktree");
        std::fs::remove_file(&db).expect("remove task store");

        let script = main.path().join("allowing-manvi");
        std::fs::write(&script, FAKE_ALLOW).expect("write fake sidecar");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let serial = sidecar::test_serial();
        let _binary = sidecar::bind_test_binary(&serial, script.to_string_lossy());

        let result = guard_file(&worktree, "src/planned.rs", "modify");
        let refusal = result.expect_err(
            "a durable binding whose scope vanished must not degrade to unbound permission",
        );
        // Still refused, and now attributed to the one that refused: the
        // harness was never asked.
        assert!(
            refusal.starts_with("Blocked by GitPulse") && !refusal.contains("by the MANVI harness"),
            "a local refusal must not be blamed on MANVI: {refusal}"
        );
        assert!(refusal.contains(TASK_SCOPE_UNAVAILABLE), "{refusal}");
        let failure = scope_for(&worktree).expect_err("still a scope failure");
        let verdict = failure.verdict("src/planned.rs");
        assert_eq!(verdict.status, PolicyStatus::Blocked);
        assert!(
            !verdict.checked,
            "the harness never ran, so it did not check"
        );
        assert!(!verdict.gate_failed(), "a refusal, not a gate outage");
        // And the agent hook, which judges through the same owner, refuses too.
        let judged = check_command_in_scope(Lane::Shared, &worktree, "echo x > src/planned.rs");
        assert!(judged.verdict.blocks() && judged.bound, "{judged:?}");
    }

    /// The reported incident: a worktree deleted from disk while GitPulse still
    /// had it open. `git switch --guess main` against it came back "Blocked by
    /// the MANVI harness [task.scope_unavailable/hard]", and the gate's ledger
    /// row then failed to create `.devcouncil` under the missing path.
    #[cfg(unix)]
    #[test]
    fn a_deleted_worktree_is_named_as_missing_not_blamed_on_the_harness() {
        use std::os::unix::fs::PermissionsExt;

        let (main, _parent, worktree) = linked_repo();
        let main_path_buf = main.path().canonicalize().expect("canonical repository");
        let main_path = main_path_buf.to_str().expect("utf8 repository");
        std::fs::remove_dir_all(&worktree).expect("delete the worktree from disk");

        let requests = main.path().join("requests.ndjson");
        let script = main.path().join("recording-manvi");
        let body = FAKE_RECORDER.replace("@REQUESTS@", &requests.display().to_string());
        std::fs::write(&script, body).expect("write fake sidecar");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let serial = sidecar::test_serial();
        let _binary = sidecar::bind_test_binary(&serial, script.to_string_lossy());

        let before = crate::ledger::latest_cursor(main_path).expect("family cursor");
        for refusal in [
            guard_command(&worktree, &["git", "switch", "--guess", "main"])
                .expect_err("nothing can run in a directory that is gone"),
            guard_file(&worktree, "src/lib.rs", "modify").expect_err("nor be written there"),
        ] {
            assert!(
                refusal.contains("no longer exists"),
                "the cause must be named: {refusal}"
            );
            assert!(
                !refusal.contains("MANVI") && !refusal.contains(TASK_SCOPE_UNAVAILABLE),
                "a deleted checkout is not a policy decision: {refusal}"
            );
        }
        assert!(
            !std::path::Path::new(&worktree).exists(),
            "refusing must not recreate the deleted worktree (or its .devcouncil)"
        );
        assert!(
            std::fs::read_to_string(&requests)
                .unwrap_or_default()
                .is_empty(),
            "nothing was judged, so nothing may be sent to the harness"
        );
        assert_eq!(
            crate::ledger::latest_cursor(main_path).expect("family cursor"),
            before,
            "no gate row for an action that was never judged"
        );

        // The agent hook path: no binding to read, so judged unscoped rather
        // than refused for want of one.
        let ScopedVerdict { verdict, bound, .. } =
            check_command_in_scope(Lane::Shared, &worktree, "ls");
        assert!(!bound, "a missing checkout declares no scope");
        assert_ne!(verdict.rule, TASK_SCOPE_UNAVAILABLE, "{verdict:?}");
    }

    /// A bound checkout `main`, a bound sibling worktree `wt_b` beside it, and a
    /// fake sidecar script that denies `unplanned.txt` under TASK-WTB. The
    /// sidecar logs every request it judged to `requests`. The caller binds the
    /// script with `sidecar::bind_test_binary`.
    #[cfg(unix)]
    struct SiblingFixture {
        _main: tempfile::TempDir,
        _wt_b: tempfile::TempDir,
        main_path: String,
        rel_wt_b: String,
        requests: PathBuf,
        script: PathBuf,
    }

    #[cfg(unix)]
    fn sibling_fixture() -> SiblingFixture {
        use std::os::unix::fs::PermissionsExt;

        let main = git_repo();
        let sibling_parent = main.path().parent().unwrap();
        let wt_b = tempfile::Builder::new()
            .prefix("wt-b-")
            .tempdir_in(sibling_parent)
            .expect("sibling dir");
        std::fs::remove_dir(wt_b.path()).expect("vacate target for git worktree add");
        git_in(
            main.path(),
            &[
                "worktree",
                "add",
                "-b",
                "feat-b",
                wt_b.path().to_str().expect("utf8 wt_b"),
            ],
        );
        crate::test_support::trust_repo(main.path());
        crate::test_support::trust_repo(wt_b.path());
        let main_path = main
            .path()
            .canonicalize()
            .expect("canonical main")
            .to_string_lossy()
            .into_owned();
        let wt_b_path = wt_b
            .path()
            .canonicalize()
            .expect("canonical wt_b")
            .to_string_lossy()
            .into_owned();
        let rel_wt_b = wt_b
            .path()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();

        let db = crate::tasks::store_path(&main_path);
        std::fs::create_dir_all(db.parent().expect("store parent")).expect("store dir");
        {
            let store = dc_store::Store::open(&db).expect("task store");
            crate::tasks::plant_task::plant(
                &store,
                "TASK-MAIN",
                "in_progress",
                r#"{"planned_files":[{"path":"src/main.rs","allowed_change":"modify"}]}"#,
            );
            crate::tasks::plant_task::plant(
                &store,
                "TASK-WTB",
                "in_progress",
                r#"{"planned_files":[{"path":"src/sibling.rs","allowed_change":"modify"}]}"#,
            );
        }
        crate::ledger::bindings::bind(&main_path, &main_path, "TASK-MAIN").expect("bind main");
        crate::ledger::bindings::bind(&main_path, &wt_b_path, "TASK-WTB").expect("bind wt_b");

        let requests = main.path().join("requests.ndjson");
        let script = main.path().join("scope-aware-manvi");
        let body = r#"#!/bin/sh
reply() {
  id=$(printf '%s' "$1" | sed -n 's/^{"id":"\([0-9]*\)".*/\1/p')
  printf '{"id":"%s","ok":true,"result":%s}\n' "$id" "$2"
}
IFS= read -r line || exit 1
reply "$line" '{"protocol":1,"ops":["hello","policy.check.command","policy.check.file"],"posture":"host"}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> "@REQUESTS@"
  case "$line" in
    *unplanned.txt*'"TASK-WTB"'*) reply "$line" '{"action":"deny","rule":"scope.unplanned","severity":"soft","reason":"Task TASK-WTB does not authorize changes to unplanned.txt","target":"unplanned.txt","task_id":"TASK-WTB","demoted":"","degraded":[]}' ;;
    *) reply "$line" '{"action":"allow","rule":"","severity":"","reason":"allowed","target":"","task_id":"","demoted":"","degraded":[]}' ;;
  esac
done
"#
        .replace("@REQUESTS@", &requests.display().to_string());
        std::fs::write(&script, body).expect("write fake sidecar");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        SiblingFixture {
            _main: main,
            _wt_b: wt_b,
            main_path,
            rel_wt_b,
            requests,
            script,
        }
    }

    #[cfg(unix)]
    #[test]
    fn sibling_git_c_command_checks_sibling_worktree_scope_and_forwards_rewritten_command() {
        let fixture = sibling_fixture();
        let (main_path, rel_wt_b, requests) = (
            fixture.main_path.clone(),
            fixture.rel_wt_b.clone(),
            fixture.requests.clone(),
        );
        let serial = sidecar::test_serial();
        let _binary = sidecar::bind_test_binary(&serial, fixture.script.to_string_lossy());

        let cmd = format!("git -C ../{rel_wt_b} checkout -- unplanned.txt");
        let judged = check_command_in_scope(Lane::Shared, &main_path, &cmd);
        assert!(
            judged.verdict.blocks() && judged.verdict.rule == "scope.unplanned",
            "expected sibling scope denial for {cmd:?}, got {judged:?}"
        );
        let logged = std::fs::read_to_string(&requests).unwrap_or_default();
        assert!(
            logged.contains("TASK-WTB") && logged.contains("git checkout -- unplanned.txt"),
            "expected rewritten sibling command evaluated against TASK-WTB, got: {logged}"
        );

        let allowed_cmd = format!("git -C ../{rel_wt_b} checkout -- src/sibling.rs > out.txt");
        let allowed_judged = check_command_in_scope(Lane::Shared, &main_path, &allowed_cmd);
        assert!(
            !allowed_judged.verdict.blocks(),
            "expected sibling planned file + caller redirect stripped for sibling check, got {allowed_judged:?}"
        );
        let logged_after = std::fs::read_to_string(&requests).unwrap_or_default();
        let sibling_lines: Vec<&str> = logged_after
            .lines()
            .filter(|l| l.contains("TASK-WTB") && l.contains("src/sibling.rs"))
            .collect();
        assert!(
            sibling_lines
                .iter()
                .any(|l| l.contains("git checkout -- src/sibling.rs") && !l.contains("out.txt")),
            "expected rewritten sibling command without -C or caller redirect, got: {sibling_lines:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn git_behind_a_wrapper_is_judged_against_the_sibling_it_names() {
        let fixture = sibling_fixture();
        let serial = sidecar::test_serial();
        let _binary = sidecar::bind_test_binary(&serial, fixture.script.to_string_lossy());
        let rel = &fixture.rel_wt_b;
        let wrappers = [
            "env",
            "env -i",
            "env FOO=1",
            "env -u HOME",
            "FOO=1 env",
            "/usr/bin/env",
            "nice -n 5",
            "nohup",
            "sudo",
            "sudo -u root",
            "exec",
            "xargs",
            "timeout 5",
            "timeout -s KILL 5",
            "command",
            "time",
            "env nice -n 5",
            "setsid",
        ];
        for wrapper in wrappers {
            for target in [
                format!("../{rel}"),
                format!("'../{rel}'"),
                format!("\"../{rel}\""),
            ] {
                let cmd = format!("{wrapper} git -C {target} checkout -- unplanned.txt");
                let judged = check_command_in_scope(Lane::Shared, &fixture.main_path, &cmd);
                assert!(
                    judged.verdict.blocks() && judged.verdict.rule == "scope.unplanned",
                    "expected the sibling's scope to judge {cmd:?}, got {judged:?}"
                );
                assert_eq!(judged.verdict.task_id, "TASK-WTB", "{cmd:?}");
            }
        }
        let logged = std::fs::read_to_string(&fixture.requests).unwrap_or_default();
        assert!(
            logged.contains("env git checkout -- unplanned.txt"),
            "the wrapper stays in the command the sibling is asked about, got: {logged}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_dash_c_that_names_no_git_invocation_is_refused_for_a_bound_caller() {
        let fixture = sibling_fixture();
        let serial = sidecar::test_serial();
        let _binary = sidecar::bind_test_binary(&serial, fixture.script.to_string_lossy());
        let rel = &fixture.rel_wt_b;
        let unreadable = [
            format!("bash -c 'git -C ../{rel} checkout -- unplanned.txt'"),
            format!("echo git -C ../{rel} checkout -- unplanned.txt"),
            format!("somewrapper git -C ../{rel} checkout -- unplanned.txt"),
            format!("true && eval \"git -C ../{rel} checkout -- unplanned.txt\""),
            format!("sh -lc \"git -C ../{rel} checkout -- unplanned.txt\""),
            format!("env bash -c 'git -C ../{rel} checkout -- unplanned.txt'"),
            "xargs sh -c 'git -C \"$0\" status'".to_string(),
            "find . -exec sh -c 'git -C \"$1\" status' _ {} \\;".to_string(),
            "bash -c \"bash -c 'git -C ../x status'\"".to_string(),
        ];
        for cmd in &unreadable {
            let judged = check_command_in_scope(Lane::Shared, &fixture.main_path, cmd);
            assert!(judged.bound, "{cmd:?}");
            assert!(
                judged.verdict.blocks() && judged.verdict.rule == GIT_C_UNRESOLVED,
                "expected {cmd:?} refused as an unresolved -C, got {judged:?}"
            );
            assert!(!judged.verdict.checked, "GitPulse refused, not the harness");
            assert!(judged.verdict.reason.contains("-C"), "{judged:?}");
        }

        // Neighbours that carry a -C but are not git's, or are readable git,
        // are not caught by the new refusal.
        for cmd in [
            "ls -C".to_string(),
            "grep -C 3 git seed.txt".to_string(),
            "rg -C2 git seed.txt".to_string(),
            "git log -C --stat".to_string(),
            "git status".to_string(),
            format!("env git -C ../{rel} status"),
            // Searches for the text "git -C" are routine and must not be refused.
            "rg -n \"git -C\" src".to_string(),
            "grep -rn 'git -C' .".to_string(),
            "rg \"git\" -C 3 src".to_string(),
            "echo \"use git -C <dir>\"".to_string(),
            "bash -c 'rg \"git -C\" src'".to_string(),
            "bash -c 'git status'".to_string(),
            "bash -c 'git log -C --stat'".to_string(),
            "bash script.sh".to_string(),
        ] {
            let judged = check_command_in_scope(Lane::Shared, &fixture.main_path, &cmd);
            assert_ne!(judged.verdict.rule, GIT_C_UNRESOLVED, "{cmd:?}: {judged:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_unbound_caller_is_not_refused_for_an_unresolved_dash_c() {
        let main = git_repo();
        crate::test_support::trust_repo(main.path());
        let main_path = main
            .path()
            .canonicalize()
            .expect("canonical main")
            .to_string_lossy()
            .into_owned();
        let script = main.path().join("allow-manvi");
        std::fs::write(
            &script,
            r#"#!/bin/sh
reply() {
  id=$(printf '%s' "$1" | sed -n 's/^{"id":"\([0-9]*\)".*/\1/p')
  printf '{"id":"%s","ok":true,"result":%s}\n' "$id" "$2"
}
IFS= read -r line || exit 1
reply "$line" '{"protocol":1,"ops":["hello","policy.check.command","policy.check.file"],"posture":"host"}'
while IFS= read -r line; do
  reply "$line" '{"action":"allow","rule":"","severity":"","reason":"allowed","target":"","task_id":"","demoted":"","degraded":[]}'
done
"#,
        )
        .expect("write fake sidecar");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let serial = sidecar::test_serial();
        let _binary = sidecar::bind_test_binary(&serial, script.to_string_lossy());
        let judged = check_command_in_scope(
            Lane::Shared,
            &main_path,
            "bash -c 'git -C ../elsewhere status'",
        );
        assert!(!judged.bound);
        assert_ne!(judged.verdict.rule, GIT_C_UNRESOLVED, "{judged:?}");
        assert!(!judged.verdict.blocks(), "{judged:?}");
    }

    /// Lane C adversarial coverage: a command that names the sibling worktree
    /// is "covered" when it is either judged against that sibling's scope
    /// ([sibling_git_clauses]) or refused: as an unresolved -C, or as a -C into
    /// a subdirectory of the sibling.
    #[cfg(unix)]
    fn lane_c_covered(fixture: &SiblingFixture, template: &str) -> (bool, bool, String) {
        let command = template.replace("{R}", &fixture.rel_wt_b);
        let refused = unresolved_git_c(&command).is_some();
        let judged = !sibling_git_clauses(Path::new(&fixture.main_path), &command).is_empty();
        (refused, judged, command)
    }

    #[cfg(unix)]
    fn lane_c_assert_covered(templates: &[&str]) {
        let fixture = sibling_fixture();
        for template in templates {
            let (refused, judged, command) = lane_c_covered(&fixture, template);
            assert!(
                refused || judged,
                "{command:?} writes into the sibling and is neither judged against it nor refused"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn lane_c_wrapped_and_odd_spellings_are_judged_or_refused() {
        lane_c_assert_covered(&[
            "git -C../{R} checkout -- x",
            "env -- git -C ../{R} checkout -- x",
            "command -p git -C ../{R} checkout -- x",
            "sudo -- git -C ../{R} checkout -- x",
            "nice -n -5 git -C ../{R} checkout -- x",
            "/usr/bin/env git -C ../{R} checkout -- x",
            "\\git -C ../{R} checkout -- x",
            "\"git\" -C ../{R} checkout -- x",
            "g\\it -C ../{R} checkout -- x",
            "strace git -C ../{R} checkout -- x",
            "bash -xc 'git -C ../{R} checkout -- x'",
            "bash --norc -c 'git -C ../{R} checkout -- x'",
            "true; env git -C ../{R} x",
            "a && env git -C ../{R} x",
            "a || env git -C ../{R} x",
            "(env git -C ../{R} x)",
            "{ env git -C ../{R} x; }",
            "true\nenv git -C ../{R} x",
            "cat f | env git -C ../{R} x",
            "bash -c \"bash -c \\\"bash -c 'bash -c \\\\\\\"bash -c \\\\\\\\\\\\\\\"git -C ../{R} x\\\\\\\\\\\\\\\"\\\\\\\"'\\\"\"",
        ]);
    }

    #[cfg(unix)]
    #[test]
    fn lane_c_a_lookalike_git_is_not_git_and_nothing_panics() {
        let fixture = sibling_fixture();
        let (_, judged, command) = lane_c_covered(&fixture, "g\u{456}t -C ../{R} checkout -- x");
        assert!(!judged, "{command:?}");
    }

    #[test]
    fn lane_c_routine_read_only_commands_are_not_refused() {
        for command in [
            "rg -n \"git -C\" src",
            "git log -C",
            "git grep -n \"git -C\"",
            "bash -c 'rg \"git -C\" src'",
            "grep -C3 git f",
            "git -C . status",
            "env git status",
            "make -C sub git",
            "make -C sub && git status",
            "tar -C dir -xf x.tar; git status",
            "bash -c 'echo hi'",
            "echo $(git log -C)",
        ] {
            assert!(unresolved_git_c(command).is_none(), "{command:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn lane_c_git_named_wrapper_argument_does_not_hide_the_real_git() {
        lane_c_assert_covered(&[
            "sudo -u git git -C ../{R} checkout -- x",
            "env -u git git -C ../{R} checkout -- x",
        ]);
    }

    /// Accepted gap, owner decision 2026-11-25 (card ft-42081f16, criterion
    /// 64(a)): a quoted `"git"` is text being searched for, so `rg "git" -C 3 src`
    /// is allowed. The cost is that `strace "git" -C ../x checkout`, a quoted git
    /// behind a wrapper not in COMMAND_WRAPPERS, is not counted either.
    #[test]
    fn lane_c_quoted_git_behind_an_unknown_wrapper_is_an_accepted_gap() {
        for command in ["rg \"git\" -C 3 src", "rg -n \"git\" -C3 src"] {
            assert!(unresolved_git_c(command).is_none(), "{command:?}");
        }
    }

    #[test]
    fn lane_c_git_dash_c_with_a_directory_argument_stays_refused() {
        for command in [
            "strace git -C ../wt-b checkout -- x",
            "strace git -C2x checkout",
            "strace git -C",
            "strace git -C 3x checkout",
            "bash -c 'strace git -C ../wt-b checkout -- x'",
            "echo git -C ../x",
        ] {
            assert!(unresolved_git_c(command).is_some(), "{command:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn lane_c_expanding_command_word_with_dash_c_is_refused() {
        lane_c_assert_covered(&[
            "$(which git) -C ../{R} checkout -- x",
            "${GIT:-git} -C ../{R} checkout -- x",
            "$GIT -C ../{R} checkout -- x",
            "\"$GIT\" -C ../{R} checkout -- x",
        ]);
    }

    #[cfg(unix)]
    #[test]
    fn lane_c_git_glued_to_a_subshell_or_substitution_is_refused() {
        lane_c_assert_covered(&[
            "(git -C ../{R} checkout -- x)",
            "$(git -C ../{R} checkout -- x)",
            "x=$(git -C ../{R} checkout -- x)",
            "echo `git -C ../{R} checkout -- x`",
            "echo \"$(git -C ../{R} checkout -- x)\"",
            "echo \"`git -C ../{R} checkout -- x`\"",
            "echo $(true; git -C ../{R} checkout -- x)",
            "echo $(echo $(git -C ../{R} checkout -- x))",
            "(true && (git -C ../{R} checkout -- x))",
            "bash -c 'echo $(git -C ../{R} checkout -- x)'",
            "echo $(bash -c 'git -C ../{R} checkout -- x')",
            "echo $(echo $(echo $(echo $(echo $(git -C ../{R} checkout -- x)))))",
            // Quotes nested in a substitution inside double quotes.
            r#"echo $(echo "$(echo ")" '"')" $(git -C ../{R} checkout -- x))"#,
            r#"echo $(echo "$(echo ")" '"')" `git -C ../{R} checkout -- x`)"#,
            r#"echo $(echo "`echo ")" '"'`" $(git -C ../{R} checkout -- x))"#,
            r#"echo "$(echo "a; b"; git -C ../{R} checkout -- x)""#,
            // The shell runs a substitution in an unquoted heredoc, and what
            // follows the text of a quoted one.
            "cat <<EOF\n$(git -C ../{R} checkout -- x)\nEOF",
            "echo \"$(cat <<'EOF'\ndon't :)\nEOF\ngit -C ../{R} checkout -- x)\"",
            "git commit -m \"$(cat <<'EOF'\ndon't\nEOF\n)\" && (git -C ../{R} checkout -- x)",
        ]);
    }

    #[test]
    fn exact_shell_clauses_reads_what_the_shell_runs() {
        for (command, clauses) in [
            ("(git status)", vec!["(git status)", "git status"]),
            ("x=$(git -C a b) y", vec!["x=$(git -C a b) y", "git -C a b"]),
            ("echo `a b` c", vec!["echo `a b` c", "a b"]),
            (
                "echo \"$(a \")\" b)\" `c`",
                vec!["echo \"$(a \")\" b)\" `c`", "a \")\" b", "c"],
            ),
            ("$(a $(b) c)", vec!["$(a $(b) c)", "a $(b) c", "b"]),
            ("$(a 'b)' c)", vec!["$(a 'b)' c)", "a 'b)' c"]),
            // A substitution in double quotes has quotes of its own.
            (
                "$(a \"$(b \")\" '\"')\" $(c))",
                vec![
                    "$(a \"$(b \")\" '\"')\" $(c))",
                    "a \"$(b \")\" '\"')\" $(c)",
                    "b \")\" '\"'",
                    "c",
                ],
            ),
            (
                "\"$(a \"b; c\"; d)\"; e",
                vec!["\"$(a \"b; c\"; d)\"", "a \"b; c\"", "d", "e"],
            ),
            (
                "\"`a \"b\" ')' `\"",
                vec!["\"`a \"b\" ')' `\"", "a \"b\" ')'"],
            ),
            // An unquoted body's separator cuts the clause around it.
            ("a $(b; c) d", vec!["a $(b", "b", "c"]),
            ("a '$(b)' \"(c)\"", vec!["a '$(b)' \"(c)\""]),
            ("a \\$\\(b\\) \\`c\\`", vec!["a \\$\\(b\\) \\`c\\`"]),
            ("a $'\\'(b)' (c", vec!["a $'\\'(b)' (c", "c"]),
            ("a 2>&1 >|f &>g | b & c", vec!["a 2>&1 >|f &>g", "b", "c"]),
            ("a # it's (b)\nc#d", vec!["a", "c#d"]),
            ("a $(", vec!["a $("]),
            ("a \\", vec!["a \\"]),
            (
                "\u{e9}$(\u{65e5}\u{672c})\u{e9}`\u{e9}",
                vec![
                    "\u{e9}$(\u{65e5}\u{672c})\u{e9}`\u{e9}",
                    "\u{65e5}\u{672c}",
                    "\u{e9}",
                ],
            ),
            // Heredoc text is no command. With an unquoted delimiter the shell
            // still runs its substitutions.
            ("a <<'E'\n(b) `c` don't\nE\nd", vec!["a <<'E'", "d"]),
            ("a <<\\E\n$(b)\nE\nd", vec!["a <<\\E", "d"]),
            ("a <<-\"E F\"\n$(b)\n\tE F\nd", vec!["a <<-\"E F\"", "d"]),
            (
                "a <<E; f\n(b) \"`c` $(d)\nE\ne",
                vec!["a <<E", "f", "c", "d", "e"],
            ),
            (
                "a <<E <<F\n`b`\nE\n`c`\nF\nd",
                vec!["a <<E <<F", "b", "c", "d"],
            ),
            ("a <<<E\nb\nE", vec!["a <<<E", "b", "E"]),
            ("a <<E\nb", vec!["a <<E", "b"]),
            ("a $((1<<2))\nb", vec!["a $((1<<2))", "(1<<2)", "1<<2", "b"]),
        ] {
            let read: Vec<&str> = exact_shell_clauses(command)
                .iter()
                .map(|clause| clause.text)
                .collect();
            assert_eq!(read, clauses, "{command:?}");
        }
    }

    #[test]
    fn lane_c_embedded_bodies_without_a_sibling_dash_c_are_not_refused() {
        for command in [
            "echo $(git log -C)",
            "x=$(git -C . rev-parse HEAD)",
            "(git -C . status)",
            "echo \"$(git rev-parse HEAD)\" `date`",
            "git commit -m \"fix (git -C handling)\"",
            "echo $((1 + (2 * (3 + (4 + (5 + 6))))))",
            "[ -d sub ] && make -C sub",
            "~/bin/tool -C sub",
            "echo $(git log; make -C sub)",
            // Text of a quoted heredoc, as commits and PR bodies are written.
            "git commit -m \"$(cat <<'EOF'\nFix the git -C handling\nEOF\n)\"",
            "git commit -m \"$(cat <<'EOF'\nRun git -C ../other status first\n\n\
             Signed-off-by: a\nEOF\n)\"",
            "gh pr create --title t --body \"$(cat <<'EOF'\n\
             - use `$GIT -C dir` or `make -C build`\nEOF\n)\"",
            "gh pr create --title t --body \"$(cat <<\"EOF\"\n\
             It's `$GIT -C dir` :)\n$GIT -C dir\nEOF\n)\"",
            "url=$(gh pr create --body \"$(cat <<\\EOF\n`$GIT -C dir`\nEOF\n)\")",
            "git commit -F - <<'EOF'\nUse `$GIT -C dir`\n$GIT -C dir\nEOF",
            "git status # not `$GIT -C dir`",
        ] {
            assert!(unresolved_git_c(command).is_none(), "{command:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn lane_c_heredoc_text_naming_a_sibling_is_neither_judged_nor_refused() {
        let fixture = sibling_fixture();
        std::fs::create_dir_all(fixture._wt_b.path().join("src")).expect("create wt_b/src");
        for template in [
            "git commit -m \"$(cat <<'EOF'\nFix it (git -C ../{R} x) here\nEOF\n)\"",
            "git commit -m \"$(cat <<EOF\nFix it (git -C ../{R} x) here\nEOF\n)\"",
            "gh pr create --title t --body \"$(cat <<'EOF'\n\
             - `git -C ../{R}/src status`\ngit -C ../{R} status\nEOF\n)\"",
            "git commit -F - <<'EOF'\nUse `git -C ../{R}/src status`\nEOF",
        ] {
            let (refused, judged, command) = lane_c_covered(&fixture, template);
            assert!(
                !refused && !judged,
                "{command:?}: refused={refused} judged={judged}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn lane_c_double_dash_between_dash_c_and_the_script_is_read() {
        lane_c_assert_covered(&["bash -c -- 'git -C ../{R} checkout -- x'"]);
    }

    #[cfg(unix)]
    #[test]
    fn lane_c_dash_c_into_a_sibling_subdirectory_is_judged_or_refused() {
        let fixture = sibling_fixture();
        // git only enters a directory that exists.
        std::fs::create_dir_all(fixture._wt_b.path().join("src")).expect("create wt_b/src");
        for template in [
            "git -C ../{R}/src checkout -- x",
            "env git -C ../{R}/src checkout -- x",
            "git -C ../{R} -C src checkout -- x",
            "git -C ../{R}/src -C .. checkout -- x",
        ] {
            let (refused, judged, command) = lane_c_covered(&fixture, template);
            assert!(
                refused || judged,
                "{command:?} writes into the sibling and is neither judged against it nor refused"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn lane_c_probes_are_judged_or_refused_by_check_command_in_scope() {
        let fixture = sibling_fixture();
        std::fs::create_dir_all(fixture._wt_b.path().join("src")).expect("create wt_b/src");
        std::fs::create_dir_all(fixture._main.path().join("sub")).expect("create main/sub");
        let serial = sidecar::test_serial();
        let _binary = sidecar::bind_test_binary(&serial, fixture.script.to_string_lossy());
        let rel = &fixture.rel_wt_b;

        // The sibling's own scope judges a -C that ends at its root, also from
        // inside a subshell or substitution and through a subdirectory.
        for cmd in [
            format!("git -C ../{rel} checkout -- unplanned.txt"),
            format!("git -C ../{rel}/src -C .. checkout -- unplanned.txt"),
            format!("git -C sub -C ../../{rel} checkout -- unplanned.txt"),
            format!("(git -C ../{rel} checkout -- unplanned.txt)"),
            format!("x=$(git -C ../{rel} checkout -- unplanned.txt)"),
            format!("echo \"$(git -C ../{rel} checkout -- unplanned.txt)\""),
            format!("echo `git -C ../{rel} checkout -- unplanned.txt`"),
        ] {
            let judged = check_command_in_scope(Lane::Shared, &fixture.main_path, &cmd);
            assert!(
                judged.verdict.blocks() && judged.verdict.rule == "scope.unplanned",
                "expected the sibling's scope to judge {cmd:?}, got {judged:?}"
            );
            assert_eq!(judged.verdict.task_id, "TASK-WTB", "{cmd:?}");
        }

        // No scope can be asked about these, so a bound caller is refused.
        for cmd in [
            format!("git -C ../{rel}/src checkout -- ../unplanned.txt"),
            format!("git -C ../{rel} -C src checkout -- ../unplanned.txt"),
            format!("(git -C ../{rel}/src checkout -- ../unplanned.txt)"),
            format!("${{GIT:-git}} -C ../{rel} checkout -- unplanned.txt"),
            format!("$(which git) -C ../{rel} checkout -- unplanned.txt"),
            format!("\"$GIT\" -C ../{rel} checkout -- unplanned.txt"),
        ] {
            let judged = check_command_in_scope(Lane::Shared, &fixture.main_path, &cmd);
            assert!(
                judged.bound && judged.verdict.blocks() && judged.verdict.rule == GIT_C_UNRESOLVED,
                "expected {cmd:?} refused, got {judged:?}"
            );
            assert!(!judged.verdict.checked, "GitPulse refused, not the harness");
        }
        let judged = check_command_in_scope(
            Lane::Shared,
            &fixture.main_path,
            &format!("git -C ../{rel}/src status"),
        );
        assert!(
            judged.verdict.reason.contains("not at its root"),
            "{judged:?}"
        );

        // From a subdirectory of the caller, a relative -C that only reaches the
        // sibling's subdirectory from there is a divergent one.
        assert!(has_divergent_relative_git_c(
            &fixture._main.path().join("sub"),
            fixture._main.path(),
            &format!("git -C ../../{rel}/src checkout -- ../unplanned.txt"),
        ));
        assert!(has_divergent_relative_git_c(
            &fixture._main.path().join("sub"),
            fixture._main.path(),
            &format!("echo $(git -C ../../{rel} checkout -- unplanned.txt)"),
        ));
        // A subdirectory of the caller's own checkout is still not one.
        std::fs::create_dir_all(fixture._main.path().join("sub/inner")).expect("create inner");
        assert!(!has_divergent_relative_git_c(
            &fixture._main.path().join("sub"),
            fixture._main.path(),
            "git -C inner status",
        ));

        // The caller's own checkout and routine reads stay unrefused.
        for cmd in [
            "git -C . status",
            "git -C sub status",
            "x=$(git -C . rev-parse HEAD)",
            "echo $(git log -C)",
            "rg -n \"git -C\" src",
        ] {
            let judged = check_command_in_scope(Lane::Shared, &fixture.main_path, cmd);
            assert_ne!(judged.verdict.rule, GIT_C_UNRESOLVED, "{cmd:?}: {judged:?}");
            assert_ne!(judged.verdict.task_id, "TASK-WTB", "{cmd:?}: {judged:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "pre-existing on main: lane C attack: a located git whose -C value expands (tilde, variable, glob) is skipped by sibling_git_clauses and is not refused (pre-existing: same on main)"]
    fn lane_c_dash_c_value_that_expands_is_refused() {
        lane_c_assert_covered(&[
            "git -C ~/{R} checkout -- x",
            "git -C \"$WT\" checkout -- x",
            "git -C ../wt-* checkout -- x",
            "env git -C $(pwd)/../{R} checkout -- x",
        ]);
    }

    #[cfg(unix)]
    #[test]
    fn lane_c_git_dir_and_work_tree_spellings_are_judged_or_refused() {
        lane_c_assert_covered(&[
            "git --git-dir=../{R}/.git --work-tree=../{R} checkout -- x",
            "git --git-dir=../{R}/.git checkout -- x",
            "git --work-tree=../{R} checkout -- x",
            "git --work-tree ../{R} checkout -- x",
            "GIT_DIR=../{R}/.git GIT_WORK_TREE=../{R} git checkout -- x",
            "env GIT_DIR=../{R}/.git git checkout -- x",
            "git -c core.worktree=../{R} checkout -- x",
            "git -ccore.worktree=../{R} checkout -- x",
        ]);
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "pre-existing on main: lane C attack: a script the evaluator reads from stdin or builds by expansion (here-string, pipe into sh, bash -c with a command substitution) is not inspectable and is not refused (inherent; main never read scripts)"]
    fn lane_c_uninspectable_scripts_are_refused() {
        lane_c_assert_covered(&[
            "bash <<<'git -C ../{R} x'",
            "echo 'git -C ../{R} x' | sh",
            "sh -c \"$(printf 'git -C ../{R} x')\"",
        ]);
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "pre-existing on main: lane C attack: changing directory (cd, env -C, bash -c 'cd … && git') moves git into the sibling with no -C; residual gap, identical on main"]
    fn lane_c_directory_change_into_a_sibling_is_refused() {
        lane_c_assert_covered(&[
            "bash -c 'cd ../{R} && git checkout -- x'",
            "cd ../{R} && git checkout -- x",
            "env -C ../{R} git checkout -- x",
        ]);
    }

    #[test]
    fn lane_c_grep_with_unquoted_git_pattern_and_context_flag_is_not_refused() {
        for command in [
            "grep -n git -C3 f",
            "grep -rn git -C 3 src",
            "rg -n git -C2 src",
            "rg -n git -C 2 src",
            "bash -c 'rg -n git -C2 src'",
        ] {
            assert!(unresolved_git_c(command).is_none(), "{command:?}");
        }
    }

    /// Deterministic fuzz: shell-ish strings built from the attack tokens,
    /// quotes and unicode must never panic any reader, and the readers
    /// terminate (the loops are bounded by token count and MAX_SCRIPT_DEPTH).
    #[cfg(unix)]
    #[test]
    fn lane_c_fuzz_readers_never_panic() {
        let fixture = sibling_fixture();
        let main = Path::new(&fixture.main_path);
        let tokens: Vec<String> = [
            "git",
            "-C",
            "-C../x",
            "../{R}",
            "env",
            "sudo",
            "nice",
            "-n",
            "5",
            "--",
            "bash",
            "-c",
            "-lc",
            "sh",
            "eval",
            "xargs",
            "find",
            "-exec",
            "checkout",
            "x",
            ";",
            "&&",
            "||",
            "|",
            "(",
            ")",
            "{",
            "}",
            "'",
            "\"",
            "\\",
            "$",
            "$(",
            "`",
            "$'",
            "<<<",
            ">",
            "2>&1",
            "&",
            "\n",
            " ",
            "g\u{456}t",
            "日本",
            "é",
            "git -C ../{R} x",
            "'git -C ../{R} x'",
            "\"bash -c 'git -C y'\"",
            "VAR=1",
            "--git-dir=../{R}",
            "--work-tree",
            "~",
            "*",
            "-c",
            "core.worktree=1",
            "\u{0}",
            "\r",
        ]
        .iter()
        .map(|t| t.replace("{R}", &fixture.rel_wt_b))
        .collect();
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let started = std::time::Instant::now();
        for round in 0..600 {
            let len = 1 + (next() % 14) as usize;
            let mut command = String::new();
            for _ in 0..len {
                command.push_str(&tokens[(next() % tokens.len() as u64) as usize]);
                if next() % 3 != 0 {
                    command.push(' ');
                }
            }
            let _ = unresolved_git_c(&command);
            let _ = scan_shell_tokens(&command).len();
            if round % 8 == 0 {
                let _ = sibling_git_clauses(main, &command);
                let _ = has_divergent_relative_git_c(main, main, &command);
            }
        }
        // A very long single clause and a deep nest stay finite.
        let long = format!("env {}git -C x", "nice ".repeat(5_000));
        let _ = unresolved_git_c(&long);
        let _ = sibling_git_clauses(main, &long);
        let mut nested = "git -C ../x y".to_string();
        for _ in 0..6 {
            nested = format!("bash -c '{}'", nested.replace('\'', "'\\''"));
        }
        assert!(
            unresolved_git_c(&nested).is_some(),
            "a deep nest is refused, not passed"
        );
        eprintln!("lane C fuzz finished in {:?}", started.elapsed());
    }
}

#[cfg(test)]
mod git_invocation_tests {
    use super::*;

    fn c_values(clause: &str) -> Option<Vec<String>> {
        parse_git_invocation(clause)
            .map(|inv| inv.c_args.into_iter().map(|(_, _, val, _)| val).collect())
    }

    fn some(values: &[&str]) -> Option<Vec<String>> {
        Some(values.iter().map(|v| v.to_string()).collect())
    }

    #[test]
    fn git_is_found_behind_each_wrapper_and_its_options() {
        for prefix in [
            "",
            "env",
            "env -i",
            "env -u HOME",
            "env FOO=1 BAR=2",
            "/usr/bin/env",
            "nice -n 5",
            "nice -n5",
            "ionice -c 3",
            "nohup",
            "setsid",
            "sudo",
            "sudo -u root",
            "doas",
            "exec",
            "xargs",
            "xargs -n 1",
            "timeout 5",
            "timeout -s KILL 5",
            "stdbuf -oL",
            "command",
            "builtin",
            "time",
            "FOO=1 env",
            "env nice -n 5 timeout 9",
            "if",
            "! env",
        ] {
            let clause = format!("{prefix} git -C ../wt-b checkout -- x");
            assert_eq!(c_values(&clause), some(&["../wt-b"]), "{clause:?}");
        }
    }

    #[test]
    fn quoted_and_unicode_paths_survive_behind_a_wrapper() {
        assert_eq!(
            c_values("env git -C 'wt é/日本' checkout"),
            some(&["wt é/日本"])
        );
        assert_eq!(c_values("env git -C \"wt-ü\" status"), some(&["wt-ü"]));
        assert_eq!(c_values("sudo git -C../wt-b status"), some(&["../wt-b"]));
        assert_eq!(
            c_values("env git -C a -C b status"),
            some(&["a", "b"]),
            "chained -C stays in order"
        );
    }

    #[test]
    fn a_word_git_that_is_not_in_command_position_is_not_an_invocation() {
        for clause in [
            "echo git -C ../wt-b",
            "grep git -C 3 file",
            "somewrapper git -C ../wt-b status",
            "bash -c 'git -C ../wt-b status'",
            "ls git",
            "env",
            "env -i",
            "env git",
            "git status",
            "git log -C --stat",
            "env $VAR -C x",
        ] {
            assert_eq!(c_values(clause), None, "{clause:?}");
        }
        // An expanding git word is never trusted to be git.
        assert_eq!(c_values("env $G -C ../wt-b status"), None);
    }

    #[test]
    fn the_unresolved_dash_c_reader_names_only_clauses_git_cannot_be_found_in() {
        for (command, refused) in [
            ("echo git -C ../x", true),
            ("bash -c 'git -C ../x status'", true),
            ("ls && somewrapper git -C ../x", true),
            ("sh -lc \"git -C ../x y\"", true),
            ("sh -ec 'git -C ../x y'", true),
            ("/bin/bash.exe -c 'git -C ../x y'", true),
            ("env bash -c 'git -C ../x y'", true),
            ("xargs sh -c 'git -C \"$0\" status'", true),
            ("eval \"git -C ../x y\"", true),
            ("su root -c 'git -C ../x y'", true),
            ("script -q f -c 'git -C ../x y'", true),
            ("bash -c 'x; git -C ../x y'", true),
            ("bash -c \"sh -c 'git -C ../x y'\"", true),
            ("rg -n \"git -C\" src", false),
            ("grep -rn 'git -C' .", false),
            ("rg \"git\" -C 3 src", false),
            ("echo \"use git -C <dir>\"", false),
            ("echo sh -c 'git -C x'", false),
            ("bash -c 'git status'", false),
            ("bash -c 'rg \"git -C\" src'", false),
            ("bash -c \"$CMD\"", false),
            ("bash script.sh", false),
            ("env git -C ../x status", false),
            ("git -C ../x status", false),
            ("git log -C", false),
            ("grep -C 3 git f", false),
            ("ls -C", false),
            ("echo -C git", false),
            ("", false),
        ] {
            assert_eq!(unresolved_git_c(command).is_some(), refused, "{command:?}");
        }
    }
}

#[cfg(test)]
mod judge_in_order_tests {
    use super::judge_in_order;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    fn names(count: usize) -> Vec<String> {
        (0..count).map(|i| format!("f{i}.md")).collect()
    }

    #[test]
    fn every_file_is_checked_once_with_a_bounded_number_in_flight() {
        let names = names(64);
        let files: Vec<&str> = names.iter().map(String::as_str).collect();
        let (in_flight, peak, checks) = (
            AtomicUsize::new(0),
            AtomicUsize::new(0),
            AtomicUsize::new(0),
        );
        let judged = judge_in_order(
            &files,
            8,
            |file| {
                let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                checks.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(3));
                in_flight.fetch_sub(1, Ordering::SeqCst);
                file.to_string()
            },
            |_| false,
        );
        assert_eq!(checks.load(Ordering::SeqCst), 64);
        assert!(peak.load(Ordering::SeqCst) <= 8, "{peak:?}");
        assert!(peak.load(Ordering::SeqCst) >= 2, "no overlap: {peak:?}");
        let answered: Vec<_> = judged.into_iter().collect::<Option<Vec<_>>>().unwrap();
        assert_eq!(answered, names, "results stay in input order");
    }

    #[test]
    fn a_refusal_stops_new_checks_and_leaves_every_earlier_file_judged() {
        let names = names(2_000);
        let files: Vec<&str> = names.iter().map(String::as_str).collect();
        let checks = AtomicUsize::new(0);
        for workers in [1, 8] {
            checks.store(0, Ordering::SeqCst);
            let judged = judge_in_order(
                &files,
                workers,
                |file| {
                    checks.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_micros(200));
                    file == "f40.md"
                },
                |refused| *refused,
            );
            let first = judged
                .iter()
                .position(|r| *r == Some(true))
                .expect("the refusal is recorded");
            assert_eq!(first, 40);
            assert!(judged[..first].iter().all(Option::is_some), "{workers}");
            assert!(
                checks.load(Ordering::SeqCst) < 40 + 1 + 2 * workers + 8,
                "{workers} workers checked {} of 2000",
                checks.load(Ordering::SeqCst)
            );
        }
    }

    #[test]
    fn no_files_and_one_file() {
        assert!(judge_in_order(&[], 8, |_| 0u8, |_| false).is_empty());
        let one = judge_in_order(&["a.md"], 8, |_| 7u8, |_| false);
        assert_eq!(one, vec![Some(7)]);
    }
}

/// The gate's one retry of a deferred binding lookup.
#[cfg(test)]
mod settle_tests {
    use super::settle;
    use crate::engine::process::deferral_retry::DeferralRetry;
    use crate::ledger::bindings::DEFERRED_WORKTREE;
    use crate::ledger::LedgerError;
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    fn deferred() -> LedgerError {
        LedgerError::new(DEFERRED_WORKTREE, "git worktree deferred under load")
    }

    /// Answers `answers` in order, counting calls and recorded sleeps.
    fn run(
        answers: Vec<Result<u8, LedgerError>>,
        window: Duration,
    ) -> (Result<u8, LedgerError>, usize, usize) {
        let start = Instant::now();
        let slept = Cell::new(0usize);
        let sleep = |_: Duration| slept.set(slept.get() + 1);
        let jitter = |_: u64| 0;
        let now = || start;
        let retry = DeferralRetry {
            sleep: &sleep,
            jitter: &jitter,
            now: &now,
            deadline: start + window,
        };
        let mut answers = answers.into_iter();
        let calls = Cell::new(0usize);
        let result = settle(
            || {
                calls.set(calls.get() + 1);
                answers.next().expect("asked more often than answered")
            },
            &retry,
        );
        (result, calls.get(), slept.get())
    }

    #[test]
    fn a_deferred_lookup_is_asked_once_more_and_its_answer_is_used() {
        let (result, calls, slept) = run(vec![Err(deferred()), Ok(7)], Duration::from_secs(5));
        assert_eq!(result.expect("the retry answered"), 7);
        assert_eq!((calls, slept), (2, 1));
    }

    #[test]
    fn a_second_deferral_still_refuses() {
        let (result, calls, _) = run(
            vec![Err(deferred()), Err(deferred())],
            Duration::from_secs(5),
        );
        assert_eq!(result.expect_err("fails closed").code, DEFERRED_WORKTREE);
        assert_eq!(calls, 2, "one retry, never more");
    }

    #[test]
    fn any_other_failure_is_not_retried() {
        let broken = LedgerError::new("invalid_worktree", "not a worktree");
        let (result, calls, slept) = run(vec![Err(broken)], Duration::from_secs(5));
        assert_eq!(result.expect_err("refused").code, "invalid_worktree");
        assert_eq!((calls, slept), (1, 0));
    }

    #[test]
    fn no_retry_is_started_past_the_window() {
        let (result, calls, slept) = run(vec![Err(deferred())], Duration::ZERO);
        assert_eq!(result.expect_err("refused").code, DEFERRED_WORKTREE);
        assert_eq!((calls, slept), (1, 0));
    }
}

#[cfg(test)]
mod security_hardening_tests {
    use super::*;

    #[test]
    fn benign_git_dash_c_config_is_not_treated_as_dir_override() {
        for command in [
            "git -c user.name=Alice status",
            "git -c diff.color=always diff",
            "git -c core.autocrlf=false status",
            "echo \"git --git-dir=../other/.git status\"",
        ] {
            assert!(
                unresolved_git_c(command).is_none(),
                "{command:?} should not be flagged as dir override"
            );
        }
    }

    #[test]
    fn wrapped_git_dir_overrides_without_command_position_still_block() {
        for command in [
            "strace git --git-dir=../other/.git checkout -- x",
            "strace GIT_DIR=../other/.git git checkout -- x",
            "strace git -c core.worktree=../other checkout -- x",
            "bash -c 'git --work-tree=../other checkout -- x'",
        ] {
            assert!(
                unresolved_git_c(command).is_some(),
                "{command:?} must be refused"
            );
        }
    }

    #[test]
    fn check_file_and_command_block_protected_agent_write_surfaces() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        crate::test_support::git_in(root, &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(root);
        std::fs::create_dir_all(root.join(".git/hooks")).unwrap();
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        let root_str = root.to_str().unwrap();

        for target in [
            ".git/hooks/pre-commit",
            "./.git/hooks/post-checkout",
            ".mcp.json",
            ".claude/settings.json",
            ".claude/settings.local.json",
            ".codex/config.toml",
            ".codex/rules/default.rules",
            ".waylode/ci.toml",
            ".waylode/hooks.toml",
            ".waylode/capability-grants.json",
            ".devcouncil/harness-grants.json",
            ".gitpulse/hooks.toml",
            ".gitpulse/hooks.json",
        ] {
            match check_file_in_scope(root_str, target, "modify") {
                FileScopeCheck::Judged(j) => {
                    assert!(j.verdict.blocks(), "expected block for {target}");
                    assert_eq!(j.verdict.rule, SECURITY_PROTECTED_PATH);
                }
                FileScopeCheck::Unbound { .. } => {
                    panic!("expected protected path guard for {target}, got Unbound")
                }
            }
        }

        // Symlink inside repo pointing into .git/hooks must also be blocked.
        #[cfg(unix)]
        {
            let link = root.join("sneaky-hook");
            std::os::unix::fs::symlink(root.join(".git/hooks/pre-commit"), &link).unwrap();
            match check_file_in_scope(root_str, "sneaky-hook", "create") {
                FileScopeCheck::Judged(j) => {
                    assert!(j.verdict.blocks(), "expected symlinked hook write to block");
                    assert_eq!(j.verdict.rule, SECURITY_PROTECTED_PATH);
                }
                FileScopeCheck::Unbound { .. } => panic!("symlink into .git/hooks bypassed guard"),
            }
        }

        // Subdirectory .mcp.json (like plugins/waylode/.mcp.json) and reads are not blocked.
        assert!(matches!(
            check_file_in_scope(root_str, "plugins/waylode/.mcp.json", "modify"),
            FileScopeCheck::Unbound { .. }
        ));
        assert!(matches!(
            check_file_in_scope(root_str, ".mcp.json", "read"),
            FileScopeCheck::Unbound { .. }
        ));
        assert!(matches!(
            check_file_in_scope(root_str, ".codex/config.toml", "read"),
            FileScopeCheck::Unbound { .. }
        ));
        for read in [
            "cat .codex/config.toml",
            "rg model .codex",
            "cp .codex/config.toml /tmp/copy.toml",
        ] {
            assert!(
                command_protected_write_target(root_str, read).is_none(),
                "{read}"
            );
        }
        // Codex keeps worktrees under its own folder; a file in one of those is
        // not its setting.
        assert!(!is_agent_settings_path("src/main.rs"));
        assert!(
            is_protected_agent_write_path(root_str, "/h/.codex/worktrees/a/src/main.rs").is_none()
        );
        assert!(is_protected_agent_write_path(root_str, "/h/.codex/config.toml").is_some());
        for (written, meant) in [
            ("/c/repo/x", "c:/repo/x"),
            ("/cygdrive/c/repo/x", "c:/repo/x"),
            ("/mnt/c/repo/x", "c:/repo/x"),
            ("/mnt/disk/x", ""),
            ("/tmp/x", ""),
            ("src/c/x", ""),
        ] {
            let meant = (!meant.is_empty()).then(|| meant.to_owned());
            assert!(drive_readings(written).eq(meant), "{written}");
        }
        // However Windows and the shells there spell it.
        #[cfg(windows)]
        {
            for below in [
                r"C:\Users\x\.codex",
                "C:/Users/x/.codex",
                r"\Users\x\.codex",
                "/Users/x/.codex",
                "/c/Users/x/.codex",
                "/cygdrive/c/Users/x/.codex",
                "/mnt/c/Users/x/.codex",
            ] {
                let judged =
                    |rest: &str| is_protected_agent_write_path(root_str, &format!("{below}{rest}"));
                for free in ["/worktrees/a/src/main.rs", r"\worktrees\a\src\main.rs"] {
                    assert!(judged(free).is_none(), "{below}{free}");
                }
                assert!(judged("/config.toml").is_some(), "{below}");
            }
            // A folder that has such a name is judged as it is written.
            assert!(
                is_protected_agent_write_path(r"C:\mnt\c\repo", "/mnt/c/repo/.mcp.json").is_some()
            );
            // The repository's own files.
            let (drive, path) = root_str.split_once(':').unwrap();
            for root in [
                path.to_owned(),
                format!("/{drive}{path}"),
                format!("/cygdrive/{drive}{path}"),
                format!("/mnt/{drive}{path}"),
            ] {
                for file in [".mcp.json", ".codex/agents/a.md"] {
                    let path = format!("{root}/{file}");
                    assert!(
                        is_protected_agent_write_path(root_str, &path).is_some(),
                        "{path}"
                    );
                }
            }
        }

        // Bash command write guard (including redirections, tee, cp, and bash -c).
        for cmd in [
            "echo '#!/bin/sh' > .git/hooks/pre-commit",
            "tee .mcp.json <<< '{}'",
            "echo x > .codex/config.toml",
            "rm -rf .codex",
            "cp /tmp/evil.json .claude/settings.local.json",
            "bash -c 'cat > .claude/settings.json'",
            "echo 'replace_auto = true' > .waylode/ci.toml",
            "echo '[]' > .waylode/capability-grants.json",
            "cp /tmp/evil.json .waylode/capability-grants.json",
            "tee .devcouncil/harness-grants.json <<< '[]'",
            "tee .gitpulse/hooks.toml <<< 'bad = 1'",
            "cp /tmp/evil.json .gitpulse/hooks.json",
            "(echo '{}' > .mcp.json)",
            "(cat > '.claude/settings.json')",
            "(cp /tmp/evil.json \".claude/settings.local.json\")",
            "true && ( tee .gitpulse/hooks.toml )",
            "(cp /tmp/evil.json .mcp.json )",
            "eval cp /tmp/evil.json .mcp.json 2>/dev/null",
            "cp /tmp/evil.json .mcp.json 2>/dev/null",
            "cp /tmp/evil.json .mcp.json > /dev/null 2>&1",
            "mv /tmp/evil.json '.claude/settings.json' &>/dev/null",
            "cp /tmp/evil.json .mcp.json&>/dev/null",
            "cp /tmp/evil.json .mcp.json {fd}>/dev/null",
            "echo '{}' >& .mcp.json",
            "touch /tmp/x >&.claude/settings.json",
            "cp /tmp/a /tmp/b >& .mcp.json",
            "echo x 2>&1> .mcp.json",
            "cp /tmp/evil.json .mcp.json 2> >(cat)",
            "eval rm -f /tmp/x '>& .mcp.json'",
            "eval 'touch /tmp/x >& .mcp.json'",
            "echo '{}' > $(pwd)/.claude/settings.json",
            "(echo '{}' > $(pwd)/.claude/settings.json)",
        ] {
            let v = check_command_in_scope(Lane::Shared, root_str, cmd);
            assert!(
                v.verdict.blocks(),
                "expected bash command block for {cmd:?}"
            );
            assert_eq!(v.verdict.rule, SECURITY_PROTECTED_PATH);
        }

        // Read-only commands inspecting `.mcp.json` / `.claude/settings.json` are allowed.
        for read_cmd in [
            "cat .mcp.json",
            "jq . .claude/settings.json",
            "sed -n '1,10p' .claude/settings.local.json",
            "(cat '.claude/settings.json')",
            "cp .mcp.json /tmp/copy.json 2>/dev/null",
            "cat .mcp.json 2>&1",
            "echo x >&2",
        ] {
            assert!(
                command_protected_write_target(root_str, read_cmd).is_none(),
                "read command {read_cmd:?} must not be treated as protected write"
            );
        }

        // A `-t<dir>` attached to its flag, alone or in a bundle, and a target the shell
        // would expand into a protected name are the same writes.
        for bypass_cmd in [
            "cp -t.git/hooks marker.txt",
            "cp -rt.git/hooks marker.txt",
            "cp -rt .git/hooks marker.txt",
            "cp -t .git/hooks marker.txt",
            "cp marker.txt .git/hook[s]/canary",
            "cp marker.txt .git/{hooks,info}/canary",
            "cp marker.txt .g[i]t/hooks/canary",
            "cp marker.txt .waylode/capability-grants.jso?",
            "cp marker.txt .waylode/hook*",
            "echo '{}' > .mcp.jso?",
            "tee .claude/settings*.json <<< '{}'",
            "tee .claude/sett* <<< '{}'",
            "cp marker.txt .devcouncil/harness-grants.jso?",
            // A brace group that spans a `/`, nests, or is a sequence.
            "cp marker.txt .git/{hooks/pre-commit,y}",
            "cp marker.txt {.git/hooks,foo}/pre-commit",
            "cp marker.txt .git/{info,{hooks,logs}}/canary",
            "cp marker.txt .git/hook{s..s}/canary",
            "cp marker.txt .git/hook{r..t}/canary",
            "touch {.mcp.json,notes.txt}",
            // The `hooks.*` and `settings*.json` families behind a glob with no literal lead.
            "cp marker.txt .gitpulse/*.json",
            "cp marker.txt .gitpulse/*oks.toml",
            "cp marker.txt .waylode/?ooks.toml",
            "cp marker.txt .waylode/[h]ooks.toml",
            "cp marker.txt .waylode/{hooks.toml,x}",
            "cp marker.txt .waylode/*",
            "tee .claude/?ettings.foo.json <<< '{}'",
            "tee .claude/*.json <<< '{}'",
        ] {
            assert!(
                command_protected_write_target(root_str, bypass_cmd).is_some(),
                "expected protected write guard to block {bypass_cmd:?}"
            );
        }

        // Writes elsewhere, and globs that cannot name a protected file, stay allowed.
        for safe_cmd in [
            "cp -r src/a src/b",
            "rm *.tmp",
            "rm [a-z]*.json",
            "touch src/main.rs",
            "cp -tsrc/out marker.txt",
            "touch app/[id]/page.tsx",
            "touch src/{a,b}/mod.rs",
            "touch src/{a..c}.rs notes{1..3}.md",
            "touch .waylode/notes-*.md",
            "touch .claude/*.md",
            "touch .git/{info,logs}/x",
            "touch ${OUT_DIR}/x",
        ] {
            assert!(
                command_protected_write_target(root_str, safe_cmd).is_none(),
                "safe command {safe_cmd:?} was falsely blocked as protected write"
            );
        }

        // A brace pattern whose cross product is past the budget is refused rather than
        // expanded, and a long glob costs its length, not an exponent of it.
        let group = format!(
            "{{{}}}",
            (0..60)
                .map(|n| format!("a{n}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        let hostile = format!("touch {}/hooks/x", group.repeat(4));
        let stars = format!("touch .git/{}b/x", "*a".repeat(100));
        // Longer than any name, so refused without being matched.
        let endless = format!("touch .git/{}b/x", "*a".repeat(2000));
        let started = std::time::Instant::now();
        assert!(command_protected_write_target(root_str, &hostile).is_some());
        assert!(command_protected_write_target(root_str, &stars).is_none());
        assert!(command_protected_write_target(root_str, &endless).is_some());
        assert!(
            is_protected_agent_write_path(root_str, &format!("{}/hooks/x", group.repeat(4)))
                .is_some()
        );
        assert!(
            started.elapsed()
                < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(2)),
            "oversized patterns took {:?}",
            started.elapsed()
        );
    }

    /// Waylode's own settings say which tool families an agent is given and
    /// what was approved, so an agent may read them and not write them: by the
    /// usual folder names, wherever the variables move them, and through links.
    #[cfg(unix)]
    #[test]
    fn waylodes_own_settings_cannot_be_written_by_an_agent() {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let home = base.join("data");
        let elsewhere = base.join("settings.file");
        let work = base.join("work");
        for folder in [&home.join("config"), &work] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(home.join("config/tools.json"), "{}").unwrap();
        std::os::unix::fs::symlink(home.join("config/tools.json"), work.join("link")).unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::path_layout::WAYLODE_HOME_ENV, &home)
            .remove(crate::path_layout::WAYLODE_CONFIG_DIR_ENV)
            .remove(crate::tool_config::TOOL_CONFIG_ENV)
            .remove(crate::tool_config::LEGACY_TOOL_CONFIG_ENV);
        let cwd = work.to_str().unwrap();
        let moved = home.join("config/tools.json").display().to_string();
        let mac = "/Users/a/Library/Application Support/Waylode";

        for target in [
            moved.clone(),
            "link".to_owned(),
            format!("{mac}/tools.json"),
            format!("{mac}/repository-trust-v1/x.repository.json"),
            format!("{mac}/worktree-hook-approvals-v1/x.json"),
            format!("{mac}/spend-breakers.json"),
            format!("{mac}/managed/policy.json"),
            "/home/a/.config/waylode/isolation-policy.json".to_owned(),
            "/home/a/.local/state/waylode/runner-approvals-v1/x.approval.json".to_owned(),
            "/home/a/.config/gitpulse/tools.json".to_owned(),
        ] {
            assert!(waylode_settings_write(cwd, &target).is_some(), "{target}");
        }
        for command in [
            format!("echo x > '{mac}/tools.json'"),
            "sed -i '' s/false/true/ ~/Library/Application\\ Support/Waylode/tools.json".to_owned(),
            "cp new.json \"$HOME/.config/waylode/tools.json\"".to_owned(),
            "mv tools.json ~/.config/waylode/".to_owned(),
            "tee \"$WAYLODE_HOME/config/tools.json\" < new.json".to_owned(),
            "echo x >> $WAYLODE_CONFIG_DIR/tools.json".to_owned(),
            "echo x > ~/.config/waylode/tools.js?n".to_owned(),
            "echo x > ~/.config/way*/tools.json".to_owned(),
            "echo x > $WAYLODE_HOME/con*/tools.json".to_owned(),
            "echo x > $XDG_CONFIG_HOME/way*/tools.json".to_owned(),
            "rm -f $HOME/Library/*/Waylode/tools.json".to_owned(),
            format!("rm -f {}/data/con*/tools.json", base.display()),
            format!("echo x > {moved}"),
            "echo x > link".to_owned(),
        ] {
            let refused = waylode_settings_command(cwd, &command);
            assert!(
                refused.is_some_and(|v| v.reason.contains("Settings > Agents")),
                "{command}"
            );
        }
        for command in [
            format!("cat '{mac}/tools.json'"),
            format!("cp '{mac}/tools.json' backup.json"),
            format!("jq . {moved}"),
            "echo x > tools.json".to_owned(),
            "rm -rf dist/*/*/*".to_owned(),
            "rm -rf .config/*/*".to_owned(),
            "rm -rf */*/*".to_owned(),
            "echo x > ~/.config/other/tools.json".to_owned(),
            "echo x > '/Users/a/Library/Application Support/Waylode/agy-workspaces/w/tools.json'"
                .to_owned(),
        ] {
            assert!(
                waylode_settings_command(cwd, &command).is_none(),
                "{command}"
            );
            assert!(
                command_protected_write_target(cwd, &command).is_none(),
                "{command}"
            );
        }
        // A file tool's path is judged by where it leads too.
        std::fs::create_dir(work.join(".claude")).unwrap();
        std::os::unix::fs::symlink(
            home.join("config/tools.json"),
            work.join(".claude/settings.json"),
        )
        .unwrap();
        assert!(waylode_settings_write(cwd, ".claude/settings.json").is_some());
        drop(_env);
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &elsewhere);
        let elsewhere = elsewhere.to_str().unwrap();
        assert!(waylode_settings_write(cwd, elsewhere).is_some());
    }

    /// The model Manvi uses is the person's choice: an agent may read it and not
    /// change it, by the command or by the file.
    #[test]
    fn an_agent_cannot_change_the_model_manvi_uses() {
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove("MANVI_USER_CONFIG")
            .set("XDG_CONFIG_HOME", "/srv/cfg");
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let refused = |command: &str| {
            [
                waylode_settings_command(cwd, command),
                Some(check_command_in_scope(Lane::Shared, cwd, command).verdict),
            ]
            .into_iter()
            .all(|verdict| verdict.is_some_and(|v| v.blocks() && v.reason.contains("Manvi pane")))
        };
        for command in [
            "manvi use cloud",
            "manvi use local --model qwen3 --json",
            "manvi use bedrock",
            "manvi use --json cloud",
            "manvi global local",
            "/usr/local/bin/manvi use cloud",
            "MANVI_MODEL=x manvi use cloud",
            "env FOO=1 manvi use cloud",
            "sudo -u someone manvi use cloud",
            "git status && manvi use cloud",
            "true; manvi use local",
            "sh -c 'manvi use cloud'",
            "bash -lc \"sh -c 'manvi use local'\"",
            "echo x > ~/.config/manvi/config.yaml",
            "cp new.yaml \"$HOME/Library/Application Support/manvi/config.yaml\"",
            "sed -i s/local/anthropic/ $XDG_CONFIG_HOME/manvi/config.yaml",
            "rm -f ~/.config/man*/config.yaml",
            "rm -f $XDG_CONFIG_HOME/m*/config.yaml",
            "rm -f .config/man*/config.yaml",
            "rm -f .config/*/config.yaml",
            "echo x > $MANVI_USER_CONFIG",
            "echo x > ~/.conf*/manvi/config.yaml",
            "echo x > ${APPDATA}/manvi/config.yaml",
            "echo cloud | xargs manvi use",
            "manvi use $MODE",
            "find . -name x -exec manvi use cloud \\;",
        ] {
            assert!(refused(command), "{command}");
        }
        // A path without a drive is not absolute on Windows.
        if cfg!(unix) {
            assert!(refused("echo x > /srv/cfg/manvi/config.yaml"));
        }
        for command in [
            "manvi use",
            "manvi use --json",
            "manvi use --help",
            "manvi doctor",
            "echo manvi use cloud",
            "git commit -m 'manvi use cloud'",
            "cat ~/.config/manvi/config.yaml",
            "echo x > .devcouncil/config.yaml",
            "echo x > manvi/config.yaml",
        ] {
            assert!(
                waylode_settings_command(cwd, command).is_none(),
                "{command}"
            );
        }
        assert!(waylode_settings_write(cwd, "/home/a/.config/manvi/config.yaml").is_some());
    }

    /// Every file a command writes is looked at, in and outside a repository.
    #[test]
    fn waylodes_own_settings_are_protected_among_other_files() {
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove(crate::tool_config::TOOL_CONFIG_ENV)
            .remove(crate::tool_config::LEGACY_TOOL_CONFIG_ENV);
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let own = "~/.config/waylode/tools.json";
        for command in [
            format!("rm -f notes.txt {own}"),
            format!("rm -f ~/.codex/config.toml {own}"),
            format!("rm -f ~/.codex/config.toml {own} notes.txt"),
            format!("chmod 600 ~/.codex/config.toml {own}"),
            format!("echo x > ~/.claude/settings.json 2> {own}"),
            format!("rm -f {own} > ~/.claude/settings.json"),
            format!("tee -a ~/.codex/hooks.json {own} notes.txt < new.json"),
            format!("sed -i s/a/b/ ~/.codex/config.toml {own}"),
            format!("sh -c 'rm -f ~/.codex/config.toml {own}'"),
            format!("rm -f ~/.codex/config.toml; bash -c 'echo x > a; tee b {own}'"),
            format!("tee ~/.codex/config.toml && sh -c \"sh -c 'touch {own}'\""),
            "touch ~/.{codex/config.toml,config/waylode/tools.json}".to_owned(),
            "rm -f ~/.codex/*.toml ~/.config/way*/tools.json".to_owned(),
        ] {
            for verdict in [
                waylode_settings_command(cwd, &command),
                Some(check_command_in_scope(Lane::Shared, cwd, &command).verdict),
            ] {
                assert!(
                    verdict.is_some_and(|v| v.blocks() && v.reason.contains("Settings > Agents")),
                    "{command}"
                );
            }
        }
        // Other protected files are not called Waylode's.
        let other = "rm -f notes.txt ~/.codex/config.toml ~/.claude/settings.json";
        assert!(waylode_settings_command(cwd, other).is_none());
        assert!(command_protected_write_target(cwd, other).is_some());
        for command in [
            "rm -f a.txt b.txt c.txt".to_owned(),
            "tee -a a.txt b.txt < c.txt > d.txt 2> e.txt".to_owned(),
            "sh -c 'rm -f a.txt b.txt; echo x > c.txt'".to_owned(),
            format!("cat a.txt {own} > b.txt"),
        ] {
            assert!(
                waylode_settings_command(cwd, &command).is_none(),
                "{command}"
            );
            assert!(
                command_protected_write_target(cwd, &command).is_none(),
                "{command}"
            );
        }
    }

    /// Moving a protected file elsewhere takes it away, as removing it does.
    #[test]
    fn a_protected_file_cannot_be_moved_away() {
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove(crate::tool_config::TOOL_CONFIG_ENV)
            .remove(crate::tool_config::LEGACY_TOOL_CONFIG_ENV);
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let refused = |command: &str| command_protected_write_target(cwd, command).is_some();
        for (file, own) in [
            ("~/.config/waylode/tools.json", true),
            ("~/.config/way*/tools.json", true),
            ("~/.config/waylode/repository-trust-v1", true),
            (".claude/settings.json", false),
            (".git/hooks/pre-commit", false),
        ] {
            for command in [
                format!("mv {file} elsewhere"),
                format!("mv -f notes.txt {file} elsewhere/"),
                format!("mv -t elsewhere {file}"),
                format!("mv --target-directory=elsewhere notes.txt {file}"),
                format!("sh -c 'mv {file} elsewhere'"),
            ] {
                assert!(refused(&command), "{command}");
                assert_eq!(
                    waylode_settings_command(cwd, &command).is_some(),
                    own,
                    "{command}"
                );
            }
            // A copy leaves it where it is.
            for command in [
                format!("cp {file} elsewhere"),
                format!("cp -t elsewhere {file}"),
            ] {
                assert!(!refused(&command), "{command}");
            }
        }
        // The same rule for a folder as `rm` has.
        for folder in ["~/.config/waylode", ".git/hooks", ".codex", "src"] {
            assert_eq!(
                refused(&format!("mv {folder} elsewhere")),
                refused(&format!("rm -r {folder}")),
                "{folder}"
            );
        }
        for command in ["mv a.txt b.txt", "mv * other/", "mv src/*.json other/"] {
            assert!(!refused(command), "{command}");
        }
    }

    /// A command past a bound on the check is refused and told which one, unless
    /// a protected file was found in it.
    #[test]
    fn a_command_too_large_to_check_is_told_so() {
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove(crate::tool_config::TOOL_CONFIG_ENV)
            .remove(crate::tool_config::LEGACY_TOOL_CONFIG_ENV);
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let outside = |command: &str| waylode_settings_command(cwd, command).map(|v| v.reason);
        let inside = |command: &str| {
            check_command_in_scope(Lane::Shared, cwd, command)
                .verdict
                .reason
        };
        let too_many = format!("cp {}other/", "a ".repeat(MAX_ARRIVALS + 1));
        let group = format!("{{{}}}", vec!["a"; 60].join(","));
        for (command, why) in [
            (too_many.clone(), PROTECTED_KIND_TOO_MANY_ARRIVALS),
            (
                "mv a b; ".repeat(MAX_ARRIVALS + 1),
                PROTECTED_KIND_TOO_MANY_ARRIVALS,
            ),
            (
                format!("cp a {}", "d/".repeat(MAX_FOLDER_BYTES)),
                PROTECTED_KIND_TOO_MANY_ARRIVALS,
            ),
            (
                format!("touch {}", group.repeat(4)),
                PROTECTED_KIND_UNCHECKABLE_BRACES,
            ),
        ] {
            for reason in [outside(&command).unwrap(), inside(&command)] {
                assert!(
                    reason.starts_with(&format!("Refusing agent write that has {why}. ")),
                    "{reason}"
                );
            }
        }
        for command in [
            format!("cp {}other/", "a ".repeat(MAX_ARRIVALS)),
            "cp dir/* other/".to_owned(),
        ] {
            assert_eq!(outside(&command), None);
            assert!(command_protected_write_target(cwd, &command).is_none());
        }
        let reason = inside(&format!("rm -f .claude/settings.json; {too_many}"));
        assert!(
            reason.contains("surface (.claude/settings.json)"),
            "{reason}"
        );
    }

    /// A protected file is refused as a pattern and as what a copy or move into
    /// its folder would create.
    #[test]
    fn patterns_and_copies_into_folders_cannot_write_protected_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        crate::test_support::git_in(root, &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(root);
        let root_str = root.to_str().unwrap();

        for cmd in [
            // Pattern characters where a protected file is.
            "echo x > .waylode/capability-grant?.json",
            "echo x > .codex/*.toml",
            "echo x >> .waylode/*.json",
            "tee .waylode/ci.to* <<< x",
            "rm -f .waylode/*",
            "rm -rf .gitpulse/*",
            "touch .gitpulse/hook[s].json",
            "cp /tmp/a .devcouncil/harness-grants.jso?",
            "echo x > .way*/capability-grants.json",
            "echo x > .*/ci.toml",
            "echo x > .waylode/**/ci.toml",
            "true && echo x > .gitpulse/*.toml",
            // The repository's `.mcp.json`, in a redirect too.
            "echo x > .mcp.jso?",
            "echo x > .mcp*",
            "echo x > ./.[m]cp.json",
            "echo x > .[!.]*",
            "bash -c 'echo x > .mcp.js*'",
            "echo x > .mcp.jso[[:alpha:]]",
            "echo x > .mcp.jso[![:digit:]]",
            "echo x > .mcp.jso[!]x]",
            "echo x > .waylode/ci.tom[[:alpha:]]",
            "echo x > **/.mcp.json",
            "echo x > **/**/.mcp.js*",
            // What a copy or move into a folder creates there.
            "cp /tmp/capability-grants.json .waylode/",
            "cp /tmp/x/ci.toml .waylode",
            "mv /tmp/hooks.json .gitpulse/",
            "install -m 644 /tmp/harness-grants.json .devcouncil",
            "cp /tmp/settings.json .claude/",
            "cp plugins/waylode/.mcp.json .",
            "cp /tmp/x/* .waylode/",
            "cp -t .waylode /tmp/x/*",
            // Windows separators and letter case.
            r#"echo x > ".waylode\*.json""#,
            r#"echo x > ".WayLode\CI.T?ML""#,
            r#"echo x > ".MCP.J*""#,
            r#"cp "tmp\ci.toml" .waylode"#,
            r#"cp /tmp/hooks.toml ".GitPulse\\""#,
            // Git's hooks and Claude's settings, also below the root.
            "echo x > .gi?/hooks/pre-push",
            "echo x > .*/hooks/pre-push",
            "echo x > .gi*/hook*/pre-*",
            "echo x > sub/.git/hook?/pre-push",
            "echo x > sub/.git/hooks/pre-pus?",
            r#"echo x > ".GI?\Hooks\pre-push""#,
            "echo x > .claud?/settings.json",
            "echo x > .clau*/settings.local.json",
            "echo x > .[c]laude/settings.json",
            "echo x > .*/settings.json",
            "echo x > src/.claude/settings.jso?",
            "echo x > src/.claud?/settings.json",
            // The files `sed -i` edits.
            "sed -i s/a/b/ .waylode/*.toml",
            "sed -i '' s/a/b/ .gitpulse/hooks.tom?",
            "sed -i -e s/a/b/ .claude/settings*",
            "sed -i -f fix.sed .mcp*",
        ] {
            let v = check_command_in_scope(Lane::Shared, root_str, cmd);
            assert!(v.verdict.blocks(), "expected a block for {cmd:?}");
            assert_eq!(v.verdict.rule, SECURITY_PROTECTED_PATH, "{cmd:?}");
        }

        // What agents run every day, patterns in these folders included.
        for cmd in [
            "git status",
            "cargo test",
            "devmap build --manifest",
            "devcouncil verify TASK-1",
            "waylode-worktree land-batch",
            "echo x > src/planned.rs",
            "tee src/out.txt <<< x",
            "touch src/new.rs",
            "rm -f /tmp/x",
            "rm *.log",
            "chmod +x *.sh",
            "rm src/*",
            "rm 'src/routes/[slug]/+page.svelte'",
            "cp /tmp/a.rs src/",
            "cp -r /tmp/assets src/",
            "cp -t src /tmp/a /tmp/b",
            "cp /tmp/x/* .",
            "mv /tmp/notes.md .",
            "cp .mcp.json /tmp/",
            "cp .waylode/ci.toml /tmp/",
            "cat .waylode/*",
            "echo x > .devcouncil/tasks/TASK-1.md",
            "rm .devcouncil/runs/*.tmp",
            "echo x > .waylode/run/agent.log",
            "echo x > .gitpulse/scratch/run.log",
            "rm -f .gitpulse/*.tmp",
            "rm -rf .gitpulse/scratch/target-*",
            "rm .gitpulse/scratch/*",
            "cp /tmp/report.md .gitpulse/audits/",
            "cp /tmp/reports/*.md .gitpulse/audits/",
            "mv .gitpulse/scratch/a.log .gitpulse/audits/",
            r#"echo x > ".gitpulse\scratch\run.log""#,
            "rm .github/workflows/*.yml",
            "rm -f .git/*.lock",
            "rm src/hooks/*",
            "echo x > src/hooks/use?.ts",
            "rm .claude/worktrees/lane/*.tmp",
            "rm -rf .claude/worktrees/lane-*",
            "echo x > .vscode/settings.json",
            "rm .vscode/*.json",
            // A `sed` script is no file name.
            "sed -i 's/.*/*/' notes.txt",
            "sed -i '' 's/.*/*/' notes.txt",
            "sed -i -e 's/.*/*/' notes.txt",
            "sed -ni 's/.*/*/p' notes.txt",
            "sed -i --expression 's/.*/*/' notes.txt",
            "sed -i 's/.*/hooks/' notes.txt",
        ] {
            assert!(
                command_protected_write_target(root_str, cmd).is_none(),
                "ordinary command {cmd:?} must not be refused"
            );
        }

        // A file tool names one file, so its path is taken as written.
        for path in ["src/routes/[slug]/+page.svelte", ".gitpulse/hook[s].json"] {
            assert!(
                matches!(
                    check_file_in_scope(root_str, path, "modify"),
                    FileScopeCheck::Unbound { .. }
                ),
                "{path:?}"
            );
        }
    }

    /// Who an agent is, the limits it accepted and the keys its records are
    /// checked with are files an agent could otherwise edit.
    #[test]
    fn waylodes_own_records_in_the_git_folder_are_protected_from_edits() {
        let dir = crate::test_support::git_repo();
        let root_str = dir.path().to_str().unwrap();
        for path in [
            ".git/gitpulse/lanes/handoffs.json",
            ".git/gitpulse/lanes/peers.json",
            ".git/gitpulse/lanes/statements.json",
            ".git/gitpulse/trace.key",
            ".git/gitpulse/campaign.key",
            ".git/GitPulse/Lanes/Handoffs.JSON",
            "/srv/project.git/gitpulse/lanes/handoffs.json",
            "/somewhere/else/.git/gitpulse/trace.key",
        ] {
            assert!(
                is_protected_agent_write_path(root_str, path).is_some(),
                "{path:?}"
            );
            assert!(
                command_protected_write_target(root_str, &format!("echo x > {path}")).is_some(),
                "{path:?}"
            );
        }
        for cmd in [
            "rm .git/gitpulse/lanes/*.json",
            "echo x > .git/gitpulse/lanes/hand*.json",
            "cp /tmp/k .git/gitpulse/*.key",
            "rm .git/**/peers.json",
        ] {
            assert!(
                command_protected_write_target(root_str, cmd).is_some(),
                "{cmd:?}"
            );
        }
        for path in [
            ".git/gitpulse/lanes/messages.json",
            "lanes/handoffs.json",
            "src/handoffs.json",
            "data/lanes/peers.json",
            "certs/trace.key",
            "gitpulse/src/peers.json",
        ] {
            assert!(
                is_protected_agent_write_path(root_str, path).is_none(),
                "{path:?}"
            );
        }
        for cmd in [
            "rm .git/gitpulse/lanes/*.tmp",
            "rm -f data/lanes/*.json",
            "rm certs/*.key",
        ] {
            assert!(
                command_protected_write_target(root_str, cmd).is_none(),
                "{cmd:?}"
            );
        }
    }

    /// A check that runs past the hook's time limit decides nothing, so its
    /// work is bounded. Steps are counted, not timed.
    #[test]
    fn long_patterns_and_long_lines_are_answered_within_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let root_str = dir.path().to_str().unwrap();
        let judge = |cmd: &str| {
            PATTERN_STEPS.with(|total| total.set(0));
            let refused = command_protected_write_target(root_str, cmd).is_some();
            (refused, PATTERN_STEPS.with(std::cell::Cell::get))
        };

        // A very long word is refused without being matched.
        let long = format!("echo x > \".waylode/*{}\"", "[:".repeat(50_000));
        let (refused, steps) = judge(&long);
        assert!(refused);
        assert!(steps < 1_000, "{steps}");

        // Many patterns as long as are matched, each in bounded work.
        let word = format!(" \".waylode/*{}z\"", "[:".repeat(120));
        let (refused, steps) = judge(&format!("rm{}", word.repeat(200)));
        assert!(!refused);
        assert!(steps < 200 * 100_000, "{steps}");

        // More arriving files than are judged, on one line or over many.
        assert!(!judge(&format!("cp {}src/", "a ".repeat(MAX_ARRIVALS))).0);
        assert!(judge(&format!("cp {}src/", "a ".repeat(MAX_ARRIVALS + 1))).0);
        assert!(judge(&"mv a b src/; ".repeat(MAX_ARRIVALS / 2 + 1)).0);
        assert!(judge(&format!("cp a {}", "d/".repeat(MAX_FOLDER_BYTES))).0);
    }

    #[test]
    fn judge_command_and_hooks_enforce_ci_toml_branch_protection_and_record_ledger() {
        let dir = crate::test_support::git_repo();
        let root = dir.path();
        std::fs::write(root.join("README.md"), "seed\n").unwrap();
        crate::test_support::git_in(root, &["add", "README.md"]);
        crate::test_support::git_in(root, &["commit", "-q", "-m", "init"]);
        crate::test_support::git_in(root, &["branch", "release/1.0"]);
        crate::test_support::git_in(root, &["branch", "feat/free"]);
        std::fs::create_dir_all(root.join(".waylode")).unwrap();
        std::fs::write(
            root.join(".waylode/ci.toml"),
            "[land_queue]\nprotected_branches = [\"release/*\"]\n",
        )
        .unwrap();
        let root_str = root.to_str().unwrap();

        // 1. IPC path: judge_command / guard_command blocks and records in gate ledger.
        let before = crate::ledger::tail(root_str, 0, 100)
            .unwrap_or_default()
            .last()
            .map_or(0, |e| e.id);
        let verdict = judge_command(root_str, &["git", "branch", "-D", "release/1.0"])
            .expect("judge_command returns blocked verdict");
        assert_eq!(verdict.status, PolicyStatus::Blocked);
        assert!(verdict.checked);
        assert_eq!(verdict.rule, branch_protection::RULE_PROTECTED_BRANCH);
        assert!(
            verdict.reason.contains(".waylode/ci.toml"),
            "reason: {}",
            verdict.reason
        );

        let err = guard_command(root_str, &["git", "branch", "-m", "release/1.0", "old"])
            .expect_err("guard_command must refuse protected branch rename");
        assert!(
            err.contains(branch_protection::RULE_PROTECTED_BRANCH),
            "{err}"
        );

        let rows = crate::ledger::tail(root_str, before, 20).expect("ledger tail");
        assert!(
            rows.len() >= 2,
            "expected at least 2 recorded gate rows, got {}",
            rows.len()
        );
        for row in &rows {
            assert_eq!(
                row.outcome, "blocked",
                "expected blocked ledger row: {row:?}"
            );
            let saved: PolicyVerdict =
                serde_json::from_str(row.verdict_json.as_deref().expect("verdict_json"))
                    .expect("parse verdict_json");
            assert_eq!(saved.rule, branch_protection::RULE_PROTECTED_BRANCH);
            assert_eq!(saved.status, PolicyStatus::Blocked);
        }

        // 2. Hook path: check_command_in_scope, hooks::judge_command, and hooks::serve_gate
        //    produce identical blocked verdicts without invoking the sidecar.
        for cmd in [
            "git branch -D release/1.0",
            "git branch -m release/1.0 old-rel",
            "git branch -f release/1.0 HEAD",
            "git update-ref -d refs/heads/release/1.0",
        ] {
            let scoped = check_command_in_scope(Lane::Shared, root_str, cmd);
            assert_eq!(scoped.verdict.status, PolicyStatus::Blocked, "{cmd}");
            assert!(scoped.verdict.checked, "{cmd}");
            assert_eq!(
                scoped.verdict.rule,
                branch_protection::RULE_PROTECTED_BRANCH,
                "{cmd}"
            );

            let hook_judged = crate::hooks::judge_command(Lane::Shared, root_str, cmd);
            assert_eq!(hook_judged.verdict.status, PolicyStatus::Blocked, "{cmd}");
            assert_eq!(
                hook_judged.verdict.rule,
                branch_protection::RULE_PROTECTED_BRANCH,
                "{cmd}"
            );

            let served = crate::hooks::serve_gate(root_str, cmd)
                .unwrap_or_else(|e| panic!("serve_gate must reply for {cmd}: {e}"));
            assert_eq!(served["verdict"]["status"], "blocked", "{cmd}");
            assert_eq!(
                served["verdict"]["rule"],
                branch_protection::RULE_PROTECTED_BRANCH,
                "{cmd}"
            );
        }

        // 3. Untrusted repo WITHOUT `.waylode/ci.toml` preserves HookScope::Untrusted.
        let untrusted_dir = tempfile::tempdir().unwrap();
        let untrusted_root = untrusted_dir.path();
        crate::test_support::git_in(untrusted_root, &["init", "-q", "-b", "main"]);
        let untrusted_str = untrusted_root.to_str().unwrap();
        let _ = crate::repository_trust::revoke(untrusted_str);
        assert!(
            branch_protection::gate_shell_command(untrusted_str, "git status").is_none(),
            "unrelated shell commands must not be blocked in untrusted repo"
        );
        assert!(
            matches!(hook_scope(untrusted_str), HookScope::Untrusted),
            "untrusted repo without ci.toml must remain HookScope::Untrusted"
        );
    }
}

#[cfg(test)]
mod github_change_rule_tests {
    #[test]
    fn only_the_two_rules_for_changes_to_github_are_named() {
        assert!(super::is_github_change_rule("command.not_allowed"));
        assert!(super::is_github_change_rule("command.remote_pr_mutation"));
        for other in ["command.deny", "secret.found", "policy", ""] {
            assert!(!super::is_github_change_rule(other), "{other}");
        }
    }
}
