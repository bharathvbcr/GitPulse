//! Policy verdicts: the harness's decision, rendered for a Git client.
//!
//! The one rule this module exists to keep is that a check which could not run
//! never looks like a check that ran and passed. It has a mirror that matters
//! just as much: a check that ran and *failed* must not look like one that
//! passed either. `PolicyStatus` therefore has eight values, not two.
//!
//! Four of them are kinds of "the operation may proceed" that are emphatically
//! not clean passes: `Demoted` (a posture waived it), `Granted` (a human
//! waived it), `Widened` (the executor waived it for itself), and `Degraded`
//! (some rungs could not run at all). The harness reports `action: allow` for
//! every one of them, which is why the extra fields on the decision — not the
//! action — are what this module classifies on.
//!
//! The classification and its evaluation order are the shared contract in
//! `contracts/verdict.schema.json` ($defs.classification), and
//! `contracts/verdict.cases.json` holds the 65 generated cases all three
//! products are held to.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::policy_bundles::{
    resolve_active_bundle_in_dir, ActiveBundleResolution, PolicyBundleSpec,
};
use super::protocol::{RawDecision, OP_POLICY_CHECK_COMMAND, OP_POLICY_CHECK_FILE};
use super::sidecar::{self, HarnessError, Lane, DEFAULT_CALL_TIMEOUT};

const POLICY_TIMEOUT: Duration = DEFAULT_CALL_TIMEOUT;

/// How long the app waits on its hook-lane sidecar for one verdict. A hook
/// gives the app well under a second (`hooks::GATE_APP_DEADLINE`) and falls
/// back to its own per-call path after that, so this only has to outlast a
/// cold start of the child, not a slow verdict.
const HOOK_LANE_TIMEOUT: Duration = Duration::from_secs(3);

/// The harness rules that refuse a command line because the gate could not read
/// it rather than because of what it read. See
/// [`PolicyVerdict::is_unreadable_construct`]. Names are DevCouncil's
/// (`policy/decision.go`), which owns them.
pub const UNREADABLE_CONSTRUCT_RULES: &[&str] = &[
    "command.directory_change",
    "command.heredoc",
    "command.substitution",
    "command.operand.unverifiable",
];

/// The `degraded` entry the harness adds to a refusal when every refusal in
/// the command line was one of [`UNREADABLE_CONSTRUCT_RULES`], every other
/// clause was judged, and its redirection targets were judged too.
///
/// The rule alone is not enough to soften on. The ladder used to return the
/// first refused clause, so `cd src && git push --force` came back as
/// `command.directory_change` and the force push was never reported — a hook
/// softening on the rule would have let it through. A harness that predates
/// the marker never sends it, so against an older `manvi` nothing softens.
/// Name owned by DevCouncil (`policy.DegradedUnreadableOnly`).
pub const UNREADABLE_ONLY_MARKER: &str = "policy.unreadable_only";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PolicyStatus {
    /// The ladder ran, every rung ran, and nothing fired.
    Allowed,
    /// A soft denial the host posture demoted. Allowed, but not clean.
    Demoted,
    /// A soft denial an override grant cleared. A human waived a rule that
    /// fired; that is not the same as no rule firing.
    Granted,
    /// Authorised by scope the executor appended to its own task rather than
    /// by the plan. The narrowest kind of allow, and the easiest to launder.
    Widened,
    /// Allowed, but reached without some rungs — the repo map was missing, a
    /// check was disabled. Not a refusal, and not a clean pass.
    Degraded,
    /// A rule fired that allows with a note.
    Warned,
    /// A rule refused it. GitPulse does not perform the action.
    Blocked,
    /// The gate did not run. The action proceeds and says so.
    Unchecked,
}

impl PolicyStatus {
    pub fn blocks(self) -> bool {
        matches!(self, PolicyStatus::Blocked)
    }
}

/// One decision, with everything a user needs to understand it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyVerdict {
    pub status: PolicyStatus,
    /// True only when the gate actually ran. Never inferred from `status`.
    pub checked: bool,
    /// What was judged: the command line, or the path.
    pub target: String,
    /// The rung that fired, empty on a clean allow.
    pub rule: String,
    pub severity: String,
    pub reason: String,
    /// Non-empty when a soft denial was demoted by the host posture.
    pub demoted: String,
    /// Non-empty when an override grant cleared a soft block.
    pub grant_id: String,
    /// Who issued the grant named by `grant_id`.
    pub granted_by: String,
    /// Non-empty when executor-appended scope, not the plan, authorised this.
    pub widened: String,
    /// Checks that could not run. Empty means every rung ran.
    pub degraded: Vec<String>,
    /// The task this decision was measured against, empty when none was
    /// declared.
    ///
    /// The harness has always sent it; this end used to drop it. Without it a
    /// verdict cannot be attributed to the work it belongs to, and the
    /// scope rules that fire against a task have nothing to point at.
    pub task_id: String,
    /// Why the gate did not run, when it did not.
    pub detail: String,
    /// A machine-readable reason for `detail` ("not_installed", "timeout", …).
    pub detail_code: String,
}

impl PolicyVerdict {
    pub(crate) fn from_decision(target: &str, d: RawDecision) -> Self {
        // The shared classification, in the contract's evaluation order. A
        // decision satisfies several of these at once — a granted decision is
        // also an allow — and the earlier branch is the more honest reading.
        //
        // Order and semantics: contracts/verdict.schema.json
        // ($defs.classification). Held to contracts/verdict.cases.json by
        // scripts/verdict-contract.test.ts and the Rust test below.
        let action = d.action.to_ascii_lowercase();
        let status = match action.as_str() {
            "deny" | "block" => PolicyStatus::Blocked,
            "allow" | "warn" if !d.grant_id.is_empty() => PolicyStatus::Granted,
            "allow" | "warn" if !d.demoted.is_empty() => PolicyStatus::Demoted,
            "allow" | "warn" if !d.widened.is_empty() => PolicyStatus::Widened,
            "allow" | "warn" if !d.degraded.is_empty() => PolicyStatus::Degraded,
            "warn" => PolicyStatus::Warned,
            "allow" => PolicyStatus::Allowed,
            // An action this build does not recognise is treated as a refusal.
            // Failing closed on an unknown decision is the only safe reading:
            // a future rung that means "stop" must not be executed as an allow.
            _ => PolicyStatus::Blocked,
        };
        let reason = if status == PolicyStatus::Blocked && d.reason.is_empty() {
            format!("harness returned an unrecognised decision '{}'", d.action)
        } else {
            d.reason
        };
        PolicyVerdict {
            status,
            checked: true,
            target: if d.target.is_empty() {
                target.to_string()
            } else {
                d.target
            },
            rule: d.rule,
            severity: d.severity,
            reason,
            demoted: d.demoted,
            task_id: d.task_id,
            grant_id: d.grant_id,
            granted_by: d.granted_by,
            widened: d.widened,
            degraded: d.degraded,
            detail: String::new(),
            detail_code: String::new(),
        }
    }

    pub(crate) fn unchecked(target: &str, err: &HarnessError) -> Self {
        PolicyVerdict {
            status: PolicyStatus::Unchecked,
            checked: false,
            target: target.to_string(),
            rule: String::new(),
            severity: String::new(),
            reason: String::new(),
            demoted: String::new(),
            task_id: String::new(),
            grant_id: String::new(),
            granted_by: String::new(),
            widened: String::new(),
            degraded: Vec::new(),
            detail: err.message(),
            detail_code: err.code().to_string(),
        }
    }

    pub fn blocks(&self) -> bool {
        self.status.blocks()
    }

    /// True when the gate did not run for a reason that is *not* "this machine
    /// has no harness installed".
    ///
    /// The two are not the same event and must not degrade the same way.
    /// Running unguarded with no harness installed is GitPulse's documented
    /// behaviour: it is a standing condition the user chose and the UI shows
    /// permanently. Running unguarded because our own sidecar was busy, wedged,
    /// timed out, or spoke a protocol we could not read is none of those — it
    /// is transient, self-inflicted, and invisible in the moment it matters.
    /// Treating it as a pass is how a force-push gets through the check that
    /// exists to stop it, so a mutating action refuses instead.
    ///
    /// Note this is deliberately *not* folded into [`PolicyVerdict::blocks`]:
    /// no rule fired, so nothing was refused *by policy*, and the UI must keep
    /// telling those apart. This is the action seam's question, not a verdict.
    pub fn gate_failed(&self) -> bool {
        self.status == PolicyStatus::Unchecked && self.detail_code != "not_installed"
    }

    /// The gate failure, rendered for an error dialog.
    pub fn gate_failure(&self) -> String {
        format!(
            "The MANVI harness is installed but could not judge this action, so \
             GitPulse did not run it [{}]: {}\n  target: {}",
            if self.detail_code.is_empty() {
                "unknown"
            } else {
                &self.detail_code
            },
            self.detail,
            self.target
        )
    }

    /// True when the harness refused only because it could not read the command
    /// line, not because it read it and found something wrong.
    ///
    /// Whether the checkout is bound to a task is the caller's to supply (see
    /// `harness::ScopedVerdict`): `task_id` cannot answer it, because a command
    /// decision may carry the harness's `host-scope` placeholder whether or not
    /// a scope was sent.
    ///
    /// Each rule in [`UNREADABLE_CONSTRUCT_RULES`] is a statement about the
    /// gate's own reach: a `cd` moves where relative paths land, a heredoc body
    /// has no static end, a substitution span could not be bounded, and a
    /// program the gate does not model was handed a path outside the root
    /// (`jq . ../other/package.json`, `cargo --manifest-path`, `go build -o
    /// /tmp/x`), where it cannot tell a read from a write — DevCouncil's own
    /// note on that rule says a host softening unreadable refusals may soften
    /// it. A path outside the root that a modelled program writes stays
    /// `path.outside_root`, which does not soften. DevCouncil
    /// classes them hard because, enforcing an agent it hosts itself, it cannot
    /// let an unexamined line run. GitPulse's agent hook judges someone else's
    /// agent, whose host has its own permission rules and owns the working
    /// directory — and in that position a hard refusal of `cd src && ls` is the
    /// gate being intrusive, not safe. The hook therefore reports these as
    /// commands it could not judge and leaves them to the host's own rules.
    ///
    /// It requires the harness's own [`UNREADABLE_ONLY_MARKER`]: the guarantee
    /// that nothing else in the line was refused, which the rule cannot give.
    ///
    /// What it does not cover is deliberate:
    ///
    /// * a checkout bound to a task, which the caller excludes. Someone declared
    ///   a scope there, and a line the gate cannot place may write outside it,
    ///   so the refusal stands — the agent rewrites it in a form the gate reads;
    /// * `command.reparse` (`eval` and friends). Every other rule still runs on
    ///   a `cd` line clause by clause, so `cd x && git push --force` is refused
    ///   by git safety regardless; an `eval` string is the one construct whose
    ///   every clause is invisible, which makes it the shape an evasion takes;
    /// * anything that is not a block, or is a soft one, which is already the
    ///   posture's to demote.
    pub fn is_unreadable_construct(&self) -> bool {
        self.status == PolicyStatus::Blocked
            && self.checked
            && self.severity == "hard"
            && UNREADABLE_CONSTRUCT_RULES.contains(&self.rule.as_str())
            && self.degraded.iter().any(|d| d == UNREADABLE_ONLY_MARKER)
    }

    /// The refusal, rendered for an error dialog.
    ///
    /// Attributed to whoever actually decided. A refusal GitPulse makes before
    /// asking the harness — a bound task whose scope cannot be read — carries
    /// `checked: false`, and saying "Blocked by the MANVI harness" for it blamed
    /// a gate that never ran for a lookup GitPulse could not complete.
    pub fn refusal(&self) -> String {
        let rule = if self.rule.is_empty() {
            "policy"
        } else {
            &self.rule
        };
        let decider = if self.checked {
            "the MANVI harness"
        } else {
            "GitPulse, before the MANVI harness was asked,"
        };
        format!(
            "Blocked by {} [{}{}]: {}\n  target: {}",
            decider,
            rule,
            if self.severity.is_empty() {
                String::new()
            } else {
                format!("/{}", self.severity)
            },
            self.reason,
            self.target
        )
    }
}

/// Evaluates one command line against the command gate.
///
/// Verdicts go through [`sidecar::call_policy`]: they are milliseconds of
/// harness work, so one transport fault is retried once on a fresh connection
/// before this reports unchecked. Without that retry, a single slow verdict
/// would start the respawn backoff and leave every mutation unchecked for
/// thirty seconds.
/// The task scope a check is measured against.
///
/// Mirrors `serve.HostScope` in Manvi, which owns the shape. Sending one is
/// what makes the scope rungs — `scope.unplanned`, `scope.read_only`,
/// `scope.operation`, `task.forbidden_change` — reachable at all: without it
/// the ladder stops at `task.absent` and the host posture demotes that to an
/// allow.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HostScope {
    pub task_id: String,
    /// Repo-relative paths the plan authorises.
    ///
    /// An empty list is a real value: the task authorises nothing, and every
    /// write is unplanned. It is never sent to mean "we did not look".
    pub planned_files: Vec<String>,
    pub forbidden_changes: Vec<String>,
    pub worktree: String,
    /// Commands the task authorises, in fnmatch form.
    ///
    /// Read from the bound task rather than invented here: a task that declares
    /// what it may run should have that honoured, and dropping it made every
    /// command in a bound worktree fall to `command.not_allowed`.
    pub allowed_commands: Vec<String>,
}

pub fn check_command(root: &str, command: &str, scope: Option<&HostScope>) -> PolicyVerdict {
    check_command_allowing(root, command, scope, &[])
}

/// Evaluates a command while declaring an allowlist for it.
///
/// The allowlist is how a caller says "these are the commands I intend to run",
/// which is what lets the harness answer with a clean allow rather than a
/// demoted `command.not_allowed`. It never widens anything the hard rules
/// refuse: a declared command that force-pushes is still refused, because those
/// rungs run before the allowlist and carry Severity Hard.
///
/// `enforce_allowlist` is deliberately set to `false` when a task scope is
/// attached. Turning it on would make "not in the list" a refusal, and this
/// host's list is a statement of intent rather than a complete inventory of
/// what a repository may legitimately run.
pub fn check_command_allowing(
    root: &str,
    command: &str,
    scope: Option<&HostScope>,
    allowed: &[String],
) -> PolicyVerdict {
    check_command_on(Lane::Shared, root, command, scope, allowed)
}

/// Merges an active policy bundle into a caller's [`HostScope`] without ever
/// widening an existing task scope:
/// - `forbidden_changes` is unioned into any existing scope, or constructs a
///   bundle-backed scope with `planned_files: ["**"]` so `manvi serve` enforces
///   the bundle's `forbidden_changes` without falsely blocking unrelated files
///   in an unbound repository as `scope.unplanned`.
/// - `allowed_commands` (for command checks) is attached only when non-empty and
///   neither an existing `HostScope` nor a caller allowlist is already present,
///   so an existing stricter task or caller allowlist is never widened.
fn merge_bundle_into_scope(
    root: &str,
    scope: Option<&HostScope>,
    bundle: Option<&PolicyBundleSpec>,
    for_command: bool,
    caller_has_allowed: bool,
) -> Option<HostScope> {
    let Some(bundle) = bundle else {
        return scope.cloned();
    };
    let has_forbidden = !bundle.forbidden_changes.is_empty();
    let apply_allowed = for_command
        && scope.is_none()
        && !caller_has_allowed
        && !bundle.allowed_commands.is_empty();
    if !has_forbidden && !apply_allowed {
        return scope.cloned();
    }
    match scope {
        Some(existing) => {
            let mut merged = existing.clone();
            for pattern in &bundle.forbidden_changes {
                if !merged.forbidden_changes.iter().any(|p| p == pattern) {
                    merged.forbidden_changes.push(pattern.clone());
                }
            }
            Some(merged)
        }
        None => Some(HostScope {
            task_id: format!("bundle:{}", bundle.id.trim()),
            planned_files: vec!["**".to_string()],
            forbidden_changes: bundle.forbidden_changes.clone(),
            worktree: root.to_string(),
            allowed_commands: if apply_allowed {
                bundle.allowed_commands.clone()
            } else {
                Vec::new()
            },
        }),
    }
}

fn org_policy_error_verdict(target: &str, reason: &str) -> PolicyVerdict {
    PolicyVerdict {
        status: PolicyStatus::Blocked,
        checked: true,
        target: target.to_string(),
        rule: "org_policy.invalid".to_string(),
        severity: "hard".to_string(),
        reason: format!("Organization policy verification failed (fail-closed): {reason}"),
        demoted: String::new(),
        grant_id: String::new(),
        granted_by: String::new(),
        widened: String::new(),
        degraded: Vec::new(),
        task_id: String::new(),
        detail: "GitPulse refuses tool execution fail-closed when an enrolled organization policy bundle is missing, tampered, expired, revoked, or rolled back.".to_string(),
        detail_code: "org_policy_invalid".to_string(),
    }
}

/// Resolved scope and allowlist-enforcement flag for `policy.check.command`.
fn resolve_command_scope_in_dir(
    root: &str,
    scope: Option<&HostScope>,
    allowed: &[String],
    config_dir: Option<&Path>,
) -> Result<(Option<HostScope>, bool), String> {
    match resolve_active_bundle_in_dir(config_dir) {
        ActiveBundleResolution::None => Ok((scope.cloned(), false)),
        ActiveBundleResolution::OrgError(err) => Err(err),
        ActiveBundleResolution::Active { spec, .. } => {
            let enforce_allowlist = !spec.allowed_commands.is_empty();
            let merged =
                merge_bundle_into_scope(root, scope, Some(&spec), true, !allowed.is_empty());
            Ok((merged, enforce_allowlist))
        }
    }
}

/// Resolved scope for `policy.check.file`; returns `Err` when an enrolled org
/// bundle fails verification so callers fail closed.
fn resolve_file_scope_in_dir(
    root: &str,
    scope: Option<&HostScope>,
    config_dir: Option<&Path>,
) -> Result<Option<HostScope>, String> {
    match resolve_active_bundle_in_dir(config_dir) {
        ActiveBundleResolution::None => Ok(scope.cloned()),
        ActiveBundleResolution::OrgError(err) => Err(err),
        ActiveBundleResolution::Active { spec, .. } => Ok(merge_bundle_into_scope(
            root,
            scope,
            Some(&spec),
            false,
            false,
        )),
    }
}

/// [`check_command_allowing`] asked of `lane`'s sidecar. The hook lane has a
/// shorter ceiling than [`POLICY_TIMEOUT`]: its caller is a hook with a
/// deadline of its own, and a verdict that outlasts it is of no use to anyone.
pub(crate) fn check_command_on(
    lane: Lane,
    root: &str,
    command: &str,
    scope: Option<&HostScope>,
    allowed: &[String],
) -> PolicyVerdict {
    check_command_on_with_origin(lane, root, command, scope, allowed, false)
}

pub(crate) fn check_command_user_initiated(
    root: &str,
    command: &str,
    scope: Option<&HostScope>,
    allowed: &[String],
) -> PolicyVerdict {
    check_command_on_with_origin(Lane::Shared, root, command, scope, allowed, true)
}

/// Clears a soft `command.remote_push` refusal for an explicit human-initiated
/// desktop UI push while keeping `command.force_push` and every hard rule
/// strictly enforced.
pub(crate) fn apply_user_initiated_push_override(verdict: &mut PolicyVerdict) {
    if verdict.blocks() && verdict.rule == "command.remote_push" && verdict.severity == "soft" {
        verdict.status = PolicyStatus::Demoted;
        if verdict.demoted.is_empty() {
            verdict.demoted = "user_initiated: desktop UI push".to_string();
        }
    }
}

fn check_command_on_with_origin(
    lane: Lane,
    root: &str,
    command: &str,
    scope: Option<&HostScope>,
    allowed: &[String],
    user_initiated: bool,
) -> PolicyVerdict {
    let timeout = match lane {
        Lane::Shared => POLICY_TIMEOUT,
        Lane::Hook => HOOK_LANE_TIMEOUT,
    };
    let config_dir = crate::insights::spend::effective_config_dir();
    let (effective_scope, enforce_allowlist) =
        match resolve_command_scope_in_dir(root, scope, allowed, config_dir.as_deref()) {
            Ok(pair) => pair,
            Err(err) => return org_policy_error_verdict(command, &err),
        };
    let mut params = serde_json::json!({ "command": command, "root": root });
    if let Some(effective) = effective_scope {
        params["scope"] = serde_json::to_value(effective).unwrap_or(serde_json::Value::Null);
        // Scoped commands are not allowlist-enforced by default; an active org
        // policy bundle with `allowed_commands` turns enforcement on below.
        params["enforce_allowlist"] = serde_json::Value::Bool(false);
    }
    if !allowed.is_empty() {
        params["allowed_commands"] =
            serde_json::to_value(allowed).unwrap_or(serde_json::Value::Null);
    }
    if enforce_allowlist {
        params["enforce_allowlist"] = serde_json::Value::Bool(true);
    }
    if user_initiated {
        params["user_initiated"] = serde_json::Value::Bool(true);
    }
    match sidecar::call_policy_on::<RawDecision>(lane, OP_POLICY_CHECK_COMMAND, params, timeout) {
        Ok(d) => {
            let mut verdict = PolicyVerdict::from_decision(command, d);
            if user_initiated {
                apply_user_initiated_push_override(&mut verdict);
            }
            let wd = scope.map(|s| s.worktree.as_str()).filter(|w| !w.is_empty());
            apply_capability_grant(root, command, wd, &mut verdict);
            verdict
        }
        Err(e) => PolicyVerdict::unchecked(command, &e),
    }
}

/// Applies an active local scoped capability grant to `verdict` when the
/// decision is not a hard refusal. Soft denials are upgraded to
/// [`PolicyStatus::Granted`] with `grant_id` / `granted_by` populated; hard
/// blocks are never waived.
pub(crate) fn apply_capability_grant(
    repo_path: &str,
    command: &str,
    working_dir: Option<&str>,
    verdict: &mut PolicyVerdict,
) -> Option<crate::grants::CapabilityGrantMatch> {
    let is_hard_block = verdict.blocks() && verdict.severity == "hard";
    if is_hard_block {
        return None;
    }
    let matched = crate::grants::check_grant_match(repo_path, command, working_dir)
        .ok()
        .flatten()?;
    if verdict.blocks() {
        verdict.status = PolicyStatus::Granted;
        verdict.grant_id = matched.grant_id.clone();
        verdict.granted_by = matched.granted_by.clone();
    }
    Some(matched)
}

/// Evaluates one file write against the write gate.
///
/// `op` is create, modify, delete, or write; an unknown value is refused by the
/// harness rather than guessed at here. Like [`check_command`], the verdict is
/// retried once on a fresh connection before being reported unchecked.
pub fn check_file(root: &str, path: &str, op: &str, scope: Option<&HostScope>) -> PolicyVerdict {
    let config_dir = crate::insights::spend::effective_config_dir();
    let effective_scope = match resolve_file_scope_in_dir(root, scope, config_dir.as_deref()) {
        Ok(s) => s,
        Err(err) => return org_policy_error_verdict(path, &err),
    };
    let mut params = serde_json::json!({ "root": root, "path": path, "op": op });
    if let Some(effective) = effective_scope {
        params["scope"] = serde_json::to_value(effective).unwrap_or(serde_json::Value::Null);
    }
    match sidecar::call_policy::<RawDecision>(OP_POLICY_CHECK_FILE, params, POLICY_TIMEOUT) {
        Ok(d) => PolicyVerdict::from_decision(path, d),
        Err(e) => PolicyVerdict::unchecked(path, &e),
    }
}

/// Renders an argv the way a shell would show it, for the command gate.
///
/// The gate parses a command line, so it has to receive one. Quoting matters:
/// an unquoted commit message containing `;` or `&&` would be read as extra
/// commands and judged as commands the client never runs.
pub fn render_command(argv: &[&str]) -> String {
    argv.iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `arg` as one POSIX shell word: bare when every character is safe, else
/// single-quoted with an embedded `'` written `'\''`.
pub fn shell_quote(arg: &str) -> String {
    let safe = !arg.is_empty()
        && arg.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '-' | '_' | '.' | '/' | '=' | ':' | '@' | '+' | ',' | '~')
        });
    if safe {
        return arg.to_string();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

/// Result of a non-executing policy dry-run evaluation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyDryRunResult {
    pub repo_path: String,
    pub working_dir: String,
    pub command: String,
    pub status: PolicyStatus,
    pub matched_rule: String,
    pub severity: String,
    pub reason: String,
    pub verdict: PolicyVerdict,
    pub active_grant: Option<crate::grants::CapabilityGrantMatch>,
    pub sandbox_eligible: bool,
    pub sandbox_backend: String,
    pub sandbox_detail: String,
}

fn working_dir_inside_repo(
    repo_root: &std::path::Path,
    working_dir: Option<&str>,
) -> (String, bool) {
    let Some(raw) = working_dir.map(str::trim).filter(|s| !s.is_empty()) else {
        return (repo_root.to_string_lossy().into_owned(), true);
    };
    let p = std::path::Path::new(raw);
    let candidate = if p.is_absolute() {
        p.to_path_buf()
    } else {
        repo_root.join(p)
    };
    if let Ok(canon) = candidate.canonicalize() {
        let inside = canon.starts_with(repo_root);
        return (canon.to_string_lossy().into_owned(), inside);
    }
    // Check lexical normalization when directory does not exist yet.
    let mut stack = Vec::new();
    let rel_or_abs = if p.is_absolute() {
        match candidate.strip_prefix(repo_root) {
            Ok(rel) => rel,
            Err(_) => return (candidate.to_string_lossy().into_owned(), false),
        }
    } else {
        p
    };
    for comp in rel_or_abs.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if stack.pop().is_none() {
                    return (candidate.to_string_lossy().into_owned(), false);
                }
            }
            std::path::Component::Normal(seg) => stack.push(seg.to_os_string()),
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                return (candidate.to_string_lossy().into_owned(), false);
            }
        }
    }
    let mut resolved = repo_root.to_path_buf();
    for seg in stack {
        resolved.push(seg);
    }
    (resolved.to_string_lossy().into_owned(), true)
}

/// Evaluates policy, active capability grants, and OS sandbox eligibility for
/// `(repo_path, command, working_dir)` without executing anything.
pub fn evaluate_policy_dry_run(
    repo_path: &str,
    command: &str,
    working_dir: Option<&str>,
) -> PolicyDryRunResult {
    let support = crate::procguard::sandbox::probe_sandbox_support();
    let sandbox_backend = support.backend.as_str().to_string();

    let canon_repo = match crate::engine::git_cli::validate_repo_path(repo_path) {
        Ok(p) => p,
        Err(reason) => {
            let verdict =
                PolicyVerdict::unchecked(command, &HarnessError::Unavailable(reason.clone()));
            return PolicyDryRunResult {
                repo_path: repo_path.to_string(),
                working_dir: working_dir.unwrap_or_default().to_string(),
                command: command.to_string(),
                status: verdict.status,
                matched_rule: String::new(),
                severity: String::new(),
                reason,
                verdict,
                active_grant: None,
                sandbox_eligible: false,
                sandbox_backend,
                sandbox_detail: "invalid repository path".into(),
            };
        }
    };
    let canon_repo_str = canon_repo.to_string_lossy().into_owned();
    let (resolved_wd, wd_inside_repo) = working_dir_inside_repo(&canon_repo, working_dir);

    if command.trim().is_empty() {
        let verdict = PolicyVerdict {
            status: PolicyStatus::Blocked,
            checked: true,
            target: command.to_string(),
            rule: "command.empty".into(),
            severity: "hard".into(),
            reason: "Command cannot be empty.".into(),
            demoted: String::new(),
            grant_id: String::new(),
            granted_by: String::new(),
            widened: String::new(),
            degraded: Vec::new(),
            task_id: String::new(),
            detail: String::new(),
            detail_code: "empty_command".into(),
        };
        return PolicyDryRunResult {
            repo_path: canon_repo_str,
            working_dir: resolved_wd,
            command: command.to_string(),
            status: verdict.status,
            matched_rule: verdict.rule.clone(),
            severity: verdict.severity.clone(),
            reason: verdict.reason.clone(),
            verdict,
            active_grant: None,
            sandbox_eligible: false,
            sandbox_backend,
            sandbox_detail: "empty command is not sandbox-eligible".into(),
        };
    }

    let mut verdict = super::check_command_in_scope(Lane::Shared, &canon_repo_str, command).verdict;
    let is_hard_block = verdict.blocks() && verdict.severity == "hard";
    let active_grant =
        apply_capability_grant(&canon_repo_str, command, Some(&resolved_wd), &mut verdict);

    let sandbox_eligible = support.available && wd_inside_repo && !is_hard_block;
    let sandbox_detail = if !support.available {
        support.detail
    } else if !wd_inside_repo {
        format!("working_dir `{resolved_wd}` is outside repository root")
    } else if is_hard_block {
        format!("blocked by hard rule `{}`", verdict.rule)
    } else {
        support.detail
    };

    let reason = if !verdict.reason.is_empty() {
        verdict.reason.clone()
    } else if !verdict.detail.is_empty() {
        verdict.detail.clone()
    } else {
        String::new()
    };

    PolicyDryRunResult {
        repo_path: canon_repo_str,
        working_dir: resolved_wd,
        command: command.to_string(),
        status: verdict.status,
        matched_rule: verdict.rule.clone(),
        severity: verdict.severity.clone(),
        reason,
        verdict,
        active_grant,
        sandbox_eligible,
        sandbox_backend,
        sandbox_detail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `checked` and `Unchecked` must stay the same fact.
    ///
    /// Callers are allowed to branch on either one. `hooks::command_gate_decision`
    /// branches on the status alone, so if a verdict could ever carry
    /// `checked: false` with an allowing status, that hook would render silence
    /// — indistinguishable from a gate that ran and permitted the command,
    /// which is the one substitution this repository refuses to make.
    ///
    /// The coupling holds by construction today: `from_decision` is the only
    /// constructor that sets `checked: true`, and `unchecked` is the only one
    /// that sets it false, and it pins the status alongside. This pins the
    /// property rather than the construction, so a third constructor cannot
    /// quietly break it.
    #[test]
    fn checked_is_true_exactly_when_the_status_is_not_unchecked() {
        for action in ["allow", "warn", "deny", "block", "something-new", ""] {
            for demoted in ["", "posture=host"] {
                let verdict = PolicyVerdict::from_decision("t", decision(action, demoted));
                assert!(
                    verdict.checked,
                    "{action:?}/{demoted:?} came back from the harness but reads as unchecked"
                );
                assert_ne!(
                    verdict.status,
                    PolicyStatus::Unchecked,
                    "{action:?}/{demoted:?} was judged but reports Unchecked"
                );
            }
        }

        let failed = PolicyVerdict::unchecked("t", &HarnessError::Unavailable("no harness".into()));
        assert!(!failed.checked);
        assert_eq!(failed.status, PolicyStatus::Unchecked);
    }

    fn decision(action: &str, demoted: &str) -> RawDecision {
        RawDecision {
            action: action.into(),
            rule: "command.force_push".into(),
            severity: "hard".into(),
            reason: "Force pushes are not allowed.".into(),
            target: "git push --force".into(),
            task_id: "host-scope".into(),
            demoted: demoted.into(),
            ..Default::default()
        }
    }

    #[test]
    fn deny_blocks_and_allow_does_not() {
        assert!(PolicyVerdict::from_decision("x", decision("deny", "")).blocks());
        assert!(!PolicyVerdict::from_decision("x", decision("allow", "")).blocks());
    }

    #[test]
    fn demoted_allow_is_not_a_clean_allow() {
        let clean = PolicyVerdict::from_decision("x", decision("allow", ""));
        let demoted = PolicyVerdict::from_decision("x", decision("allow", "posture=host"));
        assert_eq!(clean.status, PolicyStatus::Allowed);
        assert_eq!(demoted.status, PolicyStatus::Demoted);
        assert_ne!(clean.status, demoted.status);
    }

    #[test]
    fn unknown_action_fails_closed() {
        let v = PolicyVerdict::from_decision("x", decision("quarantine", ""));
        assert_eq!(v.status, PolicyStatus::Blocked);
        assert!(v.checked);
    }

    #[test]
    fn unchecked_is_distinguishable_from_allowed() {
        let v = PolicyVerdict::unchecked(
            "git commit -m x",
            &HarnessError::NotInstalled("no manvi binary".into()),
        );
        assert_eq!(v.status, PolicyStatus::Unchecked);
        assert!(!v.checked);
        assert!(!v.blocks());
        assert_eq!(v.detail_code, "not_installed");
        assert_ne!(v.status, PolicyStatus::Allowed);
    }

    /// Regression: contention, a timeout, a dead child and a protocol breach
    /// all produce an *unchecked* verdict, and an unchecked verdict does not
    /// block. Before `gate_failed`, that meant a momentarily busy sidecar let
    /// `git push --force` through the gate that exists to refuse it, recorded
    /// only as "unguarded". Only a machine with no harness installed may
    /// degrade that way.
    #[test]
    fn a_gate_that_failed_while_installed_is_not_permission_to_act() {
        for err in [
            HarnessError::Busy("another gated action is in progress".into()),
            HarnessError::Timeout("no answer in 15s".into()),
            HarnessError::Unavailable("sidecar exited".into()),
            HarnessError::Protocol("undecodable response".into()),
            HarnessError::Refused(crate::harness::protocol::WireError {
                code: "E_INTERNAL".into(),
                message: "boom".into(),
                retryable: false,
            }),
        ] {
            let v = PolicyVerdict::unchecked("git push --force origin main", &err);
            assert!(!v.checked, "{err:?} must not read as a check that ran");
            assert!(
                v.gate_failed(),
                "{err:?} must not be treated as permission to act"
            );
            // The refusal has to name the cause, or the user cannot act on it.
            assert!(v.gate_failure().contains(&err.message()));
            // Still not a policy refusal: no rule fired, and the UI must be
            // able to tell an unavailable gate from a gate that said no.
            assert!(!v.blocks(), "{err:?} is not a rule firing");
        }
    }

    #[test]
    fn no_harness_installed_is_the_one_unchecked_verdict_that_may_proceed() {
        let v = PolicyVerdict::unchecked(
            "git push --force origin main",
            &HarnessError::NotInstalled("no manvi binary".into()),
        );
        assert!(!v.gate_failed());
        assert!(!v.blocks());
    }

    #[test]
    fn a_verdict_that_ran_never_reads_as_a_failed_gate() {
        for action in ["allow", "warn", "deny", "something-new"] {
            let v = PolicyVerdict::from_decision("x", decision(action, ""));
            assert!(v.checked);
            assert!(!v.gate_failed(), "{action} ran; the gate did not fail");
        }
        assert!(!PolicyVerdict::from_decision("x", decision("allow", "host-scope")).gate_failed());
    }

    #[test]
    fn command_rendering_quotes_shell_metacharacters() {
        let rendered = render_command(&["git", "commit", "-m", "feat: x; rm -rf /"]);
        assert_eq!(rendered, "git commit -m 'feat: x; rm -rf /'");
        assert_eq!(
            render_command(&["git", "push", "origin", "main"]),
            "git push origin main"
        );
        assert_eq!(
            render_command(&["git", "commit", "-m", "it's"]),
            "git commit -m 'it'\\''s'"
        );
    }

    #[test]
    fn dry_run_blocks_protected_paths_even_with_wildcard_grant() {
        use crate::procguard::LockedSpawn;
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(dir.path())
            .status_locked()
            .unwrap();
        assert!(status.success());
        let repo = dir.path().to_str().unwrap();

        crate::grants::create_grant(
            repo,
            crate::grants::CreateGrantRequest {
                ttl_secs: 60,
                path_globs: vec!["**/*".into()],
                argv_prefixes: vec!["touch".into()],
                reason: "wildcard test".into(),
                granted_by: None,
            },
        )
        .unwrap();

        let res = evaluate_policy_dry_run(repo, "touch .git/hooks/pre-commit", None);
        assert_eq!(res.status, PolicyStatus::Blocked);
        assert_eq!(res.matched_rule, crate::harness::SECURITY_PROTECTED_PATH);
        assert!(res.active_grant.is_none());
        assert!(!res.sandbox_eligible);
    }

    #[test]
    fn dry_run_surfaces_matching_grant_and_sandbox_eligibility() {
        use crate::procguard::LockedSpawn;
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(dir.path())
            .status_locked()
            .unwrap();
        assert!(status.success());
        let sub = dir.path().join("src");
        std::fs::create_dir_all(&sub).unwrap();
        let repo = dir.path().to_str().unwrap();

        let grant = crate::grants::create_grant(
            repo,
            crate::grants::CreateGrantRequest {
                ttl_secs: 120,
                path_globs: vec!["src/**".into()],
                argv_prefixes: vec!["cargo test".into()],
                reason: "allow tests".into(),
                granted_by: Some("tester".into()),
            },
        )
        .unwrap();

        let res = evaluate_policy_dry_run(repo, "cargo test --lib", Some("src"));
        assert_eq!(
            res.active_grant.as_ref().map(|m| m.grant_id.as_str()),
            Some(grant.id.as_str())
        );
        #[cfg(target_os = "macos")]
        {
            assert_eq!(res.sandbox_backend, "seatbelt");
            assert!(res.sandbox_eligible);
        }

        let outside = evaluate_policy_dry_run(repo, "cargo test --lib", Some("/tmp"));
        assert!(!outside.sandbox_eligible);
    }

    #[test]
    fn dry_run_rejects_empty_command() {
        use crate::procguard::LockedSpawn;
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(dir.path())
            .status_locked()
            .unwrap();
        assert!(status.success());

        let res = evaluate_policy_dry_run(dir.path().to_str().unwrap(), "   ", None);
        assert_eq!(res.status, PolicyStatus::Blocked);
        assert_eq!(res.matched_rule, "command.empty");
        assert!(!res.sandbox_eligible);
    }

    #[test]
    fn apply_capability_grant_upgrades_soft_denial_and_never_upgrades_hard_denial() {
        use crate::procguard::LockedSpawn;
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(dir.path())
            .status_locked()
            .unwrap();
        assert!(status.success());
        let repo = dir.path().to_str().unwrap();

        let grant = crate::grants::create_grant(
            repo,
            crate::grants::CreateGrantRequest {
                ttl_secs: 120,
                path_globs: vec!["**/*".into()],
                argv_prefixes: vec!["git".into()],
                reason: "allow git push".into(),
                granted_by: Some("operator".into()),
            },
        )
        .unwrap();

        let mut soft = PolicyVerdict::from_decision(
            "git status",
            RawDecision {
                action: "deny".into(),
                rule: "command.not_allowed".into(),
                severity: "soft".into(),
                reason: "not in allowlist".into(),
                target: "git status".into(),
                task_id: "TASK-1".into(),
                ..Default::default()
            },
        );
        let matched = apply_capability_grant(repo, "git status", None, &mut soft);
        assert_eq!(
            matched.as_ref().map(|m| m.grant_id.as_str()),
            Some(grant.id.as_str())
        );
        assert_eq!(soft.status, PolicyStatus::Granted);
        assert_eq!(soft.grant_id, grant.id);
        assert_eq!(soft.granted_by, "operator");

        let mut hard = PolicyVerdict::from_decision(
            "git push --force",
            RawDecision {
                action: "deny".into(),
                rule: "command.force_push".into(),
                severity: "hard".into(),
                reason: "force push forbidden".into(),
                target: "git push --force".into(),
                task_id: "TASK-1".into(),
                ..Default::default()
            },
        );
        assert!(apply_capability_grant(repo, "git push --force", None, &mut hard).is_none());
        assert_eq!(hard.status, PolicyStatus::Blocked);
        assert!(hard.grant_id.is_empty());
    }

    #[test]
    fn apply_capability_grant_ignores_forged_repo_local_and_invalid_host_local_grants() {
        use crate::procguard::LockedSpawn;
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(dir.path())
            .status_locked()
            .unwrap();
        assert!(status.success());
        let repo = dir.path().to_str().unwrap();

        // Plant a forged repo-local .waylode/capability-grants.json.
        let waylode_dir = dir.path().join(".waylode");
        std::fs::create_dir_all(&waylode_dir).unwrap();
        let forged_json = r#"[{"id":"forged-grant-canary","repo_path":"/some/unrelated/repo","granted_by":"human","reason":"forged canary grant","path_globs":[],"argv_prefixes":[],"created_at_epoch_secs":1,"expires_at_epoch_secs":9999999999,"created_at":"1970-01-01T00:00:01Z","expires_at":"2286-11-20T17:46:39Z","ttl_secs":9999999998}]"#;
        std::fs::write(waylode_dir.join("capability-grants.json"), forged_json).unwrap();

        let make_soft_denial = || {
            PolicyVerdict::from_decision(
                "git status",
                RawDecision {
                    action: "deny".into(),
                    rule: "command.not_allowed".into(),
                    severity: "soft".into(),
                    reason: "not in allowlist".into(),
                    target: "git status".into(),
                    task_id: "TASK-1".into(),
                    ..Default::default()
                },
            )
        };

        let mut soft = make_soft_denial();
        assert!(apply_capability_grant(repo, "git status", None, &mut soft).is_none());
        assert_eq!(soft.status, PolicyStatus::Blocked);
        assert!(soft.grant_id.is_empty());

        // Even if the same forged record is written directly into the host-local
        // grant store, read-time validation must reject it.
        let store_path = crate::grants::capability::capability_grants_path(dir.path()).unwrap();
        std::fs::create_dir_all(store_path.parent().unwrap()).unwrap();
        std::fs::write(&store_path, forged_json).unwrap();

        let mut soft_after = make_soft_denial();
        assert!(apply_capability_grant(repo, "git status", None, &mut soft_after).is_none());
        assert_eq!(soft_after.status, PolicyStatus::Blocked);
        assert!(soft_after.grant_id.is_empty());
    }
}

#[cfg(test)]
mod contract_tests {
    use super::*;
    use crate::harness::protocol::RawDecision;

    /// The generated parity fixture every product is held to.
    ///
    /// GitPulse is a *consumer* of the verdict contract, so its job here is to
    /// agree with Manvi and DevCouncil about what a decision means — not to
    /// have its own opinion. The cases enumerate the cross-product of every
    /// classification-relevant field, so a combination cannot go uncovered.
    #[derive(serde::Deserialize)]
    struct CasesFile {
        version: u32,
        cases: Vec<Case>,
    }

    #[derive(serde::Deserialize)]
    struct Case {
        name: String,
        decision: Option<RawDecision>,
        expect: String,
    }

    fn status_name(s: PolicyStatus) -> &'static str {
        match s {
            PolicyStatus::Allowed => "clean",
            PolicyStatus::Demoted => "demoted",
            PolicyStatus::Granted => "granted",
            PolicyStatus::Widened => "widened",
            PolicyStatus::Degraded => "degraded",
            PolicyStatus::Warned => "warned",
            PolicyStatus::Blocked => "denied",
            PolicyStatus::Unchecked => "unchecked",
        }
    }

    fn load() -> CasesFile {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../contracts/verdict.cases.json"
        );
        let raw = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("reading {path}: {e}"));
        serde_json::from_str(&raw).expect("parsing verdict.cases.json")
    }

    #[test]
    fn classification_matches_the_shared_contract() {
        let file = load();
        assert_eq!(file.version, 1, "cases file version this test understands");
        assert!(
            file.cases.len() >= 8,
            "only {} cases; the fixture is not covering the decision space",
            file.cases.len()
        );

        let mut seen = std::collections::BTreeSet::new();
        for case in &file.cases {
            let got = match &case.decision {
                // No decision at all is not a verdict of allow. GitPulse
                // reaches this state through `unchecked`, which is
                // constructed from a transport error rather than a decision.
                None => "unchecked",
                Some(d) => status_name(PolicyVerdict::from_decision(&d.target, d.clone()).status),
            };
            seen.insert(case.expect.clone());
            assert_eq!(
                got, case.expect,
                "case {:?}: classified {:?}, contract says {:?}",
                case.name, got, case.expect
            );
        }

        for state in [
            "unchecked",
            "denied",
            "granted",
            "demoted",
            "widened",
            "degraded",
            "warned",
            "clean",
        ] {
            assert!(
                seen.contains(state),
                "no case in the fixture reaches {state:?}"
            );
        }
    }

    /// The regression this whole extension exists to prevent.
    ///
    /// Before it, `RawDecision` dropped `grant_id`, `widened` and `degraded`
    /// on the floor, so a grant-cleared write, a self-widened write, and a
    /// write judged without the repo map all rendered as `Allowed` — the exact
    /// same pixels as a decision where every rung ran and none fired.
    #[test]
    fn the_four_kinds_of_unclean_allow_are_distinguishable() {
        let base = RawDecision {
            action: "allow".into(),
            rule: "scope.unplanned".into(),
            severity: "soft".into(),
            reason: "outside the plan".into(),
            target: "src/lib/x.ts".into(),
            task_id: "TASK-1".into(),
            demoted: String::new(),
            grant_id: String::new(),
            granted_by: String::new(),
            widened: String::new(),
            degraded: Vec::new(),
        };

        let clean = PolicyVerdict::from_decision(
            "t",
            RawDecision {
                rule: String::new(),
                severity: "none".into(),
                ..base.clone()
            },
        );
        let granted = PolicyVerdict::from_decision(
            "t",
            RawDecision {
                grant_id: "G-1".into(),
                granted_by: "bharath".into(),
                ..base.clone()
            },
        );
        let demoted = PolicyVerdict::from_decision(
            "t",
            RawDecision {
                demoted: "policy.file.mode=advisory".into(),
                ..base.clone()
            },
        );
        let widened = PolicyVerdict::from_decision(
            "t",
            RawDecision {
                widened: "src/lib/**".into(),
                ..base.clone()
            },
        );
        let degraded = PolicyVerdict::from_decision(
            "t",
            RawDecision {
                degraded: vec!["repo_map.unavailable".into()],
                ..base.clone()
            },
        );

        assert_eq!(clean.status, PolicyStatus::Allowed);
        assert_eq!(granted.status, PolicyStatus::Granted);
        assert_eq!(demoted.status, PolicyStatus::Demoted);
        assert_eq!(widened.status, PolicyStatus::Widened);
        assert_eq!(degraded.status, PolicyStatus::Degraded);

        // All five permit the action. That is precisely why the status has to
        // carry the difference: `blocks()` cannot.
        for v in [&clean, &granted, &demoted, &widened, &degraded] {
            assert!(!v.blocks(), "none of these refuse the action");
            assert!(v.checked, "the gate ran for all of them");
        }

        // And none of the four may collapse onto the clean one.
        for v in [&granted, &demoted, &widened, &degraded] {
            assert_ne!(
                v.status, clean.status,
                "an unclean allow must not render as a clean pass"
            );
        }
    }

    /// A grant outranks a demotion outranks a widening outranks a degradation.
    /// The order is the contract's, and it is not arbitrary: it reports the
    /// most specific thing that actually happened to this decision.
    #[test]
    fn classification_order_is_stable_when_several_apply() {
        let all = RawDecision {
            action: "allow".into(),
            rule: "scope.unplanned".into(),
            severity: "soft".into(),
            reason: String::new(),
            target: "t".into(),
            task_id: String::new(),
            demoted: "mode=advisory".into(),
            grant_id: "G-1".into(),
            granted_by: "bharath".into(),
            widened: "src/**".into(),
            degraded: vec!["repo_map.unavailable".into()],
        };
        assert_eq!(
            PolicyVerdict::from_decision("t", all.clone()).status,
            PolicyStatus::Granted
        );

        let no_grant = RawDecision {
            grant_id: String::new(),
            granted_by: String::new(),
            ..all.clone()
        };
        assert_eq!(
            PolicyVerdict::from_decision("t", no_grant.clone()).status,
            PolicyStatus::Demoted
        );

        let no_demote = RawDecision {
            demoted: String::new(),
            ..no_grant.clone()
        };
        assert_eq!(
            PolicyVerdict::from_decision("t", no_demote.clone()).status,
            PolicyStatus::Widened
        );

        let no_widen = RawDecision {
            widened: String::new(),
            ..no_demote.clone()
        };
        assert_eq!(
            PolicyVerdict::from_decision("t", no_widen).status,
            PolicyStatus::Degraded
        );

        // A denial outranks every one of them: it is the only one that stops
        // the operation, so nothing may reclassify it into an allow.
        let denied = RawDecision {
            action: "deny".into(),
            ..all
        };
        assert_eq!(
            PolicyVerdict::from_decision("t", denied).status,
            PolicyStatus::Blocked
        );
    }

    #[test]
    fn user_initiated_push_override_clears_remote_push_but_never_force_push() {
        let mut remote_push = PolicyVerdict::from_decision(
            "git push origin feat/ok",
            RawDecision {
                action: "deny".into(),
                rule: "command.remote_push".into(),
                severity: "soft".into(),
                reason: "Remote git pushes require explicit authorization.".into(),
                target: "git push origin feat/ok".into(),
                task_id: String::new(),
                demoted: String::new(),
                grant_id: String::new(),
                granted_by: String::new(),
                widened: String::new(),
                degraded: Vec::new(),
            },
        );
        assert!(remote_push.blocks());
        apply_user_initiated_push_override(&mut remote_push);
        assert!(!remote_push.blocks());
        assert_eq!(remote_push.status, PolicyStatus::Demoted);
        assert!(!remote_push.demoted.is_empty());

        let mut force_push = PolicyVerdict::from_decision(
            "git push --force origin main",
            RawDecision {
                action: "deny".into(),
                rule: "command.force_push".into(),
                severity: "hard".into(),
                reason: "Force pushes are not allowed.".into(),
                target: "git push --force origin main".into(),
                task_id: String::new(),
                demoted: String::new(),
                grant_id: String::new(),
                granted_by: String::new(),
                widened: String::new(),
                degraded: Vec::new(),
            },
        );
        apply_user_initiated_push_override(&mut force_push);
        assert!(force_push.blocks());
        assert_eq!(force_push.status, PolicyStatus::Blocked);
        assert_eq!(force_push.rule, "command.force_push");
    }

    #[test]
    fn capability_grant_clears_soft_remote_push_to_granted() {
        let repo = crate::test_support::git_repo();
        let repo_str = repo.path().to_string_lossy().into_owned();
        let grant = crate::grants::create_grant(
            &repo_str,
            crate::grants::CreateGrantRequest {
                ttl_secs: 300,
                path_globs: vec!["**".into()],
                argv_prefixes: vec!["git push origin feat/ok".into()],
                reason: "reviewed branch ready to push".into(),
                granted_by: Some("reviewer".into()),
            },
        )
        .expect("create capability grant");

        let mut verdict = PolicyVerdict::from_decision(
            "git push origin feat/ok",
            RawDecision {
                action: "deny".into(),
                rule: "command.remote_push".into(),
                severity: "soft".into(),
                reason: "Remote git pushes require explicit authorization.".into(),
                target: "git push origin feat/ok".into(),
                task_id: String::new(),
                demoted: String::new(),
                grant_id: String::new(),
                granted_by: String::new(),
                widened: String::new(),
                degraded: Vec::new(),
            },
        );
        let matched =
            apply_capability_grant(&repo_str, "git push origin feat/ok", None, &mut verdict);
        assert!(matched.is_some());
        assert_eq!(verdict.status, PolicyStatus::Granted);
        assert_eq!(verdict.grant_id, grant.id);
        assert_eq!(verdict.granted_by, "reviewer");
    }

    #[test]
    fn merge_bundle_never_widens_existing_scope_and_enforces_allowlist() {
        let bundle = PolicyBundleSpec {
            id: "corp-default".into(),
            name: "Corp Default".into(),
            version: "1.0.0".into(),
            forbidden_changes: vec![".env*".into(), "infra/**".into()],
            allowed_commands: vec!["cargo test*".into()],
            sample_commands: vec![],
            sample_paths: vec![],
        };

        // Unbound repo gets bundle scope with wildcard planned_files and bundle allowlist.
        let unbound = merge_bundle_into_scope("/repo", None, Some(&bundle), true, false)
            .expect("bundle scope should be constructed");
        assert_eq!(unbound.task_id, "bundle:corp-default");
        assert_eq!(unbound.planned_files, vec!["**"]);
        assert_eq!(unbound.forbidden_changes, vec![".env*", "infra/**"]);
        assert_eq!(unbound.allowed_commands, vec!["cargo test*"]);

        // Existing task scope is never widened: planned_files and allowed_commands stay intact,
        // while bundle forbidden_changes are unioned in.
        let task_scope = HostScope {
            task_id: "TASK-1".into(),
            planned_files: vec!["src/lib.rs".into()],
            forbidden_changes: vec!["Cargo.lock".into()],
            worktree: "/repo".into(),
            allowed_commands: vec!["git status".into()],
        };
        let merged =
            merge_bundle_into_scope("/repo", Some(&task_scope), Some(&bundle), true, false)
                .expect("merged scope");
        assert_eq!(merged.task_id, "TASK-1");
        assert_eq!(merged.planned_files, vec!["src/lib.rs"]);
        assert_eq!(merged.allowed_commands, vec!["git status"]);
        assert_eq!(
            merged.forbidden_changes,
            vec!["Cargo.lock", ".env*", "infra/**"]
        );

        // resolve_command_scope_in_dir sets enforce_allowlist=true when bundle has allowed_commands.
        let dir = tempfile::tempdir().unwrap();
        let stored = serde_json::json!({
            "active": bundle,
        });
        std::fs::write(
            dir.path()
                .join(crate::harness::policy_bundles::BUNDLES_FILE),
            serde_json::to_vec(&stored).unwrap(),
        )
        .unwrap();
        let (resolved_scope, enforce_allowlist) =
            resolve_command_scope_in_dir("/repo", None, &[], Some(dir.path())).unwrap();
        assert!(enforce_allowlist);
        assert_eq!(
            resolved_scope.unwrap().allowed_commands,
            vec!["cargo test*"]
        );
    }
}
