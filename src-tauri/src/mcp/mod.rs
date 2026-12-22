// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! MCP protocol surface for `gitpulse-mcp`.
//!
//! Speaks [MCP 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28)
//! as the modern era: every request carries protocol version and client
//! capabilities in `_meta`, `server/discover` is mandatory, and list results are
//! cacheable and paginated. Also answers the legacy `initialize` handshake so a
//! client still on 2024-11-05 / 2025-11-25 can connect — which the versioning
//! spec permits explicitly: *"An `initialize` request selects legacy semantics,
//! scoped to the stdio process."* That scoping is what [`Era`] is, and it is why
//! it latches rather than being recomputed per request.
//!
//! Four capabilities are declared and all four are answered: `tools`,
//! `resources`, `prompts`, `completions`. The method set is taken from the
//! canonical schema for this revision, which is also why there is no `ping` and
//! no `logging/setLevel` in the modern era — neither exists in 2026-07-28.
//!
//! Read tools (`readOnlyHint: true`) never write git or task state. Writes are
//! restricted to the task-board tools (`waylode_add_task`, `waylode_import_tasks`,
//! `waylode_complete_task`, `waylode_delete_task`, `waylode_merge_tasks`) and
//! the worktree engine & coordination tools (`waylode_worktree_create`,
//! `waylode_worktree_switch`, `waylode_worktree_isolate`,
//! `waylode_worktree_overlay_sync`, `waylode_worktree_claim`,
//! `waylode_worktree_release`, `waylode_worktree_send_message`,
//! `waylode_worktree_prune`, `waylode_worktree_merge`),
//! all behind the repository trust gate (`repository_trust::require`) and
//! `harness::guard_command` (for git mutations). Four tools act on the running
//! app over its single-instance mailbox: `waylode_browser_open` opens a
//! Browser session on a loopback URL in a trusted repository's dock, and
//! `waylode_terminal_spawn`, `waylode_terminal_open_file`, and
//! `waylode_terminal_send` drive Option A parent->child terminal sessions and
//! split file panes authenticated by `GITPULSE_SESSION_TOKEN`. Destructive tools (`waylode_delete_task`,
//! `waylode_merge_tasks`, `waylode_worktree_prune`, `waylode_worktree_merge`)
//! carry `destructiveHint: true`, and every writing tool is held to the explicit
//! allowlist in `no_advertised_tool_offers_an_ungated_mutation`.

pub mod a2a;
#[cfg(test)]
mod adversarial_deferral_tests;
#[cfg(test)]
mod adversarial_landed_round2_tests;
#[cfg(test)]
mod adversarial_landed_tests;
#[cfg(test)]
mod adversarial_probe_tests;
#[cfg(test)]
mod adversarial_tests;
mod budget;
pub mod complete;
pub mod devmap_parity;
#[cfg(test)]
mod git_argv_injection_tests;
#[cfg(test)]
mod handoff_tests;
pub(crate) mod handoff_tools;
pub mod inspector;
#[cfg(test)]
mod kickoff_placement_tests;
#[cfg(test)]
mod merge_conflicts_adv_tests;
#[cfg(test)]
mod merge_conflicts_tool_tests;
pub mod page;
pub mod prompts;
pub mod resources;
#[cfg(test)]
mod split_scope_tests;
#[cfg(test)]
mod tool_alias_tests;
// Unix-only: its fixtures are `git init`s and it runs the tools in-process.
#[cfg(all(test, unix))]
mod trust_sweep_tests;

/// Write tools that act on the host and never on a repository, so there is no
/// repository for a trust check to refuse. Each is a decision, and each must sit
/// behind a tool family the person turns on (checked in `trust_sweep_tests`):
/// without that gate an agent in an untrusted repository could drive the host
/// with nothing at all standing in the way. It lives here, not in that Unix-only
/// sweep, because the write-coverage test in `tests` reads it on every platform.
#[cfg(test)]
const REPOSITORY_INDEPENDENT_WRITES: &[(&str, &str)] = &[(
    "waylode_awake_session",
    "holds or releases this Mac's Keep Awake session; repo_path is documented as ignored, and the call is \
     refused until the person enables the `awake` family in tools.json",
)];
#[cfg(test)]
mod turn_checkpoints_tool_tests;
pub mod uri;
pub mod validate;
// Unix-only: its `devmap` stand-in is a shell script.
#[cfg(all(test, unix))]
mod worktree_seed_tests;

use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::insights::{self, McpToolInfo};
use crate::tasks::file_tasks as ft;
use crate::workbench::intake;
pub use a2a::{
    effective_call_budget_ms, CALL_BUDGET_ENV, DEFAULT_CALL_BUDGET_MS, LEGACY_CALL_BUDGET_ENV,
    MAX_WAIT_CALLS, MAX_WAIT_TIMEOUT_MS,
};
use validate::{tool_args, Spec, ToolArgs};

/// Runs `read`, which resolves the calling session from the process environment, so that no
/// other test is binding that environment while it does.
///
/// A handler learns who is calling from `WAYLODE_SESSION_ID` and its siblings, after the policy
/// guard in front of it has run. In tests the guard takes the environment lock and releases it
/// again before the handler reads, so a test that binds a foreign session for a moment could land
/// in that gap and be read as the caller. Every caller-identity read goes through here, which in
/// tests holds the same (reentrant) lock for the read: a test that binds the caller itself is
/// unaffected, and every other test's handler waits out a binding instead of seeing it. A build
/// outside tests has no such lock and reads the environment once, as before.
pub(crate) fn read_caller_env<T>(read: impl FnOnce() -> T) -> T {
    #[cfg(test)]
    let _serial = crate::test_support::env::env_serial();
    read()
}

/// MCP 2.0 / 2026-07-28. The only modern version this build speaks.
pub const PROTOCOL_VERSION: &str = "2026-07-28";
pub const SERVER_NAME: &str = "waylode-mcp";

/// Opt-in environment flag to advertise deprecated `gitpulse_*` tool aliases
/// and `gitpulse_*` prompt aliases in `tools/list` / `prompts/list`.
pub const EXPOSE_LEGACY_ENV: &str = "WAYLODE_MCP_EXPOSE_LEGACY";
/// Legacy spelling for [`EXPOSE_LEGACY_ENV`].
pub const LEGACY_EXPOSE_LEGACY_ENV: &str = "GITPULSE_MCP_EXPOSE_LEGACY";

/// Opt-in environment flag to suppress the 11 embedded `devmap_*` tools when
/// standalone `devmap mcp` is loaded alongside `waylode-mcp`.
pub const NO_DEVMAP_ENV: &str = "WAYLODE_MCP_NO_DEVMAP";
/// Legacy spelling for [`NO_DEVMAP_ENV`].
pub const LEGACY_NO_DEVMAP_ENV: &str = "GITPULSE_MCP_NO_DEVMAP";

pub(crate) fn expose_legacy_aliases() -> bool {
    crate::env_compat::is_truthy_compat(EXPOSE_LEGACY_ENV, LEGACY_EXPOSE_LEGACY_ENV)
}

pub(crate) fn suppress_devmap_tools() -> bool {
    crate::env_compat::is_truthy_compat(NO_DEVMAP_ENV, LEGACY_NO_DEVMAP_ENV)
}

/// Legacy handshake-based revisions this binary still answers, newest first.
/// The first is what an `initialize` for any version not listed here is answered
/// with: the lifecycle spec says the server "MUST respond with another protocol
/// version it supports. This SHOULD be the *latest* version supported by the
/// server", and it is the client's job to disconnect if it cannot use it.
pub const LEGACY_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// Largest single JSON-RPC message, in either direction, matching the harness
/// sidecar's frame cap. The one owner of the figure: the transport refuses to
/// read or write a line past it, and every result budget (tool results, ledger
/// pages, resource documents) is derived from it, so they cannot drift apart.
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

const TOOLS_TTL_MS: u64 = 3_600_000;
const DISCOVER_TTL_MS: u64 = 3_600_000;
/// Prompts and templates are compiled in, so they are as cacheable as the tool
/// list. The server-document list is too — it names documents, not their
/// contents, and `resources/read` is where freshness matters.
const LIST_TTL_MS: u64 = 3_600_000;

/// Ledger events returned when a caller does not say. Also the number the
/// `ledger` resource facet reads, so the tool and the document agree.
pub const LEDGER_DEFAULT_LIMIT: u32 = 50;
/// Ceiling on `waylode_ledger_events`. Without one, `limit: 4294967295`
/// materialises the entire ledger into a single stdio write.
pub const LEDGER_MAX_LIMIT: u32 = 1_000;
/// Longest value accepted for a `waylode_ledger_events` filter. The widest
/// column a filter compares is the object, which the ledger caps well below
/// this, so a longer value could never match a stored row.
pub const LEDGER_FILTER_MAX_BYTES: usize = 4_096;
/// Ceiling on `waylode_active_changes`, matching what the backend enforces.
pub const CHANGES_MAX_LIMIT: u32 = 500;
/// Ceiling on the code-intelligence token budget.
pub const BUDGET_MAX: u32 = 200_000;
/// Longest `repo_path` / symbol argument accepted. Well past any real path,
/// short enough that a megabyte of `A`s is refused before it reaches git.
pub(crate) const MAX_ARG_CHARS: u32 = 4_096;
/// Longest resource `uri` accepted: a `repo_path` at its limit with every
/// character percent-encoded as four bytes, and the scheme and facet around it.
/// A `uri` is echoed back in the document and in errors, so one the size of the
/// frame would make every response about it too big to send.
pub(crate) const MAX_URI_BYTES: usize = MAX_ARG_CHARS as usize * 12 + 256;

pub fn server_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn server_info() -> Value {
    json!({ "name": SERVER_NAME, "version": server_version() })
}

fn result_meta() -> Value {
    json!({ "io.modelcontextprotocol/serverInfo": server_info() })
}

/// What this server offers. One definition, used by `server/discover`, by the
/// legacy `initialize` reply, and by the `gitpulse://server/manifest` document,
/// so a capability can never be advertised in one place and missing in another.
pub fn capabilities() -> Value {
    // Every field is an empty object on purpose: `listChanged` and `subscribe`
    // would promise notifications this server never sends, and a client that
    // subscribed would wait forever for one.
    json!({
        "tools": {},
        "resources": {},
        "prompts": {},
        "completions": {}
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Era {
    Unknown,
    Modern,
    Legacy,
}

#[derive(Debug, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    /// `None` only when the field is **absent** — that is what makes a message
    /// a notification. An explicit `"id": null` is `Some(Value::Null)`.
    ///
    /// Serde's stock `Option` collapses both to `None`, which made a null id
    /// indistinguishable from a notification: the server answered neither, and
    /// a client that sent one waited forever for a response that the spec says
    /// should have been an error.
    #[serde(default, deserialize_with = "present_id")]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

fn present_id<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
}

fn ok(id: Value, result: Value) -> JsonRpcResponse {
    JsonRpcResponse {
        jsonrpc: "2.0",
        id,
        result: Some(result),
        error: None,
    }
}

pub fn err(
    id: Value,
    code: i32,
    message: impl Into<String>,
    data: Option<Value>,
) -> JsonRpcResponse {
    let mut error = json!({ "code": code, "message": message.into() });
    if let Some(data) = data {
        error["data"] = data;
    }
    JsonRpcResponse {
        jsonrpc: "2.0",
        id,
        result: None,
        error: Some(error),
    }
}

/// Finish a modern result: `resultType` is required on **every** modern result
/// (*"The `result` **MUST** include a `resultType` field"*), and `serverInfo`
/// is a SHOULD. A legacy result carries neither.
///
/// Going through one function is what stops a newly added method from shipping
/// a result that omits `resultType`; a test walks every method to prove it.
fn envelope(modern: bool, mut body: Value) -> Value {
    if modern {
        body["resultType"] = json!("complete");
        body["_meta"] = result_meta();
    }
    body
}

/// Attach caching hints to a list result. Modern only: `ttlMs` / `cacheScope`
/// do not exist in the legacy revisions.
fn cacheable(modern: bool, mut body: Value, ttl_ms: u64) -> Value {
    if modern {
        body["ttlMs"] = json!(ttl_ms);
        body["cacheScope"] = json!("public");
    }
    body
}

fn tool_annotations() -> Value {
    json!({
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
    })
}

pub(crate) fn tool(
    name: &str,
    title: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    output: Value,
) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        },
        "outputSchema": output,
        "annotations": tool_annotations()
    })
}

fn mutating_tool_annotations(idempotent: bool) -> Value {
    json!({
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": idempotent,
        "openWorldHint": false
    })
}

/// What pruning one worktree did. `status` is one of `removed`,
/// `would_remove` (dry run), `removed_branch_kept`, `skipped` or `failed`;
/// `reason` is set for everything but a clean `removed`/`would_remove`.
struct PruneOutcome {
    status: &'static str,
    reason: Option<String>,
    branch_deleted: Option<bool>,
    reaped: Vec<i32>,
    /// Processes the reaper leaves running (agent sessions, interactive
    /// shells, supervisor-owned launches), still working in the worktree.
    spared: Vec<i32>,
    cleanup_error: Option<String>,
}

impl PruneOutcome {
    fn new(status: &'static str, reason: Option<String>) -> Self {
        Self {
            status,
            reason,
            branch_deleted: None,
            reaped: Vec::new(),
            spared: Vec::new(),
            cleanup_error: None,
        }
    }
}

/// What one `waylode_worktree_prune` call reads once for every worktree it
/// judges: the repository's anchor, its default branch, and its locked-in
/// branches (or why they could not be read).
#[derive(Clone, Copy)]
struct PruneContext<'a> {
    anchor: &'a std::path::Path,
    default_base: &'a str,
    locked: Result<&'a std::collections::HashSet<String>, &'a str>,
}

fn prune_one(
    repo_path: &str,
    ctx: PruneContext<'_>,
    wt: &crate::engine::worktree::WorktreeInfo,
    force: bool,
    dry_run: bool,
    reap: bool,
) -> PruneOutcome {
    let PruneContext {
        anchor,
        default_base,
        locked,
    } = ctx;
    let skipped = |reason: String| PruneOutcome::new("skipped", Some(reason));
    // First, and whatever `force` says: an agent working in the lane (a lane
    // claim, a live session attributed to it) is not removed over MCP, where
    // there is nobody to confirm it. Nothing is signalled before this passes.
    if let Some(reason) =
        crate::engine::worktree::agent_hold(repo_path, &wt.path, wt.branch.as_deref(), true)
    {
        return skipped(reason);
    }
    // A locked-in branch (`gitpulse.lockedBranch`, `archive/`) keeps its
    // worktree, `force` or not; when that list cannot be read, every branch does.
    if let Some(branch) = wt.branch.as_deref() {
        match locked {
            Err(e) => return skipped(format!("could not read the locked-in branches: {e}")),
            Ok(set) if set.contains(&format!("refs/heads/{branch}")) => {
                return skipped(format!(
                    "branch {branch} is locked-in ({} or archive/), so it is never pruned",
                    crate::engine::deadbranch::LOCKED_BRANCH_CONFIG_KEY
                ))
            }
            Ok(_) => {}
        }
    }
    if !force {
        // A check that could not run is a skip with its error, never a pass.
        match crate::engine::worktree::user_changed_paths(&wt.path) {
            Err(e) => {
                return skipped(format!(
                    "could not read the worktree's status: {}",
                    e.message()
                ))
            }
            Ok((dirty, _)) if !dirty.is_empty() => {
                return skipped("the worktree has uncommitted changes".to_string())
            }
            Ok(_) => {}
        }
        let Some(branch) = wt.branch.as_deref() else {
            return skipped("detached HEAD: no branch to verify as integrated".to_string());
        };
        match crate::engine::worktree::verify_branch_integration(anchor, branch, default_base) {
            Err(e) => {
                return skipped(format!(
                    "the integration check could not run: {}",
                    e.message()
                ))
            }
            Ok(v) if !v.is_integrated => {
                return skipped(format!("branch is not integrated into {default_base}"))
            }
            Ok(_) => {}
        }
    }
    let remove_argv = crate::engine::worktree::remove_worktree_argv(&wt.path, force);
    let remove_refs: Vec<&str> = remove_argv.iter().map(String::as_str).collect();
    if let Err(e) = crate::harness::guard_command(repo_path, &remove_refs) {
        return PruneOutcome::new("failed", Some(format!("refused by the command gate: {e}")));
    }
    let mut reaped = Vec::new();
    if reap {
        // A spared process is a reason to keep the worktree and its branch,
        // with or without `force`, in a dry run as in a real one.
        match crate::engine::worktree::reap_then_hold(std::path::Path::new(&wt.path), dry_run) {
            Ok(r) => {
                reaped = r.terminated;
                if let Some(reason) = r.hold {
                    let mut out = skipped(reason);
                    out.reaped = reaped;
                    out.spared = r.spared;
                    return out;
                }
            }
            Err(e) => {
                return PruneOutcome::new(
                    "failed",
                    Some(format!("could not reap processes: {}", e.message())),
                )
            }
        }
    } else if let Some(reason) =
        // Not removing a worktree out from under a process that is working in it.
        crate::engine::worktree::live_process_refusal(std::path::Path::new(&wt.path))
    {
        return skipped(format!(
            "{reason}; reap_processes: true terminates those standing in it"
        ));
    }
    if dry_run {
        let mut out = PruneOutcome::new("would_remove", None);
        out.reaped = reaped;
        return out;
    }
    let removal = match crate::engine::worktree::remove_worktree(repo_path, &wt.path, force) {
        Ok(r) => r,
        Err(e) => {
            let mut out = PruneOutcome::new("failed", Some(e.into_message()));
            out.reaped = reaped;
            return out;
        }
    };
    let mut out = PruneOutcome::new("removed", None);
    out.reaped = reaped;
    out.cleanup_error = removal.cleanup_error;
    if let Some(br) = wt.branch.as_deref() {
        let deleted = crate::harness::guard_command(repo_path, &["git", "branch", "-D", br])
            .map_err(|e| format!("refused by the command gate: {e}"))
            .and_then(|_| {
                crate::engine::git_cli::git_text(anchor, &["branch", "-D", br])
                    .map(drop)
                    .map_err(|e| e.message().to_string())
            });
        match deleted {
            Ok(()) => out.branch_deleted = Some(true),
            Err(reason) => {
                out.status = "removed_branch_kept";
                out.branch_deleted = Some(false);
                out.reason = Some(format!("branch {br} was kept: {reason}"));
            }
        }
    }
    out
}

/// The overlay's dirty-file count for a worktree and the error that stopped it:
/// exactly one of the two is `Some`.
fn overlay_dirty_files(worktree: Option<&str>) -> (Option<usize>, Option<String>) {
    let Some(path) = worktree else {
        return (None, Some("worktree path is not valid UTF-8".to_string()));
    };
    match crate::codeintel::sync_worktree_overlay(path) {
        Ok(r) => (Some(r.modified_files + r.tombstoned_files), None),
        Err(e) => (None, Some(e.into_message())),
    }
}

pub(crate) fn mutating_tool(
    name: &str,
    title: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    output: Value,
    idempotent: bool,
) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        },
        "outputSchema": output,
        "annotations": mutating_tool_annotations(idempotent)
    })
}

/// A tool that runs a caller-supplied command (`sh -c`) over content from the
/// repository: it reaches beyond its declared arguments, so it is open-world.
fn open_world(mut tool: Value) -> Value {
    tool["annotations"]["openWorldHint"] = json!(true);
    tool
}

/// A mutating tool that removes something. MCP clients gate their own
/// approval prompt on `destructiveHint`, so it must say so.
fn destructive_tool(
    name: &str,
    title: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    output: Value,
) -> Value {
    let mut tool = mutating_tool(name, title, description, properties, required, output, true);
    tool["annotations"]["destructiveHint"] = json!(true);
    tool
}

// Tool arguments.
//
// One struct per tool, declared with `tool_args!`, prints the advertised
// `inputSchema` and is what the handler reads. A handler cannot read an argument
// the schema does not declare (the field does not exist), and a declared argument
// nothing reads is dead code, which `clippy -D warnings` refuses. Before this,
// both directions were held by a test that scanned the handler's source text.

/// Output schema of a terminal reply's `agent_prompt`: the dialog an agent in
/// the session is blocked on, or null.
fn agent_prompt_schema() -> serde_json::Value {
    json!({
        "type": ["object", "null"],
        "properties": {
            "kind": { "type": "string" },
            "detail": { "type": ["string", "null"] },
            "since_ms": { "type": "integer", "minimum": 0 }
        },
        "required": ["kind", "detail", "since_ms"]
    })
}

pub(crate) fn repo_spec() -> Spec {
    Spec::chars(
        "Absolute path to a git repository",
        1,
        MAX_ARG_CHARS as usize,
    )
}

pub(crate) fn path_spec(description: &'static str) -> Spec {
    Spec::chars(description, 1, MAX_ARG_CHARS as usize)
}

pub(crate) fn budget_spec() -> Spec {
    Spec::int("Maximum tokens of results", 1, u64::from(BUDGET_MAX))
}

/// A task named the way the board names it: its `task_id` or its `item_id`.
fn task_ref_spec(description: &'static str) -> Spec {
    Spec::chars(description, 1, 128)
}

/// The largest revision a client that reads numbers as doubles can name.
const MAX_REVISION: u64 = 9_007_199_254_740_991;

fn revision_spec(description: &'static str) -> Spec {
    Spec::int(description, 1, MAX_REVISION)
}

/// A caller's idempotency key for a task write: the same key with the same
/// request replays the first answer instead of writing again, so a call whose
/// response was lost can be sent again safely.
fn request_id_spec() -> Spec {
    Spec::chars(
        "Optional idempotency key (letters, digits, '-' and '_'). Send the same key to repeat this call after a lost response; the store answers with the first result instead of writing twice",
        1,
        120,
    )
}

const SEVERITIES: &[&str] = &["none", "low", "medium", "high", "critical"];

tool_args! {
    /// The tools that take only the repository.
    struct RepoArgs {
        repo_path: String = repo_spec(),
    }
}

tool_args! {
    struct SessionsArgs {
        repo_path: String = repo_spec(),
        limit: Option<u32> = Spec::int(
            "Maximum live sessions to return (default 64, max 256)",
            1,
            256,
        ),
    }
}

tool_args! {
    /// The code-intelligence tools that answer one budgeted question about a
    /// repository.
    struct BudgetArgs {
        repo_path: String = repo_spec(),
        budget: Option<u32> = budget_spec(),
    }
}

tool_args! {
    struct SearchArgs {
        repo_path: String = repo_spec(),
        query: String = path_spec("Symbol name or prefix"),
        budget: Option<u32> = budget_spec(),
    }
}

tool_args! {
    struct ActiveChangesArgs {
        repo_path: String = repo_spec(),
        worktree_path: Option<String> = path_spec("Worktree to inspect; defaults to repo_path"),
        limit: Option<u32> = Spec::int(
            "Maximum files to return (default 200, max 500)",
            1,
            u64::from(CHANGES_MAX_LIMIT),
        ),
    }
}

tool_args! {
    struct CollisionRiskArgs {
        repo_path: String = repo_spec(),
        path: Option<String> = path_spec(
            "A repo-relative file about to be edited. Answers who else holds exactly this file dirty, including a single other worktree, and returns only that row plus the scan's coverage counts; omit it for the repo-wide overlap list",
        ),
    }
}

tool_args! {
    struct ChangeContextArgs {
        repo_path: String = repo_spec(),
        worktree_path: Option<String> = path_spec("Worktree to describe; defaults to repo_path"),
        include_blast: Option<bool> = Spec::flag(
            "When true, compute a bounded DevMap symbol blast summary and index freshness status for this worktree (default false; omitted or false runs zero DevMap queries)",
        ),
    }
}

tool_args! {
    struct LedgerEventsArgs {
        repo_path: String = repo_spec(),
        cursor: Option<i64> = Spec::int(
            "Where to continue. Oldest first (the default): return events with an id greater than this; 0 (the default) starts at the beginning of history. With order \"desc\": return events with an id less than this; omit it to start at the newest event.",
            0,
            i64::MAX.unsigned_abs(),
        ),
        limit: Option<u32> = Spec::int(
            "Maximum number of events (default 50, max 1000)",
            1,
            u64::from(LEDGER_MAX_LIMIT),
        ),
        order: Option<String> = Spec::one_of(
            "\"asc\" (the default) pages oldest first; \"desc\" returns the newest events first, so {order: \"desc\", limit: 5} is the five newest without reading older pages",
            &["asc", "desc"],
        ),
        since_ts: Option<String> = Spec::bytes(
            "Only events appended at or after this `ts_utc`, spelled as the ledger stores it: YYYY-MM-DDTHH:MM:SS.mmmZ (24 characters, UTC)",
            1,
            24,
        ),
        action: Option<String> = Spec::bytes("Only events with exactly this action, e.g. session.command", 1, LEDGER_FILTER_MAX_BYTES),
        object: Option<String> = Spec::bytes("Only events whose object is exactly this (the stored, redacted and length-capped text). Not index-backed: stops at `limit` matches", 1, LEDGER_FILTER_MAX_BYTES),
        worktree_path: Option<String> = Spec::bytes("Only events recorded for exactly this worktree path. Not index-backed: stops at `limit` matches", 1, LEDGER_FILTER_MAX_BYTES),
        task_id: Option<String> = Spec::bytes("Only events attributed to this task id", 1, LEDGER_FILTER_MAX_BYTES),
        session_id: Option<String> = Spec::bytes("Only events from this agent session id", 1, LEDGER_FILTER_MAX_BYTES),
        after_ref: Option<String> = Spec::bytes("Only events whose after_ref is exactly this (a commit or ref value). Not index-backed: stops at `limit` matches", 1, LEDGER_FILTER_MAX_BYTES),
    }
}

tool_args! {
    struct TurnCheckpointsArgs {
        repo_path: String = repo_spec(),
        id: Option<String> = Spec::bytes(
            "A checkpoint id from the list (the digits of its stamp). With it, returns that checkpoint's patch instead of the list",
            1,
            20,
        ),
        against: Option<String> = Spec::bytes(
            "With `id`: another of this worktree's checkpoint ids to compare against, instead of the checkpoint's parent commit",
            1,
            20,
        ),
        limit: Option<u32> = Spec::int(
            "Maximum number of checkpoints listed (default 20, max 50)",
            1,
            crate::engine::turn_checkpoint::MAX_LIST_LIMIT as u64,
        ),
    }
}

tool_args! {
    struct TaskViewArgs {
        repo_path: String = repo_spec(),
        task_id: Option<String> = path_spec("Optional task id to filter evidence, gaps, and runs"),
    }
}

tool_args! {
    struct AddTaskArgs {
        repo_path: String = repo_spec(),
        title: String = Spec::chars("Task title: one line", 1, ft::MAX_TASK_TITLE),
        description: Option<String> = Spec::bytes(
            "Background and problem statement (Markdown)",
            0,
            ft::MAX_TASK_DESCRIPTION,
        ),
        task_id: Option<String> = Spec::bytes(
            "Stable key for this task (letters, digits, '-', '_', '.'), e.g. 'gp-auth-flow'. Defaults to 'gp-' plus the title's slug.",
            1,
            ft::MAX_TASK_KEY,
        ),
        status: Option<String> = Spec::one_of("Board column (default backlog)", &ft::STATUSES),
        priority: Option<u8> = Spec::int(
            "Priority: 0 (urgent), 1 (high), 2 (normal, default), 3 (low)",
            0,
            3,
        ),
        severity: Option<String> = Spec::one_of("Severity (default none)", SEVERITIES),
        kind: Option<String> = Spec::bytes(
            "Type, e.g. feature (default), bug, refactor, chore, spike",
            1,
            ft::MAX_KIND_BYTES,
        ),
        owner: Option<String> = Spec::bytes("Assignee, e.g. '@alice'", 1, ft::MAX_OWNER_BYTES),
        due: Option<String> = Spec::chars("Due date as YYYY-MM-DD, or Unix seconds", 1, 32),
        labels: Option<Vec<String>> =
            Spec::bytes_array("Labels", ft::MAX_TASK_LABELS, ft::MAX_LABEL_BYTES),
        repositories: Option<Vec<String>> = Spec::bytes_array(
            "Other related repository names; kept as a section of the description",
            ft::MAX_TASK_REPOSITORIES,
            ft::MAX_REPOSITORY_BYTES,
        ),
        planned_files: Option<Vec<String>> = Spec::bytes_array(
            "Files the work is expected to touch; kept as a section of the description",
            ft::MAX_TASK_PLANNED_FILES,
            ft::MAX_PLANNED_FILE_BYTES,
        ),
        acceptance_criteria: Option<Vec<String>> = Spec::bytes_array(
            "Definition of done, one item each",
            ft::MAX_TASK_CRITERIA,
            ft::MAX_CRITERION_BYTES,
        ),
        logs: Option<String> = Spec::bytes(
            "Raw logs or traces kept verbatim as evidence",
            0,
            ft::MAX_TASK_LOGS,
        ),
        overwrite: Option<bool> = Spec::flag(
            "Replace the content of the task already filed under this task_id, or of the board task whose item_id is task_id (default false). Its column position and links are kept. This is how related work is folded into an existing task: send its current content plus yours.",
        ),
        expected_revision: Option<i64> = revision_spec(
            "With overwrite: true, only replace the task if it is still at this revision (from waylode_get_task or waylode_list_tasks); otherwise it is refused with revision_conflict, naming the current revision, so you can re-read it and merge. Pass it whenever you overwrite a task you read earlier; without it the overwrite replaces whatever the task has become since. Refused without overwrite: true, and for a task that is not on the board",
        ),
        reviewed_related: Option<Vec<String>> = Spec::chars_array(
            "item_ids of the open tasks a related_tasks_exist refusal listed, once you have read them and this task is genuinely separate work",
            intake::MAX_REVIEWED_RELATED,
            128,
        ),
        parent_task_id: Option<String> = task_ref_spec(
            "File this task as a subtask of an existing task in this repository: its task_id, or an item_id from waylode_list_tasks. A task has at most one parent, the parent must be live, a cycle is refused, and the chain may be only so deep. The parent you name is not held back as 'related work'",
        ),
        subtasks: Option<Vec<String>> = Spec::bytes_array(
            "Subtask titles to decompose this task into; each will be created with parent set to this task",
            32,
            ft::MAX_TASK_TITLE,
        ),
    }
}

tool_args! {
    struct ImportTasksArgs {
        repo_path: String = repo_spec(),
        tasks_dir: Option<String> = Spec::bytes(
            "Tasks directory relative to the repository root (default 'tasks')",
            1,
            ft::MAX_TASKS_DIR,
        ),
        replace: Option<bool> = Spec::flag(
            "Overwrite the board copy of briefs already imported with the file's current content (default false)",
        ),
    }
}

tool_args! {
    struct ListTasksArgs {
        repo_path: String = repo_spec(),
        status: Option<String> = Spec::one_of("Only this column", &ft::STATUSES),
        archived: Option<bool> = Spec::flag(
            "true lists the archive instead of the board (default false)",
        ),
        limit: Option<u64> = Spec::int("Maximum tasks to return (default 50, max 200)", 1, 200),
        cursor: Option<String> = Spec::chars("next_cursor from a previous page", 1, 180),
    }
}

tool_args! {
    struct GetTaskArgs {
        repo_path: String = repo_spec(),
        task_id: String = task_ref_spec(
            "The task_id it was added or imported with, or its board item_id",
        ),
    }
}

tool_args! {
    struct SetTaskSymbolsArgs {
        repo_path: String = repo_spec(),
        task_id: String = task_ref_spec(
            "The task id in the repository's dc-store database whose planned_symbols should be updated",
        ),
        planned_symbols: Vec<String> = Spec::bytes_array(
            "Qualified symbol names authorized by the plan (replaces planned_symbols without modifying agent_appended_symbols)",
            crate::tasks::MAX_PLANNED_SYMBOLS,
            crate::tasks::MAX_SYMBOL_BYTES,
        ),
    }
}

tool_args! {
    struct CompleteTaskArgs {
        repo_path: String = repo_spec(),
        task_id: String = task_ref_spec(
            "The task id from your brief ('Task: <id>'), its board item_id, or the task_id it was filed with",
        ),
        status: Option<String> = Spec::one_of("Where the task goes (default done)", &intake::AGENT_STATUSES),
        summary: Option<String> = Spec::chars(
            "What you changed and how you verified it, in a few lines; appended to the task's logs",
            1,
            intake::MAX_SUMMARY_CHARS,
        ),
        expected_revision: Option<i64> = revision_spec(
            "Only move it if the task is still at this revision (from your brief or waylode_get_task); otherwise it is refused so you can re-read it",
        ),
        request_id: Option<String> = request_id_spec(),
    }
}

tool_args! {
    struct DeleteTaskArgs {
        repo_path: String = repo_spec(),
        task_id: String = task_ref_spec(
            "The task_id it was filed with, or its board item_id from waylode_list_tasks",
        ),
        reason: String = Spec::chars(
            "Why the task is being deleted, in a line or two; recorded in its history",
            1,
            intake::MAX_REASON_CHARS,
        ),
        expected_revision: Option<i64> = revision_spec(
            "Only delete it if the task is still at this revision (from waylode_list_tasks or waylode_get_task); otherwise it is refused so you can re-read it",
        ),
        even_if_running: Option<bool> = Spec::flag(
            "Delete it even though an agent attempt on it may still be working (task_in_use). Only when that agent is you, or the person asked for this. Default false",
        ),
        request_id: Option<String> = request_id_spec(),
    }
}

tool_args! {
    struct MergeSourceArgs {
        task_id: String = task_ref_spec("Its task_id or board item_id"),
        expected_revision: Option<i64> = revision_spec(
            "Only merge if this task is still at this revision when the merge starts",
        ),
    }
}

tool_args! {
    struct MergeTasksArgs {
        repo_path: String = repo_spec(),
        into_task_id: String = task_ref_spec("The task that stays: its task_id or board item_id"),
        into_expected_revision: Option<i64> = revision_spec(
            "Only merge if the target is still at this revision when the merge starts",
        ),
        sources: Vec<MergeSourceArgs> = Spec::ObjArray {
            desc: "The tasks to fold in and delete",
            min_items: 1,
            max_items: intake::MAX_MERGE_SOURCES,
            item: MergeSourceArgs::object_schema,
        },
        reason: String = Spec::chars(
            "Why these are one task, in a line or two; recorded on the target and on every source",
            1,
            intake::MAX_REASON_CHARS,
        ),
        even_if_running: Option<bool> = Spec::flag(
            "Merge a source even though an agent attempt on it may still be working (task_in_use). Only when that agent is you, or the person asked for this. Default false",
        ),
    }
}

tool_args! {
    struct WorktreeCreateArgs {
        repo_path: String = repo_spec(),
        branch: String = path_spec("Branch name to create and check out"),
        base: Option<String> = path_spec("Optional base commit or branch (default: default branch)"),
        share_cache: Option<bool> = Spec::flag("Enable CoW reflink cache sharing for target/ and node_modules/"),
        sparse_paths: Option<Vec<String>> = Spec::chars_array(
            "Optional repo-relative paths for DevMap-guided sparse cone checkout (copies only needed directories + transitive graph dependencies)",
            64,
            256,
        ),
        zero_copy: Option<bool> = Spec::flag("Use zero-copy shared base DevMap graph pointer instead of cloning devmap.sqlite"),
        layout: Option<String> = Spec::one_of(
            "Worktree path layout: 'lane' (default, <repo>/.gitpulse/worktrees/<slug>) or 'sibling' (../<Repo>.<slug>)",
            crate::engine::worktree::WorktreeLayout::VALUES,
        ),
        execute_command: Option<String> = Spec::chars("Optional command to execute in worktree upon completion", 1, 1024),
    }
}

tool_args! {
    struct WorktreeSwitchArgs {
        repo_path: String = repo_spec(),
        branch: String = path_spec("Branch name to switch to"),
        create_if_missing: Option<bool> = Spec::flag("Create worktree and branch if they do not exist"),
        base: Option<String> = path_spec("Base revision to branch from if creating"),
    }
}

tool_args! {
    struct WorktreeIsolateArgs {
        repo_path: String = repo_spec(),
        worktree_path: String = path_spec("Absolute path to the target worktree"),
        zero_copy: Option<bool> = Spec::flag("Use zero-copy shared base DevMap graph pointer instead of cloning devmap.sqlite"),
        cache_directories: Option<Vec<String>> = Spec::chars_array(
            "Directories to reflink-clone (e.g. target, node_modules, .gocache)",
            16,
            256,
        ),
    }
}

tool_args! {
    struct WorktreePruneArgs {
        repo_path: String = repo_spec(),
        branch: Option<String> = path_spec("Optional specific branch to prune. If omitted, prunes all integrated worktrees."),
        reap_processes: Option<bool> = Spec::flag("Terminate detached background processes running with CWD in the worktree. Default false: without it a worktree with a live process inside is skipped, not removed"),
        dry_run: Option<bool> = Spec::flag("Simulate pruning and return prunable status without altering disk"),
        force: Option<bool> = Spec::flag("Force removal of dirty or unmerged worktrees"),
    }
}

tool_args! {
    struct WorktreeMergeArgs {
        repo_path: String = repo_spec(),
        source_branch: String = path_spec("Branch to merge into target"),
        target_branch: Option<String> = path_spec("Target branch to receive changes (default: default branch)"),
        squash: Option<bool> = Spec::flag("Squash source branch commits into a single commit"),
        commit_message: Option<String> = Spec::chars("Optional commit message for the squashed commit", 1, 4096),
        remove_worktree: Option<bool> = Spec::flag("Remove worktree and delete branch after successful merge (default false; respects gitpulse.lockedBranch and archive/ and writes a backup ref before branch deletion)"),
    }
}

tool_args! {
    struct WorktreeClaimArgs {
        repo_path: String = repo_spec(),
        agent_id: String = Spec::bytes("Unique agent lane identifier, e.g. 'agent-auth'", 1, 128),
        branch: String = Spec::bytes("Branch owned by this agent lane", 1, 256),
        worktree_path: Option<String> = path_spec("Optional absolute path to the lane's checked-out worktree"),
        sparse_cone: Option<Vec<String>> = Spec::bytes_array(
            "Optional repo-relative sparse cone directories active in this lane",
            crate::engine::agent_bus::MAX_CLAIMED_ITEMS,
            512,
        ),
        claimed_files: Option<Vec<String>> = Spec::bytes_array(
            "Repo-relative file or directory paths this lane intends to edit",
            crate::engine::agent_bus::MAX_CLAIMED_ITEMS,
            512,
        ),
        claimed_symbols: Option<Vec<String>> = Spec::bytes_array(
            "Qualified symbol names this lane intends to modify",
            crate::engine::agent_bus::MAX_CLAIMED_ITEMS,
            512,
        ),
    }
}

tool_args! {
    struct WorktreeReleaseArgs {
        repo_path: String = repo_spec(),
        agent_id: String = Spec::bytes("Agent lane identifier to release", 1, 128),
    }
}

tool_args! {
    struct WorktreeSendMessageArgs {
        repo_path: String = repo_spec(),
        from_agent: String = Spec::bytes("Sender agent lane identifier", 1, 128),
        to_agent: Option<String> = Spec::bytes(
            "Optional recipient agent identifier; omit to broadcast to all lanes",
            1,
            128,
        ),
        kind: Option<String> = Spec::bytes("Message kind tag, default 'note'", 1, 64),
        body: String = Spec::bytes(
            "Message payload text",
            1,
            crate::engine::agent_bus::MAX_MESSAGE_BODY_BYTES,
        ),
        branch: Option<String> = Spec::bytes(
            "Optional branch context associated with this message",
            1,
            256,
        ),
        thread_key: Option<String> = Spec::bytes(
            "Optional thread key/slug grouping messages into a persistent conversation or ask",
            1,
            80,
        ),
    }
}

tool_args! {
    struct BrowserOpenArgs {
        repo_path: String = repo_spec(),
        url: String = Spec::bytes(
            "A local dev server URL: http or https to localhost, 127.0.0.0/8 or [::1]",
            1,
            crate::browser::MAX_URL_CHARS,
        ),
    }
}

tool_args! {
    struct TerminalSpawnArgs {
        repo_path: String = repo_spec(),
        launcher: Option<String> = Spec::one_of(
            "Child terminal launcher ('shell', 'claude', 'agy', 'codex', 'manvi', or 'grok'; defaults to 'shell')",
            &crate::terminal::orchestrate::ALLOWED_CHILD_LAUNCHERS,
        ),
        cwd: Option<String> = Spec::bytes(
            "Optional working directory inside repo_path or any registered git worktree of the same repository (including layout: 'sibling')",
            1,
            1024,
        ),
        command: Option<String> = Spec::bytes(
            "Optional initial shell command when launcher is 'shell' (checked against the command gate)",
            1,
            crate::terminal::orchestrate::MAX_SEND_BYTES,
        ),
        prompt: Option<String> = Spec::bytes(
            "Optional initial task prompt when launcher is an agent ('claude', 'agy', 'codex', or 'grok'; 'manvi' takes none)",
            1,
            crate::terminal::orchestrate::MAX_PROMPT_BYTES,
        ),
        title: Option<String> = Spec::bytes(
            "Optional tab or split-pane title displayed in GitPulse",
            1,
            crate::terminal::orchestrate::MAX_CHILD_TITLE_BYTES,
        ),
        split: Option<bool> = Spec::flag(
            "Open the child session as a right-hand split pane beside the parent session (default true; false opens a background tab)",
        ),
        rows: Option<u32> = Spec::int("Initial PTY height in rows (default 28)", 4, 500),
        cols: Option<u32> = Spec::int("Initial PTY width in columns (default 100)", 20, 1000),
        model: Option<String> = Spec::bytes(
            "Optional model id for an agent launcher ('claude', 'agy', 'codex', 'grok'), passed as --model; refused for 'shell' and 'manvi'",
            1,
            crate::workbench::terminal_command::MAX_MODEL_ID_LEN,
        ),
        mode: Option<String> = Spec::one_of(
            "Optional permission mode for an agent launcher (default 'ask'; 'bypass' is never available over MCP). 'inspect' plans without editing, 'edit' accepts edits, 'preapproved' accepts edits and never asks, 'auto_review' lets the agent review its own actions",
            &crate::terminal::orchestrate::CHILD_PERMISSION_MODES,
        ),
        settings: Option<String> = Spec::bytes(
            "Optional path, relative to repo_path, of an existing settings file for the agent ('claude' or 'agy' only; passed as --settings). Use it to pre-approve the exact command shapes your brief mandates; the file must resolve inside the repository",
            1,
            1024,
        ),
        resume_conversation_id: Option<String> = Spec::bytes(
            "Optional native conversation UUID to resume an existing agent session ('claude' or 'agy')",
            1,
            64,
        ),
        resume_row_id: Option<String> = Spec::bytes(
            "Optional Waylode session ledger row id whose native conversation UUID should be resumed",
            1,
            64,
        ),
        name: Option<String> = Spec::bytes(
            "Optional parent-scoped alias for this child (1..=64 chars of [A-Za-z0-9_-], usable in wait/read/send/close/exec)",
            1,
            crate::terminal::orchestrate::MAX_CHILD_NAME_BYTES,
        ),
        labels: Option<Vec<String>> = Spec::bytes_array(
            "Optional key=value metadata labels attached to the child session (e.g. ['role=reviewer', 'wave=1'])",
            crate::terminal::orchestrate::MAX_CHILD_LABELS,
            192,
        ),
        outlive_parent: Option<bool> = Spec::flag(
            "Keep this child alive when the spawning parent exits so a future session can adopt it with pool_id",
        ),
        isolate_worktree: Option<bool> = Spec::flag(
            "Provision an isolated git worktree lane for this child so parallel agents do not collide in the same checkout (default false)",
        ),
        worktree_branch: Option<String> = Spec::bytes(
            "Optional branch name for isolate_worktree (implies isolate_worktree: true)",
            1,
            120,
        ),
        pool_id: Option<String> = Spec::bytes(
            "Optional pool identifier; returns a one-time pool_token on creation for cross-session adoption via waylode_terminal_adopt_pool",
            1,
            crate::terminal::orchestrate::MAX_CHILD_NAME_BYTES,
        ),
        caller_session_id: Option<String> = Spec::bytes(
            "Optional parent session id override; defaults to WAYLODE_TERMINAL_SESSION (or GITPULSE_TERMINAL_SESSION) from the environment",
            1,
            64,
        ),
        caller_token: Option<String> = Spec::bytes(
            "Optional parent session capability token override; defaults to WAYLODE_SESSION_TOKEN (or GITPULSE_SESSION_TOKEN) from the environment",
            1,
            128,
        ),
        claimed_files: Option<Vec<String>> = Spec::bytes_array(
            "Optional pre-edit file paths this spawned session intends to touch (checked by preflight gate)",
            64,
            512,
        ),
        claimed_symbols: Option<Vec<String>> = Spec::bytes_array(
            "Optional symbols this spawned session intends to touch (checked by preflight gate)",
            64,
            256,
        ),
        force: Option<bool> = Spec::flag(
            "Override the 3-layer preflight conflict gate when true (default false refuses on conflict)",
        ),
    }
}

tool_args! {
    struct TerminalExecArgs {
        repo_path: String = repo_spec(),
        command: String = Spec::bytes(
            "Plain-text shell command to run inside a shell session (checked against the command gate)",
            1,
            crate::terminal::orchestrate::MAX_SEND_BYTES,
        ),
        child_session_id: Option<String> = Spec::bytes(
            "Optional existing owned 'shell' session id; omit to spawn a fresh shell session",
            1,
            64,
        ),
        cwd: Option<String> = Spec::bytes(
            "Optional working directory inside repo_path or any registered git worktree of the same repository (including layout: 'sibling') when spawning a fresh shell session",
            1,
            1024,
        ),
        timeout_ms: Option<u64> = Spec::int(
            "Maximum milliseconds to wait for command completion before returning timed_out=true (default 10000, max 25000)",
            1,
            crate::terminal::orchestrate::MAX_WAIT_TIMEOUT_MS,
        ),
        pattern: Option<String> = Spec::bytes(
            "Optional plain-text substring to match early on the screen before command exit",
            1,
            crate::terminal::orchestrate::MAX_PATTERN_BYTES,
        ),
        keep_open: Option<bool> = Spec::flag(
            "Keep the shell session open after execution (default true; pass false to run in an ephemeral shell and close on completion)",
        ),
        split: Option<bool> = Spec::flag(
            "When spawning a new shell, open it as a split pane beside the caller (default matches keep_open)",
        ),
        title: Option<String> = Spec::bytes(
            "Optional tab or split-pane title when spawning a new shell",
            1,
            crate::terminal::orchestrate::MAX_CHILD_TITLE_BYTES,
        ),
        max_lines: Option<usize> = Spec::int(
            "Maximum output lines to return (default 80, max 1000)",
            1,
            crate::terminal::orchestrate::MAX_READ_LINES as u64,
        ),
        caller_session_id: Option<String> = Spec::bytes(
            "Optional parent session id override; defaults to GITPULSE_TERMINAL_SESSION or standalone caller when omitted",
            1,
            64,
        ),
        caller_token: Option<String> = Spec::bytes(
            "Optional parent session capability token override; defaults to GITPULSE_SESSION_TOKEN or standalone caller when omitted",
            1,
            128,
        ),
    }
}

tool_args! {
    struct TerminalOpenFileArgs {
        repo_path: String = repo_spec(),
        path: String = Spec::bytes(
            "Repository-relative path of an existing file inside repo_path to open in a right-hand split viewer pane",
            1,
            4096,
        ),
        line: Option<u32> = Spec::int("Optional 1-based line number to scroll to", 1, 1_000_000),
        column: Option<u32> = Spec::int("Optional 1-based column number", 1, 10_000),
        caller_session_id: Option<String> = Spec::bytes(
            "Optional caller session id override; defaults to GITPULSE_TERMINAL_SESSION from the environment",
            1,
            64,
        ),
        caller_token: Option<String> = Spec::bytes(
            "Optional caller session capability token override; defaults to GITPULSE_SESSION_TOKEN from the environment",
            1,
            128,
        ),
    }
}

tool_args! {
    struct TerminalListArgs {
        repo_path: String = repo_spec(),
        include_repo_shells: Option<bool> = Spec::flag(
            "Include read-only repository user shells (owned=false) when Settings -> Agents allow_agent_shell_reads is enabled",
        ),
        label: Option<String> = Spec::bytes(
            "Optional label filter ('key=value' or 'key') matching child session labels",
            1,
            192,
        ),
        caller_session_id: Option<String> = Spec::bytes(
            "Optional parent session id override; defaults to WAYLODE_TERMINAL_SESSION or standalone caller when omitted",
            1,
            64,
        ),
        caller_token: Option<String> = Spec::bytes(
            "Optional parent session capability token override; defaults to WAYLODE_SESSION_TOKEN or standalone caller when omitted",
            1,
            128,
        ),
    }
}

tool_args! {
    struct TerminalWaitArgs {
        repo_path: String = repo_spec(),
        child_session_id: Option<String> = Spec::bytes(
            "Child terminal session id or alias previously spawned by this parent session",
            1,
            64,
        ),
        child_session_ids: Option<Vec<String>> = Spec::bytes_array(
            "Multiple child terminal session ids or aliases for fan-in wait (mutually exclusive with child_session_id)",
            crate::terminal::orchestrate::MAX_FANIN_CHILDREN,
            64,
        ),
        mode: Option<String> = Spec::one_of(
            "Wait mode: 'any' (default, returns on first match), 'all' (waits for every target), or 'ready' (waits until boot readiness)",
            &["any", "all", "ready"],
        ),
        wait_for_ready: Option<bool> = Spec::flag(
            "Wait until the spawned agent reaches interactive boot readiness (bracketed-paste mode / hook / output quiescence)",
        ),
        quiesce_ms: Option<u64> = Spec::int(
            "Milliseconds of output quiet required alongside boot readiness when wait_for_ready is true (default 1500, max 30000)",
            0,
            crate::terminal::orchestrate::MAX_QUIESCE_MS,
        ),
        timeout_ms: Option<u64> = Spec::int(
            "Maximum milliseconds to wait before returning timed_out=true (default 10000, max 60000)",
            1,
            crate::terminal::orchestrate::MAX_WAIT_TIMEOUT_MS,
        ),
        pattern: Option<String> = Spec::bytes(
            "Optional plain-text substring to match against the rendered, secret-redacted child screen",
            1,
            crate::terminal::orchestrate::MAX_PATTERN_BYTES,
        ),
        wait_for_idle: Option<bool> = Spec::flag(
            "Wake when an OSC 133 shell command finishes, OSC 7501 agent status reaches idle/done/blocked/error, or a loopback dev server becomes ready (default true)",
        ),
        since_seq: Option<u64> = Spec::int(
            "Optional telemetry event sequence cursor; defaults to the child's baseline_seq recorded at the latest Send or matched Wait",
            0,
            u32::MAX as u64,
        ),
        caller_session_id: Option<String> = Spec::bytes(
            "Optional parent session id override; defaults to GITPULSE_TERMINAL_SESSION from the environment",
            1,
            64,
        ),
        caller_token: Option<String> = Spec::bytes(
            "Optional parent session capability token override; defaults to GITPULSE_SESSION_TOKEN from the environment",
            1,
            128,
        ),
    }
}

tool_args! {
    struct TerminalReadArgs {
        repo_path: String = repo_spec(),
        child_session_id: String = Spec::bytes(
            "Child terminal session id (or readable repository shell when allow_agent_shell_reads is enabled)",
            1,
            64,
        ),
        max_lines: Option<usize> = Spec::int(
            "Maximum rendered screen lines to return from the bottom of the vt100 grid (default 80, max 1000)",
            1,
            crate::terminal::orchestrate::MAX_READ_LINES as u64,
        ),
        offset_lines: Option<usize> = Spec::int(
            "Number of lines from the bottom to skip upward when paging older scrollback (default 0, max 2000)",
            0,
            (crate::terminal::orchestrate::MAX_READ_LINES * 2) as u64,
        ),
        grep: Option<String> = Spec::bytes(
            "Optional plain-text case-sensitive substring filter applied to redacted lines before pagination",
            1,
            crate::terminal::orchestrate::MAX_PATTERN_BYTES,
        ),
        last_command_only: Option<bool> = Spec::flag(
            "Return only output from the latest completed OSC 133 command block (falls back to screen when unavailable)",
        ),
        caller_session_id: Option<String> = Spec::bytes(
            "Optional parent session id override; defaults to GITPULSE_TERMINAL_SESSION or standalone caller when omitted",
            1,
            64,
        ),
        caller_token: Option<String> = Spec::bytes(
            "Optional parent session capability token override; defaults to GITPULSE_SESSION_TOKEN or standalone caller when omitted",
            1,
            128,
        ),
    }
}

tool_args! {
    struct TerminalSendArgs {
        repo_path: String = repo_spec(),
        child_session_id: String = Spec::bytes(
            "Child terminal session id or alias previously spawned by this parent session",
            1,
            64,
        ),
        input: Option<String> = Spec::bytes(
            "Plain-text command or prompt to write to the child PTY (bracketed-paste framed automatically when ?2004h is active; omit when sending key)",
            1,
            crate::terminal::orchestrate::MAX_SEND_BYTES,
        ),
        append_newline: Option<bool> = Spec::flag(
            "Deprecated alias for submit (default true; ignored for pure Ctrl-C/Ctrl-D)",
        ),
        submit: Option<bool> = Spec::flag(
            "Submit input with Enter/CR after writing (defaults to true for input, false for key)",
        ),
        key: Option<String> = Spec::one_of(
            "Send a named keystroke instead of input text",
            &["ctrl+c", "ctrl+d", "enter", "escape", "tab", "shift+tab", "up", "down", "left", "right"],
        ),
        if_idle: Option<bool> = Spec::flag(
            "Refuse with child_not_idle if the child session is currently active or printing output (default false)",
        ),
        allow_raw_multiline: Option<bool> = Spec::flag(
            "Allow raw multi-line writes without bracketed-paste wrapping (?2004h) (default false)",
        ),
        caller_session_id: Option<String> = Spec::bytes(
            "Optional parent session id override; defaults to WAYLODE_TERMINAL_SESSION from the environment",
            1,
            64,
        ),
        caller_token: Option<String> = Spec::bytes(
            "Optional parent session capability token override; defaults to WAYLODE_SESSION_TOKEN from the environment",
            1,
            128,
        ),
    }
}

tool_args! {
    struct TerminalAdoptPoolArgs {
        repo_path: String = repo_spec(),
        pool_id: String = Spec::bytes(
            "Pool identifier previously passed to waylode_terminal_spawn",
            1,
            crate::terminal::orchestrate::MAX_CHILD_NAME_BYTES,
        ),
        pool_token: String = Spec::bytes(
            "Secret pool capability token returned when the pool was created",
            16,
            128,
        ),
        caller_session_id: Option<String> = Spec::bytes(
            "Optional caller session id override; defaults to WAYLODE_TERMINAL_SESSION from the environment",
            1,
            64,
        ),
        caller_token: Option<String> = Spec::bytes(
            "Optional caller session capability token override; defaults to WAYLODE_SESSION_TOKEN from the environment",
            1,
            128,
        ),
    }
}

tool_args! {
    struct TerminalCloseArgs {
        repo_path: String = repo_spec(),
        child_session_id: String = Spec::bytes(
            "Terminal session id to close (owned child session by default, or any idle repo-scoped session when allow_repo_session is true)",
            1,
            64,
        ),
        allow_repo_session: Option<bool> = Spec::flag(
            "Allow closing a repo-scoped terminal session in this trusted repository that was not spawned as a direct child (default false)",
        ),
        force_busy: Option<bool> = Spec::flag(
            "When allow_repo_session is true, close even if a command is currently running (default false)",
        ),
        caller_session_id: Option<String> = Spec::bytes(
            "Optional parent session id override; defaults to WAYLODE_TERMINAL_SESSION (or GITPULSE_TERMINAL_SESSION) from the environment",
            1,
            64,
        ),
        caller_token: Option<String> = Spec::bytes(
            "Optional parent session capability token override; defaults to WAYLODE_SESSION_TOKEN (or GITPULSE_SESSION_TOKEN) from the environment",
            1,
            128,
        ),
    }
}

tool_args! {
    struct WorktreeInboxArgs {
        repo_path: String = repo_spec(),
        agent_id: Option<String> = Spec::bytes(
            "Optional agent identifier to filter direct and broadcast messages; omit to read all bus messages",
            1,
            128,
        ),
        since_seq: Option<u64> = Spec::int(
            "Return messages with seq strictly greater than since_seq (default 0)",
            0,
            MAX_REVISION,
        ),
        limit: Option<u32> = Spec::int(
            "Maximum messages to return (default 100, max 256)",
            1,
            crate::engine::agent_bus::MAX_BUS_MESSAGES as u64,
        ),
        thread_key: Option<String> = Spec::bytes(
            "Optional thread key to filter messages within a specific thread",
            1,
            80,
        ),
    }
}

tool_args! {
    struct InboxPostArgs {
        repo_path: String = repo_spec(),
        from_agent: String = Spec::bytes("Sender agent identifier", 1, 128),
        thread_key: String = Spec::bytes("Unique thread slug/key for persistent conversation", 1, 80),
        kind: Option<String> = Spec::bytes("Message kind: ask, note, or reply (default 'ask')", 1, 64),
        title: Option<String> = Spec::bytes("Concise title or summary", 1, 128),
        body: String = Spec::bytes(
            "Message or ask body (Markdown or JSON structured ask)",
            1,
            crate::engine::agent_bus::MAX_MESSAGE_BODY_BYTES,
        ),
        to_agent: Option<String> = Spec::bytes(
            "Optional recipient agent identifier (null for broadcast/developer)",
            1,
            128,
        ),
        branch: Option<String> = Spec::bytes("Optional branch name", 1, 256),
    }
}

tool_args! {
    struct InboxReadArgs {
        repo_path: String = repo_spec(),
        thread_key: Option<String> = Spec::bytes("Optional thread key to filter specific conversation", 1, 80),
        status: Option<String> = Spec::bytes("Status filter: 'open', 'answered', 'withdrawn', or 'all'", 1, 32),
        agent_id: Option<String> = Spec::bytes("Optional agent filter", 1, 128),
        kind: Option<String> = Spec::bytes("Optional message kind filter (e.g. 'ask', 'reply', 'handoff')", 1, 64),
        peer: Option<String> = Spec::bytes("Optional peer filter matching sender or recipient", 1, 128),
        unread_only: Option<bool> = Spec::flag("When true, keep only threads containing unread messages for agent_id/peer"),
        include_messages: Option<bool> = Spec::flag("Include full message timeline in each thread (default true)"),
        limit: Option<u32> = Spec::int("Maximum number of threads to return (default 100)", 1, 256),
    }
}

tool_args! {
    struct InboxWithdrawArgs {
        repo_path: String = repo_spec(),
        from_agent: String = Spec::bytes("Agent withdrawing the ask", 1, 128),
        thread_key: String = Spec::bytes("Thread key of the ask to withdraw", 1, 80),
        reason: String = Spec::bytes("Reason for withdrawing the ask", 1, 600),
    }
}

tool_args! {
    struct InboxAnswerArgs {
        repo_path: String = repo_spec(),
        from_agent: String = Spec::bytes("Agent identifier answering the ask", 1, 128),
        thread_key: String = Spec::bytes("Thread key of the ask to answer", 1, 80),
        body: String = Spec::bytes(
            "Answer body (Markdown or structured JSON)",
            1,
            crate::engine::agent_bus::MAX_MESSAGE_BODY_BYTES,
        ),
    }
}

const KICKOFF_PROVIDERS: &[&str] = &["claude", "agy", "codex"];
const PEER_PROVIDERS: &[&str] = &["claude", "agy", "antigravity", "codex", "cursor"];
const KICKOFF_SPAWN_SURFACES: &[&str] = &["terminal", "managed"];
const KICKOFF_PERMISSION_MODES: &[&str] = &["edit", "auto_review", "preapproved", "ask", "inspect"];
const PEER_SURFACES: &[&str] = &["terminal", "managed", "external_cli", "ide"];
const PEER_WAKE_MODES: &[&str] = &["boundary", "auto"];
const PEER_SPLIT_SCOPES: &[&str] = &["mine"];

tool_args! {
    struct KickoffAgentArgs {
        repo_path: String = repo_spec(),
        from_agent: String = Spec::bytes("Orchestrator or sender agent identifier", 1, 128),
        to_agent: String = Spec::bytes("Target worker agent identifier to kick off", 1, 128),
        task_id: String = task_ref_spec("Board task or subtask id to delegate to the target agent"),
        provider: Option<String> = Spec::one_of(
            "Agent harness provider ('claude', 'agy', or 'codex')",
            KICKOFF_PROVIDERS,
        ),
        spawn: Option<String> = Spec::one_of(
            "Optional unattended launch surface ('terminal' or 'managed')",
            KICKOFF_SPAWN_SURFACES,
        ),
        branch: Option<String> = Spec::bytes(
            "Target branch for the worker lane (defaults to feat/<task_id>)",
            1,
            256,
        ),
        instructions: Option<String> = Spec::bytes(
            "Detailed handoff instructions or context for the worker",
            1,
            8_192,
        ),
        claimed_files: Option<Vec<String>> = Spec::bytes_array(
            "Pre-edit file paths reserved for this worker lane",
            64,
            512,
        ),
        claimed_symbols: Option<Vec<String>> = Spec::bytes_array(
            "Symbols reserved for this worker lane",
            64,
            256,
        ),
        permission_mode: Option<String> = Spec::one_of(
            "Permission mode for managed kickoff ('edit', 'auto_review', 'preapproved', 'ask', or 'inspect'; default 'edit')",
            KICKOFF_PERMISSION_MODES,
        ),
        isolate_worktree: Option<bool> = Spec::flag(
            "Provision or reuse an isolated worktree for the target branch before registering the lane and spawning (default true)",
        ),
        force: Option<bool> = Spec::flag(
            "Override the 3-layer preflight conflict gate when true (default false refuses on conflict without mutating worktrees or task state)",
        ),
    }
}

tool_args! {
    struct CampaignAuditArgs {
        repo_path: String = repo_spec(),
        since_seq: Option<u64> = Spec::int(
            "Return BULLETIN entries with seq strictly greater than since_seq (default 0)",
            0,
            MAX_REVISION,
        ),
        limit: Option<u32> = Spec::int(
            "Maximum BULLETIN entries to return (default 100, max 256)",
            1,
            crate::engine::campaign_formal::MAX_CAMPAIGN_AUDIT_ITEMS as u64,
        ),
    }
}

tool_args! {
    pub(crate) struct AgentRegisterArgs {
        repo_path: String = repo_spec(),
        peer_id: Option<String> = Spec::bytes(
            "Explicit peer identifier (defaults to <provider>:<session_or_pid>)",
            1,
            128,
        ),
        provider: Option<String> = Spec::one_of(
            "Agent runtime provider ('claude', 'agy', 'antigravity', 'codex', or 'cursor'; inferred from existing session when omitted)",
            PEER_PROVIDERS,
        ),
        surface: Option<String> = Spec::one_of(
            "Execution surface ('terminal', 'managed', 'external_cli', or 'ide')",
            PEER_SURFACES,
        ),
        provider_session_id: Option<String> = Spec::bytes(
            "Canonical UUID of the Claude session_id or Antigravity conversationId",
            1,
            64,
        ),
        terminal_session_id: Option<String> = Spec::bytes(
            "GitPulse terminal session identifier when hosted in a terminal tab",
            1,
            128,
        ),
        run_id: Option<String> = Spec::bytes(
            "Workbench run identifier when bound to a workbench run",
            1,
            128,
        ),
        role: Option<String> = Spec::bytes(
            "Peer role label for addressing (e.g. 'reviewer', 'implementer', 'planner')",
            1,
            64,
        ),
        branch: Option<String> = Spec::bytes(
            "Branch this peer is working on (defaults to current worktree HEAD branch)",
            1,
            256,
        ),
        wake_mode: Option<String> = Spec::one_of(
            "Delivery wake mode ('boundary' for hook boundaries only, 'auto' to opt into idle async/auto wake)",
            PEER_WAKE_MODES,
        ),
        pid: Option<u32> = Spec::int(
            "Live agent OS process id for liveness reconciliation",
            1,
            u32::MAX as u64,
        ),
        claimed_files: Option<Vec<String>> = Spec::bytes_array(
            "Optional pre-edit file paths claimed by this peer",
            64,
            512,
        ),
        claimed_symbols: Option<Vec<String>> = Spec::bytes_array(
            "Optional symbols claimed by this peer",
            64,
            256,
        ),
        model: Option<String> = Spec::bytes(
            "Model this peer runs on, shown to other peers (at most 64 bytes; an empty string clears it). Registering again updates it",
            0,
            64,
        ),
        skills: Option<Vec<String>> = Spec::bytes_array(
            "Short skill tokens other peers can filter by (a-z, 0-9, '-', '_', '.', ':', '/', '+'; at most 16 tokens of 32 bytes; an empty list clears them). Registering again replaces them",
            16,
            32,
        ),
        status_note: Option<String> = Spec::bytes(
            "One line on what this peer is doing, shown to other peers (cut to 280 characters; an empty string clears it). Register again to update it",
            0,
            1120,
        ),
        availability: Option<String> = Spec::bytes(
            "Optional peer availability ('available', 'busy', or 'away')",
            1,
            16,
        ),
        current_task_id: Option<String> = Spec::bytes(
            "Optional task identifier currently owned by this peer",
            1,
            128,
        ),
        current_task_summary: Option<String> = Spec::bytes(
            "Optional short summary of current task work",
            1,
            512,
        ),
        capabilities: Option<Vec<String>> = Spec::bytes_array(
            "Optional capability tags ('idle_wake', 'ungated', 'gating:<label>', 'idle_wake_label:<label>', 'max_continuations:<n>')",
            16,
            128,
        ),
        workspace_paths: Option<Vec<String>> = Spec::bytes_array(
            "Optional workspace repository paths hosted in this session",
            32,
            1024,
        ),
    }
}

tool_args! {
    pub(crate) struct AgentPeersArgs {
        repo_path: String = repo_spec(),
        provider: Option<String> = Spec::one_of(
            "Optional provider filter ('claude', 'agy', 'antigravity', 'codex', or 'cursor')",
            PEER_PROVIDERS,
        ),
        include_exited: Option<bool> = Spec::flag(
            "Also list what the default listing hides: exited non-resumable peers, dormant Antigravity IDE conversations (nobody is in them right now), and resumable sessions idle for over 24 hours. The default listing counts what it hid under discovery (exited_hidden, dormant_hidden, stale_resumable_hidden) (default false)",
        ),
        skill: Option<String> = Spec::bytes(
            "Optional skill filter: only peers that advertised this skill token through waylode_agent_register",
            1,
            32,
        ),
        split: Option<String> = Spec::one_of(
            "Optional scope 'mine': only peers registered from the other panes of the caller's own terminal split group in the Waylode app (the caller is identified by WAYLODE_TERMINAL_SESSION, else by its agent process). The answer gains a split object: state in_split, not_in_split or unknown, the group, and every pane with the live peers registered from it (a pane with none runs no reachable agent). unknown (the app is not running, never published, or cannot vouch for the pane) sets ok false. Split membership is the app's claim, no more private than 'all'",
            PEER_SPLIT_SCOPES,
        ),
    }
}

/// Output schema of `waylode_agent_status`, built in parts: one `json!` for the whole shape
/// exceeds the macro's recursion limit.
fn agent_status_output_schema() -> Value {
    let recipient = json!({
        "type": "object",
        "properties": {
            "peer_id": { "type": "string" },
            "session_id": { "type": ["string", "null"] },
            "read": { "type": "boolean", "description": "Read by this recipient: its receipt's read stamp, else the message's read_by" },
            "read_at_ms": { "type": ["integer", "null"], "description": "When the receipt says it was read" },
            "receipt": { "type": "boolean", "description": "Whether a delivery receipt exists for this message and recipient; false means delivery and read come from the message itself" },
            "delivery_outcome": { "type": ["string", "null"], "description": "The delivery outcome the receipt recorded" },
            "mailbox_deposited": { "type": ["boolean", "null"] },
            "delivered_at_ms": { "type": ["integer", "null"] },
            "mailbox": {
                "type": "string",
                "enum": ["pending", "claimed", "absent", "expired", "no_session", "unavailable"]
            }
        },
        "required": ["peer_id", "session_id", "read", "mailbox"]
    });
    let message = json!({
        "type": "object",
        "properties": {
            "seq": { "type": "integer", "minimum": 1 },
            "msg_id": { "type": "string" },
            "kind": { "type": "string" },
            "from": { "type": "string" },
            "to": { "type": ["string", "null"] },
            "broadcast": { "type": "boolean" },
            "thread_key": { "type": ["string", "null"] },
            "hop": { "type": ["integer", "null"], "minimum": 0 },
            "max_hops": { "type": ["integer", "null"], "minimum": 0 },
            "auto_wake_suppressed": { "type": "boolean" },
            "created_at_ms": { "type": "integer", "minimum": 0 },
            "read_by": { "type": "array", "items": { "type": "string" } },
            "recipients": { "type": "array", "items": recipient },
            "delivery_expired": { "type": ["object", "null"] }
        },
        "required": [
            "seq", "msg_id", "kind", "from", "to", "broadcast", "thread_key", "hop",
            "max_hops", "auto_wake_suppressed", "created_at_ms", "read_by",
            "recipients", "delivery_expired"
        ]
    });
    json!({
        "type": "object",
        "properties": {
            "ok": { "type": "boolean" },
            "repo_path": { "type": "string" },
            "msg_id": { "type": ["string", "null"] },
            "thread_key": { "type": ["string", "null"] },
            "for_peer": { "type": ["string", "null"] },
            "total": { "type": "integer", "minimum": 0 },
            "shown": { "type": "integer", "minimum": 0 },
            "truncated": { "type": "boolean" },
            "messages": { "type": "array", "items": message }
        },
        "required": ["ok", "repo_path", "total", "shown", "truncated", "messages"]
    })
}

tool_args! {
    pub(crate) struct AgentStatusArgs {
        repo_path: String = repo_spec(),
        msg_id: Option<String> = Spec::bytes(
            "The msg_id of a sent message to report on (pass this or thread_key)",
            1,
            64,
        ),
        thread_key: Option<String> = Spec::bytes(
            "Report on every retained message of this thread (pass this or msg_id)",
            1,
            80,
        ),
        for_peer: Option<String> = Spec::bytes(
            "Optional recipient filter: peer_id, role, or session id of one recipient",
            1,
            128,
        ),
    }
}

tool_args! {
    pub(crate) struct AgentDeregisterArgs {
        repo_path: String = repo_spec(),
        peer_id: String = Spec::bytes(
            "Peer selector to remove from peers.json (peer_id, provider_session_id, terminal_session_id, or run_id)",
            1,
            128,
        ),
        release_lane: Option<bool> = Spec::flag(
            "Also release matching lane claims in claims.json (default true)",
        ),
    }
}

tool_args! {
    pub(crate) struct AgentSendArgs {
        repo_path: String = repo_spec(),
        from_peer: String = Spec::bytes("Sender peer or agent identifier", 1, 128),
        to_peer: Option<String> = Spec::bytes(
            "Target peer selector (peer_id, provider_session_id, terminal_session_id, run_id, role, branch, bare provider when unambiguous, or 'all' to broadcast to all live peers except from_peer). A single selector that matches both a live and a dormant or exited peer picks the live one (live, then dormant, then resumable). 'provider:<name>' (a prefix, so peer ids containing a colon are unaffected) fans out to every live peer of that provider except the sender, at most 32 and live peers only; no live peer, or more than 32, is refused. 'split:mine' fans out to every live peer registered from another pane of the caller's own terminal split group in the Waylode app, never the caller's own pane, at most 32; split_unknown, not_in_split and no_live_split_peers are refused, never a silent empty send. Provide either to_peer or to_peers",
            1,
            128,
        ),
        to_peers: Option<Vec<String>> = Spec::bytes_array(
            "Optional list of target peer selectors for multi-peer fan-out (mutually exclusive with to_peer)",
            32,
            128,
        ),
        body: String = Spec::bytes(
            "Message payload in Markdown or structured text",
            1,
            crate::engine::agent_bus::MAX_MESSAGE_BODY_BYTES,
        ),
        kind: Option<String> = Spec::bytes(
            "Message kind ('note', 'ask', 'reply', or 'handoff'; default 'note')",
            1,
            64,
        ),
        thread_key: Option<String> = Spec::bytes(
            "Optional conversation thread key for grouping multi-turn replies",
            1,
            80,
        ),
        msg_id: Option<String> = Spec::bytes(
            "Optional idempotency message identifier (1-64 ASCII letters, digits, '-' or '_')",
            1,
            64,
        ),
        in_reply_to: Option<String> = Spec::bytes(
            "msg_id of the bus message this answers (1-64 ASCII letters, digits, '-' or '_'). It must still be on the bus; it supplies thread_key when none is given and sets the hop to its hop + 1",
            1,
            64,
        ),
        hop: Option<u32> = Spec::int(
            "Explicit hop count. The count is the highest of this, the in_reply_to message's hop + 1, the thread's last hop + 1 and 1, so an explicit hop can raise it but never lower it (a 0 is raised to 1)",
            0,
            32,
        ),
        max_hops: Option<u32> = Spec::int(
            "Maximum automatic wake hops before pausing for human review (default 6)",
            1,
            32,
        ),
        handoff_id: Option<String> = Spec::bytes(
            "Optional structured work handoff identifier associated with this message",
            1,
            64,
        ),
    }
}

const HANDOFF_ACTIONS: &[&str] = &[
    "offer", "accept", "decline", "progress", "complete", "fail", "block", "cancel", "list",
];

tool_args! {
    pub(crate) struct AgentHandoffArgs {
        repo_path: String = repo_spec(),
        action: Option<String> = Spec::one_of(
            "What to do (default 'offer'). 'offer' hands work to one peer; the addressee 'accept's, 'decline's or reports 'progress'; the addressee ends it with 'complete' (a verified done), 'fail' or 'block' ('block' stays open and resumes with 'progress'); the offerer may 'cancel' while it is open; 'list' reads the handoff records",
            HANDOFF_ACTIONS,
        ),
        handoff_id: Option<String> = Spec::bytes(
            "The handoff to act on (required for every action but 'offer' and 'list'). On 'offer', an optional id (1-64 ASCII letters, digits, '-' or '_'; generated when omitted; an id is used once)",
            1,
            64,
        ),
        from_peer: Option<String> = Spec::bytes(
            "Offering peer or agent identifier (required for 'offer'); on any other action, the acting peer when actor_peer is omitted",
            1,
            128,
        ),
        to_peer: Option<String> = Spec::bytes(
            "Receiving peer selector (required for 'offer'): peer_id, provider_session_id, role, branch, or a bare provider when unambiguous. A handoff goes to exactly one peer, and a single selector prefers a live peer over a dormant or resumable one; use waylode_agent_send to reach several",
            1,
            128,
        ),
        actor_peer: Option<String> = Spec::bytes(
            "The peer acting on an existing handoff (accept, decline, progress, complete, fail, block, cancel). Defaults to from_peer, then peer",
            1,
            128,
        ),
        peer: Option<String> = Spec::bytes(
            "On 'list', only handoffs this peer offered or was offered; on any other action, the acting peer when neither actor_peer nor from_peer is given",
            1,
            128,
        ),
        status: Option<String> = Spec::bytes(
            "On 'list', only handoffs in this status (offered, accepted, declined, in_progress, blocked, completed, failed, cancelled)",
            1,
            32,
        ),
        title: Option<String> = Spec::bytes("One-line statement of the work being handed off (required for 'offer')", 1, 256),
        summary: Option<String> = Spec::bytes(
            "Detailed scope and context for the receiver ('offer'; the title when omitted). On complete, fail, block and cancel it is the result summary when result_summary is omitted",
            1,
            4096,
        ),
        acceptance: Option<Vec<String>> = Spec::bytes_array(
            "What the receiver must show for the work to count as done (an agent's 'offer' needs at least one criterion)",
            crate::engine::handoff::MAX_ACCEPTANCE,
            crate::engine::handoff::MAX_ACCEPTANCE_BYTES,
        ),
        acceptance_criteria: Option<Vec<String>> = Spec::bytes_array(
            "Alias of acceptance, kept for callers of the earlier handoff tool; pass one of the two",
            crate::engine::handoff::MAX_ACCEPTANCE,
            crate::engine::handoff::MAX_ACCEPTANCE_BYTES,
        ),
        files: Option<Vec<String>> = Spec::bytes_array(
            "Repository-relative files the work concerns; with include_uncommitted, each is added to the snapshot even if untracked",
            crate::engine::handoff::MAX_FILES,
            crate::engine::handoff::MAX_FILE_BYTES,
        ),
        symbols: Option<Vec<String>> = Spec::bytes_array("Qualified symbols the work concerns", 64, 256),
        include_uncommitted: Option<bool> = Spec::flag(
            "Share the sender's tracked changes plus the named files as a commit under refs/waylode/handoffs/<handoff_id>, without touching the sender's index, worktree or branch (default false)",
        ),
        force_ignored: Option<bool> = Spec::flag(
            "With include_uncommitted, also snapshot named files the repository's .gitignore ignores (default false: they are refused). It never overrides secret-like names (.env, keys, credentials): those are always refused",
        ),
        steps: Option<Vec<String>> = Spec::bytes_array(
            "Suggested steps for the receiver",
            crate::engine::handoff::MAX_STEPS,
            crate::engine::handoff::MAX_STEP_BYTES,
        ),
        notes: Option<String> = Spec::bytes(
            "Free-form context for the receiver",
            1,
            crate::engine::handoff::MAX_NOTES_BYTES,
        ),
        verification_commands: Option<Vec<String>> = Spec::bytes_array(
            "Commands the receiver can run to check the work",
            16,
            512,
        ),
        task_id: Option<String> = Spec::bytes("Board task this handoff is for", 1, 128),
        branch: Option<String> = Spec::bytes("Branch the work belongs on", 1, 256),
        worktree_path: Option<String> = path_spec("Worktree the work is in; the offer reads the base commit there"),
        base_commit: Option<String> = Spec::bytes(
            "An optional check on 'offer': when given it must be the sender's HEAD (full or abbreviated commit id). The base a result is verified against is always HEAD at offer time",
            1,
            128,
        ),
        head_commit: Option<String> = Spec::bytes(
            "The commit the work ends at: the full 40 or 64 digit id, required for 'complete'. Checked against the offer's base",
            1,
            64,
        ),
        result_summary: Option<String> = Spec::bytes(
            "What was done or why it stopped (required for complete, fail and block)",
            1,
            crate::engine::handoff::MAX_SUMMARY_BYTES,
        ),
        evidence: Option<Vec<String>> = Spec::bytes_array(
            "Commands run or checks made, one line each, for complete, fail and block",
            crate::engine::handoff::MAX_EVIDENCE,
            crate::engine::handoff::MAX_EVIDENCE_BYTES,
        ),
        transfer_claims: Option<bool> = Spec::flag(
            "On 'offer', move the listed files' and symbols' claims from from_peer to to_peer when the handoff is accepted",
        ),
    }
}

const HANDOFF_RESULT_STATUSES: &[&str] = &crate::engine::handoff::ResultStatus::NAMES;

tool_args! {
    pub(crate) struct AgentResultArgs {
        repo_path: String = repo_spec(),
        from_peer: String = Spec::bytes("Sender peer or agent identifier reporting the result", 1, 128),
        handoff_id: String = Spec::bytes("The handoff_id this answers, from the handoff message", 1, 64),
        status: String = Spec::one_of(
            "How the handoff ended ('done', 'blocked', 'failed' or 'cancelled'). 'done' is accepted only with a head_oid that exists here and descends from the handoff's base_oid",
            HANDOFF_RESULT_STATUSES,
        ),
        head_oid: Option<String> = Spec::bytes(
            "Full 40 or 64 digit commit id the work ends at (required for 'done')",
            1,
            64,
        ),
        branch: Option<String> = Spec::bytes("Branch holding the work", 1, 256),
        summary: String = Spec::bytes(
            "What was done or why it stopped",
            1,
            crate::engine::handoff::MAX_SUMMARY_BYTES,
        ),
        evidence: Option<Vec<String>> = Spec::bytes_array(
            "Commands run or checks made, one line each",
            crate::engine::handoff::MAX_EVIDENCE,
            crate::engine::handoff::MAX_EVIDENCE_BYTES,
        ),
    }
}

tool_args! {
    pub(crate) struct AgentInboxArgs {
        repo_path: String = repo_spec(),
        for_peer: String = Spec::bytes(
            "Recipient peer_id, role, or agent identifier reading its inbox",
            1,
            128,
        ),
        provider_session_id: Option<String> = Spec::bytes(
            "Optional canonical UUID of the session's mailbox to deduplicate and cross-ack",
            1,
            64,
        ),
        since_seq: Option<u64> = Spec::int(
            "Return bus messages strictly after this sequence number (default 0). To page, pass the previous result's next_since_seq, not latest_seq",
            0,
            MAX_REVISION,
        ),
        since_mailbox_ms: Option<u64> = Spec::int(
            "Skip mailbox-only envelopes (a person's message, or a peer/steward message whose bus row was evicted; they have no bus seq) created at or before this Unix time in milliseconds (default 0, skip none). Pass the previous result's mailbox_cursor_ms",
            0,
            MAX_REVISION,
        ),
        thread_key: Option<String> = Spec::bytes(
            "Optional conversation thread filter",
            1,
            80,
        ),
        include_broadcasts: Option<bool> = Spec::flag(
            "Include broadcast coordination messages where to_agent is null (default false)",
        ),
        ack: Option<bool> = Spec::flag(
            "Acknowledge returned messages across agent_bus and agent_mailbox (default false: a read only peeks, so reading never consumes the owner's messages)",
        ),
        limit: Option<u32> = Spec::int("Maximum messages to return (default 50)", 1, 256),
    }
}

tool_args! {
    pub(crate) struct AgentPeekArgs {
        repo_path: String = repo_spec(),
        for_peer: String = Spec::bytes(
            "Recipient peer_id, role, or agent identifier whose inbox to peek without acknowledging",
            1,
            128,
        ),
        provider_session_id: Option<String> = Spec::bytes(
            "Optional canonical UUID of the session's mailbox to deduplicate",
            1,
            64,
        ),
        since_seq: Option<u64> = Spec::int(
            "Return bus messages strictly after this sequence number (default 0). To page, pass the previous result's next_since_seq",
            0,
            MAX_REVISION,
        ),
        since_mailbox_ms: Option<u64> = Spec::int(
            "Skip mailbox-only envelopes created at or before this Unix time in milliseconds (default 0, skip none)",
            0,
            MAX_REVISION,
        ),
        thread_key: Option<String> = Spec::bytes(
            "Optional conversation thread filter",
            1,
            80,
        ),
        include_broadcasts: Option<bool> = Spec::flag(
            "Include broadcast coordination messages where to_agent is null (default false)",
        ),
        limit: Option<u32> = Spec::int("Maximum messages to return (default 50)", 1, 256),
    }
}

tool_args! {
    pub(crate) struct AgentWaitArgs {
        repo_path: String = repo_spec(),
        for_peer: String = Spec::bytes(
            "Recipient peer_id, role, or agent identifier waiting for a peer message",
            1,
            128,
        ),
        provider_session_id: Option<String> = Spec::bytes(
            "Optional canonical UUID of the session's mailbox to watch and cross-ack",
            1,
            64,
        ),
        since_seq: Option<u64> = Spec::int(
            "Wait for bus messages strictly after this sequence number (default 0). To wait without consuming, pass ack=false with the previous result's next_since_seq and mailbox_cursor_ms",
            0,
            MAX_REVISION,
        ),
        since_mailbox_ms: Option<u64> = Spec::int(
            "Ignore mailbox-only envelopes (a person's message, or a peer/steward message whose bus row was evicted; they have no bus seq) created at or before this Unix time in milliseconds (default 0, ignore none). Pass the previous result's mailbox_cursor_ms",
            0,
            MAX_REVISION,
        ),
        thread_key: Option<String> = Spec::bytes(
            "Optional conversation thread filter",
            1,
            80,
        ),
        include_broadcasts: Option<bool> = Spec::flag(
            "Wake on broadcast coordination messages where to_agent is null (default false)",
        ),
        timeout_ms: Option<u64> = Spec::int(
            "Maximum milliseconds to wait (clamped to <= 45000ms and server budget - 5000ms; default 15000)",
            0,
            60_000,
        ),
        ack: Option<bool> = Spec::flag(
            "Acknowledge returned messages across agent_bus and agent_mailbox (default true: a wait consumes what it returns, since a non-acking wait would return the same message again; pass ack=false with since_seq and since_mailbox_ms to wait without consuming)",
        ),
        kinds: Option<Vec<String>> = Spec::bytes_array(
            "Optional message kind filter (e.g. ['ask', 'handoff', 'reply'])",
            16,
            64,
        ),
        from_peer: Option<String> = Spec::bytes(
            "Optional sender peer filter (peer_id, role, or session id)",
            1,
            128,
        ),
        reply_to: Option<String> = Spec::bytes(
            "Optional parent msg_id filter matching replies on that thread",
            1,
            64,
        ),
        limit: Option<u32> = Spec::int("Maximum messages to return on wake (default 20)", 1, 256),
    }
}

tool_args! {
    struct WorktreeOverlaySyncArgs {
        repo_path: String = repo_spec(),
        worktree_path: Option<String> = path_spec(
            "Optional target worktree path within the same repository family (defaults to repo_path)",
        ),
    }
}

tool_args! {
    struct HostLoadArgs {
        repo_path: Option<String> = Spec::chars(
            "Optional repository path for caller context (host pressure is machine-wide)",
            1,
            MAX_ARG_CHARS as usize,
        ),
    }
}

const TEARDOWN_MODES: &[&str] = &["single", "idle_repo_sessions"];

tool_args! {
    struct SessionTeardownArgs {
        repo_path: String = repo_spec(),
        terminal_session_id: Option<String> = Spec::bytes(
            "Optional Waylode terminal session id to close in this trusted repository",
            1,
            128,
        ),
        run_id: Option<String> = Spec::bytes(
            "Optional Manvi managed run id to stop",
            1,
            128,
        ),
        peer_id: Option<String> = Spec::bytes(
            "Optional peer id to deregister from peers.json (and release lane claims if release_lane is true)",
            1,
            128,
        ),
        mode: Option<String> = Spec::one_of(
            "Teardown mode: 'single' (default) acts on named terminal_session_id/run_id/peer_id; 'idle_repo_sessions' closes all idle non-caller terminal sessions in this repository",
            TEARDOWN_MODES,
        ),
        force_busy: Option<bool> = Spec::flag(
            "Allow closing sessions that are currently running a command (default false: busy sessions are skipped or refused)",
        ),
        dry_run: Option<bool> = Spec::flag(
            "Report which idle sessions would be closed without terminating them (default false)",
        ),
        release_lane: Option<bool> = Spec::flag(
            "When peer_id is provided, also release its lane claim in claims.json (default true)",
        ),
        caller_session_id: Option<String> = Spec::bytes(
            "Optional caller session id to protect from teardown (defaults to WAYLODE_TERMINAL_SESSION)",
            1,
            64,
        ),
        caller_token: Option<String> = Spec::bytes(
            "Optional caller session token override (defaults to WAYLODE_SESSION_TOKEN)",
            1,
            128,
        ),
    }
}

tool_args! {
    struct MergeBatchLaneArg {
        branch: String = Spec::bytes("Source branch name to land in FIFO order", 1, 256),
        worktree_path: Option<String> = path_spec("Optional worktree path for this lane"),
        source_oid: Option<String> = Spec::bytes(
            "Optional expected 40-char commit OID of branch tip (refuses with 'moved' if tip changed)",
            1,
            64,
        ),
        squash: Option<bool> = Spec::flag(
            "Squash lane commits into a single commit on target_branch (default false)",
        ),
        commit_message: Option<String> = Spec::chars(
            "Optional commit message when squash is true",
            1,
            4096,
        ),
        hot_files: Option<Vec<String>> = Spec::bytes_array(
            "Optional repo-relative hot file paths requiring cross-process FIFO tickets",
            64,
            512,
        ),
        verify_in_scratch: Option<bool> = Spec::flag(
            "Check the candidate out in a pooled scratch worktree and run the repository's CI steps against it before advancing target_branch. A failing check, or one with no steps to run, refuses the landing; a passing one records it as verified and advances refs/gitpulse/green. Passing false is refused on protected branches. The check can take as long as the repository's gate (default true)",
        ),
    }
}

tool_args! {
    struct WorktreeMergeBatchArgs {
        repo_path: String = repo_spec(),
        target_branch: Option<String> = Spec::bytes(
            "Target branch to land into (defaults to repository default base branch)",
            1,
            256,
        ),
        lanes: Vec<MergeBatchLaneArg> = Spec::ObjArray {
            desc: "Ordered lanes to coalesce and land through the batched ODB landing queue (1 to 32 lanes)",
            min_items: 1,
            max_items: 32,
            item: MergeBatchLaneArg::object_schema,
        },
        remove_worktrees: Option<bool> = Spec::flag(
            "Remove clean lane worktrees and delete their branches after landing (default false; respects lockedBranch/archive/ and creates backup refs)",
        ),
    }
}

tool_args! {
    struct ExternalConflictPairArg {
        target_a: String = Spec::bytes(
            "First conflicting target (branch, commit, or worktree path)",
            1,
            4096,
        ),
        target_b: String = Spec::bytes(
            "Second conflicting target (branch, commit, or worktree path)",
            1,
            4096,
        ),
        source: Option<String> = Spec::bytes(
            "Optional conflict source label (default 'git_merge_tree')",
            1,
            128,
        ),
        paths: Option<Vec<String>> = Spec::bytes_array(
            "Optional conflicting repo-relative file paths",
            128,
            512,
        ),
    }
}

tool_args! {
    struct MergeQueuePlanArgs {
        repo_path: String = repo_spec(),
        target_branch: Option<String> = Spec::bytes(
            "Target base branch or ref to plan against (defaults to repository default base branch)",
            1,
            256,
        ),
        targets: Vec<String> = Spec::StrArray {
            desc: "Candidate targets (branches, commits, or worktree paths) to order and partition into conflict-free batches (1 to 32 targets)",
            min_items: 1,
            max_items: 32,
            item_min: 1,
            item_max: 4096,
            unit: validate::Unit::Bytes,
        },
        external_conflicts: Option<Vec<ExternalConflictPairArg>> = Spec::ObjArray {
            desc: "Optional external conflict pairs (e.g. from git merge-tree) to incorporate into the conflict matrix",
            min_items: 0,
            max_items: 128,
            item: ExternalConflictPairArg::object_schema,
        },
        budget_ms: Option<u64> = Spec::int(
            "Wall-clock planning budget in milliseconds (default 2000, max 15000)",
            1,
            devmap_query::DEFAULT_MERGE_QUEUE_BUDGET_MS,
        ),
    }
}

const LAND_PROPOSAL_ACTIONS: &[&str] = &["list", "read", "decide", "drop", "land"];
const LAND_PROPOSAL_ORIGINS: &[&str] = &["human", "model", "cache"];
const LAND_PROPOSAL_CHOICES: &[&str] = &["accept_proposal", "ours", "theirs"];

tool_args! {
    struct LandProposalResolutionArg {
        file_path: String = Spec::bytes("Repo-relative conflicted file path", 1, 1024),
        choice: String = Spec::one_of(
            "Resolution choice: 'accept_proposal', 'ours', or 'theirs'",
            LAND_PROPOSAL_CHOICES,
        ),
        revision: Option<String> = Spec::bytes(
            "Optional optimistic-concurrency file revision from proposal snapshot",
            1,
            128,
        ),
        hold_reason: Option<String> = Spec::bytes(
            "Optional non-empty hold reason; any held file blocks landing",
            1,
            512,
        ),
    }
}

tool_args! {
    struct LandProposalsArgs {
        repo_path: String = repo_spec(),
        action: String = Spec::one_of(
            "Action to perform: 'list' proposals, 'read' a proposal package, 'decide' auto-land eligibility, 'drop' a proposal ref via CAS, or 'land' a verified resolved proposal via CAS",
            LAND_PROPOSAL_ACTIONS,
        ),
        branch: Option<String> = Spec::bytes(
            "Optional branch filter (for list) or branch name (with source_oid for read/drop, or fallback target_branch for land)",
            1,
            256,
        ),
        target_branch: Option<String> = Spec::bytes(
            "Target branch to land into for action 'land' (falls back to branch when omitted)",
            1,
            256,
        ),
        source_oid: Option<String> = Spec::bytes(
            "40-character commit OID for read/drop/land when ref_name is omitted",
            1,
            64,
        ),
        ref_name: Option<String> = Spec::bytes(
            "Exact proposal ref (refs/gitpulse/proposals/<hash16>/<oid>) for read/drop/land",
            1,
            256,
        ),
        include_blobs: Option<bool> = Spec::flag(
            "Include UTF-8 file contents (bounded) when action is 'read' (default false)",
        ),
        candidate_tree_oid: Option<String> = Spec::bytes(
            "Candidate merged tree OID (40-char lowercase hex) for action 'decide'",
            1,
            64,
        ),
        verified_tree_oid: Option<String> = Spec::bytes(
            "Verified tree OID (40-char lowercase hex) for action 'decide'",
            1,
            64,
        ),
        tree_oid: Option<String> = Spec::bytes(
            "Optional tree OID (40/64-char lowercase hex) that 'resolutions' are expected to build for action 'land'; the tree is always rebuilt and a mismatch is refused",
            1,
            64,
        ),
        expected_proposal_commit_oid: Option<String> = Spec::bytes(
            "Optional expected proposal commit OID for CAS check on action 'land'",
            1,
            64,
        ),
        expected_target_tip_oid: Option<String> = Spec::bytes(
            "Optional expected target branch tip OID for CAS check on action 'land'",
            1,
            64,
        ),
        resolutions: Option<Vec<LandProposalResolutionArg>> = Spec::ObjArray {
            desc: "Per-file resolution choices the landed tree is built from; required for action 'land', one per conflicted file",
            min_items: 1,
            max_items: 512,
            item: LandProposalResolutionArg::object_schema,
        },
        resolver: Option<String> = Spec::bytes(
            "Optional Resolver trailer value for the landed commit on action 'land'",
            1,
            256,
        ),
        requested_by: Option<String> = Spec::bytes(
            "Optional Requested-By trailer value for the landed commit on action 'land'",
            1,
            256,
        ),
        commit_message: Option<String> = Spec::chars(
            "Optional commit message subject for action 'land'",
            1,
            4096,
        ),
        origin: Option<String> = Spec::one_of(
            "Resolution origin for action 'decide': 'human', 'model', or 'cache'",
            LAND_PROPOSAL_ORIGINS,
        ),
        held: Option<bool> = Spec::flag(
            "Whether any conflicted file has a hold/disagreement for action 'decide' or 'land' (default false)",
        ),
        policy_allows_auto_land: Option<bool> = Spec::flag(
            "Whether repository policy permits auto-landing without explicit verification for action 'decide' (default false)",
        ),
    }
}

tool_args! {
    struct StackInfoArgs {
        repo_path: String = repo_spec(),
        branch: Option<String> = Spec::bytes(
            "Optional branch name to filter the stack hierarchy around",
            1,
            256,
        ),
    }
}

tool_args! {
    struct StackRestackArgs {
        repo_path: String = repo_spec(),
        branch: String = Spec::bytes("Local branch name to restack onto its parent", 1, 256),
        onto: String = Spec::bytes("Target base branch or commit OID to restack onto", 1, 256),
        fork_point: Option<String> = Spec::bytes(
            "Optional explicit upstream fork-point commit OID",
            1,
            256,
        ),
    }
}

tool_args! {
    struct CheckpointRestoreArgs {
        repo_path: String = repo_spec(),
        checkpoint_ref: Option<String> = Spec::bytes(
            "Turn checkpoint ref (refs/gitpulse/turns/...) or checkpoint id from waylode_turn_checkpoints to restore",
            1,
            512,
        ),
        worktree_path: Option<String> = path_spec(
            "Optional worktree path within the repository family (defaults to repo_path)",
        ),
        force: Option<bool> = Spec::flag(
            "Overwrite uncommitted changes in the worktree (default false)",
        ),
        op_snapshot_ref: Option<String> = Spec::bytes(
            "Op snapshot ref (refs/gitpulse/ops/<seq>) or numeric seq to atomically undo via CAS",
            1,
            256,
        ),
        list_op_snapshots: Option<bool> = Spec::flag(
            "List recent refs/gitpulse/ops/* snapshots instead of restoring (default false)",
        ),
    }
}

tool_args! {
    struct WorktreeCommitArgs {
        repo_path: String = repo_spec(),
        worktree_path: Option<String> = path_spec(
            "Optional worktree path within the repository family to commit inside (defaults to repo_path)",
        ),
        message: String = Spec::chars("Commit message", 1, 16_384),
        paths: Option<Vec<String>> = Spec::bytes_array(
            "Optional repo-relative file paths to stage before committing (mutually exclusive with stage_all: true)",
            256,
            1024,
        ),
        stage_all: Option<bool> = Spec::flag(
            "Stage all tracked modifications and non-ignored untracked files via git add --all before committing (default false)",
        ),
        amend: Option<bool> = Spec::flag(
            "Amend HEAD commit instead of creating a new commit (default false)",
        ),
        allow_secrets: Option<bool> = Spec::flag(
            "Reserved flag; secret-scan overrides require explicit human confirmation in the Waylode desktop UI and are refused over MCP (default false)",
        ),
        session_id: Option<String> = Spec::bytes(
            "Optional Waylode session ID to record in refs/notes/gitpulse/sessions for deterministic commit provenance",
            1,
            256,
        ),
        actor_kind: Option<String> = Spec::bytes(
            "Optional actor kind for session provenance (e.g. 'agent', 'human'; defaults to 'agent' when session_id is provided)",
            1,
            64,
        ),
        transcript_path: Option<String> = path_spec(
            "Optional transcript file path associated with the committing session",
        ),
        summary: Option<String> = Spec::chars(
            "Optional short summary of the session episode recorded on the commit note",
            1,
            512,
        ),
    }
}

tool_args! {
    struct CodeintelImpactArgs {
        repo_path: String = repo_spec(),
        target: String = path_spec("Symbol or file path"),
        budget: Option<u32> = budget_spec(),
    }
}

tool_args! {
    struct CodeintelDependenciesArgs {
        repo_path: String = repo_spec(),
        file_path: String = path_spec("Repo-relative file whose dependencies to read"),
        budget: Option<u32> = budget_spec(),
    }
}

tool_args! {
    struct CodeintelTraceArgs {
        repo_path: String = repo_spec(),
        from: String = path_spec("Symbol to trace from"),
        to: String = path_spec("Symbol to trace to"),
        budget: Option<u32> = budget_spec(),
    }
}

tool_args! {
    struct SuspectsArgs {
        repo_path: String = repo_spec(),
        symptom: String = path_spec("Symbol that is misbehaving — a qualified node id, or a bare name"),
        since: String = path_spec("Revision the window opens at (a commit, tag or branch)"),
        // Bounded, like every other numeric argument here. The cone grows with
        // depth and each file it reaches costs a `git blame` subprocess, so an
        // unbounded depth is an unbounded amount of work asked for by one
        // integer. Ten is already far past the point where a dependency chain
        // explains a regression.
        depth: Option<u32> = Spec::int(
            "How many call edges out from the symptom to follow (default 3)",
            1,
            10,
        ),
    }
}

tool_args! {
    struct ProvenanceArgs {
        repo_path: String = repo_spec(),
        commit_sha: String = path_spec("Commit SHA"),
        base_branch: Option<String> = path_spec("Base branch to compute distance against (default HEAD)"),
    }
}

tool_args! {
    struct LandedArgs {
        repo_path: String = repo_spec(),
        commit: String = path_spec("Commit (SHA or any revision) to ask about"),
        base: Option<String> = path_spec("Base branch or revision it should have landed on (default HEAD)"),
    }
}

tool_args! {
    pub(crate) struct ClaimTransferArgs {
        repo_path: String = repo_spec(),
        from_peer: String = Spec::bytes("Current claim owner peer/agent identifier", 1, 128),
        to_peer: String = Spec::bytes("Recipient peer/agent identifier", 1, 128),
        files: Option<Vec<String>> = Spec::bytes_array("Repository-relative file paths to transfer", 64, 512),
        symbols: Option<Vec<String>> = Spec::bytes_array("Symbol names to transfer", 64, 256),
        worktree_path: Option<String> = path_spec("Optional destination worktree path for recipient lane"),
    }
}

tool_args! {
    struct CodeintelBlastArgs {
        repo_path: String = repo_spec(),
        since: Option<String> = path_spec("Optional base revision for diff range (defaults to working tree + staged changes when omitted)"),
        at: Option<String> = path_spec("Optional commit or target revision for diff range"),
        depth: Option<u32> = Spec::int(
            "Maximum caller hop depth in code graph (default 3, max 10)",
            1,
            10,
        ),
    }
}

tool_args! {
    struct AwakeStatusArgs {
        repo_path: Option<String> = Spec::bytes(
            "Optional repository path (ignored; Keep Awake is host-wide)",
            1,
            4096,
        ),
    }
}

tool_args! {
    struct AwakeSessionArgs {
        action: String = Spec::one_of(
            "Keep Awake session action: 'start', 'extend', or 'end'",
            &["start", "extend", "end"],
        ),
        duration_secs: Option<u64> = Spec::int(
            "Session or extension duration in seconds (60..=86400)",
            crate::desktop::awake::model::MIN_DURATION_SECS as i64,
            crate::desktop::awake::model::MAX_DURATION_SECS,
        ),
        auto_agents: Option<bool> = Spec::flag(
            "Use Auto-Agents mode for 'start' (ends when agents go idle after grace window)",
        ),
        screen_awake: Option<bool> = Spec::flag(
            "Also prevent display sleep while open during 'start'",
        ),
        repo_path: Option<String> = Spec::bytes(
            "Optional repository path (ignored; Keep Awake is host-wide)",
            1,
            4096,
        ),
    }
}

tool_args! {
    struct PrListArgs {
        repo_path: String = repo_spec(),
        state: Option<String> = Spec::one_of(
            "Pull request state filter (default 'open')",
            &["open", "closed", "merged", "all"],
        ),
        limit: Option<u64> = Spec::int(
            "Maximum number of pull requests to return (1..=50, default 30)",
            1,
            50,
        ),
    }
}

tool_args! {
    struct PrViewArgs {
        repo_path: String = repo_spec(),
        number: u64 = Spec::int("Pull request number", 1, u32::MAX as u64),
    }
}

tool_args! {
    struct PrChecksArgs {
        repo_path: String = repo_spec(),
        number: u64 = Spec::int("Pull request number", 1, u32::MAX as u64),
        include_annotations: Option<bool> = Spec::flag(
            "Fetch Check Run annotations via gh api for failing checks (default false)",
        ),
        include_logs: Option<bool> = Spec::flag(
            "Fetch cached Actions job logs and failed step summaries for failing checks (default false)",
        ),
    }
}

tool_args! {
    struct PrPreflightArgs {
        repo_path: String = repo_spec(),
        number: Option<u64> = Spec::int(
            "Optional open pull request number; omit to preflight the current local branch before creating a PR",
            1,
            u32::MAX as u64,
        ),
        base_ref: Option<String> = path_spec(
            "Optional target base branch override (defaults to the PR base branch or repository default branch)",
        ),
    }
}

tool_args! {
    struct PrOrderArgs {
        repo_path: String = repo_spec(),
        pr_numbers: Option<Vec<String>> = Spec::bytes_array(
            "Optional subset of open pull request numbers as decimal strings to analyze",
            crate::github::pr_order::MAX_ORDER_PRS,
            32,
        ),
    }
}

tool_args! {
    struct PrTriageArgs {
        repo_path: String = repo_spec(),
        pr_number: Option<u64> = Spec::int(
            "Optional pull request number for local ref resolution (refs/waylode/pr/<n>/head)",
            1,
            u32::MAX as u64,
        ),
        base_ref: Option<String> = path_spec(
            "Optional base branch or ref name for local diff scope",
        ),
        head_ref: Option<String> = path_spec(
            "Optional head branch or ref name for local diff scope",
        ),
        head_oid: Option<String> = Spec::chars(
            "Optional head commit OID for exact local commit resolution",
            4,
            64,
        ),
        paths: Option<Vec<String>> = Spec::bytes_array(
            "Optional list of changed relative file paths when pull request refs are not fetched locally",
            crate::lappi::pr_triage::MAX_REPORT_FILES,
            1024,
        ),
        pr_numbers: Option<Vec<String>> = Spec::bytes_array(
            "Optional list of pull request numbers as decimal strings for budgeted local batch triage",
            crate::lappi::pr_triage::MAX_BATCH_PRS,
            32,
        ),
        batch: Option<bool> = Spec::flag(
            "Run budgeted batch local triage over pr_numbers or all locally fetched PR refs (default false)",
        ),
    }
}

tool_args! {
    struct PrCreateArgs {
        repo_path: String = repo_spec(),
        title: String = Spec::chars("Pull request title", 1, 256),
        body: Option<String> = Spec::chars("Pull request description body", 0, 65536),
        base: String = path_spec("Target base branch on GitHub"),
        draft: Option<bool> = Spec::flag("Create as a draft pull request (default false)"),
        override_preflight: Option<bool> = Spec::flag(
            "Explicitly bypass fail-closed local preflight gate (default false)",
        ),
        override_reason: Option<String> = Spec::chars(
            "Optional justification recorded when override_preflight is true",
            0,
            512,
        ),
    }
}

tool_args! {
    struct PrReviewArgs {
        repo_path: String = repo_spec(),
        number: u64 = Spec::int("Pull request number", 1, u32::MAX as u64),
        verdict: String = Spec::one_of(
            "Review verdict: 'approve', 'request_changes', or 'comment'",
            &["approve", "request_changes", "comment"],
        ),
        body: Option<String> = Spec::chars(
            "Review comment body (required for 'comment' and 'request_changes')",
            0,
            65536,
        ),
    }
}

tool_args! {
    struct PrMergeArgs {
        repo_path: String = repo_spec(),
        number: u64 = Spec::int("Pull request number", 1, u32::MAX as u64),
        method: Option<String> = Spec::one_of(
            "Merge strategy: 'squash' (default), 'merge', or 'rebase'",
            &["squash", "merge", "rebase"],
        ),
        delete_branch: Option<bool> = Spec::flag(
            "Delete the head branch after merging (default false)",
        ),
        head_oid: String = Spec::bytes(
            "Full 40- or 64-character hex head commit SHA to pin via --match-head-commit",
            40,
            64,
        ),
        override_preflight: Option<bool> = Spec::flag(
            "Explicitly bypass fail-closed local preflight conflict/stale-head check (default false)",
        ),
        override_reason: Option<String> = Spec::chars(
            "Optional justification recorded when override_preflight is true",
            0,
            512,
        ),
    }
}

tool_args! {
    struct PrSyncArgs {
        repo_path: String = repo_spec(),
        remote: Option<String> = path_spec(
            "Optional Git remote name to fetch PR refs from (default: origin)",
        ),
        pr_numbers: Option<Vec<String>> = Spec::bytes_array(
            "Optional subset of pull request numbers as decimal strings to fetch",
            256,
            32,
        ),
        offline: Option<bool> = Spec::flag(
            "Skip network fetch and report already-fetched local PR refs only (default false)",
        ),
    }
}

tool_args! {
    struct PrListRefsArgs {
        repo_path: String = repo_spec(),
        base_ref: Option<String> = path_spec(
            "Optional base branch ref override (defaults to repository default branch)",
        ),
        locked_branches: Option<Vec<String>> = Spec::bytes_array(
            "Optional extra branch names treated as locked-in",
            64,
            256,
        ),
    }
}

tool_args! {
    struct PrClusterArgs {
        repo_path: String = repo_spec(),
        base_ref: Option<String> = path_spec(
            "Optional base branch ref override (defaults to repository default branch)",
        ),
        locked_branches: Option<Vec<String>> = Spec::bytes_array(
            "Optional extra branch names treated as locked-in",
            64,
            256,
        ),
    }
}

tool_args! {
    struct PrPlanDryRunArgs {
        repo_path: String = repo_spec(),
        base_ref: Option<String> = path_spec(
            "Optional base branch ref override (defaults to repository default branch)",
        ),
        merge_method: Option<String> = Spec::one_of(
            "Merge strategy: 'squash' (default), 'merge', or 'rebase'",
            &["squash", "merge", "rebase"],
        ),
        delete_branch: Option<bool> = Spec::flag(
            "Schedule non-locked head branch deletion after merge (default false)",
        ),
        locked_branches: Option<Vec<String>> = Spec::bytes_array(
            "Optional extra branch names treated as locked-in and protected from deletion",
            64,
            256,
        ),
        dependency_policy: Option<String> = Spec::one_of(
            "Dependency blocking policy: 'strict' (default; blocks downstream PRs on skipped DevMap/stacked upstreams and cycles) or 'stacked_only' (blocks only on git-ancestry stacked_on parents; changes plan_hash)",
            &["strict", "stacked_only"],
        ),
    }
}

tool_args! {
    struct PrExpectedHeadShaArgs {
        pr_number: u64 = Spec::int("Pull request number", 1, u32::MAX as u64),
        head_sha: String = Spec::bytes(
            "Expected full 40- or 64-character hex head commit SHA",
            40,
            64,
        ),
    }
}

tool_args! {
    struct PrExecutePlanArgs {
        repo_path: String = repo_spec(),
        plan_hash: Option<String> = Spec::bytes(
            "SHA-256 plan_hash returned by waylode_pr_plan_dry_run (required; omitting returns a typed missing_plan_hash refusal)",
            0,
            128,
        ),
        approval_receipt: Option<String> = Spec::chars(
            "Explicit human approval receipt naming the plan it approves: it must contain the first 12 characters of plan_hash (required; omitting returns missing_approval_receipt, not naming the plan returns invalid_approval_receipt)",
            0,
            256,
        ),
        approved_by: Option<String> = Spec::chars(
            "Optional reviewer or operator name recorded with the approval receipt",
            1,
            128,
        ),
        base_ref: Option<String> = path_spec(
            "Optional base branch ref override (defaults to repository default branch)",
        ),
        merge_method: Option<String> = Spec::one_of(
            "Merge strategy: 'squash' (default), 'merge', or 'rebase'",
            &["squash", "merge", "rebase"],
        ),
        delete_branch: Option<bool> = Spec::flag(
            "Delete non-locked head branches after merging (default false; locked branches are never deleted)",
        ),
        locked_branches: Option<Vec<String>> = Spec::bytes_array(
            "Optional extra branch names treated as locked-in and protected from deletion",
            64,
            256,
        ),
        dependency_policy: Option<String> = Spec::one_of(
            "Dependency blocking policy matching the approved dry-run plan: 'strict' (default) or 'stacked_only'",
            &["strict", "stacked_only"],
        ),
        expected_head_shas: Option<Vec<PrExpectedHeadShaArgs>> = Spec::ObjArray {
            desc: "Pinned PR head SHAs verified in addition to plan_hash; every PR the plan merges or closes must be pinned to its reviewed head (an unpinned one returns an unpinned_head_sha refusal)",
            min_items: 0,
            max_items: 256,
            item: PrExpectedHeadShaArgs::object_schema,
        },
        rate_limit_delay_ms: Option<u64> = Spec::int(
            "Optional spacing between remote mutations in milliseconds (default 500)",
            0,
            60_000,
        ),
        admin: Option<bool> = Spec::flag(
            "Always rejected if true; --admin bypass is forbidden for PR orchestration",
        ),
    }
}

tool_args! {
    struct BestOfNListArgs {
        repo_path: String = repo_spec(),
    }
}

tool_args! {
    struct BestOfNCandidateSpecArgs {
        id: String = Spec::bytes("Unique candidate identifier (e.g. 'claude-a')", 1, 64),
        provider: String = Spec::one_of(
            "Supported headless candidate provider: 'claude' or 'codex'",
            &["claude", "codex"],
        ),
        model: Option<String> = Spec::bytes("Optional model override for the provider", 1, 128),
    }
}

tool_args! {
    struct BestOfNStartArgs {
        repo_path: String = repo_spec(),
        title: String = Spec::chars("Short title for the Best-of-N race", 1, 200),
        prompt: String = Spec::chars("Task prompt given to every candidate", 1, 16_384),
        candidates: Vec<BestOfNCandidateSpecArgs> = Spec::ObjArray {
            desc: "Candidate specifications to race in parallel isolated worktrees (2..=4)",
            min_items: 2,
            max_items: 4,
            item: BestOfNCandidateSpecArgs::object_schema,
        },
        user_consented_multi_agent: bool = Spec::flag(
            "Explicit user consent confirming parallel multi-agent candidate execution (must be true)",
        ),
    }
}

tool_args! {
    struct BestOfNRaceArgs {
        repo_path: String = repo_spec(),
        race_id: String = Spec::bytes("Best-of-N race identifier", 1, 128),
    }
}

tool_args! {
    struct BestOfNVerifyArgs {
        repo_path: String = repo_spec(),
        race_id: String = Spec::bytes("Best-of-N race identifier", 1, 128),
        candidate_id: String = Spec::bytes("Candidate identifier within the race", 1, 64),
    }
}

tool_args! {
    struct BestOfNPromoteArgs {
        repo_path: String = repo_spec(),
        race_id: String = Spec::bytes("Best-of-N race identifier", 1, 128),
        candidate_id: String = Spec::bytes("Winning candidate identifier to promote", 1, 64),
        target_branch: Option<String> = path_spec(
            "Optional target branch override (defaults to race base branch)",
        ),
    }
}

tool_args! {
    struct BestOfNRecordRunArgs {
        repo_path: String = repo_spec(),
        race_id: String = Spec::bytes("Best-of-N race identifier", 1, 128),
        candidate_id: String = Spec::bytes("Candidate identifier within the race", 1, 64),
        status: String = Spec::one_of(
            "How the finished run ended; 'failed' and 'cancelled' are both recorded as a failed candidate",
            &["succeeded", "failed", "cancelled"],
        ),
        cost_usd: Option<f32> = Spec::Num {
            desc: "Optional estimated cost in USD",
            min: 0.0,
            max: 10_000.0,
        },
        elapsed_ms: Option<u64> = Spec::int("Optional elapsed runtime in milliseconds", 0, 86_400_000),
        error: Option<String> = Spec::chars(
            "Optional detail for a failed or cancelled run; refused with status 'succeeded'",
            0,
            2048,
        ),
    }
}

fn awake_sudoers_output_schema() -> Value {
    let mut props = serde_json::Map::new();
    for (k, v) in [
        ("supported", json!({ "type": "boolean" })),
        ("installed", json!({ "type": "boolean" })),
        ("username", json!({ "type": "string" })),
        ("sudoersPath", json!({ "type": "string" })),
        ("installCommand", json!({ "type": "string" })),
        ("uninstallCommand", json!({ "type": "string" })),
        (
            "uninstallBlockedReason",
            json!({ "type": ["string", "null"] }),
        ),
        ("probeError", json!({ "type": ["string", "null"] })),
        ("backstopInstalled", json!({ "type": "boolean" })),
        ("backstopCurrent", json!({ "type": "boolean" })),
        ("foreignSleepDisabled", json!({ "type": "boolean" })),
    ] {
        props.insert(k.into(), v);
    }
    json!({
        "type": "object",
        "properties": Value::Object(props),
        "required": [
            "supported", "installed", "username", "sudoersPath",
            "installCommand", "uninstallCommand", "uninstallBlockedReason",
            "probeError", "backstopInstalled", "backstopCurrent", "foreignSleepDisabled"
        ]
    })
}

fn awake_snapshot_output_schema() -> Value {
    let mut props = serde_json::Map::new();
    let mut put = |k: &str, v: Value| {
        props.insert(k.to_string(), v);
    };
    put("supported", json!({ "type": "boolean" }));
    put("active", json!({ "type": "boolean" }));
    put("tier", json!({ "type": "string" }));
    put("sessionId", json!({ "type": ["string", "null"] }));
    put("mode", json!({ "type": ["object", "null"] }));
    put("startedAtUnixMs", json!({ "type": ["integer", "null"] }));
    put("expiresAtUnixMs", json!({ "type": ["integer", "null"] }));
    put("remainingSecs", json!({ "type": ["integer", "null"] }));
    put("screenAwake", json!({ "type": "boolean" }));
    put("lidState", json!({ "type": ["string", "null"] }));
    put("batteryPct", json!({ "type": ["integer", "null"] }));
    put("batteryCharging", json!({ "type": ["boolean", "null"] }));
    put("batteryPresent", json!({ "type": ["boolean", "null"] }));
    put("instantWatts", json!({ "type": ["number", "null"] }));
    put("thermalState", json!({ "type": ["string", "null"] }));
    put("lowPowerMode", json!({ "type": ["boolean", "null"] }));
    put("sleepDisabled", json!({ "type": ["boolean", "null"] }));
    put("foreignSleepDisabled", json!({ "type": "boolean" }));
    put("displayDarkened", json!({ "type": "boolean" }));
    put("displayRestoreRefused", json!({ "type": "boolean" }));
    put("keyboardRestoreRefused", json!({ "type": "boolean" }));
    put("frozenCount", json!({ "type": "integer", "minimum": 0 }));
    put("dockerFrozen", json!({ "type": "boolean" }));
    put(
        "waitingAudioDevices",
        json!({
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "saveId": { "type": "integer", "minimum": 0 },
                    "deviceUid": { "type": "string" },
                    "name": { "type": "string" }
                },
                "required": ["saveId", "deviceUid", "name"]
            }
        }),
    );
    put(
        "throttledBrowsers",
        json!({
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "bundleId": { "type": "string" },
                    "name": { "type": "string" },
                    "pid": { "type": "integer" },
                    "flags": { "type": "array", "items": { "type": "string" } },
                    "startedAtUs": { "type": "integer", "minimum": 0 }
                },
                "required": ["bundleId", "name", "pid", "flags", "startedAtUs"]
            }
        }),
    );
    put("sudoers", awake_sudoers_output_schema());
    put("backstopArmed", json!({ "type": "boolean" }));
    put("hotspotActive", json!({ "type": "boolean" }));
    put("hotspotLastError", json!({ "type": ["string", "null"] }));
    put("lastEndReason", json!({ "type": ["string", "null"] }));
    put("lastEndOutcome", json!({ "type": ["object", "null"] }));
    put("lastError", json!({ "type": ["string", "null"] }));
    put(
        "warnings",
        json!({ "type": "array", "items": { "type": "string" } }),
    );

    json!({
        "type": "object",
        "properties": Value::Object(props),
        "required": [
            "supported", "active", "tier", "sessionId", "mode", "startedAtUnixMs",
            "expiresAtUnixMs", "remainingSecs", "screenAwake", "lidState",
            "batteryPct", "batteryCharging", "batteryPresent", "instantWatts",
            "thermalState", "lowPowerMode", "sleepDisabled", "foreignSleepDisabled",
            "displayDarkened", "displayRestoreRefused", "keyboardRestoreRefused",
            "frozenCount", "dockerFrozen", "waitingAudioDevices", "throttledBrowsers",
            "sudoers", "backstopArmed", "hotspotActive", "hotspotLastError",
            "lastEndReason", "lastEndOutcome", "lastError", "warnings"
        ]
    })
}

/// Read a tool's arguments, which [`validate_arguments`] has already accepted.
///
/// Extraction repeats none of the bounds; it refuses what a schema cannot say
/// about Rust: a number that is not exactly an integer, one too wide for its
/// target, a string over a byte bound. Never a default in place of a refusal.
pub(crate) fn parse<T: ToolArgs>(name: &str, arguments: &Value) -> Result<T, String> {
    T::from_args(arguments).map_err(|violations| validate::refusal(name, &violations))
}

/// The shape every code-intelligence tool returns.
///
/// `available` is required because it is the field that separates "the graph
/// says there are none" from "there is no graph": an `items: []` on its own
/// reads as the first when it means the second.
fn codeintel_output() -> Value {
    json!({
        "type": "object",
        "properties": {
            "available": { "type": "boolean" },
            "source_freshness": {
                "type": "object",
                "description": "Whole-tree freshness for the answered generation. fresh=null plus reason means the check did not run.",
                "properties": {
                    "fresh": { "type": ["boolean", "null"] },
                    "generation_id": { "type": ["integer", "null"] },
                    "reason": { "type": ["string", "null"] }
                },
                "required": ["fresh"]
            },
            "reason": { "type": ["string", "null"] },
            "items": { "type": "array" },
            "total": { "type": "integer" },
            "shown": { "type": "integer" },
            "truncated": { "type": "boolean" },
            "overlay_note": { "type": ["string", "null"], "description": "Present when uncommitted-overlay symbols were included by a fallback scan, or the overlay or live change list was unreadable, failed or capped: the answer is then not a plain index read. Not an early stop (that is `walk_incomplete`)." }
        },
        "required": ["available", "source_freshness", "items", "total", "shown", "truncated"]
    })
}

/// `deferred`: present and true only on a facet whose own Git read the spawn
/// gate deferred (and that stayed deferred after one retry).
fn deferred_property() -> Value {
    json!({ "type": "boolean", "description": "Present and true only when a Git read was deferred under load (and stayed deferred after one retry); nothing was examined, so ask again after retry_after_ms." })
}

/// `retry_after_ms`: what accompanies [`deferred_property`].
fn retry_after_property() -> Value {
    json!({ "type": "integer", "minimum": 0, "description": "With deferred: the soonest worth asking again, one refill interval of the spawn rate budget." })
}

/// An evidence or gap row of `waylode_task_view`: open, declaring only the
/// optional record of a cut `data_json` / `evidence_json`.
fn task_view_row_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "data_json_truncated": {
                "type": ["object", "null"],
                "description": "Null when the row's JSON text is whole. Otherwise `kept` of `total` top-level elements (array) or members (object) remain, of a text that was `bytes` long.",
                "properties": {
                    "kept": { "type": "integer" },
                    "total": { "type": "integer" },
                    "bytes": { "type": "integer" }
                }
            }
        }
    })
}

/// The properties a ledger answer carries about how current and how whole it
/// is: [`crate::ledger::Freshness`] flattened into the object, shared by the
/// status, insights and ledger-page schemas so the three cannot drift.
fn freshness_properties() -> Value {
    json!({
        "as_of": { "type": ["string", "null"], "description": "`ts_utc` of the newest event row this read could see; null for an empty or unreadable ledger. When the newest row was appended, not the time of the event it describes." },
        "last_catch_up": { "type": ["string", "null"], "description": "When the last catch-up pass completed, by `last_catch_up_basis`: `catch_up_state` is the newest completion a pass persisted; `newest_row` is a lower bound taken from the newest event row (no pass persisted, and blind to passes that found nothing to write); `none` is null." },
        "last_catch_up_basis": { "type": "string", "enum": ["catch_up_state", "newest_row", "none"] },
        "stale": { "type": "boolean", "description": "True when no evidence of a recorder (the newer of `last_catch_up` and `as_of`) is within `stale_after_secs`, when there is none, or when it cannot be trusted (future-dated, unparseable, unreadable). Never false for a read that could not run." },
        "stale_reason": { "type": "string", "description": "Why `stale` is true; empty when false." },
        "stale_after_secs": { "type": "integer" },
        "freshness_ok": { "type": "boolean", "description": "False when the ledger could not be read to compute freshness; `stale` is then true." },
        "freshness_error": { "type": "string" },
        "catch_up": {
            "type": ["object", "null"],
            "description": "What the persisted catch-up passes covered, summed over worktrees; null when none persisted. `transcripts_unlisted` counts transcript files the corpus walk saw and did not list (depth bound or file cap); `skipped_lines` counts lines this build could not read. `truncated` is true when any pass was cut short or left files unlisted.",
            "properties": {
                "worktrees": { "type": "integer" },
                "truncated": { "type": "boolean" },
                "recorded": { "type": "integer" },
                "transcripts": { "type": "integer" },
                "transcripts_listed": { "type": "integer" },
                "transcripts_unlisted": { "type": "integer" },
                "skipped_lines": { "type": "integer" },
                "failed_records": { "type": "integer" },
                "error": { "type": "string" },
                "stale_worktrees": { "type": "integer", "description": "Rows whose last completed pass is older than `stale_after_secs` (idle or removed worktrees): counted, left out of the figures. The figures are per ledger, not per worktree." },
                "future_dated_worktrees": { "type": "integer", "description": "Rows dated in the future (a skewed clock): flagged, left out of the figures and of freshness." }
            }
        }
    })
}

/// [`freshness_properties`] for a freshness block whose `freshness_error` can
/// be a deferral (the read of the ledger's address was deferred under load), so
/// it may carry the deferral fields.
fn ledger_freshness_properties() -> Value {
    let mut properties = freshness_properties();
    properties["deferred"] = deferred_property();
    properties["retry_after_ms"] = retry_after_property();
    properties
}

/// One property of [`freshness_properties`], for a schema that lists them
/// beside its own.
fn freshness_field(name: &str) -> Value {
    freshness_properties()[name].clone()
}

/// The `ledger` facet of `waylode_status` and `waylode_insights`
/// ([`crate::ledger::LedgerStatus`]): deferral fields, the fields it always
/// had, and the additive honesty fields.
fn ledger_facet_output() -> Value {
    let mut facet = deferrable_object();
    if let (Some(target), Some(extra)) = (
        facet["properties"].as_object_mut(),
        freshness_properties().as_object(),
    ) {
        for (key, value) in extra {
            target.insert(key.clone(), value.clone());
        }
    }
    facet["properties"]["recording"] = json!({ "type": "boolean", "description": "True only when this process is writing the ledger. Never true from a read-only open: see `recording_state`." });
    facet["properties"]["recording_state"] = json!({ "type": "string", "enum": ["readable", "unknown"], "description": "`readable`: the ledger opened read-only, so its rows can be read; who is recording is not known. `unknown`: no ledger, or it could not be opened (see `error`)." });
    facet["properties"]["dropped"] = json!({ "type": "integer", "description": "Appends dropped by THIS process; see `dropped_scope`." });
    facet["properties"]["dropped_scope"] = json!({ "type": "string", "enum": ["this_process"], "description": "Drops are counted in memory per process. A reader that never appends reports 0 whatever another process dropped; 0 is never \"nothing was dropped anywhere\"." });
    facet
}

/// An open object facet that can carry the deferral fields.
fn deferrable_object() -> Value {
    json!({
        "type": "object",
        "properties": {
            "deferred": deferred_property(),
            "retry_after_ms": retry_after_property()
        }
    })
}

/// The `agents` facet: it states no cause of its own, so a deferral shows on
/// it and on `live` and each `live.kinds` entry that carries the cause.
fn agents_output() -> Value {
    let mut agents = deferrable_object();
    agents["properties"]["live"] = json!({
        "type": "object",
        "properties": {
            "deferred": deferred_property(),
            "retry_after_ms": retry_after_property(),
            "kinds": { "type": "array", "items": deferrable_object() }
        }
    });
    agents
}

/// The shape of a facet that reports its own scan failure.
fn ok_error_output(extra: Value, required: &[&str]) -> Value {
    let mut properties = json!({
        "ok": { "type": "boolean" },
        "error": { "type": "string" }
    });
    if let (Some(target), Some(source)) = (properties.as_object_mut(), extra.as_object()) {
        for (key, value) in source {
            target.insert(key.clone(), value.clone());
        }
    }
    let mut names = vec!["ok".to_string(), "error".to_string()];
    names.extend(required.iter().map(|s| s.to_string()));
    json!({ "type": "object", "properties": properties, "required": names })
}

/// Opt-in bounded DevMap blast summary returned inside `waylode_change_context`
/// when `include_blast: true`.
fn change_context_blast_output() -> Value {
    let freshness = json!({
        "type": "object",
        "properties": {
            "available": { "type": "boolean" },
            "is_fresh": { "type": ["boolean", "null"] },
            "source_freshness": { "type": ["boolean", "null"] },
            "analyzer_freshness": { "type": ["boolean", "null"] },
            "pending_count": { "type": ["integer", "null"] },
            "generation_id": { "type": ["integer", "null"] },
            "freshness_reason": { "type": "string" },
            "reason": { "type": "string" }
        },
        "required": [
            "available",
            "is_fresh",
            "source_freshness",
            "analyzer_freshness",
            "pending_count",
            "generation_id"
        ]
    });
    json!({
        "type": "object",
        "description": "Opt-in bounded DevMap blast summary (`complete`, `unattributed`, impacted symbols, affected tests, and index `freshness`). Present only when `include_blast: true` and the store is available.",
        "properties": {
            "change": { "type": "string" },
            "complete": { "type": "boolean" },
            "truncated": { "type": "boolean" },
            "seeds_count": { "type": "integer", "minimum": 0 },
            "impacted_count": { "type": "integer", "minimum": 0 },
            "unattributed_count": { "type": "integer", "minimum": 0 },
            "impacted": { "type": "array" },
            "unattributed": { "type": "array" },
            "affected_tests": { "type": "array" },
            "walk_incomplete": { "type": "string" },
            "freshness": freshness
        },
        "required": [
            "change",
            "complete",
            "truncated",
            "seeds_count",
            "impacted_count",
            "unattributed_count",
            "impacted",
            "unattributed",
            "affected_tests",
            "freshness"
        ]
    })
}

/// The collision facet ([`insights::CollisionRisk`]): the answer of
/// `waylode_collision_risk`, and the `collisions` field of
/// `waylode_change_context`, which carries the whole facet so its rows keep
/// the `ok` and coverage counts that say whether anything was looked at.
fn collision_risk_output() -> Value {
    ok_error_output(
        json!({
            "overlapping_files": { "type": "integer" },
            "worktrees_involved": { "type": "integer" },
            "scanned_worktrees": { "type": "integer" },
            "unscanned_worktrees": { "type": "integer" },
            "failed_worktrees": { "type": "integer" },
            "missing_worktrees": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Registered, unlocked worktrees whose directory no longer exists (git lists them as prunable). They hold no files, so they cannot collide: they are neither failed nor unscanned and do not set `truncated`. `git worktree prune` clears them. A locked worktree whose directory is gone may be on a volume that is not mounted, so it counts in `failed_worktrees` instead."
            },
            "truncated": { "type": "boolean" },
            "items": { "type": "array" },
            "shared_worktree_files": { "type": "integer" },
            "shared_worktrees": { "type": "array" },
            "sessions_ok": { "type": "boolean" },
            "sessions_error": { "type": "string" },
            "file_claims": { "type": "array" },
            "claims_error": { "type": "string" },
            "claims_total": { "type": "integer" },
            "claims_truncated": { "type": "boolean" },
            "deferred": deferred_property(),
            "retry_after_ms": retry_after_property()
        }),
        &[
            "overlapping_files",
            "scanned_worktrees",
            "unscanned_worktrees",
            "failed_worktrees",
            "items",
            "shared_worktree_files",
            "shared_worktrees",
            "sessions_ok",
        ],
    )
}

/// Advertised tools, in a stable order so clients can cache the catalog.
///
/// Built once. The catalog is ~11 KB of `json!` and every `tools/call` used to
/// rebuild all of it just to find one tool's `inputSchema` to validate against
/// — measured at 68 µs per call, which is most of the cost of rejecting a bad
/// argument. It is immutable and compiled in, so there is nothing to invalidate.
pub fn tools() -> Vec<Value> {
    let hide_devmap = suppress_devmap_tools();
    #[allow(unused_mut)]
    let mut base: Vec<Value> = catalog()
        .iter()
        .filter(|entry| {
            !hide_devmap
                || !entry["name"]
                    .as_str()
                    .is_some_and(|n| devmap_parity::TOOL_NAMES.contains(&n))
        })
        .cloned()
        .collect();
    #[cfg(feature = "research-watchdog")]
    if crate::engine::research_watchdog::is_runtime_flag_enabled() {
        base.push(watchdog_status_tool_definition());
    }
    if !expose_legacy_aliases() {
        return base;
    }
    let mut expanded = Vec::with_capacity(base.len() * 2);
    expanded.extend(base.iter().cloned());
    for entry in &base {
        if let Some(name) = entry["name"].as_str() {
            if let Some(rest) = name.strip_prefix(TOOL_PREFIX) {
                let mut alias = entry.clone();
                alias["name"] = json!(format!("{TOOL_ALIAS_PREFIX}{rest}"));
                let desc = alias["description"].as_str().unwrap_or("");
                alias["description"] = json!(format!("[DEPRECATED alias for {name}] {desc}"));
                expanded.push(alias);
            }
        }
    }
    expanded
}

/// The catalog itself, borrowed. Callers that only read it should use this and
/// skip the clone.
fn catalog() -> &'static [Value] {
    static CATALOG: std::sync::OnceLock<Vec<Value>> = std::sync::OnceLock::new();
    CATALOG.get_or_init(build_tools)
}

/// Read-only Study 008 watchdog status tool definition, advertised only when
/// built with `--features research-watchdog` AND `WAYLODE_RESEARCH_WATCHDOG=1`.
#[cfg(feature = "research-watchdog")]
fn watchdog_status_tool_definition() -> Value {
    tool(
        "waylode_watchdog_status",
        "Read-only deterministic watchdog status",
        "Strictly read-only Study 008 deterministic watchdog status sweep over claims.json, peers.json, and canonical v2 watchdog.json (zero working-tree or Git-ref mutations). Active only when built with --features research-watchdog and WAYLODE_RESEARCH_WATCHDOG=1.",
        RepoArgs::properties(),
        &RepoArgs::required(),
        json!({
            "type": "object",
            "properties": {
                "ok": { "type": "boolean" },
                "repo_path": { "type": "string" },
                "collision_push_enabled": { "type": "boolean" },
                "report": { "type": "object" }
            },
            "required": ["ok", "repo_path", "collision_push_enabled", "report"]
        }),
    )
}

/// Best-effort debounced proactive collision push triggered on claim mutations
/// when built with `--features research-watchdog` and `WAYLODE_RESEARCH_WATCHDOG=1`
/// (and `WAYLODE_RESEARCH_WATCHDOG_DISABLE_PUSH != 1`).
#[cfg(feature = "research-watchdog")]
pub(crate) fn maybe_trigger_claim_collision_push(repo_path: &str) {
    use crate::engine::research_watchdog::{
        is_collision_push_enabled, CollisionPushCoordinator, PushCoordinatorConfig, PushTrigger,
    };

    if !is_collision_push_enabled() {
        return;
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
    let coord = CollisionPushCoordinator::new(repo_path, PushCoordinatorConfig::default());
    if let Err(err) = coord.poll_once(PushTrigger::ClaimMutation, now_ms) {
        log::debug!(
            target: "mcp",
            "opt-in claim-mutation collision push skipped for {repo_path}: {err}"
        );
    }
}

fn build_tools() -> Vec<Value> {
    let mut tools = vec![
        tool(
            "waylode_insights",
            "Repository insights",
            "One-shot snapshot of worktrees, agent sessions (agents.live: running Claude Code and Codex sessions per worktree path, found by executable in the process table; a kind that could not be observed is reported unknown, never zero), uncommitted changes, overlapping dirty files, ledger, and code-graph availability. Facets fail independently so a missed scan never looks clean. When the GitPulse app is running its worktrees, changes, collisions and agent counts may come from the app's shared reads instead of a scan made at call time; such a document carries served_by {source: \"app\", age_ms}. age_ms is the age, when the answer was assembled, of the oldest read it stands on: the worktree listing, the status of this checkout (changes) and the status of each worktree. It is at most about 4 seconds (an older answer is not used). A collision reported absent may therefore have begun up to age_ms ago, and so may dirty files in a worktree shared by two sessions that was clean when last read; a collision between worktrees, and a shared worktree that was dirty, were read again for this call. No served_by means this call scanned for itself, and app_unserved then says why the app's answer was not used. stages_ms gives the milliseconds each stage took (app_ask, observe, listing, main_status, worktree_status, derive, ledger, codeintel); a stage that did not run in this process is absent.",
            RepoArgs::properties(),
            &RepoArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string" },
                    "worktrees": deferrable_object(),
                    "agents": agents_output(),
                    "changes": deferrable_object(),
                    "collisions": collision_risk_output(),
                    "ledger": ledger_facet_output(),
                    "codeintel": { "type": "object" },
                    "served_by": {
                        "type": "object",
                        "properties": {
                            "source": { "type": "string", "enum": ["app"] },
                            "age_ms": { "type": "integer", "minimum": 0 }
                        },
                        "required": ["source", "age_ms"]
                    },
                    "app_unserved": { "type": "string" },
                    "stages_ms": {
                        "type": "object",
                        "additionalProperties": { "type": "integer", "minimum": 0 }
                    }
                },
                "required": ["repo_path", "worktrees", "agents", "changes", "collisions", "ledger", "codeintel"]
            }),
        ),
        tool(
            "waylode_sessions",
            "Live agent sessions",
            "List live agent sessions (Claude Code and Codex) running inside this repository's worktrees, without spawning git. Reads the OS process table, Claude Code session registries, CARD 11 file claims / worktree locks, ledger run bindings, and the running GitPulse desktop app's hook-report hub snapshot (`agent-session-state.json`). Marks `is_caller: true` on the nearest agent ancestor of this MCP server (`pid` + `start_us`), carries `run_id`, `tree`, and `task_id` when known, and reports `state` (`working` | `blocked` | `done` | `idle` | `unknown`), `state_source` (`hub` | `registry` | `none` | `unknown`), and `state_age_s`. Codex sessions with no hub entry report `state: \"unknown\"` (never `\"idle\"`); sessions with no registry or hub entry report `state_source: \"none\"`. When the desktop app is not running, `app_state.ok` is `false` with a reason and the tool still answers from the process table and registry. Results are sorted caller-first and bounded by `limit` (`cap`, `total`, `returned`, `truncated`).",
            SessionsArgs::properties(),
            &SessionsArgs::required(),
            ok_error_output(
                json!({
                    "repo_path": { "type": "string" },
                    "app_state": ok_error_output(
                        json!({
                            "updated_ms": { "type": "integer", "minimum": 0 }
                        }),
                        &[],
                    ),
                    "kinds": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "kind": { "type": "string" },
                                "ok": { "type": "boolean" },
                                "error": { "type": "string" },
                                "sessions": { "type": "integer", "minimum": 0 },
                                "unverified": { "type": "integer", "minimum": 0 },
                                "truncated": { "type": "boolean" }
                            },
                            "required": ["kind", "ok", "error", "sessions", "unverified", "truncated"]
                        }
                    },
                    "cap": { "type": "integer", "minimum": 1 },
                    "total": { "type": "integer", "minimum": 0 },
                    "returned": { "type": "integer", "minimum": 0 },
                    "truncated": { "type": "boolean" },
                    "sessions": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "kind": { "type": "string" },
                                "pid": { "type": "integer", "minimum": 0 },
                                "start_us": { "type": "integer", "minimum": 0 },
                                "is_caller": { "type": "boolean" },
                                "worktree": { "type": "string" },
                                "cwd": { "type": "string" },
                                "tree": { "type": "string" },
                                "run_id": { "type": "string" },
                                "task_id": { "type": "string" },
                                "parent_pid": { "type": "integer", "minimum": 0 },
                                "session_id": { "type": "string" },
                                "entrypoint": { "type": "string" },
                                "state": { "type": "string", "enum": ["working", "blocked", "done", "idle", "unknown"] },
                                "state_source": { "type": "string", "enum": ["hub", "registry", "none", "unknown"] },
                                "state_age_s": { "type": "integer", "minimum": 0 }
                            },
                            "required": ["kind", "pid", "is_caller", "worktree", "cwd", "state", "state_source"]
                        }
                    }
                }),
                &["repo_path", "app_state", "kinds", "cap", "total", "returned", "truncated", "sessions"],
            ),
        ),
        tool(
            "waylode_status",
            "Repository status",
            "Inspect repository status, worktrees, ledger, and code graph availability",
            RepoArgs::properties(),
            &RepoArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string" },
                    "ledger": ledger_facet_output(),
                    "codeintel": { "type": "object" },
                    "worktrees": { "type": "object" },
                    "features": {
                        "type": "object",
                        "properties": {
                            "disabled": { "type": "array", "items": { "type": "string" } },
                            "unreadable": { "type": "boolean" }
                        },
                        "required": ["disabled", "unreadable"]
                    }
                },
                "required": ["repo_path", "ledger", "codeintel", "worktrees", "features"]
            }),
        ),
        tool(
            "waylode_active_changes",
            "Active changes",
            "Working-tree file list for a worktree (path, staged, conflicted, churn), capped. A failed read is reported rather than an empty list.",
            ActiveChangesArgs::properties(),
            &ActiveChangesArgs::required(),
            ok_error_output(
                json!({
                    "repo_path": { "type": "string" },
                    "worktree_path": { "type": "string" },
                    "files": { "type": "array" },
                    "total": { "type": "integer" },
                    "shown": { "type": "integer" },
                    "truncated": { "type": "boolean" },
                    "deferred": deferred_property(),
                    "retry_after_ms": retry_after_property()
                }),
                &["repo_path", "files", "total", "shown", "truncated"],
            ),
        ),
        tool(
            "waylode_collision_risk",
            "Collision risk",
            "Files with uncommitted changes in more than one worktree — parallel agent checkouts editing the same path — and, in shared_worktrees, the dirty files of any worktree two or more live agent sessions share, which overlapping_files cannot see. Unscanned worktrees are counted, never implied clean; sessions_ok is false when an agent kind could not be observed or the hook claims that attribute a session to its worktree could not be read in full; sessions_error says which. file_claims lists declared claims (a card's planned files, recorded when its run starts) and observed claims (the edit hook). A claim is not itself a collision: an observed claim names the holding session, a declared claim names the run, and a dirty file in a shared worktree with no claim is owner unknown. claims_error is set when that store could not be read in full (it failed, unreadable lines were skipped, or older live claims past the store cap were not kept; the next claim write repairs the store, a read never writes), so an empty file_claims is 'none' only when claims_error is empty. The repo-wide list is capped at its newest 256 rows, one per holder and path: claims_truncated is true and claims_total is how many matched when it was cut. Use waylode_worktree_claim to declare pre-edit lane claims. With the optional path (a repo-relative file you are about to edit) it instead answers whether any other worktree holds exactly that file dirty, a single one included, and returns only that row plus the scan coverage counts and the claims on that path; ok is false and truncated is true when a worktree could not be read, so an empty list is absence only when ok is true.",
            CollisionRiskArgs::properties(),
            &CollisionRiskArgs::required(),
            collision_risk_output(),
        ),
        tool(
            "waylode_merge_conflicts",
            "Merge conflicts between worktrees",
            "Would the checkouts' committed work merge? For each pair of worktrees whose HEAD commits differ (detached ones included), an inverted index over `git diff-tree` relative to a verified common base filters provably path-disjoint pairs (counted in `disjoint_skipped`), and every other pair gets the verdict `git merge-tree` gives: files both sides changed are merged by git once however many pairs share them, and a pair that takes more than that is merged whole. The answer survives a commit where `waylode_collision_risk` (uncommitted files only) does not. `items` lists the pairs that do not merge cleanly, and `clean` only counts the ones that do: a pair that is not listed merges cleanly, shares no changed path, or is on the same commit, provided `truncated` is false and the list was not cut to fit the reply. Each listed pair's `verdict.state` is `conflict` with `paths` (the first 200 of `paths_total`; a path is UTF-8 text as it is, a byte that is not UTF-8 is a three-digit octal escape such as `\\377`, and a backslash is doubled, so two different paths are never the same string), or `unknown` with a `reason` (a git failure, unrelated histories, a deadline, a git older than 2.38, a partial clone): an unknown pair is never clean. At most 8128 candidate pairs, every pair of 128 checkouts, are answered: above that `ok` is false, `truncated` is true, `pairs_total` is how many distinct-HEAD pairs there were, `disjoint_skipped` is how many were proven path-disjoint, and `pairs_checked` is how many were looked at, so the counts are a floor. `not_tried` is how many of the `unknown` pairs the time ran out for before a merge began; what was worked out is kept in memory, so asking again goes on from there. Fetched pull requests are included, newest first, except those the default branch already contains. `ok` is true only when every checked pair was `clean` or `conflict`: any `unknown` pair makes it false, with `error` naming how many (and `deferred` with `retry_after_ms` when each was the spawn gate deferring under load). Worktrees on the very same commit need no merge and are counted in `same_head_pairs`. Read-only: the merge writes its trees and blobs to a scratch object directory that is deleted afterwards (the repository reads through it as an alternate), so no ref, index, working-tree file or repository object is written.",
            RepoArgs::properties(),
            &RepoArgs::required(),
            ok_error_output(
                json!({
                    "worktrees": { "type": "integer" },
                    "pairs_total": { "type": "integer" },
                    "pairs_checked": { "type": "integer" },
                    "not_tried": { "type": "integer" },
                    "disjoint_skipped": { "type": "integer" },
                    "same_head_pairs": { "type": "integer" },
                    "clean": { "type": "integer" },
                    "conflict": { "type": "integer" },
                    "unknown": { "type": "integer" },
                    "truncated": { "type": "boolean" },
                    "items": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "a_path": { "type": "string" },
                                "b_path": { "type": "string" },
                                "a_head": { "type": "string" },
                                "b_head": { "type": "string" },
                                "verdict": {
                                    "type": "object",
                                    "properties": {
                                        "state": {
                                            "type": "string",
                                            "enum": ["conflict", "unknown"]
                                        },
                                        "paths": {
                                            "type": "array",
                                            "items": { "type": "string" },
                                            "description": "Conflicted paths: UTF-8 as is; each byte that is not UTF-8 as a three-digit octal escape (\\377); a backslash doubled (\\\\). Injective: two paths are never one string."
                                        },
                                        "paths_total": { "type": "integer" },
                                        "reason": { "type": "string" }
                                    },
                                    "required": ["state"]
                                }
                            },
                            "required": ["a_path", "b_path", "a_head", "b_head", "verdict"]
                        }
                    },
                    "deferred": deferred_property(),
                    "retry_after_ms": retry_after_property()
                }),
                &[
                    "worktrees", "pairs_total", "pairs_checked", "not_tried", "disjoint_skipped",
                    "same_head_pairs", "clean", "conflict", "unknown", "truncated", "items",
                ],
            ),
        ),
        tool(
            "waylode_change_context",
            "Change context",
            "In-flight context for one worktree: branch, dirty files, parked merge/rebase, bound task, collisions that involve it, and an optional bounded DevMap blast summary when `include_blast: true`.",
            ChangeContextArgs::properties(),
            &ChangeContextArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string" },
                    "worktree": deferrable_object(),
                    "worktree_ok": { "type": "boolean" },
                    "worktree_error": { "type": "string" },
                    "task_id": { "type": "string" },
                    "task_ok": { "type": "boolean" },
                    "task_error": { "type": "string" },
                    "changes": deferrable_object(),
                    "collisions": collision_risk_output(),
                    "operation": { "type": ["object", "null"] },
                    "operation_ok": { "type": "boolean" },
                    "operation_error": { "type": "string" },
                    "ledger_freshness": {
                        "type": "object",
                        "description": "How current the ledger data this context read is: `as_of` is the `ts_utc` of the newest row it could see (null when none), with the same `stale` and `last_catch_up` as the ledger tool.",
                        "properties": ledger_freshness_properties()
                    },
                    "impact": {
                        "type": ["object", "null"],
                        "description": "Bounded DevMap blast impact summary for this worktree's dirty or branch changes, or null when `impact_ok` is false.",
                        "properties": {
                            "change": { "type": "string" },
                            "complete": { "type": "boolean" },
                            "truncated": { "type": "boolean" },
                            "depth": { "type": "integer", "minimum": 0 },
                            "seed_count": { "type": "integer", "minimum": 0 },
                            "impacted_symbols_total": { "type": "integer", "minimum": 0 },
                            "impacted_files_count": { "type": "integer", "minimum": 0 },
                            "unattributed_count": { "type": "integer", "minimum": 0 },
                            "impacted": { "type": "array" },
                            "affected_tests": { "type": "array" },
                            "unattributed": { "type": "array" },
                            "walk_incomplete": { "type": "string" },
                            "indexed_head": { "type": "string" },
                            "stacked_overlay": { "type": "boolean" }
                        }
                    },
                    "impact_ok": { "type": "boolean" },
                    "impact_error": { "type": "string" },
                    "blast": change_context_blast_output(),
                    "blast_ok": { "type": "boolean" },
                    "blast_error": { "type": "string" },
                    "deferred": deferred_property(),
                    "retry_after_ms": retry_after_property()
                },
                "required": ["repo_path", "worktree", "worktree_ok", "task_id", "task_ok", "changes", "collisions", "operation", "operation_ok", "impact", "impact_ok"]
            }),
        ),
        tool(
            "waylode_ledger_events",
            "Ledger events",
            "Read durable ledger event history (actor, tool, verdict, changes), oldest first from `cursor` by default. `order: \"desc\"` returns the newest first (`{order: \"desc\", limit: 5}` is the five newest, read by index without paging older rows); `since_ts`, `action`, `object`, `worktree_path`, `task_id`, `session_id` and `after_ref` filter by exact value and combine with AND; `since_ts`, `action`, `task_id` and `session_id` are index-backed, while `object`, `worktree_path` and `after_ref` are not: they walk the ledger newest-first or oldest-first and stop at `limit` matches, so one that matches nothing reads the whole ledger (an event time filter is not offered: event time rides in `detail_json`, not in a column). Page by passing the last `id` you saw back as `cursor` (an upper bound when `order` is `desc`); `truncated` says whether more follow. `ts_utc` is when the row was appended; `detail_json.occurred_at` carries event time when the source knew it, with `occurred_at_basis` (`ingest` means `occurred_at` is the ingest time, the source gave none that could be trusted) and, for transcript and reflog rows, `task_basis` (`bound`, `unbound` or `unresolved`) for how `task_id` was decided. On transcript rows `occurred_at` comes from the agent-written transcript, so task attribution there is as trustworthy as the transcript itself, not an authority. A page is also bounded in bytes (about 1 MiB), so it can hold fewer rows than `limit` with `truncated` true: continue from `next_cursor`. A field too long to return is cut, and says so inside its value (stored marker `detail_json.gitpulse_truncated`, `detail_json.object_truncated` for `object`, or a `…[truncated N bytes]` suffix). A `verdict_json` has no room for a marker, so a cut one (long strings shortened, array tails and trailing object members dropped, never a new member or a changed kind) is recorded in the row's `verdict_truncated` (`{elements_dropped, members_dropped, strings_cut, bytes}`, null when whole); `detail_json` is returned as stored apart from its own length cut. Every answer says how current it is: `as_of` (when the newest row was appended), `last_catch_up` (with its `last_catch_up_basis`), `stale` with `stale_reason` (true when no recorder has been seen within `stale_after_secs`; nothing launches the Waylode ledger recorder by itself, so a stale ledger may simply be un-ingested), and `catch_up` (what the last passes covered, including `skipped_lines` and `transcripts_unlisted`). `caveat` is non-empty when rows exist that this read cannot include (`legacy_ledger_unconsolidated`).",
            LedgerEventsArgs::properties(),
            &LedgerEventsArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "error": { "type": "string" },
                    "events": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "verdict_truncated": {
                                    "type": ["object", "null"],
                                    "description": "Null when `verdict_json` is whole. Otherwise what this page cut from it: `elements_dropped` and `members_dropped` (array tails and trailing object members removed; the verdict stays the same kind of JSON, with nothing added), `strings_cut` (long strings shortened, each ending with how much it lost) and `bytes` (its length before the cut).",
                                    "properties": {
                                        "elements_dropped": { "type": "integer" },
                                        "members_dropped": { "type": "integer" },
                                        "strings_cut": { "type": "integer" },
                                        "bytes": { "type": "integer" }
                                    }
                                }
                            }
                        }
                    },
                    "returned": { "type": "integer" },
                    "truncated": { "type": "boolean" },
                    "next_cursor": {
                        "type": ["integer", "null"],
                        "description": "Id of the last event returned; null when this page is empty, so there is nothing further to continue from yet."
                    },
                    "as_of": freshness_field("as_of"),
                    "last_catch_up": freshness_field("last_catch_up"),
                    "last_catch_up_basis": freshness_field("last_catch_up_basis"),
                    "stale": freshness_field("stale"),
                    "stale_reason": freshness_field("stale_reason"),
                    "stale_after_secs": freshness_field("stale_after_secs"),
                    "freshness_ok": freshness_field("freshness_ok"),
                    "freshness_error": freshness_field("freshness_error"),
                    "catch_up": freshness_field("catch_up"),
                    "caveat": { "type": "string", "description": "Non-empty when this answer cannot include every row: today, a sibling worktree still holds its own pre-consolidation ledger (`caveat_code` `legacy_ledger_unconsolidated`). Empty when there is none." },
                    "caveat_code": { "type": "string" },
                    "recording": { "type": "boolean", "description": "Always false here: this read-only answer is not a recorder." },
                    "recording_state": { "type": "string", "enum": ["readable", "unknown"] },
                    "path": { "type": "string" },
                    "dropped": { "type": "integer", "description": "Appends dropped by THIS process; see `dropped_scope`." },
                    "dropped_scope": { "type": "string", "enum": ["this_process"] },
                    "catch_up_failures": { "type": "integer" },
                    "history_only_bindings": { "type": "integer", "description": "Bind/unbind rows written by sibling worktrees that the ledger keeps as history only: they set no binding. Only GitPulse and the bind/unbind commands writing the primary ledger can." },
                    "history_only_bindings_unknown": { "type": "boolean", "description": "Present and true when `history_only_bindings` could not be read (its 0 is then a placeholder, not a count). Absent when the count was read." }
                },
                "required": ["ok", "events", "returned", "truncated"]
            }),
        ),
        tool(
            "waylode_turn_checkpoints",
            "Turn checkpoints",
            "Read this worktree's turn checkpoints: commits under `refs/gitpulse/turns/<key>/<stamp>` holding the worktree's files at an agent turn boundary, when the person turned `turn_checkpoints.enabled` on. Without `id`, lists them newest first (`id`, `created_at`, `label`, `event` `turn_start` or `turn_end`, `session_id`, `branch`, and `files`, `additions`, `deletions` against the previous checkpoint, the oldest against its parent commit; `stats_complete` false when a count was cut), bounded by `limit` with `truncated` true when older ones are not shown. With `id`, returns that checkpoint's patch against its parent commit, or against `against` (another checkpoint of this worktree): at most 256 KiB, `truncated` says when it was cut, and a credential shape in the patch is redacted (`redacted`). A checkpoint can be PARTIAL: `omissions` says how many untracked files it left out and why (files whose name starts with `.env`, files the leak scanner flagged, unreadable or special files, nested repositories, GitPulse's own state), and `wholesale` names the reason when no untracked file was taken at all (`cap_exceeded` with the cap and the found counts, `scan_failed`, `scan_timeout`, `listing_failed`); never read a checkpoint with `untracked_omitted` above 0 as the whole worktree. Ignored files are never captured. Checkpoints are visible only to the worktree that took them: ids from another worktree of the same repository do not resolve. Read-only: nothing is restored, and no ref, index or working file is written. An empty list means no checkpoint was recorded (the setting is off, the app was not running, or none was taken yet), not that nothing changed.",
            TurnCheckpointsArgs::properties(),
            &TurnCheckpointsArgs::required(),
            ok_error_output(
                json!({
                    "key": { "type": "string" },
                    "total": { "type": "integer" },
                    "truncated": { "type": "boolean" },
                    "checkpoints": {
                        "type": "array",
                        "items": { "type": "object" }
                    },
                    "diff": { "type": "object" }
                }),
                &[],
            ),
        ),
        tool(
            "waylode_task_view",
            "Task view",
            "Read reconciled task state across BOTH the per-repo dc-store (.devcouncil/state.sqlite leases, evidence, gaps, verification runs) AND the profile Waylode board (workbench.sqlite tasks and recent managed runs under `board`). Never acquires a lease. An evidence row's `data_json` and a gap's `evidence_json` over 16 KiB are cut without changing what kind of JSON they hold: the row's `data_json_truncated` (`{kept, total, bytes}`) says so, and is null when whole.",
            TaskViewArgs::properties(),
            &TaskViewArgs::required(),
            json!({
                "type": "object",
                "description": "Reconciled task view combining per-repo dc-store leases/evidence/gaps with profile workbench.sqlite board tasks and recent runs.",
                "properties": {
                    "evidence": { "type": "array", "items": task_view_row_schema() },
                    "gaps": { "type": "array", "items": task_view_row_schema() },
                    "board": {
                        "type": "object",
                        "properties": {
                            "available": { "type": "boolean" },
                            "profile_path": { "type": "string" },
                            "tasks": { "type": "array" },
                            "runs": { "type": "array" },
                            "total": { "type": "integer", "minimum": 0 },
                            "error": { "type": "string" }
                        },
                        "required": ["available", "profile_path", "tasks", "runs", "total", "error"]
                    }
                }
            }),
        ),
        mutating_tool(
            "waylode_add_task",
            "Add task",
            "File a task on the Waylode task board for this repository — the board a person sees and launches agents from. Prefer fewer, larger tasks: before filing, call waylode_list_tasks and fold related work into one task (one coherent concern each) rather than one task per finding. A new task is refused with related_tasks_exist while open tasks look like the same work; the refusal lists them. Then either fold yours into one (call again with that task's item_id as task_id and overwrite: true, carrying its content plus yours), or, if it is genuinely separate, pass reviewed_related with every listed item_id. Requires the repository to be trusted in Waylode. task_id is the stable key: adding the same task_id again is refused unless overwrite is true, so a retry never makes a duplicate; overwrite also accepts a board item_id. When you overwrite a task you read earlier, pass expected_revision (its revision from waylode_get_task or waylode_list_tasks): if the task changed since, nothing is written and revision_conflict names the current revision, so you re-read and merge instead of replacing someone else's edit. parent_task_id files the task as a subtask of one already on this repository's board, so work you split off stays under the task it came from. Planned files are kept as a section of the description. Recorded in the board's event history.",
            AddTaskArgs::properties(),
            &AddTaskArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "outcome": { "type": "string", "enum": ["created", "updated", "unchanged"] },
                    "task_id": { "type": "string" },
                    "item_id": { "type": "string" },
                    "revision": { "type": "integer" },
                    "title": { "type": "string" },
                    "status": { "type": "string" },
                    "priority": { "type": "integer" },
                    "repository": { "type": "object" },
                    "folded_into_description": { "type": "object" },
                    "parent_item_id": { "type": ["string", "null"] },
                    "related_check": { "type": ["object", "null"] },
                    "subtasks": { "type": "array" }
                },
                "required": ["ok", "outcome", "task_id", "item_id", "title", "status", "priority", "repository"]
            }),
            true,
        ),
        mutating_tool(
            "waylode_import_tasks",
            "Import task briefs",
            "Put the Markdown task briefs in the repository's tasks folder onto the GitPulse task board. Requires the repository to be trusted. Idempotent: a brief already on the board is left alone unless replace is true, and a task deleted on the board stays deleted. Every file is accounted for: a brief that cannot be read is reported by name with the reason, and ok is true only when every file was placed.",
            ImportTasksArgs::properties(),
            &ImportTasksArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repository": { "type": ["object", "null"] },
                    "tasks_dir": { "type": "string" },
                    "directory_exists": { "type": "boolean" },
                    "found": { "type": "integer" },
                    "read": { "type": "integer" },
                    "truncated": { "type": "boolean" },
                    "created": { "type": "integer" },
                    "updated": { "type": "integer" },
                    "unchanged": { "type": "integer" },
                    "already_present": { "type": "integer" },
                    "deleted_on_board": { "type": "integer" },
                    "invalid": { "type": "integer" },
                    "failed": { "type": "integer" },
                    "entries": { "type": "array" }
                },
                "required": ["ok", "repository", "tasks_dir", "directory_exists", "found", "read", "truncated", "created", "updated", "unchanged", "already_present", "deleted_on_board", "invalid", "failed", "entries"]
            }),
            true,
        ),
        tool(
            "waylode_list_tasks",
            "List tasks",
            "List the tasks on the GitPulse task board for this repository, in board order. Done tasks stay on the board until a person archives them; archived tasks are off the board and are listed only with archived: true (the archive, most recently completed first). Each task carries archived and completed_at. repository null means no task has ever been filed under it — not that its tasks are done. A page is never cut to fit the result budget (that would skip rows or leave `has_more` with no `next_cursor`): a page too large to return is a tool error telling you to retry with a smaller `limit`.",
            ListTasksArgs::properties(),
            &ListTasksArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repository": { "type": ["object", "null"] },
                    "returned": { "type": "integer" },
                    "total": { "type": "integer" },
                    "has_more": { "type": "boolean" },
                    "next_cursor": { "type": ["string", "null"] },
                    "tasks": { "type": "array" }
                },
                "required": ["ok", "repository", "returned", "total", "has_more", "tasks"]
            }),
        ),
        tool(
            "waylode_get_task",
            "Get task",
            "Read one task from the GitPulse task board with its canonical agent brief — the same Markdown GitPulse hands an agent it launches. Accepts the task_id it was added with, or an item_id from waylode_list_tasks.",
            GetTaskArgs::properties(),
            &GetTaskArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "item_id": { "type": "string" },
                    "repository": { "type": "object" },
                    "task": { "type": "object" },
                    "brief": { "type": "string" }
                },
                "required": ["ok", "item_id", "repository", "task", "brief"]
            }),
        ),
        mutating_tool(
            "waylode_set_task_symbols",
            "Set task planned symbols",
            "Write structured planned_symbols directly to a task in the repository's .devcouncil/state.sqlite (dc-store) without modifying agent_appended_symbols or task prose. Fails with a clear error if the repository has no initialized dc-store database or the task is absent. Requires the repository to be trusted in GitPulse.",
            SetTaskSymbolsArgs::properties(),
            &SetTaskSymbolsArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "persisted": { "type": "boolean" },
                    "store_available": { "type": "boolean" },
                    "task_found": { "type": "boolean" },
                    "task_id": { "type": "string" },
                    "planned_symbols": { "type": "array", "items": { "type": "string" } },
                    "agent_appended_symbols": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["ok", "persisted", "store_available", "task_found", "task_id", "planned_symbols", "agent_appended_symbols"]
            }),
            true,
        ),
        mutating_tool(
            "waylode_complete_task",
            "Complete task",
            "Move your GitPulse board task to done when the work is finished. Done is evidence-gated: it lands only if Manvi's verification passed for your worktree's current head, otherwise the task goes to review with the reason (held_for_review: true) for a person to judge, and no argument changes that (or to review to hand it to a person, or in_progress when you start). Pass the task id from your brief's 'Task:' line, or the task_id it was filed with. Only the status changes, plus an optional summary appended to the task's logs so the person sees what you did; a person's concurrent edit is never overwritten. Call it only when the acceptance criteria are met and your verification passed. Idempotent: the same move twice is reported as unchanged. A task already done is never reopened. Requires the repository to be trusted in GitPulse.",
            CompleteTaskArgs::properties(),
            &CompleteTaskArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "outcome": { "type": "string", "enum": ["updated", "unchanged"] },
                    "item_id": { "type": "string" },
                    "title": { "type": "string" },
                    "previous_status": { "type": "string" },
                    "status": { "type": "string" },
                    "revision": { "type": "integer" },
                    "summary_recorded": { "type": "boolean" },
                    "repository": { "type": "object" },
                    "delegator": {
                        "type": "object",
                        "description": "Present when an open handoff names this task: whether the delegating agent was told, and the error when it could not be",
                        "properties": {
                            "notified": { "type": "boolean" },
                            "thread_key": { "type": "string" },
                            "error": { "type": "string" }
                        }
                    }
                },
                "required": ["ok", "outcome", "item_id", "previous_status", "status", "revision", "summary_recorded", "repository"]
            }),
            true,
        ),
        destructive_tool(
            "waylode_delete_task",
            "Delete task",
            "Delete a task card from the GitPulse task board — the same delete as the board's own Delete. Pass the task_id it was filed with or its board item_id, and a reason: the reason is appended to the task's logs first, so it stays in the task's history. The delete is soft (the row and its history stay in the GitPulse profile and the id is never reused), but there is no undelete over MCP; only the person can bring it back. Use it only for a task that should not exist — a duplicate, or one merged into another — never to finish work (use waylode_complete_task). A task linked to other repositories as well is refused (shared_task). Idempotent: a task already deleted is reported as unchanged. With expected_revision, a task that changed since you read it is refused so you can re-read it. Requires the repository to be trusted in GitPulse.",
            DeleteTaskArgs::properties(),
            &DeleteTaskArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "outcome": { "type": "string", "enum": ["deleted", "unchanged"] },
                    "item_id": { "type": "string" },
                    "title": { "type": "string" },
                    "status": { "type": "string" },
                    "deleted": { "type": "boolean" },
                    "revision": { "type": "integer" },
                    "reason_recorded": { "type": "boolean" },
                    "repository": { "type": "object" },
                    "sequence": { "type": ["integer", "null"] }
                },
                "required": ["ok", "outcome", "item_id", "status", "deleted", "revision", "reason_recorded", "repository"]
            }),
        ),
        destructive_tool(
            "waylode_merge_tasks",
            "Merge tasks",
            "Merge duplicate or overlapping tasks on the GitPulse task board into one that stays. Each source becomes a '## Merged from <item_id>' section of the target's description, with its status, priority and description; the target also gets every source's acceptance criteria and labels, the most urgent priority, highest severity and earliest due date among them, and a log block with your reason. Its title, status and owner stay. Then each source is deleted — the same soft delete as waylode_delete_task, with your reason in its history and the target named, so an agent launched on it is pointed at the target — and only at the revision that was copied, so no edit is ever lost with it. Source logs stay in each source's history. There is no unmerge over MCP; only the person can bring a source back. Refused, with nothing written: a source linked to another repository too (shared_task), one an agent may still be working on (task_in_use, unless even_if_running), a done target with an open source (target_done), a target whose description the person locked (field_locked), a merge too large for one task (merge_too_large). If it is interrupted or the board changes under it, it reports ok: false with outcome partial and every source's outcome; run the same call again to finish — nothing is copied twice. Idempotent: an already-merged source is reported as already_merged. Requires the repository to be trusted in GitPulse.",
            MergeTasksArgs::properties(),
            &MergeTasksArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "outcome": { "type": "string", "enum": ["merged", "unchanged", "partial"] },
                    "item_id": { "type": "string" },
                    "title": { "type": "string" },
                    "status": { "type": "string" },
                    "priority": { "type": "integer" },
                    "revision": { "type": "integer" },
                    "target_live": { "type": "boolean" },
                    "repository": { "type": "object" },
                    "sources": { "type": "array" },
                    "added": { "type": "object" },
                    "escalated": { "type": "array" },
                    "logs_kept_in_history": { "type": "array" },
                    "next_step": { "type": ["string", "null"] },
                    "sequence": { "type": ["integer", "null"] }
                },
                "required": ["ok", "outcome", "item_id", "target_live", "repository", "sources", "added", "escalated", "logs_kept_in_history", "next_step"]
            }),
        ),
        open_world(mutating_tool(
            "waylode_worktree_create",
            "Create worktree",
            "Create a new git branch and linked worktree under <repo>/.gitpulse/worktrees/<slug> by default (or ../<Repo>.<slug> with `layout: \"sibling\"`), with optional DevMap-guided sparse cone checkout, zero-copy shared base graph, parallel CoW build-cache sharing, and policy-gated lifecycle command execution. The result reports what happened, not what was asked: `cache_shared`, `devmap_outcome` and `problems` name every part that failed, and a failing `execute_command` still returns the worktree it ran in (`ok: false`, `command_exit_code`)",
            WorktreeCreateArgs::properties(),
            &WorktreeCreateArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "branch": { "type": "string" },
                    "worktree_path": { "type": "string" },
                    "cache_shared": { "type": "boolean" },
                    "devmap_seeded": { "type": "boolean" },
                    "zero_copy_devmap": { "type": "boolean" },
                    "sparse_cone": { "type": ["array", "null"], "items": { "type": "string" } },
                    "command_output": { "type": ["string", "null"] },
                    "cache_error": { "type": ["string", "null"], "description": "Why the build caches were not (all) shared: a copy that failed, or one skipped for want of disk. Null when none was asked for or all were copied" },
                    "devmap_outcome": { "type": "object", "description": "What seeding the DevMap store did: `status` is `provisioned` (with `zero_copy`), `skipped` (with `reason`) or `failed` (with `error`)" },
                    "hook_error": { "type": ["string", "null"] },
                    "command_exit_code": { "type": ["integer", "null"], "description": "Exit status of `execute_command`; null when none was given or it did not run to an exit" },
                    "command_error": { "type": ["string", "null"], "description": "Why `execute_command` failed. The worktree and branch exist regardless: `worktree_path` and `branch` are always present" },
                    "problems": { "type": "array", "items": { "type": "string" }, "description": "Every part of the creation that did not happen; `ok` is true only when this is empty" }
                },
                "required": ["ok", "branch", "worktree_path", "cache_shared", "devmap_seeded"]
            }),
            false,
        )),
        mutating_tool(
            "waylode_worktree_switch",
            "Switch worktree",
            "Switch to an existing worktree by branch name, or with create_if_missing create a new branch and worktree with parallel CoW cache + DevMap seeding. Creating fails when the branch already exists without a worktree; not idempotent because it can create",
            WorktreeSwitchArgs::properties(),
            &WorktreeSwitchArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "branch": { "type": "string" },
                    "worktree_path": { "type": "string" },
                    "created": { "type": "boolean" },
                    "devmap_seeded": { "type": "boolean" },
                    "devmap_outcome": { "type": "object" },
                    "cache_error": { "type": ["string", "null"] },
                    "hook_error": { "type": ["string", "null"] },
                    "problem": { "type": ["string", "null"], "description": "Every part of the creation that did not happen, joined; null when `ok`" }
                },
                "required": ["ok", "branch", "worktree_path", "created", "devmap_seeded"]
            }),
            false,
        ),
        mutating_tool(
            "waylode_worktree_isolate",
            "Isolate worktree",
            "Establish parallel Copy-on-Write build-cache cloning, DevMap store/CSR provisioning, and ephemeral WorktreeOverlay sync for an existing worktree",
            WorktreeIsolateArgs::properties(),
            &WorktreeIsolateArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "worktree_path": { "type": "string" },
                    "caches_cloned": { "type": "array", "items": { "type": "string" } },
                    "cache_error": { "type": ["string", "null"] },
                    "devmap_seeded": { "type": "boolean" },
                    "devmap_mode": { "type": "string" },
                    "overlay_dirty_files": { "type": ["integer", "null"], "minimum": 0, "description": "Files the overlay holds as modified or deleted. Null when the overlay sync failed (see `overlay_error`): zero means it was read and nothing was dirty" },
                    "overlay_error": { "type": ["string", "null"] }
                },
                "required": ["ok", "worktree_path", "caches_cloned", "devmap_seeded", "devmap_mode", "overlay_dirty_files", "overlay_error"]
            }),
            true,
        ),
        destructive_tool(
            "waylode_worktree_prune",
            "Prune worktrees",
            "Safely prune worktrees and delete branches verified as integrated via 6-point check. A worktree with a live process working inside it is skipped with the reason unless reap_processes is true (opt-in: it terminates those processes), and even then a process the reaper spares (an agent session, an interactive shell, a supervisor-owned launch) keeps the worktree and its branch: it is skipped and named in `spared_pids`. `force` skips only the uncommitted-changes and integration checks: it never removes a worktree that has a lane claim (waylode_worktree_claim) or an attributed live agent session. There is no confirmation channel over MCP, so the person removes such a worktree in the app, or the agent calls waylode_worktree_release first. Every worktree gets its own outcome in `outcomes` (removed, would_remove, removed_branch_kept, skipped or failed, with why); one failing never aborts the rest. In a dry run `pruned_worktrees` lists what would be removed",
            WorktreePruneArgs::properties(),
            &WorktreePruneArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "pruned_worktrees": { "type": "array", "items": { "type": "string" } },
                    "reaped_pids": { "type": "array", "items": { "type": "integer" } },
                    "dry_run": { "type": "boolean" },
                    "outcomes": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "worktree_path": { "type": "string" },
                                "branch": { "type": ["string", "null"] },
                                "status": { "type": "string", "enum": ["removed", "would_remove", "removed_branch_kept", "skipped", "failed"] },
                                "reason": { "type": ["string", "null"] },
                                "branch_deleted": { "type": ["boolean", "null"] },
                                "reaped_pids": { "type": "array", "items": { "type": "integer" } },
                                "spared_pids": { "type": "array", "items": { "type": "integer" }, "description": "Processes the reaper leaves running (agent sessions, interactive shells, supervisor-owned launches) that still work in the worktree; any of them keeps the worktree and its branch" },
                                "cleanup_error": { "type": ["string", "null"] }
                            },
                            "required": ["worktree_path", "status"]
                        }
                    }
                },
                "required": ["ok", "pruned_worktrees", "reaped_pids", "dry_run", "outcomes"]
            }),
        ),
        destructive_tool(
            "waylode_worktree_merge",
            "Merge worktree",
            "Automated merge pipeline: 6-point check, quarantined 3-way conflict detection, squash or merge commit, and optional worktree/branch teardown (remove_worktree defaults to false). Protects gitpulse.lockedBranch and archive/* branches, creates a refs/gitpulse/backups/<branch>-<ts> backup ref before branch deletion, and keeps the worktree and its branch (`worktree_kept_reason` says why) whenever an attributed live agent session or spared process works in it",
            WorktreeMergeArgs::properties(),
            &WorktreeMergeArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "source_branch": { "type": "string" },
                    "target_branch": { "type": "string" },
                    "squashed_commit": { "type": ["string", "null"] },
                    "merged_sha": { "type": ["string", "null"] },
                    "worktree_removed": { "type": "boolean" },
                    "worktree_kept_reason": { "type": ["string", "null"], "description": "Why the source worktree and its branch were kept although remove_worktree was true: an agent session or process still works in it, the command gate refused, or git could not remove it. The merge itself still happened" },
                    "error": { "type": ["string", "null"] }
                },
                "required": ["ok", "source_branch", "target_branch", "worktree_removed"]
            }),
        ),
        mutating_tool(
            "waylode_worktree_claim",
            "Claim agent worktree lane",
            "Register or update an agent lane's worktree, sparse cone, and pre-edit file/symbol claims on the shared <git-common-dir>/gitpulse/lanes coordination bus, returning the lane record and any immediate claim overlaps with sibling agents",
            WorktreeClaimArgs::properties(),
            &WorktreeClaimArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "claim": {
                        "type": "object",
                        "properties": {
                            "agent_id": { "type": "string" },
                            "branch": { "type": "string" },
                            "worktree_path": { "type": ["string", "null"] },
                            "sparse_cone": { "type": "array", "items": { "type": "string" } },
                            "claimed_files": { "type": "array", "items": { "type": "string" } },
                            "claimed_symbols": { "type": "array", "items": { "type": "string" } },
                            "updated_at_ms": { "type": "integer", "minimum": 0 }
                        },
                        "required": [
                            "agent_id", "branch", "worktree_path", "sparse_cone",
                            "claimed_files", "claimed_symbols", "updated_at_ms"
                        ]
                    },
                    "claim_conflicts": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "agent_a": { "type": "string" },
                                "branch_a": { "type": "string" },
                                "agent_b": { "type": "string" },
                                "branch_b": { "type": "string" },
                                "overlapping_files": { "type": "array", "items": { "type": "string" } },
                                "overlapping_symbols": { "type": "array", "items": { "type": "string" } }
                            },
                            "required": [
                                "agent_a", "branch_a", "agent_b", "branch_b",
                                "overlapping_files", "overlapping_symbols"
                            ]
                        }
                    }
                },
                "required": ["ok", "claim", "claim_conflicts"]
            }),
            true,
        ),
        mutating_tool(
            "waylode_worktree_release",
            "Release agent worktree lane",
            "Release an agent lane's claim record from <git-common-dir>/gitpulse/lanes/claims.json when its task finishes or switches focus",
            WorktreeReleaseArgs::properties(),
            &WorktreeReleaseArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "agent_id": { "type": "string" },
                    "released": { "type": "boolean" }
                },
                "required": ["ok", "agent_id", "released"]
            }),
            true,
        ),
        mutating_tool(
            "waylode_worktree_send_message",
            "Send agent coordination message",
            "Post a bounded agent-to-agent message (direct to to_agent, or broadcast when omitted) onto <git-common-dir>/gitpulse/lanes/messages.json across sibling worktrees",
            WorktreeSendMessageArgs::properties(),
            &WorktreeSendMessageArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "message": {
                        "type": "object",
                        "properties": {
                            "seq": { "type": "integer", "minimum": 1 },
                            "from_agent": { "type": "string" },
                            "to_agent": { "type": ["string", "null"] },
                            "kind": { "type": "string" },
                            "body": { "type": "string" },
                            "branch": { "type": ["string", "null"] },
                            "created_at_ms": { "type": "integer", "minimum": 0 }
                        },
                        "required": [
                            "seq", "from_agent", "to_agent", "kind", "body",
                            "branch", "created_at_ms"
                        ]
                    }
                },
                "required": ["ok", "message"]
            }),
            false,
        ),
        mutating_tool(
            "waylode_browser_open",
            "Open a browser session on a local dev server",
            "Ask the running GitPulse (macOS) to open a Browser session on a loopback URL (localhost, 127.0.0.0/8, [::1]) in this repository's terminal dock, for the person to see the page; a session already on that URL is brought forward instead of opened again. GitPulse and the repository come to the front. Opens only: it cannot read, drive or close the page. Refused when GitPulse is not running, the repository is not trusted, or the URL is not loopback",
            BrowserOpenArgs::properties(),
            &BrowserOpenArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "requested": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "url": { "type": "string" }
                },
                "required": ["ok", "requested", "repo_path", "url"]
            }),
            true,
        ),
        open_world(mutating_tool(
            "waylode_terminal_spawn",
            "Spawn a scoped child terminal session",
            "Spawn a scoped child terminal session (shell or coding agent) inside a trusted repository. Supports alias names, key=value labels, worktree isolation (isolate_worktree / worktree_branch), outlive_parent pools (pool_id + pool_token), and conversation resume. Inside a Waylode PTY it authenticates via WAYLODE_SESSION_TOKEN; standalone callers spawn under mcp-<pid>. When no desktop GUI window is running, falls back headlessly to waylode-ptyd",
            TerminalSpawnArgs::properties(),
            &TerminalSpawnArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "child_session_id": { "type": "string" },
                    "launcher": { "type": "string" },
                    "cwd": { "type": "string" },
                    "split": { "type": "boolean" },
                    "baseline_seq": { "type": "integer", "minimum": 0 },
                    "gate_checked": { "type": "boolean" },
                    "gate_notice": { "type": ["string", "null"] },
                    "name": { "type": ["string", "null"] },
                    "labels": { "type": "object" },
                    "outlive_parent": { "type": "boolean" },
                    "pool_id": { "type": ["string", "null"] },
                    "pool_token": { "type": ["string", "null"] },
                    "ledger_row_id": { "type": ["string", "null"] },
                    "provider_session_id": { "type": ["string", "null"] },
                    "load_warning": { "type": ["string", "null"] },
                    "shared_cwd_warning": { "type": ["string", "null"] },
                    "refused": { "type": "boolean" },
                    "code": { "type": "string" },
                    "reason": { "type": "string" },
                    "preflight": {
                        "type": "object",
                        "properties": {
                            "claim_hits": { "type": "array", "items": { "type": "object" } }
                        }
                    }
                },
                "required": ["ok"]
            }),
            false,
        )),
        open_world(mutating_tool(
            "waylode_terminal_exec",
            "Run a gated shell command and wait for its output",
            "Run a policy-gated command in a scoped child shell session (reusing an owned 'shell' session or spawning a fresh one), wait for OSC 133 completion or exit, and return secret-redacted command output and exit code",
            TerminalExecArgs::properties(),
            &TerminalExecArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "child_session_id": { "type": "string" },
                    "spawned": { "type": "boolean" },
                    "kept_open": { "type": "boolean" },
                    "timed_out": { "type": "boolean" },
                    "matched": { "type": "boolean" },
                    "matched_reason": { "type": "string" },
                    "ended": { "type": "boolean" },
                    "exit_code": { "type": ["integer", "null"] },
                    "text": { "type": "string" },
                    "lines_returned": { "type": "integer", "minimum": 0 },
                    "total_lines": { "type": "integer", "minimum": 0 },
                    "truncated": { "type": "boolean" },
                    "cwd": { "type": "string" },
                    "dev_server_url": { "type": ["string", "null"] },
                    "agent_prompt": agent_prompt_schema(),
                    "gate_checked": { "type": "boolean" },
                    "gate_notice": { "type": ["string", "null"] }
                },
                "required": [
                    "ok", "repo_path", "child_session_id", "spawned", "kept_open",
                    "timed_out", "matched", "matched_reason", "ended", "exit_code",
                    "text", "lines_returned", "total_lines", "truncated", "cwd",
                    "dev_server_url", "gate_checked", "gate_notice"
                ]
            }),
            false,
        )),
        mutating_tool(
            "waylode_terminal_open_file",
            "Open a repository file in a terminal split pane",
            "Ask the running GitPulse (macOS) to open an existing repository-relative file in a right-hand split Code/Markdown viewer pane beside the caller's terminal session, optionally scrolled to a 1-based line and column",
            TerminalOpenFileArgs::properties(),
            &TerminalOpenFileArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "path": { "type": "string" },
                    "line": { "type": ["integer", "null"], "minimum": 1 },
                    "column": { "type": ["integer", "null"], "minimum": 1 }
                },
                "required": ["ok", "repo_path", "path", "line", "column"]
            }),
            true,
        ),
        tool(
            "waylode_terminal_list",
            "List child terminal sessions spawned by this parent",
            "List terminal sessions owned by this caller inside the repository (and read-only repository user shells with owned=false when include_repo_shells=true and Settings -> Agents allow_agent_shell_reads is enabled), including OSC 133 command state, OSC 7501 agent status, active working directory, and loopback dev-server URL",
            TerminalListArgs::properties(),
            &TerminalListArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "shell_reads_enabled": { "type": "boolean" },
                    "total": { "type": "integer", "minimum": 0 },
                    "children": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "child_session_id": { "type": "string" },
                                "launcher": { "type": "string" },
                                "cwd": { "type": "string" },
                                "title": { "type": ["string", "null"] },
                                "owned": { "type": "boolean" },
                                "ended": { "type": "boolean" },
                                "exit_code": { "type": ["integer", "null"] },
                                "command_running": { "type": "boolean" },
                                "last_exit_code": { "type": ["integer", "null"] },
                                "herdr_status": { "type": ["string", "null"] },
                                "dev_server_url": { "type": ["string", "null"] }
                            },
                            "required": [
                                "child_session_id", "launcher", "cwd", "title", "owned",
                                "ended", "exit_code", "command_running", "last_exit_code",
                                "herdr_status", "dev_server_url"
                            ]
                        }
                    }
                },
                "required": ["ok", "repo_path", "shell_reads_enabled", "total", "children"]
            }),
        ),
        tool(
            "waylode_terminal_wait",
            "Wait for a child terminal session event or screen pattern",
            "Wait without busy-polling until a single child (child_session_id) or fan-in group (child_session_ids, mode 'any' | 'all' | 'ready') reaches boot readiness (wait_for_ready + quiesce_ms), matches a plain-text pattern, finishes an OSC 133 command, reports OSC 7501 status, stops on a permission prompt (matched_reason 'needs_input'), exposes a loopback dev server, exits, or reaches timeout_ms (default 10000, max 60000)",
            TerminalWaitArgs::properties(),
            &TerminalWaitArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "child_session_id": { "type": ["string", "null"] },
                    "mode": { "type": ["string", "null"] },
                    "matched": { "type": "boolean" },
                    "timed_out": { "type": "boolean" },
                    "matched_reason": { "type": "string" },
                    "event_seq": { "type": "integer", "minimum": 0 },
                    "ended": { "type": "boolean" },
                    "exit_code": { "type": ["integer", "null"] },
                    "command_running": { "type": "boolean" },
                    "last_exit_code": { "type": ["integer", "null"] },
                    "herdr_status": { "type": ["string", "null"] },
                    "dev_server_url": { "type": ["string", "null"] },
                    "boot_ready": { "type": "boolean" },
                    "agent_prompt": agent_prompt_schema(),
                    "completed_child_session_id": { "type": ["string", "null"] },
                    "completed_child_session_ids": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "pending_child_session_ids": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "results": { "type": "array" }
                },
                "required": [
                    "ok", "matched", "timed_out", "matched_reason"
                ]
            }),
        ),
        tool(
            "waylode_terminal_read",
            "Read a child terminal session's rendered vt100 screen",
            "Read the clean 2D vt100 screen or latest OSC 133 command block of an owned child session (agent_prompt names the dialog the agent is blocked on, or is null) (or a repository user shell when allow_agent_shell_reads is enabled), supporting scrollback paging (max_lines up to 1000, offset_lines) and plain-text grep while redacting secrets and capability tokens before filtering",
            TerminalReadArgs::properties(),
            &TerminalReadArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "child_session_id": { "type": "string" },
                    "owned": { "type": "boolean" },
                    "text": { "type": "string" },
                    "lines_returned": { "type": "integer", "minimum": 0 },
                    "total_lines": { "type": "integer", "minimum": 0 },
                    "offset_lines": { "type": "integer", "minimum": 0 },
                    "truncated": { "type": "boolean" },
                    "last_command": { "type": ["string", "null"] },
                    "last_command_found": { "type": "boolean" },
                    "ended": { "type": "boolean" },
                    "exit_code": { "type": ["integer", "null"] },
                    "command_running": { "type": "boolean" },
                    "last_exit_code": { "type": ["integer", "null"] },
                    "herdr_status": { "type": ["string", "null"] },
                    "dev_server_url": { "type": ["string", "null"] },
                    "agent_prompt": agent_prompt_schema()
                },
                "required": [
                    "ok", "child_session_id", "owned", "text", "lines_returned",
                    "total_lines", "offset_lines", "truncated", "last_command",
                    "last_command_found", "ended", "exit_code", "command_running",
                    "last_exit_code", "herdr_status", "dev_server_url"
                ]
            }),
        ),
        open_world(mutating_tool(
            "waylode_terminal_send",
            "Send gated input to a child terminal session",
            "Write a plain-text command, prompt, or named keystroke to a child terminal session spawned by this parent (accepts child session id or alias name). Uses bracketed-paste framing when ?2004h is active, refuses when waiting on human input or while a human is typing, and runs shell commands through the safety gate",
            TerminalSendArgs::properties(),
            &TerminalSendArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "child_session_id": { "type": "string" },
                    "bytes_sent": { "type": "integer", "minimum": 1 },
                    "baseline_seq": { "type": "integer", "minimum": 0 },
                    "gate_checked": { "type": "boolean" },
                    "gate_notice": { "type": ["string", "null"] },
                    "bracketed_paste": { "type": "boolean" }
                },
                "required": [
                    "ok", "child_session_id", "bytes_sent", "baseline_seq", "gate_checked", "gate_notice"
                ]
            }),
            false,
        )),
        open_world(mutating_tool(
            "waylode_terminal_close",
            "Close an owned child or idle repo terminal session",
            "Terminate a child terminal session spawned by this parent (accepts id or alias name, or with allow_repo_session: true, an idle non-caller terminal session in the same trusted repository), release its concurrency slot immediately, and close its pane in the Waylode window",
            TerminalCloseArgs::properties(),
            &TerminalCloseArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "child_session_id": { "type": "string" },
                    "already_ended": { "type": "boolean" },
                    "repo_session": { "type": "boolean" }
                },
                "required": ["ok", "child_session_id", "already_ended"]
            }),
            false,
        )),
        mutating_tool(
            "waylode_terminal_adopt_pool",
            "Adopt an outlive_parent terminal worker pool",
            "Transfer ownership of all terminal child sessions spawned under pool_id in this repository family to the calling parent session using its one-time pool_token capability secret",
            TerminalAdoptPoolArgs::properties(),
            &TerminalAdoptPoolArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "pool_id": { "type": "string" },
                    "adopted_count": { "type": "integer", "minimum": 0 },
                    "adopted_session_ids": {
                        "type": "array",
                        "items": { "type": "string" }
                    }
                },
                "required": ["ok", "repo_path", "pool_id", "adopted_count", "adopted_session_ids"]
            }),
            false,
        ),
        tool(
            "waylode_worktree_inbox",
            "Read agent coordination inbox",
            "Read direct and broadcast coordination messages from <git-common-dir>/gitpulse/lanes/messages.json strictly after since_seq",
            WorktreeInboxArgs::properties(),
            &WorktreeInboxArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "messages": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "seq": { "type": "integer", "minimum": 1 },
                                "from_agent": { "type": "string" },
                                "to_agent": { "type": ["string", "null"] },
                                "kind": { "type": "string" },
                                "body": { "type": "string" },
                                "branch": { "type": ["string", "null"] },
                                "created_at_ms": { "type": "integer", "minimum": 0 }
                            },
                            "required": [
                                "seq", "from_agent", "to_agent", "kind", "body",
                                "branch", "created_at_ms"
                            ]
                        }
                    },
                    "latest_seq": { "type": "integer", "minimum": 0 },
                    "next_since_seq": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Pass as since_seq to continue: the last bus seq returned when the page was cut (has_more), else latest_seq"
                    },
                    "dropped_before_seq": { "type": "integer", "minimum": 0 },
                    "has_more": { "type": "boolean" }
                },
                "required": [
                    "ok", "repo_path", "messages", "latest_seq", "next_since_seq",
                    "dropped_before_seq", "has_more"
                ]
            }),
        ),
        mutating_tool(
            "waylode_inbox_post",
            "Post message or ask to agent inbox thread",
            "Post a structured ask (decide, do, answer, review) or update message to a persistent inbox thread",
            InboxPostArgs::properties(),
            &InboxPostArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "thread_key": { "type": "string" },
                    "message": { "type": "object" }
                },
                "required": ["ok", "thread_key", "message"]
            }),
            false,
        ),
        tool(
            "waylode_inbox_read",
            "Read agent inbox threads, asks, and lane claims",
            "Read persistent inbox threads, open asks, message timelines, and active lane claims across agents and developers",
            InboxReadArgs::properties(),
            &InboxReadArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "threads": { "type": "array" },
                    "lanes": { "type": "array" },
                    "total": { "type": "integer", "minimum": 0 }
                },
                "required": ["ok", "repo_path", "threads", "lanes", "total"]
            }),
        ),
        mutating_tool(
            "waylode_inbox_withdraw",
            "Withdraw open agent ask",
            "Cancel or withdraw an outstanding structured ask when resolved independently",
            InboxWithdrawArgs::properties(),
            &InboxWithdrawArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "thread_key": { "type": "string" },
                    "message": { "type": "object" }
                },
                "required": ["ok", "thread_key", "message"]
            }),
            false,
        ),
        mutating_tool(
            "waylode_inbox_answer",
            "Answer an open agent inbox ask",
            "Post a reply answering an open structured ask in a persistent inbox thread (wraps agent_bus::answer_ask)",
            InboxAnswerArgs::properties(),
            &InboxAnswerArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "thread_key": { "type": "string" },
                    "message": { "type": "object" }
                },
                "required": ["ok", "thread_key", "message"]
            }),
            false,
        ),
        mutating_tool(
            "waylode_kickoff_agent",
            "Kick off or delegate a task to another agent lane",
            "Delegate a task or decomposed subtask to another agent (claude, agy, or codex), provisioning or reusing an isolated worktree for the target branch by default (isolate_worktree: true), moving the board task to in_progress if present, registering pre-edit lane claims with the isolated worktree_path, posting a handoff-shaped message thread (no handoff record), and optionally launching an unattended terminal or managed run (default permission_mode: 'edit')",
            KickoffAgentArgs::properties(),
            &KickoffAgentArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "task_id": { "type": "string" },
                    "task_updated": { "type": "boolean" },
                    "provider": { "type": "string", "enum": ["claude", "agy", "codex"] },
                    "to_agent": { "type": "string" },
                    "branch": { "type": "string" },
                    "worktree_path": { "type": ["string", "null"] },
                    "run_id": { "type": ["string", "null"] },
                    "thread_key": { "type": "string" },
                    "handoff_id": { "type": "string" },
                    "base_oid": { "type": ["string", "null"] },
                    "started": {
                        "type": "boolean",
                        "description": "True only when the spawn outcome proves a process is running. False when no spawn was requested, when the Waylode app did not answer, and for the pending outcomes spawn_requested, queued_for_main_wake and launch_scheduled, where nothing is running yet (see warning)"
                    },
                    "warning": { "type": "string" },
                    "warnings": { "type": "array", "items": { "type": "string" } },
                    "refused": { "type": "boolean" },
                    "code": { "type": "string" },
                    "reason": { "type": "string" },
                    "preflight": { "type": "object" },
                    "worktree_created": { "type": "boolean" },
                    "claim": {
                        "type": "object",
                        "properties": {
                            "agent_id": { "type": "string" },
                            "branch": { "type": "string" },
                            "worktree_path": { "type": ["string", "null"] },
                            "sparse_cone": { "type": "array", "items": { "type": "string" } },
                            "claimed_files": { "type": "array", "items": { "type": "string" } },
                            "claimed_symbols": { "type": "array", "items": { "type": "string" } },
                            "updated_at_ms": { "type": "integer", "minimum": 0 }
                        },
                        "required": [
                            "agent_id", "branch", "worktree_path", "sparse_cone",
                            "claimed_files", "claimed_symbols", "updated_at_ms"
                        ]
                    },
                    "claim_conflicts": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "agent_a": { "type": "string" },
                                "branch_a": { "type": "string" },
                                "agent_b": { "type": "string" },
                                "branch_b": { "type": "string" },
                                "overlapping_files": { "type": "array", "items": { "type": "string" } },
                                "overlapping_symbols": { "type": "array", "items": { "type": "string" } }
                            },
                            "required": [
                                "agent_a", "branch_a", "agent_b", "branch_b",
                                "overlapping_files", "overlapping_symbols"
                            ]
                        }
                    },
                    "message": {
                        "type": "object",
                        "properties": {
                            "seq": { "type": "integer", "minimum": 1 },
                            "from_agent": { "type": "string" },
                            "to_agent": { "type": ["string", "null"] },
                            "kind": { "type": "string" },
                            "body": { "type": "string" },
                            "branch": { "type": ["string", "null"] },
                            "created_at_ms": { "type": "integer", "minimum": 0 },
                            "thread_key": { "type": ["string", "null"] }
                        },
                        "required": [
                            "seq", "from_agent", "to_agent", "kind", "body",
                            "branch", "created_at_ms"
                        ]
                    },
                    "spawn_outcome": {
                        "type": ["string", "null"],
                        "description": "What the Waylode app answered to the spawn request, null when no spawn was requested: spawn_requested (a terminal tab was asked to spawn; it has not answered), queued_for_main_wake (the main window is being woken to spawn it), launch_scheduled (a managed run launches on a worker), owner_offline_queued (a desktop build did not answer and nothing is recorded), or no_desktop_on_host (a headless build where no desktop exists to spawn it and nothing was queued). None of these proves a process is running; check waylode_terminal_list or waylode_agent_peers, and see started"
                    }
                },
                "required": [
                    "ok", "task_id", "task_updated", "to_agent", "branch"
                ]
            }),
            false,
        ),
        mutating_tool(
            "waylode_agent_register",
            "Register live peer agent identity and wake mode",
            "Register or update a live coding agent session (claude, agy, codex, or cursor) in peers.json with role, wake_mode ('boundary' or 'auto'), and optional pre-edit lane claims",
            AgentRegisterArgs::properties(),
            &AgentRegisterArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "peer": { "type": "object" },
                    "claim_conflicts": { "type": "array" }
                },
                "required": ["ok", "repo_path", "peer", "claim_conflicts"]
            }),
            false,
        ),
        tool(
            "waylode_agent_peers",
            "List live and resumable peer agents across worktrees",
            "Discover live and resumable Claude Code, Antigravity (agy CLI and IDE), and Manvi Managed sessions across all worktrees of a trusted repository with reconciled liveness states",
            AgentPeersArgs::properties(),
            &AgentPeersArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean", "description": "False when `git worktree list` failed: the worktrees came from a best-effort fallback, so a peer in a worktree it could not see is missing, not absent" },
                    "repo_path": { "type": "string" },
                    "total": { "type": "integer", "minimum": 0 },
                    "peers": { "type": "array" },
                    "worktrees_ok": { "type": "boolean", "description": "Whether `git worktree list` answered" },
                    "worktrees_source": { "type": "string", "enum": ["git", "metadata", "this_checkout"], "description": "Where the set of worktrees came from" },
                    "scan_ok": { "type": "boolean", "description": "Whether the live-session scan observed every agent kind. When false, a peer of an unobserved kind is `liveness: \"unknown\"`, never `\"exited\"`" },
                    "scan_error": { "type": ["string", "null"], "description": "Which agent kinds the live-session scan could not observe, when `scan_ok` is false" },
                    "error": { "type": ["string", "null"], "description": "Why the worktree listing failed, or why the caller's split could not be resolved, when `ok` is false" },
                    "split": {
                        "type": "object",
                        "description": "Present when split was asked for: where the caller's terminal pane stands",
                        "properties": {
                            "state": { "type": "string", "enum": ["in_split", "not_in_split", "unknown"] },
                            "reason": { "type": ["string", "null"], "description": "Why the state is unknown" },
                            "terminal_session_id": { "type": ["string", "null"], "description": "The caller's own pane" },
                            "group_id": { "type": ["string", "null"] },
                            "members": {
                                "type": "array",
                                "description": "Every pane of the group in pane order, with the live peers registered from it (empty: no reachable agent there)",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "terminal_session_id": { "type": "string" },
                                        "self": { "type": "boolean" },
                                        "peers": { "type": "array", "items": { "type": "object", "properties": { "peer_id": { "type": "string" }, "provider": { "type": "string" } }, "required": ["peer_id", "provider"] } }
                                    },
                                    "required": ["terminal_session_id", "self", "peers"]
                                }
                            },
                            "unreachable_panes": { "type": "integer", "minimum": 0, "description": "Other panes with no live registered peer" }
                        },
                        "required": ["state", "members"]
                    },
                    "discovery": {
                        "type": "object",
                        "description": "Why the list is what it is: per-provider counts of hook-registered and scan-only peers, whether the Antigravity plugin is staged, and hints for an empty answer",
                        "properties": {
                            "known_peers": { "type": "integer", "minimum": 0 },
                            "returned": { "type": "integer", "minimum": 0 },
                            "exited_hidden": { "type": "integer", "minimum": 0 },
                            "dormant_hidden": { "type": "integer", "minimum": 0, "description": "Dormant Antigravity IDE conversations the default listing left out" },
                            "stale_resumable_hidden": { "type": "integer", "minimum": 0, "description": "Resumable sessions idle for over 24 hours that the default listing left out" },
                            "providers": { "type": "object" },
                            "antigravity_plugin": {
                                "type": "object",
                                "properties": {
                                    "staged": { "type": "boolean" },
                                    "plugin_dir": { "type": "string" },
                                    "marker_present": { "type": "boolean" },
                                    "hooks_present": { "type": "boolean" }
                                },
                                "required": ["staged", "plugin_dir", "marker_present", "hooks_present"]
                            },
                            "hints": { "type": "array", "items": { "type": "string" } }
                        },
                        "required": [
                            "known_peers", "returned", "exited_hidden", "dormant_hidden", "stale_resumable_hidden", "providers",
                            "antigravity_plugin", "hints"
                        ]
                    }
                },
                "required": ["ok", "repo_path", "total", "peers", "discovery"]
            }),
        ),
        tool(
            "waylode_agent_status",
            "Delivery receipts for sent peer messages",
            "Read-only (readOnlyHint: true) receipts for messages sent over A2A, by msg_id or thread_key: per bus message and recipient, the bus seq, kind, sender, recipient, hop and max_hops, who has read it, where the recipient session's mailbox holds it (pending, claimed, absent, or expired), and any delivery_expired notice",
            AgentStatusArgs::properties(),
            &AgentStatusArgs::required(),
            agent_status_output_schema(),
        ),
        mutating_tool(
            "waylode_agent_deregister",
            "Deregister a peer agent on wrap-up",
            "Idempotently remove a peer record from peers.json (matching peer_id, provider_session_id, terminal_session_id, or run_id) and optionally release matching lane claims on wrap-up",
            AgentDeregisterArgs::properties(),
            &AgentDeregisterArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "peer_id": { "type": "string" },
                    "removed": { "type": "boolean" },
                    "removed_peer_ids": { "type": "array", "items": { "type": "string" } },
                    "lane_released": { "type": "boolean" }
                },
                "required": ["ok", "repo_path", "peer_id", "removed", "removed_peer_ids", "lane_released"]
            }),
            true,
        ),
        mutating_tool(
            "waylode_agent_send",
            "Send peer-to-peer message, broadcast, or fan-out across sessions",
            "Send an A2A message to one peer (to_peer), broadcast to all live peers except from_peer (to_peer: 'all'), or fan out to multiple peers (to_peers), persisting up to 16 KiB in agent_bus, depositing mailbox envelopes, and waking live GUI/managed/waiter targets within hop limits",
            AgentSendArgs::properties(),
            &AgentSendArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "msg_id": { "type": "string" },
                    "to_peer": { "type": "string" },
                    "liveness": { "type": "string" },
                    "delivery_outcome": {
                        "type": "string",
                        "description": DELIVERY_OUTCOME_DESCRIPTION
                    },
                    "auto_wake_suppressed": {
                        "type": "boolean",
                        "description": "True when the message was deposited but is at its hop limit, so it never auto-wakes a Stop waiter or an agy tab; the recipient sees it only when it reads its inbox or at a hook boundary. For a fan-out or broadcast, true when any recipient is at its limit"
                    },
                    "replayed": {
                        "type": "boolean",
                        "description": "True when an exact retry did not deliver again and delivery_outcome is the stored outcome of this process's earlier successful delivery of the same row"
                    },
                    "mailbox": {
                        "type": "object",
                        "description": "Whether the envelope was deposited in the recipient's mailbox. reason is null when deposited, else one of no_session, unavailable, full, refused, no_live_peers, failed, hop_limit (a message past the thread's hop limit: on the bus only, not deposited), or already_delivered (an exact retry that was not deposited again). A message exactly at its hop limit is still deposited and shown at the recipient's next hook boundary, but never wakes anyone: see auto_wake_suppressed"
                    },
                    "hop": { "type": "integer", "minimum": 0 },
                    "max_hops": { "type": "integer", "minimum": 1 },
                    "truncated_in_mailbox": { "type": "boolean" },
                    "message": { "type": "object" },
                    "broadcast": { "type": "boolean" },
                    "delivered_count": { "type": "integer", "minimum": 0 },
                    "failed_count": { "type": "integer", "minimum": 0 },
                    "deliveries": { "type": "array" }
                },
                "required": [
                    "ok", "repo_path", "msg_id", "to_peer", "liveness",
                    "delivery_outcome", "replayed", "hop", "max_hops", "truncated_in_mailbox", "message"
                ]
            }),
            false,
        ),
        mutating_tool(
            "waylode_agent_handoff",
            "Offer, answer, move or list a work handoff to another agent",
            "One tool for the whole life of a handoff (action: offer, accept, decline, progress, complete, fail, block, cancel, list; offer when omitted). An offer hands work to ONE peer as a typed, versioned envelope (title, acceptance criteria, files, steps, base_oid = the sender's HEAD) posted on thread handoff-<handoff_id> as kind 'handoff', delivered and woken exactly like waylode_agent_send, and recorded in lanes/handoffs.json. With include_uncommitted, the sender's tracked changes plus the named files are committed on top of HEAD under refs/waylode/handoffs/<handoff_id> without touching the sender's index, worktree or branch, and the envelope carries that ref and its oid. The snapshot refuses secret-like names (.env, keys, credentials) and, unless force_ignored is set, files the repository ignores. Only the addressee accepts, declines or reports progress; complete, fail, block and cancel are results, checked exactly like waylode_agent_result (a verified done needs a head_commit with commits_ahead > 0). The ref is deleted when a verified done or a cancelled result closes the handoff, and refs of handoffs no longer open and untouched for 14 days are swept whenever a new handoff is created",
            AgentHandoffArgs::properties(),
            &AgentHandoffArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "action": { "type": "string" },
                    "total": { "type": "integer", "minimum": 0 },
                    "handoff": { "type": ["object", "null"], "description": "The handoff record after the call" },
                    "handoffs": { "type": "array", "description": "The records a 'list' matched" },
                    "claim_transfer": { "type": ["object", "null"] },
                    "record_note": { "type": ["string", "null"], "description": "Why the record did not move to the status a result reported, when it did not" },
                    "handoff_id": { "type": "string" },
                    "thread_key": { "type": "string" },
                    "base_oid": { "type": "string" },
                    "work_ref": { "type": ["string", "null"] },
                    "work_oid": { "type": ["string", "null"] },
                    "commits_ahead": { "type": ["integer", "null"] },
                    "verified": { "type": "boolean" },
                    "reasons": { "type": "array" },
                    "liveness": { "type": "string" },
                    "auto_wake_suppressed": { "type": "boolean", "description": "True when the message is at or past its hop limit, so it never auto-wakes anyone" },
                    "replayed": { "type": "boolean" },
                    "hop": { "type": "integer", "minimum": 0 },
                    "max_hops": { "type": "integer", "minimum": 1 },
                    "truncated_in_mailbox": { "type": "boolean" },
                    "envelope": { "type": "object" },
                    "msg_id": { "type": "string" },
                    "to_peer": { "type": "string" },
                    "delivery_outcome": { "type": "string", "description": DELIVERY_OUTCOME_DESCRIPTION },
                    "mailbox": { "type": "object" },
                    "message": { "type": ["object", "null"] }
                },
                "required": ["ok", "repo_path", "action"]
            }),
            false,
        ),
        mutating_tool(
            "waylode_agent_result",
            "Report the outcome of a handoff, verified against its base commit",
            "Answer a handoff with a typed result (done, blocked, failed or cancelled) posted as kind 'result' in reply to the handoff message, so hop and thread carry through. from_peer is self-asserted on this bus, so the authority check guards against mistakes, not impersonation: only the handoff's addressee may report any status, and only the delegator (the handoff's sender) may report cancelled; anyone else is refused. A 'done' result is refused unless head_oid is a full commit id that exists in this repository and descends from the base_oid stored on the handoff row, with commits_ahead > 0; when the handoff shared no snapshot (a review or a question), a head equal to the base is accepted only with evidence. The response reports verified, commits_ahead and the reasons. A verified done or a cancelled result deletes the handoff's snapshot ref; blocked and failed keep it so the handoff can be retried. A result never closes a board task or grants anything",
            AgentResultArgs::properties(),
            &AgentResultArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "handoff_id": { "type": "string" },
                    "verified": { "type": "boolean" },
                    "commits_ahead": { "type": ["integer", "null"], "minimum": 0, "description": "How many commits head_oid is ahead of the handoff's stored base_oid; null when no head_oid was given or the base is unknown" },
                    "reasons": { "type": "array", "items": { "type": "string" } },
                    "repo_path": { "type": "string" },
                    "liveness": { "type": "string" },
                    "auto_wake_suppressed": { "type": "boolean", "description": "True when the message is at or past its hop limit, so it never auto-wakes anyone" },
                    "replayed": { "type": "boolean" },
                    "hop": { "type": "integer", "minimum": 0 },
                    "max_hops": { "type": "integer", "minimum": 1 },
                    "truncated_in_mailbox": { "type": "boolean" },
                    "broadcast": { "type": "boolean" },
                    "delivered_count": { "type": "integer", "minimum": 0 },
                    "failed_count": { "type": "integer", "minimum": 0 },
                    "deliveries": { "type": "array" },
                    "envelope": { "type": "object" },
                    "msg_id": { "type": "string" },
                    "to_peer": { "type": "string" },
                    "delivery_outcome": { "type": "string", "description": DELIVERY_OUTCOME_DESCRIPTION },
                    "mailbox": { "type": "object" },
                    "message": { "type": "object" }
                },
                "required": ["ok", "handoff_id", "verified", "reasons", "envelope", "message"]
            }),
            false,
        ),
        mutating_tool(
            "waylode_agent_inbox",
            "Read and cross-ack deduplicated peer inbox messages",
            "Read unread peer messages deduplicated by msg_id across agent_bus and agent_mailbox, hydrating > 6 KiB bodies. Peeks by default; cross-acknowledges both stores only when ack is true (use read-only waylode_agent_peek when you never need to acknowledge)",
            AgentInboxArgs::properties(),
            &AgentInboxArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "for_peer": { "type": "string" },
                    "acked": { "type": "boolean" },
                    "acked_count": { "type": "integer", "minimum": 0 },
                    "ack_error": { "type": ["string", "null"] },
                    "latest_seq": { "type": "integer", "minimum": 0 },
                    "next_since_seq": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Pass as since_seq to continue: the last bus seq returned when the page was cut (has_more), else latest_seq"
                    },
                    "mailbox_cursor_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Pass as since_mailbox_ms to continue past the mailbox-only envelopes already returned"
                    },
                    "dropped_before_seq": { "type": "integer", "minimum": 0 },
                    "pinned_below_dropped_before_seq": {
                        "type": "array",
                        "items": { "type": "integer", "minimum": 0 }
                    },
                    "has_more": { "type": "boolean" },
                    "messages": { "type": "array" }
                },
                "required": [
                    "ok", "repo_path", "for_peer", "acked", "acked_count",
                    "latest_seq", "dropped_before_seq", "has_more", "messages"
                ]
            }),
            false,
        ),
        tool(
            "waylode_agent_peek",
            "Read-only peek at a peer inbox without acknowledging",
            "Read-only (readOnlyHint: true) inspection of unread peer messages deduplicated across agent_bus and agent_mailbox without acknowledging or consuming any envelopes",
            AgentPeekArgs::properties(),
            &AgentPeekArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "for_peer": { "type": "string" },
                    "acked": { "type": "boolean" },
                    "acked_count": { "type": "integer", "minimum": 0 },
                    "ack_error": { "type": ["string", "null"] },
                    "latest_seq": { "type": "integer", "minimum": 0 },
                    "next_since_seq": { "type": "integer", "minimum": 0 },
                    "mailbox_cursor_ms": { "type": "integer", "minimum": 0 },
                    "dropped_before_seq": { "type": "integer", "minimum": 0 },
                    "pinned_below_dropped_before_seq": {
                        "type": "array",
                        "items": { "type": "integer", "minimum": 0 }
                    },
                    "has_more": { "type": "boolean" },
                    "messages": { "type": "array" }
                },
                "required": [
                    "ok", "repo_path", "for_peer", "acked", "acked_count",
                    "latest_seq", "dropped_before_seq", "has_more", "messages"
                ]
            }),
        ),
        mutating_tool(
            "waylode_agent_wait",
            "Wait for incoming peer message with bounded kqueue notify",
            "Block up to 45s (MAX_WAIT_CALLS = 8 concurrent slots) watching lanes/messages.json and agent_mailbox for an incoming peer reply, cross-acknowledging both stores on wake",
            AgentWaitArgs::properties(),
            &AgentWaitArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "for_peer": { "type": "string" },
                    "timed_out": { "type": "boolean" },
                    "waited_ms": { "type": "integer", "minimum": 0 },
                    "effective_timeout_ms": { "type": "integer", "minimum": 0 },
                    "acked": { "type": "boolean" },
                    "acked_count": { "type": "integer", "minimum": 0 },
                    "ack_error": { "type": ["string", "null"] },
                    "latest_seq": { "type": "integer", "minimum": 0 },
                    "next_since_seq": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Pass as since_seq to continue: the last bus seq returned when the page was cut (has_more), else latest_seq"
                    },
                    "mailbox_cursor_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Pass as since_mailbox_ms to continue past the mailbox-only envelopes already returned"
                    },
                    "dropped_before_seq": { "type": "integer", "minimum": 0 },
                    "pinned_below_dropped_before_seq": {
                        "type": "array",
                        "items": { "type": "integer", "minimum": 0 }
                    },
                    "has_more": { "type": "boolean" },
                    "messages": { "type": "array" }
                },
                "required": [
                    "ok", "repo_path", "for_peer", "timed_out", "waited_ms",
                    "effective_timeout_ms", "acked", "acked_count", "latest_seq",
                    "dropped_before_seq", "has_more", "messages"
                ]
            }),
            false,
        ),
        mutating_tool(
            "waylode_claim_transfer",
            "Atomically transfer file and symbol claims between peers",
            "Move file and symbol claims from from_peer to to_peer across lanes/claims.json and file-claims.jsonl in a single atomic transition, returning dirty_files_warning when transferred paths hold uncommitted edits, or with one line saying that they could not be checked",
            ClaimTransferArgs::properties(),
            &ClaimTransferArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "from_peer": { "type": "string" },
                    "to_peer": { "type": "string" },
                    "transferred_files": { "type": "array", "items": { "type": "string" } },
                    "transferred_symbols": { "type": "array", "items": { "type": "string" } },
                    "from_worktree": { "type": ["string", "null"] },
                    "to_worktree": { "type": ["string", "null"] },
                    "dirty_files_warning": { "type": "array", "items": { "type": "string" } },
                    "file_claims_updated": { "type": "integer", "minimum": 0 },
                    "from_lane_remaining": { "type": ["object", "null"] },
                    "to_lane": { "type": "object" }
                },
                "required": [
                    "ok", "repo_path", "from_peer", "to_peer", "transferred_files",
                    "transferred_symbols", "dirty_files_warning", "file_claims_updated",
                    "to_lane"
                ]
            }),
            false,
        ),
        tool(
            "waylode_worktree_radar",
            "Parallel agent 3-layer collision radar",
            "Run the 3-layer parallel agent collision radar across all worktrees and registered lanes: (1) pre-edit file/symbol claim overlaps, (2) zero-copy WorktreeOverlay RoaringBitmap + 1-hop CsrGraphReader caller/callee semantic collisions, and (3) quarantined ODB 3-way git merge-tree committed conflicts",
            RepoArgs::properties(),
            &RepoArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "worktrees_scanned": { "type": "integer", "minimum": 0 },
                    "worktrees_unscanned": { "type": "integer", "minimum": 0 },
                    "lanes_registered": { "type": "integer", "minimum": 0 },
                    "csr_graph_available": { "type": "boolean" },
                    "csr_generation": { "type": ["integer", "null"] },
                    "claim_conflicts": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "agent_a": { "type": "string" },
                                "branch_a": { "type": "string" },
                                "agent_b": { "type": "string" },
                                "branch_b": { "type": "string" },
                                "overlapping_files": { "type": "array", "items": { "type": "string" } },
                                "overlapping_symbols": { "type": "array", "items": { "type": "string" } }
                            },
                            "required": [
                                "agent_a", "branch_a", "agent_b", "branch_b",
                                "overlapping_files", "overlapping_symbols"
                            ]
                        }
                    },
                    "semantic_conflicts": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "worktree_a": { "type": "string" },
                                "branch_a": { "type": ["string", "null"] },
                                "worktree_b": { "type": "string" },
                                "branch_b": { "type": ["string", "null"] },
                                "relation": { "type": "string" },
                                "direct_dirty_node_overlap": { "type": "integer", "minimum": 0 },
                                "caller_callee_linked_nodes": { "type": "integer", "minimum": 0 }
                            },
                            "required": [
                                "worktree_a", "branch_a", "worktree_b", "branch_b", "relation",
                                "direct_dirty_node_overlap", "caller_callee_linked_nodes"
                            ]
                        }
                    },
                    "odb_merge_conflicts": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "worktree_a": { "type": "string" },
                                "branch_a": { "type": ["string", "null"] },
                                "worktree_b": { "type": "string" },
                                "branch_b": { "type": ["string", "null"] },
                                "state": { "type": "string" },
                                "paths": { "type": "array", "items": { "type": "string" } },
                                "paths_total": { "type": "integer", "minimum": 0 },
                                "reason": { "type": ["string", "null"] }
                            },
                            "required": [
                                "worktree_a", "branch_a", "worktree_b", "branch_b",
                                "state", "paths", "paths_total", "reason"
                            ]
                        }
                    },
                    "truncated": { "type": "boolean" },
                    "scan_errors": {
                        "type": "array",
                        "description": "Why each unscanned worktree, or skipped layer, produced no answer. `worktrees_unscanned` counts them; a worktree whose directory is missing is unscanned without an entry here.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "worktree": { "type": "string" },
                                "error": { "type": "string" }
                            },
                            "required": ["worktree", "error"]
                        }
                    }
                },
                "required": [
                    "ok", "repo_path", "worktrees_scanned", "worktrees_unscanned",
                    "lanes_registered", "csr_graph_available", "csr_generation",
                    "claim_conflicts", "semantic_conflicts", "odb_merge_conflicts", "truncated", "scan_errors"
                ]
            }),
        ),
        tool(
            "waylode_campaign_audit",
            "Verified multi-agent campaign invariant audit",
            "Audit <git-common-dir>/gitpulse/campaign.json in read-only mode against the formal campaign safety invariants and cryptographic/ODB seals: (1) pairwise hierarchical single-writer file/directory lease disjointness across lanes, (2) genesis-to-head FIPS 180-4 SHA-256 BULLETIN hash-chain integrity, (3) sole-committer Integrator target-branch authority with acyclic parent->child lineage, (4) strict 0600 non-symlink owner-UID campaign.key hygiene and constant-time domain-separated HMAC-SHA256 authentication over the envelope, BULLETIN entries, and target commits, and (5) Git ODB state-anchor parity under refs/gitpulse/campaign/state. Creates nothing on disk; an uninitialized repository reports initialized: false and invariants_verified: false rather than claiming verification passed.",
            CampaignAuditArgs::properties(),
            &CampaignAuditArgs::required(),
            {
                let lane_item = json!({
                    "type": "object",
                    "properties": {
                        "lane": { "type": "string" },
                        "role": { "type": "string", "enum": ["Worker", "Integrator"] }
                    },
                    "required": ["lane", "role"]
                });
                let lease_item = json!({
                    "type": "object",
                    "properties": {
                        "lane": { "type": "string" },
                        "mode": { "type": "string", "enum": ["Read", "Write"] },
                        "scope_kind": { "type": "string", "enum": ["FileExact", "DirSubtree"] },
                        "path": { "type": "string" }
                    },
                    "required": ["lane", "mode", "scope_kind", "path"]
                });
                let bulletin_item = json!({
                    "type": "object",
                    "properties": {
                        "seq": { "type": "integer", "minimum": 1 },
                        "author_lane": { "type": "string" },
                        "kind": { "type": "string" },
                        "body": { "type": "string" },
                        "prev_hash_sha256": { "type": "string" },
                        "entry_hash_sha256": { "type": "string" }
                    },
                    "required": [
                        "seq", "author_lane", "kind", "body",
                        "prev_hash_sha256", "entry_hash_sha256"
                    ]
                });
                let proposal_item = json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "minimum": 1 },
                        "worker_lane": { "type": "string" },
                        "base_oid": { "type": "string" },
                        "touched_files": { "type": "array", "items": { "type": "string" } },
                        "integrated": { "type": "boolean" }
                    },
                    "required": ["id", "worker_lane", "base_oid", "touched_files", "integrated"]
                });
                let commit_item = json!({
                    "type": "object",
                    "properties": {
                        "proposal_id": { "type": "integer", "minimum": 1 },
                        "worker_lane": { "type": "string" },
                        "committer_lane": { "type": "string" },
                        "committer_role": { "type": "string", "enum": ["Worker", "Integrator"] },
                        "parent_oid": { "type": "string" },
                        "new_oid": { "type": "string" },
                        "touched_files": { "type": "array", "items": { "type": "string" } },
                        "verification_passed": { "type": "boolean" }
                    },
                    "required": [
                        "proposal_id", "worker_lane", "committer_lane", "committer_role",
                        "parent_oid", "new_oid", "touched_files", "verification_passed"
                    ]
                });
                json!({
                    "type": "object",
                    "properties": {
                        "ok": { "type": "boolean" },
                        "repo_path": { "type": "string" },
                        "state_path": { "type": "string" },
                        "initialized": { "type": "boolean" },
                        "invariants_verified": { "type": "boolean" },
                        "sole_committer_enforced": { "type": "boolean" },
                        "key_permissions_valid": { "type": "boolean" },
                        "hmac_authenticated": { "type": "boolean" },
                        "odb_anchor_verified": { "type": "boolean" },
                        "odb_state_ref_oid": { "type": ["string", "null"] },
                        "verification_error": { "type": ["string", "null"] },
                        "genesis_oid": { "type": ["string", "null"] },
                        "target_oid": { "type": ["string", "null"] },
                        "head_oid": { "type": ["string", "null"] },
                        "head_matches_target": { "type": ["boolean", "null"] },
                        "bulletin_head_sha256": { "type": ["string", "null"] },
                        "lanes": { "type": "array", "items": lane_item },
                        "active_leases": { "type": "array", "items": lease_item },
                        "bulletin_entries": { "type": "array", "items": bulletin_item },
                        "bulletin_total": { "type": "integer", "minimum": 0 },
                        "bulletin_returned": { "type": "integer", "minimum": 0 },
                        "bulletin_truncated": { "type": "boolean" },
                        "proposals": { "type": "array", "items": proposal_item },
                        "proposals_total": { "type": "integer", "minimum": 0 },
                        "target_commits": { "type": "array", "items": commit_item },
                        "target_commits_total": { "type": "integer", "minimum": 0 },
                        "truncated": { "type": "boolean" }
                    },
                    "required": [
                        "ok", "repo_path", "state_path", "initialized",
                        "invariants_verified", "sole_committer_enforced",
                        "key_permissions_valid", "hmac_authenticated", "odb_anchor_verified",
                        "odb_state_ref_oid", "verification_error",
                        "genesis_oid", "target_oid", "head_oid", "head_matches_target",
                        "bulletin_head_sha256",
                        "lanes", "active_leases", "bulletin_entries",
                        "bulletin_total", "bulletin_returned", "bulletin_truncated",
                        "proposals", "proposals_total", "target_commits", "target_commits_total",
                        "truncated"
                    ]
                })
            },
        ),
        mutating_tool(
            "waylode_worktree_overlay_sync",
            "Synchronize ephemeral worktree DevMap overlay",
            "Synchronize <state_dir>/codeintel/delta.sqlite for a stacked DevMap worktree via real Tree-sitter extraction (or compute an in-memory delta summary for standalone checkouts), updating Blake3 file hashes, tombstones, and RoaringBitmap dirty CSR nodes",
            WorktreeOverlaySyncArgs::properties(),
            &WorktreeOverlaySyncArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "worktree_path": { "type": "string" },
                    "overlay_path": { "type": "string" },
                    "generation_id": { "type": "integer", "minimum": 0 },
                    "base_head_sha": { "type": ["string", "null"] },
                    "modified_files": { "type": "integer", "minimum": 0 },
                    "tombstoned_files": { "type": "integer", "minimum": 0 },
                    "tombstoned_symbols": { "type": "integer", "minimum": 0 },
                    "dirty_nodes": { "type": "integer", "minimum": 0 },
                    "reused_cas_asts": { "type": "integer", "minimum": 0 },
                    "skipped_large_files": { "type": "integer", "minimum": 0 },
                    "truncated": { "type": "boolean" },
                    "duration_ms": { "type": "integer", "minimum": 0 }
                },
                "required": [
                    "ok", "worktree_path", "overlay_path", "generation_id",
                    "base_head_sha", "modified_files", "tombstoned_files",
                    "tombstoned_symbols", "dirty_nodes", "reused_cas_asts",
                    "skipped_large_files", "truncated", "duration_ms"
                ]
            }),
            true,
        ),
        tool(
            "waylode_host_load",
            "Host load and parallel fan-out headroom",
            "Read-only snapshot of machine pressure, memory/swap/disk/thermal readings, governor admission tier, pressure-relief supervisor status, and recommended_max_workers so parallel orchestrators can throttle fan-out before overloading the host",
            HostLoadArgs::properties(),
            &HostLoadArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "tier": { "type": "string" },
                    "level": { "type": "string" },
                    "binding": { "type": ["string", "null"] },
                    "defer_background": { "type": "boolean" },
                    "recommended_max_workers": { "type": "integer", "minimum": 0 },
                    "sensor_state": { "type": "string" },
                    "load_per_core": { "type": ["number", "null"] },
                    "cpu_pct": { "type": ["number", "null"] },
                    "mem_used_bytes": { "type": ["integer", "null"], "minimum": 0 },
                    "mem_total_bytes": { "type": ["integer", "null"], "minimum": 0 },
                    "swap_used_bytes": { "type": ["integer", "null"], "minimum": 0 },
                    "disk_free_bytes": { "type": ["integer", "null"], "minimum": 0 },
                    "thermal": { "type": ["string", "null"] },
                    "relief": { "type": "object" },
                    "governor": { "type": "object" }
                },
                "required": [
                    "ok", "tier", "level", "binding", "defer_background",
                    "recommended_max_workers", "sensor_state", "relief", "governor"
                ]
            }),
        ),
        open_world(destructive_tool(
            "waylode_session_teardown",
            "Wrap up idle/kickoff terminal sessions, managed runs, and peer registrations",
            "Safely tear down sessions in a trusted repository on wrap-up: stop a Manvi managed run (run_id), close a repo-scoped terminal session (terminal_session_id) or all idle non-caller terminal sessions (mode: 'idle_repo_sessions', with optional dry_run and force_busy), and/or deregister a peer from peers.json and release its lane claim",
            SessionTeardownArgs::properties(),
            &SessionTeardownArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "mode": { "type": "string", "enum": ["single", "idle_repo_sessions"] },
                    "dry_run": { "type": "boolean" },
                    "closed_terminals": { "type": "array", "items": { "type": "string" } },
                    "skipped_terminals": { "type": "array" },
                    "stopped_run_id": { "type": ["string", "null"] },
                    "deregistered_peer": { "type": ["string", "null"] },
                    "lane_released": { "type": "boolean" },
                    "errors": { "type": "array", "items": { "type": "string" } }
                },
                "required": [
                    "ok", "repo_path", "mode", "dry_run", "closed_terminals",
                    "skipped_terminals", "stopped_run_id", "deregistered_peer",
                    "lane_released", "errors"
                ]
            }),
        )),
        destructive_tool(
            "waylode_worktree_merge_batch",
            "DevMap-planned batched ODB merge landing across parallel worktree lanes",
            "Coalesce and land 1..=32 parallel worktree branches into target_branch through the ODB batched land_queue using DevMap topological merge-queue planning with fail-closed FIFO fallback (with AlreadyLanded/revert detection, optional verify_in_scratch, hot_files FIFO tickets, lockedBranch/archive/ protection, and backup refs before optional worktree/branch removal; remove_worktrees defaults to false)",
            WorktreeMergeBatchArgs::properties(),
            &WorktreeMergeBatchArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "target_branch": { "type": "string" },
                    "before_oid": { "type": ["string", "null"] },
                    "after_oid": { "type": ["string", "null"] },
                    "landed_count": { "type": "integer", "minimum": 0 },
                    "failed_count": { "type": "integer", "minimum": 0 },
                    "plan_applied": { "type": "boolean" },
                    "plan_degraded_reason": { "type": ["string", "null"] },
                    "outcomes": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "branch": { "type": "string" },
                                "status": { "type": "string" },
                                "source_oid": { "type": ["string", "null"] },
                                "landed_oid": { "type": ["string", "null"] },
                                "already_landed": { "type": "boolean" },
                                "reverted_by": { "type": ["string", "null"] },
                                "worktree_removed": { "type": "boolean" },
                                "branch_deleted": { "type": "boolean" },
                                "backup_ref": { "type": ["string", "null"] },
                                "conflict_paths": { "type": "array", "items": { "type": "string" } },
                                "error": { "type": ["string", "null"] },
                                "plan_batch_index": { "type": ["integer", "null"], "minimum": 0 },
                                "plan_degraded_reason": { "type": ["string", "null"] }
                            },
                            "required": [
                                "branch", "status", "already_landed",
                                "worktree_removed", "branch_deleted", "conflict_paths"
                            ]
                        }
                    }
                },
                "required": [
                    "ok", "target_branch", "before_oid", "after_oid",
                    "landed_count", "failed_count", "outcomes"
                ]
            }),
        ),
        tool(
            "waylode_merge_queue_plan",
            "Read-only N-by-N DevMap merge-queue planner for parallel branches or worktrees",
            "Plan an N-by-N merge queue across 1..=32 local targets (branches, commits, or worktree paths) using local Git objects and the local DevMap CSR store: enforces hard callee-before-caller topological order, ranks independent targets by risk and conflict degree, partitions into conflict-free compatible_batches, and degrades fail-closed when the CSR store is unavailable or stale (read-only)",
            MergeQueuePlanArgs::properties(),
            &MergeQueuePlanArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "status": { "type": "string", "enum": ["clean", "conflicts", "degraded"] },
                    "verified": { "type": "boolean" },
                    "csr_graph_available": { "type": "boolean" },
                    "csr_generation": { "type": ["integer", "null"] },
                    "base_head_sha": { "type": ["string", "null"] },
                    "degraded_reason": { "type": ["string", "null"] },
                    "diagnostic_note": { "type": ["string", "null"] },
                    "has_conflicts": { "type": ["boolean", "null"] },
                    "targets_requested": { "type": "integer", "minimum": 0 },
                    "targets_analyzed": { "type": "integer", "minimum": 0 },
                    "truncated": { "type": "boolean" },
                    "targets": { "type": "array" },
                    "recommended_order": { "type": "array", "items": { "type": "string" } },
                    "conflict_matrix": { "type": "array" },
                    "compatible_batches": { "type": "array" }
                },
                "required": [
                    "status", "verified", "csr_graph_available", "targets_requested",
                    "targets_analyzed", "targets", "recommended_order",
                    "conflict_matrix", "compatible_batches"
                ]
            }),
        ),
        mutating_tool(
            "waylode_land_proposals",
            "Inspect, evaluate, drop, or verify and land ODB conflict resolution proposals",
            "Manage ODB conflict resolution proposals under refs/gitpulse/proposals/: action 'list' lists proposals, 'read' inspects a proposal package (optionally including bounded UTF-8 blobs), 'decide' evaluates the fail-safe decide_land verification gate, 'drop' atomically deletes a proposal ref via CAS (policy-gated), and 'land' builds/verifies a resolved tree in scratch, gates through decide_land, atomically CAS-lands onto target_branch, and drops the proposal ref (policy-gated)",
            LandProposalsArgs::properties(),
            &LandProposalsArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "action": { "type": "string", "enum": ["list", "read", "decide", "drop", "land"] },
                    "repo_path": { "type": "string" },
                    "proposals": { "type": "array" },
                    "total": { "type": "integer", "minimum": 0 },
                    "malformed_refs": { "type": "integer", "minimum": 0 },
                    "proposal": { "type": ["object", "null"] },
                    "decision": { "type": ["object", "null"] },
                    "dropped": { "type": ["boolean", "null"] },
                    "landed": { "type": ["object", "null"] },
                    "error": { "type": ["string", "null"] }
                },
                "required": ["ok", "action", "repo_path"]
            }),
            false,
        ),
        tool(
            "waylode_stack_info",
            "Inspect stacked branch hierarchy and restack status",
            "Read-only view of the repository's stacked branch hierarchy (derived from commit ancestry, git config, and stacks.json metadata), optionally filtered to one branch and its stack lineage",
            StackInfoArgs::properties(),
            &StackInfoArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "default_branch": { "type": "string" },
                    "total_branches": { "type": "integer", "minimum": 0 },
                    "truncated": { "type": "boolean" },
                    "nodes": { "type": "array" }
                },
                "required": ["ok", "repo_path", "default_branch", "total_branches", "truncated", "nodes"]
            }),
        ),
        tool(
            "waylode_stack_restack",
            "Propose restacking a stacked branch onto its updated parent",
            "Proposal only: changes nothing. Computes the fork point (or uses explicit fork_point) and answers with the branches a restack onto `onto` would move, the ones it would leave where they are, and why. `warnings` names commits that would not be copied and signatures that would be lost: show them to the person. The person can run it with the Restack button in Waylode's Stack view; an agent cannot. An error is the reason the restack would be refused, such as a merge commit, a locked branch, a branch that is already pushed, or a Git older than 2.53",
            StackRestackArgs::properties(),
            &StackRestackArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "branch": { "type": "string" },
                    "onto": { "type": "string" },
                    "upstream": { "type": "string" },
                    "changed": { "type": "boolean" },
                    "would_move": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "branch": { "type": "string" },
                                "old_tip": { "type": "string" }
                            },
                            "required": ["branch", "old_tip"]
                        }
                    },
                    "left_out": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "branch": { "type": "string" },
                                "why": { "type": "string" }
                            },
                            "required": ["branch", "why"]
                        }
                    },
                    "warnings": { "type": "array", "items": { "type": "string" } },
                    "output": { "type": "string" }
                },
                "required": ["ok", "repo_path", "branch", "onto", "upstream", "changed", "would_move", "left_out", "warnings", "output"]
            }),
        ),
        destructive_tool(
            "waylode_checkpoint_restore",
            "Restore a turn checkpoint or undo a Git op snapshot",
            "Restore a worktree's tracked tree and index to a refs/gitpulse/turns/... turn checkpoint (recording a pre-restore op snapshot first), list recent refs/gitpulse/ops/* op snapshots (list_op_snapshots: true), or atomically undo an op snapshot via CAS (op_snapshot_ref). Refuses dirty worktrees unless force: true",
            CheckpointRestoreArgs::properties(),
            &CheckpointRestoreArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "mode": { "type": "string", "enum": ["turn_checkpoint_restore", "op_snapshot_list", "op_snapshot_undo"] },
                    "restore": { "type": ["object", "null"] },
                    "op_snapshots": { "type": ["array", "null"] },
                    "op_undo": { "type": ["object", "null"] }
                },
                "required": ["ok", "repo_path", "mode"]
            }),
        ),
        mutating_tool(
            "waylode_worktree_commit",
            "Create a scoped, secret-scanned commit inside a worktree",
            "Policy-gated, secret-scanned git commit inside repo_path or a registered worktree in the same repository family: stages explicit repo-relative `paths` or all non-ignored changes (`stage_all: true`), checks harness::guard_command, scans staged diffs for secrets (unless allow_secrets: true), and commits via GitWriter",
            WorktreeCommitArgs::properties(),
            &WorktreeCommitArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "worktree_path": { "type": "string" },
                    "commit_sha": { "type": "string" },
                    "staged_paths": { "type": "array", "items": { "type": "string" } },
                    "output": { "type": "string" }
                },
                "required": ["ok", "repo_path", "worktree_path", "commit_sha", "staged_paths", "output"]
            }),
            false,
        ),
        tool(
            "waylode_codeintel_search",
            "Symbol search",
            "Search symbols across indexed code files via in-process devmap",
            SearchArgs::properties(),
            &SearchArgs::required(),
            codeintel_output(),
        ),
        tool(
            "waylode_codeintel_impact",
            "Impact / blast radius",
            "Compute downstream blast radius / affected callers for a symbol or file",
            CodeintelImpactArgs::properties(),
            &CodeintelImpactArgs::required(),
            codeintel_output(),
        ),
        tool(
            "waylode_codeintel_dependencies",
            "File dependencies",
            "What a file depends on — the mirror of impact. Answers outgoing edges from the devmap code graph",
            CodeintelDependenciesArgs::properties(),
            &CodeintelDependenciesArgs::required(),
            codeintel_output(),
        ),
        tool(
            "waylode_codeintel_trace",
            "Trace between symbols",
            "Shortest edge path between two symbols in the devmap code graph",
            CodeintelTraceArgs::properties(),
            &CodeintelTraceArgs::required(),
            codeintel_output(),
        ),
        tool(
            "waylode_codeintel_dead_symbols",
            "Dead symbols",
            "Unreferenced symbols in the indexed code graph. Unavailable is reported, never an empty list that reads as none found.",
            BudgetArgs::properties(),
            &BudgetArgs::required(),
            codeintel_output(),
        ),
        tool(
            "waylode_codeintel_suspects",
            "Regression suspects",
            "Which commits since `since` could have caused a symptom. Blames only the lines belonging to symbols the symptom depends on, so the answer is the dependency cone rather than the file's recent history. The window ends at the commit the index was built at, never HEAD. An empty list with available=true means nothing in the window touched the cone; refusals are reported in walk_incomplete and make the list a lower bound.",
            SuspectsArgs::properties(),
            &SuspectsArgs::required(),
            // [`crate::codeintel::CodeintelSuspectsPayload`]: the ranked list
            // and what was examined, kept together because `scope` is what
            // tells an empty list that is a finding from one that was cut short.
            json!({
                "type": "object",
                "properties": {
                    "response": codeintel_output(),
                    "scope": {
                        "type": ["object", "null"],
                        "description": "Null only when the run was refused before a window could be established.",
                        "properties": {
                            "indexed_head": { "type": "string" },
                            "since": { "type": "string" },
                            "cone_size": { "type": "integer" },
                            "blamed_symbols": { "type": "integer" },
                            "refusals": { "type": "array" }
                        },
                        "required": ["indexed_head", "since", "cone_size", "blamed_symbols", "refusals"]
                    }
                },
                "required": ["response", "scope"]
            }),
        ),
        tool(
            "waylode_codeintel_blast",
            "Change-set blast radius",
            "Compute bounded forward blast radius over the devmap code graph for working-tree changes or a specified revision range, preserving unattributed ranges, affected tests, and completeness guarantees",
            CodeintelBlastArgs::properties(),
            &CodeintelBlastArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "response": codeintel_output(),
                    "change": { "type": "string" },
                    "complete": { "type": "boolean" },
                    "seeds": { "type": "array" },
                    "unattributed": { "type": "array" },
                    "impacted": { "type": "array" },
                    "files": { "type": "array" },
                    "modules": { "type": "array" },
                    "affected_tests": { "type": "array" },
                    "owners": { "type": "array" },
                    "scope": { "type": ["object", "null"] }
                },
                "required": [
                    "response", "change", "complete", "seeds", "unattributed",
                    "impacted", "files", "modules", "affected_tests", "owners", "scope"
                ]
            }),
        ),
        tool(
            "waylode_provenance",
            "Commit provenance",
            "Read Git-native verification notes and confidence decay for a commit. `distance` is how many commits the base has that the commit lacks (`rev-list --count <commit>..<base>`), so it is 0 for a commit AHEAD of the base as well as for the base tip: it says how far the base moved, not whether the commit is on it. Read `landed_on_base` / `on_base` (reachable from the base), `ahead`, `behind`, `merge_base` and `base_oid` for that; each is null with `base_relation_reason` when it could not be measured (unresolvable base, shallow clone), never false. `verified` is true only when a verification note is attached AND records a pass of the whole suite: a note recording a failure, a pass of the affected tests only (`passed-affected`) or an unrecognised verdict is `verified: false`, with the note still in `verification` (read `verification.verdict` for what it found). `confidence` is how much a recorded pass still counts (it decays with `distance`) and is null whenever `verified` is false, so a failed or unverified commit is never confident however fresh. A verification is keyed to the commit's sha and does not survive a rewrite: a rebased, amended or squashed commit is a new commit with no verification, even when `waylode_landed` finds its work on the base.",
            ProvenanceArgs::properties(),
            &ProvenanceArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "commit_sha": { "type": "string" },
                    "distance": { "type": ["integer", "null"] },
                    "confidence": { "type": ["number", "null"] },
                    "is_fresh": { "type": "boolean" },
                    "unmeasured_reason": { "type": "string" },
                    "notes_readable": { "type": "boolean" },
                    "verified": { "type": "boolean" },
                    "verification": { "type": ["object", "null"] },
                    "session": { "type": ["object", "null"] },
                    "session_basis": { "type": "string" },
                    "session_ambiguous": { "type": "boolean" },
                    "landed_on_base": { "type": ["boolean", "null"] },
                    "on_base": { "type": ["boolean", "null"] },
                    "base_oid": { "type": ["string", "null"] },
                    "merge_base": { "type": ["string", "null"] },
                    "ahead": { "type": ["integer", "null"] },
                    "behind": { "type": ["integer", "null"] },
                    "base_relation_reason": { "type": "string" }
                },
                "required": [
                    "commit_sha", "distance", "confidence", "is_fresh", "unmeasured_reason",
                    "notes_readable", "verified", "verification", "session", "landed_on_base",
                    "on_base",
                    "base_oid", "merge_base", "ahead", "behind", "base_relation_reason"
                ]
            }),
        ),
        tool(
            "waylode_landed",
            "Has a commit landed",
            "Has a commit's work reached a base, and how. `landed: true` with `via`: `merge` when a merge commit joined it to the base (checked before `ff`, so a non-tip commit of a `--no-ff` branch is `merge`), `ff` when the base's own line runs through it, `squash` when one base commit carries the patch of its whole branch (checked before `rebase`, so a one-commit squash names its commit), `rebase` when every patch is on the base under new ids, `tree` when none of those match but merging it into the base changes nothing (its content is already there; no single commit is named). `merge_commit` is the base commit that brought it in (merge or squash). `landed: false` only when absence is provable: no route found, the base was searched in full, and merging the work in would add something. Everything else is null with `reason` (a code) and `error` (words): `partial_clone_fetch_required` (a partial clone: nothing is run, because git would fetch a missing blob), `search_depth_exceeded` (the base is longer than the 1000-commit squash search, so absence in the part searched proves nothing), `content_not_provable` (the work conflicts with the base, or merging it adds content but the base changed the same paths since the fork, so it may have landed edited and been changed since), `unrelated_history` (no common history, no matching patch or tree), `shallow_clone`, `unresolvable`, `not_measured`, `comparison_failed`. `reverted: true` only when a revert commit naming the landing is found after it in the base's history (`reverted_by`); a reland reads false, a revert chain longer than four is null with `reverted_reason` starting `revert_chain_exceeded`; no content inference, so `merge -s ours` reads landed and not reverted. `landed_at` is the Unix time the base first contained the landing, from the base branch's own reflog (never HEAD's; `HEAD` means the branch it is on) with `landed_at_source: reflog`, or the landing commit's date for a base with no reflog (`commit_date`); null with `landed_at_reason` when the reflog is absent, expired or older than its 1000 newest entries. Read-only: the content comparison runs in a quarantined object directory that is deleted afterwards, so no ref, index, working-tree file or repository object is written.",
            LandedArgs::properties(),
            &LandedArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "commit": { "type": "string" },
                    "base_oid": { "type": ["string", "null"] },
                    "landed": { "type": ["boolean", "null"] },
                    "via": {
                        "type": ["string", "null"],
                        "enum": ["ff", "merge", "squash", "rebase", "tree", null]
                    },
                    "merge_commit": { "type": ["string", "null"] },
                    "landed_at": { "type": ["integer", "null"] },
                    "landed_at_source": {
                        "type": ["string", "null"],
                        "enum": ["reflog", "commit_date", null]
                    },
                    "landed_at_reason": { "type": "string" },
                    "reverted": { "type": ["boolean", "null"] },
                    "reverted_by": { "type": ["string", "null"] },
                    "reverted_reason": { "type": "string" },
                    "reason": {
                        "type": ["string", "null"],
                        "enum": [
                            "partial_clone_fetch_required", "search_depth_exceeded",
                            "shallow_clone", "unresolvable", "not_measured",
                            "content_not_provable", "comparison_failed", "unrelated_history", null
                        ]
                    },
                    "error": { "type": "string" }
                },
                "required": [
                    "commit", "base_oid", "landed", "via", "merge_commit", "landed_at",
                    "landed_at_source", "landed_at_reason", "reverted", "reverted_by",
                    "reverted_reason", "reason", "error"
                ]
            }),
        ),
        tool(
            "waylode_awake_status",
            "Read macOS Keep Awake status",
            "Inspect the host Keep Awake session state, lid/battery/thermal readings, sudoers & LaunchAgent backstop readiness, waiting audio outputs, and throttled Chromium browsers. Queries the running Waylode app over its mailbox on macOS when available, or reads persisted session state otherwise.",
            AwakeStatusArgs::properties(),
            &AwakeStatusArgs::required(),
            awake_snapshot_output_schema(),
        ),
        mutating_tool(
            "waylode_awake_session",
            "Control macOS Keep Awake session",
            "Start, extend, or end the running Waylode (macOS) Keep Awake session via its single-instance mailbox. Refused off macOS, when the Waylode desktop app is not running, or while the awake tool family is off: it starts off, and the person enables it with \"mcp\": {\"awake\": true} in tools.json.",
            AwakeSessionArgs::properties(),
            &AwakeSessionArgs::required(),
            awake_snapshot_output_schema(),
            false,
        ),
        tool(
            "waylode_pr_list",
            "List GitHub pull requests",
            "List GitHub pull requests for a repository with aggregate CI status, review decision, and draft/fork metadata via `gh pr list`. Read-only; degrades explicitly when `gh` or a GitHub remote is unavailable.",
            PrListArgs::properties(),
            &PrListArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "pull_requests": { "type": "array", "items": { "type": "object" } },
                    "truncated": { "type": "boolean" }
                },
                "required": ["pull_requests", "truncated"]
            }),
        ),
        tool(
            "waylode_pr_view",
            "View GitHub pull request details",
            "Fetch full metadata, mergeability, head commit OID, aggregate CI status, and structured individual Check Runs for a single pull request via `gh pr view`. Read-only.",
            PrViewArgs::properties(),
            &PrViewArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "number": { "type": "integer" },
                    "title": { "type": "string" },
                    "state": { "type": "string" },
                    "head_oid": { "type": "string" },
                    "ci_status": { "type": "string" },
                    "checks": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["number", "title", "state", "head_oid", "ci_status", "checks"]
            }),
        ),
        tool(
            "waylode_pr_checks",
            "Inspect pull request Check Runs, annotations, and logs",
            "Return every structured Check Run and Status Context from a pull request's `statusCheckRollup`, optionally fetching on-demand failure annotations via `gh api` when `include_annotations` is true and cached Actions job logs via `gh api` when `include_logs` is true. Read-only.",
            PrChecksArgs::properties(),
            &PrChecksArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "number": { "type": "integer" },
                    "head_oid": { "type": "string" },
                    "ci_status": { "type": "string" },
                    "checks": { "type": "array", "items": { "type": "object" } },
                    "annotations": { "type": "array", "items": { "type": "object" } },
                    "logs": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["number", "head_oid", "ci_status", "checks", "annotations", "logs"]
            }),
        ),
        tool(
            "waylode_pr_preflight",
            "Run local-first PR preflight checks",
            "Validate working-tree cleanliness, check git-native `ci_local` verification notes on `head_oid`, run a quarantined `git merge-tree` dry run against the base branch via ObjectQuarantine, and report failing checks without mutating any local branch, working tree, or object database.",
            PrPreflightArgs::properties(),
            &PrPreflightArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "verdict": { "type": "string" },
                    "head_oid": { "type": "string" },
                    "base_ref": { "type": "string" },
                    "working_tree_clean": { "type": "boolean" },
                    "ci_note": { "type": "object" },
                    "mergeability": { "type": "object" },
                    "blockers": { "type": "array", "items": { "type": "string" } },
                    "warnings": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["verdict", "head_oid", "base_ref", "working_tree_clean", "ci_note", "mergeability", "blockers", "warnings"]
            }),
        ),
        tool(
            "waylode_pr_order",
            "Compute cross-PR conflicts and DevMap merge order",
            "Fetch open pull request heads via per-call `refs/pull/N/head` staging refs (always cleaned up on drop), run bounded pairwise quarantined `git merge-tree` conflict checks, overlay DevMap dependency edges, and return a deterministic topological merge sequence with cycle and truncation warnings.",
            PrOrderArgs::properties(),
            &PrOrderArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "available": { "type": "boolean" },
                    "truncated": { "type": "boolean" },
                    "devmap_available": { "type": "boolean" },
                    "order": { "type": "array", "items": { "type": "object" } },
                    "conflicts": { "type": "array", "items": { "type": "object" } },
                    "dependencies": { "type": "array", "items": { "type": "object" } },
                    "cycles": { "type": "array", "items": { "type": "array", "items": { "type": "integer" } } },
                    "warnings": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["ok", "available", "truncated", "devmap_available", "order", "conflicts", "dependencies", "cycles", "warnings"]
            }),
        ),
        tool(
            "waylode_pr_triage",
            "Run local-first pull request risk triage (single or batch)",
            "Compute deterministic local pull request risk from local Git diff scope (resolving head_oid, refs/waylode/pr/<n>/head, refs/remotes/pr/<n>, local branches, or caller-provided paths), sibling worktree collisions, local cross-PR ref overlap, DevMap blast radius, and optional local Lappi advisor status with zero network calls. Single mode triages one pull request or branch; batch mode (batch=true or pr_numbers) runs budgeted triage over the listed or all locally fetched PR refs. Read-only.",
            PrTriageArgs::properties(),
            &PrTriageArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "mode": { "type": "string" },
                    "deterministic_risk": { "type": "string" },
                    "reasons": { "type": "array", "items": { "type": "string" } },
                    "diff": { "type": "object" },
                    "collisions": { "type": "object" },
                    "stack_conflicts": { "type": "object" },
                    "impact": { "type": "object" },
                    "advisor": { "type": "object" },
                    "items": { "type": "array", "items": { "type": "object" } },
                    "triaged_count": { "type": "integer" },
                    "budget_exhausted": { "type": "boolean" },
                    "truncated": { "type": "boolean" },
                    "elapsed_ms": { "type": "integer" },
                    "generated_at": { "type": "string" }
                },
                "required": ["mode", "generated_at"]
            }),
        ),
        mutating_tool(
            "waylode_pr_create",
            "Create GitHub pull request",
            "Open a pull request from the current branch into `base` via `gh pr create` under repository trust and `harness::guard_command`. Never pushes implicitly.",
            PrCreateArgs::properties(),
            &PrCreateArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "output": { "type": "string" },
                    "policy": { "type": "object" }
                },
                "required": ["ok", "output", "policy"]
            }),
            false,
        ),
        mutating_tool(
            "waylode_pr_review",
            "Submit GitHub pull request review",
            "Submit an approve, comment, or request_changes review on a pull request via `gh pr review` under repository trust and `harness::guard_command`.",
            PrReviewArgs::properties(),
            &PrReviewArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "output": { "type": "string" },
                    "policy": { "type": "object" }
                },
                "required": ["ok", "output", "policy"]
            }),
            false,
        ),
        destructive_tool(
            "waylode_pr_merge",
            "Merge GitHub pull request",
            "Merge a pull request via `gh pr merge` pinned to `head_oid` (`--match-head-commit`) under repository trust and `harness::guard_command`. Fails closed when local preflight detects a conflict or stale head unless `override_preflight` is explicitly true.",
            PrMergeArgs::properties(),
            &PrMergeArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "output": { "type": "string" },
                    "policy": { "type": "object" }
                },
                "required": ["ok", "output", "policy"]
            }),
        ),
        mutating_tool(
            "waylode_pr_sync",
            "Sync remote PR head refs locally",
            "Fetch remote pull request head refs into `refs/waylode/pr/<n>/head` (or inspect already-fetched local refs when `offline: true`) under repository trust and `harness::guard_command`.",
            PrSyncArgs::properties(),
            &PrSyncArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "remote": { "type": "string" },
                    "offline": { "type": "boolean" },
                    "forge": { "type": ["object", "null"] },
                    "synced_prs": { "type": "array", "items": { "type": "integer" } },
                    "total_local_refs": { "type": "integer" },
                    "warnings": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["ok", "repo_path", "remote", "offline", "synced_prs", "total_local_refs", "warnings"]
            }),
            false,
        ),
        tool(
            "waylode_pr_list_refs",
            "List locally fetched PR refs",
            "List all locally fetched PR head refs (`refs/waylode/pr/<n>/head` and `refs/remotes/pr/<n>`) with commit metadata, merge-base, stack parent detection, and locked-branch flags without network calls.",
            PrListRefsArgs::properties(),
            &PrListRefsArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "base_ref": { "type": "string" },
                    "total": { "type": "integer" },
                    "prs": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["ok", "repo_path", "base_ref", "total", "prs"]
            }),
        ),
        tool(
            "waylode_pr_cluster",
            "Cluster local PRs by patch-ID and AST fingerprint",
            "Run 2-stage local duplicate clustering (`git patch-id --stable` plus Type-1 exact, Type-2 structural, and Type-3 MinHash AST diff fingerprinting) strictly against fetched Git objects with zero forge calls.",
            PrClusterArgs::properties(),
            &PrClusterArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "base_ref": { "type": "string" },
                    "total_prs": { "type": "integer" },
                    "unique_clusters": { "type": "integer" },
                    "duplicate_count": { "type": "integer" },
                    "clusters": { "type": "array", "items": { "type": "object" } },
                    "advisory_clusters": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["ok", "repo_path", "base_ref", "total_prs", "unique_clusters", "duplicate_count", "clusters", "advisory_clusters"]
            }),
        ),
        tool(
            "waylode_pr_plan_dry_run",
            "Simulate cumulative PR merge train locally",
            "Build a deterministic, SHA-256 `plan_hash`-pinned cumulative merge and duplicate-closure dry-run plan inside `ObjectQuarantine` without writing to `.git/objects` or `.git/refs`.",
            PrPlanDryRunArgs::properties(),
            &PrPlanDryRunArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "base_ref": { "type": "string" },
                    "base_sha": { "type": "string" },
                    "merge_method": { "type": "string" },
                    "dependency_policy": { "type": "string" },
                    "plan_hash": { "type": "string" },
                    "total_prs": { "type": "integer" },
                    "ready_to_merge": { "type": "integer" },
                    "duplicate_closures": { "type": "integer" },
                    "skipped": { "type": "integer" },
                    "actions": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["ok", "repo_path", "base_ref", "base_sha", "merge_method", "plan_hash", "total_prs", "ready_to_merge", "duplicate_closures", "skipped", "actions"]
            }),
        ),
        destructive_tool(
            "waylode_pr_execute_plan",
            "Execute approved PR orchestration plan",
            "Execute a previously dry-run PR merge/duplicate-closure plan via `gh` under repository trust. Every merge and close command line is judged by `harness::guard_command` exactly as it will run, all before the first runs, and every merge passes the same fresh fail-closed preflight merge gate as `waylode_pr_merge` (no override). Fails closed with a typed `PrExecutionRefusal` and zero forge calls on a missing `approval_receipt` or one that does not name the plan, a missing/mismatched `plan_hash`, a stale or missing `expected_head_shas` pin for any PR the plan merges or closes, a refused or unjudged command line, or `admin: true`; a refused merge gate stops the plan at that PR.",
            PrExecutePlanArgs::properties(),
            &PrExecutePlanArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "repo_path": { "type": "string" },
                    "plan_hash": { "type": "string" },
                    "approval_receipt": { "type": "string" },
                    "executed_count": { "type": "integer" },
                    "skipped_count": { "type": "integer" },
                    "actions": { "type": "array", "items": { "type": "object" } },
                    "refusal": { "type": ["object", "null"] }
                },
                "required": ["ok", "repo_path", "plan_hash", "approval_receipt", "executed_count", "skipped_count", "actions"]
            }),
        ),
        tool(
            "waylode_best_of_n_list",
            "List Best-of-N races",
            "List Best-of-N candidate races for a trusted repository via the running headless Waylode daemon (`wayloded --listen`). Returns a clear error when the daemon is unavailable.",
            BestOfNListArgs::properties(),
            &BestOfNListArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "races": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["races"]
            }),
        ),
        mutating_tool(
            "waylode_best_of_n_start",
            "Start a Best-of-N race",
            "Start a new Best-of-N race in isolated candidate worktrees via the headless Waylode daemon (`wayloded --listen`). Requires explicit `user_consented_multi_agent: true`, repository trust, and supported providers (`claude` or `codex`).",
            BestOfNStartArgs::properties(),
            &BestOfNStartArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "race": { "type": "object" }
                },
                "required": ["race"]
            }),
            false,
        ),
        tool(
            "waylode_best_of_n_compare",
            "Compare Best-of-N candidates",
            "Compare candidates in a Best-of-N race via the headless Waylode daemon, including ephemeral quarantined dirty-worktree churn metrics, verification status, and optional double-gated patch-fusion readiness.",
            BestOfNRaceArgs::properties(),
            &BestOfNRaceArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "comparison": { "type": "object" }
                },
                "required": ["comparison"]
            }),
        ),
        mutating_tool(
            "waylode_best_of_n_verify",
            "Verify a Best-of-N candidate",
            "Run or re-run the repository's verification inside a Best-of-N candidate worktree via the headless Waylode daemon under repository trust and `harness::guard_command`. Returns the race's refreshed comparison matrix.",
            BestOfNVerifyArgs::properties(),
            &BestOfNVerifyArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "comparison": { "type": "object" }
                },
                "required": ["comparison"]
            }),
            true,
        ),
        destructive_tool(
            "waylode_best_of_n_promote",
            "Promote a Best-of-N winner",
            "Promote a winning Best-of-N candidate onto the target branch and retire losing candidate worktrees via the headless Waylode daemon under repository trust and `harness::guard_command`.",
            BestOfNPromoteArgs::properties(),
            &BestOfNPromoteArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "result": { "type": "object" }
                },
                "required": ["result"]
            }),
        ),
        destructive_tool(
            "waylode_best_of_n_cancel",
            "Cancel a Best-of-N race",
            "Cancel an active Best-of-N race or retry cleanup of unretired losing candidate worktrees via the headless Waylode daemon under repository trust and `harness::guard_command`.",
            BestOfNRaceArgs::properties(),
            &BestOfNRaceArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "race": { "type": "object" }
                },
                "required": ["race"]
            }),
        ),
        mutating_tool(
            "waylode_best_of_n_record_run",
            "Record Best-of-N candidate run",
            "Record or update the result of a finished external or managed run for a Best-of-N candidate via the headless Waylode daemon under repository trust.",
            BestOfNRecordRunArgs::properties(),
            &BestOfNRecordRunArgs::required(),
            json!({
                "type": "object",
                "properties": {
                    "race": { "type": "object" }
                },
                "required": ["race"]
            }),
            true,
        ),
    ];
    tools.extend(devmap_parity::tool_definitions());
    tools
}

pub fn tool_catalog() -> Vec<McpToolInfo> {
    tools()
        .into_iter()
        .map(|t| McpToolInfo {
            name: t["name"].as_str().unwrap_or_default().to_string(),
            title: t["title"].as_str().unwrap_or_default().to_string(),
            description: t["description"].as_str().unwrap_or_default().to_string(),
        })
        .collect()
}

fn discover_result(modern: bool) -> Value {
    cacheable(
        modern,
        envelope(
            modern,
            json!({
                "supportedVersions": [PROTOCOL_VERSION],
                "capabilities": capabilities(),
                "instructions": "Waylode control plane (110 canonical tools by default: 97 waylode_* + 13 devmap_*; set WAYLODE_MCP_NO_DEVMAP=1 when standalone `devmap mcp` is loaded). Read tools (readOnlyHint: true) never mutate git or task state: waylode_insights, waylode_sessions, waylode_status, waylode_active_changes, waylode_collision_risk, waylode_merge_conflicts, waylode_merge_queue_plan, waylode_change_context, waylode_ledger_events, waylode_turn_checkpoints, waylode_task_view, waylode_list_tasks, waylode_get_task, waylode_terminal_list, waylode_terminal_wait, waylode_terminal_read, waylode_worktree_inbox, waylode_inbox_read, waylode_agent_peers, waylode_agent_peek, waylode_agent_status, waylode_worktree_radar, waylode_campaign_audit, waylode_host_load, waylode_awake_status, waylode_stack_info, waylode_stack_restack (a proposal; the person restacks), waylode_codeintel_*, waylode_provenance, waylode_landed, waylode_pr_list, waylode_pr_view, waylode_pr_checks, waylode_pr_preflight, waylode_pr_order, waylode_pr_triage, waylode_pr_list_refs, waylode_pr_cluster, waylode_pr_plan_dry_run, waylode_best_of_n_list, waylode_best_of_n_compare, and devmap_*. Writes are policy-gated (repository trust + harness::guard_command) across: task board (waylode_add_task, waylode_import_tasks, waylode_set_task_symbols, waylode_complete_task, waylode_delete_task, waylode_merge_tasks), worktrees & landing/stacks/checkpoints/best-of-n (waylode_worktree_create, waylode_worktree_switch, waylode_worktree_isolate, waylode_worktree_prune, waylode_worktree_merge, waylode_worktree_merge_batch, waylode_worktree_commit, waylode_worktree_claim, waylode_worktree_release, waylode_worktree_send_message, waylode_worktree_overlay_sync, waylode_land_proposals, waylode_checkpoint_restore, waylode_best_of_n_start, waylode_best_of_n_verify, waylode_best_of_n_promote, waylode_best_of_n_cancel, waylode_best_of_n_record_run), pull requests (waylode_pr_create, waylode_pr_review, waylode_pr_merge, waylode_pr_sync, waylode_pr_execute_plan), inbox/A2A/handoffs/claims/kickoff (waylode_inbox_post, waylode_inbox_withdraw, waylode_inbox_answer, waylode_kickoff_agent, waylode_agent_register, waylode_agent_deregister, waylode_agent_send, waylode_agent_inbox, waylode_agent_wait, waylode_agent_handoff, waylode_agent_result, waylode_claim_transfer), and desktop terminal/browser/teardown (waylode_browser_open, waylode_terminal_spawn, waylode_terminal_exec, waylode_terminal_open_file, waylode_terminal_send, waylode_terminal_close, waylode_session_teardown). Host Keep Awake on macOS (waylode_awake_session) is a host-wide write with no repository-trust gate: it reaches only the running app's own session over its mailbox, and it is refused until the person turns on the awake tool family (\"mcp\": {\"awake\": true} in tools.json), which starts off. Start with waylode_insights and waylode_host_load before fanning out parallel lanes; use waylode_change_context, waylode_collision_risk, waylode_merge_queue_plan, waylode_worktree_claim, waylode_worktree_radar, and waylode_agent_* / waylode_claim_transfer for multi-agent coordination; land cleanly with waylode_worktree_commit, waylode_worktree_merge_batch, waylode_land_proposals, waylode_stack_restack, waylode_pr_preflight, waylode_pr_order, waylode_pr_sync, waylode_pr_cluster, waylode_pr_plan_dry_run, waylode_pr_execute_plan, and waylode_pr_merge; wrap up with waylode_agent_deregister, waylode_worktree_release, waylode_session_teardown, and waylode_complete_task. Views are also addressable as waylode://<facet>{+repo_path} resources; waylode://server/manifest describes the full catalog. Pass absolute repo_path on every repository-scoped call.",
            }),
        ),
        DISCOVER_TTL_MS,
    )
}

/// One paginated list result, in whichever era's shape applies.
fn list_result(
    modern: bool,
    key: &str,
    items: Vec<Value>,
    params: &Value,
    list: &'static str,
    ttl_ms: u64,
) -> Result<Value, page::CursorError> {
    // A cursor that is present but not a string is malformed, not absent:
    // silently treating `{"cursor": 7}` as page one would restart a listing the
    // client believed it was continuing.
    let cursor = match params.get("cursor") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.as_str()),
        Some(_) => return Err(page::CursorError::Malformed),
    };
    let paged = page::slice(items, cursor, list)?;
    let mut body = json!({ key: paged.items });
    if let Some(next) = paged.next_cursor {
        body["nextCursor"] = json!(next);
    }
    Ok(cacheable(modern, envelope(modern, body), ttl_ms))
}

/// A tool's successful result, fitted to `budget` bytes on the wire (see
/// [`budget`]): the payload as `structuredContent` in the modern era, and its
/// compact serialization in a text block in both.
///
/// The text is there because the spec asks for it ("a tool that returns
/// structured content SHOULD also return the serialized JSON in a TextContent
/// block") and legacy clients read nothing else. It is compact because
/// pretty-printing cost a third again, and bounded in the modern era because
/// carrying every large payload twice at full size did the rest. A payload too
/// large to cut is a tool execution error that says so.
fn complete_tool_result(modern: bool, payload: Value, budget: usize) -> Value {
    match budget::fit(modern, payload, budget) {
        Ok(fitted) => {
            let mut body = json!({
                "content": [{ "type": "text", "text": fitted.text }],
                "isError": false
            });
            if let Some(structured) = fitted.structured {
                body["structuredContent"] = structured;
            }
            envelope(modern, body)
        }
        Err(message) => tool_exec_error(modern, message),
    }
}

/// A tool *execution* error: reported inside the result so a model can
/// self-correct, in both eras. The spec names input-validation failures as
/// exactly this kind of error, not a protocol one.
fn tool_exec_error(modern: bool, message: impl Into<String>) -> Value {
    envelope(
        modern,
        json!({
            "content": [{ "type": "text", "text": message.into() }],
            "isError": true
        }),
    )
}

/// Check `arguments` against the named tool's declared `inputSchema`.
///
/// This is the spec's *"Servers **MUST**: Validate all tool inputs"*. Before it
/// existed the schema was decoration and a wrong-typed argument silently became
/// a default.
fn validate_arguments(requested: &str, arguments: &Value) -> Result<(), String> {
    let canonical = canonical_tool_name(requested);
    let name = canonical.as_ref();
    let Some(tool) = catalog().iter().find(|t| t["name"] == name) else {
        return Ok(());
    };
    let violations = validate::validate(arguments, &tool["inputSchema"]);
    if violations.is_empty() {
        return Ok(());
    }
    Err(validate::refusal(name, &violations))
}

/// Open the task board's profile. `create` is for writes; a read of a machine
/// with no board yet answers `None` rather than creating one.
fn open_task_profile(create: bool) -> Result<Option<dc_store::Store>, String> {
    let path = task_profile_path()?;
    if !create && !path.exists() {
        return Ok(None);
    }
    if create {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        return open_shared_profile(dc_store::Store::open(&path));
    }
    open_shared_profile(dc_store::Store::open_existing(&path))
}

/// Opens the task board's profile read-only. A machine with no board yet answers
/// `None` rather than creating one. Does not run DDL, WAL switch, schema migrations,
/// or lease sweeps.
fn open_task_profile_readonly() -> Result<Option<dc_store::Store>, String> {
    let path = task_profile_path()?;
    if !path.exists() {
        return Ok(None);
    }
    open_shared_profile(dc_store::Store::open_readonly(&path))
}

/// The task profile is shared with the desktop app, which owns its schema.
/// This server may be older or newer than the app, so its handle never
/// upgrades: a request that needs the upgrade fails with
/// `schema_upgrade_required` and leaves the profile as it found it.
fn open_shared_profile(
    opened: Result<dc_store::Store, dc_store::StoreError>,
) -> Result<Option<dc_store::Store>, String> {
    let mut store = opened.map_err(|e| e.to_string())?;
    store.refuse_workbench_upgrades();
    Ok(Some(store))
}

/// Fail-soft read-only lookup from `run_id` to board `task_id`.
///
/// Opens the shared profile store at most once per `waylode_sessions` call
/// with `SQLITE_OPEN_READ_ONLY` and `refuse_workbench_upgrades`, returning
/// `None` if the store is absent or requires a schema upgrade rather than
/// failing a read-only session listing.
fn with_sessions_run_lookup<T>(f: impl FnOnce(&dyn Fn(&str) -> Option<String>) -> T) -> T {
    let store_cell: std::cell::OnceCell<Option<dc_store::Store>> = std::cell::OnceCell::new();
    let lookup = |run_id: &str| -> Option<String> {
        let store = store_cell
            .get_or_init(|| {
                let path = task_profile_path().ok()?;
                if !path.exists() {
                    return None;
                }
                let mut store = dc_store::Store::open_readonly(&path).ok()?;
                store.refuse_workbench_upgrades();
                Some(store)
            })
            .as_ref()?;
        let raw = store
            .workbench_request("runs.get", &json!({ "id": run_id }).to_string())
            .ok()?;
        let res: Value = serde_json::from_str(&raw).ok()?;
        res.get("item")
            .and_then(|item| item.get("task_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    f(&lookup)
}

/// The values of `delivery_outcome` on `waylode_agent_send`, `waylode_agent_handoff` and
/// `waylode_agent_result`: one wording, so the three schemas cannot drift apart.
const DELIVERY_OUTCOME_DESCRIPTION: &str = "What happened to the wake. woken_immediately: a waiting listener or a managed run answered, so a live recipient was reached. queued_for_next_turn: a managed run took it for its next turn, or the recipient is a dormant IDE conversation that reads it on its next human turn. queued_for_hook_boundary: deposited; the recipient reads it at its next hook boundary or inbox read (also the default for a live recipient nothing is waiting on, and for an exited or unknown one). wake_scheduled: an agy tab has an auto-wake scheduled (it fires only if the tab is mounted, idle and agy is in the foreground). awaiting_banner_confirm: an agy tab was shown a banner and waits for a person's confirmation. queued_for_main_wake: the main window is hibernated and is being woken to deliver it. requires_resume: the recipient is resumable, not live. paused_hop_limit: at or past the hop limit, so it never auto-wakes anyone (auto_wake_suppressed true); a message exactly at the limit is deposited, one past it is on the bus only (mailbox reason hop_limit). bus_only: on the bus but not in a mailbox. already_delivered: an exact retry. broadcast_delivered, fanout_delivered, partial_delivery or delivery_failed: the summary of a broadcast or fan-out (to_peers or provider:<name>)";

#[cfg(not(test))]
fn task_profile_path() -> Result<std::path::PathBuf, String> {
    crate::workbench::intake::default_profile_path().map_err(|e| e.message)
}

#[cfg(test)]
thread_local! {
    static PROFILE_OVERRIDE: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// A test never reaches the person's real board: without an override it fails.
#[cfg(test)]
fn task_profile_path() -> Result<std::path::PathBuf, String> {
    PROFILE_OVERRIDE
        .with(|cell| cell.borrow().clone())
        .ok_or_else(|| {
            "test did not set PROFILE_OVERRIDE; refusing to touch the real task profile".to_string()
        })
}

fn workbench_message(error: crate::workbench::WorkbenchError) -> String {
    format!("{}: {}", error.code, error.message)
}

/// How a read that the spawn gate deferred is asked once more.
///
/// `gitpulse-mcp` runs every spawn as background work that waits for budget
/// (`run_process_awaiting_background_budget`): a spawn short of budget waits
/// up to about 2 s (`SPAWN_QUEUE_BUDGET`) for the refill and is then refused
/// as a deferral, so a deferral here means the budget stayed at or below the
/// background reserve for that whole wait. One retry, after a delay of one
/// refill interval plus jitter of up to the same again (under 250 ms at the
/// production 8 tokens a second), so concurrent readers refused in the same
/// instant do not come back in the same instant.
///
/// The real bound on one call: a snapshot pass is soft-bounded at 10 s by
/// `SNAPSHOT_DEADLINE`, plus at most one spawn already waiting (2 s) when that
/// clock runs out. The retry is skipped unless the first pass ended, with its
/// delay, before `DEFERRAL_RETRY_WINDOW` (5 s) after the request began
/// (`the_retry_is_bounded_and_respects_the_deadline`). So the worst case is a
/// first pass that ends just inside the window, the delay, and a second pass of
/// up to 12 s: [`WORST_CASE_DEFERRED_READ`] (5 s + 2 x 12 s = 29 s as a ceiling
/// that counts both passes at their maximum), under the 60 s
/// `DEFAULT_CALL_BUDGET` (pinned by a test in `gitpulse-mcp`). The retry itself
/// is owned by [`crate::engine::process::deferral_retry`], which the policy
/// gate's binding lookup shares.
pub(crate) use crate::engine::process::deferral_retry::{retry_once_on_deferral, DeferralRetry};

/// Longest a read may run, counted from the start of the request, and still be
/// retried: a call that already spent this long has no budget for a second
/// attempt. Well inside the transport's own per-call budget.
const DEFERRAL_RETRY_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

/// A ceiling on one insights read that was deferred and retried: the retry
/// window, plus two passes each at the snapshot's soft deadline and one spawn's
/// wait for budget. `gitpulse-mcp` asserts it stays under its per-call budget.
pub const WORST_CASE_DEFERRED_READ: std::time::Duration = std::time::Duration::from_secs(
    DEFERRAL_RETRY_WINDOW.as_secs()
        + 2 * (insights::SNAPSHOT_DEADLINE.as_secs()
            + crate::engine::process::SPAWN_QUEUE_BUDGET.as_secs()),
);

/// [`retry_once_on_deferral`] for an insights payload: marks every deferred
/// facet (see [`insights::mark_deferrals`]) on whichever answer is returned,
/// so the reader sees `deferred` and `retry_after_ms` only when the retry
/// also deferred, and sees neither when it succeeded.
pub(crate) fn read_insights(read: impl Fn() -> Value, retry: &DeferralRetry<'_>) -> Value {
    retry_once_on_deferral(
        || {
            let mut value = read();
            let deferred = insights::mark_deferrals(&mut value);
            (value, deferred)
        },
        |(_, deferred)| *deferred,
        retry,
    )
    .0
}

/// Calls `body` with the production retry: real clock, real sleep, a window
/// counted from now.
fn with_production_retry<T>(body: impl FnOnce(&DeferralRetry<'_>) -> T) -> T {
    crate::engine::process::deferral_retry::with_production_retry_window(
        DEFERRAL_RETRY_WINDOW,
        body,
    )
}

/// The repository address a read resolves, retried once if the spawn gate
/// deferred the Git read behind it.
fn read_address(
    repo: &str,
    retry: &DeferralRetry<'_>,
) -> Result<crate::ledger::bindings::BindingAddress, String> {
    retry_once_on_deferral(
        || crate::ledger::bindings::repository_address_readonly(repo),
        |result| {
            result
                .as_ref()
                .is_err_and(|error| error.code == crate::ledger::bindings::DEFERRED_WORKTREE)
        },
        retry,
    )
    .map_err(|error| error.to_string())
}

/// [`read_address`] plus the legacy-unconsolidated caveat, from one family
/// resolution, for the reads that report what they could not see.
fn read_target(
    repo: &str,
    retry: &DeferralRetry<'_>,
) -> Result<
    (
        crate::ledger::bindings::BindingAddress,
        Option<&'static str>,
    ),
    String,
> {
    retry_once_on_deferral(
        || crate::ledger::bindings::repository_read_target(repo),
        |result| {
            result
                .as_ref()
                .is_err_and(|error| error.code == crate::ledger::bindings::DEFERRED_WORKTREE)
        },
        retry,
    )
    .map_err(|error| error.to_string())
}

/// Repository root, the caller session id, the caller token, and the standalone
/// `mcp-<pid>` caller name (set only when there is no terminal session).
type OrchestrateContext = (String, Option<String>, Option<String>, Option<String>);

fn resolve_orchestrate_context(
    repo_path: &str,
    caller_session_id: Option<String>,
    caller_token: Option<String>,
) -> Result<OrchestrateContext, String> {
    resolve_orchestrate_context_by(
        crate::repository_trust::require,
        repo_path,
        caller_session_id,
        caller_token,
    )
}

/// [`resolve_orchestrate_context`] for the three terminal reads (`list`, `read`,
/// `wait`): an inert repository is admitted too. The resolution reads the
/// environment and the filesystem and starts nothing; a terminal can only be
/// started in an approved repository, so on an inert one these report that
/// there is none. Spawn, exec, send, close and open_file stay on an approval.
fn resolve_orchestrate_context_read(
    repo_path: &str,
    caller_session_id: Option<String>,
    caller_token: Option<String>,
) -> Result<OrchestrateContext, String> {
    resolve_orchestrate_context_by(
        crate::repository_trust::require_git_safe,
        repo_path,
        caller_session_id,
        caller_token,
    )
}

fn resolve_orchestrate_context_by(
    admit: fn(&std::path::Path) -> Result<(), CommandError>,
    repo_path: &str,
    caller_session_id: Option<String>,
    caller_token: Option<String>,
) -> Result<OrchestrateContext, String> {
    admit(std::path::Path::new(repo_path)).map_err(CommandError::into_message)?;
    let root = crate::engine::git_cli::find_git_root(std::path::Path::new(repo_path))
        .ok_or_else(|| format!("{repo_path} is not inside a git repository"))?;
    let repo = root.to_string_lossy().into_owned();
    let (sid, tok, standalone) = read_caller_env(|| {
        let sid = caller_session_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                crate::env_compat::var_compat(
                    crate::terminal::TERMINAL_SESSION_ENV,
                    crate::terminal::LEGACY_TERMINAL_SESSION_ENV,
                )
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                crate::env_compat::var_compat(
                    crate::alerts::bridge::SESSION_ENV,
                    crate::alerts::bridge::LEGACY_SESSION_ENV,
                )
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
            });
        let tok = caller_token
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                crate::env_compat::var_compat(
                    crate::terminal::orchestrate::SESSION_TOKEN_ENV,
                    crate::terminal::orchestrate::LEGACY_SESSION_TOKEN_ENV,
                )
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
            });
        // The standalone key is an environment read too: resolving it here
        // keeps every identity variable inside the one locked read.
        let standalone = (sid.is_none() && tok.is_none()).then(|| {
            crate::terminal::orchestrate::standalone_caller_id(|| {
                format!("mcp-{}", std::process::id())
            })
        });
        (sid, tok, standalone)
    });

    match (sid, tok) {
        (Some(sid), Some(tok)) => Ok((repo, Some(sid), Some(tok), None)),
        (None, None) => {
            let external = standalone.unwrap_or_else(|| {
                Err("standalone caller was not resolved with the caller environment".to_string())
            })?;
            Ok((repo, None, None, Some(external)))
        }
        (Some(_), None) => Err(format!(
            "partial terminal caller credentials: caller_session_id is set without {} / caller_token (provide both, or omit both to use standalone mcp-<pid> orchestration)",
            crate::terminal::orchestrate::SESSION_TOKEN_ENV
        )),
        (None, Some(_)) => Err(format!(
            "partial terminal caller credentials: caller_token is set without {} / {} / caller_session_id (provide both, or omit both to use standalone mcp-<pid> orchestration)",
            crate::terminal::TERMINAL_SESSION_ENV,
            crate::alerts::bridge::SESSION_ENV
        )),
    }
}

fn ask_app_to_orchestrate(
    call: crate::terminal::orchestrate::OrchestrateCall,
) -> Result<Value, String> {
    static NEXT_REQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let profile =
        crate::browser::profile_dir().ok_or("Waylode's profile directory is unknown (no HOME)")?;
    if let Some(owner) =
        crate::desktop::instance::reach_owner(&profile, std::time::Duration::from_secs(2))
    {
        let seq = NEXT_REQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let req_id = format!("mcp-{}-{seq}", std::process::id());
        return owner.orchestrate(&req_id, call);
    }
    #[cfg(not(test))]
    {
        if matches!(
            call,
            crate::terminal::orchestrate::OrchestrateCall::OpenFile { .. }
        ) {
            return Err(
                "Waylode desktop window is not running, so the split-pane file viewer cannot open"
                    .to_string(),
            );
        }
        static HEADLESS_SESSIONS: std::sync::OnceLock<
            Result<crate::terminal::TerminalSessions, String>,
        > = std::sync::OnceLock::new();
        let sessions = HEADLESS_SESSIONS.get_or_init(|| {
            let s = crate::terminal::TerminalSessions::from_settings();
            s.connect_host()?;
            Ok(s)
        });
        let state = sessions.as_ref().map_err(Clone::clone)?;
        let ui = crate::terminal::orchestrate::HeadlessOrchestrateUiSink;
        let allow_shell_reads = crate::tool_config::agent_defaults().allows_agent_shell_reads();
        crate::terminal::orchestrate::execute_with_shell_reads(state, &ui, call, allow_shell_reads)
    }
    #[cfg(test)]
    {
        let _ = call;
        Err("Waylode is not running, so there is no terminal orchestrator to reach".to_string())
    }
}

/// The prefix this server lists its own tools under.
pub const TOOL_PREFIX: &str = "waylode_";

/// Legacy tool prefix accepted as an alias of [`TOOL_PREFIX`] during the
/// GitPulse -> Waylode transition. By default nothing is listed under it
/// (set `WAYLODE_MCP_EXPOSE_LEGACY=1` to include deprecated aliases in
/// `tools/list`), and any call under it runs through the same schema,
/// read/write classification and gates as the canonical `waylode_*` tool.
pub const TOOL_ALIAS_PREFIX: &str = "gitpulse_";

/// `name` as the catalog lists it: `gitpulse_<x>` reads as `waylode_<x>`.
/// Every other name, including `devmap_*`, is returned unchanged.
pub fn canonical_tool_name(name: &str) -> std::borrow::Cow<'_, str> {
    match name.strip_prefix(TOOL_ALIAS_PREFIX) {
        Some(rest) if !rest.is_empty() => std::borrow::Cow::Owned(format!("{TOOL_PREFIX}{rest}")),
        _ => std::borrow::Cow::Borrowed(name),
    }
}

/// The tools whose `status` argument names a board column. An agent written
/// before `inbox` was merged into `backlog` may still send the old name.
const BOARD_STATUS_TOOLS: [&str; 2] = ["waylode_add_task", "waylode_list_tasks"];

/// `arguments` with a retired board status read as the column it became.
///
/// The advertised enum no longer lists the old name, so the call is
/// canonicalised before the schema looks at it, not loosened to accept it:
/// nothing is advertised under the old name, and the handler never sees it.
fn with_current_board_status<'a>(name: &str, arguments: &'a Value) -> std::borrow::Cow<'a, Value> {
    let canonical = canonical_tool_name(name);
    if BOARD_STATUS_TOOLS.contains(&canonical.as_ref()) {
        if let Some(status) = arguments.get("status").and_then(Value::as_str) {
            let current = ft::current_status(status);
            if current != status {
                let mut canonical = arguments.clone();
                canonical["status"] = json!(current);
                return std::borrow::Cow::Owned(canonical);
            }
        }
    }
    std::borrow::Cow::Borrowed(arguments)
}

pub(crate) fn handle_tool_call(requested: &str, arguments: &Value) -> Result<Value, String> {
    // Read an alias as the listed name before anything keys on it: schema
    // validation is skipped for a name the catalog does not list, so mapping
    // later would let an aliased call past it.
    let canonical = canonical_tool_name(requested);
    let name = canonical.as_ref();
    if let Some(refusal) = crate::tool_config::mcp_tool_refusal(name) {
        return Err(refusal);
    }
    let arguments = &*with_current_board_status(name, arguments);
    // The schema refuses what it can say (bounds, enums, unknown keys); `parse`
    // then reads the accepted call into the tool's struct, and refuses what the
    // schema cannot (a number that is not exactly an integer). Neither step
    // ever substitutes a default for an argument that was sent.
    validate_arguments(name, arguments)?;
    match name {
        "waylode_insights" => {
            let a: RepoArgs = parse(name, arguments)?;
            Ok(with_production_retry(|retry| {
                read_insights(|| resources::insights_document_partial(&a.repo_path), retry)
            }))
        }
        "waylode_sessions" => {
            let a: SessionsArgs = parse(name, arguments)?;
            let report = with_sessions_run_lookup(|lookup| {
                insights::sessions(&a.repo_path, a.limit, lookup)
            })?;
            serde_json::to_value(report).map_err(|e| format!("serialize sessions report: {e}"))
        }
        "waylode_status" => {
            let a: RepoArgs = parse(name, arguments)?;
            resources::status_document(&a.repo_path)
        }
        "waylode_active_changes" => {
            let a: ActiveChangesArgs = parse(name, arguments)?;
            Ok(with_production_retry(|retry| {
                read_insights(
                    || {
                        json!(insights::active_changes(
                            &a.repo_path,
                            a.worktree_path.as_deref(),
                            a.limit
                        ))
                    },
                    retry,
                )
            }))
        }
        "waylode_collision_risk" => {
            let a: CollisionRiskArgs = parse(name, arguments)?;
            Ok(with_production_retry(|retry| {
                read_insights(
                    || match a.path.as_deref() {
                        Some(path) => json!(insights::collision_row_for_path(&a.repo_path, path)),
                        None => json!(insights::collision_risk(&a.repo_path)),
                    },
                    retry,
                )
            }))
        }
        "waylode_merge_conflicts" => {
            let a: RepoArgs = parse(name, arguments)?;
            Ok(with_production_retry(|retry| {
                read_insights(
                    || json!(insights::merge_conflicts::merge_conflicts(&a.repo_path)),
                    retry,
                )
            }))
        }
        "waylode_change_context" => {
            let a: ChangeContextArgs = parse(name, arguments)?;
            let include_blast = a.include_blast.unwrap_or(false);
            Ok(with_production_retry(|retry| {
                read_insights(
                    || {
                        json!(insights::change_context_with_options(
                            &a.repo_path,
                            a.worktree_path.as_deref(),
                            include_blast,
                        ))
                    },
                    retry,
                )
            }))
        }
        "waylode_ledger_events" => ledger_events(parse(name, arguments)?),
        "waylode_turn_checkpoints" => Ok(turn_checkpoints(parse(name, arguments)?)),
        "waylode_task_view" => task_view(parse(name, arguments)?),
        "waylode_add_task" => {
            let a: AddTaskArgs = parse(name, arguments)?;
            let key = match a.task_id {
                Some(key) => key,
                None => format!("gp-{}", ft::slugify(&a.title)),
            };
            let task = intake::ExternalTask {
                key: key.clone(),
                title: a.title,
                description: a.description.unwrap_or_default(),
                status: a.status,
                priority: a.priority,
                severity: a.severity,
                kind: a.kind,
                owner: a.owner,
                due: a.due,
                labels: a.labels.unwrap_or_default(),
                acceptance_criteria: a.acceptance_criteria.unwrap_or_default(),
                planned_files: a.planned_files.unwrap_or_default(),
                repositories: a.repositories.unwrap_or_default(),
                logs: a.logs,
                parent: a.parent_task_id,
            };
            let reviewed = a.reviewed_related.unwrap_or_default();
            let store =
                open_task_profile(true)?.ok_or("the GitPulse task profile could not be created")?;
            let mut result = intake::add_task_guarded(
                &store,
                &a.repo_path,
                task,
                a.overwrite.unwrap_or(false),
                &reviewed,
                a.expected_revision,
            )
            .map_err(workbench_message)?;

            if let Some(subtasks) = a.subtasks {
                let mut created_subtasks = Vec::new();
                let mut created_sibling_ids: Vec<String> = Vec::new();
                let parent_ref = result
                    .get("item_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&key);
                for (idx, sub_title) in subtasks.into_iter().enumerate() {
                    let sub_key = format!("{}-sub-{}", key, idx + 1);
                    let sub_task = intake::ExternalTask {
                        key: sub_key,
                        title: sub_title,
                        description: String::new(),
                        status: Some("ready".to_string()),
                        priority: None,
                        severity: None,
                        kind: Some("subtask".to_string()),
                        owner: None,
                        due: None,
                        labels: Vec::new(),
                        acceptance_criteria: Vec::new(),
                        planned_files: Vec::new(),
                        repositories: Vec::new(),
                        logs: None,
                        parent: Some(parent_ref.to_string()),
                    };
                    let sub_res = intake::add_task(
                        &store,
                        &a.repo_path,
                        sub_task,
                        false,
                        &created_sibling_ids,
                    )
                    .map_err(workbench_message)?;
                    if let Some(sub_id) = sub_res.get("item_id").and_then(|v| v.as_str()) {
                        created_sibling_ids.push(sub_id.to_string());
                    }
                    created_subtasks.push(sub_res);
                }
                if let Value::Object(ref mut map) = result {
                    map.insert("subtasks".to_string(), Value::Array(created_subtasks));
                }
            }
            Ok(result)
        }
        "waylode_import_tasks" => {
            let a: ImportTasksArgs = parse(name, arguments)?;
            let store =
                open_task_profile(true)?.ok_or("the GitPulse task profile could not be created")?;
            intake::import_briefs(
                &store,
                &a.repo_path,
                a.tasks_dir.as_deref(),
                a.replace.unwrap_or(false),
            )
            .map(|report| json!(report))
            .map_err(workbench_message)
        }
        "waylode_list_tasks" => {
            let a: ListTasksArgs = parse(name, arguments)?;
            let Some(store) = open_task_profile_readonly()? else {
                return Ok(json!({
                    "ok": true, "repository": null, "returned": 0, "total": 0, "has_more": false,
                    "next_cursor": null, "tasks": [],
                    "note": "GitPulse has no task board on this machine yet: nothing has been filed. That is not the same as a board whose tasks are all done.",
                }));
            };
            intake::list_tasks(
                &store,
                &a.repo_path,
                a.status.as_deref(),
                a.archived.unwrap_or(false),
                a.limit.unwrap_or(50),
                a.cursor.as_deref(),
            )
            .map_err(workbench_message)
        }
        "waylode_get_task" => {
            let a: GetTaskArgs = parse(name, arguments)?;
            let store = open_task_profile_readonly()?.ok_or(NO_BOARD)?;
            intake::get_task(&store, &a.repo_path, &a.task_id).map_err(workbench_message)
        }
        "waylode_set_task_symbols" => {
            let a: SetTaskSymbolsArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(|e| e.into_message())?;
            let address = crate::ledger::bindings::repository_address(&a.repo_path)
                .map_err(|e| e.to_string())?;
            let result =
                crate::tasks::set_planned_symbols(&address.anchor, &a.task_id, &a.planned_symbols)?;
            if !result.persisted {
                return Err(result.message);
            }
            Ok(json!({
                "ok": true,
                "persisted": result.persisted,
                "store_available": result.store_available,
                "task_found": result.task_found,
                "task_id": result.task_id,
                "planned_symbols": result.planned_symbols,
                "agent_appended_symbols": result.agent_appended_symbols,
            }))
        }
        "waylode_complete_task" => {
            let a: CompleteTaskArgs = parse(name, arguments)?;
            // Reading, not creating: a task to complete has to exist already.
            let store = open_task_profile(false)?.ok_or(NO_BOARD)?;
            let mut moved = intake::complete_task(
                &store,
                &a.repo_path,
                &a.task_id,
                a.status.as_deref().unwrap_or("done"),
                a.expected_revision,
                a.summary.as_deref(),
                a.request_id.as_deref(),
            )
            .map_err(workbench_message)?;
            // The agent that delegated this task hears the outcome on the handoff thread. A
            // failed notice is reported beside the move, never a reason to undo it.
            if let Some(notice) = handoff_tools::notify_delegator(
                &a.repo_path,
                &a.task_id,
                &moved,
                a.summary.as_deref(),
            ) {
                moved["delegator"] = notice;
            }
            Ok(moved)
        }
        "waylode_delete_task" => {
            let a: DeleteTaskArgs = parse(name, arguments)?;
            // Reading, not creating: a task to delete has to exist already.
            let store = open_task_profile(false)?.ok_or(NO_BOARD)?;
            intake::delete_task(
                &store,
                &a.repo_path,
                &a.task_id,
                a.expected_revision,
                &a.reason,
                a.even_if_running.unwrap_or(false),
                a.request_id.as_deref(),
            )
            .map_err(workbench_message)
        }
        "waylode_merge_tasks" => {
            let a: MergeTasksArgs = parse(name, arguments)?;
            let into = intake::MergeTask {
                task: a.into_task_id,
                expected_revision: a.into_expected_revision,
            };
            let sources: Vec<intake::MergeTask> = a
                .sources
                .into_iter()
                .map(|source| intake::MergeTask {
                    task: source.task_id,
                    expected_revision: source.expected_revision,
                })
                .collect();
            // Reading, not creating: tasks to merge have to exist already.
            let store = open_task_profile(false)?.ok_or(NO_BOARD)?;
            intake::merge_tasks(
                &store,
                &a.repo_path,
                &into,
                &sources,
                &a.reason,
                a.even_if_running.unwrap_or(false),
            )
            .map_err(workbench_message)
        }
        "waylode_worktree_create" => {
            let a: WorktreeCreateArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            crate::engine::git_writer::validate_ref_name(&a.branch)
                .map_err(CommandError::into_message)?;
            if let Some(base) = a.base.as_deref() {
                crate::engine::git_writer::validate_ref_name(base)
                    .map_err(CommandError::into_message)?;
            }
            let share_cache = a.share_cache.unwrap_or(true);
            let zero_copy = a.zero_copy.unwrap_or(false);
            let layout = crate::engine::worktree::WorktreeLayout::parse(a.layout.as_deref())
                .map_err(CommandError::into_message)?;
            let target_path =
                crate::engine::worktree::resolve_worktree_path_for_branch_with_layout(
                    &a.repo_path,
                    &a.branch,
                    layout,
                )
                .map_err(CommandError::into_message)?;
            let target_str = target_path
                .to_str()
                .ok_or_else(|| "invalid target path".to_string())?;
            let argv = crate::engine::worktree::add_worktree_argv(
                target_str,
                Some(&a.branch),
                a.base.as_deref(),
                false,
            );
            let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            crate::harness::guard_command(&a.repo_path, &argv_refs)?;
            // The command is judged before anything exists, so a refusal
            // leaves no worktree, branch or cache behind.
            #[cfg(unix)]
            let command_argv: Option<Vec<&str>> = a
                .execute_command
                .as_deref()
                .map(|cmd| vec!["sh", "-c", cmd]);
            #[cfg(windows)]
            let command_argv: Option<Vec<&str>> = a
                .execute_command
                .as_deref()
                .map(|cmd| vec!["cmd", "/C", cmd]);
            if let Some(argv) = command_argv.as_deref() {
                crate::harness::guard_command(&a.repo_path, argv)?;
            }
            if layout == crate::engine::worktree::WorktreeLayout::Lane {
                crate::engine::worktree::ensure_gitpulse_lane_excluded(std::path::Path::new(
                    &a.repo_path,
                ))
                .map_err(CommandError::into_message)?;
            }

            let mut gate = |args: &crate::harness::GateArgv<'_>| -> Result<(), CommandError> {
                crate::harness::guard_argv(&a.repo_path, args)
                    .map(|_| ())
                    .map_err(CommandError::plain)
            };
            let selection = crate::engine::cow_clone::CacheSelection::for_new_worktree();
            let (worktree_path, devmap, sparse_cone, cache_error, low_disk, hook_error) =
                if let Some(ref sparse) = a.sparse_paths.filter(|p| !p.is_empty()) {
                    let created = match layout {
                        crate::engine::worktree::WorktreeLayout::Lane => {
                            crate::engine::worktree::add_sparse_worktree_zero_copy_for_lane(
                                &a.repo_path,
                                target_str,
                                &a.branch,
                                a.base.as_deref(),
                                sparse,
                                share_cache,
                                &mut gate,
                            )
                        }
                        crate::engine::worktree::WorktreeLayout::Sibling => {
                            crate::engine::worktree::add_sparse_worktree_zero_copy(
                                &a.repo_path,
                                target_str,
                                &a.branch,
                                a.base.as_deref(),
                                sparse,
                                share_cache,
                                &mut gate,
                            )
                        }
                    }
                    .map_err(CommandError::into_message)?;
                    (
                        created.path,
                        created.devmap,
                        Some(created.materialized_cone_dirs),
                        created.cache_error,
                        None,
                        None,
                    )
                } else {
                    // Zero-copy takes no hooks; the default path runs the
                    // repository's approved `post_create` ones.
                    let created = crate::engine::worktree::add_worktree_with_devmap(
                        &a.repo_path,
                        target_str,
                        Some(&a.branch),
                        a.base.as_deref(),
                        false,
                        share_cache.then_some(&selection),
                        !zero_copy,
                        if zero_copy {
                            crate::engine::worktree::DevmapMode::ZeroCopy
                        } else {
                            crate::engine::worktree::DevmapMode::Copy
                        },
                    )
                    .map_err(CommandError::into_message)?;
                    (
                        created.path,
                        created.devmap,
                        None,
                        created.cache_error,
                        created.low_disk.map(|l| l.message()),
                        created.hook_error,
                    )
                };

            // From here the worktree exists: nothing below returns an error
            // that would hide it. A command that failed is reported in the
            // result, next to the path and branch it ran in.
            let mut command_output = None;
            let mut command_exit_code = None;
            let mut command_error = None;
            if let Some(argv) = command_argv.as_deref() {
                let cache_env_pairs = crate::terminal::resolve_shared_build_cache_env(
                    std::path::Path::new(&worktree_path),
                );
                let cache_env_refs: Vec<(&str, &str)> = cache_env_pairs
                    .iter()
                    .map(|(k, v)| (*k, v.as_str()))
                    .collect();
                match crate::engine::process::capture_command(
                    argv[0],
                    &argv[1..],
                    Some(std::path::Path::new(&worktree_path)),
                    std::time::Duration::from_secs(60),
                    &cache_env_refs,
                ) {
                    Ok(output) => {
                        let mut combined = output.stdout_text();
                        if !output.success {
                            let stderr = output.stderr_text();
                            if !stderr.is_empty() {
                                if !combined.is_empty() && !combined.ends_with('\n') {
                                    combined.push('\n');
                                }
                                combined.push_str(&stderr);
                            }
                            command_error = Some(format!(
                                "execute_command exited with status {}",
                                output.status_code
                            ));
                        }
                        command_exit_code = Some(output.status_code);
                        command_output = Some(combined);
                    }
                    Err(e) => command_error = Some(e.into_message()),
                }
            }
            if matches!(
                devmap,
                crate::engine::worktree::DevmapOutcome::Provisioned { zero_copy: false }
            ) {
                crate::devmap::live::refresh_seeded_worktree(
                    &worktree_path,
                    crate::devmap::live::SeededRefresh::Background,
                );
            }
            let mut problems = Vec::new();
            if let Some(e) = &cache_error {
                problems.push(format!("build caches: {e}"));
            }
            if let Some(e) = devmap.error() {
                problems.push(format!("devmap: {e}"));
            }
            if let Some(e) = &hook_error {
                problems.push(format!("post_create hook: {e}"));
            }
            if let Some(e) = &command_error {
                problems.push(e.clone());
            }
            let devmap_seeded = matches!(
                devmap,
                crate::engine::worktree::DevmapOutcome::Provisioned { .. }
            );
            let zero_copy_devmap = matches!(
                devmap,
                crate::engine::worktree::DevmapOutcome::Provisioned { zero_copy: true }
            );
            Ok(json!({
                "ok": problems.is_empty(),
                "branch": a.branch,
                "worktree_path": worktree_path,
                // What happened, not what was asked for: true only when the
                // caches were requested, none failed and none were skipped for disk.
                "cache_shared": share_cache && cache_error.is_none() && low_disk.is_none(),
                "cache_error": cache_error.or(low_disk),
                "devmap_seeded": devmap_seeded,
                "devmap_outcome": devmap,
                "zero_copy_devmap": zero_copy_devmap,
                "sparse_cone": sparse_cone,
                "hook_error": hook_error,
                "command_output": command_output,
                "command_exit_code": command_exit_code,
                "command_error": command_error,
                "problems": problems
            }))
        }
        "waylode_worktree_switch" => {
            let a: WorktreeSwitchArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            let worktrees = crate::engine::worktree::list_worktrees(&a.repo_path)
                .map_err(CommandError::into_message)?;
            if let Some(wt) = worktrees
                .iter()
                .find(|w| w.branch.as_deref() == Some(&a.branch))
            {
                let devmap_seeded = devmap_query::paths::store_path(std::path::Path::new(&wt.path))
                    .is_file()
                    || devmap_query::paths::stack_lease_path(std::path::Path::new(&wt.path))
                        .is_file();
                return Ok(json!({
                    "ok": true,
                    "branch": a.branch,
                    "worktree_path": wt.path,
                    "created": false,
                    "devmap_seeded": devmap_seeded
                }));
            }
            if a.create_if_missing.unwrap_or(false) {
                crate::engine::git_writer::validate_ref_name(&a.branch)
                    .map_err(CommandError::into_message)?;
                if let Some(base) = a.base.as_deref() {
                    crate::engine::git_writer::validate_ref_name(base)
                        .map_err(CommandError::into_message)?;
                }
                let target_path =
                    crate::engine::worktree::resolve_worktree_path_for_branch_with_layout(
                        &a.repo_path,
                        &a.branch,
                        crate::engine::worktree::WorktreeLayout::Lane,
                    )
                    .map_err(CommandError::into_message)?;
                let target_str = target_path
                    .to_str()
                    .ok_or_else(|| "invalid target path".to_string())?;
                let argv = crate::engine::worktree::add_worktree_argv(
                    target_str,
                    Some(&a.branch),
                    a.base.as_deref(),
                    false,
                );
                let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                crate::harness::guard_command(&a.repo_path, &argv_refs)?;
                crate::engine::worktree::ensure_gitpulse_lane_excluded(std::path::Path::new(
                    &a.repo_path,
                ))
                .map_err(CommandError::into_message)?;
                let selection = crate::engine::cow_clone::CacheSelection::for_new_worktree();
                let created = crate::engine::worktree::add_worktree_with_devmap(
                    &a.repo_path,
                    target_str,
                    Some(&a.branch),
                    a.base.as_deref(),
                    false,
                    Some(&selection),
                    true,
                    crate::engine::worktree::DevmapMode::Copy,
                )
                .map_err(CommandError::into_message)?;
                let devmap_seeded = matches!(
                    created.devmap,
                    crate::engine::worktree::DevmapOutcome::Provisioned { .. }
                );
                if devmap_seeded {
                    crate::devmap::live::refresh_seeded_worktree(
                        &created.path,
                        crate::devmap::live::SeededRefresh::Background,
                    );
                }
                let mut problems = Vec::new();
                if let Some(e) = &created.cache_error {
                    problems.push(format!("build caches: {e}"));
                }
                if let Some(e) = created.devmap.error() {
                    problems.push(format!("devmap: {e}"));
                }
                if let Some(e) = &created.hook_error {
                    problems.push(format!("post_create hook: {e}"));
                }
                return Ok(json!({
                    "ok": problems.is_empty(),
                    "branch": a.branch,
                    "worktree_path": created.path,
                    "created": true,
                    "devmap_seeded": devmap_seeded,
                    "devmap_outcome": created.devmap,
                    "cache_error": created.cache_error,
                    "hook_error": created.hook_error,
                    "problem": (!problems.is_empty()).then(|| problems.join("; "))
                }));
            }
            Err(format!("worktree for branch {:?} does not exist", a.branch))
        }
        "waylode_worktree_isolate" => {
            let a: WorktreeIsolateArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            let family =
                crate::engine::worktree::resolve_worktree_family(&a.repo_path, &a.worktree_path)
                    .map_err(CommandError::into_message)?;
            crate::harness::guard_command(&a.repo_path, &["git", "worktree", "list"])?;
            let zero_copy = a.zero_copy.unwrap_or(false);
            let include_virtualenvs = a
                .cache_directories
                .as_ref()
                .is_some_and(|dirs| dirs.iter().any(|d| d == ".venv" || d == "venv"));
            let selection = crate::engine::cow_clone::CacheSelection {
                include_virtualenvs,
                ..crate::engine::cow_clone::CacheSelection::for_new_worktree()
            };
            let anchor = &family.anchor;
            let target = &family.worktree;
            let (cache_res, devmap_res) = std::thread::scope(|scope| {
                let cache_handle = scope.spawn(|| {
                    crate::engine::cow_clone::clone_ignored_caches(anchor, target, &selection)
                });
                let devmap_handle = scope.spawn(|| {
                    if zero_copy {
                        crate::codeintel::provision_worktree_devmap_zero_copy(anchor, target)
                    } else {
                        crate::codeintel::provision_worktree_devmap(anchor, target)
                    }
                });
                let c = cache_handle
                    .join()
                    .unwrap_or_else(|_| Err(CommandError::plain("cache clone worker panicked")));
                let d = devmap_handle.join().unwrap_or_else(|_| {
                    Err(CommandError::plain("devmap provision worker panicked"))
                });
                (c, d)
            });
            // A cache copy that failed is reported, not raised: the devmap and
            // overlay work below already happened and must not be hidden by an Err.
            let (caches_cloned, cache_error): (Vec<String>, Option<String>) = match cache_res {
                Ok(report) => (
                    report
                        .copied
                        .iter()
                        .filter_map(|r| {
                            std::path::Path::new(&r.destination)
                                .file_name()?
                                .to_str()
                                .map(str::to_owned)
                        })
                        .collect(),
                    report.error(),
                ),
                Err(e) => (Vec::new(), Some(e.into_message())),
            };
            let (devmap_seeded, devmap_mode, devmap_failed) = match devmap_res {
                Ok(p) => {
                    let mode = if !p.seeded {
                        p.reason.unwrap_or_else(|| "not_seeded".to_string())
                    } else if p.zero_copy_base_ref {
                        "zero_copy_base_ref".to_string()
                    } else if p.used_online_backup {
                        "online_backup".to_string()
                    } else if p.is_cow {
                        "cow_clone".to_string()
                    } else {
                        "byte_copy".to_string()
                    };
                    (p.seeded, mode, false)
                }
                Err(e) => (false, format!("failed: {}", e.message()), true),
            };
            if devmap_seeded && !zero_copy {
                crate::devmap::live::refresh_seeded_worktree(
                    &target.to_string_lossy(),
                    crate::devmap::live::SeededRefresh::Background,
                );
            }
            // A sync that failed is `null` with its error, never 0: zero means
            // the overlay was read and nothing was dirty.
            let (overlay_dirty, overlay_error) = overlay_dirty_files(target.to_str());
            Ok(json!({
                "ok": cache_error.is_none() && !devmap_failed && overlay_error.is_none(),
                "worktree_path": a.worktree_path,
                "caches_cloned": caches_cloned,
                "cache_error": cache_error,
                "devmap_seeded": devmap_seeded,
                "devmap_mode": devmap_mode,
                "overlay_dirty_files": overlay_dirty,
                "overlay_error": overlay_error
            }))
        }
        "waylode_worktree_prune" => {
            let a: WorktreePruneArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            let dry_run = a.dry_run.unwrap_or(false);
            let force = a.force.unwrap_or(false);
            // Opt-in: signalling processes by where they stand can take out
            // another agent's cargo or dev server.
            let reap = a.reap_processes.unwrap_or(false);
            let family =
                crate::engine::worktree::resolve_worktree_family(&a.repo_path, &a.repo_path)
                    .map_err(CommandError::into_message)?;
            let anchor = family.anchor;
            let default_base = crate::engine::git_reader::compute_default_base(&anchor)
                .checked()
                .ok()
                .and_then(|d| d.base.map(|(n, _)| n))
                .unwrap_or_else(|| "main".to_string());
            let worktrees = crate::engine::worktree::list_worktrees(&a.repo_path)
                .map_err(CommandError::into_message)?;
            let locked = crate::engine::deadbranch::locked_in_refs(&anchor, &[])
                .map_err(CommandError::into_message);
            let mut pruned = Vec::new();
            let mut all_reaped = Vec::new();
            let mut outcomes = Vec::new();
            let mut all_clean = true;

            // One worktree failing never aborts the others, and every one
            // reports what happened to it.
            for wt in worktrees {
                if wt.is_main {
                    continue;
                }
                if let Some(ref target_br) = a.branch {
                    if wt.branch.as_deref() != Some(target_br.as_str()) {
                        continue;
                    }
                }
                let outcome = prune_one(
                    &a.repo_path,
                    PruneContext {
                        anchor: &anchor,
                        default_base: &default_base,
                        locked: locked.as_ref().map_err(String::as_str),
                    },
                    &wt,
                    force,
                    dry_run,
                    reap,
                );
                if matches!(
                    outcome.status,
                    "removed" | "removed_branch_kept" | "would_remove"
                ) {
                    pruned.push(wt.path.clone());
                }
                if matches!(outcome.status, "failed" | "removed_branch_kept") {
                    all_clean = false;
                }
                all_reaped.extend(outcome.reaped.iter().copied());
                outcomes.push(json!({
                    "worktree_path": wt.path,
                    "branch": wt.branch,
                    "status": outcome.status,
                    "reason": outcome.reason,
                    "branch_deleted": outcome.branch_deleted,
                    "reaped_pids": outcome.reaped,
                    "spared_pids": outcome.spared,
                    "cleanup_error": outcome.cleanup_error
                }));
            }
            Ok(json!({
                "ok": all_clean,
                "pruned_worktrees": pruned,
                "reaped_pids": all_reaped,
                "dry_run": dry_run,
                "outcomes": outcomes
            }))
        }
        "waylode_worktree_merge" => {
            let a: WorktreeMergeArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            let res = crate::engine::worktree::merge_worktree_pipeline(
                &a.repo_path,
                &a.source_branch,
                a.target_branch.as_deref(),
                a.squash.unwrap_or(true),
                a.commit_message.as_deref(),
                a.remove_worktree.unwrap_or(false),
            )
            .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": res.ok,
                "source_branch": res.source_branch,
                "target_branch": res.target_branch,
                "squashed_commit": res.squashed_commit,
                "merged_sha": res.merged_sha,
                "worktree_removed": res.worktree_removed,
                "worktree_kept_reason": res.worktree_kept_reason,
                "error": res.error
            }))
        }
        "waylode_worktree_claim" => {
            let a: WorktreeClaimArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            if let Some(ref wt_path) = a.worktree_path {
                crate::engine::worktree::resolve_worktree_family(&a.repo_path, wt_path)
                    .map_err(CommandError::into_message)?;
            }
            crate::harness::guard_command(&a.repo_path, &["git", "worktree", "list"])?;
            let session = a2a::require_claims_owner(&a.repo_path, &a.agent_id)?;
            let (claim, claim_conflicts) =
                crate::engine::agent_bus::register_or_update_lane_with_owner(
                    &a.repo_path,
                    &a.agent_id,
                    &a.branch,
                    a.worktree_path.as_deref(),
                    a.sparse_cone.as_deref().unwrap_or(&[]),
                    a.claimed_files.as_deref().unwrap_or(&[]),
                    a.claimed_symbols.as_deref().unwrap_or(&[]),
                    None,
                    None,
                    session.as_deref(),
                )
                .map_err(CommandError::into_message)?;
            #[cfg(feature = "research-watchdog")]
            maybe_trigger_claim_collision_push(&a.repo_path);
            Ok(json!({
                "ok": true,
                "claim": claim,
                "claim_conflicts": claim_conflicts
            }))
        }
        "waylode_worktree_release" => {
            let a: WorktreeReleaseArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            crate::harness::guard_command(&a.repo_path, &["git", "worktree", "list"])?;
            a2a::require_claims_owner(&a.repo_path, &a.agent_id)?;
            let released = crate::engine::agent_bus::release_lane(&a.repo_path, &a.agent_id)
                .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "agent_id": a.agent_id,
                "released": released
            }))
        }
        "waylode_worktree_send_message" => {
            let a: WorktreeSendMessageArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            crate::harness::guard_command(&a.repo_path, &["git", "worktree", "list"])?;
            a2a::require_caller_is(&a.repo_path, &a.from_agent)?;
            let kind = a.kind.as_deref().unwrap_or("note");
            let message = crate::engine::agent_bus::post_thread_message(
                &a.repo_path,
                crate::engine::agent_bus::MessageOrigin::Agent,
                &a.from_agent,
                a.to_agent.as_deref(),
                a.thread_key.as_deref(),
                kind,
                &a.body,
                a.branch.as_deref(),
            )
            .map_err(CommandError::into_message)?;
            a2a::deliver_bus_message_to_peer_if_live(&a.repo_path, &message);
            Ok(json!({
                "ok": true,
                "message": message
            }))
        }
        "waylode_browser_open" => {
            let a: BrowserOpenArgs = parse(name, arguments)?;
            // Trust first, as every repository-scoped tool does: an untrusted
            // repository is refused as untrusted on every platform, never
            // answered with what this platform lacks.
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            if !crate::browser::SUPPORTED {
                return Err(crate::browser::UNSUPPORTED.to_string());
            }
            let root = crate::engine::git_cli::find_git_root(std::path::Path::new(&a.repo_path))
                .ok_or_else(|| format!("{} is not inside a git repository", a.repo_path))?;
            let repo = root.to_string_lossy().into_owned();
            let url = crate::browser::policy::check_loopback(a.url.trim())?.to_string();
            let profile = crate::browser::profile_dir()
                .ok_or("GitPulse's profile directory is unknown (no HOME)")?;
            crate::browser::ask_app_to_browse(&profile, &repo, &url)?;
            Ok(json!({
                "ok": true,
                "requested": true,
                "repo_path": repo,
                "url": url
            }))
        }
        "waylode_terminal_spawn" => {
            let a: TerminalSpawnArgs = parse(name, arguments)?;
            let labels = match a.labels {
                Some(entries) => {
                    let mut map = std::collections::BTreeMap::new();
                    for entry in entries {
                        let (k, v) = entry.split_once('=').ok_or_else(|| {
                            format!("labels item {entry:?} must be formatted as 'key=value'")
                        })?;
                        map.insert(k.trim().to_owned(), v.trim().to_owned());
                    }
                    Some(map)
                }
                None => None,
            };
            let (repo_path, caller_session_id, caller_token, external_caller_id) =
                resolve_orchestrate_context(&a.repo_path, a.caller_session_id, a.caller_token)?;
            let trusted =
                crate::repository_trust::TrustedRepoRoot::require(std::path::Path::new(&repo_path))
                    .map_err(CommandError::into_message)?;
            let mut extra_text = Vec::new();
            if let Some(ref p) = a.prompt {
                extra_text.push(p.clone());
            }
            if let Some(ref t) = a.title {
                extra_text.push(t.clone());
            }
            if let Some(ref c) = a.command {
                extra_text.push(c.clone());
            }
            let isolate_worktree =
                a.isolate_worktree.unwrap_or(false) || a.worktree_branch.is_some();
            let coordinator = crate::preflight_policy::LaunchCoordinator::for_repo(&repo_path);
            let gate_req = crate::preflight_policy::LaunchGateRequest {
                preflight: crate::engine::agent_bus::LaunchPreflightRequest {
                    repo_path: repo_path.clone(),
                    checkout_path: a.cwd.clone().or_else(|| Some(repo_path.clone())),
                    target_branch: a.worktree_branch.clone(),
                    candidate_files: a.claimed_files.clone().unwrap_or_default(),
                    candidate_symbols: a.claimed_symbols.clone().unwrap_or_default(),
                    candidate_file_symbols: std::collections::BTreeMap::new(),
                    scope_source: crate::preflight_policy::PreflightScopeSource::default(),
                    exclude_agent_id: None,
                    exclude_session_id: caller_session_id.clone(),
                    exclude_run_id: None,
                    isolate_worktree,
                },
                task_id: None,
                task_title: a.title.clone(),
                task_description: a.prompt.clone(),
                extra_text,
                override_conflicts: a.force.unwrap_or(false),
                override_reason: None,
                caller: "mcp.waylode_terminal_spawn".to_string(),
                target_label: a
                    .worktree_branch
                    .clone()
                    .or_else(|| a.title.clone())
                    .unwrap_or_else(|| repo_path.clone()),
            };
            if let Err(refusal) = coordinator.enforce_launch_gate(&trusted, gate_req) {
                return Ok(json!({
                    "ok": false,
                    "refused": true,
                    "code": refusal.code,
                    "reason": refusal.reason,
                    "repo_path": repo_path,
                    "policy": refusal.policy,
                    "inferred_scope": refusal.inferred_scope,
                    "preflight": refusal.verdict,
                }));
            }
            let has_agent = a.model.is_some()
                || a.mode.is_some()
                || a.settings.is_some()
                || a.resume_conversation_id.is_some()
                || a.resume_row_id.is_some();
            ask_app_to_orchestrate(crate::terminal::orchestrate::OrchestrateCall::Spawn {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                launcher: a.launcher,
                cwd: a.cwd,
                command: a.command,
                prompt: a.prompt,
                title: a.title,
                split: a.split,
                rows: a.rows.map(|r| r as u16),
                cols: a.cols.map(|c| c as u16),
                agent: has_agent.then_some(crate::terminal::orchestrate::AgentLaunchOptions {
                    model: a.model,
                    mode: a.mode,
                    settings: a.settings,
                    resume_conversation_id: a.resume_conversation_id,
                    resume_row_id: a.resume_row_id,
                }),
                name: a.name,
                labels,
                outlive_parent: a.outlive_parent,
                isolate_worktree: a.isolate_worktree,
                worktree_branch: a.worktree_branch,
                pool_id: a.pool_id,
                claimed_files: a.claimed_files,
                claimed_symbols: a.claimed_symbols,
                // Preflight was already evaluated above (or explicitly forced).
                force: Some(true),
            })
        }
        "waylode_terminal_exec" => {
            let a: TerminalExecArgs = parse(name, arguments)?;
            let (repo_path, caller_session_id, caller_token, external_caller_id) =
                resolve_orchestrate_context(&a.repo_path, a.caller_session_id, a.caller_token)?;
            ask_app_to_orchestrate(crate::terminal::orchestrate::OrchestrateCall::Exec {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                child_session_id: a.child_session_id,
                cwd: a.cwd,
                command: a.command,
                timeout_ms: a.timeout_ms,
                pattern: a.pattern,
                keep_open: a.keep_open,
                split: a.split,
                title: a.title,
                max_lines: a.max_lines,
            })
        }
        "waylode_terminal_open_file" => {
            let a: TerminalOpenFileArgs = parse(name, arguments)?;
            let (repo_path, caller_session_id, caller_token, external_caller_id) =
                resolve_orchestrate_context(&a.repo_path, a.caller_session_id, a.caller_token)?;
            ask_app_to_orchestrate(crate::terminal::orchestrate::OrchestrateCall::OpenFile {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                path: a.path,
                line: a.line,
                column: a.column,
            })
        }
        "waylode_terminal_list" => {
            let a: TerminalListArgs = parse(name, arguments)?;
            let (repo_path, caller_session_id, caller_token, external_caller_id) =
                resolve_orchestrate_context_read(
                    &a.repo_path,
                    a.caller_session_id,
                    a.caller_token,
                )?;
            ask_app_to_orchestrate(crate::terminal::orchestrate::OrchestrateCall::List {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                include_repo_shells: a.include_repo_shells,
                label: a.label,
            })
        }
        "waylode_terminal_wait" => {
            let a: TerminalWaitArgs = parse(name, arguments)?;
            let (repo_path, caller_session_id, caller_token, external_caller_id) =
                resolve_orchestrate_context_read(
                    &a.repo_path,
                    a.caller_session_id,
                    a.caller_token,
                )?;
            ask_app_to_orchestrate(crate::terminal::orchestrate::OrchestrateCall::Wait {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                child_session_id: a.child_session_id,
                child_session_ids: a.child_session_ids,
                mode: a.mode,
                wait_for_ready: a.wait_for_ready,
                quiesce_ms: a.quiesce_ms,
                timeout_ms: a.timeout_ms,
                pattern: a.pattern,
                wait_for_idle: a.wait_for_idle,
                since_seq: a.since_seq,
            })
        }
        "waylode_terminal_read" => {
            let a: TerminalReadArgs = parse(name, arguments)?;
            let (repo_path, caller_session_id, caller_token, external_caller_id) =
                resolve_orchestrate_context_read(
                    &a.repo_path,
                    a.caller_session_id,
                    a.caller_token,
                )?;
            ask_app_to_orchestrate(crate::terminal::orchestrate::OrchestrateCall::Read {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                child_session_id: a.child_session_id,
                max_lines: a.max_lines,
                offset_lines: a.offset_lines,
                grep: a.grep,
                last_command_only: a.last_command_only,
            })
        }
        "waylode_terminal_send" => {
            let a: TerminalSendArgs = parse(name, arguments)?;
            let (repo_path, caller_session_id, caller_token, external_caller_id) =
                resolve_orchestrate_context(&a.repo_path, a.caller_session_id, a.caller_token)?;
            ask_app_to_orchestrate(crate::terminal::orchestrate::OrchestrateCall::Send {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                child_session_id: a.child_session_id,
                input: a.input.unwrap_or_default(),
                append_newline: a.append_newline,
                submit: a.submit,
                key: a.key,
                if_idle: a.if_idle,
                allow_raw_multiline: a.allow_raw_multiline,
            })
        }
        "waylode_terminal_adopt_pool" => {
            let a: TerminalAdoptPoolArgs = parse(name, arguments)?;
            let (repo_path, caller_session_id, caller_token, external_caller_id) =
                resolve_orchestrate_context(&a.repo_path, a.caller_session_id, a.caller_token)?;
            ask_app_to_orchestrate(crate::terminal::orchestrate::OrchestrateCall::AdoptPool {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                pool_id: a.pool_id,
                pool_token: a.pool_token,
            })
        }
        "waylode_terminal_close" => {
            let a: TerminalCloseArgs = parse(name, arguments)?;
            let (repo_path, caller_session_id, caller_token, external_caller_id) =
                resolve_orchestrate_context(&a.repo_path, a.caller_session_id, a.caller_token)?;
            if a.allow_repo_session.unwrap_or(false) {
                let op = if a.force_busy.unwrap_or(false) {
                    a2a::refuse_forced_close(&repo_path, Some(a.child_session_id.trim()))?;
                    "teardown:terminal:force"
                } else {
                    "teardown:terminal"
                };
                return match a2a::reach_desktop_teardown(
                    &repo_path,
                    op,
                    Some(&a.child_session_id),
                    caller_session_id.as_deref(),
                ) {
                    Some(Ok(reply)) => Ok(reply),
                    Some(Err(err)) => Err(err),
                    None => Err(
                        "Waylode is not running, so there is no terminal orchestrator to reach"
                            .to_string(),
                    ),
                };
            }
            ask_app_to_orchestrate(crate::terminal::orchestrate::OrchestrateCall::Close {
                repo_path,
                caller_session_id,
                caller_token,
                external_caller_id,
                child_session_id: a.child_session_id,
            })
        }
        "waylode_worktree_inbox" => {
            let a: WorktreeInboxArgs = parse(name, arguments)?;
            let since_seq = a.since_seq.unwrap_or(0);
            let mut page = crate::engine::agent_bus::read_thread_messages(
                &a.repo_path,
                a.thread_key.as_deref(),
                a.agent_id.as_deref(),
                since_seq,
            )
            .map_err(CommandError::into_message)?;
            let cap = a.limit.map(|l| l as usize).unwrap_or(100);
            let has_more = page.messages.len() > cap;
            if has_more {
                page.messages.truncate(cap);
            }
            let next_since_seq = if has_more {
                page.messages.last().map(|m| m.seq).unwrap_or(since_seq)
            } else {
                page.latest_seq.max(since_seq)
            };
            Ok(json!({
                "ok": true,
                "repo_path": a.repo_path,
                "messages": page.messages,
                "latest_seq": page.latest_seq,
                "next_since_seq": next_since_seq,
                "dropped_before_seq": page.dropped_before_seq,
                "has_more": has_more
            }))
        }
        "waylode_inbox_post" => {
            let a: InboxPostArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            crate::harness::guard_command(&a.repo_path, &["git", "worktree", "list"])?;
            a2a::require_caller_is(&a.repo_path, &a.from_agent)?;
            let kind = a.kind.as_deref().unwrap_or("ask");
            let effective_body =
                if let Some(title) = a.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                    if let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&a.body) {
                        if let Some(obj) = val.as_object_mut() {
                            if !obj.contains_key("title") {
                                obj.insert("title".to_string(), json!(title));
                            }
                            serde_json::to_string(&val).unwrap_or_else(|_| a.body.clone())
                        } else {
                            a.body.clone()
                        }
                    } else {
                        json!({
                            "title": title,
                            "text": a.body
                        })
                        .to_string()
                    }
                } else {
                    a.body.clone()
                };
            let message = crate::engine::agent_bus::post_thread_message(
                &a.repo_path,
                crate::engine::agent_bus::MessageOrigin::Agent,
                &a.from_agent,
                a.to_agent.as_deref(),
                Some(&a.thread_key),
                kind,
                &effective_body,
                a.branch.as_deref(),
            )
            .map_err(CommandError::into_message)?;
            a2a::deliver_bus_message_to_peer_if_live(&a.repo_path, &message);
            Ok(json!({
                "ok": true,
                "thread_key": a.thread_key,
                "message": message
            }))
        }
        "waylode_inbox_read" => {
            let a: InboxReadArgs = parse(name, arguments)?;
            let mut threads = crate::engine::agent_bus::list_inbox_threads_filtered(
                &a.repo_path,
                crate::engine::agent_bus::InboxThreadFilter {
                    agent_id: a.agent_id.clone(),
                    status: a.status.clone(),
                    kind: a.kind.clone(),
                    peer: a.peer.clone(),
                    limit: None,
                },
            )
            .map_err(CommandError::into_message)?;
            if let Some(ref tk) = a.thread_key {
                threads.retain(|t| &t.thread_key == tk);
            }
            if a.unread_only.unwrap_or(false) {
                let reader_filter = a.peer.as_deref().or(a.agent_id.as_deref());
                threads.retain(|t| {
                    t.messages.iter().any(|m| match reader_filter {
                        Some(reader) => !m.read_by.iter().any(|r| r == reader),
                        None => m.read_by.is_empty(),
                    })
                });
            }
            let lanes = crate::engine::agent_bus::list_lanes(&a.repo_path)
                .map_err(CommandError::into_message)?;
            let total = threads.len();
            let cap = a.limit.map(|l| l as usize).unwrap_or(100);
            if threads.len() > cap {
                threads.truncate(cap);
            }
            if a.include_messages == Some(false) {
                for t in &mut threads {
                    t.messages.clear();
                }
            }
            Ok(json!({
                "ok": true,
                "repo_path": a.repo_path,
                "threads": threads,
                "lanes": lanes,
                "total": total
            }))
        }
        "waylode_inbox_withdraw" => {
            let a: InboxWithdrawArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            crate::harness::guard_command(&a.repo_path, &["git", "worktree", "list"])?;
            a2a::require_caller_is(&a.repo_path, &a.from_agent)?;
            let message = crate::engine::agent_bus::withdraw_ask(
                &a.repo_path,
                crate::engine::agent_bus::MessageOrigin::Agent,
                &a.from_agent,
                &a.thread_key,
                &a.reason,
            )
            .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "thread_key": a.thread_key,
                "message": message
            }))
        }
        "waylode_inbox_answer" => {
            let a: InboxAnswerArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            crate::harness::guard_command(&a.repo_path, &["git", "worktree", "list"])?;
            a2a::require_caller_is(&a.repo_path, &a.from_agent)?;
            let message = crate::engine::agent_bus::answer_ask(
                &a.repo_path,
                crate::engine::agent_bus::MessageOrigin::Agent,
                &a.from_agent,
                &a.thread_key,
                &a.body,
            )
            .map_err(CommandError::into_message)?;
            if message.to_agent.is_some() {
                a2a::deliver_bus_message_to_peer_if_live(&a.repo_path, &message);
            } else {
                a2a::notify_in_process_waiters();
                if let Ok(threads) = crate::engine::agent_bus::list_inbox_threads(
                    &a.repo_path,
                    None,
                    Some(&a.thread_key),
                ) {
                    if let Some(asker) = threads.into_iter().find_map(|t| {
                        t.messages
                            .into_iter()
                            .find(|m| m.kind == "ask" && m.from_agent != a.from_agent)
                            .map(|m| m.from_agent)
                    }) {
                        a2a::deliver_bus_message_to_selector_if_live(
                            &a.repo_path,
                            &asker,
                            &message,
                        );
                    }
                }
            }
            Ok(json!({
                "ok": true,
                "thread_key": a.thread_key,
                "message": message
            }))
        }
        "waylode_kickoff_agent" => {
            let mut a: KickoffAgentArgs = parse(name, arguments)?;
            let trusted = crate::repository_trust::TrustedRepoRoot::require(std::path::Path::new(
                &a.repo_path,
            ))
            .map_err(CommandError::into_message)?;
            crate::harness::guard_command(&a.repo_path, &["git", "worktree", "list"])?;
            a2a::require_caller_is(&a.repo_path, &a.from_agent)?;
            // Refuse before the lane claim, worktree creation, and task update below:
            // a kickoff that is refused at the post must not leave them behind.
            crate::engine::agent_bus::require_agent_sender(&a.from_agent)
                .map_err(CommandError::into_message)?;
            let provider = a.provider.as_deref().unwrap_or("claude");
            let branch = a
                .branch
                .clone()
                .unwrap_or_else(|| format!("feat/{}", ft::slugify(&a.task_id)));
            let mut slug = ft::slugify(&a.task_id);
            if slug.len() > 64 {
                slug.truncate(64);
            }
            let thread_key = format!("handoff-{slug}");
            let names_none = |list: &Option<Vec<String>>| list.as_ref().is_none_or(Vec::is_empty);
            if names_none(&a.claimed_files) && names_none(&a.claimed_symbols) {
                let (files, symbols) = a2a::claims_held_by(&a.repo_path, &a.to_agent)?;
                a.claimed_files = Some(files);
                a.claimed_symbols = Some(symbols);
            }
            let repeated = a2a::is_repeated_kickoff(
                &a.repo_path,
                &thread_key,
                &a.from_agent,
                &a.to_agent,
                &branch,
                (
                    a.claimed_files.as_deref().unwrap_or(&[]),
                    a.claimed_symbols.as_deref().unwrap_or(&[]),
                ),
            )?;
            if !repeated {
                a2a::refuse_replacing_claims(&a.repo_path, &a.to_agent)?;
            }
            // No session of the target runs with the claims it holds, so they are for this
            // launch, unless another kickoff already launched it with them.
            let own_claims = (repeated || !a2a::claims_are_launched(&a.repo_path, &a.to_agent)?)
                .then(|| a.to_agent.clone());
            let instructions = a
                .instructions
                .as_deref()
                .unwrap_or("Execute delegated task inside claimed files and report status.");
            // The envelope and its size are checked before the lane claim, worktree creation and
            // task update below, for the same reason as the sender: a refused kickoff leaves
            // nothing behind.
            handoff_tools::kickoff_body(&handoff_tools::KickoffParts {
                repo_path: &a.repo_path,
                from_agent: &a.from_agent,
                to_agent: &a.to_agent,
                task_id: &a.task_id,
                provider,
                branch: &branch,
                worktree_path: None,
                instructions,
                claimed_files: a.claimed_files.as_deref().unwrap_or(&[]),
                claimed_symbols: a.claimed_symbols.as_deref().unwrap_or(&[]),
                handoff_id: &slug,
            })?;

            // Run the unified fail-closed launch coordinator (deterministic scope
            // inference + 3-layer preflight radar) BEFORE creating any worktree,
            // updating task state to `in_progress`, or registering lane claims.
            let coordinator = crate::preflight_policy::LaunchCoordinator::for_repo(&a.repo_path);
            let gate_req = crate::preflight_policy::LaunchGateRequest {
                preflight: crate::engine::agent_bus::LaunchPreflightRequest {
                    repo_path: a.repo_path.clone(),
                    checkout_path: Some(a.repo_path.clone()),
                    target_branch: Some(branch.clone()),
                    candidate_files: a.claimed_files.clone().unwrap_or_default(),
                    candidate_symbols: a.claimed_symbols.clone().unwrap_or_default(),
                    candidate_file_symbols: std::collections::BTreeMap::new(),
                    scope_source: crate::preflight_policy::PreflightScopeSource::default(),
                    exclude_agent_id: own_claims.clone(),
                    exclude_session_id: None,
                    // A transferred claim is also recorded under the target's name as a
                    // run, `run:<to_agent>`.
                    exclude_run_id: own_claims,
                    isolate_worktree: a.isolate_worktree.unwrap_or(true),
                },
                task_id: Some(a.task_id.clone()),
                task_title: None,
                task_description: a.instructions.clone(),
                extra_text: vec![instructions.to_string()],
                override_conflicts: a.force.unwrap_or(false),
                override_reason: None,
                caller: "mcp.waylode_kickoff_agent".to_string(),
                target_label: format!("{}:{}", a.task_id, branch),
            };
            if let Err(refusal) = coordinator.enforce_launch_gate(&trusted, gate_req) {
                return Ok(json!({
                    "ok": false,
                    "refused": true,
                    "code": refusal.code,
                    "reason": refusal.reason,
                    "task_id": a.task_id,
                    "to_agent": a.to_agent,
                    "branch": branch,
                    "worktree_created": false,
                    "task_updated": false,
                    "policy": refusal.policy,
                    "inferred_scope": refusal.inferred_scope,
                    "preflight": refusal.verdict,
                }));
            }

            // Provision or reuse an isolated worktree for `branch` when
            // `isolate_worktree` is enabled (default true) so delegated lanes
            // do not collide in the main checkout.
            let mut worktree_path: Option<String> =
                crate::engine::worktree::list_worktrees_lite(&a.repo_path)
                    .ok()
                    .and_then(|wts| {
                        wts.into_iter()
                            .find(|w| w.branch.as_deref() == Some(branch.as_str()))
                            .map(|w| w.path)
                    });
            if worktree_path.is_none() && a.isolate_worktree.unwrap_or(true) {
                crate::engine::git_writer::validate_ref_name(&branch)
                    .map_err(CommandError::into_message)?;
                let repo_dir = std::path::Path::new(&a.repo_path);
                let has_head =
                    crate::engine::git_cli::git_text(repo_dir, &["rev-parse", "--verify", "HEAD"])
                        .is_ok();
                if has_head {
                    let target_path =
                        crate::engine::worktree::resolve_worktree_path_for_branch_with_layout(
                            &a.repo_path,
                            &branch,
                            crate::engine::worktree::WorktreeLayout::Lane,
                        )
                        .map_err(CommandError::into_message)?;
                    let target_str = target_path
                        .to_str()
                        .ok_or_else(|| "invalid lane worktree path".to_string())?;
                    let branch_ref = format!("refs/heads/{branch}");
                    let branch_exists = crate::engine::git_cli::git_text(
                        repo_dir,
                        &["show-ref", "--verify", "--quiet", &branch_ref],
                    )
                    .is_ok();
                    let (new_br, start_pt) = if branch_exists {
                        (None, Some(branch.as_str()))
                    } else {
                        (Some(branch.as_str()), None)
                    };
                    let argv = crate::engine::worktree::add_worktree_argv(
                        target_str, new_br, start_pt, false,
                    );
                    let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                    crate::harness::guard_command(&a.repo_path, &argv_refs)?;
                    crate::engine::worktree::ensure_gitpulse_lane_excluded(repo_dir)
                        .map_err(CommandError::into_message)?;
                    let created_path = crate::engine::worktree::add_worktree(
                        &a.repo_path,
                        target_str,
                        new_br,
                        start_pt,
                        false,
                    )
                    .map_err(CommandError::into_message)?;
                    worktree_path = Some(created_path);
                }
            }

            let mut task_updated = false;
            if let Ok(Some(store)) = open_task_profile(false) {
                let summary = format!(
                    "Kicked off to {} ({}) on branch {} by {}{}",
                    a.to_agent,
                    provider,
                    branch,
                    a.from_agent,
                    worktree_path
                        .as_deref()
                        .map(|p| format!(" in {p}"))
                        .unwrap_or_default()
                );
                if intake::complete_task(
                    &store,
                    &a.repo_path,
                    &a.task_id,
                    "in_progress",
                    None,
                    Some(&summary),
                    None,
                )
                .is_ok()
                {
                    task_updated = true;
                }
            }

            let (claim, claim_conflicts) =
                crate::engine::agent_bus::register_or_update_lane_with_conflicts(
                    &a.repo_path,
                    &a.to_agent,
                    &branch,
                    worktree_path.as_deref(),
                    &[],
                    a.claimed_files.as_deref().unwrap_or(&[]),
                    a.claimed_symbols.as_deref().unwrap_or(&[]),
                )
                .map_err(CommandError::into_message)?;
            #[cfg(feature = "research-watchdog")]
            maybe_trigger_claim_collision_push(&a.repo_path);

            let kickoff = handoff_tools::kickoff_body(&handoff_tools::KickoffParts {
                repo_path: &a.repo_path,
                from_agent: &a.from_agent,
                to_agent: &a.to_agent,
                task_id: &a.task_id,
                provider,
                branch: &branch,
                worktree_path: worktree_path.as_deref(),
                instructions,
                claimed_files: &claim.claimed_files,
                claimed_symbols: &claim.claimed_symbols,
                handoff_id: &slug,
            })?;
            let message = crate::engine::agent_bus::post_thread_message(
                &a.repo_path,
                crate::engine::agent_bus::MessageOrigin::Agent,
                &a.from_agent,
                Some(&a.to_agent),
                Some(&thread_key),
                "ask",
                &kickoff.body,
                Some(&branch),
            )
            .map_err(CommandError::into_message)?;

            let (spawn_outcome, run_id) = if let Some(ref mode) = a.spawn {
                let kickoff_prompt = format!(
                    "Delegated task {} on branch {}: {}",
                    a.task_id, branch, instructions
                );
                let msg_id = message
                    .msg_id
                    .clone()
                    .unwrap_or_else(|| format!("msg-{}", message.seq));
                let spawn_target = worktree_path.as_deref().unwrap_or(&a.repo_path);
                let outcome = a2a::dispatch_kickoff_spawn(
                    spawn_target,
                    mode,
                    provider,
                    &branch,
                    &kickoff_prompt,
                    &a.task_id,
                    &msg_id,
                    a.permission_mode.as_deref(),
                )?;
                if worktree_path.is_none() {
                    worktree_path = outcome.worktree_path;
                }
                (Some(outcome.delivery_outcome), outcome.run_id)
            } else {
                (None, None)
            };

            // A queued-offline spawn started nothing: say so, instead of letting a success
            // flag stand for a running agent.
            let spawn =
                crate::engine::handoff::spawn_report(a.spawn.is_some(), spawn_outcome.as_deref());
            let mut result = json!({
                "ok": true,
                "task_id": a.task_id,
                "task_updated": task_updated,
                "provider": provider,
                "to_agent": a.to_agent,
                "branch": branch,
                "worktree_path": worktree_path,
                "run_id": run_id,
                "thread_key": thread_key,
                "handoff_id": slug,
                "base_oid": kickoff.base_oid,
                "claim": claim,
                "claim_conflicts": claim_conflicts,
                "message": message,
                "spawn_outcome": spawn_outcome,
                "started": spawn.started,
            });
            if let Some(warning) = spawn.warning {
                result["warning"] = json!(warning);
            }
            if !kickoff.warnings.is_empty() {
                result["warnings"] = json!(kickoff.warnings);
            }
            Ok(result)
        }
        "waylode_agent_register" => a2a::handle_agent_register(parse(name, arguments)?),
        "waylode_agent_peers" => a2a::handle_agent_peers(parse(name, arguments)?),
        "waylode_agent_deregister" => a2a::handle_agent_deregister(parse(name, arguments)?),
        "waylode_agent_send" => a2a::handle_agent_send(parse(name, arguments)?),
        "waylode_agent_handoff" => handoff_tools::handle_agent_handoff(parse(name, arguments)?),
        "waylode_agent_result" => handoff_tools::handle_agent_result(parse(name, arguments)?),
        "waylode_agent_inbox" => a2a::handle_agent_inbox(parse(name, arguments)?),
        "waylode_agent_peek" => a2a::handle_agent_peek(parse(name, arguments)?),
        "waylode_agent_status" => a2a::handle_agent_status(parse(name, arguments)?),
        "waylode_agent_wait" => a2a::handle_agent_wait(parse(name, arguments)?),
        "waylode_claim_transfer" => a2a::handle_claim_transfer(parse(name, arguments)?),
        "waylode_worktree_radar" => {
            let a: RepoArgs = parse(name, arguments)?;
            let report = crate::engine::agent_bus::scan_parallel_agent_radar(&a.repo_path)
                .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "repo_path": a.repo_path,
                "worktrees_scanned": report.worktrees_scanned,
                "worktrees_unscanned": report.worktrees_unscanned,
                "lanes_registered": report.lanes_registered,
                "csr_graph_available": report.csr_graph_available,
                "csr_generation": report.csr_generation,
                "claim_conflicts": report.claim_conflicts,
                "semantic_conflicts": report.semantic_conflicts,
                "odb_merge_conflicts": report.odb_merge_conflicts,
                "truncated": report.truncated,
                // Depends on zc/fix-engine 9b404787 (RadarReport::scan_errors).
                "scan_errors": report.scan_errors
            }))
        }
        #[cfg(feature = "research-watchdog")]
        "waylode_watchdog_status" => {
            let a: RepoArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
            let report = crate::engine::agent_bus::watchdog::read_status(
                &a.repo_path,
                now_ms,
                &crate::engine::research_watchdog::WatchdogConfig::default(),
            )
            .map_err(|e| e.to_string())?;
            Ok(json!({
                "ok": true,
                "repo_path": a.repo_path,
                "collision_push_enabled": crate::engine::research_watchdog::is_collision_push_enabled(),
                "report": report,
            }))
        }
        "waylode_campaign_audit" => {
            let a: CampaignAuditArgs = parse(name, arguments)?;
            let report = crate::engine::campaign_formal::audit_repo_campaign(
                &a.repo_path,
                a.since_seq,
                a.limit,
            )
            .map_err(CommandError::into_message)?;
            Ok(json!(report))
        }
        "waylode_worktree_overlay_sync" => {
            let a: WorktreeOverlaySyncArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            let target_arg = a.worktree_path.as_deref().unwrap_or(&a.repo_path);
            let family = crate::engine::worktree::resolve_worktree_family(&a.repo_path, target_arg)
                .map_err(CommandError::into_message)?;
            crate::harness::guard_command(&a.repo_path, &["git", "status", "--porcelain=v1"])?;
            let target_str = family
                .worktree
                .to_str()
                .ok_or_else(|| "worktree path is not valid UTF-8".to_string())?;
            let report = crate::codeintel::sync_worktree_overlay(target_str)
                .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "worktree_path": target_str,
                "overlay_path": report.overlay_path,
                "generation_id": report.generation_id,
                "base_head_sha": report.base_head_sha,
                "modified_files": report.modified_files,
                "tombstoned_files": report.tombstoned_files,
                "tombstoned_symbols": report.tombstoned_symbols,
                "dirty_nodes": report.dirty_nodes,
                "reused_cas_asts": report.reused_cas_asts,
                "skipped_large_files": report.skipped_large_files,
                "truncated": report.truncated,
                "duration_ms": report.duration_ms
            }))
        }
        "waylode_host_load" => handle_host_load(parse(name, arguments)?),
        "waylode_session_teardown" => handle_session_teardown(parse(name, arguments)?),
        "waylode_worktree_merge_batch" => handle_worktree_merge_batch(parse(name, arguments)?),
        "waylode_merge_queue_plan" => handle_merge_queue_plan(parse(name, arguments)?),
        "waylode_land_proposals" => handle_land_proposals(parse(name, arguments)?),
        "waylode_stack_info" => handle_stack_info(parse(name, arguments)?),
        "waylode_stack_restack" => handle_stack_restack(parse(name, arguments)?),
        "waylode_checkpoint_restore" => handle_checkpoint_restore(parse(name, arguments)?),
        "waylode_worktree_commit" => handle_worktree_commit(parse(name, arguments)?),
        name if name.starts_with("devmap_") => {
            devmap_parity::handle(name, arguments).map_err(CommandError::into_message)
        }
        "waylode_codeintel_search" => {
            let a: SearchArgs = parse(name, arguments)?;
            Ok(json!(crate::codeintel::search(
                &a.repo_path,
                &a.query,
                a.budget
            )))
        }
        "waylode_codeintel_impact" => {
            let a: CodeintelImpactArgs = parse(name, arguments)?;
            Ok(json!(crate::codeintel::impact(
                &a.repo_path,
                &a.target,
                a.budget
            )))
        }
        "waylode_codeintel_dependencies" => {
            let a: CodeintelDependenciesArgs = parse(name, arguments)?;
            Ok(json!(crate::codeintel::dependencies(
                &a.repo_path,
                &a.file_path,
                a.budget
            )))
        }
        "waylode_codeintel_trace" => {
            let a: CodeintelTraceArgs = parse(name, arguments)?;
            Ok(json!(crate::codeintel::trace_between(
                &a.repo_path,
                &a.from,
                &a.to,
                a.budget
            )))
        }
        "waylode_codeintel_dead_symbols" => {
            let a: BudgetArgs = parse(name, arguments)?;
            Ok(json!(crate::codeintel::dead_symbols(
                &a.repo_path,
                a.budget
            )))
        }
        "waylode_codeintel_suspects" => {
            let a: SuspectsArgs = parse(name, arguments)?;
            Ok(json!(crate::codeintel::suspects(
                &a.repo_path,
                &a.symptom,
                &a.since,
                a.depth
            )))
        }
        "waylode_codeintel_blast" => {
            let a: CodeintelBlastArgs = parse(name, arguments)?;
            Ok(json!(crate::codeintel::blast::blast_report(
                &a.repo_path,
                a.since.as_deref(),
                a.at.as_deref(),
                a.depth
            )))
        }
        "waylode_provenance" => {
            let a: ProvenanceArgs = parse(name, arguments)?;
            // A repository that cannot be examined (untrusted, not a Git
            // repository) is a tool error. `compute_freshness` would answer it
            // with an all-null "unexamined" record, which a caller reads as
            // "looked and found nothing".
            crate::engine::git_cli::validate_repo_git_safe(&a.repo_path)
                .map_err(CommandError::into_message)?;
            Ok(json!(crate::engine::provenance::compute_freshness(
                &a.repo_path,
                &a.commit_sha,
                a.base_branch.as_deref()
            )))
        }
        "waylode_landed" => {
            let a: LandedArgs = parse(name, arguments)?;
            // Same refusal as provenance: an unexaminable repository is a
            // tool error, not an answer whose only sign of it is `error`.
            crate::engine::git_cli::validate_repo_git_safe(&a.repo_path)
                .map_err(CommandError::into_message)?;
            Ok(json!(crate::engine::provenance::landed(
                &a.repo_path,
                &a.commit,
                a.base.as_deref()
            )))
        }
        "waylode_awake_status" => {
            let a: AwakeStatusArgs = parse(name, arguments)?;
            let _ = a.repo_path;
            #[cfg(target_os = "macos")]
            {
                if let Some(dir) = crate::browser::profile_dir() {
                    if let Some(owner) = crate::desktop::instance::reach_owner(
                        &dir,
                        std::time::Duration::from_secs(1),
                    ) {
                        let req = crate::desktop::instance::Request::AwakeStatus {
                            id: format!("mcp-awake-status-{}", std::process::id()),
                        };
                        if let Ok(snap) =
                            owner.awake_status(&req, std::time::Duration::from_secs(5))
                        {
                            return Ok(snap);
                        }
                    }
                }
            }
            serde_json::to_value(crate::desktop::awake::status_from_disk())
                .map_err(|e| format!("Failed to serialize Keep Awake status: {e}"))
        }
        "waylode_awake_session" => {
            let a: AwakeSessionArgs = parse(name, arguments)?;
            let _ = a.repo_path;
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (a.action, a.duration_secs, a.auto_agents, a.screen_awake);
                Err("Keep Awake session control is available on macOS only for now".to_string())
            }
            #[cfg(target_os = "macos")]
            {
                let dir = crate::browser::profile_dir()
                    .ok_or("Waylode's profile directory is unknown (no HOME)")?;
                let owner =
                    crate::desktop::instance::reach_owner(&dir, std::time::Duration::from_secs(2))
                        .ok_or("Waylode is not running, so there is no Keep Awake session host")?;
                let req = crate::desktop::instance::Request::AwakeSession {
                    id: format!("mcp-awake-session-{}", std::process::id()),
                    action: a.action,
                    duration_secs: a.duration_secs,
                    auto_agents: a.auto_agents,
                    screen_awake: a.screen_awake,
                };
                owner.awake_session(&req, std::time::Duration::from_secs(25))
            }
        }
        "waylode_pr_list" => {
            let a: PrListArgs = parse(name, arguments)?;
            crate::engine::validate_repo_git_safe(&a.repo_path)
                .map_err(CommandError::into_message)?;
            let state = a.state.as_deref().unwrap_or("open");
            let limit = a.limit.unwrap_or(30) as usize;
            let (pull_requests, truncated) =
                crate::github::list_pull_requests_for_repo(&a.repo_path, state, limit)
                    .map_err(CommandError::into_message)?;
            Ok(json!({
                "pull_requests": pull_requests,
                "truncated": truncated
            }))
        }
        "waylode_pr_view" => {
            let a: PrViewArgs = parse(name, arguments)?;
            crate::engine::validate_repo_git_safe(&a.repo_path)
                .map_err(CommandError::into_message)?;
            let detail = crate::github::view_pull_request(&a.repo_path, a.number)
                .map_err(CommandError::into_message)?;
            serde_json::to_value(detail).map_err(|e| format!("Failed to serialize PR detail: {e}"))
        }
        "waylode_pr_checks" => {
            let a: PrChecksArgs = parse(name, arguments)?;
            crate::engine::validate_repo_git_safe(&a.repo_path)
                .map_err(CommandError::into_message)?;
            let detail = crate::github::view_pull_request(&a.repo_path, a.number)
                .map_err(CommandError::into_message)?;
            let mut annotations = Vec::new();
            if a.include_annotations.unwrap_or(false) {
                for check in detail.checks.iter().filter(|c| c.bucket == "fail").take(10) {
                    if let Some(check_run_id) = check.check_run_id {
                        annotations.push(crate::github::fetch_check_run_annotations(
                            &a.repo_path,
                            check_run_id,
                        ));
                    }
                }
            }
            let mut logs = Vec::new();
            if a.include_logs.unwrap_or(false) {
                let coordinator = crate::github::PrCoordinator::for_repo(&a.repo_path);
                for check in detail.checks.iter().filter(|c| c.bucket == "fail").take(10) {
                    if let Some(check_run_id) = check.check_run_id {
                        logs.push(coordinator.fetch_check_run_logs(
                            &a.repo_path,
                            check_run_id,
                            &detail.head_oid,
                        ));
                    } else {
                        logs.push(crate::github::CheckRunLogsReport::unavailable(
                            0,
                            &detail.head_oid,
                            format!(
                                "Check '{}' has no GitHub Actions job ID for log retrieval",
                                check.name
                            ),
                        ));
                    }
                }
            }
            Ok(json!({
                "number": detail.number,
                "head_oid": detail.head_oid,
                "ci_status": detail.ci_status,
                "checks": detail.checks,
                "annotations": annotations,
                "logs": logs
            }))
        }
        "waylode_pr_preflight" => {
            let a: PrPreflightArgs = parse(name, arguments)?;
            crate::engine::validate_repo_git_safe(&a.repo_path)
                .map_err(CommandError::into_message)?;
            let report = crate::github::pr_preflight::preflight_pull_request(
                &a.repo_path,
                a.number,
                a.base_ref.as_deref(),
            )
            .map_err(CommandError::into_message)?;
            serde_json::to_value(report)
                .map_err(|e| format!("Failed to serialize PR preflight report: {e}"))
        }
        "waylode_pr_order" => {
            let a: PrOrderArgs = parse(name, arguments)?;
            crate::engine::validate_repo_git_safe(&a.repo_path)
                .map_err(CommandError::into_message)?;
            let parsed_numbers = if let Some(ref raw) = a.pr_numbers {
                let mut nums = Vec::with_capacity(raw.len());
                for item in raw {
                    let n = item.trim().parse::<u64>().map_err(|_| {
                        format!("invalid PR number {item:?}: expected a positive integer")
                    })?;
                    if n == 0 {
                        return Err("PR numbers must be >= 1".to_string());
                    }
                    nums.push(n);
                }
                Some(nums)
            } else {
                None
            };
            let report = crate::github::pr_order::order_pull_requests(
                &a.repo_path,
                parsed_numbers.as_deref(),
            )
            .map_err(CommandError::into_message)?;
            serde_json::to_value(report)
                .map_err(|e| format!("Failed to serialize PR order report: {e}"))
        }
        "waylode_pr_triage" => {
            let a: PrTriageArgs = parse(name, arguments)?;
            crate::engine::validate_repo_git_safe(&a.repo_path)
                .map_err(CommandError::into_message)?;
            let is_batch = a.batch.unwrap_or(false) || a.pr_numbers.is_some();
            if is_batch {
                let batch_inputs: Vec<crate::lappi::pr_triage::PrTriageBatchItemInput> =
                    if let Some(ref raw) = a.pr_numbers {
                        let mut inputs = Vec::with_capacity(raw.len());
                        for item in raw {
                            let n = item.trim().parse::<u64>().map_err(|_| {
                                format!("invalid PR number {item:?}: expected a positive integer")
                            })?;
                            if n == 0 {
                                return Err("PR numbers must be >= 1".to_string());
                            }
                            inputs.push(crate::lappi::pr_triage::PrTriageBatchItemInput {
                                number: n,
                                base_ref: a.base_ref.clone(),
                                head_ref: None,
                                head_oid: None,
                            });
                        }
                        inputs
                    } else {
                        // Discovery walks every local PR ref, so it keeps the
                        // approved-repository admission rather than the inert
                        // one single mode uses.
                        let repo = crate::engine::git_cli::validate_repo(&a.repo_path)
                            .map_err(CommandError::into_message)?;
                        let local_refs = crate::github::orchestrate::discover_local_pr_refs(&repo)
                            .unwrap_or_default();
                        local_refs
                            .into_iter()
                            .map(|(number, (_refname, oid))| {
                                crate::lappi::pr_triage::PrTriageBatchItemInput {
                                    number,
                                    base_ref: a.base_ref.clone(),
                                    head_ref: None,
                                    head_oid: Some(oid),
                                }
                            })
                            .collect()
                    };
                let report = crate::lappi::pr_triage::triage_pr_batch(&a.repo_path, &batch_inputs)
                    .map_err(CommandError::into_message)?;
                let mut value = serde_json::to_value(report)
                    .map_err(|e| format!("Failed to serialize PR batch triage report: {e}"))?;
                if let Some(obj) = value.as_object_mut() {
                    obj.insert("mode".to_string(), json!("batch"));
                }
                Ok(value)
            } else {
                let req = crate::lappi::pr_triage::PrTriageRequest {
                    pr_number: a.pr_number,
                    base_ref: a.base_ref.as_deref(),
                    head_ref: a.head_ref.as_deref(),
                    head_oid: a.head_oid.as_deref(),
                    paths: a.paths.as_deref(),
                };
                let report = crate::lappi::pr_triage::triage_pr(&a.repo_path, &req)
                    .map_err(CommandError::into_message)?;
                let mut value = serde_json::to_value(report)
                    .map_err(|e| format!("Failed to serialize PR triage report: {e}"))?;
                if let Some(obj) = value.as_object_mut() {
                    obj.insert("mode".to_string(), json!("single"));
                }
                Ok(value)
            }
        }
        "waylode_pr_create" => {
            let a: PrCreateArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            let remote = crate::github::discover_github_remote(&a.repo_path)
                .map_err(CommandError::into_message)?
                .ok_or_else(|| "No GitHub remote configured".to_string())?;
            let head = crate::engine::git_reader::GitReader::current_branch(&a.repo_path)
                .map_err(CommandError::into_message)?;
            let draft = a.draft.unwrap_or(false);
            let override_preflight = a.override_preflight.unwrap_or(false);
            let override_reason = a.override_reason.clone();
            let action = crate::github::PrAction::Create {
                title: a.title,
                body: a.body.unwrap_or_default(),
                base: a.base.clone(),
                draft,
                override_preflight,
                override_reason: override_reason.clone(),
            };
            let argv = crate::github::pr_action_argv(&remote, &action, head.as_deref())
                .map_err(CommandError::into_message)?;
            let coordinator = crate::github::PrCoordinator::for_repo(&a.repo_path);
            let (_preflight, gate) = coordinator
                .enforce_create_gate(
                    &a.repo_path,
                    &a.base,
                    draft,
                    override_preflight,
                    override_reason.as_deref(),
                )
                .map_err(CommandError::into_message)?;
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            let policy = crate::harness::guard_command(&a.repo_path, &refs)?;
            let output = crate::github::run_pr_action(&a.repo_path, &argv, None)
                .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "output": output,
                "policy": policy,
                "preflight_gate": gate
            }))
        }
        "waylode_pr_review" => {
            let a: PrReviewArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            let remote = crate::github::discover_github_remote(&a.repo_path)
                .map_err(CommandError::into_message)?
                .ok_or_else(|| "No GitHub remote configured".to_string())?;
            let verdict = match a.verdict.as_str() {
                "approve" => crate::github::PrReviewVerdict::Approve,
                "request_changes" => crate::github::PrReviewVerdict::RequestChanges,
                "comment" => crate::github::PrReviewVerdict::Comment,
                other => return Err(format!("unsupported review verdict: {other}")),
            };
            let action = crate::github::PrAction::Review {
                number: a.number,
                verdict,
                body: a.body.unwrap_or_default(),
                commit_id: None,
                comments: Vec::new(),
            };
            let argv = crate::github::pr_action_argv(&remote, &action, None)
                .map_err(CommandError::into_message)?;
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            let policy = crate::harness::guard_command(&a.repo_path, &refs)?;
            let output = crate::github::run_pr_action(&a.repo_path, &argv, None)
                .map_err(CommandError::into_message)?;
            crate::lappi::pr_triage::record_pr_triage_outcome(&a.repo_path, &action);
            Ok(json!({
                "ok": true,
                "output": output,
                "policy": policy
            }))
        }
        "waylode_pr_merge" => {
            let a: PrMergeArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            let remote = crate::github::discover_github_remote(&a.repo_path)
                .map_err(CommandError::into_message)?
                .ok_or_else(|| "No GitHub remote configured".to_string())?;
            let method = match a.method.as_deref().unwrap_or("squash") {
                "merge" => crate::github::PrMergeMethod::Merge,
                "squash" => crate::github::PrMergeMethod::Squash,
                "rebase" => crate::github::PrMergeMethod::Rebase,
                other => return Err(format!("unsupported merge method: {other}")),
            };
            let override_preflight = a.override_preflight.unwrap_or(false);
            let override_reason = a.override_reason.clone();
            let action = crate::github::PrAction::Merge {
                number: a.number,
                method,
                delete_branch: a.delete_branch.unwrap_or(false),
                head_oid: a.head_oid.clone(),
                override_preflight,
                override_reason: override_reason.clone(),
            };
            let argv = crate::github::pr_action_argv(&remote, &action, None)
                .map_err(CommandError::into_message)?;
            let coordinator = crate::github::PrCoordinator::for_repo(&a.repo_path);
            let (_preflight, gate) = coordinator
                .enforce_merge_gate(
                    &a.repo_path,
                    a.number,
                    &a.head_oid,
                    override_preflight,
                    override_reason.as_deref(),
                )
                .map_err(CommandError::into_message)?;
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            let policy = crate::harness::guard_command(&a.repo_path, &refs)?;
            let output = crate::github::run_pr_action(&a.repo_path, &argv, None)
                .map_err(CommandError::into_message)?;
            crate::lappi::pr_triage::record_pr_triage_outcome(&a.repo_path, &action);
            Ok(json!({
                "ok": true,
                "output": output,
                "policy": policy,
                "preflight_gate": gate
            }))
        }
        "waylode_pr_sync" => {
            let a: PrSyncArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            let mut pr_numbers = Vec::new();
            if let Some(ref raw) = a.pr_numbers {
                for item in raw {
                    let n = item.trim().parse::<u64>().map_err(|_| {
                        format!("invalid PR number {item:?}: expected a positive integer")
                    })?;
                    if n == 0 {
                        return Err("PR numbers must be >= 1".to_string());
                    }
                    pr_numbers.push(n);
                }
            }
            let offline = a.offline.unwrap_or(false);
            if !offline {
                let remote_name = a
                    .remote
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("origin");
                let _policy = crate::harness::guard_command(
                    &a.repo_path,
                    &["git", "fetch", "--no-tags", remote_name],
                )?;
            }
            let req = crate::github::orchestrate::PrSyncRequest {
                repo_path: a.repo_path,
                remote: a.remote,
                pr_numbers,
                offline,
            };
            let res = crate::github::orchestrate::sync_pr_refs(&req)
                .map_err(CommandError::into_message)?;
            serde_json::to_value(res)
                .map_err(|e| format!("Failed to serialize PR sync result: {e}"))
        }
        "waylode_pr_list_refs" => {
            let a: PrListRefsArgs = parse(name, arguments)?;
            crate::engine::validate_repo_git_safe(&a.repo_path)
                .map_err(CommandError::into_message)?;
            let req = crate::github::orchestrate::PrListRequest {
                repo_path: a.repo_path,
                base_ref: a.base_ref,
                locked_branches: a.locked_branches.unwrap_or_default(),
            };
            let res =
                crate::github::orchestrate::list_prs(&req).map_err(CommandError::into_message)?;
            serde_json::to_value(res)
                .map_err(|e| format!("Failed to serialize PR list result: {e}"))
        }
        "waylode_pr_cluster" => {
            let a: PrClusterArgs = parse(name, arguments)?;
            crate::engine::validate_repo_git_safe(&a.repo_path)
                .map_err(CommandError::into_message)?;
            let req = crate::github::orchestrate::PrClusterRequest {
                repo_path: a.repo_path,
                base_ref: a.base_ref,
                locked_branches: a.locked_branches.unwrap_or_default(),
            };
            let res = crate::github::orchestrate::cluster_prs(&req)
                .map_err(CommandError::into_message)?;
            serde_json::to_value(res)
                .map_err(|e| format!("Failed to serialize PR cluster result: {e}"))
        }
        "waylode_pr_plan_dry_run" => {
            let a: PrPlanDryRunArgs = parse(name, arguments)?;
            crate::engine::validate_repo_git_safe(&a.repo_path)
                .map_err(CommandError::into_message)?;
            let merge_method = match a.merge_method.as_deref() {
                Some(raw) => crate::github::orchestrate::PrMergeMethod::parse_str(raw)?,
                None => crate::github::orchestrate::PrMergeMethod::default(),
            };
            let dependency_policy = match a.dependency_policy.as_deref() {
                Some(raw) => crate::github::orchestrate::PrDependencyPolicy::parse_str(raw)?,
                None => crate::github::orchestrate::PrDependencyPolicy::default(),
            };
            let req = crate::github::orchestrate::PrPlanRequest {
                repo_path: a.repo_path,
                base_ref: a.base_ref,
                merge_method,
                delete_branch: a.delete_branch.unwrap_or(false),
                locked_branches: a.locked_branches.unwrap_or_default(),
                dependency_policy,
            };
            let plan = crate::github::orchestrate::plan_dry_run(&req)
                .map_err(CommandError::into_message)?;
            serde_json::to_value(plan)
                .map_err(|e| format!("Failed to serialize PR dry-run plan: {e}"))
        }
        "waylode_pr_execute_plan" => {
            let a: PrExecutePlanArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            let merge_method = match a.merge_method.as_deref() {
                Some(raw) => crate::github::orchestrate::PrMergeMethod::parse_str(raw)?,
                None => crate::github::orchestrate::PrMergeMethod::default(),
            };
            let dependency_policy = match a.dependency_policy.as_deref() {
                Some(raw) => crate::github::orchestrate::PrDependencyPolicy::parse_str(raw)?,
                None => crate::github::orchestrate::PrDependencyPolicy::default(),
            };
            let mut expected_head_shas = std::collections::BTreeMap::new();
            if let Some(entries) = a.expected_head_shas {
                for entry in entries {
                    expected_head_shas.insert(entry.pr_number, entry.head_sha);
                }
            }
            let req = crate::github::orchestrate::PrExecuteRequest {
                repo_path: a.repo_path.clone(),
                plan_hash: a.plan_hash.unwrap_or_default(),
                approval_receipt: a.approval_receipt.unwrap_or_default(),
                approved_by: a.approved_by,
                base_ref: a.base_ref,
                merge_method,
                delete_branch: a.delete_branch.unwrap_or(false),
                locked_branches: a.locked_branches.unwrap_or_default(),
                dependency_policy,
                expected_head_shas,
                rate_limit_delay_ms: a.rate_limit_delay_ms,
                admin: a.admin.unwrap_or(false),
            };
            // The command gate, the merge gate and the receipt check all live in
            // `execute_plan`, the one function every surface calls: each merge
            // and close command line is judged exactly as it will run.
            let res = crate::github::orchestrate::execute_plan(&req)
                .map_err(CommandError::into_message)?;
            serde_json::to_value(res)
                .map_err(|e| format!("Failed to serialize PR execute result: {e}"))
        }
        "waylode_best_of_n_list" => {
            let a: BestOfNListArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            call_best_of_n_daemon(
                "best_of_n.list",
                json!({ "repo_path": a.repo_path }),
                "races",
            )
        }
        "waylode_best_of_n_start" => {
            let a: BestOfNStartArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            let candidates: Vec<Value> = a
                .candidates
                .into_iter()
                .map(|c| {
                    json!({
                        "label": c.id,
                        "provider": c.provider,
                        "model": c.model,
                    })
                })
                .collect();
            call_best_of_n_daemon(
                "best_of_n.start",
                json!({
                    "repo_path": a.repo_path,
                    "title": a.title,
                    "prompt": a.prompt,
                    "candidates": candidates,
                    "acknowledged": a.user_consented_multi_agent,
                }),
                "race",
            )
        }
        "waylode_best_of_n_compare" => {
            let a: BestOfNRaceArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            call_best_of_n_daemon(
                "best_of_n.compare",
                json!({ "repo_path": a.repo_path, "race_id": a.race_id }),
                "comparison",
            )
        }
        "waylode_best_of_n_verify" => {
            let a: BestOfNVerifyArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            call_best_of_n_daemon(
                "best_of_n.verify",
                json!({
                    "repo_path": a.repo_path,
                    "race_id": a.race_id,
                    "candidate_id": a.candidate_id,
                }),
                "comparison",
            )
        }
        "waylode_best_of_n_promote" => {
            let a: BestOfNPromoteArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            call_best_of_n_daemon(
                "best_of_n.promote",
                json!({
                    "repo_path": a.repo_path,
                    "race_id": a.race_id,
                    "candidate_id": a.candidate_id,
                    "target_branch": a.target_branch,
                }),
                "result",
            )
        }
        "waylode_best_of_n_cancel" => {
            let a: BestOfNRaceArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            call_best_of_n_daemon(
                "best_of_n.cancel",
                json!({ "repo_path": a.repo_path, "race_id": a.race_id }),
                "race",
            )
        }
        "waylode_best_of_n_record_run" => {
            let a: BestOfNRecordRunArgs = parse(name, arguments)?;
            crate::repository_trust::require(std::path::Path::new(&a.repo_path))
                .map_err(CommandError::into_message)?;
            let error = best_of_n_run_error(&a.status, a.error)?;
            call_best_of_n_daemon(
                "best_of_n.record_run",
                json!({
                    "repo_path": a.repo_path,
                    "race_id": a.race_id,
                    "candidate_id": a.candidate_id,
                    "duration_ms": a.elapsed_ms.unwrap_or(0),
                    "cost_usd": a.cost_usd.map(f64::from).unwrap_or(0.0),
                    "error": error,
                }),
                "race",
            )
        }
        _ => Err(format!("Unknown tool: {requested}")),
    }
}

/// The `error` the daemon is sent for a finished run. The daemon reads "no
/// error" as success, so a failed or cancelled run always carries a text.
fn best_of_n_run_error(status: &str, error: Option<String>) -> Result<Option<String>, String> {
    let error = error.filter(|text| !text.trim().is_empty());
    let fallback = match status {
        "succeeded" => {
            return match error {
                None => Ok(None),
                Some(_) => Err(
                    "a succeeded run cannot carry an `error`; record it with status `failed`"
                        .to_string(),
                ),
            }
        }
        "failed" => "Candidate run failed.",
        "cancelled" => "Candidate run was cancelled.",
        other => return Err(format!("`status` {other:?} is not a finished run state")),
    };
    Ok(Some(error.unwrap_or_else(|| fallback.to_string())))
}

/// Asks the daemon and puts its reply under `key`, the one property the tool's
/// `outputSchema` declares.
fn call_best_of_n_daemon(method: &str, params: Value, key: &str) -> Result<Value, String> {
    let reply = best_of_n_rpc(method, params)?;
    Ok(json!({ key: reply }))
}

// A test's own daemon, answered in-process on the calling thread so no socket,
// shared coordinator or agent CLI is involved.
#[cfg(test)]
thread_local! {
    static BEST_OF_N_IN_PROCESS: std::cell::RefCell<Option<crate::daemon::DaemonConfig>> =
        const { std::cell::RefCell::new(None) };
}

fn best_of_n_rpc(method: &str, params: Value) -> Result<Value, String> {
    #[cfg(test)]
    if let Some(config) = BEST_OF_N_IN_PROCESS.with(|slot| slot.borrow().clone()) {
        let request = crate::daemon::protocol::RpcRequest {
            protocol: Some(crate::daemon::protocol::PROTOCOL_VERSION.to_string()),
            id: Value::from(1),
            method: method.to_string(),
            params,
            timeout_ms: None,
        };
        let response =
            crate::daemon::handlers::dispatch_request(request, &config, std::time::Instant::now())
                .response;
        return match response.error {
            Some(err) => Err(format!("{} ({}): {}", err.kind, err.code, err.message)),
            None => response
                .result
                .ok_or_else(|| "daemon returned neither result nor error".to_string()),
        };
    }
    crate::daemon::call_daemon_rpc(method, params, None)
}

/// What a read or a write of a task that must already exist says when this
/// machine has no board.
const NO_BOARD: &str = "GitPulse has no task board on this machine yet: nothing has been filed.";

/// `waylode_turn_checkpoints`: the worktree's checkpoint list, or one
/// checkpoint's bounded patch. A read that could not run says `ok: false` and
/// why; it is never an empty list.
fn turn_checkpoints(a: TurnCheckpointsArgs) -> Value {
    use crate::engine::turn_checkpoint as tc;
    let refused = |error: String| json!({ "ok": false, "error": error, "checkpoints": [] });
    match a.id.as_deref() {
        Some(id) => match tc::diff_turn_checkpoint(&a.repo_path, id, a.against.as_deref()) {
            Ok(diff) => json!({ "ok": true, "error": "", "diff": diff }),
            Err(error) => refused(error),
        },
        None => {
            if a.against.is_some() {
                return refused("`against` needs an `id` to compare it with".into());
            }
            match tc::list_turn_checkpoints(&a.repo_path, a.limit.unwrap_or(20) as usize) {
                Ok(list) => json!({
                    "ok": true,
                    "error": "",
                    "key": list.key,
                    "total": list.total,
                    "truncated": list.truncated,
                    "checkpoints": list.entries,
                }),
                Err(error) => refused(error),
            }
        }
    }
}

fn ledger_events(a: LedgerEventsArgs) -> Result<Value, String> {
    let (address, caveat) = with_production_retry(|retry| read_target(&a.repo_path, retry))?;
    // `tail` pages *forward* from a cursor — deliberately, so a
    // consumer holding the last id it saw gets the same answer whether
    // it has been listening for an hour or just opened. This tool
    // pinned the cursor at 0 and exposed no way to move it, so it
    // always returned the oldest events with no way to reach recent
    // ones. `total` was the returned count wearing the name of the
    // history size, which reads as a complete answer over a ledger of
    // any size; `returned` says what it is, `truncated` says when more
    // follow, and `next_cursor` is what to pass to get them.
    let descending = a.order.as_deref() == Some("desc");
    // Newest first, the cursor is an upper bound and its absence means "from
    // the newest"; oldest first it is the lower bound it always was.
    let (after, before) = match (descending, a.cursor) {
        (true, cursor) => (0, cursor),
        (false, cursor) => (cursor.unwrap_or(0), None),
    };
    if let Some(since) = &a.since_ts {
        if !crate::ledger::valid_utc_timestamp(since) {
            return Err(format!(
                "since_ts {since:?} is not a ledger timestamp: spell it YYYY-MM-DDTHH:MM:SS.mmmZ (UTC)"
            ));
        }
    }
    resources::ledger_query_page(
        &address.anchor,
        &crate::ledger::EventQuery {
            after,
            before,
            limit: a.limit.unwrap_or(LEDGER_DEFAULT_LIMIT),
            descending,
            since_ts: a.since_ts,
            action: a.action,
            object: a.object,
            worktree_path: a.worktree_path,
            task_id: a.task_id,
            session_id: a.session_id,
            after_ref: a.after_ref,
        },
        caveat,
    )
}

fn task_view(a: TaskViewArgs) -> Result<Value, String> {
    let address = with_production_retry(|retry| read_address(&a.repo_path, retry))?;
    let mut view = crate::tasks::view_filtered(&address.anchor, a.task_id.as_deref());
    // The view is also what the desktop app reads whole, so the cap is here, at
    // the MCP boundary. Each row's stored JSON text is cut the way a ledger
    // page cuts its own; the result budget then cuts the lists themselves and
    // sets `evidence_truncated` / `gaps_truncated`.
    //
    // A cut text keeps its kind and carries no marker; the cut is recorded on
    // the row as `data_json_truncated` (`{kept, total, bytes}`, null when whole).
    // The field exists only here, so the desktop's own view is unchanged.
    let cap = crate::ledger::ROW_FIELD_CAP_BYTES;
    let mut evidence_cuts = Vec::with_capacity(view.evidence.len());
    for evidence in &mut view.evidence {
        let (text, cut) = crate::ledger::bound_evidence_json(&evidence.data_json, cap);
        evidence.data_json = text;
        evidence_cuts.push(cut);
    }
    let mut gap_cuts = Vec::with_capacity(view.gaps.len());
    for gap in &mut view.gaps {
        let (text, cut) = crate::ledger::bound_evidence_json(&gap.evidence_json, cap);
        gap.evidence_json = text;
        gap_cuts.push(cut);
    }
    let mut out = json!(view);
    for (rows, cuts) in [("evidence", evidence_cuts), ("gaps", gap_cuts)] {
        if let Some(rows) = out[rows].as_array_mut() {
            for (row, cut) in rows.iter_mut().zip(cuts) {
                row["data_json_truncated"] = cut.map_or(Value::Null, |cut| json!(cut));
            }
        }
    }
    out["board"] = read_reconciled_board_view(&a.repo_path, a.task_id.as_deref());
    Ok(out)
}

fn read_reconciled_board_view(repo_path: &str, task_id: Option<&str>) -> Value {
    let profile_path = task_profile_path()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let store = match open_task_profile_readonly() {
        Ok(Some(store)) => store,
        Ok(None) => {
            return json!({
                "available": false,
                "profile_path": profile_path,
                "tasks": [],
                "runs": [],
                "total": 0,
                "error": ""
            });
        }
        Err(err) => {
            return json!({
                "available": false,
                "profile_path": profile_path,
                "tasks": [],
                "runs": [],
                "total": 0,
                "error": err
            });
        }
    };

    let (tasks, total, mut error) = match task_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(tid) => match intake::get_task(&store, repo_path, tid) {
            Ok(val) => {
                let task = val.get("task").cloned().unwrap_or(val);
                (vec![task], 1usize, String::new())
            }
            Err(err) if err.code == "not_found" => (Vec::new(), 0usize, String::new()),
            Err(err) => (Vec::new(), 0usize, workbench_message(err)),
        },
        None => match intake::list_tasks(&store, repo_path, None, false, 50, None) {
            Ok(val) => {
                let items = val
                    .get("tasks")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let total = val
                    .get("total")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(items.len());
                (items, total, String::new())
            }
            Err(err) => (Vec::new(), 0usize, workbench_message(err)),
        },
    };

    let mut matched_task_ids: std::collections::HashSet<String> = tasks
        .iter()
        .filter_map(|t| t.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();
    if let Some(tid) = task_id.map(str::trim).filter(|s| !s.is_empty()) {
        matched_task_ids.insert(tid.to_string());
    }
    let repo_common = crate::harness::steward::canonical_common_dir(repo_path);
    let runs: Vec<Value> =
        match store.workbench_request("runs.list", &json!({ "limit": 50 }).to_string()) {
            Ok(raw) => serde_json::from_str::<Value>(&raw)
                .ok()
                .and_then(|v| v.get("items").and_then(Value::as_array).cloned())
                .unwrap_or_default()
                .into_iter()
                .filter(|run| {
                    if let Some(tid) = task_id.map(str::trim).filter(|s| !s.is_empty()) {
                        let run_tid = run.get("task_id").and_then(Value::as_str).unwrap_or("");
                        return run_tid == tid || matched_task_ids.contains(run_tid);
                    }
                    if let Some(run_tid) = run.get("task_id").and_then(Value::as_str) {
                        if matched_task_ids.contains(run_tid) {
                            return true;
                        }
                    }
                    if let (Some(ref want), Some(cwd)) = (
                        &repo_common,
                        run.get("cwd")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty()),
                    ) {
                        return crate::harness::steward::canonical_common_dir(cwd).as_ref()
                            == Some(want);
                    }
                    false
                })
                .take(20)
                .collect(),
            Err(e) => {
                if error.is_empty() {
                    error = format!("runs.list failed: {e}");
                }
                Vec::new()
            }
        };

    json!({
        "available": true,
        "profile_path": profile_path,
        "tasks": tasks,
        "runs": runs,
        "total": total,
        "error": error
    })
}

fn handle_host_load(a: HostLoadArgs) -> Result<Value, String> {
    let _ = &a.repo_path;
    let st = crate::sysload::status();
    let relief = crate::sysload::relief_status::default_dir()
        .map(|dir| crate::sysload::relief_status::read_status(&dir))
        .unwrap_or(crate::sysload::relief_status::ReliefOutcome::Absent);

    let tier = serde_json::to_value(st.governor.verdict.tier)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "clear".to_string());
    let binding = st.governor.verdict.binding.and_then(|b| {
        serde_json::to_value(b)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
    });
    let effective_sensor = if st.governor.verdict.reason == crate::sysload::Reason::NotGoverned {
        st.sensor.state
    } else {
        st.governor.verdict.sensor
    };
    let sensor_state = serde_json::to_value(effective_sensor)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "unknown".to_string());
    let defer_background =
        !st.governor.verdict.admit || st.governor.verdict.tier != crate::sysload::Tier::Clear;
    let base_workers: u32 = match st.profile.tier {
        crate::sysload::ProfileTier::Compact => 2,
        crate::sysload::ProfileTier::Standard => 4,
        crate::sysload::ProfileTier::Roomy => 8,
    };
    let recommended_max_workers: u32 =
        if !st.governor.verdict.admit || st.governor.verdict.tier == crate::sysload::Tier::Severe {
            0
        } else if st.governor.verdict.tier == crate::sysload::Tier::Elevated {
            (base_workers / 2).max(1)
        } else {
            base_workers
        };

    let host = st.snapshot.as_ref().map(|s| &s.host);
    let level = host
        .and_then(|h| h.pressure.value())
        .and_then(|l| {
            serde_json::to_value(l)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
        })
        .unwrap_or_else(|| "unknown".to_string());
    let load_per_core = host.and_then(|h| {
        let l1 = h.load.value()?[0];
        let logical = h.cores.value()?.logical;
        (logical > 0 && l1.is_finite()).then(|| l1 / f64::from(logical))
    });
    let cpu_pct = host
        .and_then(|h| h.cpu_usage.value())
        .map(|c| c.total_pct)
        .filter(|v| v.is_finite());
    let mem_used_bytes = host.and_then(|h| h.memory.value()).map(|m| m.used_bytes);
    let mem_total_bytes = host
        .and_then(|h| h.memsize.value())
        .or(st.profile.memory_bytes);
    let swap_used_bytes = host.and_then(|h| h.swap_used.value());
    let disk_free_bytes = host.and_then(|h| h.free_disk.value());
    let thermal = host.and_then(|h| h.thermal.value()).and_then(|t| {
        serde_json::to_value(t)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
    });

    Ok(json!({
        "ok": true,
        "tier": tier,
        "level": level,
        "binding": binding,
        "defer_background": defer_background,
        "recommended_max_workers": recommended_max_workers,
        "sensor_state": sensor_state,
        "load_per_core": load_per_core,
        "cpu_pct": cpu_pct,
        "mem_used_bytes": mem_used_bytes,
        "mem_total_bytes": mem_total_bytes,
        "swap_used_bytes": swap_used_bytes,
        "disk_free_bytes": disk_free_bytes,
        "thermal": thermal,
        "relief": json!(relief),
        "governor": json!(st.governor),
    }))
}

fn handle_session_teardown(a: SessionTeardownArgs) -> Result<Value, String> {
    crate::repository_trust::require(std::path::Path::new(&a.repo_path))
        .map_err(CommandError::into_message)?;
    crate::harness::guard_command(&a.repo_path, &["git", "worktree", "list"])?;

    let mode = a.mode.as_deref().unwrap_or("single");
    let dry_run = a.dry_run.unwrap_or(false);
    let force_busy = a.force_busy.unwrap_or(false);
    let _ = &a.caller_token;
    let caller_sid = read_caller_env(|| {
        a.caller_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                crate::env_compat::var_compat(
                    crate::terminal::TERMINAL_SESSION_ENV,
                    crate::terminal::LEGACY_TERMINAL_SESSION_ENV,
                )
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            })
    });

    if mode == "single"
        && a.terminal_session_id.is_none()
        && a.run_id.is_none()
        && a.peer_id.is_none()
    {
        return Err(
            "waylode_session_teardown in 'single' mode requires at least one of terminal_session_id, run_id, or peer_id (or pass mode: 'idle_repo_sessions')"
                .to_string(),
        );
    }

    if force_busy && !dry_run {
        let target = a
            .terminal_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if mode == "idle_repo_sessions" {
            a2a::refuse_forced_close(&a.repo_path, None)?;
        } else if target.is_some() {
            a2a::refuse_forced_close(&a.repo_path, target)?;
        }
    }
    if !dry_run {
        if let Some(pid) = a
            .peer_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if a.release_lane.unwrap_or(true) {
                a2a::require_claims_owner(&a.repo_path, pid)?;
            } else {
                a2a::require_caller_is(&a.repo_path, pid)?;
            }
        }
    }

    let repo_root = crate::engine::git_cli::find_git_root(std::path::Path::new(&a.repo_path))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| a.repo_path.clone());

    let mut closed_terminals: Vec<String> = Vec::new();
    let mut skipped_terminals: Vec<Value> = Vec::new();
    let mut stopped_run_id: Option<String> = None;
    let mut deregistered_peer: Option<String> = None;
    let mut lane_released = false;
    let mut errors: Vec<String> = Vec::new();

    if mode == "idle_repo_sessions" {
        let mut op = String::from("teardown:idle");
        if force_busy {
            op.push_str(":force");
        }
        if dry_run {
            op.push_str(":dry");
        }
        match a2a::reach_desktop_teardown(&repo_root, &op, None, caller_sid.as_deref()) {
            Some(Ok(reply)) => {
                if let Some(arr) = reply["closed_terminals"].as_array() {
                    closed_terminals
                        .extend(arr.iter().filter_map(Value::as_str).map(str::to_string));
                }
                if let Some(arr) = reply["skipped_terminals"].as_array() {
                    skipped_terminals.extend(arr.iter().cloned());
                }
            }
            Some(Err(err)) => errors.push(format!("idle terminal teardown failed: {err}")),
            None => errors.push(
                "Waylode desktop app is not running; cannot sweep idle terminal sessions"
                    .to_string(),
            ),
        }
    } else {
        if let Some(tid) = a
            .terminal_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if dry_run {
                skipped_terminals.push(json!({ "session_id": tid, "reason": "dry_run" }));
            } else {
                let op = if force_busy {
                    "teardown:terminal:force"
                } else {
                    "teardown:terminal"
                };
                match a2a::reach_desktop_teardown(&repo_root, op, Some(tid), caller_sid.as_deref())
                {
                    Some(Ok(_)) => closed_terminals.push(tid.to_string()),
                    Some(Err(err)) => errors.push(format!("terminal teardown {tid}: {err}")),
                    None => errors.push(format!(
                        "Waylode desktop app is not running; cannot close terminal session {tid}"
                    )),
                }
            }
        }
        if let Some(rid) = a.run_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !dry_run {
                match a2a::reach_desktop_teardown(
                    &repo_root,
                    "teardown:managed",
                    Some(rid),
                    caller_sid.as_deref(),
                ) {
                    Some(Ok(_)) => stopped_run_id = Some(rid.to_string()),
                    Some(Err(err)) => errors.push(format!("managed run stop {rid}: {err}")),
                    None => errors.push(format!(
                        "Waylode desktop app is not running; cannot stop managed run {rid}"
                    )),
                }
            }
        }
    }

    if let Some(pid) = a
        .peer_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !dry_run {
            match crate::engine::agent_bus::deregister_peer(&a.repo_path, pid) {
                Ok(removed_ids) => {
                    deregistered_peer = Some(pid.to_string());
                    if a.release_lane.unwrap_or(true) {
                        if crate::engine::agent_bus::release_lane(&a.repo_path, pid)
                            .unwrap_or(false)
                        {
                            lane_released = true;
                        }
                        for id in &removed_ids {
                            if id != pid
                                && crate::engine::agent_bus::release_lane(&a.repo_path, id)
                                    .unwrap_or(false)
                            {
                                lane_released = true;
                            }
                        }
                    }
                }
                Err(err) => errors.push(format!("peer deregister {pid}: {}", err.into_message())),
            }
        }
    }

    Ok(json!({
        "ok": errors.is_empty(),
        "repo_path": a.repo_path,
        "mode": mode,
        "dry_run": dry_run,
        "closed_terminals": closed_terminals,
        "skipped_terminals": skipped_terminals,
        "stopped_run_id": stopped_run_id,
        "deregistered_peer": deregistered_peer,
        "lane_released": lane_released,
        "errors": errors,
    }))
}

fn handle_worktree_merge_batch(a: WorktreeMergeBatchArgs) -> Result<Value, String> {
    crate::repository_trust::require(std::path::Path::new(&a.repo_path))
        .map_err(CommandError::into_message)?;
    let repo =
        crate::engine::git_cli::validate_repo(&a.repo_path).map_err(CommandError::into_message)?;
    let target = match a
        .target_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(name) => {
            crate::engine::git_writer::validate_ref_name(name)
                .map_err(CommandError::into_message)?;
            name.to_string()
        }
        None => crate::engine::git_reader::compute_default_base(&repo)
            .checked()
            .ok()
            .and_then(|d| d.base.map(|(n, _)| n))
            .unwrap_or_else(|| "main".to_string()),
    };

    let target_ref = format!("refs/heads/{target}");
    let before_oid =
        crate::engine::git_cli::git_text(&repo, &["rev-parse", "--verify", &target_ref])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    let remove_worktrees = a.remove_worktrees.unwrap_or(false);

    let mut outcomes: Vec<Option<Value>> = vec![None; a.lanes.len()];
    let mut queued_indices: Vec<usize> = Vec::new();
    let mut requests: Vec<crate::engine::land_queue::LandRequest> = Vec::new();

    for (idx, lane) in a.lanes.iter().enumerate() {
        let branch = lane.branch.trim();
        if branch.is_empty() || crate::engine::git_writer::validate_ref_name(branch).is_err() {
            outcomes[idx] = Some(json!({
                "branch": lane.branch,
                "status": "invalid_argument",
                "source_oid": lane.source_oid,
                "landed_oid": Value::Null,
                "already_landed": false,
                "reverted_by": Value::Null,
                "worktree_removed": false,
                "branch_deleted": false,
                "backup_ref": Value::Null,
                "conflict_paths": [],
                "error": format!("Invalid branch name {:?}", lane.branch),
                "plan_batch_index": Value::Null,
                "plan_degraded_reason": Value::Null,
            }));
            continue;
        }
        if branch == target {
            outcomes[idx] = Some(json!({
                "branch": branch,
                "status": "invalid_argument",
                "source_oid": lane.source_oid,
                "landed_oid": Value::Null,
                "already_landed": false,
                "reverted_by": Value::Null,
                "worktree_removed": false,
                "branch_deleted": false,
                "backup_ref": Value::Null,
                "conflict_paths": [],
                "error": format!("Cannot merge branch {branch:?} into itself"),
                "plan_batch_index": Value::Null,
                "plan_degraded_reason": Value::Null,
            }));
            continue;
        }
        let branch_ref = format!("refs/heads/{branch}");
        let resolved_oid = match crate::engine::git_cli::git_text(
            &repo,
            &["rev-parse", "--verify", &format!("{branch_ref}^{{commit}}")],
        ) {
            Ok(oid) => oid.trim().to_string(),
            Err(err) => {
                outcomes[idx] = Some(json!({
                    "branch": branch,
                    "status": "invalid_argument",
                    "source_oid": lane.source_oid,
                    "landed_oid": Value::Null,
                    "already_landed": false,
                    "reverted_by": Value::Null,
                    "worktree_removed": false,
                    "branch_deleted": false,
                    "backup_ref": Value::Null,
                    "conflict_paths": [],
                    "error": format!("Branch {branch:?} could not be resolved: {}", err.message()),
                    "plan_batch_index": Value::Null,
                    "plan_degraded_reason": Value::Null,
                }));
                continue;
            }
        };
        if let Some(expected) = lane
            .source_oid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if expected != resolved_oid {
                outcomes[idx] = Some(json!({
                    "branch": branch,
                    "status": "moved",
                    "source_oid": resolved_oid,
                    "landed_oid": Value::Null,
                    "already_landed": false,
                    "reverted_by": Value::Null,
                    "worktree_removed": false,
                    "branch_deleted": false,
                    "backup_ref": Value::Null,
                    "conflict_paths": [],
                    "error": format!(
                        "Branch {branch} moved from {} to {} before landing",
                        &expected[..expected.len().min(12)],
                        &resolved_oid[..resolved_oid.len().min(12)]
                    ),
                    "plan_batch_index": Value::Null,
                    "plan_degraded_reason": Value::Null,
                }));
                continue;
            }
        }
        let squash = lane.squash.unwrap_or(false);
        let merge_flag = if squash { "--squash" } else { "--no-edit" };
        crate::harness::guard_command(&a.repo_path, &["git", "merge", merge_flag, branch])?;

        let mut req =
            crate::engine::land_queue::LandRequest::new(&repo, branch, &target, &resolved_oid);
        req.squash = squash;
        req.commit_message = lane.commit_message.clone();
        req.hot_files = lane.hot_files.clone().unwrap_or_default();
        req.verify_in_scratch = lane.verify_in_scratch.unwrap_or(true);
        queued_indices.push(idx);
        requests.push(req);
    }

    let mut plan_applied = false;
    let mut plan_degraded_reason: Option<String> = None;

    if !requests.is_empty() {
        let queue_outcomes =
            crate::engine::land_queue::global_land_queue().submit_batch_with_plan_static(requests);
        for (idx, (res, plan_meta)) in queued_indices.into_iter().zip(queue_outcomes) {
            if plan_meta.plan_applied {
                plan_applied = true;
            }
            if plan_degraded_reason.is_none() {
                plan_degraded_reason = plan_meta.degraded_reason.clone();
            }
            let lane = &a.lanes[idx];
            let branch = lane.branch.trim();
            let mut entry = match res {
                Ok(landed) if landed.reverted_by.is_some() => json!({
                    "branch": branch,
                    "status": "reverted_previously",
                    "source_oid": landed.source_oid,
                    "landed_oid": landed.landed_oid,
                    "already_landed": true,
                    "reverted_by": landed.reverted_by,
                    "worktree_removed": false,
                    "branch_deleted": false,
                    "backup_ref": Value::Null,
                    "conflict_paths": [],
                    "error": format!(
                        "{branch} already landed on {} as {}, but that landing was reverted by {}; worktree and branch were kept.",
                        landed.target_branch,
                        landed.landed_oid,
                        landed.reverted_by.as_deref().unwrap_or("")
                    ),
                }),
                Ok(landed) => {
                    let mut worktree_removed = false;
                    let mut branch_deleted = false;
                    let mut backup_ref: Option<String> = None;
                    let mut note: Option<String> = None;

                    if remove_worktrees {
                        let mut safe_to_delete_branch = true;
                        if let Err(moved) = crate::engine::GitWriter::landed_branch_unmoved(
                            &repo,
                            branch,
                            &landed.source_oid,
                        ) {
                            note = Some(moved.into_message());
                            safe_to_delete_branch = false;
                        }
                        if let Some(wt_path) = lane
                            .worktree_path
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| safe_to_delete_branch && !s.is_empty())
                        {
                            if let Some(hold) = crate::engine::worktree::agent_hold(
                                &a.repo_path,
                                wt_path,
                                Some(branch),
                                true,
                            ) {
                                note = Some(hold);
                                safe_to_delete_branch = false;
                            } else {
                                let clean = crate::engine::worktree::user_changed_paths(wt_path)
                                    .map(|(dirty, truncated)| dirty.is_empty() && !truncated)
                                    .unwrap_or(false);
                                if !clean {
                                    note = Some(
                                        "Worktree has uncommitted changes or could not be checked; kept."
                                            .to_string(),
                                    );
                                    safe_to_delete_branch = false;
                                } else {
                                    let rm_argv = crate::engine::worktree::remove_worktree_argv(
                                        wt_path, false,
                                    );
                                    let rm_refs: Vec<&str> =
                                        rm_argv.iter().map(String::as_str).collect();
                                    match crate::harness::guard_command(&a.repo_path, &rm_refs) {
                                        Ok(_) => match crate::engine::worktree::remove_worktree(
                                            &a.repo_path,
                                            wt_path,
                                            false,
                                        ) {
                                            Ok(_) => worktree_removed = true,
                                            Err(err) => {
                                                note = Some(err.into_message());
                                                safe_to_delete_branch = false;
                                            }
                                        },
                                        Err(err) => {
                                            note = Some(err);
                                            safe_to_delete_branch = false;
                                        }
                                    }
                                }
                            }
                        }

                        if safe_to_delete_branch {
                            match crate::engine::worktree::check_branch_locked_in(&repo, branch) {
                                Ok(Some(reason)) => {
                                    note = Some(format!("branch kept: {reason}"));
                                }
                                Err(err) => {
                                    note = Some(format!(
                                        "branch kept: could not read locked branches: {}",
                                        err.into_message()
                                    ));
                                }
                                Ok(None) => {
                                    match crate::engine::worktree::create_branch_backup_ref(
                                        &repo,
                                        branch,
                                        &landed.source_oid,
                                    ) {
                                        Ok(ref_name) => {
                                            backup_ref = Some(ref_name);
                                            let deleted = crate::harness::guard_command(
                                                &a.repo_path,
                                                &["git", "branch", "-D", branch],
                                            )
                                            .map_err(CommandError::plain)
                                            .and_then(|_| {
                                                crate::engine::GitWriter::delete_landed_branch(
                                                    &a.repo_path,
                                                    branch,
                                                    true,
                                                    &landed.source_oid,
                                                )
                                            });
                                            match deleted {
                                                Ok(later) => {
                                                    branch_deleted = true;
                                                    note = later;
                                                }
                                                Err(why) => {
                                                    note = Some(format!(
                                                        "branch kept: {}",
                                                        why.into_message()
                                                    ));
                                                }
                                            }
                                        }
                                        Err(err) => {
                                            note = Some(format!(
                                                "branch kept: backup ref failed: {}",
                                                err.into_message()
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }

                    json!({
                        "branch": branch,
                        "status": if landed.already_landed { "already_landed" } else { "landed" },
                        "source_oid": landed.source_oid,
                        "landed_oid": landed.landed_oid,
                        "already_landed": landed.already_landed,
                        "reverted_by": Value::Null,
                        "worktree_removed": worktree_removed,
                        "branch_deleted": branch_deleted,
                        "backup_ref": backup_ref,
                        "conflict_paths": [],
                        "error": note,
                    })
                }
                Err(crate::engine::land_queue::LandError::Conflict { message, paths, .. }) => {
                    json!({
                        "branch": branch,
                        "status": "conflict",
                        "source_oid": lane.source_oid,
                        "landed_oid": Value::Null,
                        "already_landed": false,
                        "reverted_by": Value::Null,
                        "worktree_removed": false,
                        "branch_deleted": false,
                        "backup_ref": Value::Null,
                        "conflict_paths": paths,
                        "error": message,
                    })
                }
                Err(err) => {
                    let status = match &err {
                        crate::engine::land_queue::LandError::Held { .. } => "held",
                        crate::engine::land_queue::LandError::CommitHooks { .. } => {
                            "hooks_rejected"
                        }
                        crate::engine::land_queue::LandError::CasExhausted { .. } => {
                            "cas_exhausted"
                        }
                        crate::engine::land_queue::LandError::PermissionDenied { .. } => {
                            "permission_denied"
                        }
                        crate::engine::land_queue::LandError::InvalidArgument { .. } => {
                            "invalid_argument"
                        }
                        crate::engine::land_queue::LandError::Rejected { .. } => "rejected",
                        crate::engine::land_queue::LandError::Canceled => "canceled",
                        _ => "failed",
                    };
                    json!({
                        "branch": branch,
                        "status": status,
                        "source_oid": lane.source_oid,
                        "landed_oid": Value::Null,
                        "already_landed": false,
                        "reverted_by": Value::Null,
                        "worktree_removed": false,
                        "branch_deleted": false,
                        "backup_ref": Value::Null,
                        "conflict_paths": [],
                        "error": err.to_string(),
                    })
                }
            };
            if let Some(obj) = entry.as_object_mut() {
                obj.insert("plan_batch_index".to_string(), json!(plan_meta.batch_index));
                obj.insert(
                    "plan_degraded_reason".to_string(),
                    json!(plan_meta.degraded_reason),
                );
            }
            outcomes[idx] = Some(entry);
        }
    }

    let final_outcomes: Vec<Value> = outcomes.into_iter().flatten().collect();
    let landed_count = final_outcomes
        .iter()
        .filter(|o| matches!(o["status"].as_str(), Some("landed" | "already_landed")))
        .count();
    let failed_count = final_outcomes.len().saturating_sub(landed_count);
    let after_oid =
        crate::engine::git_cli::git_text(&repo, &["rev-parse", "--verify", &target_ref])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

    Ok(json!({
        "ok": failed_count == 0,
        "target_branch": target,
        "before_oid": before_oid,
        "after_oid": after_oid,
        "landed_count": landed_count,
        "failed_count": failed_count,
        "plan_applied": plan_applied,
        "plan_degraded_reason": plan_degraded_reason,
        "outcomes": final_outcomes,
    }))
}

fn handle_merge_queue_plan(a: MergeQueuePlanArgs) -> Result<Value, String> {
    let external_conflicts = a
        .external_conflicts
        .unwrap_or_default()
        .into_iter()
        .map(|pair| devmap_query::ExternalConflictPair {
            target_a: pair.target_a,
            target_b: pair.target_b,
            source: pair
                .source
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("git_merge_tree")
                .to_string(),
            paths: pair.paths.unwrap_or_default(),
        })
        .collect();

    let report = crate::engine::land_queue::plan_merge_queue_report(
        &a.repo_path,
        a.target_branch.as_deref(),
        &a.targets,
        external_conflicts,
        a.budget_ms,
    )
    .map_err(CommandError::into_message)?;
    serde_json::to_value(report).map_err(|e| e.to_string())
}

fn handle_land_proposals(a: LandProposalsArgs) -> Result<Value, String> {
    use crate::engine::land_proposals as lp;
    crate::repository_trust::require(std::path::Path::new(&a.repo_path))
        .map_err(CommandError::into_message)?;
    let repo =
        crate::engine::git_cli::validate_repo(&a.repo_path).map_err(CommandError::into_message)?;

    match a.action.as_str() {
        "list" => {
            let report = lp::list_proposals_report(&repo, a.branch.as_deref())
                .map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "action": "list",
                "repo_path": a.repo_path,
                "proposals": report.proposals,
                "total": report.proposals.len(),
                "malformed_refs": report.skipped,
            }))
        }
        "read" => {
            let pkg = if let Some(ref ref_name) = a.ref_name {
                lp::read_proposal_by_ref(&repo, ref_name).map_err(CommandError::into_message)?
            } else {
                let branch = a
                    .branch
                    .as_deref()
                    .ok_or("action 'read' requires ref_name or both branch and source_oid")?;
                let oid = a
                    .source_oid
                    .as_deref()
                    .ok_or("action 'read' requires ref_name or both branch and source_oid")?;
                lp::read_proposal(&repo, branch, oid).map_err(CommandError::into_message)?
            };
            let include_blobs = a.include_blobs.unwrap_or(false);
            let proposal_json = pkg.map(|p| {
                let files: Vec<Value> = p
                    .files
                    .iter()
                    .map(|f| {
                        let mut entry = json!({
                            "path": f.path,
                            "mode": f.mode,
                            "blob_oid": f.blob_oid,
                            "size_bytes": f.bytes.len(),
                        });
                        if include_blobs {
                            const BLOB_PREVIEW_CAP: usize = 32 * 1024;
                            let truncated = f.bytes.len() > BLOB_PREVIEW_CAP;
                            let slice = &f.bytes[..f.bytes.len().min(BLOB_PREVIEW_CAP)];
                            entry["content"] = json!(String::from_utf8_lossy(slice));
                            entry["truncated"] = json!(truncated);
                        }
                        entry
                    })
                    .collect();
                json!({
                    "summary": p.summary,
                    "files": files,
                })
            });
            Ok(json!({
                "ok": true,
                "action": "read",
                "repo_path": a.repo_path,
                "proposal": proposal_json,
            }))
        }
        "decide" => {
            let candidate = a
                .candidate_tree_oid
                .as_deref()
                .ok_or("action 'decide' requires candidate_tree_oid")?;
            let origin = a.origin.as_deref().unwrap_or("model");
            let dummy_key = lp::ConflictFileKey::new(
                "proposal",
                "0".repeat(40),
                "0".repeat(40),
                "0".repeat(40),
                "100644",
                "100644",
                "100644",
            );
            let verdict = if a.held.unwrap_or(false) {
                let mut v = lp::FileResolutionVerdict::proposed_by_model(dummy_key, None, None);
                v.hold_reason = Some("held for manual review".to_string());
                v
            } else if matches!(origin, "human" | "cache") {
                lp::FileResolutionVerdict::resolved_by_rule(dummy_key, None, None)
            } else {
                lp::FileResolutionVerdict::proposed_by_model(dummy_key, None, None)
            };
            let answer = lp::LandAnswer {
                files: vec![verdict],
            };
            let decision = lp::decide_land(&lp::LandDecisionInput {
                answer: Some(&answer),
                candidate_tree_oid: candidate,
                verified_tree_oid: a.verified_tree_oid.as_deref(),
                verify_required: !a.policy_allows_auto_land.unwrap_or(false),
            });
            Ok(json!({
                "ok": true,
                "action": "decide",
                "repo_path": a.repo_path,
                "decision": {
                    "allowed": decision.allowed,
                    "proposes": decision.proposes,
                    "reason": decision.reason_message(),
                }
            }))
        }
        "drop" => {
            let exact_ref = if let Some(ref ref_name) = a.ref_name {
                lp::validate_proposal_ref(ref_name).map_err(CommandError::into_message)?;
                ref_name.clone()
            } else {
                let branch = a
                    .branch
                    .as_deref()
                    .ok_or("action 'drop' requires ref_name or both branch and source_oid")?;
                let oid = a
                    .source_oid
                    .as_deref()
                    .ok_or("action 'drop' requires ref_name or both branch and source_oid")?;
                lp::proposal_ref_name(branch, oid).map_err(CommandError::into_message)?
            };
            crate::harness::guard_command(&a.repo_path, &["git", "update-ref", "-d", &exact_ref])?;
            let dropped =
                lp::drop_proposal_by_ref(&repo, &exact_ref).map_err(CommandError::into_message)?;
            Ok(json!({
                "ok": true,
                "action": "drop",
                "repo_path": a.repo_path,
                "dropped": dropped,
            }))
        }
        "land" => {
            use crate::diff::conflict_session::{
                build_proposal_tree_for_landing, BuildProposalTreeRequest, ConflictFileChoice,
                ProposalFileResolution, ProposalResolutionChoice,
            };
            use crate::engine::land_queue::{
                global_land_queue, LandError, ResolvedProposalLandRequest,
            };
            use std::collections::HashMap;

            let target_branch = a
                .target_branch
                .as_deref()
                .or(a.branch.as_deref())
                .map(str::trim)
                .filter(|b| !b.is_empty())
                .ok_or("action 'land' requires target_branch (or branch)")?
                .strip_prefix("refs/heads/")
                .unwrap_or_else(|| {
                    a.target_branch
                        .as_deref()
                        .or(a.branch.as_deref())
                        .unwrap_or_default()
                        .trim()
                })
                .to_string();

            let exact_ref = if let Some(ref ref_name) = a.ref_name {
                lp::validate_proposal_ref(ref_name).map_err(CommandError::into_message)?;
                ref_name.clone()
            } else {
                let oid = a
                    .source_oid
                    .as_deref()
                    .ok_or("action 'land' requires ref_name or source_oid")?;
                lp::proposal_ref_name(&target_branch, oid).map_err(CommandError::into_message)?
            };

            let target_ref = format!("refs/heads/{target_branch}");
            crate::harness::guard_command(&a.repo_path, &["git", "update-ref", &target_ref])?;

            let pkg = lp::read_proposal_by_ref(&repo, &exact_ref)
                .map_err(CommandError::into_message)?
                .ok_or_else(|| format!("proposal ref {exact_ref} does not exist"))?;

            let resolution_args = a.resolutions.unwrap_or_default();
            if resolution_args.is_empty() {
                return Err(
                    "action 'land' requires per-file resolutions; tree_oid only checks the tree they build".to_string(),
                );
            }

            let mut parsed_resolutions = Vec::with_capacity(resolution_args.len());
            let mut choice_by_path: HashMap<String, (&str, Option<String>)> =
                HashMap::with_capacity(resolution_args.len());
            for item in &resolution_args {
                let choice = match item.choice.as_str() {
                    "accept_proposal" => ProposalResolutionChoice::AcceptProposal,
                    "ours" => ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Ours),
                    "theirs" => ProposalResolutionChoice::SessionChoice(ConflictFileChoice::Theirs),
                    other => {
                        return Err(format!("unsupported proposal resolution choice {other:?}"))
                    }
                };
                choice_by_path.insert(
                    item.file_path.clone(),
                    (item.choice.as_str(), item.hold_reason.clone()),
                );
                parsed_resolutions.push(ProposalFileResolution {
                    file_path: item.file_path.clone(),
                    revision: item.revision.clone(),
                    choice,
                });
            }

            let built = build_proposal_tree_for_landing(
                &a.repo_path,
                &BuildProposalTreeRequest {
                    proposal_ref: exact_ref.clone(),
                    expected_proposal_commit_oid: a.expected_proposal_commit_oid.clone(),
                    target_tip_oid: a.expected_target_tip_oid.clone(),
                    resolutions: parsed_resolutions,
                },
                a.tree_oid.as_deref(),
            )
            .map_err(CommandError::into_message)?;

            let global_held = a.held.unwrap_or(false);
            let mut verdicts: Vec<lp::FileResolutionVerdict> = built
                .keys
                .into_iter()
                .map(|key| {
                    let entry = choice_by_path.get(&key.path);
                    let hold = entry
                        .and_then(|(_, h)| h.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(reason) = hold {
                        lp::FileResolutionVerdict::held(
                            key,
                            lp::ResolutionOrigin::Model,
                            reason.to_string(),
                        )
                    } else if global_held {
                        lp::FileResolutionVerdict::held(
                            key,
                            lp::ResolutionOrigin::Model,
                            "held for manual review",
                        )
                    } else if matches!(entry.map(|(c, _)| *c), Some("ours" | "theirs")) {
                        lp::FileResolutionVerdict::resolved_by_rule(key, None, None)
                    } else {
                        lp::FileResolutionVerdict::proposed_by_model(key, None, None)
                    }
                })
                .collect();
            if verdicts.is_empty() {
                let dummy_key = lp::ConflictFileKey::new(
                    "proposal",
                    "0".repeat(40),
                    "0".repeat(40),
                    "0".repeat(40),
                    "100644",
                    "100644",
                    "100644",
                );
                let v = if global_held {
                    lp::FileResolutionVerdict::held(
                        dummy_key,
                        lp::ResolutionOrigin::Model,
                        "held for manual review",
                    )
                } else {
                    lp::FileResolutionVerdict::proposed_by_model(dummy_key, None, None)
                };
                verdicts.push(v);
            }

            let resolver = a
                .resolver
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    (!pkg.summary.resolver.trim().is_empty()).then(|| pkg.summary.resolver.clone())
                })
                .unwrap_or_else(|| "waylode-mcp".to_string());
            let requested_by = a
                .requested_by
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    (!pkg.summary.requested_by.trim().is_empty())
                        .then(|| pkg.summary.requested_by.clone())
                })
                .unwrap_or_else(|| "mcp-agent".to_string());

            match global_land_queue().land_resolved_proposal(ResolvedProposalLandRequest {
                repo,
                proposal_ref: exact_ref,
                target_branch,
                expected_proposal_commit_oid: a.expected_proposal_commit_oid,
                expected_target_tip_oid: built.target_tip_oid,
                tree_oid: built.tree_oid,
                answer: lp::LandAnswer { files: verdicts },
                resolver,
                requested_by,
                commit_message: a.commit_message,
                session: None,
                resolver_session: None,
                cancel: None,
            }) {
                Ok(outcome) => Ok(json!({
                    "ok": true,
                    "action": "land",
                    "repo_path": a.repo_path,
                    "landed": outcome,
                    "decision": {
                        "allowed": true,
                        "proposes": outcome.proposes,
                        "reason": null,
                    },
                    "error": null,
                })),
                Err(
                    err @ (LandError::Rejected { .. }
                    | LandError::CasExhausted { .. }
                    | LandError::Held { .. }
                    | LandError::Failed { .. }),
                ) => {
                    let msg = err.to_string();
                    Ok(json!({
                        "ok": false,
                        "action": "land",
                        "repo_path": a.repo_path,
                        "landed": null,
                        "decision": {
                            "allowed": false,
                            "proposes": true,
                            "reason": msg,
                        },
                        "error": msg,
                    }))
                }
                Err(err) => Err(err.to_string()),
            }
        }
        other => Err(format!("unsupported land_proposals action {other:?}")),
    }
}

fn handle_stack_info(a: StackInfoArgs) -> Result<Value, String> {
    // Owner decision (2026-11-30): a stack read answers for an inert
    // repository. Everything below is a Git read (`list_branches`, the commit
    // history, the config list: each admits `require_git_safe`) or the bounded
    // plain read of `<common>/gitpulse/stacks.json`, which refuses a symlink or
    // non-regular file and creates nothing. `waylode_stack_restack` reads
    // too, but was not part of that decision and still needs the approval.
    let repo = crate::engine::git_cli::validate_repo_git_safe(&a.repo_path)
        .map_err(CommandError::into_message)?;
    let branches = crate::engine::GitReader::list_branches(&a.repo_path)
        .map_err(CommandError::into_message)?;
    let locals: Vec<_> = branches.iter().filter(|b| !b.is_remote).collect();
    let default_branch = locals
        .iter()
        .find(|b| b.is_default)
        .or_else(|| locals.iter().find(|b| b.is_current))
        .map(|b| b.name.clone())
        .unwrap_or_else(|| "main".to_string());

    let mut branch_tips = std::collections::HashMap::new();
    for b in &locals {
        branch_tips.insert(b.name.clone(), b.tip_commit_id.clone());
    }
    let raw_commits =
        crate::engine::GitReader::read_commit_history(&a.repo_path, 500, None).unwrap_or_default();
    let mut commit_parents = std::collections::HashMap::new();
    for c in raw_commits {
        commit_parents.insert(c.id, c.parent_ids);
    }

    let mut persisted_meta = crate::engine::git_reader::config_snapshot(&repo)
        .map(|cfg| crate::stack::parse_stack_metadata_from_config(&cfg))
        .unwrap_or_default();
    if let Ok(json_meta) = crate::engine::GitWriter::read_stack_metadata(&repo) {
        persisted_meta.extend(json_meta);
    }

    let mut nodes = crate::stack::StackTreeEngine::build_stack_hierarchy_with_metadata(
        &branch_tips,
        &commit_parents,
        &default_branch,
        &persisted_meta,
    );

    if let Some(filter_branch) = a.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let mut keep: std::collections::HashSet<String> = std::collections::HashSet::new();
        keep.insert(filter_branch.to_string());
        for ancestor in
            crate::stack::StackTreeEngine::get_ancestry_breadcrumbs(&nodes, filter_branch)
                .breadcrumb_chain
        {
            keep.insert(ancestor);
        }
        // Include descendants of filter_branch as well.
        let mut changed = true;
        while changed {
            changed = false;
            for node in &nodes {
                if !keep.contains(&node.branch_name)
                    && node
                        .parent_branch_name
                        .as_deref()
                        .is_some_and(|p| keep.contains(p))
                {
                    keep.insert(node.branch_name.clone());
                    changed = true;
                }
            }
        }
        nodes.retain(|n| keep.contains(&n.branch_name));
    }

    let total_branches = locals.len();
    Ok(json!({
        "ok": true,
        "repo_path": a.repo_path,
        "default_branch": default_branch,
        "total_branches": total_branches,
        "truncated": false,
        "nodes": nodes,
    }))
}

/// Answers with what the Restack button would do. An agent does not rewrite
/// branches here: the person decides and presses the button. It is read-only, and
/// needs the repository approved as it did when it wrote.
fn handle_stack_restack(a: StackRestackArgs) -> Result<Value, String> {
    crate::repository_trust::require(std::path::Path::new(&a.repo_path))
        .map_err(CommandError::into_message)?;
    let repo =
        crate::engine::git_cli::validate_repo(&a.repo_path).map_err(CommandError::into_message)?;
    crate::engine::git_writer::validate_ref_name(&a.branch).map_err(CommandError::into_message)?;
    crate::engine::git_writer::validate_ref_name(&a.onto).map_err(CommandError::into_message)?;
    let upstream = crate::engine::GitWriter::prepare_restack(
        &repo,
        &a.branch,
        &a.onto,
        a.fork_point.as_deref(),
    )
    .map_err(CommandError::into_message)?;
    let plan = crate::engine::stack_restack::plan(&repo, &a.branch, &a.onto, &upstream)
        .map_err(CommandError::into_message)?;
    let output = if plan.moves.is_empty() {
        format!("Nothing to do: '{}' is already on '{}'.", a.branch, a.onto)
    } else {
        format!(
            "Nothing was changed. This is what restacking would do. The person can run it with \
             the Restack button on '{}' in Waylode's Stack view; it checks again whether every \
             branch may move.",
            a.branch
        )
    };
    Ok(json!({
        "ok": true,
        "repo_path": a.repo_path,
        "branch": a.branch,
        "onto": a.onto,
        "upstream": upstream,
        "changed": false,
        "would_move": plan.moves,
        "left_out": plan.left_out,
        "warnings": plan.warnings,
        "output": output,
    }))
}

fn handle_checkpoint_restore(a: CheckpointRestoreArgs) -> Result<Value, String> {
    crate::repository_trust::require(std::path::Path::new(&a.repo_path))
        .map_err(CommandError::into_message)?;

    if a.list_op_snapshots.unwrap_or(false) {
        let list = crate::engine::GitWriter::list_op_snapshots(&a.repo_path, 25)
            .map_err(CommandError::into_message)?;
        return Ok(json!({
            "ok": true,
            "repo_path": a.repo_path,
            "mode": "op_snapshot_list",
            "restore": Value::Null,
            "op_snapshots": list.entries,
            "op_undo": Value::Null,
        }));
    }

    if let Some(op_ref) = a
        .op_snapshot_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let seq_str = op_ref.strip_prefix("refs/gitpulse/ops/").unwrap_or(op_ref);
        let seq: u64 = seq_str
            .parse()
            .map_err(|_| format!("invalid op_snapshot_ref {op_ref:?}: expected refs/gitpulse/ops/<seq> or numeric seq"))?;
        let mut plan = crate::engine::GitWriter::prepare_op_undo(&a.repo_path, seq)
            .map_err(CommandError::into_message)?;
        plan.confirm_dirty = a.force.unwrap_or(false);
        let repo_for_gate = a.repo_path.clone();
        let outcome = crate::engine::GitWriter::undo_op_snapshot_with_gate(
            &a.repo_path,
            &plan,
            &mut |argv| {
                crate::harness::guard_argv(&repo_for_gate, argv)
                    .map(|_| ())
                    .map_err(CommandError::plain)
            },
        )
        .map_err(CommandError::into_message)?;
        return Ok(json!({
            "ok": true,
            "repo_path": a.repo_path,
            "mode": "op_snapshot_undo",
            "restore": Value::Null,
            "op_snapshots": Value::Null,
            "op_undo": outcome,
        }));
    }

    let Some(raw_cp) = a
        .checkpoint_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(
            "pass one of checkpoint_ref, op_snapshot_ref, or list_op_snapshots: true".to_string(),
        );
    };
    let wt_path = a.worktree_path.as_deref().unwrap_or(&a.repo_path);
    let full_ref = if raw_cp.starts_with("refs/gitpulse/turns/") {
        raw_cp.to_string()
    } else {
        let listed = crate::engine::turn_checkpoint::list_turn_checkpoints(wt_path, 200)?;
        let entry = listed
            .entries
            .into_iter()
            .find(|e| e.id == raw_cp)
            .ok_or_else(|| {
                format!("turn checkpoint {raw_cp:?} was not found for worktree {wt_path}")
            })?;
        format!("refs/gitpulse/turns/{}/{}", listed.key, entry.id)
    };

    crate::harness::guard_command(wt_path, &["git", "read-tree", "--reset", "-u", &full_ref])?;
    let restored = crate::engine::turn_checkpoint::restore_turn_checkpoint(
        std::path::Path::new(&a.repo_path),
        std::path::Path::new(wt_path),
        &full_ref,
        a.force.unwrap_or(false),
    )
    .map_err(crate::ipc_error::CommandError::into_message)?;
    Ok(json!({
        "ok": true,
        "repo_path": a.repo_path,
        "mode": "turn_checkpoint_restore",
        "restore": restored,
        "op_snapshots": Value::Null,
        "op_undo": Value::Null,
    }))
}

/// The text of a failed commit. A secret-scan refusal leaves the index as it was
/// staged, so it also says how to get out: a retry without the file meets the same
/// refusal. Only fixed text is added, never anything from the scanned content.
fn commit_refusal_message(error: CommandError) -> String {
    let blocked = error.kind() == crate::ipc_error::IpcErrorKind::SecretScanBlocked;
    let mut message = error.into_message();
    if blocked {
        message.push_str(
            "\nEverything staged for this commit is still staged. Any path named above must be unstaged before retrying, for example with `git restore --staged -- <path>`; leaving it out of `paths` is not enough.",
        );
    }
    message
}

fn handle_worktree_commit(a: WorktreeCommitArgs) -> Result<Value, String> {
    crate::repository_trust::require(std::path::Path::new(&a.repo_path))
        .map_err(CommandError::into_message)?;
    let target_arg = a.worktree_path.as_deref().unwrap_or(&a.repo_path);
    let family = crate::engine::worktree::resolve_worktree_family(&a.repo_path, target_arg)
        .map_err(CommandError::into_message)?;
    let wt_str = family
        .worktree
        .to_str()
        .ok_or_else(|| "worktree path is not valid UTF-8".to_string())?;

    let stage_all = a.stage_all.unwrap_or(false);
    let amend = a.amend.unwrap_or(false);
    if stage_all && a.paths.is_some() {
        return Err("pass either paths or stage_all: true, not both".to_string());
    }
    if a.allow_secrets.unwrap_or(false) {
        return Err(
            "secret_override_refused: secret-scan overrides require explicit human confirmation in the Waylode desktop UI and cannot be bypassed over MCP"
                .to_string(),
        );
    }
    let secret_policy = crate::engine::git_writer::SecretPolicy::Enforce;
    let session_ctx = a
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(
            |session_id| crate::engine::git_writer::CommitSessionContext {
                session_id: session_id.to_string(),
                actor_kind: a
                    .actor_kind
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("agent")
                    .to_string(),
                transcript_path: a.transcript_path.clone(),
                summary: a.summary.clone(),
            },
        );

    let output = if stage_all && !amend {
        crate::harness::guard_command(wt_str, &["git", "add", "--all"])?;
        crate::harness::guard_command(wt_str, &["git", "commit", "-m", &a.message])?;
        crate::engine::GitWriter::quick_commit_with_session(
            wt_str,
            &a.message,
            secret_policy,
            false,
            session_ctx.as_ref(),
        )
        .map_err(commit_refusal_message)?
    } else {
        if stage_all {
            crate::harness::guard_command(wt_str, &["git", "add", "--all"])?;
            crate::engine::git_cli::git_text(&family.worktree, &["add", "--all"])
                .map_err(CommandError::into_message)?;
        } else if let Some(ref paths) = a.paths {
            if !paths.is_empty() {
                let outcomes =
                    crate::engine::GitWriter::stage_files_attributed_with(wt_str, paths, |argv| {
                        crate::harness::guard_command(wt_str, argv).map_err(CommandError::from)
                    });
                for (path, outcome) in paths.iter().zip(outcomes) {
                    if let Err(err) = outcome {
                        return Err(format!("failed to stage {path:?}: {}", err.into_message()));
                    }
                }
            }
        }
        let mut commit_argv = vec!["git", "commit", "-m", &a.message];
        if amend {
            commit_argv.push("--amend");
        }
        crate::harness::guard_command(wt_str, &commit_argv)?;
        crate::engine::GitWriter::commit_with_session(
            wt_str,
            &a.message,
            amend,
            secret_policy,
            false,
            session_ctx.as_ref(),
        )
        .map_err(commit_refusal_message)?
    };

    let commit_sha = crate::engine::git_cli::git_text(&family.worktree, &["rev-parse", "HEAD"])
        .map_err(CommandError::into_message)?
        .trim()
        .to_string();
    let staged_paths: Vec<String> = crate::engine::git_cli::git_text(
        &family.worktree,
        &[
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "-r",
            &commit_sha,
        ],
    )
    .ok()
    .map(|raw| {
        raw.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    })
    .unwrap_or_default();

    Ok(json!({
        "ok": true,
        "repo_path": a.repo_path,
        "worktree_path": wt_str,
        "commit_sha": commit_sha,
        "staged_paths": staged_paths,
        "output": output,
    }))
}

fn missing_meta(id: Value, field: &str) -> JsonRpcResponse {
    err(
        id,
        -32602,
        format!("Invalid params: missing _meta.{field}"),
        None,
    )
}

fn invalid_params(id: Value, message: impl Into<String>) -> JsonRpcResponse {
    err(id, -32602, message, None)
}

/// A request that cleared every header check and is ready to be executed.
///
/// The split exists so the transport can run the *body* of a request off the
/// read loop while the *header* work — era latching, version and capability
/// checks — stays strictly ordered on it. Header work is a few field reads;
/// the body can spawn three hundred git processes.
#[derive(Debug)]
pub struct Ready {
    id: Value,
    modern: bool,
    method: String,
    params: Value,
}

impl Ready {
    pub fn method(&self) -> &str {
        &self.method
    }

    /// The JSON-RPC id this request must be answered with.
    pub fn id(&self) -> &Value {
        &self.id
    }

    /// The answer to send when this request outlives its deadline.
    ///
    /// `-32603` rather than a code of our own: the spec reserves `-32000` to
    /// `-32099` for itself and says new codes **SHOULD** be allocated outside
    /// the JSON-RPC reserved range, and a bespoke code no client recognises is
    /// worse than the standard "the server could not complete this".
    pub fn timed_out(&self, budget: std::time::Duration) -> JsonRpcResponse {
        err(
            self.id.clone(),
            -32603,
            format!(
                "{} exceeded the {} ms server budget and the client stopped waiting; the work is not cancelled and may still finish, so a write's outcome is unknown. Read the state back before retrying",
                self.method,
                budget.as_millis()
            ),
            Some(json!({
                "method": self.method,
                "timeoutMs": budget.as_millis() as u64,
                "outcomeUnknown": true,
            })),
        )
    }

    /// The answer to send when running this request panicked.
    ///
    /// A panic used to take the whole process with it, which a client sees as a
    /// dead server rather than a failed call.
    pub fn panicked(&self) -> JsonRpcResponse {
        err(
            self.id.clone(),
            -32603,
            format!("{} panicked; the server is still running", self.method),
            Some(json!({ "method": self.method })),
        )
    }

    /// The answer to send when no thread could be started to run this request.
    /// The request never ran, so the client may retry it.
    pub fn unstarted(&self) -> JsonRpcResponse {
        err(
            self.id.clone(),
            -32603,
            format!(
                "{} did not run: the server could not start a thread for it; retry",
                self.method
            ),
            Some(json!({ "method": self.method, "ran": false })),
        )
    }
}

/// What [`accept`] decided about a message.
#[derive(Debug)]
pub enum Accepted {
    /// A notification: JSON-RPC forbids a response.
    Silent,
    /// Answered from the header alone — a protocol error, or `initialize`.
    Answered(JsonRpcResponse),
    /// Cleared for execution by [`run`].
    Ready(Ready),
}

/// Answers one request, or `None` when the message was a notification.
///
/// Equivalent to [`accept`] followed by [`run`]; the transport uses the two
/// halves separately so it can bound and isolate the second.
pub fn process_request(req: JsonRpcRequest, era: &mut Era) -> Option<JsonRpcResponse> {
    match accept(req, era) {
        Accepted::Silent => None,
        Accepted::Answered(response) => Some(response),
        Accepted::Ready(ready) => Some(run(ready)),
    }
}

/// Header checks: JSON-RPC well-formedness, era latching, version and
/// capability negotiation. Cheap, ordered, and never touches the filesystem.
pub fn accept(req: JsonRpcRequest, era: &mut Era) -> Accepted {
    let Some(id) = req.id.clone() else {
        return Accepted::Silent;
    };

    // JSON-RPC 2.0 is the only version MCP speaks, and an `id` of `null` is
    // explicitly forbidden ("Unlike base JSON-RPC, the ID MUST NOT be null").
    // Neither was checked before; a `"jsonrpc": "1.0"` message was served as if
    // it were well formed.
    if req.jsonrpc != "2.0" {
        return Accepted::Answered(err(
            id,
            -32600,
            format!(
                "Invalid Request: jsonrpc must be \"2.0\", got {:?}",
                req.jsonrpc
            ),
            None,
        ));
    }
    if id.is_null() {
        return Accepted::Answered(err(
            Value::Null,
            -32600,
            "Invalid Request: id must not be null",
            None,
        ));
    }
    if !(id.is_string() || id.is_number()) {
        return Accepted::Answered(err(
            Value::Null,
            -32600,
            "Invalid Request: id must be a string or a number",
            None,
        ));
    }

    match mcp_negotiation::decide_request(&req.method, Some(&req.params)) {
        Err(e) => Accepted::Answered(err(
            id,
            i32::try_from(e.code).unwrap_or(-32603),
            e.message,
            e.data,
        )),
        Ok(mcp_negotiation::RequestDecision::Initialize { protocol_version }) => {
            *era = Era::Legacy;
            Accepted::Answered(ok(
                id,
                json!({
                    "protocolVersion": protocol_version,
                    "capabilities": capabilities(),
                    "serverInfo": server_info()
                }),
            ))
        }
        Ok(mcp_negotiation::RequestDecision::Discover { era: req_era }) => {
            let modern = req_era == mcp_negotiation::ProtocolEra::Modern;
            if modern {
                *era = Era::Modern;
            }
            Accepted::Ready(Ready {
                id,
                modern: modern || *era == Era::Modern,
                method: req.method,
                params: req.params,
            })
        }
        Ok(mcp_negotiation::RequestDecision::Dispatch {
            era: mcp_negotiation::ProtocolEra::Modern,
        }) => {
            *era = Era::Modern;
            Accepted::Ready(Ready {
                id,
                modern: true,
                method: req.method,
                params: req.params,
            })
        }
        Ok(mcp_negotiation::RequestDecision::Dispatch {
            era: mcp_negotiation::ProtocolEra::Handshake,
        }) => {
            if *era != Era::Legacy && req.method != "notifications/initialized" {
                // Modern clients must send _meta on every request. A dual-era process
                // that already answered initialize may receive legacy calls without it.
                return Accepted::Answered(missing_meta(
                    id,
                    mcp_negotiation::META_PROTOCOL_VERSION,
                ));
            }
            Accepted::Ready(Ready {
                id,
                modern: *era == Era::Modern,
                method: req.method,
                params: req.params,
            })
        }
    }
}

/// Execute an accepted request. This is the half that reads git and SQLite, so
/// the transport runs it under a deadline and a panic guard.
pub fn run(ready: Ready) -> JsonRpcResponse {
    let Ready {
        id,
        modern,
        method,
        params,
    } = ready;
    let params = &params;

    let paged = |key: &str, items: Vec<Value>, list: &'static str, ttl: u64| {
        list_result(modern, key, items, params, list, ttl)
    };

    match method.as_str() {
        "server/discover" => ok(id, discover_result(modern)),
        "notifications/initialized" => ok(id, envelope(modern, json!({}))),
        "ping" => ok(id, envelope(modern, json!({}))),
        "tools/list" => match paged("tools", tools(), "tools", TOOLS_TTL_MS) {
            Ok(result) => ok(id, result),
            Err(error) => invalid_params(id, error.message()),
        },
        "resources/list" => match paged("resources", resources::list(), "resources", LIST_TTL_MS) {
            Ok(result) => ok(id, result),
            Err(error) => invalid_params(id, error.message()),
        },
        "resources/templates/list" => match paged(
            "resourceTemplates",
            resources::templates(),
            "resources:templates",
            LIST_TTL_MS,
        ) {
            Ok(result) => ok(id, result),
            Err(error) => invalid_params(id, error.message()),
        },
        "prompts/list" => match paged("prompts", prompts::list(), "prompts", LIST_TTL_MS) {
            Ok(result) => ok(id, result),
            Err(error) => invalid_params(id, error.message()),
        },
        "resources/read" => match params.get("uri").and_then(Value::as_str) {
            None => invalid_params(id, "Invalid params: uri must be a string"),
            Some(target) if target.len() > MAX_URI_BYTES => invalid_params(
                id,
                format!(
                    "Invalid params: uri is {} bytes; the limit is {MAX_URI_BYTES}",
                    target.len()
                ),
            ),
            Some(target) => match resources::read(target) {
                Ok(contents) => ok(id, envelope(modern, json!({ "contents": contents }))),
                // A URI this server does not address is the caller's to fix; a
                // backend that broke is not. Collapsing them into one code
                // would send a client to rewrite a URI that was correct.
                Err(resources::ReadError::NotFound(message)) => {
                    err(id, -32602, message, Some(json!({ "uri": target })))
                }
                Err(resources::ReadError::Internal(message)) => {
                    err(id, -32603, message, Some(json!({ "uri": target })))
                }
            },
        },
        "prompts/get" => match params.get("name").and_then(Value::as_str) {
            None => invalid_params(id, "Invalid params: name must be a string"),
            Some(name) => {
                let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
                match prompts::get(name, &arguments) {
                    Ok(result) => ok(id, envelope(modern, result)),
                    Err(error) => invalid_params(id, error.message()),
                }
            }
        },
        "completion/complete" => match complete::complete(params) {
            Ok(result) => ok(id, envelope(modern, result)),
            Err(error) => invalid_params(id, error.message()),
        },
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
            // Arguments that are present but not an object are malformed against
            // CallToolRequest itself, which the spec classes as a protocol error.
            if !arguments.is_object() {
                return invalid_params(
                    id,
                    format!(
                        "Invalid params: arguments must be an object, got {}",
                        if arguments.is_null() {
                            "null"
                        } else {
                            "a non-object"
                        }
                    ),
                );
            }
            let started = std::time::Instant::now();
            let repo_path_arg = arguments
                .get("repo_path")
                .and_then(Value::as_str)
                .map(str::to_string);
            match handle_tool_call(name, &arguments) {
                Ok(payload) => {
                    let flags = inspector::extract_payload_flags(&payload);
                    let room = budget::tool_budget(&id);
                    let completed = complete_tool_result(modern, payload, room);
                    inspector::record_completed_call(
                        name,
                        repo_path_arg,
                        started.elapsed(),
                        flags,
                        &completed,
                    );
                    ok(id, completed)
                }
                // Unknown tool is a protocol error: no argument the model could
                // change would make the call succeed.
                Err(message) if message.starts_with("Unknown tool:") => {
                    inspector::record_failed_call(name, repo_path_arg, started.elapsed(), &message);
                    err(id, -32602, message, None)
                }
                // Everything else — including argument validation — is a tool
                // execution error, which the spec asks be returned in-band so
                // the model can correct itself and retry.
                Err(message) => {
                    inspector::record_failed_call(name, repo_path_arg, started.elapsed(), &message);
                    ok(id, tool_exec_error(modern, message))
                }
            }
        }
        _ => err(id, -32601, format!("Method not found: {method}"), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    /// Pruning asks who uses the worktree: a process standing elsewhere whose
    /// arguments name it, and a process table that cannot be read, both skip.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn prune_skips_a_worktree_a_process_names_in_its_arguments() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let worktree = root.join("lane");
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let idle = crate::engine::worktree::live_process_refusal(&worktree);
        assert!(idle.is_none(), "nothing uses an empty directory: {idle:?}");
        let mut child =
            crate::sysload::procscan::tests::directory_use_child(&worktree, &elsewhere, true);
        let mut reason = None;
        let seen = crate::test_support::env::wait_until(std::time::Duration::from_secs(20), || {
            reason = crate::engine::worktree::live_process_refusal(&worktree);
            reason.is_some()
        });
        drop(child.stdin.take());
        let _ = child.kill();
        let _ = child.wait();
        assert!(seen, "the fixture process was never visible to the scan");
        assert!(
            reason.is_some_and(|r| r.contains("live process(es) use it")),
            "a process naming the worktree is a reason to keep it"
        );
    }

    fn modern_meta() -> Value {
        json!({
            "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
            "io.modelcontextprotocol/clientInfo": { "name": "gitpulse-test", "version": "0" },
            "io.modelcontextprotocol/clientCapabilities": {}
        })
    }

    fn request(method: &str, id: Option<Value>, params: Value) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id,
            method: method.into(),
            params,
        }
    }

    fn call(method: &str, params: Value) -> JsonRpcResponse {
        let mut era = Era::Unknown;
        process_request(request(method, Some(json!(1)), params), &mut era).expect("answered")
    }

    fn modern_call(method: &str, mut params: Value) -> Value {
        params["_meta"] = modern_meta();
        call(method, params).result.expect("result")
    }

    /// Every modern request method this server answers, with params that reach
    /// a success path.
    fn modern_methods() -> Vec<(&'static str, Value)> {
        vec![
            ("server/discover", json!({})),
            ("tools/list", json!({})),
            ("resources/list", json!({})),
            ("resources/templates/list", json!({})),
            ("prompts/list", json!({})),
            (
                "resources/read",
                json!({ "uri": "waylode://server/manifest" }),
            ),
            (
                "prompts/get",
                json!({ "name": "waylode_preflight", "arguments": { "repo_path": "/tmp" } }),
            ),
            (
                "completion/complete",
                json!({
                    "ref": { "type": "ref/prompt", "name": "waylode_preflight" },
                    "argument": { "name": "repo_path", "value": "" }
                }),
            ),
            (
                "tools/call",
                json!({ "name": "waylode_insights", "arguments": { "repo_path": "/tmp" } }),
            ),
        ]
    }

    #[test]
    fn every_modern_result_carries_result_type_and_server_info() {
        // `resultType` is a MUST on every modern result, not only on the ones
        // that happened to be written with it. Driving the whole method list is
        // what stops a newly added method from shipping without it.
        for (method, params) in modern_methods() {
            let result = modern_call(method, params);
            assert_eq!(result["resultType"], "complete", "{method}");
            assert_eq!(
                result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], SERVER_NAME,
                "{method}"
            );
        }
    }

    #[test]
    fn discover_is_implemented_and_cacheable() {
        let result = modern_call("server/discover", json!({}));
        assert_eq!(result["supportedVersions"], json!([PROTOCOL_VERSION]));
        assert_eq!(result["ttlMs"], DISCOVER_TTL_MS);
        assert_eq!(result["cacheScope"], "public");
        assert!(result["instructions"]
            .as_str()
            .unwrap()
            .contains("waylode_insights"));
    }

    #[test]
    fn discover_advertises_every_capability_the_server_actually_answers() {
        // The drift this catches is a capability declared and not implemented,
        // which a client discovers as a -32601 after it has already committed
        // to using the feature.
        let result = modern_call("server/discover", json!({}));
        let declared = result["capabilities"].as_object().expect("capabilities");
        let probes: std::collections::BTreeMap<&str, &str> = [
            ("tools", "tools/list"),
            ("resources", "resources/list"),
            ("prompts", "prompts/list"),
            ("completions", "completion/complete"),
        ]
        .into_iter()
        .collect();
        for capability in declared.keys() {
            let method = probes
                .get(capability.as_str())
                .unwrap_or_else(|| panic!("{capability} is declared with no probe in this test"));
            let mut params = modern_methods()
                .into_iter()
                .find(|(name, _)| name == method)
                .expect("probe params")
                .1;
            params["_meta"] = modern_meta();
            let response = call(method, params);
            assert!(
                response.error.is_none(),
                "{capability} is declared but {method} answered {:?}",
                response.error
            );
        }
        assert_eq!(declared.len(), probes.len());
    }

    #[test]
    fn modern_tools_list_is_cacheable_and_ordered() {
        let result = modern_call("tools/list", json!({}));
        assert_eq!(result["ttlMs"], TOOLS_TTL_MS);
        assert_eq!(result["cacheScope"], "public");
        // The catalog can outgrow one `page::PAGE_SIZE` page; follow
        // `nextCursor` so the order check covers every page, as a client would.
        let mut pages = vec![result];
        while let Some(cursor) = pages.last().unwrap()["nextCursor"].as_str() {
            let next = modern_call("tools/list", json!({ "cursor": cursor }));
            assert_eq!(next["ttlMs"], TOOLS_TTL_MS);
            assert_eq!(next["cacheScope"], "public");
            pages.push(next);
        }
        let names: Vec<&str> = pages
            .iter()
            .flat_map(|page| page["tools"].as_array().unwrap().iter())
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names[0], "waylode_insights");
        assert!(names.contains(&"waylode_collision_risk"));
        let listed = tools();
        let again: Vec<&str> = listed.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, again);
    }

    #[test]
    fn every_advertised_tool_has_a_dispatch_arm_and_the_reverse() {
        let source = include_str!("mod.rs");
        let advertised: std::collections::BTreeSet<String> = catalog()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        // An arm behind `#[cfg(feature = ..)]` is an opt-in tool: the catalog
        // never lists it, and `tools()` appends its own definition only when the
        // feature is built and its runtime flag is set. It is checked against
        // that definition below, not against the catalog.
        let mut dispatched = std::collections::BTreeSet::new();
        let mut feature_gated = std::collections::BTreeSet::new();
        // Names that a feature-gated `fn ..() -> Value { tool("name", ..`
        // definition declares, read from source so the pairing holds in every
        // build, not only the one that compiles the feature in.
        let mut gated_definitions = std::collections::BTreeSet::new();
        let mut recent: [&str; 3] = ["", "", ""];
        let mut previous = "";
        for line in source.lines() {
            let t = line.trim();
            if recent[2] == "tool(" && recent[0].starts_with("#[cfg(feature =") {
                if let Some(name) = t
                    .strip_prefix('"')
                    .and_then(|rest| rest.strip_suffix("\","))
                {
                    gated_definitions.insert(name.to_string());
                }
            }
            let arm = t.strip_prefix('"').and_then(|rest| {
                let (name, tail) = rest.split_once('"')?;
                (tail.trim_start().starts_with("=>")
                    && (name.starts_with("waylode_") || name.starts_with("devmap_")))
                .then(|| name.to_string())
            });
            if let Some(name) = arm {
                if previous.starts_with("#[cfg(feature =") {
                    feature_gated.insert(name);
                } else {
                    dispatched.insert(name);
                }
            }
            if !t.is_empty() {
                previous = t;
                recent = [recent[1], recent[2], t];
            }
        }
        assert_eq!(
            feature_gated, gated_definitions,
            "every feature-gated dispatch arm needs a feature-gated tool definition of the same name, and the reverse"
        );
        #[allow(unused_mut)]
        let mut opt_in_definitions = std::collections::BTreeSet::new();
        #[cfg(feature = "research-watchdog")]
        opt_in_definitions.insert(
            watchdog_status_tool_definition()["name"]
                .as_str()
                .unwrap()
                .to_string(),
        );
        if cfg!(feature = "research-watchdog") {
            assert_eq!(feature_gated, opt_in_definitions);
        }
        assert!(
            feature_gated.is_disjoint(&advertised),
            "an opt-in tool is in the always-on catalog: {feature_gated:?}"
        );
        // DevMap-parity tools share one prefix arm; count them as dispatched.
        if source.contains("name if name.starts_with(\"devmap_\")") {
            for name in devmap_parity::TOOL_NAMES {
                dispatched.insert((*name).to_string());
            }
        }
        assert!(
            advertised.len() >= 8,
            "scan found only {}",
            advertised.len()
        );
        assert_eq!(advertised, dispatched);
    }

    #[test]
    fn tools_list_covers_every_devmap_tool_name() {
        let listed: std::collections::BTreeSet<String> = tools()
            .into_iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        for name in devmap_parity::TOOL_NAMES {
            assert!(
                listed.contains(*name),
                "tools/list is missing {name}; parity with devmap_serve::mcp::TOOL_NAMES"
            );
        }
    }

    #[test]
    fn missing_meta_is_invalid_params() {
        let resp = call("tools/list", json!({}));
        assert_eq!(resp.error.expect("error")["code"], -32602);
    }

    #[test]
    fn missing_client_capabilities_is_invalid_params() {
        // Required on every request; the spec names -32602 for a missing one.
        let mut meta = modern_meta();
        meta.as_object_mut()
            .unwrap()
            .remove("io.modelcontextprotocol/clientCapabilities");
        let resp = call("tools/list", json!({ "_meta": meta }));
        let error = resp.error.expect("error");
        assert_eq!(error["code"], -32602);
        assert!(error["message"]
            .as_str()
            .unwrap()
            .contains("clientCapabilities"));
    }

    #[test]
    fn unsupported_protocol_version_names_what_we_speak() {
        let mut meta = modern_meta();
        meta["io.modelcontextprotocol/protocolVersion"] = json!("1900-01-01");
        let resp = call("tools/list", json!({ "_meta": meta }));
        let error = resp.error.expect("error");
        assert_eq!(error["code"], -32022);
        assert_eq!(error["data"]["supported"], json!([PROTOCOL_VERSION]));
        assert_eq!(error["data"]["requested"], "1900-01-01");
    }

    #[test]
    fn a_wrong_jsonrpc_version_is_an_invalid_request() {
        let mut era = Era::Unknown;
        let mut req = request(
            "tools/list",
            Some(json!(1)),
            json!({ "_meta": modern_meta() }),
        );
        req.jsonrpc = "1.0".into();
        let resp = process_request(req, &mut era).expect("answered");
        assert_eq!(resp.error.expect("error")["code"], -32600);
    }

    #[test]
    fn a_null_or_non_scalar_id_is_an_invalid_request_not_a_silent_drop() {
        // A request the server neither answers nor rejects leaves the client
        // waiting on a response that will never come.
        let mut era = Era::Unknown;
        for id in [json!([1]), json!({ "a": 1 }), json!(true)] {
            let resp = process_request(
                request(
                    "tools/list",
                    Some(id.clone()),
                    json!({ "_meta": modern_meta() }),
                ),
                &mut era,
            )
            .expect("answered");
            assert_eq!(resp.error.expect("error")["code"], -32600, "{id}");
            assert_eq!(resp.id, Value::Null);
        }
    }

    #[test]
    fn an_explicit_null_id_survives_deserialization_as_a_present_id() {
        // Serde's stock `Option` maps JSON null to `None`, which is also how an
        // absent field arrives — so `"id": null` was indistinguishable from a
        // notification and the server answered neither. Only a round trip
        // through `from_str` can catch this; a hand-built struct cannot.
        let absent: JsonRpcRequest =
            serde_json::from_str(r#"{"jsonrpc":"2.0","method":"tools/list"}"#).expect("parses");
        assert!(absent.id.is_none(), "an absent id is a notification");

        let null: JsonRpcRequest =
            serde_json::from_str(r#"{"jsonrpc":"2.0","id":null,"method":"tools/list"}"#)
                .expect("parses");
        assert_eq!(null.id, Some(Value::Null), "an explicit null id is present");

        let mut era = Era::Unknown;
        let resp = process_request(null, &mut era).expect("a null id is answered, not dropped");
        assert_eq!(resp.error.expect("error")["code"], -32600);
    }

    #[test]
    fn a_notification_gets_no_response() {
        let mut era = Era::Unknown;
        for method in [
            "notifications/initialized",
            "notifications/cancelled",
            "notifications/progress",
        ] {
            assert!(
                process_request(request(method, None, json!({})), &mut era).is_none(),
                "{method}"
            );
        }
    }

    #[test]
    fn initialize_still_answers_legacy_clients() {
        let mut era = Era::Unknown;
        let resp = process_request(
            request(
                "initialize",
                Some(json!(1)),
                json!({ "protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": { "name": "old", "version": "1" } }),
            ),
            &mut era,
        )
        .expect("answered");
        assert_eq!(era, Era::Legacy);
        let result = resp.result.expect("result");
        assert_eq!(result["protocolVersion"], "2024-11-05");
        assert_eq!(result["serverInfo"]["name"], SERVER_NAME);
        assert!(result.get("resultType").is_none());
        let list = process_request(request("tools/list", Some(json!(2)), json!({})), &mut era)
            .expect("legacy list");
        let result = list.result.unwrap();
        assert!(result["tools"].is_array());
        // Modern-only fields must not leak into a legacy result.
        for modern_only in ["resultType", "ttlMs", "cacheScope", "_meta"] {
            assert!(result.get(modern_only).is_none(), "{modern_only} leaked");
        }
    }

    /// Regression (oldest-version fallback): a client asking for a revision this
    /// binary does not list was answered 2024-11-05, the *oldest* it speaks,
    /// under which `outputSchema` and `structuredContent` (the `ok` and
    /// `unscanned_worktrees` facets) may be ignored. The spec says the latest.
    #[test]
    fn an_unlisted_requested_version_is_answered_with_the_newest_supported() {
        assert!(
            LEGACY_VERSIONS.windows(2).all(|pair| pair[0] > pair[1]),
            "LEGACY_VERSIONS must be newest first: {LEGACY_VERSIONS:?}"
        );
        for requested in [json!("1999-01-01"), json!(PROTOCOL_VERSION), json!(null)] {
            let mut era = Era::Unknown;
            let resp = process_request(
                request(
                    "initialize",
                    Some(json!(1)),
                    json!({ "protocolVersion": requested, "capabilities": {} }),
                ),
                &mut era,
            )
            .expect("answered");
            assert_eq!(
                resp.result.unwrap()["protocolVersion"],
                LEGACY_VERSIONS[0],
                "requested {requested}"
            );
        }
        // A listed version is still answered with itself.
        for version in LEGACY_VERSIONS {
            let mut era = Era::Unknown;
            let resp = process_request(
                request(
                    "initialize",
                    Some(json!(1)),
                    json!({ "protocolVersion": version }),
                ),
                &mut era,
            )
            .expect("answered");
            assert_eq!(resp.result.unwrap()["protocolVersion"], *version);
        }
    }

    #[test]
    fn the_legacy_handshake_advertises_the_same_capabilities_as_discover() {
        let mut era = Era::Unknown;
        let resp = process_request(
            request(
                "initialize",
                Some(json!(1)),
                json!({ "protocolVersion": "2025-11-25" }),
            ),
            &mut era,
        )
        .expect("answered");
        assert_eq!(resp.result.unwrap()["capabilities"], capabilities());
    }

    #[test]
    fn a_legacy_client_can_reach_every_capability_too() {
        let mut era = Era::Unknown;
        process_request(request("initialize", Some(json!(0)), json!({})), &mut era);
        for (method, params) in modern_methods() {
            let resp = process_request(request(method, Some(json!(1)), params), &mut era)
                .expect("answered");
            assert!(resp.error.is_none(), "{method}: {:?}", resp.error);
            // The legacy shape carries no modern envelope.
            assert!(resp.result.unwrap().get("resultType").is_none(), "{method}");
        }
    }

    #[test]
    fn ping_answers_both_legacy_and_modern_clients() {
        let mut era = Era::Unknown;
        process_request(request("initialize", Some(json!(0)), json!({})), &mut era);
        let legacy = process_request(request("ping", Some(json!(1)), json!({})), &mut era)
            .expect("answered");
        assert!(legacy.error.is_none());
        assert!(legacy.result.unwrap().get("resultType").is_none());

        let modern = call("ping", json!({ "_meta": modern_meta() }));
        assert!(modern.error.is_none());
        let result = modern.result.expect("result");
        assert_eq!(result["resultType"], "complete");
        assert_eq!(
            result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            SERVER_NAME
        );
    }

    #[test]
    fn initialize_echoes_2025_06_18() {
        let mut era = Era::Unknown;
        let resp = process_request(
            request(
                "initialize",
                Some(json!(1)),
                json!({ "protocolVersion": "2025-06-18", "capabilities": {} }),
            ),
            &mut era,
        )
        .expect("answered");
        assert_eq!(era, Era::Legacy);
        assert_eq!(
            resp.result.expect("result")["protocolVersion"],
            "2025-06-18"
        );
    }

    #[test]
    fn unmeta_server_discover_lists_modern_version() {
        let resp = call("server/discover", json!({}));
        assert!(resp.error.is_none(), "{:?}", resp.error);
        let result = resp.result.expect("result");
        assert_eq!(result["supportedVersions"][0], PROTOCOL_VERSION);
    }

    #[test]
    fn modern_initialize_returns_method_not_found() {
        let resp = call("initialize", json!({ "_meta": modern_meta() }));
        assert!(resp.result.is_none());
        assert_eq!(resp.error.expect("error")["code"], -32601);
    }

    #[test]
    fn modern_ping_returns_complete_envelope() {
        let resp = call("ping", json!({ "_meta": modern_meta() }));
        assert!(resp.error.is_none(), "{:?}", resp.error);
        let result = resp.result.expect("result");
        assert_eq!(result["resultType"], "complete");
    }

    #[test]
    fn unknown_tool_is_a_protocol_error() {
        let resp = call(
            "tools/call",
            json!({
                "name": "waylode_not_a_tool",
                "arguments": {},
                "_meta": modern_meta()
            }),
        );
        assert!(resp.result.is_none());
        assert_eq!(resp.error.expect("error")["code"], -32602);
    }

    #[test]
    fn missing_tool_argument_is_an_execution_error_not_a_silent_success() {
        let result = modern_call(
            "tools/call",
            json!({ "name": "waylode_insights", "arguments": {} }),
        );
        assert_eq!(result["isError"], true);
        assert_eq!(result["resultType"], "complete");
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("repo_path"), "{text}");
    }

    #[test]
    fn a_wrong_typed_argument_is_refused_rather_than_silently_defaulted() {
        // The regression: `"500"` reached `as_u64()`, produced None, and became
        // the default of 200 — a request answered with different work than it
        // asked for, reported as success.
        let result = modern_call(
            "tools/call",
            json!({
                "name": "waylode_active_changes",
                "arguments": { "repo_path": "/tmp", "limit": "500" }
            }),
        );
        assert_eq!(result["isError"], true);
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("limit"), "{text}");
        assert!(text.contains("integer"), "{text}");
    }

    #[test]
    fn an_out_of_range_argument_is_refused_at_the_boundary() {
        for (tool, arguments, needle) in [
            (
                "waylode_active_changes",
                json!({ "repo_path": "/tmp", "limit": 100_000 }),
                "500",
            ),
            (
                "waylode_ledger_events",
                json!({ "repo_path": "/tmp", "limit": 0 }),
                "1",
            ),
            (
                "waylode_codeintel_search",
                json!({ "repo_path": "/tmp", "query": "x", "budget": -5 }),
                "1",
            ),
        ] {
            let result = modern_call(
                "tools/call",
                json!({ "name": tool, "arguments": arguments }),
            );
            assert_eq!(result["isError"], true, "{tool}");
            let text = result["content"][0]["text"].as_str().unwrap();
            assert!(text.contains(needle), "{tool}: {text}");
        }
    }

    #[test]
    fn an_unknown_argument_is_refused_because_the_schema_says_it_is_closed() {
        let result = modern_call(
            "tools/call",
            json!({
                "name": "waylode_insights",
                "arguments": { "repo_path": "/tmp", "repo": "/tmp" }
            }),
        );
        assert_eq!(result["isError"], true);
        assert!(result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("unknown argument"));
    }

    #[test]
    fn non_object_tool_arguments_are_a_protocol_error() {
        for arguments in [json!("repo_path=/tmp"), json!([1, 2]), json!(7)] {
            let resp = call(
                "tools/call",
                json!({
                    "name": "waylode_insights",
                    "arguments": arguments,
                    "_meta": modern_meta()
                }),
            );
            assert_eq!(resp.error.expect("error")["code"], -32602, "{arguments}");
        }
    }

    #[test]
    fn gitpulse_status_refuses_an_invalid_repository_instead_of_creating_state() {
        let error = handle_tool_call("waylode_status", &json!({ "repo_path": "/no/such/repo" }))
            .expect_err("an MCP read must validate its repository boundary");
        // Named as the absence it is, not as a malformed checkout.
        assert!(error.contains("missing_worktree"), "{error}");
        assert!(
            !std::path::Path::new("/no/such/repo").exists(),
            "refusing the read must not have created the repository"
        );
    }

    #[test]
    fn gitpulse_task_view_required_args_match_the_handler() {
        let tool = tools()
            .into_iter()
            .find(|t| t["name"] == "waylode_task_view")
            .unwrap();
        let required: Vec<&str> = tool["inputSchema"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(required, vec!["repo_path"]);
        assert!(tool["inputSchema"]["properties"]["task_id"].is_object());
    }

    #[test]
    fn no_advertised_tool_offers_an_ungated_mutation() {
        for tool in tools() {
            let name = tool["name"].as_str().unwrap();
            let read_only = tool["annotations"]["readOnlyHint"]
                .as_bool()
                .unwrap_or(false);
            if !read_only {
                // Mutating tools must be in an explicit allowlist and policy-gated
                assert!(
                    matches!(
                        name,
                        "waylode_add_task"
                            | "waylode_import_tasks"
                            | "waylode_set_task_symbols"
                            | "waylode_complete_task"
                            | "waylode_delete_task"
                            | "waylode_merge_tasks"
                            | "waylode_worktree_create"
                            | "waylode_worktree_switch"
                            | "waylode_worktree_isolate"
                            | "waylode_worktree_prune"
                            | "waylode_worktree_merge"
                            | "waylode_worktree_merge_batch"
                            | "waylode_worktree_commit"
                            | "waylode_worktree_claim"
                            | "waylode_worktree_release"
                            | "waylode_worktree_send_message"
                            | "waylode_browser_open"
                            | "waylode_terminal_spawn"
                            | "waylode_terminal_exec"
                            | "waylode_terminal_open_file"
                            | "waylode_terminal_send"
                            | "waylode_terminal_close"
                            | "waylode_terminal_adopt_pool"
                            | "waylode_session_teardown"
                            | "waylode_worktree_overlay_sync"
                            | "waylode_land_proposals"
                            | "waylode_checkpoint_restore"
                            | "waylode_inbox_post"
                            | "waylode_inbox_withdraw"
                            | "waylode_inbox_answer"
                            | "waylode_kickoff_agent"
                            | "waylode_agent_register"
                            | "waylode_agent_deregister"
                            | "waylode_agent_send"
                            | "waylode_agent_handoff"
                            | "waylode_agent_result"
                            | "waylode_agent_inbox"
                            | "waylode_agent_wait"
                            | "waylode_claim_transfer"
                            | "waylode_awake_session"
                            | "waylode_pr_create"
                            | "waylode_pr_review"
                            | "waylode_pr_merge"
                            | "waylode_pr_sync"
                            | "waylode_pr_execute_plan"
                            | "waylode_best_of_n_start"
                            | "waylode_best_of_n_verify"
                            | "waylode_best_of_n_promote"
                            | "waylode_best_of_n_cancel"
                            | "waylode_best_of_n_record_run"
                    ),
                    "unexpected mutating tool {name}"
                );
                // Deleting a card, alone or by merging it into another, or
                // pruning/merging worktrees and branches, restoring checkpoints,
                // or tearing down sessions is destructive, and must say so:
                // clients gate their approval prompt on this hint.
                assert_eq!(
                    tool["annotations"]["destructiveHint"],
                    matches!(
                        name,
                        "waylode_delete_task"
                            | "waylode_merge_tasks"
                            | "waylode_worktree_prune"
                            | "waylode_worktree_merge"
                            | "waylode_worktree_merge_batch"
                            | "waylode_checkpoint_restore"
                            | "waylode_session_teardown"
                            | "waylode_pr_merge"
                            | "waylode_pr_execute_plan"
                            | "waylode_best_of_n_promote"
                            | "waylode_best_of_n_cancel"
                    ),
                    "{name} has the wrong destructiveHint"
                );
                continue;
            }
            for verb in [
                "write", "commit", "push", "checkout", "apply", "delete", "revert", "ingest",
                "bind", "revoke",
            ] {
                assert!(!name.contains(verb), "{name} looks like a mutation");
            }
            assert_eq!(tool["annotations"]["readOnlyHint"], true);
        }
    }

    #[test]
    fn every_advertised_tool_declares_a_schema_and_its_required_arguments() {
        for tool in tools() {
            let name = tool["name"].as_str().unwrap();
            assert!(tool["description"].as_str().unwrap().len() > 20);
            assert!(tool["title"].as_str().unwrap().len() > 2);
            let schema = &tool["inputSchema"];
            assert_eq!(schema["type"], "object");
            let required = schema["required"].as_array().unwrap();
            for field in required {
                let field = field.as_str().unwrap();
                assert!(
                    schema["properties"][field].is_object(),
                    "{name} requires {field} with no schema"
                );
            }
        }
    }

    #[test]
    fn every_tool_schema_is_one_the_validator_actually_understands() {
        // Without this, a schema could grow a keyword `validate` ignores and the
        // tool would look validated while that constraint was never applied.
        for tool in tools() {
            let name = tool["name"].as_str().unwrap();
            for (which, schema) in [
                ("inputSchema", &tool["inputSchema"]),
                ("outputSchema", &tool["outputSchema"]),
            ] {
                assert_eq!(
                    validate::unsupported_keywords(schema),
                    Vec::<String>::new(),
                    "{name}.{which} uses a keyword the validator ignores"
                );
            }
        }
    }

    #[test]
    fn staleness_audit_navigation_payloads_match_the_advertised_field_types() {
        let schema = codeintel_output();
        for response in [
            crate::codeintel::CodeintelResponse::<Value>::ok(Vec::new(), 0, 0, false),
            crate::codeintel::CodeintelResponse::<Value>::unavailable("source is unavailable"),
        ] {
            let payload = serde_json::to_value(response).unwrap();
            for (name, field_schema) in schema["properties"].as_object().unwrap() {
                let violations = validate::validate(&payload[name], field_schema);
                assert!(violations.is_empty(), "{name}: {violations:?}");
            }
        }
        for (name, wrong_type) in [("reason", json!(42)), ("source_freshness", json!("true"))] {
            assert!(!validate::validate(&wrong_type, &schema["properties"][name]).is_empty());
        }
    }

    #[test]
    fn every_tool_declares_an_output_schema_and_bounds_every_numeric_argument() {
        for tool in tools() {
            let name = tool["name"].as_str().unwrap();
            assert_eq!(
                tool["outputSchema"]["type"], "object",
                "{name} declares no outputSchema"
            );
            let properties = tool["inputSchema"]["properties"].as_object().unwrap();
            for (argument, schema) in properties {
                match schema["type"].as_str() {
                    // An unbounded integer argument is how `limit: 4294967295`
                    // becomes a single unbounded read.
                    Some("integer" | "number") => {
                        assert!(
                            schema["minimum"].is_number() && schema["maximum"].is_number(),
                            "{name}.{argument} is numeric with no bounds"
                        );
                    }
                    Some("string") => {
                        assert!(
                            schema["maxLength"].is_number(),
                            "{name}.{argument} is a string with no maxLength"
                        );
                    }
                    Some("array") => {
                        assert!(
                            schema["maxItems"].is_number(),
                            "{name}.{argument} is an array with no maxItems"
                        );
                    }
                    Some("boolean") => {}
                    other => panic!("{name}.{argument} has unexpected type {other:?}"),
                }
            }
        }
    }

    #[test]
    fn no_tool_annotated_read_only_writes_anything_into_the_repository() {
        // `readOnlyHint: true, destructiveHint: false` is a claim MCP clients
        // gate user approval on. It was false: `waylode_insights`,
        // `waylode_status`, `waylode_ledger_events` and
        // `waylode_change_context` each created `.devcouncil/ledger.sqlite`
        // (plus its `-wal` and `-shm`) in a fresh checkout, because the ledger
        // is probed by opening it and opening creates it — and
        // `repository_status` additionally ran a legacy row migration.
        //
        // Derived from the catalog rather than a hand-written list, so a tool
        // added later is covered the moment it exists.
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().to_string_lossy().into_owned();
        let init = std::process::Command::new("git")
            .args(["init", "-q", &repo])
            .output_locked()
            .expect("git init");
        assert!(init.status.success(), "git init failed");

        let before: std::collections::BTreeSet<String> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect();

        for tool in tools() {
            let name = tool["name"].as_str().expect("name");
            if tool["annotations"]["readOnlyHint"] != true {
                continue;
            }
            assert_eq!(
                tool["annotations"]["readOnlyHint"], true,
                "{name} is not annotated read-only"
            );
            // Every tool takes repo_path; the ones with more required arguments
            // are exercised with placeholders, because the point is the side
            // effect, not the answer.
            let mut arguments = json!({ "repo_path": repo });
            for extra in [
                "query",
                "target",
                "file_path",
                "from",
                "to",
                "commit_sha",
                "commit",
                "task_id",
                "child_session_id",
            ] {
                if tool["inputSchema"]["properties"][extra].is_object() {
                    arguments[extra] = json!("probe");
                }
            }
            let _ = handle_tool_call(name, &arguments);

            let after: std::collections::BTreeSet<String> = std::fs::read_dir(dir.path())
                .expect("read dir")
                .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
                .collect();
            let created: Vec<&String> = after.difference(&before).collect();
            assert!(
                created.is_empty(),
                "{name} is annotated read-only but created {created:?} in the repository"
            );
        }
    }

    #[test]
    fn ledger_events_says_where_event_time_lives() {
        // Event time rides in `detail_json`: the event contract is closed to a
        // new top-level field, so the tool is where a reader learns of it.
        let tool = tools()
            .into_iter()
            .find(|t| t["name"] == "waylode_ledger_events")
            .expect("tool");
        let description = tool["description"].as_str().expect("a description");
        assert!(
            description.contains("detail_json.occurred_at"),
            "{description}"
        );
        assert!(description.contains("task_basis"), "{description}");
        assert!(description.contains("`ts_utc` is when the row was appended"));
    }

    #[test]
    fn ledger_events_can_reach_recent_history_not_only_the_oldest_page() {
        // `tail` pages forward from a cursor by design. This tool pinned that
        // cursor at 0 and exposed no way to move it, so it always returned the
        // oldest events ever recorded — for a tool described as reading
        // history — with no way to reach recent ones.
        let tool = tools()
            .into_iter()
            .find(|t| t["name"] == "waylode_ledger_events")
            .expect("tool");
        let cursor = &tool["inputSchema"]["properties"]["cursor"];
        assert_eq!(cursor["type"], "integer", "no cursor argument");
        assert_eq!(cursor["minimum"], 0);
        // And the result has to hand back the cursor to continue with,
        // otherwise a caller has to reach into the rows to find it.
        let required: Vec<&str> = tool["outputSchema"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(required.contains(&"truncated"), "{required:?}");
        assert!(tool["outputSchema"]["properties"]["next_cursor"].is_object());
        // `total` used to be the returned count wearing the name of the
        // history size. It must not come back.
        assert!(tool["outputSchema"]["properties"]["total"].is_null());
    }

    fn ledger_ids(result: &Value) -> Vec<i64> {
        result["events"]
            .as_array()
            .expect("events")
            .iter()
            .map(|event| event["id"].as_i64().expect("id"))
            .collect()
    }

    #[test]
    fn ledger_events_newest_first_returns_the_newest_and_continues_older() {
        let (_dir, repo) = repository_with_ledger_rows(12, 8);
        let newest = handle_tool_call(
            "waylode_ledger_events",
            &json!({ "repo_path": repo, "order": "desc", "limit": 5 }),
        )
        .expect("newest");
        assert_eq!(ledger_ids(&newest), vec![12, 11, 10, 9, 8]);
        assert_eq!(newest["truncated"], true);
        assert_eq!(newest["next_cursor"], 8);
        // `cursor` is an upper bound newest first: the next page is older, with
        // nothing repeated and nothing skipped.
        let older = handle_tool_call(
            "waylode_ledger_events",
            &json!({ "repo_path": repo, "order": "desc", "limit": 5, "cursor": 8 }),
        )
        .expect("older");
        assert_eq!(ledger_ids(&older), vec![7, 6, 5, 4, 3]);
        // Oldest first stays the default, unchanged.
        let oldest = handle_tool_call(
            "waylode_ledger_events",
            &json!({ "repo_path": repo, "limit": 3 }),
        )
        .expect("oldest");
        assert_eq!(ledger_ids(&oldest), vec![1, 2, 3]);
    }

    #[test]
    fn ledger_events_filters_combine_and_a_bad_since_ts_is_refused() {
        let (_dir, repo) = repository_with_ledger_rows(12, 8);
        let one = handle_tool_call(
            "waylode_ledger_events",
            &json!({ "repo_path": repo, "object": "echo 3", "action": "session.command" }),
        )
        .expect("filtered");
        assert_eq!(one["returned"], 1);
        assert_eq!(one["events"][0]["object"], "echo 3");
        let none = handle_tool_call(
            "waylode_ledger_events",
            &json!({ "repo_path": repo, "action": "git.push" }),
        )
        .expect("filtered");
        assert_eq!(none["returned"], 0);
        assert_eq!(
            none["ok"], true,
            "no match is an answer, not a missing ledger"
        );
        let refused = handle_tool_call(
            "waylode_ledger_events",
            &json!({ "repo_path": repo, "since_ts": "2026-01-01" }),
        );
        assert!(refused.is_err(), "{refused:?}");
        let refused = validate_arguments(
            "waylode_ledger_events",
            &json!({ "repo_path": repo, "order": "sideways" }),
        );
        assert!(refused.is_err(), "{refused:?}");
    }

    #[test]
    fn ledger_events_argument_edges_at_the_wire() {
        let (_dir, repo) = ledger_repo_with_events(12);
        let call = |extra: Value| {
            let mut arguments = json!({ "repo_path": repo });
            for (key, value) in extra.as_object().unwrap() {
                arguments[key] = value.clone();
            }
            validate_arguments("waylode_ledger_events", &arguments)
                .map_err(|e| format!("refused: {e}"))
                .and_then(|()| handle_tool_call("waylode_ledger_events", &arguments))
        };
        // Refused at the boundary, never reaching SQL.
        for refused in [
            json!({ "cursor": -1 }),
            json!({ "cursor": "abc" }),
            json!({ "cursor": 1.5 }),
            json!({ "limit": 0 }),
            json!({ "limit": 1001 }),
            json!({ "limit": 4_294_967_295u64 }),
            json!({ "order": "DESC" }),
            json!({ "order": "" }),
            json!({ "since_ts": "2026-01-01" }),
            json!({ "since_ts": "2026-01-01T00:00:00.000z" }),
            json!({ "since_ts": "2026-01-01T00:00:00.0000Z" }),
            json!({ "action": "" }),
            json!({ "object": "x".repeat(LEDGER_FILTER_MAX_BYTES + 1) }),
        ] {
            assert!(call(refused.clone()).is_err(), "{refused} was accepted");
        }
        // A cursor from an asc page, reused with desc, is an upper bound.
        let asc = call(json!({ "limit": 5 })).unwrap();
        assert_eq!(ledger_ids(&asc), vec![1, 2, 3, 4, 5]);
        let flipped = call(json!({ "order": "desc", "cursor": asc["next_cursor"] })).unwrap();
        assert_eq!(ledger_ids(&flipped), vec![4, 3, 2, 1]);
        // Beyond the newest: the newest page. Zero: nothing is below it.
        let beyond = call(json!({ "order": "desc", "cursor": 9_000_000, "limit": 2 })).unwrap();
        assert_eq!(ledger_ids(&beyond), vec![12, 11]);
        let zero = call(json!({ "order": "desc", "cursor": 0 })).unwrap();
        assert_eq!(ledger_ids(&zero), Vec::<i64>::new());
        assert_eq!(zero["truncated"], false);
        // Every filter at once, with a value that matches nothing: an answer.
        let none = call(json!({
            "order": "desc", "limit": 3, "cursor": 100,
            "since_ts": "2026-01-01T00:00:00.000Z", "action": "a", "object": "o",
            "worktree_path": "w", "task_id": "t", "session_id": "s", "after_ref": "r"
        }))
        .unwrap();
        assert_eq!(none["ok"], true);
        assert_eq!(none["returned"], 0);
        // A syntactically valid but impossible timestamp is accepted and simply
        // orders after every real one.
        let impossible = call(json!({ "since_ts": "2026-13-45T99:99:99.999Z" })).unwrap();
        assert_eq!(impossible["returned"], 0);
    }

    /// A trusted repository whose ledger holds `rows` events carrying `detail`
    /// bytes each, and the anchor to read it back by.
    fn repository_with_ledger_rows(rows: usize, detail: usize) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().to_string_lossy().into_owned();
        let init = std::process::Command::new("git")
            .args(["init", "-q", &repo])
            .output_locked()
            .expect("git init");
        assert!(init.status.success(), "git init failed");
        crate::test_support::trust_repo(dir.path());
        let address = crate::ledger::bindings::repository_address(&repo).expect("address");
        for n in 0..rows {
            let id = crate::ledger::record(crate::ledger::Draft {
                repo_path: address.anchor.clone(),
                action: "session.command".into(),
                object: Some(format!("echo {n}")),
                actor_kind: Some(crate::ledger::ActorKind::Agent),
                outcome: Some(crate::ledger::Outcome::Ok),
                detail_json: Some(json!({ "note": "d".repeat(detail) }).to_string()),
                ..Default::default()
            });
            assert!(id.is_some(), "row {n} was not recorded");
        }
        (dir, repo)
    }

    /// A resource `uri` is echoed in the document and in every error about it,
    /// so one the size of the frame could never be answered. It is refused at
    /// the boundary, by size, without echoing it.
    #[test]
    fn an_over_long_resource_uri_is_refused_at_the_request_boundary() {
        let long = format!("waylode://insights/{}", "a".repeat(MAX_URI_BYTES));
        let response = call(
            "resources/read",
            json!({ "uri": long, "_meta": modern_meta() }),
        );
        let size = wire_len(&response);
        let error = response.error.expect("refused");
        assert_eq!(error["code"], -32602);
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("limit"), "{message}");
        assert!(message.len() < 200, "the uri was echoed: {}", message.len());
        assert!(size < 1024);

        // A uri at the limit still reaches the reader, which answers about it.
        let at_limit = format!(
            "waylode://insights/{}",
            "a".repeat(MAX_URI_BYTES - "waylode://insights/".len())
        );
        assert_eq!(at_limit.len(), MAX_URI_BYTES);
        let response = call(
            "resources/read",
            json!({ "uri": at_limit, "_meta": modern_meta() }),
        );
        let refused_by_size = response
            .error
            .as_ref()
            .and_then(|error| error["message"].as_str())
            .is_some_and(|message| message.contains("the limit is"));
        assert!(!refused_by_size, "a uri at the limit is not over it");
    }

    fn wire_len(response: &JsonRpcResponse) -> usize {
        serde_json::to_string(response).expect("serializes").len() + 1
    }

    /// 1000 rows of about 6.5 KiB is 6.5 MB of ledger, past the 4 MiB frame the
    /// transport can carry. A page must come back bounded, say it is partial,
    /// and hand back the cursor that continues exactly where it stopped.
    #[test]
    fn a_6_mib_ledger_is_paged_within_the_frame_without_skipping_or_repeating() {
        let (_dir, repo) = repository_with_ledger_rows(1000, 6_500);
        let schema = tools()
            .into_iter()
            .find(|t| t["name"] == "waylode_ledger_events")
            .expect("tool")["outputSchema"]
            .clone();
        let mut cursor = 0_i64;
        let mut seen = Vec::new();
        let mut pages = 0;
        loop {
            let response = call(
                "tools/call",
                json!({
                    "name": "waylode_ledger_events",
                    "arguments": { "repo_path": repo, "limit": 1000, "cursor": cursor },
                    "_meta": modern_meta(),
                }),
            );
            assert!(
                wire_len(&response) <= 4 * 1024 * 1024,
                "page {pages} is {} bytes on the wire",
                wire_len(&response)
            );
            let result = response.result.expect("a result");
            assert_eq!(result["isError"], false, "{result:.300}");
            let page = result["structuredContent"].clone();
            let violations = validate::validate(&page, &schema);
            assert!(
                violations.is_empty(),
                "page violates its schema: {violations:?}"
            );
            let events = page["events"].as_array().expect("events");
            assert_eq!(page["returned"], events.len());
            seen.extend(events.iter().map(|e| e["id"].as_i64().expect("id")));
            let last = events.last().expect("a page always makes progress")["id"]
                .as_i64()
                .unwrap();
            assert_eq!(
                page["next_cursor"], last,
                "next_cursor is the last returned id"
            );
            pages += 1;
            if pages == 1 {
                assert_eq!(
                    page["truncated"], true,
                    "the first page cannot be the whole ledger"
                );
            }
            if page["truncated"] != true {
                break;
            }
            assert!(pages < 40, "paging does not terminate");
            cursor = last;
        }
        assert!(pages > 1, "6.5 MB of rows came back as one page");
        assert_eq!(seen.len(), 1000, "paging skipped or repeated a row");
        assert!(
            seen.windows(2).all(|pair| pair[1] == pair[0] + 1),
            "paging skipped or repeated a row: {seen:?}"
        );
    }

    /// What the result budget adds to a call, alone: the budget step on a real
    /// insights payload, min of 500, with no git underneath. Timing only, so it
    /// is ignored; run it in release with
    /// `cargo test --release --lib -- --ignored --nocapture the_budget_step`.
    #[test]
    #[ignore = "timing only, no assertion on speed"]
    fn the_budget_step_alone_on_a_real_insights_payload() {
        let (dir, repo) = repository_with_ledger_rows(1, 10);
        let _keep = dir;
        let payload = handle_tool_call("waylode_insights", &json!({ "repo_path": repo }))
            .expect("insights answers");
        let bytes = serde_json::to_string(&payload).unwrap().len();
        let room = budget::tool_budget(&json!(1));
        let mut least = std::time::Duration::MAX;
        for _ in 0..500 {
            let copy = payload.clone();
            let started = std::time::Instant::now();
            let fitted = std::hint::black_box(budget::fit(true, copy, room));
            least = least.min(started.elapsed());
            assert!(fitted.is_ok());
        }
        let mut before = std::time::Duration::MAX;
        for _ in 0..500 {
            let started = std::time::Instant::now();
            let text = std::hint::black_box(serde_json::to_string_pretty(&payload));
            before = before.min(started.elapsed());
            assert!(text.is_ok());
        }
        println!(
            "budget::fit on a {bytes} byte insights payload: min {least:?} of 500 \
             (the pretty-printed text it replaced: min {before:?})"
        );
    }

    /// A modern client reads `structuredContent`; the text block exists for
    /// clients that read nothing else. Both full-size doubled every large
    /// result on the wire. Modern gets one full copy and a bounded mirror, and a
    /// legacy client (which has only the text) gets the whole budget in it.
    #[test]
    fn a_large_payload_has_one_full_copy_and_a_bounded_text_mirror() {
        let (_dir, repo) = repository_with_ledger_rows(120, 6_500);
        let arguments = json!({ "repo_path": repo, "limit": 1000 });

        let modern = modern_call(
            "tools/call",
            json!({ "name": "waylode_ledger_events", "arguments": arguments }),
        );
        let text = modern["content"][0]["text"].as_str().expect("text");
        assert!(
            text.len() <= 256 * 1024,
            "the modern text mirror is {} bytes",
            text.len()
        );
        let mirror: Value = serde_json::from_str(text).expect("the mirror is still JSON");
        assert!(
            mirror["events"].is_array(),
            "the mirror keeps the payload's shape"
        );
        let structured = &modern["structuredContent"];
        assert_eq!(structured["events"].as_array().expect("events").len(), 120);
        assert!(
            structured["events"].to_string().len() > 256 * 1024,
            "the fixture is not large enough to exercise the mirror"
        );
        assert!(
            !text.contains("\n  "),
            "the text is compact, not pretty-printed"
        );

        let mut era = Era::Unknown;
        process_request(request("initialize", Some(json!(0)), json!({})), &mut era);
        let legacy = process_request(
            request(
                "tools/call",
                Some(json!(1)),
                json!({ "name": "waylode_ledger_events", "arguments": arguments }),
            ),
            &mut era,
        )
        .expect("answered")
        .result
        .expect("result");
        assert!(legacy.get("structuredContent").is_none());
        let body: Value =
            serde_json::from_str(legacy["content"][0]["text"].as_str().expect("text"))
                .expect("legacy text is JSON");
        assert_eq!(
            body["events"].as_array().expect("events").len(),
            120,
            "a legacy client has only the text; it must not be shortened"
        );
    }

    /// Every declared property the payload carries as `null` must declare
    /// `null` among its types. `validate` reads an optional `null` as an absent
    /// argument, which is right for input; a client checking `structuredContent`
    /// type-checks every present property, so for output it is a violation.
    fn nulls_the_schema_does_not_allow(value: &Value, schema: &Value, path: &str) -> Vec<String> {
        let mut found = Vec::new();
        let (Some(fields), Some(properties)) = (
            value.as_object(),
            schema.get("properties").and_then(Value::as_object),
        ) else {
            return found;
        };
        for (name, sub) in properties {
            let here = format!("{path}/{name}");
            match fields.get(name) {
                Some(Value::Null) if !validate_allows_null(sub) => found.push(here),
                Some(present) => found.extend(nulls_the_schema_does_not_allow(present, sub, &here)),
                None => {}
            }
        }
        found
    }

    /// Pointer to the non-empty list with the most serialized bytes, at any depth.
    fn largest_nonempty_list(
        value: &Value,
        pointer: &mut String,
        best: &mut Option<(usize, String)>,
    ) {
        match value {
            Value::Array(items) => {
                if !items.is_empty() {
                    let size = value.to_string().len();
                    if best.as_ref().is_none_or(|(most, _)| size > *most) {
                        *best = Some((size, pointer.clone()));
                    }
                }
                for (index, item) in items.iter().enumerate() {
                    let mark = pointer.len();
                    pointer.push_str(&format!("/{index}"));
                    largest_nonempty_list(item, pointer, best);
                    pointer.truncate(mark);
                }
            }
            Value::Object(members) => {
                for (key, item) in members {
                    let mark = pointer.len();
                    pointer.push_str(&format!("/{}", key.replace('~', "~0").replace('/', "~1")));
                    largest_nonempty_list(item, pointer, best);
                    pointer.truncate(mark);
                }
            }
            _ => {}
        }
    }

    /// Pointer to the longest string in `value`, at any depth.
    fn longest_string(value: &Value, pointer: &mut String, best: &mut Option<(usize, String)>) {
        match value {
            Value::String(text) => {
                if best.as_ref().is_none_or(|(most, _)| text.len() > *most) {
                    *best = Some((text.len(), pointer.clone()));
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    let mark = pointer.len();
                    pointer.push_str(&format!("/{index}"));
                    longest_string(item, pointer, best);
                    pointer.truncate(mark);
                }
            }
            Value::Object(members) => {
                for (key, item) in members {
                    let mark = pointer.len();
                    pointer.push_str(&format!("/{}", key.replace('~', "~0").replace('/', "~1")));
                    longest_string(item, pointer, best);
                    pointer.truncate(mark);
                }
            }
            _ => {}
        }
    }

    /// Inflate the longest string of a real tool payload to 300 KB of lines (a
    /// log field: every newline costs six bytes once it is escaped into the text
    /// block and again as a string), past the text mirror's half-budget but far
    /// inside the budget, in the modern era. The call must succeed with the
    /// payload whole in `structuredContent` and meet its `outputSchema`; an
    /// error here is a tool that fails on a large field the budget could carry.
    /// False when the payload holds no string.
    fn probe_a_long_string(name: &str, label: &str, schema: &Value, payload: &Value) -> bool {
        let mut best = None;
        longest_string(payload, &mut String::new(), &mut best);
        let Some((_, pointer)) = best else {
            return false;
        };
        let mut inflated = payload.clone();
        if let Some(slot) = inflated.pointer_mut(&pointer) {
            *slot = Value::String("x\n".repeat(150_000));
        }
        let fitted = budget::fit(true, inflated.clone(), budget::tool_budget(&json!(1)))
            .unwrap_or_else(|error| {
                panic!("{name} on {label}: a long string failed: {error:.200}")
            });
        assert_eq!(
            fitted.structured.as_ref(),
            Some(&inflated),
            "{name} on {label}: structuredContent was cut for a string"
        );
        let violations: Vec<String> = validate::validate(&inflated, schema)
            .iter()
            .map(validate::Violation::render)
            .collect();
        assert!(
            violations.is_empty(),
            "{name} on {label}: a long string violates its outputSchema: {violations:?}"
        );
        true
    }

    /// Inflate the largest list of a real tool payload past 200 KiB and fit it
    /// to 64 KiB: the result must still meet the tool's `outputSchema`, say it
    /// was cut, stay inside the budget and keep every top-level key (all seven
    /// facets of an insights snapshot survive). False when the payload holds no
    /// list to inflate.
    fn probe_under_a_small_budget(
        name: &str,
        label: &str,
        schema: &Value,
        payload: &Value,
    ) -> bool {
        const BUDGET: usize = 64 * 1024;
        let mut inflated = payload.clone();
        let mut best = None;
        largest_nonempty_list(&inflated, &mut String::new(), &mut best);
        let Some((_, pointer)) = best else {
            return false;
        };
        let Some(Value::Array(items)) = inflated.pointer_mut(&pointer) else {
            return false;
        };
        for _ in 0..40 {
            if serde_json::to_string(&items).map_or(0, |text| text.len()) > 200_000 {
                break;
            }
            let more = items.clone();
            items.extend(more);
        }
        let fitted = budget::fit(true, inflated.clone(), BUDGET)
            .unwrap_or_else(|error| panic!("{name} on {label}: {error}"));
        let structured = fitted.structured.expect("modern structured content");
        let wire = budget::escaped_len(&fitted.text)
            + serde_json::to_string(&structured)
                .expect("serializes")
                .len();
        assert!(
            wire <= BUDGET,
            "{name} on {label}: {wire} bytes for a {BUDGET} byte budget"
        );
        assert!(
            structured[budget::TRUNCATION_KEY].is_object(),
            "{name} on {label} was cut without saying so"
        );
        let violations: Vec<String> = validate::validate(&structured, schema)
            .iter()
            .map(validate::Violation::render)
            .collect();
        assert!(
            violations.is_empty(),
            "{name} on {label}: the cut payload violates its outputSchema: {violations:?}"
        );
        let nulls = nulls_the_schema_does_not_allow(&structured, schema, "");
        assert!(nulls.is_empty(), "{name} on {label}: {nulls:?}");
        for key in payload.as_object().expect("an object payload").keys() {
            assert!(
                structured.get(key).is_some(),
                "{name} on {label}: the cut dropped {key}"
            );
        }
        true
    }

    fn validate_allows_null(schema: &Value) -> bool {
        match schema.get("type") {
            Some(Value::String(name)) => name == "null",
            Some(Value::Array(names)) => names.iter().any(|n| n == "null"),
            // No `type` constrains nothing.
            None => true,
            _ => false,
        }
    }

    /// Tools whose `outputSchema` is only `{"type":"object"}`, each with why.
    ///
    /// An object-only schema accepts any object, so validating against it
    /// proves nothing; leaving that silent is how "every tool validated" came
    /// to mean "five of them". Each is named here instead, and
    /// `every_advertised_tool_result_matches_its_declared_output_schema` fails
    /// both for a tool missing from this list and for one that no longer
    /// belongs on it.
    ///
    /// Empty now: `waylode_task_view` declares the optional cut record of its
    /// evidence and gap rows, so no tool is object-only.
    const OBJECT_ONLY_OUTPUT_SCHEMAS: &[(&str, &str)] = &[];

    /// Whether a schema declares an array anywhere (`"type": "array"`, alone
    /// or in a type list), at any depth.
    fn schema_declares_array(schema: &Value) -> bool {
        match schema {
            Value::Object(members) => {
                let typed = match members.get("type") {
                    Some(Value::String(name)) => name == "array",
                    Some(Value::Array(names)) => names.iter().any(|n| n == "array"),
                    _ => false,
                };
                typed || members.values().any(schema_declares_array)
            }
            Value::Array(items) => items.iter().any(schema_declares_array),
            _ => false,
        }
    }

    /// Tools the budget probe cannot inflate because their `outputSchema`
    /// declares no array: nothing in the payload is a list to cut, so the 64 KiB
    /// budget has nothing to do beyond the long-string probe, which every one
    /// of them passes. The test checks the claim against the schema.
    const NO_ARRAY_IN_SCHEMA: &[(&str, &str)] = &[
        ("waylode_complete_task", "one task record back, no list"),
        ("waylode_delete_task", "one deletion receipt, no list"),
        ("waylode_browser_open", "one request receipt, no list"),
        (
            "waylode_terminal_exec",
            "one shell command execution outcome, no list",
        ),
        (
            "waylode_terminal_open_file",
            "one open-file split receipt, no list",
        ),
        (
            "waylode_terminal_read",
            "one rendered screen snapshot, no list",
        ),
        ("waylode_terminal_send", "one gated input receipt, no list"),
        (
            "waylode_terminal_close",
            "one child session close receipt, no list",
        ),
        (
            "waylode_worktree_switch",
            "one worktree switch receipt, no list",
        ),
        (
            "waylode_worktree_merge",
            "one merge pipeline receipt, no list",
        ),
        (
            "waylode_worktree_release",
            "one lane release receipt, no list",
        ),
        (
            "waylode_worktree_send_message",
            "one coordination message receipt, no list",
        ),
        ("waylode_inbox_post", "one inbox post receipt, no list"),
        (
            "waylode_inbox_withdraw",
            "one inbox ask withdrawal receipt, no list",
        ),
        (
            "waylode_inbox_answer",
            "one inbox ask answer receipt, no list",
        ),
        (
            "waylode_worktree_overlay_sync",
            "one worktree overlay sync report, no list",
        ),
        (
            "waylode_host_load",
            "one host load / governor / relief status object, no list",
        ),
        (
            "waylode_stack_restack",
            "one restack proposal; its branches are bounded by the stack below one branch",
        ),
        ("waylode_provenance", "one provenance record, no list"),
        ("waylode_landed", "one landing record, no list"),
        ("waylode_pr_review", "one review receipt, no list"),
        ("devmap_status", "one status envelope, no list"),
        ("devmap_preview", "one preview verdict, no list"),
    ];

    /// Tools whose array-bearing payload exists only on macOS (currently none:
    /// terminal orchestration runs cross-platform over `desktop::instance`).
    const PROBED_ON_MACOS_ONLY: &[(&str, &str)] = &[];

    /// Tools whose every answer is macOS-only (`crate::browser::SUPPORTED` and
    /// host Keep Awake session control). Elsewhere each refuses with
    /// "available on macOS only for now", so there is no result to validate.
    fn answered_on_macos_only(repo: &str) -> [(&'static str, Value); 2] {
        [
            (
                "waylode_browser_open",
                json!({ "repo_path": repo, "url": "http://localhost:5173/" }),
            ),
            ("waylode_awake_session", json!({ "action": "end" })),
        ]
    }

    /// Tools whose `outputSchema` declares an array that is empty in every
    /// payload the fixtures reach (no ledger events, no tasks on the board that
    /// the call lists, no dead symbols, no collisions): the probe needs a
    /// non-empty list to inflate, and building a populated fixture per tool
    /// is a separate piece of work. Their long strings are still probed. The
    /// test checks the schema does declare an array, so the claim cannot be a
    /// tool that simply has none.
    const EMPTY_ON_FIXTURES: &[(&str, &str)] = &[
        (
            "waylode_task_view",
            "no evidence or gap rows on the fixture board; the row cut is held by the ledger cap tests",
        ),
        (
            "waylode_merge_conflicts",
            "no two fixture worktrees sit on different commits, so there are no pairs",
        ),
        (
            "waylode_ledger_events",
            "the fixture ledger holds no events; page budgets are held by the ledger page tests",
        ),
        (
            "waylode_turn_checkpoints",
            "no fixture worktree holds a checkpoint; the list and patch bounds are held by the turn_checkpoint engine tests",
        ),
        (
            "waylode_land_proposals",
            "no fixture repository holds a conflict resolution proposal; bounds are held by land_proposals engine tests",
        ),
        (
            "waylode_checkpoint_restore",
            "no fixture repository holds an op snapshot unless recorded; op snapshot bounds are held by git_writer tests",
        ),
        (
            "waylode_import_tasks",
            "no briefs to import, so no imported list",
        ),
        (
            "waylode_merge_queue_plan",
            "no fixture repository has both a DevMap store and the branches to plan, so the plan is degraded and empty",
        ),
        (
            "waylode_pr_execute_plan",
            "asked without the plan it needs, so it refuses before any merge or close; what an approved plan runs is held by the orchestrate tests",
        ),
        (
            "waylode_list_tasks",
            "no list in any payload this test reaches",
        ),
        (
            "waylode_codeintel_impact",
            "the one-generation fixture has no callers",
        ),
        (
            "waylode_codeintel_dependencies",
            "the one-generation fixture has no edges",
        ),
        (
            "waylode_codeintel_trace",
            "the one-generation fixture has no path",
        ),
        (
            "waylode_codeintel_dead_symbols",
            "the one-generation fixture reports none",
        ),
        (
            "devmap_dependencies",
            "the one-generation fixture has no edges",
        ),
        ("devmap_impact", "the one-generation fixture has no callers"),
        ("devmap_trace", "the one-generation fixture has no path"),
        (
            "devmap_dead_symbols",
            "the one-generation fixture reports none",
        ),
        ("devmap_clones", "the one-generation fixture has no clones"),
        (
            "devmap_ask_evidence",
            "the one-generation fixture stores '{}' extraction_json so files is empty",
        ),
        (
            "waylode_terminal_wait",
            "single-child wait probes populate results only in multi-child fan-in mode",
        ),
        (
            "waylode_awake_status",
            "no waiting audio devices, throttled browsers, or warnings in headless fixture",
        ),
        (
            "waylode_awake_session",
            "no waiting audio devices, throttled browsers, or warnings in headless fixture",
        ),
    ];

    fn is_object_only_exempt(name: &str) -> bool {
        OBJECT_ONLY_OUTPUT_SCHEMAS
            .iter()
            .any(|(exempt, _)| *exempt == name)
    }

    /// Starts no agent: a candidate stays running until its result is recorded.
    struct IdleCandidateLauncher;

    impl crate::engine::best_of_n::CandidateLauncher for IdleCandidateLauncher {
        fn launch(
            &self,
            _req: crate::engine::best_of_n::CandidateLaunchRequest,
            _on_complete: crate::engine::best_of_n::OnCandidateComplete,
        ) -> Result<crate::engine::best_of_n::ActiveCandidateHandle, crate::ipc_error::CommandError>
        {
            Ok(crate::engine::best_of_n::ActiveCandidateHandle::new(
                None,
                || {},
            ))
        }
    }

    /// Answers this thread's Best-of-N tool calls from the real daemon handlers,
    /// with a coordinator and launcher of the test's own, until dropped.
    struct InProcessBestOfN;

    impl InProcessBestOfN {
        fn install() -> Self {
            let coordinator = crate::engine::best_of_n::BestOfNCoordinator::new()
                .with_candidate_timeout(std::time::Duration::ZERO);
            let config = crate::daemon::DaemonConfig {
                best_of_n_coordinator: Some(std::sync::Arc::new(coordinator)),
                best_of_n_launcher: Some(std::sync::Arc::new(IdleCandidateLauncher)),
                ..crate::daemon::DaemonConfig::new(None)
            };
            BEST_OF_N_IN_PROCESS.with(|slot| *slot.borrow_mut() = Some(config));
            Self
        }
    }

    impl Drop for InProcessBestOfN {
        fn drop(&mut self) {
            BEST_OF_N_IN_PROCESS.with(|slot| *slot.borrow_mut() = None);
        }
    }

    /// A trusted repository on `main` whose verification is `cargo --version`.
    fn best_of_n_repo() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical fixture");
        let repo = root.to_string_lossy().into_owned();
        let git = |args: &[&str]| crate::test_support::git_stdout(&root, args);
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "Race Probe"]);
        git(&["config", "user.email", "probe@example.com"]);
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::create_dir_all(root.join(".waylode")).expect("mkdir .waylode");
        std::fs::write(
            root.join(".waylode/ci.toml"),
            "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
        )
        .expect("write ci.toml");
        std::fs::write(root.join("lib.rs"), "pub fn v() -> i32 { 1 }\n").expect("write lib");
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "init"]);
        crate::test_support::trust_repo(&root);
        (dir, repo)
    }

    fn best_of_n_start_arguments(repo: &str, title: &str) -> Value {
        json!({
            "repo_path": repo,
            "title": title,
            "prompt": "Change lib.rs",
            "candidates": [
                { "id": "claude-a", "provider": "claude" },
                { "id": "codex-a", "provider": "codex" }
            ],
            "user_consented_multi_agent": true
        })
    }

    #[test]
    fn best_of_n_refuses_the_arguments_and_states_the_daemon_cannot_honour() {
        let start = best_of_n_start_arguments("/r", "t");
        let verify = json!({ "repo_path": "/r", "race_id": "r", "candidate_id": "c" });
        let record = json!({
            "repo_path": "/r", "race_id": "r", "candidate_id": "c", "status": "failed"
        });
        for (tool, base, field, value) in [
            (
                "waylode_best_of_n_start",
                &start,
                "base_branch",
                json!("main"),
            ),
            (
                "waylode_best_of_n_start",
                &start,
                "verify_command",
                json!("true"),
            ),
            (
                "waylode_best_of_n_verify",
                &verify,
                "command",
                json!("true"),
            ),
            (
                "waylode_best_of_n_record_run",
                &record,
                "run_id",
                json!("run-1"),
            ),
            ("waylode_best_of_n_record_run", &record, "tokens", json!(5)),
            (
                "waylode_best_of_n_record_run",
                &record,
                "status",
                json!("pending"),
            ),
            (
                "waylode_best_of_n_record_run",
                &record,
                "status",
                json!("running"),
            ),
        ] {
            assert!(validate_arguments(tool, base).is_ok(), "{tool}: {base}");
            let mut arguments = base.clone();
            arguments[field] = value;
            let error = handle_tool_call(tool, &arguments).expect_err("refused");
            assert!(
                error.starts_with("invalid arguments for") && error.contains(field),
                "{tool} {field}: {error}"
            );
        }
    }

    #[test]
    fn best_of_n_never_records_a_failed_or_cancelled_run_as_a_success() {
        let _daemon = InProcessBestOfN::install();
        let (_dir, repo) = best_of_n_repo();
        let started = handle_tool_call(
            "waylode_best_of_n_start",
            &best_of_n_start_arguments(&repo, "Recorded outcomes"),
        )
        .expect("start");
        let race_id = started["race"]["id"].clone();
        let candidate = started["race"]["candidates"][0]["id"].clone();
        let record = |status: &str, error: Option<&str>| {
            let mut arguments = json!({
                "repo_path": repo,
                "race_id": race_id,
                "candidate_id": candidate,
                "status": status
            });
            if let Some(error) = error {
                arguments["error"] = json!(error);
            }
            handle_tool_call("waylode_best_of_n_record_run", &arguments)
        };
        let recorded = |reply: Result<Value, String>| {
            reply.expect("record_run")["race"]["candidates"][0]["status"].clone()
        };

        for (status, error) in [
            ("failed", None),
            ("failed", Some("")),
            ("failed", Some("crashed")),
            ("cancelled", None),
            ("cancelled", Some("  ")),
        ] {
            assert_eq!(
                recorded(record(status, error)),
                "failed",
                "{status} {error:?}"
            );
        }
        assert_eq!(recorded(record("succeeded", Some(""))), "completed");
        assert_eq!(recorded(record("failed", None)), "failed");

        let refused = record("succeeded", Some("crashed")).expect_err("contradiction");
        assert!(refused.contains("cannot carry an `error`"), "{refused}");
        let listed = handle_tool_call("waylode_best_of_n_list", &json!({ "repo_path": repo }))
            .expect("list");
        assert_eq!(
            listed["races"][0]["candidates"][0]["status"], "failed",
            "a refused call records nothing"
        );
    }

    #[test]
    fn best_of_n_run_error_always_names_a_failure() {
        for status in ["failed", "cancelled"] {
            for given in [None, Some(String::new()), Some(" \n".to_string())] {
                let sent = best_of_n_run_error(status, given).expect(status);
                assert!(sent.is_some_and(|text| !text.trim().is_empty()), "{status}");
            }
            assert_eq!(
                best_of_n_run_error(status, Some("why".to_string())),
                Ok(Some("why".to_string()))
            );
        }
        assert_eq!(best_of_n_run_error("succeeded", None), Ok(None));
        assert!(best_of_n_run_error("succeeded", Some("why".to_string())).is_err());
        assert!(best_of_n_run_error("running", None).is_err());
    }

    /// A tool's result is checked by the client against its `outputSchema`,
    /// and a mismatch fails the whole call. `waylode_change_context` declared
    /// `collisions` an array while it has always returned the collision facet
    /// object, so every call was refused as "data/collisions must be array".
    /// Checked on a healthy repository, on one whose registered worktree has
    /// been deleted (the collision scan fails), and on a path that is not a
    /// repository at all, because the failure paths are where a payload
    /// drifts from its happy-path shape.
    ///
    /// Every advertised tool is held to it, the task-board writers included
    /// (they run as one lifecycle on the healthy repository), and a tool whose
    /// every call errored is a failure, not a skip: this used to `continue`
    /// past an error and require five of the 27 tools, so the other 22 could
    /// drift without a test noticing. The only tools exempt are those named in
    /// [`OBJECT_ONLY_OUTPUT_SCHEMAS`], each with the reason its schema is not
    /// typed here.
    #[test]
    fn every_advertised_tool_result_matches_its_declared_output_schema() {
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .output_locked()
                .expect("git");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        // The Best-of-N tools ask a daemon; this thread's is in-process.
        let _daemon = InProcessBestOfN::install();
        // `task_fixture` leaves this one untrusted: the trust refusal is a
        // failure path of its own.
        let (_untrusted_dir, _profile, untrusted) = task_fixture();

        let healthy_dir = tempfile::tempdir().expect("tempdir");
        let healthy = healthy_dir.path().to_string_lossy().into_owned();
        git(&["init", "-q", &healthy]);
        crate::test_support::trust_repo(healthy_dir.path());

        let broken_dir = tempfile::tempdir().expect("tempdir");
        let broken = broken_dir.path().to_string_lossy().into_owned();
        git(&["init", "-q", &broken]);
        git(&[
            "-C",
            &broken,
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ]);
        crate::test_support::trust_repo(broken_dir.path());
        let doomed_parent = tempfile::tempdir().expect("tempdir");
        let doomed = doomed_parent.path().join("doomed");
        git(&[
            "-C",
            &broken,
            "worktree",
            "add",
            "-q",
            doomed.to_str().unwrap(),
        ]);
        crate::test_support::trust_repo(&doomed);
        std::fs::remove_dir_all(&doomed).expect("remove worktree");
        // And one that exists but cannot be read: its `.git` link points nowhere.
        let unreadable = doomed_parent.path().join("unreadable");
        git(&[
            "-C",
            &broken,
            "worktree",
            "add",
            "-q",
            unreadable.to_str().unwrap(),
        ]);
        crate::test_support::trust_repo(&unreadable);
        std::fs::write(unreadable.join(".git"), "gitdir: /nonexistent/worktree\n")
            .expect("break the worktree link");

        // A ledger that exists and holds no events: `waylode_ledger_events`
        // answers an empty page, whose `next_cursor` has nothing to point at.
        let ledgered_dir = tempfile::tempdir().expect("tempdir");
        let ledgered = ledgered_dir.path().to_string_lossy().into_owned();
        git(&["init", "-q", &ledgered]);
        crate::test_support::trust_repo(ledgered_dir.path());
        let address = crate::ledger::bindings::repository_address(&ledgered).expect("address");
        let _ = crate::ledger::status(&address.anchor);
        assert!(
            crate::ledger::is_initialised(&address.anchor),
            "fixture ledger"
        );

        let missing = "/no/such/gitpulse-output-schema-repo".to_string();

        // One repository with an indexed generation, so the DevMap tools answer
        // with data rather than only their unavailable envelopes.
        let indexed_dir = crate::codeintel::tests::repo_with_one_generation();
        let indexed = indexed_dir.path().to_string_lossy().into_owned();
        crate::test_support::trust_repo(indexed_dir.path());

        let mut validated = std::collections::BTreeSet::new();
        let mut probed = std::collections::BTreeSet::<String>::new();
        let mut strings_probed = std::collections::BTreeSet::<String>::new();
        let mut errors: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        let mut check =
            |name: &str,
             label: &str,
             schema: &Value,
             outcome: Result<Value, String>,
             validated: &mut std::collections::BTreeSet<String>| {
                // An execution error is reported as `isError` text and carries no
                // structured content, so there is no schema to meet. It is recorded
                // rather than skipped: a tool with no successful call is reported
                // below.
                let payload = match outcome {
                    Ok(payload) => payload,
                    Err(error) => {
                        errors
                            .entry(name.to_string())
                            .or_default()
                            .push(format!("{label}: {error}"));
                        return;
                    }
                };
                let violations: Vec<String> = validate::validate(&payload, schema)
                    .iter()
                    .map(validate::Violation::render)
                    .collect();
                assert!(
                violations.is_empty(),
                "{name} on {label} violates its outputSchema: {violations:?}\npayload: {payload}"
            );
                let nulls = nulls_the_schema_does_not_allow(&payload, schema, "");
                assert!(
                    nulls.is_empty(),
                    "{name} on {label} returns null where its outputSchema forbids it: {nulls:?}"
                );
                validated.insert(name.to_string());
                if probe_under_a_small_budget(name, label, schema, &payload) {
                    probed.insert(name.to_string());
                }
                if probe_a_long_string(name, label, schema, &payload) {
                    strings_probed.insert(name.to_string());
                }
            };
        for repo in [&healthy, &broken, &untrusted, &ledgered, &missing, &indexed] {
            for tool in tools() {
                let name = tool["name"].as_str().expect("name");
                // Exempt tools are still run and held to the object schema they
                // declare; only a tool that never succeeds escapes (below).
                if tool["annotations"]["readOnlyHint"] != true {
                    continue;
                }
                let mut arguments = json!({ "repo_path": repo });
                if tool["inputSchema"]["properties"]["targets"].is_object() {
                    arguments["targets"] = json!(["probe_caller"]);
                }
                for extra in [
                    "query",
                    "target",
                    "file_path",
                    "from",
                    "to",
                    "commit_sha",
                    "commit",
                    "task_id",
                    "symptom",
                    "since",
                    "file",
                    "content",
                    "child_session_id",
                    "for_peer",
                ] {
                    if tool["inputSchema"]["properties"][extra].is_object() {
                        arguments[extra] = json!("probe");
                    }
                }
                check(
                    name,
                    repo,
                    &tool["outputSchema"],
                    handle_tool_call(name, &arguments),
                    &mut validated,
                );
            }
        }

        // The writers, as the lifecycle an agent runs: file two tasks, import
        // briefs, finish one, merge the other into it, delete a third. Each
        // reply is held to the schema the tool advertises. The task profile is
        // the fixture's own (`PROFILE_OVERRIDE`), so nothing here touches a
        // real board.
        let schema_of = |name: &str| -> Value {
            tools()
                .into_iter()
                .find(|tool| tool["name"] == name)
                .map(|tool| tool["outputSchema"].clone())
                .unwrap_or_else(|| panic!("{name} is not advertised"))
        };
        let mut call_writer = |name: &str,
                               arguments: Value,
                               validated: &mut std::collections::BTreeSet<String>|
         -> Option<Value> {
            let outcome = handle_tool_call(name, &arguments);
            let ok_value = outcome.as_ref().ok().cloned();
            check(
                name,
                "the writer lifecycle",
                &schema_of(name),
                outcome,
                validated,
            );
            ok_value
        };
        for (idx, (task, title)) in [
            ("gp-schema-first", "Rotate the signing keys"),
            ("gp-schema-second", "Paginate the activity feed"),
            ("gp-schema-third", "Compress the ledger archives"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut args = json!({
                "repo_path": healthy,
                "task_id": task,
                "title": title,
                "status": "ready",
                "priority": 2
            });
            if idx == 0 {
                args["subtasks"] = json!(["Verify signing key rotation"]);
            }
            call_writer("waylode_add_task", args, &mut validated);
        }
        call_writer(
            "waylode_import_tasks",
            json!({ "repo_path": healthy }),
            &mut validated,
        );
        {
            let store_dir = std::path::Path::new(&healthy).join(".devcouncil");
            std::fs::create_dir_all(&store_dir).expect("mkdir .devcouncil");
            let store = dc_store::Store::open(store_dir.join("state.sqlite"))
                .expect("open dc-store for schema probe");
            crate::tasks::plant_task::plant(&store, "gp-schema-symbols", "ready", "{}");
        }
        call_writer(
            "waylode_set_task_symbols",
            json!({
                "repo_path": healthy,
                "task_id": "gp-schema-symbols",
                "planned_symbols": ["src/lib.rs::probe"]
            }),
            &mut validated,
        );
        call_writer(
            "waylode_complete_task",
            json!({ "repo_path": healthy, "task_id": "gp-schema-first", "status": "review", "summary": "schema probe" }),
            &mut validated,
        );
        call_writer(
            "waylode_merge_tasks",
            json!({
                "repo_path": healthy,
                "into_task_id": "gp-schema-first",
                "sources": [{ "task_id": "gp-schema-second" }],
                "reason": "schema probe: duplicate of the first"
            }),
            &mut validated,
        );
        call_writer(
            "waylode_delete_task",
            json!({ "repo_path": healthy, "task_id": "gp-schema-third", "reason": "schema probe cleanup" }),
            &mut validated,
        );

        // Exercise the policy-gated worktree lifecycle inside a dedicated nested
        // sandbox so sibling worktree directories (`../{{ repo }}.{{ branch }}`)
        // stay inside `wt_sandbox` and never leak into `/tmp`.
        let wt_sandbox = tempfile::tempdir().expect("tempdir");
        let wt_repo_dir = wt_sandbox.path().join("wt-schema-repo");
        std::fs::create_dir_all(wt_repo_dir.join("node_modules/pkg")).expect("mkdir node_modules");
        std::fs::create_dir_all(wt_repo_dir.join("src")).expect("mkdir src");
        std::fs::write(wt_repo_dir.join(".gitignore"), "node_modules/\ntarget/\n")
            .expect("write gitignore");
        std::fs::write(wt_repo_dir.join("README.md"), "# schema probe\n").expect("write readme");
        std::fs::write(wt_repo_dir.join("src/lib.rs"), "pub fn probe() {}\n").expect("write src");
        std::fs::write(
            wt_repo_dir.join("node_modules/pkg/index.js"),
            b"module.exports = 1;\n",
        )
        .expect("write cached module");
        let wt_repo = wt_repo_dir.to_string_lossy().into_owned();
        git(&["init", "-q", "-b", "main", &wt_repo]);
        git(&["-C", &wt_repo, "config", "user.name", "Schema Probe"]);
        git(&["-C", &wt_repo, "config", "user.email", "probe@example.com"]);
        git(&[
            "-C",
            &wt_repo,
            "add",
            ".gitignore",
            "README.md",
            "src/lib.rs",
        ]);
        git(&[
            "-C",
            &wt_repo,
            "-c",
            "user.name=Schema Probe",
            "-c",
            "user.email=probe@example.com",
            "commit",
            "-q",
            "-m",
            "init",
        ]);
        crate::test_support::trust_repo(&wt_repo_dir);

        let created_merge = call_writer(
            "waylode_worktree_create",
            json!({
                "repo_path": wt_repo,
                "branch": "feat/schema-merge",
                "share_cache": false
            }),
            &mut validated,
        )
        .expect("waylode_worktree_create succeeds");
        let wt_merge_path = created_merge["worktree_path"]
            .as_str()
            .expect("worktree_path string")
            .to_string();
        call_writer(
            "waylode_worktree_switch",
            json!({ "repo_path": wt_repo, "branch": "feat/schema-merge" }),
            &mut validated,
        );
        call_writer(
            "waylode_worktree_isolate",
            json!({ "repo_path": wt_repo, "worktree_path": wt_merge_path }),
            &mut validated,
        );
        std::fs::write(
            std::path::Path::new(&wt_merge_path).join("feature.txt"),
            "agent lane output\n",
        )
        .expect("write feature");
        call_writer(
            "waylode_worktree_overlay_sync",
            json!({ "repo_path": wt_repo, "worktree_path": wt_merge_path }),
            &mut validated,
        );
        call_writer(
            "waylode_worktree_claim",
            json!({
                "repo_path": wt_repo,
                "agent_id": "agent-alpha",
                "branch": "main",
                "claimed_files": ["src/lib.rs"],
                "claimed_symbols": ["probe"]
            }),
            &mut validated,
        );
        call_writer(
            "waylode_worktree_claim",
            json!({
                "repo_path": wt_repo,
                "agent_id": "agent-beta",
                "branch": "main",
                "claimed_files": ["src/lib.rs"]
            }),
            &mut validated,
        );
        call_writer(
            "waylode_worktree_claim",
            json!({
                "repo_path": wt_repo,
                "agent_id": "agent-ephemeral",
                "branch": "feat/schema-merge",
                "worktree_path": wt_merge_path
            }),
            &mut validated,
        );
        call_writer(
            "waylode_worktree_release",
            json!({
                "repo_path": wt_repo,
                "agent_id": "agent-ephemeral"
            }),
            &mut validated,
        );
        call_writer(
            "waylode_worktree_send_message",
            json!({
                "repo_path": wt_repo,
                "from_agent": "agent-alpha",
                "to_agent": "agent-beta",
                "kind": "conflict_warning",
                "body": "Both lanes claimed src/lib.rs; coordinating edit order",
                "branch": "main"
            }),
            &mut validated,
        );
        // The app `waylode_browser_open` asks is a mailbox this test claims in
        // its hermetic profile (HOME is rewritten per process, never the
        // developer's), so the tool's success result is validated too, and
        // what the app receives is checked.
        {
            use crate::desktop::instance::{claim, Claim};
            // A short temp profile of the test's own: never the developer's,
            // and short enough for the mailbox's socket path.
            let profile = tempfile::Builder::new()
                .prefix("gpb")
                .tempdir()
                .expect("a profile directory");
            crate::browser::TEST_PROFILE
                .with(|slot| *slot.borrow_mut() = Some(profile.path().to_path_buf()));
            let owner = match claim(profile.path(), std::time::Duration::from_secs(2)) {
                Claim::Primary(owner) => owner,
                _ => panic!("the test owns its profile's mailbox"),
            };
            assert_eq!(owner.mailbox_error(), None, "the mailbox is bound");
            #[cfg(target_os = "macos")]
            {
                use crate::desktop::instance::Request;
                let (sent, received) = std::sync::mpsc::channel();
                let sent = std::sync::Mutex::new(sent);
                owner.attach(move |request| {
                    let _ = sent.lock().unwrap().send(request);
                });
                let arguments =
                    json!({ "repo_path": wt_repo, "url": " http://localhost:5173/app " });
                if let Err(error) = handle_tool_call("waylode_browser_open", &arguments) {
                    panic!("waylode_browser_open failed against the test's own mailbox: {error}");
                }
                // Drain the probe call's delivery before the validated one.
                let _ = received.recv_timeout(std::time::Duration::from_secs(5));
                let receipt = call_writer("waylode_browser_open", arguments, &mut validated);
                assert_eq!(
                    receipt.as_ref().map(|r| r["url"].clone()),
                    Some(json!("http://localhost:5173/app")),
                    "{receipt:?}"
                );
                match received.recv_timeout(std::time::Duration::from_secs(5)) {
                    Ok(Request::Browse { repo, url }) => {
                        assert_eq!(url, "http://localhost:5173/app");
                        assert_eq!(
                            Some(repo.as_str()),
                            receipt.as_ref().and_then(|r| r["repo_path"].as_str())
                        );
                    }
                    other => panic!("the app received {other:?}"),
                }
                let remote = handle_tool_call(
                    "waylode_browser_open",
                    &json!({ "repo_path": wt_repo, "url": "https://example.com/" }),
                );
                assert!(
                    remote.as_ref().is_err_and(|e| e.contains("loopback")),
                    "a remote URL is refused: {remote:?}"
                );
            }

            // Attach an in-process terminal orchestrator to the same hermetic
            // mailbox so all 6 `gitpulse_terminal_*` tools (3 writers + 3 readers,
            // including `waylode_terminal_list`'s `children` array budget probe)
            // are validated end-to-end over the real Unix socket.
            let term_state = std::sync::Arc::new(crate::terminal::TerminalSessions::default());
            let term_ui =
                std::sync::Arc::new(crate::terminal::orchestrate::tests::TestUiSink::default());
            let parent_id = "term-99999-1";
            let parent_token = term_state
                .orchestration
                .register_test_parent(parent_id, std::path::Path::new(&wt_repo));
            {
                let term_state = std::sync::Arc::clone(&term_state);
                let term_ui = std::sync::Arc::clone(&term_ui);
                owner.attach_terminal_orchestrate(std::sync::Arc::new(move |call| {
                    crate::terminal::orchestrate::execute(&term_state, &*term_ui, call)
                }));
            }
            let mut spawn = json!({
                "repo_path": wt_repo,
                "launcher": "shell",
                "title": "mcp-schema-child",
                "split": true,
                "caller_session_id": parent_id,
                "caller_token": parent_token,
            });
            // The lanes claimed above hold an unscoped launch in the same
            // checkout. That refusal is an answer too and has to fit the schema.
            let held = call_writer("waylode_terminal_spawn", spawn.clone(), &mut validated)
                .expect("a held launch is answered");
            assert_eq!(held["refused"], true, "{held}");
            assert_eq!(held["code"], "preflight_conflict", "{held}");
            assert!(
                held["reason"].as_str().is_some_and(|r| !r.is_empty()),
                "{held}"
            );
            spawn["force"] = json!(true);
            let spawned_child = call_writer("waylode_terminal_spawn", spawn, &mut validated)
                .expect("waylode_terminal_spawn succeeds");
            let child_id = spawned_child["child_session_id"]
                .as_str()
                .unwrap_or_else(|| panic!("no child was started: {spawned_child}"))
                .to_string();

            call_writer(
                "waylode_terminal_open_file",
                json!({
                    "repo_path": wt_repo,
                    "path": "src/lib.rs",
                    "line": 1,
                    "column": 1,
                    "caller_session_id": parent_id,
                    "caller_token": parent_token,
                }),
                &mut validated,
            );
            #[cfg(windows)]
            let send_cmd = "echo MCP_SCHEMA_READY_77";
            #[cfg(not(windows))]
            let send_cmd = "printf 'MCP_SCHEMA_READY_77\\n'";
            call_writer(
                "waylode_terminal_send",
                json!({
                    "repo_path": wt_repo,
                    "child_session_id": child_id,
                    "input": send_cmd,
                    "append_newline": true,
                    "caller_session_id": parent_id,
                    "caller_token": parent_token,
                }),
                &mut validated,
            );

            call_writer(
                "waylode_terminal_wait",
                json!({
                    "repo_path": wt_repo,
                    "child_session_id": child_id,
                    "timeout_ms": 8000,
                    "pattern": "MCP_SCHEMA_READY_77",
                    "caller_session_id": parent_id,
                    "caller_token": parent_token,
                }),
                &mut validated,
            );
            call_writer(
                "waylode_terminal_read",
                json!({
                    "repo_path": wt_repo,
                    "child_session_id": child_id,
                    "max_lines": 40,
                    "caller_session_id": parent_id,
                    "caller_token": parent_token,
                }),
                &mut validated,
            );
            call_writer(
                "waylode_terminal_list",
                json!({
                    "repo_path": wt_repo,
                    "caller_session_id": parent_id,
                    "caller_token": parent_token,
                }),
                &mut validated,
            );
            #[cfg(windows)]
            let exec_cmd = "echo MCP_EXEC_READY_88";
            #[cfg(not(windows))]
            let exec_cmd = "printf 'MCP_EXEC_READY_88\\n'";
            let exec_out = call_writer(
                "waylode_terminal_exec",
                json!({
                    "repo_path": wt_repo,
                    "command": exec_cmd,
                    "timeout_ms": 8000,
                    "keep_open": false,
                    "split": false,
                    "caller_session_id": parent_id,
                    "caller_token": parent_token,
                }),
                &mut validated,
            )
            .expect("waylode_terminal_exec succeeds");
            assert_eq!(exec_out["exit_code"], 0, "{exec_out}");
            assert!(
                exec_out["text"]
                    .as_str()
                    .unwrap()
                    .contains("MCP_EXEC_READY_88"),
                "{exec_out}"
            );
            let pooled_child = call_writer(
                "waylode_terminal_spawn",
                json!({
                    "repo_path": wt_repo,
                    "launcher": "shell",
                    "title": "mcp-schema-pool-child",
                    "force": true,
                    "split": false,
                    "outlive_parent": true,
                    "pool_id": "mcp-schema-pool",
                    "caller_session_id": parent_id,
                    "caller_token": parent_token,
                }),
                &mut validated,
            )
            .expect("waylode_terminal_spawn (pooled) succeeds");
            let pooled_child_id = pooled_child["child_session_id"]
                .as_str()
                .expect("pooled child_session_id")
                .to_string();
            let pool_token = pooled_child["pool_token"]
                .as_str()
                .expect("pool_token")
                .to_string();
            let parent2_id = "term-99999-2";
            let parent2_token = term_state
                .orchestration
                .register_test_parent(parent2_id, std::path::Path::new(&wt_repo));
            let adopt_out = call_writer(
                "waylode_terminal_adopt_pool",
                json!({
                    "repo_path": wt_repo,
                    "pool_id": "mcp-schema-pool",
                    "pool_token": pool_token,
                    "caller_session_id": parent2_id,
                    "caller_token": parent2_token,
                }),
                &mut validated,
            )
            .expect("waylode_terminal_adopt_pool succeeds");
            assert_eq!(adopt_out["adopted_count"], 1, "{adopt_out}");

            call_writer(
                "waylode_terminal_close",
                json!({
                    "repo_path": wt_repo,
                    "child_session_id": child_id,
                    "caller_session_id": parent_id,
                    "caller_token": parent_token,
                }),
                &mut validated,
            );

            let _ = crate::terminal::kill_session(
                &term_state,
                &child_id,
                crate::terminal::KillOrigin::Unspecified,
            );
            let _ = crate::terminal::kill_session(
                &term_state,
                &pooled_child_id,
                crate::terminal::KillOrigin::Unspecified,
            );
            #[cfg(target_os = "macos")]
            {
                owner.attach_awake_status(std::sync::Arc::new(|| {
                    serde_json::to_value(crate::desktop::awake::status_from_disk())
                        .map_err(|e| e.to_string())
                }));
                owner.attach_awake_session(std::sync::Arc::new(|_| {
                    serde_json::to_value(crate::desktop::awake::status_from_disk())
                        .map_err(|e| e.to_string())
                }));
                // The `awake` family starts off; this probe validates the answer
                // the tool gives once it is on.
                with_awake_family_on(|| {
                    call_writer(
                        "waylode_awake_session",
                        json!({ "action": "end" }),
                        &mut validated,
                    )
                });
            }
            drop(owner);
            crate::browser::TEST_PROFILE.with(|slot| *slot.borrow_mut() = None);
        }
        call_writer(
            "waylode_inbox_post",
            json!({
                "repo_path": wt_repo,
                "from_agent": "agent-alpha",
                "thread_key": "probe-thread",
                "kind": "ask",
                "body": "Should we refactor the module?",
            }),
            &mut validated,
        );
        call_writer(
            "waylode_inbox_withdraw",
            json!({
                "repo_path": wt_repo,
                "from_agent": "agent-alpha",
                "thread_key": "probe-thread",
                "reason": "Resolved by direct implementation",
            }),
            &mut validated,
        );
        call_writer(
            "waylode_inbox_answer",
            json!({
                "repo_path": wt_repo,
                "from_agent": "agent-beta",
                "thread_key": "probe-thread",
                "body": "Confirmed refactor plan looks clean",
            }),
            &mut validated,
        );
        call_writer(
            "waylode_kickoff_agent",
            json!({
                "repo_path": wt_repo,
                "from_agent": "agent-alpha",
                "to_agent": "worker-agy",
                "task_id": "gp-subtask-1",
                "provider": "agy",
                "branch": "main",
                "instructions": "Implement the ACP adapter subtask",
                "claimed_files": ["src/lib.rs"],
            }),
            &mut validated,
        );
        call_writer(
            "waylode_agent_register",
            json!({
                "repo_path": wt_repo,
                "provider": "agy",
                "surface": "terminal",
                "provider_session_id": "99999999-9999-4999-8999-999999999999",
                "role": "schema-worker",
                "wake_mode": "auto",
                "pid": std::process::id(),
                "claimed_files": ["src/lib.rs"],
            }),
            &mut validated,
        );
        call_writer(
            "waylode_agent_send",
            json!({
                "repo_path": wt_repo,
                "from_peer": "claude:schema-lead",
                "to_peer": "schema-worker",
                "body": "Coordinate schema verification on src/lib.rs.",
                "thread_key": "schema-a2a-thread",
            }),
            &mut validated,
        );
        call_writer(
            "waylode_agent_send",
            json!({
                "repo_path": wt_repo,
                "from_peer": "claude:schema-lead",
                "to_peer": "all",
                "body": "Broadcast schema verification notice.",
                "thread_key": "schema-a2a-broadcast",
            }),
            &mut validated,
        );
        let handed = call_writer(
            "waylode_agent_handoff",
            json!({
                "repo_path": wt_repo,
                "from_peer": "claude:schema-lead",
                "to_peer": "schema-worker",
                "title": "Schema probe handoff",
                "acceptance": ["Schema probe verified"],
                "files": ["src/lib.rs"],
                "handoff_id": "schema-probe-handoff",
            }),
            &mut validated,
        )
        .expect("the probe handoff is delivered");
        // Only the peer the handoff was stored for may answer it, so the result is sent as that
        // peer, with the handoff's own base as the head: a result with a head reports
        // commits_ahead and a non-empty reasons list, which is what the budget probe inflates.
        call_writer(
            "waylode_agent_result",
            json!({
                "repo_path": wt_repo,
                "from_peer": handed["to_peer"],
                "handoff_id": "schema-probe-handoff",
                "status": "blocked",
                "head_oid": handed["base_oid"],
                "summary": "Probe result",
            }),
            &mut validated,
        )
        .expect("the addressee's result is accepted");
        call_writer(
            "waylode_agent_peek",
            json!({
                "repo_path": wt_repo,
                "for_peer": "schema-worker",
            }),
            &mut validated,
        );
        call_writer(
            "waylode_agent_status",
            json!({
                "repo_path": wt_repo,
                "thread_key": "schema-a2a-thread",
            }),
            &mut validated,
        );
        call_writer(
            "waylode_agent_inbox",
            json!({
                "repo_path": wt_repo,
                "for_peer": "schema-worker",
                "ack": false,
            }),
            &mut validated,
        );
        call_writer(
            "waylode_agent_wait",
            json!({
                "repo_path": wt_repo,
                "for_peer": "schema-worker",
                "timeout_ms": 50,
                "ack": true,
            }),
            &mut validated,
        );
        call_writer(
            "waylode_agent_peers",
            json!({
                "repo_path": wt_repo,
            }),
            &mut validated,
        );
        call_writer(
            "waylode_agent_deregister",
            json!({
                "repo_path": wt_repo,
                "peer_id": "99999999-9999-4999-8999-999999999999",
                "release_lane": true,
            }),
            &mut validated,
        );
        // Exercise structured handoff offer + list (populates `handoffs` array) and
        // atomic claim transfer (populates `transferred_files` array).
        call_writer(
            "waylode_agent_handoff",
            json!({
                "repo_path": wt_repo,
                "action": "offer",
                "from_peer": "claude:schema-lead",
                "to_peer": "agy:schema-impl",
                "title": "Schema handoff probe",
                "summary": "Review README.md changes",
                "files": ["README.md"],
            }),
            &mut validated,
        );
        call_writer(
            "waylode_agent_handoff",
            json!({
                "repo_path": wt_repo,
                "action": "list",
            }),
            &mut validated,
        );
        call_writer(
            "waylode_worktree_claim",
            json!({
                "repo_path": wt_repo,
                "agent_id": "claude:transfer-from",
                "branch": "main",
                "worktree_path": wt_repo,
                "claimed_files": ["README.md"],
            }),
            &mut validated,
        );
        call_writer(
            "waylode_claim_transfer",
            json!({
                "repo_path": wt_repo,
                "from_peer": "claude:transfer-from",
                "to_peer": "agy:transfer-to",
                "files": ["README.md"],
                "worktree_path": wt_repo,
            }),
            &mut validated,
        );
        call_writer(
            "waylode_session_teardown",
            json!({
                "repo_path": wt_repo,
                "terminal_session_id": "term-schema-dry",
                "mode": "single",
                "dry_run": true,
            }),
            &mut validated,
        );
        call_writer(
            "waylode_worktree_commit",
            json!({
                "repo_path": wt_repo,
                "worktree_path": wt_merge_path,
                "paths": ["feature.txt"],
                "message": "feat: schema merge lane",
            }),
            &mut validated,
        );
        call_writer(
            "waylode_worktree_merge",
            json!({
                "repo_path": wt_repo,
                "source_branch": "feat/schema-merge",
                "target_branch": "main",
                "squash": true,
                "remove_worktree": true
            }),
            &mut validated,
        );
        let created_batch = call_writer(
            "waylode_worktree_create",
            json!({
                "repo_path": wt_repo,
                "branch": "feat/schema-batch",
                "share_cache": false
            }),
            &mut validated,
        )
        .expect("waylode_worktree_create batch succeeds");
        let wt_batch_path = created_batch["worktree_path"]
            .as_str()
            .expect("batch worktree_path")
            .to_string();
        std::fs::write(
            std::path::Path::new(&wt_batch_path).join("batch.txt"),
            "batch lane output\n",
        )
        .expect("write batch file");
        call_writer(
            "waylode_worktree_commit",
            json!({
                "repo_path": wt_repo,
                "worktree_path": wt_batch_path,
                "paths": ["batch.txt"],
                "message": "feat: schema batch lane",
            }),
            &mut validated,
        );
        call_writer(
            "waylode_worktree_merge_batch",
            json!({
                "repo_path": wt_repo,
                "target_branch": "main",
                "lanes": [{
                    "branch": "feat/schema-batch",
                    "worktree_path": wt_batch_path,
                    "squash": true,
                    "verify_in_scratch": false
                }],
                "remove_worktrees": true
            }),
            &mut validated,
        );
        call_writer(
            "waylode_land_proposals",
            json!({
                "repo_path": wt_repo,
                "action": "list",
            }),
            &mut validated,
        );
        let created_stack = call_writer(
            "waylode_worktree_create",
            json!({
                "repo_path": wt_repo,
                "branch": "feat/schema-stack",
                "share_cache": false
            }),
            &mut validated,
        )
        .expect("waylode_worktree_create stack succeeds");
        let wt_stack_path = created_stack["worktree_path"]
            .as_str()
            .expect("stack worktree_path")
            .to_string();
        std::fs::write(
            std::path::Path::new(&wt_stack_path).join("stack.txt"),
            "stack work\n",
        )
        .expect("write stack file");
        call_writer(
            "waylode_worktree_commit",
            json!({
                "repo_path": wt_repo,
                "worktree_path": wt_stack_path,
                "paths": ["stack.txt"],
                "message": "feat: stack commit",
            }),
            &mut validated,
        );
        // Remove the linked worktree before restacking so git can update the branch ref cleanly.
        let _ = crate::engine::worktree::remove_worktree(&wt_repo, &wt_stack_path, false);
        call_writer(
            "waylode_stack_restack",
            json!({
                "repo_path": wt_repo,
                "branch": "feat/schema-stack",
                "onto": "main",
            }),
            &mut validated,
        );
        call_writer(
            "waylode_checkpoint_restore",
            json!({
                "repo_path": wt_repo,
                "list_op_snapshots": true,
            }),
            &mut validated,
        );
        call_writer(
            "waylode_worktree_create",
            json!({
                "repo_path": wt_repo,
                "branch": "feat/schema-prune",
                "sparse_paths": ["src"],
                "share_cache": false
            }),
            &mut validated,
        );
        call_writer(
            "waylode_worktree_prune",
            json!({
                "repo_path": wt_repo,
                "dry_run": false,
                "reap_processes": false
            }),
            &mut validated,
        );

        // One small race through all seven Best-of-N tools, against the real
        // daemon handlers. The second race exists to be cancelled.
        {
            let (_race_dir, race_repo) = best_of_n_repo();
            let started = call_writer(
                "waylode_best_of_n_start",
                best_of_n_start_arguments(&race_repo, "Schema race"),
                &mut validated,
            )
            .expect("waylode_best_of_n_start succeeds");
            let race_id = started["race"]["id"].clone();
            let lanes = &started["race"]["candidates"];
            let winner = lanes[0]["id"].clone();
            let winner_path = lanes[0]["worktree_path"]
                .as_str()
                .expect("candidate worktree_path")
                .to_string();
            std::fs::write(
                std::path::Path::new(&winner_path).join("lib.rs"),
                "pub fn v() -> i32 { 2 }\n",
            )
            .expect("write candidate change");
            git(&["-C", &winner_path, "add", "lib.rs"]);
            git(&["-C", &winner_path, "commit", "-q", "-m", "candidate"]);
            for (candidate, status) in [(&winner, "succeeded"), (&lanes[1]["id"], "failed")] {
                call_writer(
                    "waylode_best_of_n_record_run",
                    json!({
                        "repo_path": race_repo,
                        "race_id": race_id,
                        "candidate_id": candidate,
                        "status": status,
                        "elapsed_ms": 10,
                        "cost_usd": 0.01
                    }),
                    &mut validated,
                )
                .expect("waylode_best_of_n_record_run succeeds");
            }
            let lane_arguments = json!({
                "repo_path": race_repo,
                "race_id": race_id,
                "candidate_id": winner
            });
            call_writer(
                "waylode_best_of_n_verify",
                lane_arguments.clone(),
                &mut validated,
            )
            .expect("waylode_best_of_n_verify succeeds");
            call_writer(
                "waylode_best_of_n_compare",
                json!({ "repo_path": race_repo, "race_id": race_id }),
                &mut validated,
            )
            .expect("waylode_best_of_n_compare succeeds");
            call_writer(
                "waylode_best_of_n_list",
                json!({ "repo_path": race_repo }),
                &mut validated,
            )
            .expect("waylode_best_of_n_list succeeds");
            let promoted = call_writer("waylode_best_of_n_promote", lane_arguments, &mut validated)
                .expect("waylode_best_of_n_promote succeeds");
            assert_eq!(promoted["result"]["race"]["status"], "promoted");
            let second = call_writer(
                "waylode_best_of_n_start",
                best_of_n_start_arguments(&race_repo, "Cancelled race"),
                &mut validated,
            )
            .expect("second race starts");
            let cancelled = call_writer(
                "waylode_best_of_n_cancel",
                json!({ "repo_path": race_repo, "race_id": second["race"]["id"] }),
                &mut validated,
            )
            .expect("waylode_best_of_n_cancel succeeds");
            assert_eq!(cancelled["race"]["status"], "cancelled");
        }

        // The pull request tools ask `gh`, so they get one that answers for a
        // repository with one pull request and nobody's sign-in.
        {
            let gh = tempfile::tempdir().expect("tempdir");
            let pull_request = json!({
                "number": 7, "title": "T", "body": "B", "state": "OPEN", "isDraft": false,
                "url": "https://github.com/acme/r/pull/7", "author": { "login": "ada" },
                "headRefName": "feat/schema-stack", "baseRefName": "main",
                "headRefOid": "b".repeat(40), "additions": 3, "deletions": 1, "changedFiles": 2,
                "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN", "reviewDecision": null,
                "statusCheckRollup": [
                    { "name": "test", "conclusion": "SUCCESS", "status": "COMPLETED" }
                ],
            });
            let view = gh.path().join("view.json");
            let list = gh.path().join("list.json");
            std::fs::write(&view, pull_request.to_string()).expect("view answer");
            std::fs::write(&list, json!([pull_request]).to_string()).expect("list answer");
            let quoted = crate::test_support::sh_quote;
            let bin = gh.path().join("bin");
            crate::test_support::write_path_stub(
                &bin,
                "gh",
                &format!(
                    "#!/bin/sh\n\
                     case \"$1 $2\" in\n\
                     --version*) echo 'gh version 2.102.0';;\n\
                     'pr view') cat {};;\n\
                     'pr list') cat {};;\n\
                     *) echo https://github.com/acme/r/pull/7;;\n\
                     esac\n",
                    quoted(&view),
                    quoted(&list)
                ),
                &format!(
                    "@echo off\r\n\
                     if \"%~1\"==\"--version\" (echo gh version 2.102.0& exit /b 0)\r\n\
                     if \"%~2\"==\"view\" (type \"{}\"& exit /b 0)\r\n\
                     if \"%~2\"==\"list\" (type \"{}\"& exit /b 0)\r\n\
                     echo https://github.com/acme/r/pull/7\r\n",
                    view.display(),
                    list.display()
                ),
            );
            let serial = crate::test_support::env::env_serial();
            let _env = crate::test_support::env::bind_env(&serial)
                .set("PATH", crate::test_support::prepend_path_dir(&bin));
            git(&[
                "-C",
                &wt_repo,
                "remote",
                "add",
                "origin",
                "https://github.com/acme/r.git",
            ]);
            // The pull request as a sync would have fetched it.
            git(&[
                "-C",
                &wt_repo,
                "update-ref",
                "refs/waylode/pr/7/head",
                "feat/schema-stack",
            ]);
            for (name, arguments) in [
                ("waylode_pr_list", json!({ "repo_path": wt_repo })),
                (
                    "waylode_pr_view",
                    json!({ "repo_path": wt_repo, "number": 7 }),
                ),
                (
                    "waylode_pr_checks",
                    json!({ "repo_path": wt_repo, "number": 7 }),
                ),
                (
                    "waylode_pr_create",
                    json!({
                        "repo_path": wt_repo,
                        "title": "T",
                        "base": "release",
                        "override_preflight": true,
                        "override_reason": "schema fixture",
                    }),
                ),
                (
                    "waylode_pr_review",
                    json!({
                        "repo_path": wt_repo,
                        "number": 7,
                        "verdict": "comment",
                        "body": "B",
                    }),
                ),
                (
                    "waylode_pr_merge",
                    json!({
                        "repo_path": wt_repo,
                        "number": 7,
                        "head_oid": "b".repeat(40),
                        "override_preflight": true,
                        "override_reason": "schema fixture",
                    }),
                ),
                (
                    "waylode_pr_sync",
                    json!({ "repo_path": wt_repo, "offline": true }),
                ),
                ("waylode_pr_list_refs", json!({ "repo_path": wt_repo })),
                ("waylode_pr_cluster", json!({ "repo_path": wt_repo })),
                ("waylode_pr_execute_plan", json!({ "repo_path": wt_repo })),
            ] {
                call_writer(name, arguments, &mut validated);
            }
            git(&["-C", &wt_repo, "remote", "remove", "origin"]);
        }

        // And the readers that depend on those tasks or agent lanes existing.
        for name in ["waylode_list_tasks", "waylode_get_task"] {
            let tool = tools()
                .into_iter()
                .find(|tool| tool["name"] == name)
                .unwrap();
            let arguments = json!({ "repo_path": healthy, "task_id": "gp-schema-first" });
            check(
                name,
                "the task-board lifecycle",
                &tool["outputSchema"],
                handle_tool_call(name, &arguments),
                &mut validated,
            );
        }
        {
            use crate::engine::campaign_formal::{
                resolve_campaign_state_path, CampaignController, LaneRole, LeaseMode, LeaseScope,
            };
            let (wt_path_buf, state_path) =
                resolve_campaign_state_path(&wt_repo).expect("campaign path");
            let schema_c0 =
                crate::engine::git_cli::git_text(&wt_path_buf, &["rev-parse", "HEAD~1"])
                    .expect("schema c0")
                    .trim()
                    .to_string();
            let schema_c1 = crate::engine::git_cli::git_text(&wt_path_buf, &["rev-parse", "HEAD"])
                .expect("schema c1")
                .trim()
                .to_string();
            let mut ctrl = CampaignController::try_new(&schema_c0).expect("genesis");
            ctrl.register_lane("worker-a", LaneRole::Worker)
                .expect("worker-a");
            ctrl.register_lane("worker-b", LaneRole::Worker)
                .expect("worker-b");
            ctrl.register_lane("integrator", LaneRole::Integrator)
                .expect("integrator");
            ctrl.acquire_leases(
                "worker-a",
                LeaseMode::Write,
                vec![LeaseScope::dir("src/auth").expect("scope")],
            )
            .expect("lease a");
            ctrl.acquire_leases(
                "worker-b",
                LeaseMode::Write,
                vec![LeaseScope::file("src/lib.rs").expect("scope")],
            )
            .expect("lease b");
            ctrl.post_bulletin("worker-a", "handoff", "schema fixture bulletin entry")
                .expect("bulletin");
            let pid = ctrl
                .stage_proposal("worker-a", &schema_c0, &["src/auth/mod.rs"])
                .expect("proposal");
            ctrl.commit_target_branch("integrator", pid, &schema_c0, &schema_c1, true)
                .expect("commit");
            ctrl.save_verified_atomic(&state_path)
                .expect("save campaign");
        }
        for name in [
            "waylode_worktree_inbox",
            "waylode_worktree_radar",
            "waylode_campaign_audit",
            "waylode_inbox_read",
            "waylode_agent_peers",
        ] {
            let tool = tools()
                .into_iter()
                .find(|tool| tool["name"] == name)
                .unwrap();
            let arguments = json!({ "repo_path": wt_repo });
            check(
                name,
                "the worktree coordination lifecycle",
                &tool["outputSchema"],
                handle_tool_call(name, &arguments),
                &mut validated,
            );
        }

        // The budget probe ran on real payloads, not only on the shapes this
        // test invented: a tool with no list in its payload cannot be probed,
        // so the ones that must be are named.
        for name in [
            "waylode_insights",
            "waylode_change_context",
            "waylode_get_task",
        ] {
            assert!(
                probed.contains(name),
                "{name} was never held to the result budget; probed: {probed:?}"
            );
        }
        // Every other advertised tool is probed too, unless it is listed in
        // `NO_ARRAY_IN_SCHEMA` or `EMPTY_ON_FIXTURES` with why: the roster comes from the registry,
        // so a tool added later and left unprobed fails here by name.
        let misfiled: Vec<String> = tools()
            .iter()
            .filter_map(|tool| {
                let name = tool["name"].as_str().expect("name");
                let in_list =
                    |list: &[(&str, &str)]| list.iter().any(|(exempt, _)| *exempt == name);
                let has_array = schema_declares_array(&tool["outputSchema"]);
                let listed = in_list(NO_ARRAY_IN_SCHEMA)
                    || in_list(EMPTY_ON_FIXTURES)
                    || (!cfg!(target_os = "macos") && in_list(PROBED_ON_MACOS_ONLY));
                // The reasons are checked, not just stated: a tool listed as
                // having no array must declare none, and one listed as empty
                // on the fixtures (or probed on macOS only) must declare one.
                let reason_holds = (!in_list(NO_ARRAY_IN_SCHEMA) || !has_array)
                    && (!in_list(EMPTY_ON_FIXTURES) || has_array)
                    && (!in_list(PROBED_ON_MACOS_ONLY) || has_array);
                (probed.contains(name) == listed || !reason_holds).then(|| {
                    format!(
                        "{name} (probed={}, listed={listed}, schema declares an array={has_array}, validated={}, last error: {:?})",
                        probed.contains(name),
                        validated.contains(name),
                        errors.get(name).and_then(|all| all.last())
                    )
                })
            })
            .collect();
        assert!(
            misfiled.is_empty(),
            "each advertised tool must be budget-probed or listed in NO_ARRAY_IN_SCHEMA or \
             EMPTY_ON_FIXTURES with a reason, and not both:\n{}",
            misfiled.join("\n")
        );
        // Off macOS the exemptions are checked, not just stated: each tool
        // must refuse for want of the platform, not for anything else.
        let macos_only = answered_on_macos_only(&wt_repo);
        assert!(
            PROBED_ON_MACOS_ONLY
                .iter()
                .all(|(name, _)| macos_only.iter().any(|(only, _)| only == name)),
            "a tool probed on macOS only must be one answered on macOS only"
        );
        if !cfg!(target_os = "macos") {
            for (name, arguments) in &macos_only {
                // `waylode_awake_session` sits behind the `awake` family, which
                // starts off: switched on, it must refuse for the platform.
                let answer = with_awake_family_on(|| handle_tool_call(name, arguments));
                assert!(
                    answer
                        .as_ref()
                        .is_err_and(|error| error.contains("macOS only")),
                    "{name} is exempt off macOS as unavailable here, but answered {answer:?}"
                );
            }
        }
        // Every advertised tool whose result holds a string was run with a
        // long one at the mirror threshold.
        for tool in tools() {
            let name = tool["name"].as_str().expect("name");
            if is_object_only_exempt(name) {
                continue;
            }
            assert!(
                strings_probed.contains(name) || !validated.contains(name),
                "{name} has no string to inflate in any payload this test reached: \
                 strings probed: {strings_probed:?}"
            );
        }

        // Every advertised tool is validated or explicitly exempt. A tool whose
        // every call errored was never checked, and says why.
        for tool in tools() {
            let name = tool["name"].as_str().expect("name");
            if is_object_only_exempt(name) {
                continue;
            }
            if !cfg!(target_os = "macos") && macos_only.iter().any(|(only, _)| *only == name) {
                continue;
            }
            assert!(
                validated.contains(name),
                "{name} was never validated against its outputSchema (every call errored): {:?}",
                errors.get(name)
            );
        }
        // The DevMap tools are exempt from a typed schema, not from a payload:
        // each must have produced a checked object on at least one repository.
        for name in devmap_parity::TOOL_NAMES {
            assert!(
                validated.contains(*name),
                "{name} was never validated against its declared outputSchema: {:?}",
                errors.get(*name)
            );
        }
        // The allow-list cannot go stale: an exempt tool must still declare
        // only an object, and a tool that gained a real schema must leave it.
        for (name, reason) in OBJECT_ONLY_OUTPUT_SCHEMAS {
            let tool = tools()
                .into_iter()
                .find(|tool| tool["name"] == *name)
                .unwrap_or_else(|| panic!("{name} is exempt but no longer advertised"));
            assert_eq!(
                tool["outputSchema"],
                json!({ "type": "object" }),
                "{name} now declares a real outputSchema; drop it from OBJECT_ONLY_OUTPUT_SCHEMAS ({reason})"
            );
        }
        assert!(
            tools().iter().all(|tool| {
                let name = tool["name"].as_str().unwrap();
                tool["outputSchema"] != json!({ "type": "object" }) || is_object_only_exempt(name)
            }),
            "a tool declares only {{\"type\":\"object\"}} without being listed, with a reason, in OBJECT_ONLY_OUTPUT_SCHEMAS"
        );
        // A tool that only ever errored here was never checked; these are the
        // ones whose declared shapes this test was written against.
        for name in [
            "waylode_insights",
            "waylode_change_context",
            "waylode_collision_risk",
            "waylode_ledger_events",
            "waylode_codeintel_suspects",
        ] {
            assert!(
                validated.contains(name),
                "{name} was never validated: {validated:?}"
            );
        }

        // Type-correct is not enough: the scan that could not read the broken
        // worktree must say so, not render as a clean empty list, and the
        // deleted one (no files to read) is named without failing the facet.
        for name in ["waylode_change_context", "waylode_insights"] {
            let payload = handle_tool_call(name, &json!({ "repo_path": broken })).expect(name);
            assert_eq!(payload["collisions"]["ok"], false, "{name}: {payload}");
            // The scan ran and failed on the unreadable worktree, rather than
            // being refused before it started.
            assert_eq!(
                payload["collisions"]["failed_worktrees"], 1,
                "{name}: {payload}"
            );
            assert!(
                !payload["collisions"]["error"]
                    .as_str()
                    .unwrap_or_default()
                    .is_empty(),
                "{name}: {payload}"
            );
            assert_eq!(
                payload["collisions"]["missing_worktrees"]
                    .as_array()
                    .map(Vec::len),
                Some(1),
                "{name}: {payload}"
            );
        }
    }

    /// Switching a tool family off in the `mcp` block must close every tool that
    /// does that family's work. A tool added later is in neither list until
    /// someone decides, and that decision is forced here.
    #[test]
    fn every_registered_tool_is_in_a_family_or_on_the_ungated_allow_list() {
        let mut unclassified = Vec::new();
        for tool in tools() {
            let name = tool["name"].as_str().unwrap();
            if crate::tool_config::mcp_tool_gate(name).is_none() {
                unclassified.push(name.to_string());
            }
        }
        assert!(
            unclassified.is_empty(),
            "tools with no family and no entry in tool_config::UNGATED_TOOLS: {unclassified:?}"
        );
        // The allow-list names only tools that exist, and none that a family also covers.
        let all = tools();
        let registered: std::collections::BTreeSet<&str> =
            all.iter().filter_map(|t| t["name"].as_str()).collect();
        for name in crate::tool_config::mcp_ungated_tool_names() {
            assert!(
                registered.contains(name),
                "{name} is allow-listed but not a tool"
            );
        }
        // Every mutating or spawning tool named in the security review is gated.
        for name in [
            "waylode_kickoff_agent",
            "waylode_session_teardown",
            "waylode_checkpoint_restore",
            "waylode_stack_restack",
            "waylode_claim_transfer",
            "waylode_awake_session",
        ] {
            assert!(matches!(
                crate::tool_config::mcp_tool_gate(name),
                Some(crate::tool_config::McpGate::Families(_))
            ));
        }
    }

    /// Runs `body` with a `tools.json` whose `mcp` block turns the `awake`
    /// family on, bound only for `body`: the family starts off, and a call that
    /// exercises `waylode_awake_session` past its gate has to say so.
    fn with_awake_family_on<T>(body: impl FnOnce() -> T) -> T {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().expect("tempdir");
        let tools_json = dir.path().join("tools.json");
        std::fs::write(&tools_json, r#"{"version":1,"mcp":{"awake":true}}"#)
            .expect("write tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_json)
            .invalidating(crate::tool_config::invalidate_cache);
        body()
    }

    /// `waylode_awake_session` can hold the Mac awake for a day, so it answers
    /// only once the person turns the `awake` family on. Checked through the
    /// dispatcher an MCP client reaches, not only the pure gate.
    #[test]
    fn awake_session_is_refused_until_the_awake_family_is_enabled() {
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::TempDir::new().expect("tempdir");
        let tools_json = dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_json)
            .invalidating(crate::tool_config::invalidate_cache);
        let call = || handle_tool_call("waylode_awake_session", &json!({ "action": "end" }));
        let refused_by_family = |answer: &Result<Value, String>| {
            answer
                .as_ref()
                .is_err_and(|e| e.contains("'awake' tool family") && e.contains("tools.json"))
        };

        // No tools.json at all, one saved before the family existed, and one
        // that says false: each refuses.
        for config in [
            None,
            Some(r#"{"version":1,"mcp":{"devmap":true}}"#),
            Some(r#"{"version":1,"mcp":{"awake":false}}"#),
        ] {
            if let Some(text) = config {
                std::fs::write(&tools_json, text).expect("write tools.json");
            }
            crate::tool_config::invalidate_cache();
            let answer = call();
            assert!(refused_by_family(&answer), "{config:?}: {answer:?}");
        }

        // Enabled, the call passes the gate and reaches the tool itself, which
        // answers from the desktop session (none runs here) or the platform.
        std::fs::write(&tools_json, r#"{"version":1,"mcp":{"awake":true}}"#)
            .expect("write tools.json");
        crate::tool_config::invalidate_cache();
        let answer = call();
        assert!(!refused_by_family(&answer), "{answer:?}");
        assert!(
            answer.is_ok()
                || answer
                    .as_ref()
                    .is_err_and(|e| e.contains("Keep Awake") || e.contains("profile directory")),
            "the admitted call should be answered by the tool itself: {answer:?}"
        );

        // Read-only status never asks the family.
        std::fs::write(&tools_json, r#"{"version":1,"mcp":{"awake":false}}"#)
            .expect("write tools.json");
        crate::tool_config::invalidate_cache();
        assert_eq!(
            crate::tool_config::mcp_tool_refusal("waylode_awake_status"),
            None
        );
    }

    #[test]
    fn every_resource_facet_is_in_a_family_or_explicitly_ungated() {
        for facet in resources::facet_names() {
            assert!(
                crate::tool_config::mcp_resource_gate(facet).is_some(),
                "resource facet {facet} has no family and no ungated entry in tool_config::mcp_resource_gate"
            );
        }
    }

    #[test]
    fn tool_names_are_unique() {
        let mut seen = std::collections::BTreeSet::new();
        for tool in tools() {
            assert!(seen.insert(tool["name"].as_str().unwrap().to_string()));
        }
    }

    #[test]
    fn tool_names_satisfy_the_specs_character_and_length_rules() {
        for tool in tools() {
            let name = tool["name"].as_str().unwrap();
            assert!(
                (1..=128).contains(&name.len()),
                "{name} is {} chars",
                name.len()
            );
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')),
                "{name} has a character the spec does not allow"
            );
        }
    }

    #[test]
    fn an_invalid_cursor_is_invalid_params_on_every_paginated_list() {
        for method in [
            "tools/list",
            "resources/list",
            "resources/templates/list",
            "prompts/list",
        ] {
            let resp = call(
                method,
                json!({ "cursor": "not-a-cursor", "_meta": modern_meta() }),
            );
            assert_eq!(resp.error.expect("error")["code"], -32602, "{method}");
        }
    }

    #[test]
    fn a_non_string_cursor_is_refused_rather_than_restarting_the_listing() {
        let resp = call("tools/list", json!({ "cursor": 7, "_meta": modern_meta() }));
        assert_eq!(resp.error.expect("error")["code"], -32602);
    }

    #[test]
    fn resources_read_distinguishes_a_bad_uri_from_a_broken_backend() {
        // -32602 tells the client to fix its URI; -32603 tells it not to bother.
        let bad = call(
            "resources/read",
            json!({ "uri": "waylode://nope/tmp", "_meta": modern_meta() }),
        );
        assert_eq!(bad.error.expect("error")["code"], -32602);

        let broken = call(
            "resources/read",
            json!({ "uri": "waylode://status/no/such/repo", "_meta": modern_meta() }),
        );
        assert_eq!(broken.error.expect("error")["code"], -32603);
    }

    #[test]
    fn resources_read_never_answers_a_missing_resource_with_empty_contents() {
        let resp = call(
            "resources/read",
            json!({ "uri": "waylode://server/nope", "_meta": modern_meta() }),
        );
        assert!(
            resp.result.is_none(),
            "a missing resource returned a result"
        );
        assert_eq!(resp.error.expect("error")["code"], -32602);
    }

    #[test]
    fn every_listed_resource_and_template_is_reachable_through_the_wire() {
        let listed = modern_call("resources/list", json!({}));
        for resource in listed["resources"].as_array().unwrap() {
            let target = resource["uri"].as_str().unwrap();
            let read = call(
                "resources/read",
                json!({ "uri": target, "_meta": modern_meta() }),
            );
            assert!(read.error.is_none(), "{target}: {:?}", read.error);
            let contents = read.result.unwrap()["contents"].clone();
            assert_eq!(contents.as_array().unwrap().len(), 1, "{target}");
        }
        let templates = modern_call("resources/templates/list", json!({}));
        assert!(!templates["resourceTemplates"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn campaign_audit_tool_and_resource_verify_leases_bulletin_and_sole_committer_integrator() {
        use crate::engine::campaign_formal::{
            resolve_campaign_state_path, CampaignController, LaneRole, LeaseMode, LeaseScope,
        };
        let repo_dir = crate::test_support::git_repo();
        let repo_path = repo_dir.path().to_str().unwrap();

        // 1. Uninitialized repo over MCP wire: creates nothing on disk and never claims verified.
        let absent = modern_call(
            "tools/call",
            json!({
                "name": "waylode_campaign_audit",
                "arguments": { "repo_path": repo_path }
            }),
        );
        assert_eq!(absent["isError"], false, "{absent}");
        let absent_sc = &absent["structuredContent"];
        assert_eq!(absent_sc["ok"], true, "{absent_sc}");
        assert_eq!(absent_sc["initialized"], false, "{absent_sc}");
        assert_eq!(absent_sc["invariants_verified"], false, "{absent_sc}");
        assert_eq!(absent_sc["sole_committer_enforced"], false, "{absent_sc}");
        let (_, state_path) = resolve_campaign_state_path(repo_path).expect("state path");
        assert!(!state_path.exists(), "audit must not create campaign.json");

        // 2. Seed verified multi-lane campaign with single-writer leases, BULLETIN, and sole-committer Integrator.
        crate::test_support::git_in(
            repo_dir.path(),
            &["commit", "--allow-empty", "-m", "base 0"],
        );
        let oid_base_0 = crate::engine::git_cli::git_text(repo_dir.path(), &["rev-parse", "HEAD"])
            .expect("base 0")
            .trim()
            .to_string();
        crate::test_support::git_in(
            repo_dir.path(),
            &["commit", "--allow-empty", "-m", "base 1"],
        );
        let oid_base_1 = crate::engine::git_cli::git_text(repo_dir.path(), &["rev-parse", "HEAD"])
            .expect("base 1")
            .trim()
            .to_string();
        let mut ctrl = CampaignController::try_new(&oid_base_0).expect("genesis");
        ctrl.register_lane("worker-alpha", LaneRole::Worker)
            .expect("alpha");
        ctrl.register_lane("worker-beta", LaneRole::Worker)
            .expect("beta");
        ctrl.register_lane("integrator-main", LaneRole::Integrator)
            .expect("integrator");
        ctrl.acquire_leases(
            "worker-alpha",
            LeaseMode::Write,
            vec![LeaseScope::dir("src/engine").expect("dir")],
        )
        .expect("lease alpha");
        ctrl.acquire_leases(
            "worker-beta",
            LeaseMode::Write,
            vec![LeaseScope::file("src/mcp/mod.rs").expect("file")],
        )
        .expect("lease beta");
        ctrl.post_bulletin("worker-alpha", "handoff", "single-writer lease acquired")
            .expect("bulletin");
        let prop_id = ctrl
            .stage_proposal(
                "worker-alpha",
                &oid_base_0,
                &["src/engine/campaign_formal.rs"],
            )
            .expect("proposal");
        ctrl.commit_target_branch("integrator-main", prop_id, &oid_base_0, &oid_base_1, true)
            .expect("integrate");
        ctrl.save_verified_atomic(&state_path).expect("persist");

        let verified = modern_call(
            "tools/call",
            json!({
                "name": "waylode_campaign_audit",
                "arguments": { "repo_path": repo_path }
            }),
        );
        let sc = &verified["structuredContent"];
        assert_eq!(sc["ok"], true, "{sc}");
        assert_eq!(sc["initialized"], true, "{sc}");
        assert_eq!(sc["invariants_verified"], true, "{sc}");
        assert_eq!(sc["sole_committer_enforced"], true, "{sc}");
        assert_eq!(sc["target_oid"], oid_base_1, "{sc}");
        assert_eq!(sc["head_oid"], oid_base_1, "{sc}");
        assert_eq!(sc["head_matches_target"], true, "{sc}");
        assert_eq!(sc["active_leases"].as_array().unwrap().len(), 1, "{sc}");
        assert_eq!(sc["active_leases"][0]["lane"], "worker-beta", "{sc}");
        assert_eq!(sc["bulletin_total"], 2, "{sc}");
        assert_eq!(
            sc["target_commits"][0]["committer_role"], "Integrator",
            "{sc}"
        );

        // Resource template `waylode://campaign{+repo_path}` serves the identical verified document.
        // `repo_uri`, not `encode_path`: a Windows path has no leading `/` and
        // its `\` and `:` must become a `/C:/...` path, not `%5C` and `%3A`.
        let uri = uri::repo_uri("campaign", repo_path);
        let res = modern_call("resources/read", json!({ "uri": uri }));
        let res_doc: Value =
            serde_json::from_str(res["contents"][0]["text"].as_str().unwrap()).expect("json doc");
        assert_eq!(res_doc["invariants_verified"], true, "{res_doc}");
        assert_eq!(res_doc["target_oid"], oid_base_1, "{res_doc}");
        assert_eq!(res_doc["head_oid"], oid_base_1, "{res_doc}");
        assert_eq!(res_doc["head_matches_target"], true, "{res_doc}");

        // 3. Corrupt BULLETIN hash chain on disk -> both tool and resource fail closed!
        let raw = std::fs::read_to_string(&state_path).expect("read");
        std::fs::write(
            &state_path,
            raw.replace("single-writer lease acquired", "TAMPERED"),
        )
        .expect("tamper");
        let corrupted = modern_call(
            "tools/call",
            json!({
                "name": "waylode_campaign_audit",
                "arguments": { "repo_path": repo_path }
            }),
        );
        let csc = &corrupted["structuredContent"];
        assert_eq!(csc["ok"], false, "{csc}");
        assert_eq!(csc["invariants_verified"], false, "{csc}");
        assert!(
            csc["verification_error"]
                .as_str()
                .unwrap_or_default()
                .contains("BulletinHashChainBroken"),
            "{csc}"
        );
    }

    #[test]
    fn campaign_audit_convicts_rogue_direct_commit_and_forged_unanchored_oids() {
        use crate::engine::campaign_formal::{
            resolve_campaign_state_path, CampaignController, LaneRole, LeaseMode, LeaseScope,
        };
        let repo_dir = crate::test_support::git_repo();
        let repo_path = repo_dir.path().to_str().unwrap();

        crate::test_support::git_in(
            repo_dir.path(),
            &["commit", "--allow-empty", "-m", "genesis"],
        );
        let c0 = crate::engine::git_cli::git_text(repo_dir.path(), &["rev-parse", "HEAD"])
            .expect("c0")
            .trim()
            .to_string();

        let src_dir = repo_dir.path().join("src");
        std::fs::create_dir_all(&src_dir).expect("mkdir src");
        std::fs::write(src_dir.join("lib.rs"), "pub fn v() -> u32 { 1 }\n").expect("write lib.rs");
        crate::test_support::git_in(repo_dir.path(), &["add", "src/lib.rs"]);
        crate::test_support::git_in(repo_dir.path(), &["commit", "-m", "integrated commit"]);
        let c1 = crate::engine::git_cli::git_text(repo_dir.path(), &["rev-parse", "HEAD"])
            .expect("c1")
            .trim()
            .to_string();

        let (_, state_path) = resolve_campaign_state_path(repo_path).expect("state path");
        let mut ctrl = CampaignController::try_new(&c0).expect("genesis");
        ctrl.register_lane("worker-alpha", LaneRole::Worker)
            .expect("worker-alpha");
        ctrl.register_lane("integrator-main", LaneRole::Integrator)
            .expect("integrator-main");
        ctrl.acquire_leases(
            "worker-alpha",
            LeaseMode::Write,
            vec![LeaseScope::file("src/lib.rs").expect("file")],
        )
        .expect("lease");
        let prop_id = ctrl
            .stage_proposal("worker-alpha", &c0, &["src/lib.rs"])
            .expect("proposal");
        ctrl.commit_target_branch("integrator-main", prop_id, &c0, &c1, true)
            .expect("integrate");
        ctrl.save_verified_atomic(&state_path).expect("persist");

        // 1. Clean ODB-anchored campaign matches primary worktree HEAD.
        let clean = modern_call(
            "tools/call",
            json!({
                "name": "waylode_campaign_audit",
                "arguments": { "repo_path": repo_path }
            }),
        );
        let clean_sc = &clean["structuredContent"];
        assert_eq!(clean_sc["ok"], true, "{clean_sc}");
        assert_eq!(clean_sc["invariants_verified"], true, "{clean_sc}");
        assert_eq!(clean_sc["sole_committer_enforced"], true, "{clean_sc}");
        assert_eq!(clean_sc["head_oid"], c1, "{clean_sc}");
        assert_eq!(clean_sc["head_matches_target"], true, "{clean_sc}");

        // 2. Linked worker worktree advancing its own feature branch does NOT invalidate
        // the primary target worktree's sole-committer authority.
        let wt_parent = tempfile::tempdir().expect("wt parent");
        let wt_path_buf = wt_parent.path().join("wt-worker-alpha");
        let wt_path = wt_path_buf.to_str().unwrap();
        crate::test_support::git_in(
            repo_dir.path(),
            &["worktree", "add", "-b", "feat/worker-alpha", wt_path],
        );
        crate::test_support::trust_repo(&wt_path_buf);
        crate::test_support::git_in(
            &wt_path_buf,
            &["commit", "--allow-empty", "-m", "worker local progress"],
        );
        let from_worker = modern_call(
            "tools/call",
            json!({
                "name": "waylode_campaign_audit",
                "arguments": { "repo_path": wt_path }
            }),
        );
        let worker_sc = &from_worker["structuredContent"];
        assert_eq!(worker_sc["ok"], true, "{worker_sc}");
        assert_eq!(worker_sc["head_oid"], c1, "{worker_sc}");
        assert_eq!(worker_sc["head_matches_target"], true, "{worker_sc}");

        // 3. Rogue direct commit on the primary target worktree bypassing Integrator MUST fail closed!
        crate::test_support::git_in(
            repo_dir.path(),
            &[
                "commit",
                "--allow-empty",
                "-m",
                "rogue direct commit on main",
            ],
        );
        let c2 = crate::engine::git_cli::git_text(repo_dir.path(), &["rev-parse", "HEAD"])
            .expect("c2")
            .trim()
            .to_string();

        for probe_repo in [repo_path, wt_path] {
            let rogue = modern_call(
                "tools/call",
                json!({
                    "name": "waylode_campaign_audit",
                    "arguments": { "repo_path": probe_repo }
                }),
            );
            let rsc = &rogue["structuredContent"];
            assert_eq!(
                rsc["ok"], false,
                "rogue commit bypassed audit ({probe_repo}): {rsc}"
            );
            assert_eq!(rsc["invariants_verified"], false, "{rsc}");
            assert_eq!(rsc["sole_committer_enforced"], false, "{rsc}");
            assert_eq!(rsc["head_oid"], c2, "{rsc}");
            assert_eq!(rsc["head_matches_target"], false, "{rsc}");
            assert!(
                !rsc["verification_error"]
                    .as_str()
                    .unwrap_or_default()
                    .is_empty(),
                "{rsc}"
            );
        }

        // `repo_uri`, not `encode_path`: a Windows path has no leading `/` and
        // its `\` and `:` must become a `/C:/...` path, not `%5C` and `%3A`.
        let uri = uri::repo_uri("campaign", repo_path);
        let res = modern_call("resources/read", json!({ "uri": uri }));
        let res_doc: Value =
            serde_json::from_str(res["contents"][0]["text"].as_str().unwrap()).expect("json doc");
        assert_eq!(res_doc["ok"], false, "{res_doc}");
        assert_eq!(res_doc["sole_committer_enforced"], false, "{res_doc}");
        assert_eq!(res_doc["head_matches_target"], false, "{res_doc}");

        // 4. Forged non-ODB genesis OID written directly to campaign.json MUST fail closed!
        let forged_ctrl = CampaignController::try_new("oid-forged-unanchored").expect("forged");
        std::fs::write(
            &state_path,
            serde_json::to_string_pretty(&forged_ctrl).expect("serialize forged"),
        )
        .expect("write forged");
        let forged = modern_call(
            "tools/call",
            json!({
                "name": "waylode_campaign_audit",
                "arguments": { "repo_path": repo_path }
            }),
        );
        let fsc = &forged["structuredContent"];
        assert_eq!(fsc["ok"], false, "{fsc}");
        assert_eq!(fsc["invariants_verified"], false, "{fsc}");
        assert_eq!(fsc["sole_committer_enforced"], false, "{fsc}");
    }

    #[test]
    fn a_prompt_resolves_over_the_wire_with_its_arguments_enforced() {
        let resolved = modern_call(
            "prompts/get",
            json!({ "name": "waylode_preflight", "arguments": { "repo_path": "/tmp" } }),
        );
        assert!(!resolved["messages"].as_array().unwrap().is_empty());

        let missing = call(
            "prompts/get",
            json!({ "name": "waylode_preflight", "_meta": modern_meta() }),
        );
        assert_eq!(missing.error.expect("error")["code"], -32602);
    }

    #[test]
    fn malformed_method_params_are_invalid_params_not_internal_errors() {
        for (method, params) in [
            ("resources/read", json!({})),
            ("resources/read", json!({ "uri": 7 })),
            ("prompts/get", json!({})),
            ("prompts/get", json!({ "name": 7 })),
            ("completion/complete", json!({})),
        ] {
            let mut params = params;
            params["_meta"] = modern_meta();
            let resp = call(method, params.clone());
            assert_eq!(
                resp.error.expect("error")["code"],
                -32602,
                "{method} {params}"
            );
        }
    }

    #[test]
    fn an_unknown_method_is_method_not_found() {
        let resp = call("tools/nope", json!({ "_meta": modern_meta() }));
        assert_eq!(resp.error.expect("error")["code"], -32601);
    }

    #[test]
    fn no_response_ever_carries_both_a_result_and_an_error() {
        for (method, params) in modern_methods() {
            let mut params = params;
            params["_meta"] = modern_meta();
            let resp = call(method, params);
            assert!(
                resp.result.is_some() ^ resp.error.is_some(),
                "{method} answered with both or neither"
            );
        }
    }

    #[test]
    fn every_response_echoes_the_request_id() {
        for (method, params) in modern_methods() {
            let mut params = params;
            params["_meta"] = modern_meta();
            let mut era = Era::Unknown;
            let resp = process_request(request(method, Some(json!("abc-123")), params), &mut era)
                .expect("answered");
            assert_eq!(resp.id, json!("abc-123"), "{method}");
        }
    }

    fn tool_json(name: &str, arguments: Value) -> (bool, Value) {
        let res = modern_call(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        let text = res["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let is_error = res["isError"].as_bool().unwrap_or(false);
        let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
        (is_error, body)
    }

    /// A repository the provenance or landed read may not examine (here:
    /// untrusted) is a tool error naming why, not an all-null "unexamined"
    /// record or an answer whose only sign of refusal is an `error` field.
    #[test]
    fn provenance_and_landed_on_an_untrusted_repository_are_tool_errors() {
        let repo = tempfile::tempdir().unwrap();
        assert!(std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(repo.path())
            .status_locked()
            .unwrap()
            .success());
        // A plain repository is inert and its reads are answered; untrusted
        // here means one whose Git config names a program.
        crate::test_support::name_a_program(repo.path());
        for (tool, arguments) in [
            (
                "waylode_provenance",
                json!({
                    "repo_path": repo.path().to_str().unwrap(),
                    "commit_sha": "0000000000000000000000000000000000000000",
                }),
            ),
            (
                "waylode_landed",
                json!({ "repo_path": repo.path().to_str().unwrap(), "commit": "HEAD" }),
            ),
        ] {
            let (is_error, body) = tool_json(tool, arguments);
            assert!(is_error, "{tool}: {body}");
            assert!(
                body.as_str()
                    .is_some_and(|m| m.contains("REPOSITORY_TRUST_REQUIRED")),
                "{tool}: {body}"
            );
        }
    }

    fn task_fixture() -> (tempfile::TempDir, tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().to_string_lossy().into_owned();
        let init = std::process::Command::new("git")
            .args(["init", "-q", &repo])
            .output_locked()
            .expect("git init");
        assert!(init.status.success(), "git init failed");
        let profile = tempfile::tempdir().expect("profile dir");
        let path = profile.path().join("workbench.sqlite");
        PROFILE_OVERRIDE.with(|cell| *cell.borrow_mut() = Some(path));
        (dir, profile, repo)
    }

    /// The task profile belongs to the desktop app. An MCP server that shares
    /// it may be older or newer, so it never moves the schema: a request that
    /// needs the upgrade is refused with a typed error and leaves the profile,
    /// and every other host's view of it, untouched.
    #[test]
    fn the_mcp_server_never_upgrades_a_shared_task_profile() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let database = profile.path().join("workbench.sqlite");
        let (error, added) = tool_json(
            "waylode_add_task",
            json!({"repo_path": repo, "title": "Filed before the profile aged"}),
        );
        assert!(!error, "{added}");

        // The profile as an older desktop app left it.
        let held_back = rusqlite::Connection::open(&database).unwrap();
        held_back
            .execute("UPDATE work_meta SET version = 11 WHERE id = 1", [])
            .unwrap();
        drop(held_back);

        for (tool, arguments) in [
            (
                "waylode_add_task",
                json!({"repo_path": repo, "title": "Needs the upgrade"}),
            ),
            ("waylode_list_tasks", json!({"repo_path": repo})),
        ] {
            let (error, refused) = tool_json(tool, arguments);
            assert!(error, "{tool}: {refused}");
            assert!(
                refused
                    .as_str()
                    .unwrap_or_default()
                    .contains("schema_upgrade_required"),
                "{tool}: {refused}"
            );
        }
        // A write that fails for another reason still must not upgrade first:
        // the schema step runs before the request is read.
        let store = open_task_profile(true).unwrap().unwrap();
        let error = store
            .workbench_request("items.put", "{}")
            .expect_err("refused before the request is looked at");
        assert_eq!(error.code, "schema_upgrade_required", "{}", error.message);
        drop(store);
        let after = rusqlite::Connection::open(&database).unwrap();
        let version: i64 = after
            .query_row("SELECT version FROM work_meta WHERE id = 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(version, 11, "the profile was left at the schema it had");
        assert!(
            !profile
                .path()
                .join("workbench.sqlite.pre-schema-11.bak")
                .exists(),
            "an upgrade that did not run took no backup"
        );
    }

    /// A reader tool (`waylode_list_tasks` or `waylode_get_task`) opens the task
    /// profile strictly read-only: it does not create missing databases, does not
    /// run DDL or schema migrations, does not switch to WAL, and succeeds even if
    /// the database file is marked read-only on disk. Mutating tools, in contrast,
    /// require writable access and fail when the file is read-only.
    #[test]
    fn task_list_and_get_open_read_only_and_do_not_run_writable_prepare() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let database = profile.path().join("workbench.sqlite");

        // 1. Reading when no board exists answers empty/none and does NOT create the database file.
        assert!(!database.exists(), "database must not exist initially");
        let (error, listed_empty) = tool_json("waylode_list_tasks", json!({"repo_path": repo}));
        assert!(!error, "{listed_empty}");
        assert_eq!(listed_empty["returned"], 0, "{listed_empty}");
        assert_eq!(listed_empty["tasks"], json!([]), "{listed_empty}");
        assert!(
            !database.exists(),
            "waylode_list_tasks must not create workbench.sqlite on a machine with no board"
        );

        let (error, get_empty) = tool_json(
            "waylode_get_task",
            json!({"repo_path": repo, "task_id": "nonexistent"}),
        );
        assert!(
            error,
            "getting a task when no board exists must return error"
        );
        assert_eq!(get_empty, json!(NO_BOARD));
        assert!(
            !database.exists(),
            "waylode_get_task must not create workbench.sqlite on a machine with no board"
        );

        // 2. Create tasks via add_task to populate the database.
        let (error, added1) = tool_json(
            "waylode_add_task",
            json!({
                "repo_path": repo,
                "task_id": "gp-ro-test-task",
                "title": "Task for read-only store test"
            }),
        );
        assert!(!error, "{added1}");
        let (error, added2) = tool_json(
            "waylode_add_task",
            json!({
                "repo_path": repo,
                "task_id": "gp-ro-source-task",
                "title": "Source task for merge"
            }),
        );
        assert!(!error, "{added2}");
        assert!(
            database.exists(),
            "workbench.sqlite must exist after add_task"
        );

        // 3. Mark the database file as read-only.
        struct ReadonlyGuard(std::path::PathBuf);
        impl Drop for ReadonlyGuard {
            // On Windows `set_readonly(false)` clears the read-only attribute; the lint
            // is about Unix permission bits.
            #[allow(clippy::permissions_set_readonly_false)]
            fn drop(&mut self) {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ =
                        std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o644));
                }
                #[cfg(windows)]
                if let Ok(meta) = std::fs::metadata(&self.0) {
                    let mut perms = meta.permissions();
                    perms.set_readonly(false);
                    let _ = std::fs::set_permissions(&self.0, perms);
                }
            }
        }
        let _guard = ReadonlyGuard(database.clone());
        let mut perms = std::fs::metadata(&database).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&database, perms).unwrap();

        // 4. Verify reader tools succeed on the read-only database.
        let (error, listed) = tool_json("waylode_list_tasks", json!({"repo_path": repo}));
        assert!(
            !error,
            "waylode_list_tasks must succeed on read-only store: {listed}"
        );
        assert_eq!(listed["returned"], 2, "{listed}");
        let titles: Vec<&str> = listed["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["title"].as_str().unwrap())
            .collect();
        assert!(titles.contains(&"Task for read-only store test"));
        assert!(titles.contains(&"Source task for merge"));

        let (error, fetched) = tool_json(
            "waylode_get_task",
            json!({"repo_path": repo, "task_id": "gp-ro-test-task"}),
        );
        assert!(
            !error,
            "waylode_get_task must succeed on read-only store: {fetched}"
        );
        assert_eq!(fetched["task"]["title"], "Task for read-only store test");

        // 5. Verify mutating tools fail when the store cannot be opened writeable.
        let (error, complete_res) = tool_json(
            "waylode_complete_task",
            json!({"repo_path": repo, "task_id": "gp-ro-test-task", "status": "review"}),
        );
        assert!(
            error,
            "waylode_complete_task must fail when database is read-only: {complete_res}"
        );

        let (error, delete_res) = tool_json(
            "waylode_delete_task",
            json!({"repo_path": repo, "task_id": "gp-ro-test-task", "reason": "test"}),
        );
        assert!(
            error,
            "waylode_delete_task must fail when database is read-only: {delete_res}"
        );

        let (error, merge_res) = tool_json(
            "waylode_merge_tasks",
            json!({
                "repo_path": repo,
                "into_task_id": "gp-ro-test-task",
                "sources": [{"task_id": "gp-ro-source-task"}],
                "reason": "test"
            }),
        );
        assert!(
            error,
            "waylode_merge_tasks must fail when database is read-only: {merge_res}"
        );
    }

    /// `inbox` was merged into `backlog`. An agent written before that still
    /// sends it, and a call that worked yesterday must not start failing: the
    /// old name is read as the new one, but never advertised.
    #[test]
    fn a_retired_inbox_status_is_accepted_stored_as_backlog_and_not_advertised() {
        let (dir, _profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());

        let catalog = tools();
        for tool in ["waylode_add_task", "waylode_list_tasks"] {
            let schema = catalog.iter().find(|t| t["name"] == tool).unwrap();
            assert_eq!(
                schema["inputSchema"]["properties"]["status"]["enum"],
                json!(["backlog", "ready", "in_progress", "review", "done"]),
                "{tool}"
            );
            assert!(
                !schema["inputSchema"]["properties"]["status"]["description"]
                    .as_str()
                    .unwrap()
                    .contains("inbox"),
                "{tool}"
            );
        }

        let (error, added) = tool_json(
            "waylode_add_task",
            json!({"repo_path": repo, "task_id": "gp-old-agent", "title": "Filed by an old agent", "status": "inbox"}),
        );
        assert!(!error, "{added}");
        assert_eq!(added["status"], "backlog", "{added}");
        let (error, defaulted) = tool_json(
            "waylode_add_task",
            json!({"repo_path": repo, "task_id": "gp-no-status", "title": "No column named"}),
        );
        assert!(!error, "{defaulted}");
        assert_eq!(defaulted["status"], "backlog", "{defaulted}");

        for status in ["inbox", "backlog"] {
            let (error, listed) = tool_json(
                "waylode_list_tasks",
                json!({"repo_path": repo, "status": status}),
            );
            assert!(!error, "{status}: {listed}");
            assert_eq!(listed["returned"], 2, "{status}: {listed}");
            for task in listed["tasks"].as_array().unwrap() {
                assert_eq!(task["status"], "backlog", "{status}: {listed}");
            }
        }
        let (error, fetched) = tool_json(
            "waylode_get_task",
            json!({"repo_path": repo, "task_id": "gp-old-agent"}),
        );
        assert!(!error, "{fetched}");
        assert_eq!(fetched["task"]["status"], "backlog", "{fetched}");

        // The alias reads a name an agent once used; it does not loosen the enum.
        let (error, refused) = tool_json(
            "waylode_add_task",
            json!({"repo_path": repo, "title": "Nope", "status": "outbox"}),
        );
        assert!(error, "{refused}");
    }

    /// The defect this replaced: `waylode_add_task` reported success and the
    /// task appeared on no board. So the assertion is made through the exact
    /// calls the board makes — `registerRepository`, then a repository-scoped
    /// `items.list` — on the same profile, not through the tool's own echo.
    #[test]
    fn an_added_task_is_on_the_board_the_person_sees() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());

        let (error, added) = tool_json(
            "waylode_add_task",
            json!({
                "repo_path": repo,
                "title": "Build authentication flow",
                "description": "Implement OAuth2 and passkey support.",
                "status": "in_progress",
                "priority": 1,
                "severity": "high",
                "kind": "feature",
                "owner": "@alice",
                "due": "2026-04-01",
                "labels": ["auth", "security"],
                "repositories": ["GitPulse"],
                "planned_files": ["src/auth.rs"],
                "acceptance_criteria": ["Support PKCE", "Verify tokens"],
                "logs": "Traceback:\n  File auth.rs line 12"
            }),
        );
        assert!(!error, "add_task failed: {added}");
        assert_eq!(added["outcome"], "created");
        assert_eq!(added["task_id"], "gp-build-authentication-flow");
        assert_eq!(added["folded_into_description"]["planned_files"], 1);
        let (error, _) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-fix-critical-leak", "title": "Fix critical memory leak", "status": "ready", "priority": 0 }),
        );
        assert!(!error);

        // What the board does when this repository is opened.
        let board =
            crate::workbench::WorkbenchState::for_profile(&profile.path().join("workbench.sqlite"));
        let registered = board
            .board_register(&repo, "board-new-id", "board-request")
            .unwrap();
        let repository_id = registered["repository"]["id"].as_str().unwrap().to_string();
        assert_eq!(
            repository_id, added["repository"]["id"],
            "the board and the agent share one repository record"
        );
        let page = board
            .board_request(
                "items.list",
                &json!({"repository_id": repository_id, "limit": 50}).to_string(),
            )
            .unwrap();
        let titles: Vec<&str> = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["title"].as_str().unwrap())
            .collect();
        assert_eq!(page["total"], 2, "{titles:?}");
        assert!(
            titles.contains(&"Build authentication flow")
                && titles.contains(&"Fix critical memory leak")
        );
        let item = board
            .board_request("items.get", &json!({"id": added["item_id"]}).to_string())
            .unwrap()["item"]
            .clone();
        assert_eq!(item["status"], "in_progress");
        assert_eq!(item["owner"], "@alice");
        assert_eq!(item["severity"], "high");
        assert_eq!(item["due_at"], 1_775_044_800, "2026-04-01 at 12:00 UTC");
        assert_eq!(
            item["acceptance_criteria"],
            json!(["Support PKCE", "Verify tokens"])
        );
        assert_eq!(item["logs"], "Traceback:\n  File auth.rs line 12");
        let description = item["description"].as_str().unwrap();
        assert!(
            description.contains("## Planned files\n- src/auth.rs"),
            "{description}"
        );
        assert!(
            description.contains("## Related repositories\n- GitPulse"),
            "{description}"
        );

        // An agent reads the board back, by its own key.
        let (error, listed) = tool_json(
            "waylode_list_tasks",
            json!({ "repo_path": repo, "status": "ready" }),
        );
        assert!(!error, "{listed}");
        assert_eq!(listed["returned"], 1);
        assert_eq!(listed["tasks"][0]["title"], "Fix critical memory leak");
        let (error, fetched) = tool_json(
            "waylode_get_task",
            json!({ "repo_path": repo, "task_id": "gp-build-authentication-flow" }),
        );
        assert!(!error, "{fetched}");
        assert!(fetched["brief"]
            .as_str()
            .unwrap()
            .starts_with("# Task brief v1"));
        let (error, by_item) = tool_json(
            "waylode_get_task",
            json!({ "repo_path": repo, "task_id": added["item_id"] }),
        );
        assert!(!error && by_item["item_id"] == added["item_id"]);

        // A retry is refused, not duplicated; overwrite replaces content only.
        let (error, duplicate) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-fix-critical-leak", "title": "Duplicate" }),
        );
        assert!(
            error && duplicate.as_str().unwrap().contains("already_exists"),
            "{duplicate}"
        );
        let (error, replaced) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-fix-critical-leak", "title": "Updated title", "status": "ready", "priority": 0, "overwrite": true }),
        );
        assert!(!error, "{replaced}");
        assert_eq!(replaced["outcome"], "updated");
        let (_, again) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-fix-critical-leak", "title": "Updated title", "status": "ready", "priority": 0, "overwrite": true }),
        );
        assert_eq!(again["outcome"], "unchanged", "{again}");
        let page = board
            .board_request(
                "items.list",
                &json!({"repository_id": repository_id, "limit": 50}).to_string(),
            )
            .unwrap();
        assert_eq!(page["total"], 2, "overwrite never adds a card");
    }

    /// The skill is what agents read; it once promised limits, a sort order
    /// and a ledger record the code did not have. Its numbers and tool names
    /// are derived from the code here rather than trusted.
    #[test]
    fn the_tasks_skill_states_the_limits_and_tools_the_code_enforces() {
        use crate::tasks::file_tasks as ft;
        let skill = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../plugins/waylode/skills/tasks/SKILL.md"),
        )
        .unwrap();
        let grouped = |n: usize| {
            let digits = n.to_string();
            let mut out = String::new();
            for (i, c) in digits.chars().enumerate() {
                if i > 0 && (digits.len() - i).is_multiple_of(3) {
                    out.push(',');
                }
                out.push(c);
            }
            out
        };
        for claim in [
            format!("at most {} characters", ft::MAX_TASK_TITLE),
            format!("at most {} bytes. Defaults", ft::MAX_TASK_KEY),
            format!(
                "at most {} bytes including folded",
                grouped(ft::MAX_TASK_DESCRIPTION)
            ),
            format!(
                "At most {}, each at most {} bytes",
                ft::MAX_TASK_LABELS,
                ft::MAX_LABEL_BYTES
            ),
            format!(
                "At most {}, each at most {} bytes",
                ft::MAX_TASK_CRITERIA,
                grouped(ft::MAX_CRITERION_BYTES)
            ),
            format!("At most {}. The board", ft::MAX_TASK_PLANNED_FILES),
            format!("at most {} KiB", ft::MAX_TASK_LOGS / 1024),
            format!("over {} MiB", ft::MAX_BRIEF_BYTES / 1024 / 1024),
            format!("at most {} bytes; default", ft::MAX_KIND_BYTES),
            format!("At most {} bytes. |", ft::MAX_OWNER_BYTES),
            format!(
                "At most {} `item_id`s",
                crate::workbench::intake::MAX_REVIEWED_RELATED
            ),
            format!(
                "`reason` is required (at most {} characters)",
                grouped(crate::workbench::intake::MAX_REASON_CHARS)
            ),
            format!(
                "At most {} sources per call",
                crate::workbench::intake::MAX_MERGE_SOURCES
            ),
        ] {
            assert!(skill.contains(&claim), "SKILL.md does not state {claim:?}");
        }
        for status in ft::STATUSES {
            assert!(
                skill.contains(&format!("`{status}`")),
                "SKILL.md omits status {status}"
            );
        }
        let task_tools: Vec<String> = tools()
            .into_iter()
            .filter_map(|t| t["name"].as_str().map(str::to_string))
            .filter(|n| (n.ends_with("_task") || n.ends_with("_tasks")) && n != "waylode_task_view")
            .collect();
        assert_eq!(task_tools.len(), 7, "{task_tools:?}");
        for name in &task_tools {
            assert!(
                skill.contains(&format!("| `{name}` |")),
                "SKILL.md table omits {name}"
            );
        }
    }

    /// A task the person made on the board, the way the board makes it: a
    /// random id, linked to the repository the board registered.
    fn board_task(
        profile: &std::path::Path,
        repo: &str,
        id: &str,
    ) -> (crate::workbench::WorkbenchState, String) {
        let board =
            crate::workbench::WorkbenchState::for_profile(&profile.join("workbench.sqlite"));
        let registered = board
            .board_register(repo, "board-repo", "board-request")
            .unwrap();
        let repository_id = registered["repository"]["id"].as_str().unwrap().to_string();
        board
            .board_request(
                "items.put",
                &json!({
                    "id": id, "request_id": format!("put-{id}"), "expected_revision": 0,
                    "title": "Make the importer resumable", "description": "Background",
                    "status": "in_progress", "priority": 1, "severity": "high", "owner": "@sam",
                    "labels": ["import"], "acceptance_criteria": ["Resumes after a crash"],
                    "logs": "first trace",
                    "repository_ids": [repository_id], "primary_repository_id": repository_id,
                    "position": 7
                })
                .to_string(),
            )
            .unwrap();
        (board, repository_id)
    }

    /// The board an agent lists is the board the person sees: a task archived
    /// on it is not listed as live work unless the archive is asked for.
    #[test]
    fn list_tasks_reads_the_board_or_the_archive_never_both() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let (board, repository_id) = board_task(profile.path(), &repo, "on-the-board");
        board
            .board_request(
                "items.put",
                &json!({
                    "id": "in-the-archive", "request_id": "put-in-the-archive",
                    "expected_revision": 0, "title": "Shelved idea", "status": "backlog",
                    "archived": true,
                    "repository_ids": [repository_id], "primary_repository_id": repository_id,
                })
                .to_string(),
            )
            .unwrap();

        let (error, listed) = tool_json("waylode_list_tasks", json!({ "repo_path": repo }));
        assert!(!error, "{listed}");
        assert_eq!(listed["total"], 1, "{listed}");
        assert_eq!(listed["tasks"][0]["item_id"], "on-the-board");
        assert_eq!(listed["tasks"][0]["archived"], false);
        assert_eq!(listed["tasks"][0]["completed_at"], Value::Null);

        let (error, archive) = tool_json(
            "waylode_list_tasks",
            json!({ "repo_path": repo, "archived": true }),
        );
        assert!(!error, "{archive}");
        assert_eq!(archive["total"], 1, "{archive}");
        assert_eq!(archive["tasks"][0]["item_id"], "in-the-archive");
        assert_eq!(archive["tasks"][0]["archived"], true);

        // Not a boolean: refused by the schema, never read as "the board".
        let (error, refused) = tool_json(
            "waylode_list_tasks",
            json!({ "repo_path": repo, "archived": "yes" }),
        );
        assert!(error, "{refused}");
    }

    #[test]
    fn a_finished_task_reaches_done_on_the_board_with_only_its_status_changed() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let id = "6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11";
        let (board, _) = board_task(profile.path(), &repo, id);
        // An agent's `done` needs Manvi's passed verdict for the current head.
        crate::test_support::git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "base"]);
        crate::workbench::intake::gate_tests::verified(
            &dc_store::Store::open(profile.path().join("workbench.sqlite")).unwrap(),
            &dir,
            id,
        );
        let before = board
            .board_request("items.get", &json!({"id": id}).to_string())
            .unwrap()["item"]
            .clone();

        // The id a launched agent reads off its brief's `Task:` line.
        let (error, brief) = tool_json(
            "waylode_get_task",
            json!({"repo_path": repo, "task_id": id}),
        );
        assert!(!error, "{brief}");
        assert!(brief["brief"]
            .as_str()
            .unwrap()
            .contains(&format!("Task: {id} (revision 1)")));

        let summary = "Checkpointed every 500 rows; resumed import passes the crash test.";
        let (error, done) = tool_json(
            "waylode_complete_task",
            json!({"repo_path": repo, "task_id": id, "summary": summary, "expected_revision": 1}),
        );
        assert!(!error, "{done}");
        assert_eq!(done["outcome"], "updated");
        assert_eq!(done["previous_status"], "in_progress");
        assert_eq!(done["status"], "done");
        assert_eq!(done["summary_recorded"], true);

        // What the person sees: the card is Done, and nothing else moved.
        let after = board
            .board_request("items.get", &json!({"id": id}).to_string())
            .unwrap()["item"]
            .clone();
        assert_eq!(after["status"], "done");
        assert_eq!(after["revision"], 2);
        for key in [
            "title",
            "description",
            "priority",
            "severity",
            "owner",
            "labels",
            "acceptance_criteria",
            "repository_ids",
            "primary_repository_id",
            "position",
            "kind",
        ] {
            assert_eq!(after[key], before[key], "{key} changed");
        }
        let logs = after["logs"].as_str().unwrap();
        assert!(
            logs.starts_with("first trace\n\n--- Verification passed ("),
            "the verdict is attached to the history: {logs}"
        );
        assert!(
            logs.contains("\n\n--- Agent moved this task to done ("),
            "{logs}"
        );
        assert!(logs.ends_with(summary), "{logs}");

        // A retry changes nothing and records nothing twice.
        let (error, again) = tool_json(
            "waylode_complete_task",
            json!({"repo_path": repo, "task_id": id, "summary": summary}),
        );
        assert!(!error, "{again}");
        assert_eq!(again["outcome"], "unchanged");
        let replayed = board
            .board_request("items.get", &json!({"id": id}).to_string())
            .unwrap()["item"]
            .clone();
        assert_eq!(replayed["revision"], 2);
        assert_eq!(
            replayed["logs"].as_str().unwrap().matches(summary).count(),
            1
        );

        // Done is the person's to undo, not the agent's.
        let (error, reopened) = tool_json(
            "waylode_complete_task",
            json!({"repo_path": repo, "task_id": id, "status": "review"}),
        );
        assert!(
            error && reopened.as_str().unwrap().contains("already_done"),
            "{reopened}"
        );
    }

    /// A task launched while its checkout was busy runs in a worktree of its
    /// own, so the agent's `repo_path` is that linked worktree, not the
    /// checkout the board registered. It is still the same repository.
    #[test]
    fn an_agent_in_its_own_worktree_marks_the_task_of_its_repository_done() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        crate::test_support::git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "base"]);
        let id = "0b7d4e2a-91c3-4f6e-8a2d-5c4b3a291e70";
        let (board, _) = board_task(profile.path(), &repo, id);
        crate::workbench::intake::gate_tests::verified(
            &dc_store::Store::open(profile.path().join("workbench.sqlite")).unwrap(),
            &dir,
            id,
        );
        let lane = dir.path().join(".gitpulse/worktrees/import-0b7d4e2a");
        crate::test_support::git_in(
            dir.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "gitpulse/import-0b7d4e2a",
                lane.to_str().unwrap(),
            ],
        );

        let (error, done) = tool_json(
            "waylode_complete_task",
            json!({"repo_path": lane.to_str().unwrap(), "task_id": id, "summary": "Done in the lane."}),
        );
        assert!(!error, "{done}");
        assert_eq!(done["status"], "done");
        let after = board
            .board_request("items.get", &json!({"id": id}).to_string())
            .unwrap()["item"]
            .clone();
        assert_eq!(after["status"], "done");
    }

    #[test]
    fn completion_respects_a_changed_task_and_refuses_everything_it_should() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let id = "board-task-1";
        let (board, _) = board_task(profile.path(), &repo, id);
        // The person edited it after the agent read revision 1.
        let current = board
            .board_request("items.get", &json!({"id": id}).to_string())
            .unwrap()["item"]
            .clone();
        let mut edit = current.clone();
        for key in [
            "revision",
            "updated_at",
            "created_at",
            "completed_at",
            "locked_fields",
        ] {
            edit.as_object_mut().unwrap().remove(key);
        }
        edit["request_id"] = json!("person-edit");
        edit["expected_revision"] = json!(1);
        edit["title"] = json!("Make the importer resumable and fast");
        board.board_request("items.put", &edit.to_string()).unwrap();

        let (error, stale) = tool_json(
            "waylode_complete_task",
            json!({"repo_path": repo, "task_id": id, "expected_revision": 1}),
        );
        assert!(
            error && stale.as_str().unwrap().contains("revision_conflict"),
            "{stale}"
        );
        let unchanged = board
            .board_request("items.get", &json!({"id": id}).to_string())
            .unwrap()["item"]
            .clone();
        assert_eq!(unchanged["status"], "in_progress");

        // Without a pinned revision the move goes ahead on top of their edit.
        let (error, moved) = tool_json(
            "waylode_complete_task",
            json!({"repo_path": repo, "task_id": id, "status": "review"}),
        );
        assert!(!error, "{moved}");
        let saved = board
            .board_request("items.get", &json!({"id": id}).to_string())
            .unwrap()["item"]
            .clone();
        assert_eq!(saved["status"], "review");
        assert_eq!(
            saved["title"], "Make the importer resumable and fast",
            "the person's edit survives"
        );
        assert_eq!(saved["logs"], "first trace", "no summary, no log entry");

        for (arguments, expected) in [
            (
                json!({"repo_path": repo, "task_id": id, "status": "backlog"}),
                "status",
            ),
            (
                json!({"repo_path": repo, "task_id": "no-such-task"}),
                "not_found",
            ),
            (
                json!({"repo_path": repo, "task_id": id, "summary": "x".repeat(4001)}),
                "4000",
            ),
        ] {
            let (error, message) = tool_json("waylode_complete_task", arguments);
            assert!(error, "{message}");
            assert!(
                message.to_string().contains(expected),
                "{expected}: {message}"
            );
        }
        let (_, final_state) = tool_json(
            "waylode_get_task",
            json!({"repo_path": repo, "task_id": id}),
        );
        assert_eq!(final_state["task"]["status"], "review");
    }

    #[test]
    fn completion_never_reaches_a_task_of_another_repository() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let other = tempfile::tempdir().unwrap();
        let other_repo = other.path().to_string_lossy().into_owned();
        assert!(std::process::Command::new("git")
            .args(["init", "-q", &other_repo])
            .status_locked()
            .unwrap()
            .success());
        crate::test_support::trust_repo(other.path());
        let (board, _) = board_task(profile.path(), &other_repo, "other-task");
        // This repository needs a board record to be judged at all.
        board.board_register(&repo, "mine", "mine-request").unwrap();
        let (error, message) = tool_json(
            "waylode_complete_task",
            json!({"repo_path": repo, "task_id": "other-task"}),
        );
        assert!(
            error && message.as_str().unwrap().contains("not_found"),
            "{message}"
        );
        assert_eq!(
            board
                .board_request("items.get", r#"{"id":"other-task"}"#)
                .unwrap()["item"]["status"],
            "in_progress"
        );
    }

    /// Every revision the store recorded for an item, deleted or not.
    fn item_history(board: &crate::workbench::WorkbenchState, id: &str) -> Vec<Value> {
        board
            .board_request("items.history", &json!({"id": id}).to_string())
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .clone()
    }

    /// Through the real dispatch, on the profile the board reads: a filed
    /// task folded into a card the person made, the argument schema enforced
    /// before anything runs, and the same call again writing nothing.
    #[test]
    fn merging_over_mcp_folds_a_filed_task_into_the_persons_card() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let (board, _) = board_task(profile.path(), &repo, "board-keep");
        let (error, added) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-dup-import", "title": "Importer survives a crash",
                    "description": "token-dup", "acceptance_criteria": ["Keeps its cursor"],
                    "reviewed_related": ["board-keep"] }),
        );
        assert!(!error, "{added}");

        for (arguments, why) in [
            (
                json!({"repo_path": repo, "into_task_id": "board-keep", "sources": [], "reason": "r"}),
                "no sources",
            ),
            (
                json!({"repo_path": repo, "into_task_id": "board-keep", "sources": [{"task_id": "gp-dup-import", "force": true}], "reason": "r"}),
                "unknown source field",
            ),
            (
                json!({"repo_path": repo, "into_task_id": "board-keep", "sources": (0..=crate::workbench::intake::MAX_MERGE_SOURCES).map(|i| json!({"task_id": format!("t{i}")})).collect::<Vec<_>>(), "reason": "r"}),
                "too many sources",
            ),
            (
                json!({"repo_path": repo, "into_task_id": "board-keep", "sources": [{"task_id": "gp-dup-import"}]}),
                "no reason",
            ),
            (
                json!({"repo_path": repo, "into_task_id": "board-keep", "sources": [{"task_id": "gp-dup-import"}], "reason": "r", "even_if_running": "yes"}),
                "string flag",
            ),
            (
                json!({"repo_path": repo, "into_task_id": "board-keep", "sources": [{"task_id": "gp-dup-import", "expected_revision": "1"}], "reason": "r"}),
                "string revision",
            ),
        ] {
            let (error, message) = tool_json("waylode_merge_tasks", arguments);
            assert!(
                error && message.as_str().unwrap().starts_with("invalid arguments"),
                "{why}: {message}"
            );
        }
        assert!(
            item_history(&board, added["item_id"].as_str().unwrap()).len() == 1,
            "a refused call wrote nothing"
        );

        let call = json!({ "repo_path": repo, "into_task_id": "board-keep",
                           "sources": [{"task_id": "gp-dup-import", "expected_revision": 1}],
                           "reason": "Same importer work as the person's card." });
        let (error, merged) = tool_json("waylode_merge_tasks", call.clone());
        assert!(!error, "{merged}");
        assert_eq!(
            (merged["ok"].clone(), merged["outcome"].clone()),
            (json!(true), json!("merged")),
            "{merged:#}"
        );
        let kept = board
            .board_request("items.get", r#"{"id":"board-keep"}"#)
            .unwrap()["item"]
            .clone();
        assert!(
            kept["description"].as_str().unwrap().contains("token-dup"),
            "{kept}"
        );
        assert_eq!(
            kept["acceptance_criteria"],
            json!(["Resumes after a crash", "Keeps its cursor"])
        );
        assert_eq!(
            (kept["status"].clone(), kept["owner"].clone()),
            (json!("in_progress"), json!("@sam"))
        );

        let (error, gone) = tool_json(
            "waylode_get_task",
            json!({ "repo_path": repo, "task_id": "gp-dup-import" }),
        );
        let gone = gone.as_str().unwrap();
        assert!(
            error && gone.starts_with("task_merged:") && gone.contains("board-keep"),
            "{gone}"
        );

        let (error, again) = tool_json("waylode_merge_tasks", call);
        assert!(!error, "{again}");
        assert_eq!(again["outcome"], "unchanged", "{again:#}");
        assert_eq!(again["sources"][0]["outcome"], "already_merged");
    }

    #[test]
    fn a_filed_task_deleted_by_its_task_id_leaves_the_board_and_stays_deleted() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let (error, added) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-dup-login", "title": "Fix login (duplicate)", "status": "done" }),
        );
        assert!(!error, "{added}");
        let item_id = added["item_id"].as_str().unwrap().to_owned();
        let (error, _) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-keep", "title": "Keep me" }),
        );
        assert!(!error);

        let reason = "MERGED, NOT COMPLETED: folded into gp-login-overhaul.";
        let (error, deleted) = tool_json(
            "waylode_delete_task",
            json!({ "repo_path": repo, "task_id": "gp-dup-login", "reason": reason }),
        );
        assert!(!error, "{deleted}");
        assert_eq!(deleted["outcome"], "deleted");
        assert_eq!(deleted["item_id"], item_id.as_str());
        assert_eq!(deleted["deleted"], true);
        assert_eq!(deleted["reason_recorded"], true);
        assert_eq!(deleted["status"], "done");
        // One write for the reason, one for the delete.
        assert_eq!(deleted["revision"], 3);
        assert!(deleted["sequence"].as_u64().is_some(), "{deleted}");

        // The board no longer lists it; its sibling is untouched.
        let (error, listed) = tool_json("waylode_list_tasks", json!({ "repo_path": repo }));
        assert!(!error, "{listed}");
        let titles: Vec<&str> = listed["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, vec!["Keep me"]);
        assert_eq!(listed["total"], 1);
        let (error, gone) = tool_json(
            "waylode_get_task",
            json!({ "repo_path": repo, "task_id": "gp-dup-login" }),
        );
        // Not "no such task": an agent asking after it is told it was
        // deleted, and why.
        let gone = gone.as_str().unwrap();
        assert!(
            error
                && gone.starts_with("task_deleted:")
                && gone.contains("folded into gp-login-overhaul"),
            "{gone}"
        );

        // The reason is in the history, on the deleted revision itself.
        let board =
            crate::workbench::WorkbenchState::for_profile(&profile.path().join("workbench.sqlite"));
        let history = item_history(&board, &item_id);
        let last = history.last().unwrap();
        assert_eq!(last["deleted"], true);
        assert_eq!(last["revision"], 3);
        let logs = last["logs"].as_str().unwrap();
        assert!(
            logs.starts_with("--- Agent is deleting this task ("),
            "{logs}"
        );
        assert!(logs.ends_with(reason), "{logs}");

        // A second delete changes nothing and records nothing twice.
        let (error, again) = tool_json(
            "waylode_delete_task",
            json!({ "repo_path": repo, "task_id": item_id, "reason": reason }),
        );
        assert!(!error, "{again}");
        assert_eq!(again["outcome"], "unchanged");
        assert_eq!(again["revision"], 3);
        assert_eq!(again["reason_recorded"], true);
        assert_eq!(item_history(&board, &item_id).len(), 3);

        // The id is never handed out again.
        let (error, refiled) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-dup-login", "title": "Fix login again" }),
        );
        assert!(
            error && refiled.as_str().unwrap().contains("deleted_on_board"),
            "{refiled}"
        );
        let (error, overwritten) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-dup-login", "title": "Fix login again", "overwrite": true }),
        );
        assert!(
            error && overwritten.as_str().unwrap().contains("deleted_on_board"),
            "{overwritten}"
        );
        assert_eq!(item_history(&board, &item_id).len(), 3);
    }

    #[test]
    fn a_board_task_deleted_by_its_item_id_honours_the_revision_it_was_read_at() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let id = "board-dup-7";
        let (board, _) = board_task(profile.path(), &repo, id);
        let before = item_history(&board, id);

        // Read at revision 1, then the person edits it.
        let mut edit = board
            .board_request("items.get", &json!({"id": id}).to_string())
            .unwrap()["item"]
            .clone();
        for key in [
            "revision",
            "updated_at",
            "created_at",
            "completed_at",
            "locked_fields",
        ] {
            edit.as_object_mut().unwrap().remove(key);
        }
        edit["request_id"] = json!("person-edit");
        edit["expected_revision"] = json!(1);
        edit["title"] = json!("Make the importer resumable (kept)");
        board.board_request("items.put", &edit.to_string()).unwrap();

        let (error, stale) = tool_json(
            "waylode_delete_task",
            json!({ "repo_path": repo, "task_id": id, "reason": "Duplicate.", "expected_revision": 1 }),
        );
        assert!(
            error && stale.as_str().unwrap().contains("revision_conflict"),
            "{stale}"
        );
        // Refused before anything was written: no reason block, no delete.
        let current = board
            .board_request("items.get", &json!({"id": id}).to_string())
            .unwrap()["item"]
            .clone();
        assert_eq!(current["revision"], 2);
        assert_eq!(current["logs"], "first trace");
        assert_eq!(item_history(&board, id).len(), before.len() + 1);

        // Re-read at revision 2, the delete goes through.
        let (error, deleted) = tool_json(
            "waylode_delete_task",
            json!({ "repo_path": repo, "task_id": id, "reason": "Duplicate of board-1.", "expected_revision": 2 }),
        );
        assert!(!error, "{deleted}");
        assert_eq!(deleted["outcome"], "deleted");
        assert_eq!(deleted["item_id"], id);
        assert_eq!(deleted["title"], "Make the importer resumable (kept)");
        assert_eq!(deleted["revision"], 4);
        let err = board
            .board_request("items.get", &json!({"id": id}).to_string())
            .unwrap_err();
        assert_eq!(err.code, "not_found");
        let last = item_history(&board, id).last().unwrap().clone();
        assert_eq!(last["deleted"], true);
        let logs = last["logs"].as_str().unwrap();
        assert!(
            logs.starts_with("first trace\n\n--- Agent is deleting this task ("),
            "{logs}"
        );
        assert!(logs.ends_with("Duplicate of board-1."), "{logs}");
    }

    #[test]
    fn a_reason_left_by_a_refused_delete_is_not_recorded_twice() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let id = "board-dup-8";
        let (board, _) = board_task(profile.path(), &repo, id);
        // A previous attempt recorded its reason and was then refused, so the
        // task is still live and already carries the block.
        let reason = "Merged into board-1.";
        let mut edit = board
            .board_request("items.get", &json!({"id": id}).to_string())
            .unwrap()["item"]
            .clone();
        for key in [
            "revision",
            "updated_at",
            "created_at",
            "completed_at",
            "locked_fields",
        ] {
            edit.as_object_mut().unwrap().remove(key);
        }
        edit["request_id"] = json!("earlier-attempt");
        edit["expected_revision"] = json!(1);
        edit["logs"] = json!(format!(
            "first trace\n\n--- Agent is deleting this task (2026-10-06T00:00:00Z) ---\n{reason}"
        ));
        board.board_request("items.put", &edit.to_string()).unwrap();

        let (error, deleted) = tool_json(
            "waylode_delete_task",
            json!({ "repo_path": repo, "task_id": id, "reason": reason, "expected_revision": 2 }),
        );
        assert!(!error, "{deleted}");
        assert_eq!(deleted["outcome"], "deleted");
        // Straight to the delete: no second reason write.
        assert_eq!(deleted["revision"], 3);
        let last = item_history(&board, id).last().unwrap().clone();
        assert_eq!(last["logs"].as_str().unwrap().matches(reason).count(), 1);
    }

    #[test]
    fn deletion_never_reaches_a_task_of_another_repository_or_a_shared_one() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let other = tempfile::tempdir().unwrap();
        let other_repo = other.path().to_string_lossy().into_owned();
        assert!(std::process::Command::new("git")
            .args(["init", "-q", &other_repo])
            .status_locked()
            .unwrap()
            .success());
        crate::test_support::trust_repo(other.path());
        let (board, other_id) = board_task(profile.path(), &other_repo, "other-task");
        let mine = board.board_register(&repo, "mine", "mine-request").unwrap();
        let mine_id = mine["repository"]["id"].as_str().unwrap().to_owned();

        let (error, message) = tool_json(
            "waylode_delete_task",
            json!({"repo_path": repo, "task_id": "other-task", "reason": "Not mine."}),
        );
        assert!(
            error && message.as_str().unwrap().contains("not_found"),
            "{message}"
        );
        let survivor = board
            .board_request("items.get", r#"{"id":"other-task"}"#)
            .unwrap()["item"]
            .clone();
        assert_eq!(survivor["revision"], 1);
        assert_eq!(survivor["logs"], "first trace");

        // Linked to both: deleting it here would delete it there too.
        board
            .board_request(
                "items.put",
                &json!({
                    "id": "shared-task", "request_id": "put-shared", "expected_revision": 0,
                    "title": "Shared", "status": "ready",
                    "repository_ids": [mine_id, other_id], "primary_repository_id": mine_id,
                })
                .to_string(),
            )
            .unwrap();
        let (error, message) = tool_json(
            "waylode_delete_task",
            json!({"repo_path": repo, "task_id": "shared-task", "reason": "Duplicate."}),
        );
        assert!(
            error && message.as_str().unwrap().contains("shared_task"),
            "{message}"
        );
        assert_eq!(
            board
                .board_request("items.get", r#"{"id":"shared-task"}"#)
                .unwrap()["item"]["revision"],
            1
        );

        for (arguments, expected) in [
            (
                json!({"repo_path": repo, "task_id": "shared-task", "reason": "   "}),
                "reason is required",
            ),
            (
                json!({"repo_path": repo, "task_id": "shared-task", "reason": "x".repeat(1001)}),
                "1000",
            ),
            (
                json!({"repo_path": repo, "task_id": "no-such-task", "reason": "Gone."}),
                "not_found",
            ),
        ] {
            let (error, message) = tool_json("waylode_delete_task", arguments);
            assert!(error, "{message}");
            assert!(
                message.to_string().contains(expected),
                "{expected}: {message}"
            );
        }
    }

    /// The defect this gate answers: agents filed one task per finding — 39 on
    /// one board, 31 of which were later merged away — because nothing made
    /// them read the board before adding to it.
    #[test]
    fn a_task_like_open_work_is_refused_until_it_is_folded_in_or_reviewed() {
        let (dir, _profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        // A finished task never gates; an unrelated one is listed nowhere.
        let (error, done) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "dm-old", "title": "DevMap receiver attribution for method calls, first pass", "status": "done" }),
        );
        assert!(!error, "{done}");
        assert_eq!(
            done["related_check"],
            Value::Null,
            "the repository's first task has nothing to be checked against"
        );
        let (error, first) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "dm-crate-calls", "title": "DevMap: Rust calls into another crate get no caller edge", "labels": ["devmap", "resolver"] }),
        );
        assert!(!error, "{first}");
        assert_eq!(
            first["related_check"]["related_open_tasks"], 0,
            "done work is not open work"
        );
        let first_id = first["item_id"].as_str().unwrap().to_owned();
        let (error, unrelated) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "ci-windows", "title": "No Windows CI job runs the Go host tests" }),
        );
        assert!(!error, "{unrelated}");
        assert_eq!(unrelated["related_check"]["related_open_tasks"], 0);
        assert_eq!(unrelated["related_check"]["scan_complete"], true);
        assert_eq!(
            unrelated["related_check"]["open_tasks_compared"], 1,
            "the done task is not compared"
        );
        // A shared subsystem prefix that is also the shared label is one
        // coincidence, not two: every DevMap card would otherwise gate.
        let (error, corpus) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "dm-corpus", "title": "DevMap: precision corpus is too thin", "labels": ["devmap"] }),
        );
        assert!(!error, "{corpus}");
        assert_eq!(corpus["related_check"]["related_open_tasks"], 0);

        // The same kind of finding again: refused, and told where it belongs.
        let second = json!({ "repo_path": repo, "task_id": "dm-receiver", "title": "DevMap: method calls on a typed receiver get no caller edge", "labels": ["devmap"] });
        let (error, refused) = tool_json("waylode_add_task", second.clone());
        assert!(error, "{refused}");
        let message = refused.as_str().unwrap();
        assert!(message.starts_with("related_tasks_exist"), "{message}");
        assert!(message.contains(&first_id), "{message}");
        assert!(!message.contains("Windows"), "{message}");
        assert!(message.contains("overwrite: true"), "{message}");
        let (_, listed) = tool_json("waylode_list_tasks", json!({ "repo_path": repo }));
        assert_eq!(listed["total"], 4, "a refusal files nothing");

        // Reviewing something else does not count.
        let mut wrong = second.clone();
        wrong["reviewed_related"] = json!(["ft-0000"]);
        let (error, still) = tool_json("waylode_add_task", wrong);
        assert!(
            error && still.as_str().unwrap().starts_with("related_tasks_exist"),
            "{still}"
        );

        // Folding it in: the existing task, by its item_id, takes both.
        let (error, folded) = tool_json(
            "waylode_add_task",
            json!({
                "repo_path": repo, "task_id": first_id, "overwrite": true,
                "title": "DevMap: cross-crate and typed-receiver calls get no caller edge",
                "labels": ["devmap", "resolver"],
                "acceptance_criteria": ["`other_crate::f` gets an edge", "`recv.method()` on a typed receiver gets an edge"],
            }),
        );
        assert!(!error, "{folded}");
        assert_eq!(folded["outcome"], "updated");
        assert_eq!(folded["item_id"], first_id.as_str());
        assert_eq!(
            folded["related_check"],
            Value::Null,
            "an overwrite is never gated"
        );
        let (_, listed) = tool_json("waylode_list_tasks", json!({ "repo_path": repo }));
        assert_eq!(listed["total"], 4, "folded, not added");

        // Or, having read it and judged it separate, filed with the review named.
        let mut reviewed = second;
        reviewed["reviewed_related"] = json!([first_id]);
        let (error, filed) = tool_json("waylode_add_task", reviewed);
        assert!(!error, "{filed}");
        assert_eq!(filed["outcome"], "created");
        assert_eq!(filed["related_check"]["related_open_tasks"], 1);
    }

    /// The links a board task holds, read back the way the board reads them.
    fn board_links(profile: &tempfile::TempDir, repo: &str, item_id: &str) -> Value {
        let board =
            crate::workbench::WorkbenchState::for_profile(&profile.path().join("workbench.sqlite"));
        board
            .board_register(repo, "board-new-id", "board-request")
            .unwrap();
        board
            .board_request("items.get", &json!({"id": item_id}).to_string())
            .unwrap()["item"]["links"]
            .clone()
    }

    /// An agent that splits work off files it under the task it came from, by
    /// that task's key or its board id, and is not held back as "related work"
    /// for sharing the parent's words.
    #[test]
    fn a_task_can_be_filed_as_a_subtask_of_one_already_on_the_board() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let (error, parent) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-exporter", "title": "Ship the exporter pipeline", "labels": ["exporter"] }),
        );
        assert!(!error, "{parent}");
        assert_eq!(parent["parent_item_id"], Value::Null);
        let parent_id = parent["item_id"].as_str().unwrap().to_owned();

        // Same words and label as the parent: unfiled without the parent named.
        let sibling = json!({ "repo_path": repo, "task_id": "gp-exporter-retries", "title": "Ship the exporter pipeline retries", "labels": ["exporter"] });
        let (error, held) = tool_json("waylode_add_task", sibling.clone());
        assert!(
            error && held.as_str().unwrap().starts_with("related_tasks_exist"),
            "{held}"
        );

        let mut by_key = sibling.clone();
        by_key["parent_task_id"] = json!("gp-exporter");
        let (error, child) = tool_json("waylode_add_task", by_key);
        assert!(!error, "{child}");
        assert_eq!(child["outcome"], "created");
        assert_eq!(child["parent_item_id"], parent_id.as_str());
        assert_eq!(
            board_links(&profile, &repo, child["item_id"].as_str().unwrap()),
            json!([{"kind": "parent", "item_id": parent_id}])
        );

        let (error, by_id) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-exporter-docs", "title": "Document the exporter pipeline", "labels": ["exporter"],
                    "parent_task_id": parent_id, "reviewed_related": [child["item_id"]] }),
        );
        assert!(!error, "{by_id}");
        assert_eq!(by_id["parent_item_id"], parent_id.as_str());

        // Folding more into the child keeps it under the parent and does not
        // duplicate the link.
        let (error, again) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-exporter-retries", "overwrite": true,
                    "title": "Ship the exporter pipeline retries and backoff", "parent_task_id": "gp-exporter" }),
        );
        assert!(!error, "{again}");
        assert_eq!(again["outcome"], "updated");
        assert_eq!(
            board_links(&profile, &repo, child["item_id"].as_str().unwrap()),
            json!([{"kind": "parent", "item_id": parent_id}])
        );
    }

    #[test]
    fn a_subtask_naming_a_missing_or_deleted_parent_files_nothing() {
        let (dir, _profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        // No board yet: there is nothing to be a parent of, and no trace is left.
        let (error, none) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "title": "Orphaned subtask", "parent_task_id": "gp-nowhere" }),
        );
        assert!(error, "{none}");
        assert!(none.as_str().unwrap().contains("gp-nowhere"), "{none}");

        let (error, base) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-base", "title": "Rework the cache layer" }),
        );
        assert!(!error, "{base}");
        let (error, missing) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "title": "Prune stale shards", "parent_task_id": "gp-nowhere" }),
        );
        assert!(error, "{missing}");
        assert!(
            missing.as_str().unwrap().contains("gp-nowhere"),
            "{missing}"
        );

        let (error, deleted) = tool_json(
            "waylode_delete_task",
            json!({ "repo_path": repo, "task_id": "gp-base", "reason": "Superseded by another plan." }),
        );
        assert!(!error, "{deleted}");
        let (error, gone) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "title": "Prune stale shards", "parent_task_id": "gp-base" }),
        );
        assert!(error, "{gone}");
        assert!(gone.as_str().unwrap().contains("deleted"), "{gone}");

        let (_, listed) = tool_json("waylode_list_tasks", json!({ "repo_path": repo }));
        assert_eq!(listed["total"], 0, "a refused subtask files nothing");
    }

    /// The store's own rules decide a parent link, and the call that breaks one
    /// is an error that leaves the board as it was.
    #[test]
    fn a_parent_that_would_make_a_cycle_or_a_second_parent_is_refused() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let mut ids = std::collections::HashMap::new();
        for (key, title, parent) in [
            ("gp-a", "Quarterly roadmap alpha", None),
            ("gp-b", "Billing migration bravo", Some("gp-a")),
            ("gp-c", "Telemetry rollout charlie", Some("gp-b")),
        ] {
            let mut args = json!({ "repo_path": repo, "task_id": key, "title": title });
            if let Some(parent) = parent {
                args["parent_task_id"] = json!(parent);
            }
            let (error, filed) = tool_json("waylode_add_task", args);
            assert!(!error, "{key}: {filed}");
            ids.insert(key, filed["item_id"].as_str().unwrap().to_owned());
        }
        // The top of the chain cannot be hung under its own grandchild.
        let (error, cycle) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-a", "overwrite": true,
                    "title": "Quarterly roadmap alpha", "parent_task_id": "gp-c" }),
        );
        assert!(error, "{cycle}");
        assert!(cycle.as_str().unwrap().contains("subtask"), "{cycle}");
        assert_eq!(board_links(&profile, &repo, &ids["gp-a"]), json!([]));

        // A task has one parent: naming another replaces it, never adds a second.
        let (error, moved) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-c", "overwrite": true,
                    "title": "Telemetry rollout charlie", "parent_task_id": "gp-a" }),
        );
        assert!(!error, "{moved}");
        let links = board_links(&profile, &repo, moved["item_id"].as_str().unwrap());
        assert_eq!(links.as_array().unwrap().len(), 1, "{links}");
        assert_eq!(links[0]["item_id"], json!(ids["gp-a"]));
    }

    /// A chain past the store's depth bound is refused by the store and the
    /// error reaches the agent; the board keeps the chain it had.
    #[test]
    fn a_subtask_past_the_depth_bound_is_refused() {
        let (dir, _profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        // dc-store `MAX_PARENT_DEPTH`: the most tasks one parent chain holds.
        const DEPTH: usize = 256;
        let mut previous: Option<String> = None;
        for n in 0..DEPTH {
            let key = format!("gp-chain-{n}");
            // Words no other title shares, so the related-work check stays out of it.
            let mut args =
                json!({ "repo_path": repo, "task_id": key, "title": format!("zq{n} wv{n}") });
            if let Some(parent) = &previous {
                args["parent_task_id"] = json!(parent);
            }
            let (error, filed) = tool_json("waylode_add_task", args);
            assert!(!error, "link {n} of the chain: {filed}");
            previous = Some(key);
        }
        let (error, deeper) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-chain-too-deep", "title": "Zzyzx quux", "parent_task_id": previous }),
        );
        assert!(error, "{deeper}");
        assert!(deeper.as_str().unwrap().contains("deeper"), "{deeper}");
        let (_, listed) = tool_json(
            "waylode_list_tasks",
            json!({ "repo_path": repo, "limit": 1 }),
        );
        assert_eq!(listed["total"], DEPTH);
    }

    #[test]
    fn a_timeout_says_the_work_may_still_finish_and_the_outcome_is_unknown() {
        let ready = Ready {
            id: json!(7),
            modern: true,
            method: "tools/call".into(),
            params: json!({}),
        };
        let response = ready.timed_out(std::time::Duration::from_millis(1500));
        let error = response.error.expect("an error");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("not cancelled"), "{message}");
        assert!(message.contains("outcome is unknown"), "{message}");
        assert!(!message.contains("was abandoned"), "{message}");
        assert_eq!(error["data"]["outcomeUnknown"], true);
    }

    /// With 26 or more related open tasks, `add_task` used to be impossible:
    /// it required every related id in `reviewed_related`, whose schema capped
    /// the array at the 25 a refusal names.
    #[test]
    fn a_task_can_be_filed_after_reviewing_more_than_twenty_five_related_ones() {
        let (dir, _profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let mut ids: Vec<String> = Vec::new();
        for n in 0..30 {
            let (error, filed) = tool_json(
                "waylode_add_task",
                json!({
                    "repo_path": repo, "task_id": format!("imp-{n}"),
                    "title": format!("Importer crash handling case{n}x"), "labels": ["import"],
                    "reviewed_related": ids,
                }),
            );
            assert!(
                !error,
                "filing task {n} with {} reviewed: {filed}",
                ids.len()
            );
            ids.push(filed["item_id"].as_str().unwrap().to_owned());
        }
        // A refusal names one page and says the rest follow.
        let (error, refused) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "imp-last", "title": "Importer crash handling again", "labels": ["import"] }),
        );
        assert!(error, "{refused}");
        let message = refused.as_str().unwrap();
        assert!(message.contains("30 open tasks"), "{message}");
        assert!(message.contains("and 5 more"), "{message}");
        assert!(
            message.contains("the next refusal names the following ones"),
            "{message}"
        );
    }

    #[test]
    fn related_work_folds_into_a_task_the_person_made_on_the_board() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let id = "6a1d0c2e-board-made";
        let (board, _) = board_task(profile.path(), &repo, id);
        // Every related task must be named; naming one of two is not enough.
        let (error, _) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "imp-crash", "title": "Importer loses rows after a crash", "labels": ["import"], "reviewed_related": [id] }),
        );
        assert!(!error);
        let (error, refused) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "imp-resume", "title": "Importer should be resumable after a crash", "labels": ["import"], "reviewed_related": [id] }),
        );
        assert!(error, "{refused}");
        let message = refused.as_str().unwrap();
        assert!(message.contains("1 open task "), "{message}");
        assert!(!message.contains(id), "{message}");

        let (error, folded) = tool_json(
            "waylode_add_task",
            json!({
                "repo_path": repo, "task_id": id, "overwrite": true,
                "title": "Make the importer resumable", "description": "Background\n\nAlso: resume must not re-import committed rows.",
                "acceptance_criteria": ["Resumes after a crash", "Never re-imports a committed row"],
            }),
        );
        assert!(!error, "{folded}");
        assert_eq!(folded["outcome"], "updated");
        let item = board
            .board_request("items.get", &json!({"id": id}).to_string())
            .unwrap()["item"]
            .clone();
        assert!(item["description"].as_str().unwrap().contains("re-import"));
        assert_eq!(
            item["acceptance_criteria"],
            json!(["Resumes after a crash", "Never re-imports a committed row"])
        );
        assert_eq!(item["position"], 7, "where it sits on the board is kept");
        assert_eq!(item["revision"], 2);
        // What the agent did not send is the person's, and stays as they left it.
        assert_eq!(item["status"], "in_progress");
        assert_eq!(item["priority"], 1);
        assert_eq!(item["severity"], "high");
        assert_eq!(item["owner"], "@sam");
        assert_eq!(item["labels"], json!(["import"]));
        assert_eq!(item["logs"], "first trace");
    }

    #[test]
    fn task_writes_are_refused_for_an_untrusted_repository() {
        let (_dir, profile, repo) = task_fixture();
        let (error, message) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "title": "Injected" }),
        );
        assert!(
            error && message.as_str().unwrap().contains("untrusted_repository"),
            "{message}"
        );
        let (error, message) = tool_json("waylode_import_tasks", json!({ "repo_path": repo }));
        assert!(
            error && message.as_str().unwrap().contains("untrusted_repository"),
            "{message}"
        );
        let (error, message) = tool_json(
            "waylode_complete_task",
            json!({ "repo_path": repo, "task_id": "anything" }),
        );
        assert!(
            error && message.as_str().unwrap().contains("untrusted_repository"),
            "{message}"
        );
        let (error, message) = tool_json(
            "waylode_delete_task",
            json!({ "repo_path": repo, "task_id": "anything", "reason": "Duplicate." }),
        );
        assert!(
            error && message.as_str().unwrap().contains("untrusted_repository"),
            "{message}"
        );
        let (error, message) = tool_json(
            "waylode_merge_tasks",
            json!({
                "repo_path": repo,
                "into_task_id": "anything",
                "sources": [{ "task_id": "other" }],
                "reason": "Duplicate."
            }),
        );
        assert!(
            error && message.as_str().unwrap().contains("untrusted_repository"),
            "{message}"
        );
        // Refused before anything was registered under the repository.
        let store = dc_store::Store::open(profile.path().join("workbench.sqlite")).unwrap();
        let repos: Value =
            serde_json::from_str(&store.workbench_request("repositories.list", "{}").unwrap())
                .unwrap();
        assert_eq!(repos["total"], 0);
    }

    #[test]
    fn worktree_writes_are_refused_for_an_untrusted_repository() {
        let (_dir, _profile, repo) = task_fixture();
        // The fixture is a plain `git init`: an inert repository, which admits
        // Git and read tools and nothing else. Say so, so a change to the
        // fixture cannot turn this into a test of a different state.
        // Inert admission is unix-only (`inert::assess` refuses elsewhere), so
        // elsewhere the repository has no scope and the same tools refuse.
        assert_eq!(
            crate::repository_trust::inspect(&repo).unwrap().scope,
            if cfg!(unix) {
                crate::repository_trust::TrustScope::Inert
            } else {
                crate::repository_trust::TrustScope::None
            },
            "the fixture must be an inert repository"
        );
        let table = [
            (
                "waylode_worktree_create",
                json!({ "repo_path": repo, "branch": "feat/untrusted" }),
            ),
            (
                "waylode_worktree_switch",
                json!({ "repo_path": repo, "branch": "feat/untrusted", "create_if_missing": true }),
            ),
            (
                "waylode_worktree_isolate",
                json!({ "repo_path": repo, "worktree_path": repo }),
            ),
            (
                "waylode_worktree_prune",
                json!({ "repo_path": repo, "dry_run": false }),
            ),
            (
                "waylode_worktree_merge",
                json!({ "repo_path": repo, "source_branch": "feat/untrusted" }),
            ),
            (
                "waylode_worktree_claim",
                json!({ "repo_path": repo, "agent_id": "agent-untrusted", "branch": "feat/untrusted" }),
            ),
            (
                "waylode_worktree_release",
                json!({ "repo_path": repo, "agent_id": "agent-untrusted" }),
            ),
            (
                "waylode_worktree_send_message",
                json!({ "repo_path": repo, "from_agent": "agent-untrusted", "body": "probe" }),
            ),
            (
                "waylode_browser_open",
                json!({ "repo_path": repo, "url": "http://localhost:5173/" }),
            ),
            (
                "waylode_terminal_spawn",
                json!({ "repo_path": repo, "caller_session_id": "term-1-1", "caller_token": "gpst_probe" }),
            ),
            (
                "waylode_terminal_exec",
                json!({ "repo_path": repo, "command": "pwd", "caller_session_id": "term-1-1", "caller_token": "gpst_probe" }),
            ),
            (
                "waylode_terminal_open_file",
                json!({ "repo_path": repo, "path": "README.md", "caller_session_id": "term-1-1", "caller_token": "gpst_probe" }),
            ),
            (
                "waylode_terminal_send",
                json!({ "repo_path": repo, "child_session_id": "term-1-2", "input": "pwd", "caller_session_id": "term-1-1", "caller_token": "gpst_probe" }),
            ),
            (
                "waylode_terminal_close",
                json!({ "repo_path": repo, "child_session_id": "term-1-2", "caller_session_id": "term-1-1", "caller_token": "gpst_probe" }),
            ),
            (
                "waylode_inbox_post",
                json!({ "repo_path": repo, "from_agent": "agent-untrusted", "thread_key": "t-untrusted", "body": "probe" }),
            ),
            (
                "waylode_inbox_withdraw",
                json!({ "repo_path": repo, "from_agent": "agent-untrusted", "thread_key": "t-untrusted", "reason": "probe" }),
            ),
            (
                "waylode_kickoff_agent",
                json!({ "repo_path": repo, "from_agent": "agent-untrusted", "to_agent": "worker-1", "task_id": "gp-probe" }),
            ),
            (
                "waylode_agent_register",
                json!({ "repo_path": repo, "provider": "agy", "role": "probe" }),
            ),
            ("waylode_agent_peers", json!({ "repo_path": repo })),
            (
                "waylode_agent_send",
                json!({ "repo_path": repo, "from_peer": "claude:a", "to_peer": "agy:b", "body": "probe" }),
            ),
            (
                "waylode_agent_handoff",
                json!({ "repo_path": repo, "from_peer": "claude:a", "to_peer": "agy:b", "title": "probe", "acceptance": ["probe"] }),
            ),
            (
                "waylode_agent_result",
                json!({ "repo_path": repo, "from_peer": "agy:b", "handoff_id": "ho-probe", "status": "blocked", "summary": "probe" }),
            ),
            (
                "waylode_agent_inbox",
                json!({ "repo_path": repo, "for_peer": "agy:b" }),
            ),
            (
                "waylode_agent_wait",
                json!({ "repo_path": repo, "for_peer": "agy:b", "timeout_ms": 10 }),
            ),
            (
                "waylode_worktree_overlay_sync",
                json!({ "repo_path": repo }),
            ),
            (
                "waylode_terminal_adopt_pool",
                json!({ "repo_path": repo, "pool_id": "pool-probe", "pool_token": "gppt_probe_0123456789" }),
            ),
            (
                "waylode_inbox_answer",
                json!({ "repo_path": repo, "from_agent": "agent-untrusted", "thread_key": "t-untrusted", "body": "probe" }),
            ),
            (
                "waylode_agent_deregister",
                json!({ "repo_path": repo, "peer_id": "agy:b" }),
            ),
            (
                "waylode_claim_transfer",
                json!({ "repo_path": repo, "from_peer": "claude:a", "to_peer": "agy:b" }),
            ),
            (
                "waylode_session_teardown",
                json!({ "repo_path": repo, "dry_run": true }),
            ),
            (
                "waylode_worktree_merge_batch",
                json!({ "repo_path": repo, "lanes": [{ "branch": "feat/untrusted" }] }),
            ),
            (
                "waylode_land_proposals",
                json!({ "repo_path": repo, "action": "list" }),
            ),
            (
                "waylode_stack_restack",
                json!({ "repo_path": repo, "branch": "feat/untrusted", "onto": "main" }),
            ),
            (
                "waylode_checkpoint_restore",
                json!({ "repo_path": repo, "list_op_snapshots": true }),
            ),
            (
                "waylode_worktree_commit",
                json!({ "repo_path": repo, "message": "probe" }),
            ),
            (
                "waylode_set_task_symbols",
                json!({ "repo_path": repo, "task_id": "gp-x", "planned_symbols": ["a::b"] }),
            ),
            (
                "waylode_pr_create",
                json!({ "repo_path": repo, "title": "probe", "base": "main" }),
            ),
            (
                "waylode_pr_review",
                json!({ "repo_path": repo, "number": 1, "verdict": "comment", "body": "probe" }),
            ),
            (
                "waylode_pr_merge",
                json!({ "repo_path": repo, "number": 1, "head_oid": "a".repeat(40) }),
            ),
            (
                "waylode_pr_sync",
                json!({ "repo_path": repo, "offline": true }),
            ),
            (
                "waylode_pr_execute_plan",
                json!({ "repo_path": repo, "plan_hash": "probe", "approval_receipt": "probe" }),
            ),
        ];
        // Every tool that is not read-only must be probed here on the inert
        // fixture (or by `task_writes_are_refused_for_an_untrusted_repository`
        // for the board), so a write tool added later cannot reach an inert
        // repository without a test saying it is refused.
        let probed: std::collections::BTreeSet<&str> = table
            .iter()
            .map(|(name, _)| *name)
            .chain([
                "waylode_add_task",
                "waylode_import_tasks",
                "waylode_complete_task",
                "waylode_delete_task",
                "waylode_merge_tasks",
            ])
            .chain(
                super::REPOSITORY_INDEPENDENT_WRITES
                    .iter()
                    .map(|(name, _)| *name),
            )
            .collect();
        let unprobed: Vec<String> = tools()
            .iter()
            .filter(|tool| tool["annotations"]["readOnlyHint"] != true)
            .filter_map(|tool| tool["name"].as_str())
            .filter(|name| !probed.contains(name))
            .map(str::to_string)
            .collect();
        assert!(
            unprobed.is_empty(),
            "write tools with no inert-repository refusal probe: {unprobed:?}"
        );
        // Every probe is run and every miss is reported together, so one
        // wrongly shaped probe does not hide the others.
        let mut unrefused = Vec::new();
        for (name, args) in table {
            let (error, message) = tool_json(name, args);
            let refused = error
                && message
                    .as_str()
                    .unwrap_or_default()
                    .contains(crate::repository_trust::REQUIRED);
            if !refused {
                unrefused.push(format!("{name}: {message}"));
            }
        }
        assert!(
            unrefused.is_empty(),
            "tools that did not refuse an inert repository: {unrefused:#?}"
        );
    }

    #[test]
    fn reads_of_a_machine_with_no_board_create_nothing() {
        let (_dir, profile, repo) = task_fixture();
        let (error, listed) = tool_json("waylode_list_tasks", json!({ "repo_path": repo }));
        assert!(!error);
        assert_eq!(listed["repository"], Value::Null);
        assert!(listed["note"].as_str().unwrap().contains("not the same as"));
        let (error, _) = tool_json(
            "waylode_get_task",
            json!({ "repo_path": repo, "task_id": "gp-x" }),
        );
        assert!(error);
        assert!(!profile.path().join("workbench.sqlite").exists());
    }

    #[test]
    fn imported_briefs_reach_the_board_and_every_file_is_accounted_for() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let tasks = dir.path().join("tasks");
        std::fs::create_dir(&tasks).unwrap();
        std::fs::write(
            tasks.join("gp-a.md"),
            "---\nid: gp-a\ntitle: Alpha\nstatus: ready\npriority: 1\n---\n",
        )
        .unwrap();
        std::fs::write(
            tasks.join("gp-b.md"),
            "---\nid: gp-b\ntitle: Beta\nstatus: backlog\npriority: 0\n---\n",
        )
        .unwrap();
        std::fs::write(
            tasks.join("broken.md"),
            "---\ntitle: Broken\nstatus: someday\n---\n",
        )
        .unwrap();

        let (error, report) = tool_json("waylode_import_tasks", json!({ "repo_path": repo }));
        assert!(!error, "{report}");
        assert_eq!(
            report["ok"], false,
            "one brief is invalid, so not everything was placed"
        );
        assert_eq!(
            (
                report["found"].as_u64(),
                report["created"].as_u64(),
                report["invalid"].as_u64()
            ),
            (Some(3), Some(2), Some(1))
        );
        let broken = report["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["file"] == "tasks/broken.md")
            .unwrap();
        assert!(broken["reason"]
            .as_str()
            .unwrap()
            .contains("unknown status"));

        let (_, again) = tool_json("waylode_import_tasks", json!({ "repo_path": repo }));
        assert_eq!(
            (again["created"].as_u64(), again["already_present"].as_u64()),
            (Some(0), Some(2)),
            "{again}"
        );

        let board =
            crate::workbench::WorkbenchState::for_profile(&profile.path().join("workbench.sqlite"));
        let repository_id = board
            .board_register(&repo, "board-id", "board-req")
            .unwrap()["repository"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let page = board
            .board_request(
                "items.list",
                &json!({"repository_id": repository_id, "limit": 50}).to_string(),
            )
            .unwrap();
        assert_eq!(page["total"], 2);
    }

    // ---- typed arguments: the integer policy, the advertised bounds, the schema contract ----

    /// The person edits a card after an agent read it at revision 1.
    fn person_edits(board: &crate::workbench::WorkbenchState, id: &str) {
        let mut edit = board
            .board_request("items.get", &json!({ "id": id }).to_string())
            .unwrap()["item"]
            .clone();
        for key in [
            "revision",
            "updated_at",
            "created_at",
            "completed_at",
            "locked_fields",
        ] {
            edit.as_object_mut().unwrap().remove(key);
        }
        edit["request_id"] = json!(format!("person-edit-{id}"));
        edit["expected_revision"] = json!(1);
        edit["title"] = json!("Edited by the person");
        board.board_request("items.put", &edit.to_string()).unwrap();
    }

    fn board_item(board: &crate::workbench::WorkbenchState, id: &str) -> Value {
        board
            .board_request("items.get", &json!({ "id": id }).to_string())
            .unwrap()["item"]
            .clone()
    }

    #[test]
    fn complete_task_with_a_whole_float_revision_still_conflicts() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let id = "board-task-1";
        let (board, _) = board_task(profile.path(), &repo, id);
        person_edits(&board, id);

        let (error, stale) = tool_json(
            "waylode_complete_task",
            json!({ "repo_path": repo, "task_id": id, "expected_revision": 1.0 }),
        );
        assert!(
            error && stale.as_str().unwrap().contains("revision_conflict"),
            "{stale}"
        );
        assert_eq!(board_item(&board, id)["status"], "in_progress");
    }

    #[test]
    fn delete_task_with_a_whole_float_revision_still_conflicts() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let id = "board-task-1";
        let (board, _) = board_task(profile.path(), &repo, id);
        person_edits(&board, id);

        let (error, stale) = tool_json(
            "waylode_delete_task",
            json!({ "repo_path": repo, "task_id": id, "reason": "Duplicate.", "expected_revision": 1.0 }),
        );
        assert!(
            error && stale.as_str().unwrap().contains("revision_conflict"),
            "{stale}"
        );
        assert_eq!(
            board_item(&board, id)["title"],
            "Edited by the person",
            "the task is still on the board"
        );
    }

    #[test]
    fn merge_tasks_with_a_whole_float_into_revision_still_conflicts() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let (board, _) = board_task(profile.path(), &repo, "board-keep");
        let (error, added) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-dup-import", "title": "Importer survives a crash",
                    "reviewed_related": ["board-keep"] }),
        );
        assert!(!error, "{added}");
        person_edits(&board, "board-keep");

        let (error, stale) = tool_json(
            "waylode_merge_tasks",
            json!({ "repo_path": repo, "into_task_id": "board-keep", "into_expected_revision": 1.0,
                    "sources": [{ "task_id": "gp-dup-import" }], "reason": "Same work." }),
        );
        assert!(
            error && stale.as_str().unwrap().contains("revision_conflict"),
            "{stale}"
        );
        assert_eq!(
            board_item(&board, "board-keep")["description"],
            "Background",
            "nothing was folded in"
        );
    }

    #[test]
    fn merge_tasks_with_a_whole_float_source_revision_still_conflicts() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let (_board, _) = board_task(profile.path(), &repo, "board-keep");
        let (error, added) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-dup-import", "title": "Importer survives a crash",
                    "reviewed_related": ["board-keep"] }),
        );
        assert!(!error, "{added}");
        let board =
            crate::workbench::WorkbenchState::for_profile(&profile.path().join("workbench.sqlite"));
        person_edits(&board, added["item_id"].as_str().unwrap());

        let (error, stale) = tool_json(
            "waylode_merge_tasks",
            json!({ "repo_path": repo, "into_task_id": "board-keep",
                    "sources": [{ "task_id": "gp-dup-import", "expected_revision": 1.0 }],
                    "reason": "Same work." }),
        );
        assert!(
            error && stale.as_str().unwrap().contains("revision_conflict"),
            "{stale}"
        );
    }

    /// A task filed through the tool, then edited by the person so it sits at
    /// revision 2. Returns the board and the task's item_id.
    fn filed_then_edited(
        dir: &tempfile::TempDir,
        profile: &tempfile::TempDir,
        repo: &str,
    ) -> (crate::workbench::WorkbenchState, String) {
        crate::test_support::trust_repo(dir.path());
        let (error, added) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-held", "title": "Held card" }),
        );
        assert!(!error, "{added}");
        assert_eq!(added["revision"], 1, "{added}");
        let id = added["item_id"].as_str().unwrap().to_string();
        let board =
            crate::workbench::WorkbenchState::for_profile(&profile.path().join("workbench.sqlite"));
        person_edits(&board, &id);
        assert_eq!(board_item(&board, &id)["revision"], 2);
        (board, id)
    }

    /// What an overwrite did before `expected_revision` existed, and still does
    /// when it is not passed: it replaces the content whatever revision the
    /// card has reached, so a person's edit made after the agent last read it
    /// is overwritten.
    #[test]
    fn add_task_overwrite_without_a_revision_replaces_a_card_edited_since_it_was_read() {
        let (dir, profile, repo) = task_fixture();
        let (board, id) = filed_then_edited(&dir, &profile, &repo);

        let (error, replaced) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-held", "title": "Agent rewrite", "overwrite": true }),
        );
        assert!(!error, "{replaced}");
        assert_eq!(replaced["outcome"], "updated", "{replaced}");
        assert_eq!(replaced["revision"], 3, "{replaced}");
        assert_eq!(board_item(&board, &id)["title"], "Agent rewrite");
    }

    #[test]
    fn add_task_overwrite_held_to_a_stale_revision_is_refused_and_writes_nothing() {
        let (dir, profile, repo) = task_fixture();
        let (board, id) = filed_then_edited(&dir, &profile, &repo);

        let (error, stale) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-held", "title": "Agent rewrite",
                    "overwrite": true, "expected_revision": 1 }),
        );
        let message = stale.as_str().unwrap_or_default();
        assert!(
            error && message.contains("revision_conflict") && message.contains("revision 2"),
            "{stale}"
        );
        let after = board_item(&board, &id);
        assert_eq!(after["title"], "Edited by the person");
        assert_eq!(after["revision"], 2, "nothing was written");
    }

    #[test]
    fn add_task_overwrite_held_to_the_current_revision_goes_through() {
        let (dir, profile, repo) = task_fixture();
        let (board, id) = filed_then_edited(&dir, &profile, &repo);

        let (error, saved) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-held", "title": "Agent rewrite",
                    "overwrite": true, "expected_revision": 2.0 }),
        );
        assert!(!error, "{saved}");
        assert_eq!(saved["outcome"], "updated", "{saved}");
        assert_eq!(saved["revision"], 3, "{saved}");
        assert_eq!(board_item(&board, &id)["title"], "Agent rewrite");
    }

    /// A revision names a card that exists, and only an overwrite can be held
    /// to one: both other readings are refused instead of guessed at, so a
    /// caller never believes a write was guarded when it was not.
    #[test]
    fn add_task_expected_revision_without_an_overwrite_or_without_a_card_is_refused() {
        let (dir, profile, repo) = task_fixture();
        let (board, id) = filed_then_edited(&dir, &profile, &repo);

        let (error, refused) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-held", "title": "Agent rewrite",
                    "expected_revision": 2 }),
        );
        let message = refused.as_str().unwrap_or_default();
        assert!(error && message.contains("invalid_input"), "{refused}");
        assert_eq!(board_item(&board, &id)["title"], "Edited by the person");

        let (error, refused) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-never-filed", "title": "Brand new card",
                    "overwrite": true, "expected_revision": 1 }),
        );
        let message = refused.as_str().unwrap_or_default();
        assert!(error && message.contains("not_found"), "{refused}");
        let (_, listed) = tool_json("waylode_list_tasks", json!({ "repo_path": repo }));
        assert_eq!(listed["total"], 1, "no card was created: {listed}");
    }

    /// Folding into a card the person made on the board is an overwrite by its
    /// board item_id, which takes a different path through the owner than a
    /// card the tool filed; the held revision applies to it the same way.
    #[test]
    fn add_task_overwrite_by_board_item_id_is_held_to_the_revision_too() {
        let (dir, profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let (board, _) = board_task(profile.path(), &repo, "board-keep");
        person_edits(&board, "board-keep");

        let (error, stale) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "board-keep", "title": "Agent rewrite",
                    "overwrite": true, "expected_revision": 1 }),
        );
        assert!(
            error && stale.as_str().unwrap().contains("revision_conflict"),
            "{stale}"
        );
        assert_eq!(
            board_item(&board, "board-keep")["title"],
            "Edited by the person"
        );

        let (error, saved) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "board-keep", "title": "Agent rewrite",
                    "overwrite": true, "expected_revision": 2 }),
        );
        assert!(!error, "{saved}");
        assert_eq!(saved["outcome"], "updated", "{saved}");
        assert_eq!(board_item(&board, "board-keep")["title"], "Agent rewrite");
        assert_eq!(board_item(&board, "board-keep")["position"], 7);
    }

    /// A card deleted since the agent read it is named as deleted, with the
    /// reason, as the other tools name it; it is not reported as never filed.
    #[test]
    fn add_task_overwrite_held_to_a_revision_names_a_card_deleted_since() {
        let (dir, profile, repo) = task_fixture();
        let (_board, _id) = filed_then_edited(&dir, &profile, &repo);
        let (error, deleted) = tool_json(
            "waylode_delete_task",
            json!({ "repo_path": repo, "task_id": "gp-held", "reason": "Obsolete work." }),
        );
        assert!(!error, "{deleted}");

        let (error, refused) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "task_id": "gp-held", "title": "Agent rewrite",
                    "overwrite": true, "expected_revision": 2 }),
        );
        let message = refused.as_str().unwrap_or_default();
        assert!(
            error && message.contains("task_deleted") && message.contains("Obsolete work."),
            "{refused}"
        );
    }

    /// Deliberately stricter than complete and delete, which answer a retry
    /// whose state already matches as `unchanged` before looking at the
    /// revision: a held overwrite is refused at any revision but the one named,
    /// even when its content equals what is stored, so a stale view is always
    /// told to re-read.
    #[test]
    fn add_task_held_overwrite_at_a_stale_revision_is_refused_even_with_identical_content() {
        let (dir, profile, repo) = task_fixture();
        let (_board, _id) = filed_then_edited(&dir, &profile, &repo);
        let identical = json!({ "repo_path": repo, "task_id": "gp-held",
                                "title": "Edited by the person", "overwrite": true });
        let (error, same) = tool_json("waylode_add_task", identical.clone());
        assert!(!error, "{same}");
        assert_eq!(same["outcome"], "unchanged", "{same}");

        let mut held = identical;
        held["expected_revision"] = json!(1);
        let (error, stale) = tool_json("waylode_add_task", held);
        assert!(
            error && stale.as_str().unwrap().contains("revision_conflict"),
            "{stale}"
        );
    }

    #[test]
    fn add_task_expected_revision_is_held_to_the_same_bounds_as_the_other_tools() {
        let (dir, profile, repo) = task_fixture();
        let (board, id) = filed_then_edited(&dir, &profile, &repo);
        let schema = tools()
            .into_iter()
            .find(|t| t["name"] == "waylode_add_task")
            .expect("waylode_add_task is advertised")["inputSchema"]
            .clone();
        let property = &schema["properties"]["expected_revision"];
        assert_eq!(property["type"], "integer", "{property}");
        assert_eq!(
            (property["minimum"].as_u64(), property["maximum"].as_u64()),
            (Some(1), Some(MAX_REVISION)),
        );
        assert!(
            !schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|name| name == "expected_revision"),
            "the argument is optional"
        );
        for bad in [
            json!(0),
            json!(-1),
            json!(1.5),
            json!("2"),
            json!(MAX_REVISION + 1),
        ] {
            let arguments = json!({ "repo_path": repo, "task_id": "gp-held", "title": "Agent rewrite",
                                    "overwrite": true, "expected_revision": bad });
            let (error, refused) = tool_json("waylode_add_task", arguments);
            assert!(
                error
                    && refused
                        .as_str()
                        .unwrap_or_default()
                        .contains("expected_revision"),
                "{bad} was accepted: {refused}"
            );
        }
        assert_eq!(board_item(&board, &id)["title"], "Edited by the person");
    }

    fn ledger_repo_with_events(count: usize) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        crate::test_support::git_in(dir.path(), &["init", "-q"]);
        crate::test_support::trust_repo(dir.path());
        let repo = dir
            .path()
            .canonicalize()
            .expect("canonical")
            .to_string_lossy()
            .into_owned();
        for _ in 0..count {
            crate::ledger::append(crate::ledger::Draft {
                repo_path: repo.clone(),
                action: "git.commit".to_string(),
                actor_kind: Some(crate::ledger::ActorKind::Human),
                outcome: Some(crate::ledger::Outcome::Ok),
                ..Default::default()
            })
            .expect("append");
        }
        (dir, repo)
    }

    #[test]
    fn ledger_events_cursor_3_0_continues_after_event_3() {
        let (_dir, repo) = ledger_repo_with_events(6);
        let (error, page) = tool_json(
            "waylode_ledger_events",
            json!({ "repo_path": repo, "cursor": 3.0 }),
        );
        assert!(!error, "{page}");
        assert_eq!(page["returned"], 3, "{page}");
        assert_eq!(page["events"][0]["id"], 4, "never restarts at 0: {page}");
    }

    #[test]
    fn ledger_events_cursor_above_i64_max_is_invalid_params() {
        let (_dir, repo) = ledger_repo_with_events(2);
        for cursor in [json!(9_223_372_036_854_775_808_u64), json!(u64::MAX)] {
            let (error, refused) = tool_json(
                "waylode_ledger_events",
                json!({ "repo_path": repo, "cursor": cursor }),
            );
            assert!(error, "{cursor}: {refused}");
            assert!(refused.as_str().unwrap().contains("cursor"), "{refused}");
        }
    }

    #[test]
    fn list_tasks_limit_10_0_returns_ten_not_fifty() {
        let (dir, _profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let words = [
            "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india",
            "juliet", "kilo", "lima",
        ];
        let mut filed: Vec<String> = Vec::new();
        for (index, word) in words.iter().enumerate() {
            let (error, added) = tool_json(
                "waylode_add_task",
                json!({ "repo_path": repo, "task_id": format!("gp-limit-{index}"),
                        "title": format!("{word} {}", word.len() * 7919),
                        "reviewed_related": filed }),
            );
            assert!(!error, "{added}");
            filed.push(added["item_id"].as_str().unwrap().to_string());
        }
        let (error, ten) = tool_json(
            "waylode_list_tasks",
            json!({ "repo_path": repo, "limit": 10 }),
        );
        assert!(!error, "{ten}");
        assert_eq!(ten["returned"], 10, "{ten}");
        let (error, float_ten) = tool_json(
            "waylode_list_tasks",
            json!({ "repo_path": repo, "limit": 10.0 }),
        );
        assert!(!error, "{float_ten}");
        assert_eq!(float_ten["returned"], 10, "{float_ten}");
    }

    #[test]
    fn add_task_priority_1_0_is_high() {
        let (dir, _profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let (error, added) = tool_json(
            "waylode_add_task",
            json!({ "repo_path": repo, "title": "Prioritised work", "priority": 1.0 }),
        );
        assert!(!error, "{added}");
        assert_eq!(added["priority"], 1, "{added}");
    }

    #[test]
    fn a_u32_argument_of_4294967296_is_refused() {
        // Every tool must reach argument validation, so the off-by-default awake family is switched on.
        with_awake_family_on(|| {
            for tool in tools() {
                let name = tool["name"].as_str().unwrap();
                for (argument, schema) in tool["inputSchema"]["properties"].as_object().unwrap() {
                    // The arguments that reach a `u32` (or narrower) parameter.
                    let reaches_u32 = schema["maximum"]
                        .as_u64()
                        .is_some_and(|max| max <= u64::from(u32::MAX));
                    if schema["type"] != "integer" || !reaches_u32 {
                        continue;
                    }
                    let mut arguments = sample(&tool["inputSchema"]);
                    arguments["repo_path"] = json!("/no/such/repo");
                    arguments[argument] = json!(4_294_967_296_u64);
                    let error = handle_tool_call(name, &arguments)
                        .expect_err(&format!("{name}.{argument} accepted 2^32"));
                    assert!(
                        error.starts_with("invalid arguments for")
                            && error.contains(argument.as_str()),
                        "{name}.{argument}: {error}"
                    );
                }
            }
        });
    }

    /// The slice of this file's production code that holds `start` up to `end`.
    fn between<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
        let from = source.find(start).unwrap_or_else(|| panic!("no {start}"));
        let rest = &source[from..];
        &rest[..rest.find(end).unwrap_or_else(|| panic!("no {end}"))]
    }

    #[test]
    fn no_handler_reads_raw_arguments() {
        let mod_rs = include_str!("mod.rs");
        let parity = include_str!("devmap_parity.rs");
        // The handlers that follow the dispatcher belong to what is scanned.
        let scanned = between(mod_rs, "fn handle_tool_call(", "\nfn missing_meta(");
        for handler in ["fn turn_checkpoints(", "fn handle_worktree_commit("] {
            assert!(scanned.contains(handler), "{handler}");
        }
        for (what, body) in [
            (
                "handle_tool_call",
                between(mod_rs, "fn handle_tool_call(", "\nfn missing_meta("),
            ),
            (
                "devmap_parity::handle",
                between(parity, "pub fn handle(", "#[cfg(test)]"),
            ),
        ] {
            assert_eq!(raw_reads(body), [""; 0], "{what} reads the raw arguments");
        }
        // Both slices hold the dispatch itself, not a fragment before it.
        assert!(between(mod_rs, "fn handle_tool_call(", "\n}\n").contains("Unknown tool"));
        // And a handler that did read them would be caught.
        assert_eq!(
            raw_reads(r#"let limit = arguments["limit"].as_u64().unwrap_or(5) as u32;"#),
            ["arguments[", ".as_u64()", " as u32"]
        );
    }

    /// The ways a handler could read an argument around its typed struct.
    fn raw_reads(body: &str) -> Vec<&'static str> {
        ["arguments[", ".as_i64()", ".as_u64()", " as u32"]
            .into_iter()
            .filter(|needle| body.contains(needle))
            .collect()
    }

    // -- bounded strings --

    #[derive(Clone)]
    enum Seg {
        Key(String),
        First,
    }

    struct Bounded {
        tool: String,
        path: Vec<Seg>,
        name: String,
        min: u64,
        max: u64,
        description: String,
        in_array: bool,
    }

    fn bounded_strings() -> Vec<Bounded> {
        fn walk(tool: &str, schema: &Value, path: &mut Vec<Seg>, out: &mut Vec<Bounded>) {
            for (name, prop) in schema["properties"].as_object().unwrap() {
                path.push(Seg::Key(name.clone()));
                match prop["type"].as_str() {
                    Some("string") if prop["enum"].is_null() => out.push(Bounded {
                        tool: tool.to_string(),
                        path: path.clone(),
                        name: name.clone(),
                        min: prop["minLength"].as_u64().unwrap_or(0),
                        max: prop["maxLength"].as_u64().expect("maxLength"),
                        description: prop["description"].as_str().unwrap_or_default().into(),
                        in_array: false,
                    }),
                    Some("array") => {
                        path.push(Seg::First);
                        match prop["items"]["type"].as_str() {
                            Some("string") => out.push(Bounded {
                                tool: tool.to_string(),
                                path: path.clone(),
                                name: name.clone(),
                                min: prop["items"]["minLength"].as_u64().unwrap_or(0),
                                max: prop["items"]["maxLength"].as_u64().expect("maxLength"),
                                description: prop["description"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .into(),
                                in_array: true,
                            }),
                            Some("object") => walk(tool, &prop["items"], path, out),
                            _ => {}
                        }
                        path.pop();
                    }
                    _ => {}
                }
                path.pop();
            }
        }
        let mut out = Vec::new();
        for tool in tools() {
            walk(
                tool["name"].as_str().unwrap(),
                &tool["inputSchema"],
                &mut Vec::new(),
                &mut out,
            );
        }
        out
    }

    /// The smallest arguments the schema accepts.
    fn sample(schema: &Value) -> Value {
        match schema["type"].as_str() {
            Some("string") => match schema["enum"].as_array().and_then(|e| e.first()) {
                Some(first) => first.clone(),
                None => {
                    let min_len = schema["minLength"].as_u64().unwrap_or(1).max(1) as usize;
                    json!("x".repeat(min_len))
                }
            },
            Some("integer" | "number") => schema["minimum"].clone(),
            Some("boolean") => json!(false),
            Some("array") => Value::Array(
                (0..schema["minItems"].as_u64().unwrap_or(0))
                    .map(|_| sample(&schema["items"]))
                    .collect(),
            ),
            Some("object") => {
                let mut object = serde_json::Map::new();
                for name in schema["required"].as_array().into_iter().flatten() {
                    let name = name.as_str().unwrap();
                    object.insert(name.to_string(), sample(&schema["properties"][name]));
                }
                Value::Object(object)
            }
            other => panic!("no sample for {other:?}"),
        }
    }

    /// Sets `path`, filling in what `schema` requires of an object it has to
    /// create on the way.
    fn set_at(root: &mut Value, schema: &Value, path: &[Seg], value: Value) {
        let mut at = root;
        let mut schema = schema;
        for seg in path {
            schema = match seg {
                Seg::Key(key) => &schema["properties"][key.as_str()],
                Seg::First => &schema["items"],
            };
            at = match seg {
                Seg::Key(key) => &mut at[key.as_str()],
                Seg::First => {
                    if at.is_null() {
                        *at = json!([]);
                    }
                    let items = at.as_array_mut().expect("an array");
                    if items.is_empty() {
                        items.push(sample(schema));
                    }
                    &mut items[0]
                }
            };
        }
        *at = value;
    }

    fn declared_unit(field: &Bounded) -> Option<&'static str> {
        let each = if field.in_array { "each item " } else { "" };
        ["characters", "bytes"].into_iter().find(|unit| {
            field
                .description
                .contains(&format!("{each}at most {} {unit}", field.max))
        })
    }

    #[test]
    fn every_bounded_string_description_names_its_unit() {
        let fields = bounded_strings();
        assert!(fields.len() >= 40, "only {} bounded strings", fields.len());
        for field in &fields {
            assert!(
                declared_unit(field).is_some(),
                "{}.{} (max {}) does not say whether its bound is characters or bytes: {:?}",
                field.tool,
                field.name,
                field.max,
                field.description
            );
        }
    }

    #[test]
    fn every_bounded_string_accepts_its_limit_and_refuses_one_more() {
        // Every tool must reach argument validation, so the off-by-default awake family is switched on.
        with_awake_family_on(|| {
            let (_dir, _profile, _repo) = task_fixture();
            let invalid = |result: &Result<Value, String>| matches!(result, Err(error) if error.starts_with("invalid arguments for"));
            for field in bounded_strings() {
                let unit = declared_unit(&field)
                    .unwrap_or_else(|| panic!("{}.{} names no unit", field.tool, field.name));
                let schema = tools()
                    .into_iter()
                    .find(|t| t["name"] == field.tool.as_str())
                    .unwrap()["inputSchema"]
                    .clone();
                let attempt = |text: String| {
                    let mut arguments = sample(&schema);
                    arguments["repo_path"] = json!("/no/such/repo");
                    set_at(&mut arguments, &schema, &field.path, json!(text));
                    handle_tool_call(&field.tool, &arguments)
                };
                let max = field.max as usize;
                // As many 3-byte characters as fit, topped up with ASCII to the
                // limit where the field also has a minimum length.
                let euro_fit = if unit == "bytes" {
                    let euros = (max / 3).min((max - field.min as usize) / 2);
                    "\u{20ac}".repeat(euros) + &"a".repeat(max - 3 * euros)
                } else {
                    "\u{20ac}".repeat(max)
                };
                let euro_over = format!("{euro_fit}\u{20ac}");
                for (what, text) in [
                    ("ASCII at the limit", "a".repeat(max)),
                    ("3-byte characters at the limit", euro_fit),
                ] {
                    let result = attempt(text);
                    assert!(
                        !invalid(&result),
                        "{}.{} {what} was refused: {result:?}",
                        field.tool,
                        field.name
                    );
                }
                for (what, text) in [
                    ("ASCII over the limit", "a".repeat(max + 1)),
                    ("3-byte characters over the limit", euro_over),
                ] {
                    let result = attempt(text);
                    assert!(
                        invalid(&result),
                        "{}.{} {what} was accepted: {result:?}",
                        field.tool,
                        field.name
                    );
                }
            }
        });
    }

    #[test]
    fn add_task_title_bound_is_max_task_title_everywhere() {
        use crate::tasks::file_tasks as ft;
        let tool = tools()
            .into_iter()
            .find(|t| t["name"] == "waylode_add_task")
            .unwrap();
        let title = &tool["inputSchema"]["properties"]["title"];
        assert_eq!(title["maxLength"], ft::MAX_TASK_TITLE);
        assert!(
            title["description"]
                .as_str()
                .unwrap()
                .contains(&format!("at most {} characters", ft::MAX_TASK_TITLE)),
            "{title}"
        );
        let call = |text: String| {
            validate_arguments(
                "waylode_add_task",
                &json!({ "repo_path": "/r", "title": text }),
            )
        };
        assert!(call("\u{20ac}".repeat(ft::MAX_TASK_TITLE)).is_ok());
        assert!(call("\u{20ac}".repeat(ft::MAX_TASK_TITLE + 1)).is_err());
        assert!(ft::validate_title(&"\u{20ac}".repeat(ft::MAX_TASK_TITLE)).is_ok());
        assert!(ft::validate_title(&"\u{20ac}".repeat(ft::MAX_TASK_TITLE + 1)).is_err());
    }

    // -- the published contract --

    /// A schema without its prose: what a client's code can depend on.
    fn without_descriptions(schema: &Value) -> Value {
        match schema {
            Value::Object(map) => Value::Object(
                map.iter()
                    .filter(|(key, value)| !(key.as_str() == "description" && value.is_string()))
                    .map(|(key, value)| (key.clone(), without_descriptions(value)))
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.iter().map(without_descriptions).collect()),
            other => other.clone(),
        }
    }

    /// The only bounds that changed on purpose: the schema now says what the
    /// handler enforces: a title was advertised at 1200 characters and refused
    /// past 300, a summary at 16000 and refused past 4000, a reason at 4000 and
    /// refused past 1000. `(tool, JSON pointer into its inputSchema, new maximum)`.
    fn deliberate_bound_changes() -> [(&'static str, &'static str, usize); 4] {
        [
            (
                "waylode_add_task",
                "/properties/title/maxLength",
                ft::MAX_TASK_TITLE,
            ),
            (
                "waylode_complete_task",
                "/properties/summary/maxLength",
                intake::MAX_SUMMARY_CHARS,
            ),
            (
                "waylode_delete_task",
                "/properties/reason/maxLength",
                intake::MAX_REASON_CHARS,
            ),
            (
                "waylode_merge_tasks",
                "/properties/reason/maxLength",
                intake::MAX_REASON_CHARS,
            ),
        ]
    }

    #[test]
    fn the_a2a_tool_contracts_declare_what_the_handlers_return() {
        let find = |name: &str| {
            tools()
                .into_iter()
                .find(|tool| tool["name"] == name)
                .unwrap_or_else(|| panic!("{name} is not advertised"))
        };
        let result = find("waylode_agent_result");
        assert!(
            result["outputSchema"]["properties"]["commits_ahead"].is_object(),
            "commits_ahead is returned, so it is declared"
        );
        let result_text = result["description"].as_str().expect("description");
        for phrase in [
            "self-asserted",
            "addressee",
            "delegator",
            "commits_ahead > 0",
            "evidence",
        ] {
            assert!(result_text.contains(phrase), "{phrase}: {result_text}");
        }
        let handoff = find("waylode_agent_handoff");
        let force = &handoff["inputSchema"]["properties"]["force_ignored"];
        assert_eq!(force["type"], "boolean");
        assert!(force["description"]
            .as_str()
            .is_some_and(|d| d.contains("never overrides secret-like")));
        let send = find("waylode_agent_send");
        let mailbox = send["outputSchema"]["properties"]["mailbox"]["description"]
            .as_str()
            .expect("mailbox description");
        assert!(mailbox.contains("hop_limit"), "{mailbox}");
    }

    #[test]
    fn a_kickoff_spawn_that_has_only_been_requested_is_not_started() {
        use crate::engine::handoff::spawn_report;
        for pending in [
            "spawn_requested",
            "queued_for_main_wake",
            "launch_scheduled",
        ] {
            let report = spawn_report(true, Some(pending));
            assert!(!report.started, "{pending} launched nothing yet");
            assert!(
                report
                    .warning
                    .as_deref()
                    .is_some_and(|w| w.contains(pending)),
                "{pending} must say what is pending: {:?}",
                report.warning
            );
        }
        assert!(spawn_report(true, Some("woken_immediately")).started);
        assert!(!spawn_report(false, None).started);
        assert!(!spawn_report(true, Some("owner_offline_queued")).started);
    }

    #[test]
    fn input_schemas_are_backward_compatible() {
        let snapshot: Value =
            serde_json::from_str(include_str!("tool_input_schemas.snapshot.json")).unwrap();
        let mut snapshot = snapshot.as_object().unwrap().clone();
        for (tool, pointer, value) in deliberate_bound_changes() {
            assert_ne!(
                snapshot[tool].pointer(pointer),
                Some(&json!(value)),
                "{tool} {pointer} was already {value}: drop it from the allowlist"
            );
            *snapshot[tool]
                .pointer_mut(pointer)
                .unwrap_or_else(|| panic!("{tool} has no {pointer}")) = json!(value);
        }
        let current = catalog();
        let names: Vec<&str> = current
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            snapshot
                .keys()
                .map(String::as_str)
                .collect::<std::collections::BTreeSet<_>>(),
            names
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>(),
            "the set of tools changed"
        );
        for tool in current {
            let name = tool["name"].as_str().unwrap();
            assert_eq!(
                without_descriptions(&tool["inputSchema"]),
                without_descriptions(&snapshot[name]),
                "{name}: the published inputSchema changed beyond the deliberate bounds"
            );
        }
    }

    // -- the typed arguments: one struct per tool --

    /// A value with its nulls removed, so an echoed optional field and an
    /// absent one compare equal.
    fn without_nulls(value: &Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.iter()
                    .filter(|(_, v)| !v.is_null())
                    .map(|(k, v)| (k.clone(), without_nulls(v)))
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.iter().map(without_nulls).collect()),
            other => other.clone(),
        }
    }

    /// What extraction must hand back for an argument the validator accepted.
    fn canonical(prop: &Value, probe: &Value) -> Value {
        match (prop["type"].as_str(), probe) {
            (Some("integer"), Value::Number(number)) => {
                let exact = validate::exact_int(number).expect("an accepted integer is exact");
                match u64::try_from(exact) {
                    Ok(unsigned) => json!(unsigned),
                    Err(_) => json!(i64::try_from(exact).expect("fits i64")),
                }
            }
            (Some("number"), Value::Number(number)) => {
                json!(number.as_f64().expect("a float") as f32 as f64)
            }
            _ => probe.clone(),
        }
    }

    /// For every argument of one tool and every awkward value: either the
    /// validator refuses the call, or extraction reads exactly what was sent.
    /// Never a call that passes validation and then reaches the handler as a
    /// default, a clamp, or a refusal the schema did not announce.
    fn property_table<T: ToolArgs>(name: &str) {
        let tool = tools()
            .into_iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("{name} is not advertised"));
        let schema = tool["inputSchema"].clone();
        let properties = schema["properties"].as_object().unwrap();
        assert_eq!(
            T::FIELDS
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>(),
            properties
                .keys()
                .map(String::as_str)
                .collect::<std::collections::BTreeSet<_>>(),
            "{name}: the struct and the schema name different arguments"
        );
        let base = sample(&schema);
        assert!(validate::validate(&base, &schema).is_empty(), "{name}");
        assert!(T::from_args(&base).is_ok(), "{name}");

        let mut extra = base.clone();
        extra["zz_not_an_argument"] = json!(1);
        assert!(!validate::validate(&extra, &schema).is_empty(), "{name}");
        assert!(T::from_args(&extra).is_err(), "{name}");

        for (field, prop) in properties {
            let mut probes: Vec<Option<Value>> = vec![None];
            probes.extend(
                [
                    json!(null),
                    json!(true),
                    json!(0),
                    json!(-1),
                    json!(1),
                    json!(5.0),
                    json!(5.5),
                    json!(1e300),
                    json!(9_007_199_254_740_993.0_f64),
                    json!(9_223_372_036_854_775_808_u64),
                    json!(u64::MAX),
                    json!(4_294_967_296_u64),
                    json!(""),
                    json!("5"),
                    json!([]),
                    json!([1]),
                    json!({}),
                    json!(["x"]),
                    json!([{}]),
                    json!([{ "task_id": "x" }]),
                ]
                .map(Some),
            );
            let limit = |schema: &Value| schema["maxLength"].as_u64().unwrap_or(0) as usize;
            if prop["type"] == "string" {
                probes.push(Some(json!("a".repeat(limit(prop)))));
                probes.push(Some(json!("a".repeat(limit(prop) + 1))));
            }
            if prop["items"]["type"] == "string" {
                probes.push(Some(json!(["a".repeat(limit(&prop["items"]))])));
                probes.push(Some(json!(["a".repeat(limit(&prop["items"]) + 1)])));
            }
            for probe in probes {
                let mut args = base.clone();
                match &probe {
                    None => {
                        args.as_object_mut().unwrap().remove(field);
                    }
                    Some(value) => args[field.as_str()] = value.clone(),
                }
                let violations = validate::validate(&args, &schema);
                let extracted = T::from_args(&args);
                let shown = probe.as_ref().map_or("<absent>".to_string(), |v| {
                    v.to_string().chars().take(40).collect()
                });
                if violations.is_empty() {
                    assert!(
                        extracted.is_ok(),
                        "{name}.{field} = {shown}: the validator passed what extraction refuses: {:?}",
                        extracted.err()
                    );
                }
                if let Ok(parsed) = &extracted {
                    let echoed = parsed.to_value();
                    match &probe {
                        Some(value) if !value.is_null() => assert_eq!(
                            without_nulls(&echoed[field.as_str()]),
                            without_nulls(&canonical(prop, value)),
                            "{name}.{field} = {shown}"
                        ),
                        _ => assert!(
                            echoed[field.as_str()].is_null(),
                            "{name}.{field} = {shown} read as {}",
                            echoed[field.as_str()]
                        ),
                    }
                }
            }
        }
    }

    /// A tool's name, the `inputSchema` its args struct prints, and the
    /// property check for that struct.
    type ArgsRow = (&'static str, fn() -> Value, fn(&str));

    /// One row per advertised tool.
    fn args_registry() -> Vec<ArgsRow> {
        macro_rules! rows {
            ($(($name:literal, $ty:ty)),+ $(,)?) => {
                vec![$((
                    $name,
                    <$ty as ToolArgs>::object_schema as fn() -> Value,
                    property_table::<$ty> as fn(&str),
                )),+]
            };
        }
        use devmap_parity as dm;
        rows![
            ("waylode_insights", RepoArgs),
            ("waylode_sessions", SessionsArgs),
            ("waylode_status", RepoArgs),
            ("waylode_active_changes", ActiveChangesArgs),
            ("waylode_collision_risk", CollisionRiskArgs),
            ("waylode_merge_conflicts", RepoArgs),
            ("waylode_change_context", ChangeContextArgs),
            ("waylode_ledger_events", LedgerEventsArgs),
            ("waylode_turn_checkpoints", TurnCheckpointsArgs),
            ("waylode_task_view", TaskViewArgs),
            ("waylode_add_task", AddTaskArgs),
            ("waylode_import_tasks", ImportTasksArgs),
            ("waylode_list_tasks", ListTasksArgs),
            ("waylode_get_task", GetTaskArgs),
            ("waylode_set_task_symbols", SetTaskSymbolsArgs),
            ("waylode_complete_task", CompleteTaskArgs),
            ("waylode_delete_task", DeleteTaskArgs),
            ("waylode_merge_tasks", MergeTasksArgs),
            ("waylode_worktree_create", WorktreeCreateArgs),
            ("waylode_worktree_switch", WorktreeSwitchArgs),
            ("waylode_worktree_isolate", WorktreeIsolateArgs),
            ("waylode_worktree_prune", WorktreePruneArgs),
            ("waylode_worktree_merge", WorktreeMergeArgs),
            ("waylode_worktree_claim", WorktreeClaimArgs),
            ("waylode_worktree_release", WorktreeReleaseArgs),
            ("waylode_worktree_send_message", WorktreeSendMessageArgs),
            ("waylode_browser_open", BrowserOpenArgs),
            ("waylode_terminal_spawn", TerminalSpawnArgs),
            ("waylode_terminal_exec", TerminalExecArgs),
            ("waylode_terminal_open_file", TerminalOpenFileArgs),
            ("waylode_terminal_list", TerminalListArgs),
            ("waylode_terminal_wait", TerminalWaitArgs),
            ("waylode_terminal_read", TerminalReadArgs),
            ("waylode_terminal_send", TerminalSendArgs),
            ("waylode_terminal_close", TerminalCloseArgs),
            ("waylode_terminal_adopt_pool", TerminalAdoptPoolArgs),
            ("waylode_worktree_inbox", WorktreeInboxArgs),
            ("waylode_inbox_post", InboxPostArgs),
            ("waylode_inbox_read", InboxReadArgs),
            ("waylode_inbox_withdraw", InboxWithdrawArgs),
            ("waylode_inbox_answer", InboxAnswerArgs),
            ("waylode_kickoff_agent", KickoffAgentArgs),
            ("waylode_agent_register", AgentRegisterArgs),
            ("waylode_agent_peers", AgentPeersArgs),
            ("waylode_agent_status", AgentStatusArgs),
            ("waylode_agent_deregister", AgentDeregisterArgs),
            ("waylode_agent_send", AgentSendArgs),
            ("waylode_agent_handoff", AgentHandoffArgs),
            ("waylode_agent_result", AgentResultArgs),
            ("waylode_agent_inbox", AgentInboxArgs),
            ("waylode_agent_peek", AgentPeekArgs),
            ("waylode_agent_wait", AgentWaitArgs),
            ("waylode_claim_transfer", ClaimTransferArgs),
            ("waylode_worktree_radar", RepoArgs),
            ("waylode_campaign_audit", CampaignAuditArgs),
            ("waylode_worktree_overlay_sync", WorktreeOverlaySyncArgs),
            ("waylode_host_load", HostLoadArgs),
            ("waylode_session_teardown", SessionTeardownArgs),
            ("waylode_worktree_merge_batch", WorktreeMergeBatchArgs),
            ("waylode_merge_queue_plan", MergeQueuePlanArgs),
            ("waylode_land_proposals", LandProposalsArgs),
            ("waylode_stack_info", StackInfoArgs),
            ("waylode_stack_restack", StackRestackArgs),
            ("waylode_checkpoint_restore", CheckpointRestoreArgs),
            ("waylode_worktree_commit", WorktreeCommitArgs),
            ("waylode_codeintel_search", SearchArgs),
            ("waylode_codeintel_impact", CodeintelImpactArgs),
            ("waylode_codeintel_dependencies", CodeintelDependenciesArgs),
            ("waylode_codeintel_trace", CodeintelTraceArgs),
            ("waylode_codeintel_dead_symbols", BudgetArgs),
            ("waylode_codeintel_suspects", SuspectsArgs),
            ("waylode_codeintel_blast", CodeintelBlastArgs),
            ("waylode_provenance", ProvenanceArgs),
            ("waylode_landed", LandedArgs),
            ("waylode_awake_status", AwakeStatusArgs),
            ("waylode_awake_session", AwakeSessionArgs),
            ("waylode_pr_list", PrListArgs),
            ("waylode_pr_view", PrViewArgs),
            ("waylode_pr_checks", PrChecksArgs),
            ("waylode_pr_preflight", PrPreflightArgs),
            ("waylode_pr_order", PrOrderArgs),
            ("waylode_pr_triage", PrTriageArgs),
            ("waylode_pr_create", PrCreateArgs),
            ("waylode_pr_review", PrReviewArgs),
            ("waylode_pr_merge", PrMergeArgs),
            ("waylode_pr_sync", PrSyncArgs),
            ("waylode_pr_list_refs", PrListRefsArgs),
            ("waylode_pr_cluster", PrClusterArgs),
            ("waylode_pr_plan_dry_run", PrPlanDryRunArgs),
            ("waylode_pr_execute_plan", PrExecutePlanArgs),
            ("waylode_best_of_n_list", BestOfNListArgs),
            ("waylode_best_of_n_start", BestOfNStartArgs),
            ("waylode_best_of_n_compare", BestOfNRaceArgs),
            ("waylode_best_of_n_verify", BestOfNVerifyArgs),
            ("waylode_best_of_n_promote", BestOfNPromoteArgs),
            ("waylode_best_of_n_cancel", BestOfNRaceArgs),
            ("waylode_best_of_n_record_run", BestOfNRecordRunArgs),
            ("devmap_status", RepoArgs),
            ("devmap_search", dm::SearchArgs),
            ("devmap_dependencies", dm::DependenciesArgs),
            ("devmap_impact", dm::ImpactArgs),
            ("devmap_trace", dm::TraceArgs),
            ("devmap_neighbors", dm::NeighborsArgs),
            ("devmap_dead_symbols", BudgetArgs),
            ("devmap_clones", BudgetArgs),
            ("devmap_preview", dm::PreviewArgs),
            ("devmap_explore", dm::ExploreArgs),
            ("devmap_affected_tests", dm::AffectedTestsArgs),
            ("devmap_ask_evidence", dm::AskEvidenceArgs),
            ("devmap_blast", dm::BlastArgs),
        ]
    }

    /// The advertised `inputSchema` is printed by the struct the handler reads,
    /// so a handler cannot read an argument the schema does not declare, and the
    /// schema cannot advertise one the handler never reads (a declared field
    /// nothing reads is dead code, which `clippy -D warnings` refuses). This
    /// replaces the test that scanned the handler's source text for the same
    /// thing.
    #[test]
    fn every_tool_input_schema_is_its_args_struct() {
        let advertised = tools();
        let registry = args_registry();
        let listed: Vec<&str> = advertised
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        let registered: Vec<&str> = registry.iter().map(|(name, ..)| *name).collect();
        assert_eq!(registered, listed, "one row per advertised tool, in order");
        for (name, schema, _) in registry {
            let tool = advertised.iter().find(|t| t["name"] == name).unwrap();
            assert_eq!(tool["inputSchema"], schema(), "{name}");
        }
    }

    #[test]
    fn every_tool_argument_fails_validation_or_extracts_exactly() {
        for (name, _, check) in args_registry() {
            check(name);
        }
    }

    #[test]
    fn suspects_depth_5_0_is_honoured() {
        let call = |depth: Value| {
            SuspectsArgs::from_args(&json!({
                "repo_path": "/r", "symptom": "s", "since": "HEAD~1", "depth": depth
            }))
            .expect("extracts")
            .depth
        };
        assert_eq!(call(json!(5.0)), Some(5));
        assert_eq!(call(json!(5)), Some(5));
        assert_eq!(call(Value::Null), None);
    }

    /// Hostile-input attacks on the typed-argument layer. Everything here runs
    /// the validator and the extractor over what the advertised schemas say,
    /// never over values a person picked to fit the implementation.
    mod adversarial {
        use super::*;
        use validate::Violation;

        type Extract = fn(&Value) -> Result<Value, Vec<Violation>>;

        fn extract<T: ToolArgs>(arguments: &Value) -> Result<Value, Vec<Violation>> {
            T::from_args(arguments).map(|parsed| parsed.to_value())
        }

        /// One extractor per advertised tool, independent of `args_registry`.
        fn extractors() -> Vec<(&'static str, Extract)> {
            macro_rules! rows {
                ($(($name:literal, $ty:ty)),+ $(,)?) => {
                    vec![$(($name, extract::<$ty> as Extract)),+]
                };
            }
            use devmap_parity as dm;
            rows![
                ("waylode_insights", RepoArgs),
                ("waylode_sessions", SessionsArgs),
                ("waylode_status", RepoArgs),
                ("waylode_active_changes", ActiveChangesArgs),
                ("waylode_collision_risk", CollisionRiskArgs),
                ("waylode_merge_conflicts", RepoArgs),
                ("waylode_change_context", ChangeContextArgs),
                ("waylode_ledger_events", LedgerEventsArgs),
                ("waylode_turn_checkpoints", TurnCheckpointsArgs),
                ("waylode_task_view", TaskViewArgs),
                ("waylode_add_task", AddTaskArgs),
                ("waylode_import_tasks", ImportTasksArgs),
                ("waylode_list_tasks", ListTasksArgs),
                ("waylode_get_task", GetTaskArgs),
                ("waylode_set_task_symbols", SetTaskSymbolsArgs),
                ("waylode_complete_task", CompleteTaskArgs),
                ("waylode_delete_task", DeleteTaskArgs),
                ("waylode_merge_tasks", MergeTasksArgs),
                ("waylode_worktree_create", WorktreeCreateArgs),
                ("waylode_worktree_switch", WorktreeSwitchArgs),
                ("waylode_worktree_isolate", WorktreeIsolateArgs),
                ("waylode_worktree_prune", WorktreePruneArgs),
                ("waylode_worktree_merge", WorktreeMergeArgs),
                ("waylode_worktree_claim", WorktreeClaimArgs),
                ("waylode_worktree_release", WorktreeReleaseArgs),
                ("waylode_worktree_send_message", WorktreeSendMessageArgs),
                ("waylode_browser_open", BrowserOpenArgs),
                ("waylode_terminal_spawn", TerminalSpawnArgs),
                ("waylode_terminal_exec", TerminalExecArgs),
                ("waylode_terminal_open_file", TerminalOpenFileArgs),
                ("waylode_terminal_list", TerminalListArgs),
                ("waylode_terminal_wait", TerminalWaitArgs),
                ("waylode_terminal_read", TerminalReadArgs),
                ("waylode_terminal_send", TerminalSendArgs),
                ("waylode_terminal_close", TerminalCloseArgs),
                ("waylode_terminal_adopt_pool", TerminalAdoptPoolArgs),
                ("waylode_worktree_inbox", WorktreeInboxArgs),
                ("waylode_inbox_post", InboxPostArgs),
                ("waylode_inbox_read", InboxReadArgs),
                ("waylode_inbox_withdraw", InboxWithdrawArgs),
                ("waylode_inbox_answer", InboxAnswerArgs),
                ("waylode_kickoff_agent", KickoffAgentArgs),
                ("waylode_agent_register", AgentRegisterArgs),
                ("waylode_agent_peers", AgentPeersArgs),
                ("waylode_agent_status", AgentStatusArgs),
                ("waylode_agent_deregister", AgentDeregisterArgs),
                ("waylode_agent_send", AgentSendArgs),
                ("waylode_agent_handoff", AgentHandoffArgs),
                ("waylode_agent_result", AgentResultArgs),
                ("waylode_agent_inbox", AgentInboxArgs),
                ("waylode_agent_peek", AgentPeekArgs),
                ("waylode_agent_wait", AgentWaitArgs),
                ("waylode_claim_transfer", ClaimTransferArgs),
                ("waylode_worktree_radar", RepoArgs),
                ("waylode_campaign_audit", CampaignAuditArgs),
                ("waylode_worktree_overlay_sync", WorktreeOverlaySyncArgs),
                ("waylode_host_load", HostLoadArgs),
                ("waylode_session_teardown", SessionTeardownArgs),
                ("waylode_worktree_merge_batch", WorktreeMergeBatchArgs),
                ("waylode_merge_queue_plan", MergeQueuePlanArgs),
                ("waylode_land_proposals", LandProposalsArgs),
                ("waylode_stack_info", StackInfoArgs),
                ("waylode_stack_restack", StackRestackArgs),
                ("waylode_checkpoint_restore", CheckpointRestoreArgs),
                ("waylode_worktree_commit", WorktreeCommitArgs),
                ("waylode_codeintel_search", SearchArgs),
                ("waylode_codeintel_impact", CodeintelImpactArgs),
                ("waylode_codeintel_dependencies", CodeintelDependenciesArgs),
                ("waylode_codeintel_trace", CodeintelTraceArgs),
                ("waylode_codeintel_dead_symbols", BudgetArgs),
                ("waylode_codeintel_suspects", SuspectsArgs),
                ("waylode_codeintel_blast", CodeintelBlastArgs),
                ("waylode_provenance", ProvenanceArgs),
                ("waylode_landed", LandedArgs),
                ("waylode_awake_status", AwakeStatusArgs),
                ("waylode_awake_session", AwakeSessionArgs),
                ("waylode_pr_list", PrListArgs),
                ("waylode_pr_view", PrViewArgs),
                ("waylode_pr_checks", PrChecksArgs),
                ("waylode_pr_preflight", PrPreflightArgs),
                ("waylode_pr_order", PrOrderArgs),
                ("waylode_pr_triage", PrTriageArgs),
                ("waylode_pr_create", PrCreateArgs),
                ("waylode_pr_review", PrReviewArgs),
                ("waylode_pr_merge", PrMergeArgs),
                ("waylode_pr_sync", PrSyncArgs),
                ("waylode_pr_list_refs", PrListRefsArgs),
                ("waylode_pr_cluster", PrClusterArgs),
                ("waylode_pr_plan_dry_run", PrPlanDryRunArgs),
                ("waylode_pr_execute_plan", PrExecutePlanArgs),
                ("devmap_status", RepoArgs),
                ("devmap_search", dm::SearchArgs),
                ("devmap_dependencies", dm::DependenciesArgs),
                ("devmap_impact", dm::ImpactArgs),
                ("devmap_trace", dm::TraceArgs),
                ("devmap_neighbors", dm::NeighborsArgs),
                ("devmap_dead_symbols", BudgetArgs),
                ("devmap_clones", BudgetArgs),
                ("devmap_preview", dm::PreviewArgs),
                ("devmap_explore", dm::ExploreArgs),
                ("devmap_affected_tests", dm::AffectedTestsArgs),
                ("devmap_ask_evidence", dm::AskEvidenceArgs),
                ("devmap_blast", dm::BlastArgs),
            ]
        }

        fn schema_of(name: &str) -> Value {
            tools()
                .into_iter()
                .find(|t| t["name"] == name)
                .unwrap_or_else(|| panic!("{name} is not advertised"))["inputSchema"]
                .clone()
        }

        /// The call survives the validator and extraction, as the server does it.
        fn accepted(name: &str, extract: Extract, arguments: &Value) -> bool {
            validate_arguments(name, arguments).is_ok() && extract(arguments).is_ok()
        }

        fn short(value: &Value) -> String {
            value.to_string().chars().take(80).collect()
        }

        /// A number from an integer that may be outside `i64`/`u64`.
        fn int_json(value: i128) -> Value {
            if let Ok(signed) = i64::try_from(value) {
                json!(signed)
            } else if let Ok(unsigned) = u64::try_from(value) {
                json!(unsigned)
            } else {
                json!(value as f64)
            }
        }

        struct Rng(u64);

        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0
            }

            fn below(&mut self, n: usize) -> usize {
                (self.next() % (n.max(1) as u64)) as usize
            }
        }

        const WEIRD: [&str; 12] = [
            "\0",
            "\u{feff}",
            "\u{202e}",
            "e\u{301}",
            "😀",
            "€",
            "\u{10ffff}",
            "\u{7f}",
            "a",
            " ",
            "\n",
            "\u{200d}",
        ];

        /// A random JSON value, leaning on the boundaries `schema` declares.
        fn gen(rng: &mut Rng, schema: &Value, depth: u8) -> Value {
            let max_len = schema["maxLength"].as_u64().unwrap_or(16).min(70_000) as usize;
            let min = schema["minimum"].as_i64().unwrap_or(0) as i128;
            let max = schema["maximum"].as_u64().unwrap_or(100) as i128;
            match rng.below(15) {
                0 => Value::Null,
                1 => json!(rng.below(2) == 0),
                2 => {
                    let candidates = [min - 1, min, min + 1, max - 1, max, max + 1, 0, -1, 1];
                    int_json(candidates[rng.below(candidates.len())])
                }
                3 => {
                    let floats = [
                        5.0,
                        5.5,
                        -0.0,
                        0.0,
                        1e300,
                        -1e300,
                        1e-320,
                        -1e-320,
                        9_007_199_254_740_991.0,
                        9_007_199_254_740_992.0,
                        9_223_372_036_854_775_808.0,
                        18_446_744_073_709_551_616.0,
                        4_294_967_296.0,
                        0.5,
                        1.0,
                        f64::MAX,
                        f64::MIN_POSITIVE,
                    ];
                    json!(floats[rng.below(floats.len())])
                }
                4 => {
                    let anchors = [min, max];
                    let anchor = anchors[rng.below(2)] + rng.below(3) as i128 - 1;
                    json!(anchor as f64)
                }
                5 => json!("a".repeat(rng.below(max_len + 2))),
                6 => json!("a".repeat(max_len)),
                7 => json!("a".repeat(max_len + 1)),
                8 => json!("€".repeat(max_len / 3 + rng.below(2))),
                9 => {
                    let mut text = String::new();
                    for _ in 0..rng.below(24) {
                        text.push_str(WEIRD[rng.below(WEIRD.len())]);
                    }
                    json!(text)
                }
                10 if depth < 2 => {
                    let items = &schema["items"];
                    Value::Array(
                        (0..rng.below(5))
                            .map(|_| gen(rng, items, depth + 1))
                            .collect(),
                    )
                }
                11 => {
                    let wanted = schema["maxItems"].as_u64().unwrap_or(3).min(3_000) as usize;
                    let count = (wanted + rng.below(2)).min(3_000);
                    let element = match schema["items"]["type"].as_str() {
                        Some("string") => json!("a"),
                        Some("object") => json!({ "task_id": "a" }),
                        _ => json!(1),
                    };
                    Value::Array(vec![element; count])
                }
                12 if depth < 2 => {
                    let keys = [
                        "__proto__",
                        "task_id",
                        "a",
                        "Repo_Path",
                        "expected_revision",
                    ];
                    let mut object = serde_json::Map::new();
                    for _ in 0..rng.below(4) {
                        object.insert(
                            keys[rng.below(keys.len())].to_string(),
                            gen(rng, &Value::Null, depth + 1),
                        );
                    }
                    Value::Object(object)
                }
                13 => match schema["enum"].as_array() {
                    Some(values) if !values.is_empty() => {
                        let mut pick = values[rng.below(values.len())].clone();
                        if rng.below(3) == 0 {
                            pick = json!(format!("{}x", pick.as_str().unwrap_or("")));
                        }
                        pick
                    }
                    _ => json!("x"),
                },
                _ => json!(rng.below(1000) as u64),
            }
        }

        /// The invariants the validator and the extractor owe each other.
        fn judge(name: &str, extract: Extract, schema: &Value, arguments: &Value) -> (bool, bool) {
            let violations = validate::validate(arguments, schema);
            let extracted = extract(arguments);
            let shown = short(arguments);

            // Extraction owns the byte bounds, so a call the validator passed may
            // still be refused for those, and only for those.
            let only_bytes = extracted.as_ref().err().is_some_and(|refused| {
                refused.iter().all(|v| v.message.contains("bytes of UTF-8"))
            });
            if violations.is_empty() && !only_bytes {
                assert!(
                    extracted.is_ok(),
                    "{name}: the validator passed what extraction refuses: {shown} -> {:?}",
                    extracted.as_ref().err()
                );
            }
            if let Err(refused) = &extracted {
                assert!(!refused.is_empty(), "{name}: an empty refusal for {shown}");
            }
            if extracted.is_ok() {
                for violation in &violations {
                    assert!(
                        violation.message.starts_with("must "),
                        "{name}: extraction read what the validator refused for a reason that is not a bound ({}): {shown}",
                        violation.render()
                    );
                }
            }
            let known = schema["properties"].as_object().unwrap();
            let named = violations
                .iter()
                .chain(extracted.as_ref().err().into_iter().flatten());
            for violation in named {
                let head = violation
                    .path
                    .split(['[', '.'])
                    .next()
                    .unwrap_or_default()
                    .to_string();
                assert!(
                    known.contains_key(&head) || arguments.get(&head).is_some(),
                    "{name}: a refusal that names no argument: {:?} for {shown}",
                    violation.path
                );
            }
            if let Some(first) = violations.first() {
                let message = validate::refusal(name, &violations);
                assert!(message.starts_with(&format!("invalid arguments for {name}: ")));
                assert!(message.contains(&first.path), "{name}: {message}");
            }
            (violations.is_empty(), extracted.is_ok())
        }

        #[test]
        fn a_seeded_fuzz_keeps_validation_and_extraction_in_agreement() {
            let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
            let (mut accepted_calls, mut refused_calls) = (0usize, 0usize);
            for (name, extract) in extractors() {
                let schema = schema_of(name);
                let fields: Vec<String> = schema["properties"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .cloned()
                    .collect();
                let base = sample(&schema);
                for _ in 0..300 {
                    let mut arguments = base.clone();
                    for _ in 0..=rng.below(3) {
                        let field = &fields[rng.below(fields.len())];
                        match rng.below(10) {
                            0 => {
                                arguments.as_object_mut().unwrap().remove(field);
                            }
                            1 => {
                                arguments[format!("junk{}", rng.below(5))] = json!(1);
                            }
                            _ => {
                                arguments[field.as_str()] =
                                    gen(&mut rng, &schema["properties"][field], 0);
                            }
                        }
                    }
                    let (valid, extracted) = judge(name, extract, &schema, &arguments);
                    if valid && extracted {
                        accepted_calls += 1;
                    } else {
                        refused_calls += 1;
                    }
                }
                // Whole-object noise: keys drawn from the fields and from junk.
                for _ in 0..100 {
                    let mut arguments = serde_json::Map::new();
                    for _ in 0..rng.below(6) {
                        let key = if rng.below(4) == 0 {
                            "__proto__".to_string()
                        } else {
                            fields[rng.below(fields.len())].clone()
                        };
                        let sub = schema["properties"]
                            .get(&key)
                            .cloned()
                            .unwrap_or(Value::Null);
                        arguments.insert(key, gen(&mut rng, &sub, 0));
                    }
                    judge(name, extract, &schema, &Value::Object(arguments));
                }
            }
            assert!(
                accepted_calls > 200 && refused_calls > 200,
                "the fuzz explored one side only: {accepted_calls} accepted, {refused_calls} refused"
            );
        }

        #[test]
        fn every_integer_argument_at_and_around_its_bounds_as_integer_and_whole_float() {
            let max_exact: i128 = 999_999_999_999_999;
            let mut checked = 0;
            for (name, extract) in extractors() {
                let schema = schema_of(name);
                let base = sample(&schema);
                for (field, prop) in schema["properties"].as_object().unwrap() {
                    if prop["type"] != "integer" {
                        continue;
                    }
                    let min = prop["minimum"].as_i64().expect("minimum") as i128;
                    let max = prop["maximum"].as_u64().expect("maximum") as i128;
                    for value in [min - 1, min, max, max + 1] {
                        let inside = (min..=max).contains(&value);
                        let forms = [
                            (int_json(value), true),
                            (
                                json!(value as f64),
                                (-max_exact..=max_exact).contains(&value),
                            ),
                        ];
                        for (sent, representable) in forms {
                            let mut arguments = base.clone();
                            arguments[field.as_str()] = sent.clone();
                            let shown = format!("{name}.{field} = {sent}");
                            let validated = validate_arguments(name, &arguments);
                            if inside && representable {
                                validated.unwrap_or_else(|e| panic!("{shown} refused: {e}"));
                                let read = extract(&arguments)
                                    .unwrap_or_else(|e| panic!("{shown} not extracted: {e:?}"));
                                assert_eq!(read[field.as_str()], int_json(value), "{shown}");
                            } else {
                                let error = validated.expect_err(&format!("{shown} was accepted"));
                                assert!(error.contains(field.as_str()), "{shown}: {error}");
                            }
                            checked += 1;
                        }
                    }
                }
            }
            assert!(checked > 100, "only {checked} integer probes ran");
        }

        #[test]
        fn merge_sources_revisions_are_held_to_the_same_bounds() {
            let schema = schema_of("waylode_merge_tasks");
            let item = &schema["properties"]["sources"]["items"]["properties"]["expected_revision"];
            let max = item["maximum"].as_u64().expect("maximum") as i128;
            let min = item["minimum"].as_i64().expect("minimum") as i128;
            let base = |revision: Value| {
                json!({
                    "repo_path": "/no/such/repo",
                    "into_task_id": "a",
                    "reason": "r",
                    "sources": [{ "task_id": "b", "expected_revision": revision }]
                })
            };
            for (value, ok) in [(min - 1, false), (min, true), (max, true), (max + 1, false)] {
                for sent in [int_json(value), json!(value as f64)] {
                    let arguments = base(sent.clone());
                    let validated = validate_arguments("waylode_merge_tasks", &arguments);
                    let float_beyond_exact = sent.is_f64() && value.abs() > 999_999_999_999_999;
                    if ok && !float_beyond_exact {
                        validated.unwrap_or_else(|e| panic!("{sent}: {e}"));
                        let read = extract::<MergeTasksArgs>(&arguments).expect("extracts");
                        assert_eq!(
                            read["sources"][0]["expected_revision"],
                            int_json(value),
                            "{sent}"
                        );
                    } else {
                        let error = validated.expect_err(&format!("{sent} accepted"));
                        assert!(error.contains("sources[0].expected_revision"), "{error}");
                    }
                }
            }
        }

        /// How a string field counts its bound, from what its schema says.
        fn unit_of(prop: &Value) -> Option<&'static str> {
            let description = prop["description"].as_str().unwrap_or_default();
            if description.contains("bytes, UTF-8)") {
                Some("bytes")
            } else if description.contains("characters)") {
                Some("characters")
            } else {
                None
            }
        }

        /// Every string argument and every string-array item of every tool.
        fn string_fields() -> Vec<(&'static str, Extract, String, Value, bool)> {
            let mut out = Vec::new();
            for (name, extract) in extractors() {
                let schema = schema_of(name);
                for (field, prop) in schema["properties"].as_object().unwrap() {
                    match prop["type"].as_str() {
                        Some("string") if prop["enum"].is_null() => {
                            out.push((name, extract, field.clone(), prop.clone(), false));
                        }
                        Some("array") if prop["items"]["type"] == "string" => {
                            let mut shaped = prop.clone();
                            shaped["maxLength"] = prop["items"]["maxLength"].clone();
                            out.push((name, extract, field.clone(), shaped, true));
                        }
                        _ => {}
                    }
                }
            }
            out
        }

        fn with_string(base: &Value, field: &str, in_array: bool, text: &str) -> Value {
            let mut arguments = base.clone();
            arguments[field] = if in_array { json!([text]) } else { json!(text) };
            arguments
        }

        #[test]
        fn every_string_bound_counts_what_it_says_for_ascii_three_byte_four_byte_and_combining() {
            let mut checked = 0;
            for (name, extract, field, prop, in_array) in string_fields() {
                let max = prop["maxLength"].as_u64().expect("maxLength") as usize;
                if max > 100_000 {
                    continue;
                }
                let unit = unit_of(&prop)
                    .unwrap_or_else(|| panic!("{name}.{field} names no unit: {prop}"));
                let base = sample(&schema_of(name));
                let bytes = unit == "bytes";
                // (text unit, its length in the bound's unit)
                let pieces: [(&str, usize); 4] = [
                    ("a", 1),
                    ("€", if bytes { 3 } else { 1 }),
                    ("😀", if bytes { 4 } else { 1 }),
                    ("e\u{301}", if bytes { 3 } else { 2 }),
                ];
                for (piece, width) in pieces {
                    let fits = max / width;
                    let at_limit = piece.repeat(fits);
                    let over = piece.repeat(fits + 1);
                    let minimum = prop["minLength"].as_u64().unwrap_or(0) as usize;
                    if fits >= minimum.max(1) {
                        let good = with_string(&base, &field, in_array, &at_limit);
                        validate_arguments(name, &good).unwrap_or_else(|e| {
                            panic!(
                                "{name}.{field}: {fits} x {piece:?} ({unit}) refused: {}",
                                &e[..e.len().min(200)]
                            )
                        });
                        let read = extract(&good)
                            .unwrap_or_else(|e| panic!("{name}.{field} {piece:?}: {e:?}"));
                        assert_eq!(
                            read[field.as_str()],
                            if in_array {
                                json!([at_limit])
                            } else {
                                json!(at_limit)
                            },
                            "{name}.{field} did not echo {piece:?} exactly"
                        );
                    }
                    let bad = with_string(&base, &field, in_array, &over);
                    assert!(
                        !accepted(name, extract, &bad),
                        "{name}.{field}: {} x {piece:?} is over {max} {unit} and was accepted",
                        fits + 1
                    );
                    checked += 1;
                }
            }
            assert!(checked > 150, "only {checked} string probes ran");
        }

        #[test]
        fn awkward_unicode_survives_extraction_byte_for_byte() {
            let text = "\u{0}\u{feff}\u{202e}e\u{301}\u{200d}😀\u{7f}\u{10ffff}\n";
            let mut checked = 0;
            for (name, extract, field, prop, in_array) in string_fields() {
                let max = prop["maxLength"].as_u64().unwrap() as usize;
                if max < text.len()
                    || prop["minLength"].as_u64().unwrap_or(0) > text.chars().count() as u64
                {
                    continue;
                }
                let arguments = with_string(&sample(&schema_of(name)), &field, in_array, text);
                if validate_arguments(name, &arguments).is_err() {
                    continue;
                }
                let read = extract(&arguments).expect("validated, so extracted");
                let echoed = if in_array {
                    read[field.as_str()][0].clone()
                } else {
                    read[field.as_str()].clone()
                };
                assert_eq!(echoed, json!(text), "{name}.{field}");
                checked += 1;
            }
            assert!(checked > 30, "only {checked} fields took the probe");
        }

        #[test]
        fn a_value_of_the_wrong_shape_is_refused_naming_its_argument() {
            let shapes = [
                json!({}),
                json!({ "a": { "b": [] } }),
                json!([]),
                json!([[]]),
                json!([{}]),
                json!(12),
                json!(true),
                json!("text"),
                json!(-0.0),
            ];
            let mut checked = 0;
            for (name, _) in extractors() {
                let schema = schema_of(name);
                let base = sample(&schema);
                for (field, prop) in schema["properties"].as_object().unwrap() {
                    let expects = prop["type"].as_str().unwrap();
                    for shape in &shapes {
                        let fits = match shape {
                            Value::Object(_) => expects == "object",
                            Value::Array(items) => {
                                expects == "array"
                                    && (items.is_empty()
                                        || prop["items"]["type"] == "array"
                                        || (prop["items"]["type"] == "object"
                                            && items.iter().all(Value::is_object)))
                            }
                            Value::Number(_) => matches!(expects, "number" | "integer"),
                            Value::Bool(_) => expects == "boolean",
                            Value::String(_) => expects == "string" && prop["enum"].is_null(),
                            Value::Null => true,
                        };
                        if fits {
                            continue;
                        }
                        let mut arguments = base.clone();
                        arguments[field.as_str()] = shape.clone();
                        let error = validate_arguments(name, &arguments)
                            .expect_err(&format!("{name}.{field} accepted {shape}"));
                        assert!(
                            error.starts_with(&format!("invalid arguments for {name}: "))
                                && error.contains(field.as_str()),
                            "{name}.{field} = {shape}: {error}"
                        );
                        checked += 1;
                    }
                }
            }
            assert!(checked > 500, "only {checked} wrong shapes ran");
        }

        #[test]
        fn a_huge_array_and_a_megabyte_string_are_refused_quickly_and_name_the_argument() {
            let started = std::time::Instant::now();
            let megabyte = "x".repeat(2 << 20);
            for (name, _) in extractors() {
                let schema = schema_of(name);
                let base = sample(&schema);
                for (field, prop) in schema["properties"].as_object().unwrap() {
                    let hostile = match prop["type"].as_str() {
                        Some("string") => json!(megabyte),
                        Some("array") => Value::Array(vec![json!(1); 10_000]),
                        _ => continue,
                    };
                    let mut arguments = base.clone();
                    arguments[field.as_str()] = hostile;
                    let error = validate_arguments(name, &arguments)
                        .expect_err(&format!("{name}.{field} accepted a hostile value"));
                    assert!(error.contains(field.as_str()), "{name}.{field}");
                }
            }
            assert!(
                started.elapsed()
                    < crate::test_support::env::coverage_relaxed(std::time::Duration::from_secs(
                        60
                    )),
                "hostile values took {:?}",
                started.elapsed()
            );
        }

        #[test]
        fn a_key_that_only_differs_in_case_or_is_a_prototype_name_is_unknown() {
            for (name, extract) in extractors() {
                let schema = schema_of(name);
                let base = sample(&schema);
                let mut hostile: Vec<String> = vec![
                    "__proto__".into(),
                    "constructor".into(),
                    "prototype".into(),
                    "$ref".into(),
                    String::new(),
                ];
                for field in schema["properties"].as_object().unwrap().keys() {
                    hostile.push(field.to_uppercase());
                    hostile.push(format!("{field} "));
                    hostile.push(format!(" {field}"));
                    hostile.push(format!("{field}\u{0}"));
                    hostile.push(field.replace('_', "-"));
                }
                for key in hostile {
                    let mut arguments = base.clone();
                    arguments[key.as_str()] = json!(1);
                    if schema["properties"].get(&key).is_some() {
                        continue;
                    }
                    let error = validate_arguments(name, &arguments)
                        .expect_err(&format!("{name} accepted the key {key:?}"));
                    assert!(
                        error.contains("unknown argument"),
                        "{name} {key:?}: {error}"
                    );
                    assert!(extract(&arguments).is_err(), "{name} {key:?}");
                }
            }
        }

        #[test]
        fn a_duplicate_key_is_decided_by_the_json_parser_and_the_winner_is_what_is_validated() {
            let last_wins: Value =
                serde_json::from_str(r#"{"repo_path":5,"repo_path":"/no/such/repo"}"#).unwrap();
            assert_eq!(last_wins["repo_path"], "/no/such/repo");
            validate_arguments("waylode_status", &last_wins).expect("the last key is valid");
            assert!(extract::<RepoArgs>(&last_wins).is_ok());

            let bad_last: Value =
                serde_json::from_str(r#"{"repo_path":"/no/such/repo","repo_path":5}"#).unwrap();
            let error =
                validate_arguments("waylode_status", &bad_last).expect_err("5 is not a path");
            assert!(error.contains("repo_path"), "{error}");
            assert!(extract::<RepoArgs>(&bad_last).is_err());
        }

        #[test]
        fn json_cannot_carry_what_the_extractor_would_have_to_trust() {
            for text in [
                "NaN",
                "Infinity",
                "-Infinity",
                "1e400",
                "-1e400",
                "+1",
                "01",
                ".5",
                "5.",
                "0x10",
            ] {
                assert!(
                    serde_json::from_str::<Value>(text).is_err(),
                    "{text} parsed as JSON"
                );
            }
            assert!(serde_json::Number::from_f64(f64::NAN).is_none());
            assert!(serde_json::Number::from_f64(f64::INFINITY).is_none());
            // "-0" is a float, whole, and equal to zero.
            let negative_zero: Value = serde_json::from_str("-0").unwrap();
            assert!(validate::exact_int(negative_zero.as_number().unwrap()) == Some(0));
            let subnormal: Value = serde_json::from_str("1e-320").unwrap();
            assert!(validate::exact_int(subnormal.as_number().unwrap()).is_none());
        }

        #[test]
        fn zero_subnormal_and_borderline_confidences_are_read_within_their_range() {
            let schema = schema_of("devmap_impact");
            let base = {
                let mut base = sample(&schema);
                base["repo_path"] = json!("/no/such/repo");
                base
            };
            let min = schema["properties"]["min_confidence"]["minimum"]
                .as_f64()
                .unwrap();
            let max = schema["properties"]["min_confidence"]["maximum"]
                .as_f64()
                .unwrap();
            for text in [
                "0",
                "-0",
                "-0.0",
                "0.0",
                "1e-320",
                "5e-324",
                "1",
                "1.0",
                "0.9999999999999999",
                "0.99999999999999999999",
                "1.0000000000000002",
                "-1e-320",
                "1.0000000000000001",
            ] {
                let sent: Value = serde_json::from_str(text).unwrap();
                let mut arguments = base.clone();
                arguments["min_confidence"] = sent.clone();
                let verdict = validate_arguments("devmap_impact", &arguments);
                let parsed = extract::<devmap_parity::ImpactArgs>(&arguments);
                let value = sent.as_f64().unwrap();
                if (min..=max).contains(&value) {
                    verdict.unwrap_or_else(|e| panic!("{text}: {e}"));
                    let read = parsed.unwrap_or_else(|e| panic!("{text}: {e:?}"));
                    let narrowed = read["min_confidence"].as_f64().expect("a number");
                    assert!(
                        (min..=max).contains(&narrowed),
                        "{text} was read as {narrowed}, outside [{min}, {max}]"
                    );
                } else {
                    assert!(verdict.is_err(), "{text} was accepted");
                }
            }
        }

        #[test]
        fn the_parse_path_has_no_shared_mutable_state_and_is_deterministic_across_threads() {
            let source = include_str!("validate.rs");
            let typed = &source[source.find("// Typed arguments").expect("typed section")
                ..source.find("#[cfg(test)]\nmod tests").expect("tests")];
            for needle in [
                "static mut",
                "thread_local",
                "OnceLock",
                "Mutex",
                "RwLock",
                "lazy_static",
                "AtomicU",
            ] {
                assert!(
                    !typed.contains(needle),
                    "the typed layer holds global state: {needle}"
                );
            }
            let schema = schema_of("waylode_ledger_events");
            let cases: Vec<Value> = (0..40)
                .map(|n| {
                    let mut arguments = sample(&schema);
                    arguments["cursor"] = match n % 4 {
                        0 => json!(n),
                        1 => json!(n as f64),
                        2 => json!(-1),
                        _ => json!(1e300),
                    };
                    arguments
                })
                .collect();
            let verdicts = |cases: &[Value]| -> Vec<(bool, Option<Value>)> {
                cases
                    .iter()
                    .map(|arguments| {
                        (
                            validate_arguments("waylode_ledger_events", arguments).is_ok(),
                            extract::<LedgerEventsArgs>(arguments).ok(),
                        )
                    })
                    .collect()
            };
            let expected = verdicts(&cases);
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    let cases = cases.clone();
                    std::thread::spawn(move || {
                        (0..200).all(|_| {
                            cases
                                .iter()
                                .map(|arguments| {
                                    (
                                        validate_arguments("waylode_ledger_events", arguments)
                                            .is_ok(),
                                        extract::<LedgerEventsArgs>(arguments).ok(),
                                    )
                                })
                                .collect::<Vec<_>>()
                                == verdicts(&cases)
                        })
                    })
                })
                .collect();
            for handle in handles {
                assert!(handle.join().expect("no panic"));
            }
            assert_eq!(expected, verdicts(&cases));
        }

        #[test]
        fn nothing_outside_handle_tool_call_dispatches_a_tool() {
            let production = |source: &'static str| {
                &source[..source
                    .find("#[cfg(test)]\nmod tests")
                    .unwrap_or(source.len())]
            };
            let mod_rs = production(include_str!("mod.rs"));
            assert_eq!(
                mod_rs.matches("handle_tool_call(").count(),
                2,
                "handle_tool_call is defined once and called once, from `run`"
            );
            assert_eq!(mod_rs.matches("devmap_parity::handle(").count(), 1);
            for (file, source) in [
                ("resources.rs", include_str!("resources.rs")),
                ("prompts.rs", include_str!("prompts.rs")),
                ("complete.rs", include_str!("complete.rs")),
                ("page.rs", include_str!("page.rs")),
                (
                    "devmap_parity.rs",
                    production(include_str!("devmap_parity.rs")),
                ),
                ("bin/waylode-mcp.rs", include_str!("../bin/waylode-mcp.rs")),
            ] {
                for needle in [
                    "handle_tool_call(",
                    "devmap_parity::handle(",
                    "::from_args(",
                ] {
                    assert!(
                        !source.contains(needle),
                        "{file} dispatches around the validator: {needle}"
                    );
                }
            }
        }
    }

    #[test]
    fn worktree_agent_bus_radar_and_overlay_sync_coordinate_parallel_lanes_over_mcp() {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let anchor_dir = sandbox.path().join("coord-repo");
        std::fs::create_dir_all(anchor_dir.join("src")).expect("mkdir src");
        std::fs::write(
            anchor_dir.join("src/auth.rs"),
            "pub fn verify() -> bool { true }\n",
        )
        .expect("write auth.rs");
        let anchor = anchor_dir.to_string_lossy().into_owned();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .output_locked()
                .expect("git");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init", "-q", "-b", "main", &anchor]);
        git(&["-C", &anchor, "add", "src/auth.rs"]);
        git(&[
            "-C",
            &anchor,
            "-c",
            "user.name=Coord Test",
            "-c",
            "user.email=coord@example.com",
            "commit",
            "-q",
            "-m",
            "init",
        ]);
        crate::test_support::trust_repo(&anchor_dir);

        // Create a zero-copy sparse sibling worktree via MCP.
        let (err, wt_created) = tool_json(
            "waylode_worktree_create",
            json!({
                "repo_path": anchor,
                "branch": "feat/auth-lane",
                "sparse_paths": ["src"],
                "zero_copy": true,
                "share_cache": false
            }),
        );
        assert!(!err, "create failed: {wt_created}");
        let wt_path = wt_created["worktree_path"].as_str().unwrap().to_string();

        // Claim lane A on the sibling worktree, then claim overlapping path on lane B.
        let (err, claim_a) = tool_json(
            "waylode_worktree_claim",
            json!({
                "repo_path": anchor,
                "agent_id": "lane-a",
                "branch": "feat/auth-lane",
                "worktree_path": wt_path,
                "sparse_cone": ["src"],
                "claimed_files": ["src/auth.rs"],
                "claimed_symbols": ["verify"]
            }),
        );
        assert!(!err, "claim_a failed: {claim_a}");
        assert_eq!(claim_a["claim_conflicts"].as_array().unwrap().len(), 0);

        let (err, claim_b) = tool_json(
            "waylode_worktree_claim",
            json!({
                "repo_path": anchor,
                "agent_id": "lane-b",
                "branch": "main",
                "claimed_files": ["src"],
                "claimed_symbols": ["verify"]
            }),
        );
        assert!(!err, "claim_b failed: {claim_b}");
        let conflicts = claim_b["claim_conflicts"].as_array().unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0]["overlapping_files"], json!(["src/auth.rs"]));
        assert_eq!(conflicts[0]["overlapping_symbols"], json!(["verify"]));

        // Reject claiming or syncing an unrelated directory outside the worktree family.
        let outsider = tempfile::tempdir().expect("outsider");
        let (err, bad_sync) = tool_json(
            "waylode_worktree_overlay_sync",
            json!({
                "repo_path": anchor,
                "worktree_path": outsider.path().to_str().unwrap()
            }),
        );
        assert!(err, "expected family boundary rejection, got: {bad_sync}");

        // Send broadcast + direct messages and verify inbox filtering and limit/has_more pagination.
        let (err, m1) = tool_json(
            "waylode_worktree_send_message",
            json!({
                "repo_path": anchor,
                "from_agent": "lane-a",
                "kind": "broadcast",
                "body": "Starting auth refactor",
                "branch": "feat/auth-lane"
            }),
        );
        assert!(!err && m1["message"]["seq"] == 1, "{m1}");
        let (err, m2) = tool_json(
            "waylode_worktree_send_message",
            json!({
                "repo_path": anchor,
                "from_agent": "lane-b",
                "to_agent": "lane-c",
                "body": "Private note for lane-c"
            }),
        );
        assert!(!err && m2["message"]["seq"] == 2, "{m2}");
        let (err, m3) = tool_json(
            "waylode_worktree_send_message",
            json!({
                "repo_path": anchor,
                "from_agent": "lane-b",
                "to_agent": "lane-a",
                "kind": "handoff",
                "body": "Yielding src/auth.rs to lane-a"
            }),
        );
        assert!(!err && m3["message"]["seq"] == 3, "{m3}");

        // Lane A sees broadcast (seq 1) and direct message to lane-a (seq 3), NOT private message to lane-c (seq 2).
        let (err, inbox_page1) = tool_json(
            "waylode_worktree_inbox",
            json!({
                "repo_path": anchor,
                "agent_id": "lane-a",
                "since_seq": 0,
                "limit": 1
            }),
        );
        assert!(!err, "{inbox_page1}");
        assert_eq!(inbox_page1["has_more"], true);
        assert_eq!(inbox_page1["messages"].as_array().unwrap().len(), 1);
        assert_eq!(inbox_page1["messages"][0]["seq"], 1);

        let (err, inbox_page2) = tool_json(
            "waylode_worktree_inbox",
            json!({
                "repo_path": anchor,
                "agent_id": "lane-a",
                "since_seq": 1,
                "limit": 10
            }),
        );
        assert!(!err, "{inbox_page2}");
        assert_eq!(inbox_page2["has_more"], false);
        assert_eq!(inbox_page2["messages"].as_array().unwrap().len(), 1);
        assert_eq!(inbox_page2["messages"][0]["seq"], 3);

        // Dirty file in sibling worktree -> sync overlay -> radar sees registered lanes & claim conflicts.
        std::fs::write(
            std::path::Path::new(&wt_path).join("src/auth.rs"),
            "pub fn verify() -> bool { false }\n",
        )
        .expect("modify auth.rs");
        let (err, synced) = tool_json(
            "waylode_worktree_overlay_sync",
            json!({
                "repo_path": anchor,
                "worktree_path": wt_path
            }),
        );
        assert!(!err, "overlay sync failed: {synced}");
        assert_eq!(synced["modified_files"], 1);

        let (err, radar) = tool_json("waylode_worktree_radar", json!({ "repo_path": anchor }));
        assert!(!err, "radar failed: {radar}");
        assert_eq!(radar["lanes_registered"], 2);
        assert_eq!(radar["claim_conflicts"].as_array().unwrap().len(), 1);
        assert!(radar["worktrees_scanned"].as_u64().unwrap() >= 2);

        // Release lane-b -> conflict clears.
        let (err, rel) = tool_json(
            "waylode_worktree_release",
            json!({ "repo_path": anchor, "agent_id": "lane-b" }),
        );
        assert!(!err && rel["released"] == true, "{rel}");
        let (err, radar_after) =
            tool_json("waylode_worktree_radar", json!({ "repo_path": anchor }));
        assert!(!err, "{radar_after}");
        // Depends on zc/fix-engine 9b404787: a failed per-worktree scan is
        // carried to the client with its reason, never only counted.
        assert!(radar_after["scan_errors"].is_array(), "{radar_after}");
        assert_eq!(radar_after["lanes_registered"], 1);
        assert_eq!(radar_after["claim_conflicts"].as_array().unwrap().len(), 0);
    }

    /// A trusted one-commit repository for the worktree-tool honesty tests.
    fn honesty_repo() -> (tempfile::TempDir, String) {
        let sandbox = tempfile::tempdir().expect("sandbox");
        let dir = sandbox.path().join("honesty-repo");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("a.txt"), "a\n").expect("write");
        let repo = dir.to_string_lossy().into_owned();
        git_ok(&["init", "-q", "-b", "main", &repo]);
        git_ok(&["-C", &repo, "add", "a.txt"]);
        git_ok(&[
            "-C",
            &repo,
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "-m",
            "init",
        ]);
        crate::test_support::trust_repo(&dir);
        (sandbox, repo)
    }

    fn git_ok(args: &[&str]) {
        let mut cmd = std::process::Command::new("git");
        crate::test_support::pin_git(&mut cmd);
        let out = cmd.args(args).output_locked().expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn create_lane(repo: &str, branch: &str) -> String {
        let (err, created) = tool_json(
            "waylode_worktree_create",
            json!({ "repo_path": repo, "branch": branch, "share_cache": false }),
        );
        assert!(!err, "create {branch}: {created}");
        created["worktree_path"].as_str().expect("path").to_string()
    }

    #[test]
    fn prune_does_not_signal_or_remove_a_worktree_with_a_live_process_by_default() {
        let (_sandbox, repo) = honesty_repo();
        let wt = create_lane(&repo, "feat/busy");
        let mut child = std::process::Command::new("sleep")
            .arg("300")
            .current_dir(&wt)
            .spawn_locked()
            .expect("spawn sleep");
        let (err, out) = tool_json("waylode_worktree_prune", json!({ "repo_path": repo }));
        let still_running = child.try_wait().expect("try_wait").is_none();
        let _ = child.kill();
        let _ = child.wait();
        assert!(!err, "{out}");
        assert!(
            still_running,
            "prune signalled a process it did not start: {out}"
        );
        assert!(
            std::path::Path::new(&wt).is_dir(),
            "worktree removed under a live process: {out}"
        );
        let outcome = out["outcomes"]
            .as_array()
            .and_then(|o| o.iter().find(|o| names_path(o, &wt)))
            .unwrap_or_else(|| panic!("no outcome for the busy worktree: {out}"));
        assert_eq!(outcome["status"], "skipped", "{out}");
        // The refusal names the live process on every platform. On Windows that
        // rests on the process scan reading every same-user process (32-bit
        // ones through their PEB32); it is not run locally and the Windows CI
        // shards prove it.
        assert!(
            outcome["reason"]
                .as_str()
                .is_some_and(|r| r.contains("live process(es) use it")),
            "{out}"
        );
        assert_eq!(out["reaped_pids"], json!([]));
    }

    /// A process the reaper spares (an interactive shell here) with its
    /// working directory in `wt`, shown in the process table before it is
    /// returned.
    #[cfg(unix)]
    fn spared_shell_in(wt: &str) -> std::process::Child {
        let child = std::process::Command::new("sh")
            .arg("-c")
            .arg("read line")
            .current_dir(wt)
            .stdin(std::process::Stdio::piped())
            .spawn_locked()
            .expect("spawn sh");
        let pid = i32::try_from(child.id()).expect("pid");
        let target = std::path::Path::new(wt).canonicalize().expect("canonical");
        let seen = crate::test_support::env::wait_until(std::time::Duration::from_secs(20), || {
            crate::sysload::procscan::processes_using(&target).is_ok_and(|pids| pids.contains(&pid))
        });
        assert!(seen, "the shell never showed in the process table");
        child
    }

    #[cfg(unix)]
    fn stop(mut child: std::process::Child) -> bool {
        let alive = child.try_wait().expect("try_wait").is_none();
        drop(child.stdin.take());
        let _ = child.kill();
        let _ = child.wait();
        alive
    }

    /// Whether an outcome's `worktree_path` names `path`. Create answers with
    /// the path as the platform spells it (`C:\...`) and prune with the one git
    /// lists (`C:/...`); one directory, so one spelling for the comparison.
    fn names_path(outcome: &Value, path: &str) -> bool {
        outcome["worktree_path"]
            .as_str()
            .is_some_and(|found| found.replace('\\', "/") == path.replace('\\', "/"))
    }

    fn outcome_for(out: &Value, path: &str) -> Value {
        out["outcomes"]
            .as_array()
            .and_then(|o| o.iter().find(|o| names_path(o, path)))
            .unwrap_or_else(|| panic!("no outcome for {path}: {out}"))
            .clone()
    }

    fn branch_exists(repo: &str, branch: &str) -> bool {
        let mut cmd = std::process::Command::new("git");
        crate::test_support::pin_git(&mut cmd);
        cmd.args(["-C", repo, "rev-parse", "--verify", "--quiet"])
            .arg(format!("refs/heads/{branch}"))
            .output_locked()
            .expect("git")
            .status
            .success()
    }

    /// The reaper spares an agent session or shell and says so in
    /// `pids_spared`. A spared process is a reason to keep the worktree and its
    /// branch, with or without `force`, and the answer names it as spared.
    #[cfg(unix)]
    #[test]
    fn prune_with_reap_keeps_a_worktree_whose_process_the_reaper_spared() {
        for force in [false, true] {
            let (_sandbox, repo) = honesty_repo();
            let wt = create_lane(&repo, "feat/spared");
            let child = spared_shell_in(&wt);
            let pid = i64::from(child.id());
            let (err, out) = tool_json(
                "waylode_worktree_prune",
                json!({ "repo_path": repo, "reap_processes": true, "force": force }),
            );
            let alive = stop(child);
            assert!(!err, "force={force}: {out}");
            assert!(
                alive,
                "force={force}: the spared process was signalled: {out}"
            );
            assert!(
                std::path::Path::new(&wt).is_dir(),
                "force={force}: worktree removed under a spared process: {out}"
            );
            assert!(
                branch_exists(&repo, "feat/spared"),
                "force={force}: branch deleted under a spared process: {out}"
            );
            let outcome = outcome_for(&out, &wt);
            assert_eq!(outcome["status"], "skipped", "force={force}: {out}");
            assert!(
                outcome["spared_pids"]
                    .as_array()
                    .is_some_and(|p| p.iter().any(|p| p.as_i64() == Some(pid))),
                "force={force}: the answer must name the spared pid {pid}: {out}"
            );
        }
    }

    /// A dry run answers what a real run would: a spared process keeps the
    /// worktree, so it is not `would_remove`.
    #[cfg(unix)]
    #[test]
    fn a_dry_run_with_reap_does_not_promise_to_remove_a_spared_process_worktree() {
        let (_sandbox, repo) = honesty_repo();
        let wt = create_lane(&repo, "feat/dry");
        let child = spared_shell_in(&wt);
        let (err, out) = tool_json(
            "waylode_worktree_prune",
            json!({ "repo_path": repo, "reap_processes": true, "dry_run": true }),
        );
        let _ = stop(child);
        assert!(!err, "{out}");
        assert_eq!(outcome_for(&out, &wt)["status"], "skipped", "{out}");
        assert_eq!(out["pruned_worktrees"], json!([]), "{out}");
    }

    /// `force` skips the dirty and integration checks. It never overrides a
    /// lane claim: nobody can confirm over MCP, so the person removes such a
    /// worktree in the app.
    #[test]
    fn force_does_not_remove_a_worktree_with_a_lane_claim() {
        let (_sandbox, repo) = honesty_repo();
        let wt = create_lane(&repo, "feat/claimed");
        crate::engine::agent_bus::register_or_update_lane(
            &repo,
            "agent-claimed",
            "feat/claimed",
            Some(&wt),
            &[],
            &[],
            &[],
        )
        .expect("claim the lane");
        for force in [false, true] {
            let (err, out) = tool_json(
                "waylode_worktree_prune",
                json!({ "repo_path": repo, "force": force }),
            );
            assert!(!err, "force={force}: {out}");
            assert!(
                std::path::Path::new(&wt).is_dir(),
                "force={force}: a claimed lane's worktree was removed: {out}"
            );
            assert!(
                branch_exists(&repo, "feat/claimed"),
                "force={force}: a claimed lane's branch was deleted: {out}"
            );
            let outcome = outcome_for(&out, &wt);
            assert_eq!(outcome["status"], "skipped", "force={force}: {out}");
            assert!(
                outcome["reason"]
                    .as_str()
                    .is_some_and(|r| r.contains("agent-claimed")),
                "force={force}: the reason names the claim: {out}"
            );
        }
    }

    /// The merge succeeds; the teardown that follows it keeps the worktree and
    /// the branch while a spared process works in it, and says why.
    #[cfg(unix)]
    #[test]
    fn merge_teardown_keeps_a_worktree_whose_process_the_reaper_spared() {
        let (_sandbox, repo) = honesty_repo();
        // The squash commit the merge makes is written by this identity.
        git_ok(&["-C", &repo, "config", "user.name", "T"]);
        git_ok(&["-C", &repo, "config", "user.email", "t@example.com"]);
        let wt = create_lane(&repo, "feat/merge-busy");
        std::fs::write(std::path::Path::new(&wt).join("lane.txt"), "lane\n").expect("write");
        git_ok(&["-C", &wt, "add", "lane.txt"]);
        git_ok(&[
            "-C",
            &wt,
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "-m",
            "lane work",
        ]);
        let child = spared_shell_in(&wt);
        let pid = i64::from(child.id());
        let (err, out) = tool_json(
            "waylode_worktree_merge",
            json!({
                "repo_path": repo,
                "source_branch": "feat/merge-busy",
                "target_branch": "main",
                "squash": true,
                "remove_worktree": true
            }),
        );
        let alive = stop(child);
        assert!(!err, "{out}");
        assert_eq!(out["ok"], true, "the merge itself succeeds: {out}");
        assert!(alive, "the spared process was signalled: {out}");
        assert!(
            std::path::Path::new(&wt).is_dir(),
            "worktree removed under a spared process: {out}"
        );
        assert!(
            branch_exists(&repo, "feat/merge-busy"),
            "branch deleted while its worktree was kept: {out}"
        );
        assert_eq!(out["worktree_removed"], false, "{out}");
        assert!(
            out["worktree_kept_reason"]
                .as_str()
                .is_some_and(|r| r.contains(&pid.to_string())),
            "the merge result names why the worktree was kept: {out}"
        );
    }

    #[test]
    fn prune_reports_a_kept_branch_and_keeps_going_when_branch_delete_fails() {
        let (_sandbox, repo) = honesty_repo();
        let stuck = create_lane(&repo, "feat/stuck");
        let other = create_lane(&repo, "feat/other");
        // A held ref lock makes `git branch -D feat/stuck` fail after its worktree is gone.
        std::fs::write(
            std::path::Path::new(&repo).join(".git/refs/heads/feat/stuck.lock"),
            "",
        )
        .expect("lock the ref");
        let (err, out) = tool_json("waylode_worktree_prune", json!({ "repo_path": repo }));
        assert!(!err, "{out}");
        let find = |path: &str| outcome_for(&out, path);
        // Windows takes this path too: the process scan reads every same-user
        // process (32-bit ones through their PEB32), so prune can show the lanes
        // free. That is not run locally; the Windows CI shards prove it.
        let stuck_outcome = find(&stuck);
        assert_eq!(stuck_outcome["status"], "removed_branch_kept", "{out}");
        assert_eq!(stuck_outcome["branch_deleted"], false, "{out}");
        assert!(
            stuck_outcome["reason"]
                .as_str()
                .is_some_and(|r| !r.is_empty()),
            "{out}"
        );
        assert_eq!(find(&other)["status"], "removed", "{out}");
        assert_eq!(find(&other)["branch_deleted"], true, "{out}");
        assert_eq!(
            out["ok"], false,
            "a kept branch is not a clean prune: {out}"
        );
    }

    #[test]
    fn prune_never_removes_a_locked_in_branch_even_with_force() {
        let (_sandbox, repo) = honesty_repo();
        let kept = create_lane(&repo, "labs/geek");
        let other = create_lane(&repo, "feat/other");
        git_ok(&[
            "-C",
            &repo,
            "config",
            "--local",
            "--add",
            "gitpulse.lockedBranch",
            "labs",
        ]);
        let (err, out) = tool_json(
            "waylode_worktree_prune",
            json!({ "repo_path": repo, "force": true }),
        );
        assert!(!err, "{out}");
        let find = |path: &str| outcome_for(&out, path);
        let kept_outcome = find(&kept);
        assert_eq!(kept_outcome["status"], "skipped", "{out}");
        assert!(
            kept_outcome["reason"]
                .as_str()
                .is_some_and(|r| r.contains("locked-in")),
            "{out}"
        );
        assert!(std::path::Path::new(&kept).is_dir(), "{out}");
        git_ok(&[
            "-C",
            &repo,
            "rev-parse",
            "--verify",
            "--quiet",
            "refs/heads/labs/geek",
        ]);
        assert_eq!(find(&other)["status"], "removed", "{out}");
    }

    #[test]
    fn create_with_a_failing_command_still_returns_the_worktree_it_made() {
        let (_sandbox, repo) = honesty_repo();
        let (err, out) = tool_json(
            "waylode_worktree_create",
            json!({
                "repo_path": repo,
                "branch": "feat/cmd-fails",
                "share_cache": false,
                // The command runs under `sh -c` on Unix and `cmd /C` on Windows.
                "execute_command": if cfg!(windows) {
                    "echo boom 1>&2 & exit 3"
                } else {
                    "echo boom >&2; exit 3"
                }
            }),
        );
        assert!(
            !err,
            "side effects exist, so this is a result, not an error: {out}"
        );
        let path = out["worktree_path"]
            .as_str()
            .expect("worktree_path in result");
        assert!(std::path::Path::new(path).is_dir());
        assert_eq!(out["branch"], "feat/cmd-fails");
        assert_eq!(out["ok"], false, "{out}");
        assert_eq!(out["command_exit_code"], 3, "{out}");
        assert!(
            out["command_output"]
                .as_str()
                .is_some_and(|o| o.contains("boom")),
            "{out}"
        );
    }

    #[test]
    fn create_refuses_a_branch_or_base_that_is_not_a_ref_name_before_touching_git() {
        let (_sandbox, repo) = honesty_repo();
        for (branch, base) in [("-evil", None), ("ok/branch", Some("--upload-pack=x"))] {
            let mut args = json!({ "repo_path": repo, "branch": branch, "share_cache": false });
            if let Some(base) = base {
                args["base"] = json!(base);
            }
            let (err, out) = tool_json("waylode_worktree_create", args);
            assert!(err, "{branch}/{base:?} must be refused: {out}");
        }
    }

    #[test]
    fn worktree_create_defaults_to_gitpulse_lane_and_allows_explicit_sibling() {
        let (_sandbox, repo) = honesty_repo();
        let canon_repo =
            crate::engine::process::canonicalize_plain(std::path::Path::new(&repo)).unwrap();

        // 1. Default invocation places the worktree under <repo>/.gitpulse/worktrees/<slug>,
        //    matches the shared resolver / WorktreeCreate hook plan, and stays out of git status.
        let (err, created) = tool_json(
            "waylode_worktree_create",
            json!({
                "repo_path": repo,
                "branch": "feat/auth-lane",
                "share_cache": false
            }),
        );
        assert!(!err, "create failed: {created}");
        let actual = crate::engine::process::canonicalize_plain(&std::path::PathBuf::from(
            created["worktree_path"].as_str().unwrap(),
        ))
        .unwrap();
        let expected = canon_repo.join(".gitpulse/worktrees/feat-auth-lane");
        assert_eq!(actual, expected, "{created}");
        let resolved = crate::engine::worktree::resolve_worktree_path(
            &canon_repo,
            "feat-auth-lane",
            crate::engine::worktree::WorktreeLayout::Lane,
        )
        .unwrap();
        assert_eq!(actual, resolved);
        assert_eq!(
            crate::hooks::worktree::plan_create(&canon_repo, "feat-auth-slug")
                .unwrap()
                .target,
            canon_repo.join(".gitpulse/worktrees/feat-auth-slug")
        );
        let lane_ignored = crate::engine::git_cli::git_captured(
            &canon_repo,
            &["check-ignore", "-q", ".gitpulse/worktrees/feat-auth-lane"],
        )
        .expect("check-ignore");
        assert_eq!(lane_ignored.status_code, 0, "lane dir must be git-ignored");
        let status =
            crate::engine::git_cli::git_text(&canon_repo, &["status", "--porcelain"]).unwrap();
        assert!(
            !status.lines().any(|line| line.contains(".gitpulse")),
            "lane must not dirty git status: {status}"
        );

        // 2. Creating from inside an existing linked lane still anchors at the main checkout.
        let (err, nested) = tool_json(
            "waylode_worktree_create",
            json!({
                "repo_path": actual.to_str().unwrap(),
                "branch": "feat/from-lane",
                "share_cache": false
            }),
        );
        assert!(!err, "create from inside lane failed: {nested}");
        let nested_actual = crate::engine::process::canonicalize_plain(&std::path::PathBuf::from(
            nested["worktree_path"].as_str().unwrap(),
        ))
        .unwrap();
        assert_eq!(
            nested_actual,
            canon_repo.join(".gitpulse/worktrees/feat-from-lane"),
            "{nested}"
        );
        assert!(!actual.join(".gitpulse").exists());

        // 3. Sparse checkout without `layout` also lands inside <repo>/.gitpulse/worktrees/<slug>.
        let sub_dir = canon_repo.join("sub");
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::write(sub_dir.join("b.txt"), "b\n").unwrap();
        git_ok(&["-C", &repo, "add", "sub/b.txt"]);
        git_ok(&[
            "-C",
            &repo,
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "-m",
            "add sub",
        ]);
        let (err, sparse) = tool_json(
            "waylode_worktree_create",
            json!({
                "repo_path": repo,
                "branch": "feat/sparse-lane",
                "sparse_paths": ["sub"],
                "share_cache": false
            }),
        );
        assert!(!err, "sparse create failed: {sparse}");
        let sparse_actual = crate::engine::process::canonicalize_plain(&std::path::PathBuf::from(
            sparse["worktree_path"].as_str().unwrap(),
        ))
        .unwrap();
        assert_eq!(
            sparse_actual,
            canon_repo.join(".gitpulse/worktrees/feat-sparse-lane"),
            "{sparse}"
        );

        // 4. Explicit `layout: "sibling"` places the worktree at ../<Repo>.<slug>.
        let (err, sibling) = tool_json(
            "waylode_worktree_create",
            json!({
                "repo_path": repo,
                "branch": "feat/sibling-opt",
                "layout": "sibling",
                "share_cache": false
            }),
        );
        assert!(!err, "sibling create failed: {sibling}");
        let sibling_actual = crate::engine::process::canonicalize_plain(&std::path::PathBuf::from(
            sibling["worktree_path"].as_str().unwrap(),
        ))
        .unwrap();
        let sibling_expected = crate::engine::worktree::resolve_worktree_path(
            &canon_repo,
            "feat-sibling-opt",
            crate::engine::worktree::WorktreeLayout::Sibling,
        )
        .unwrap();
        assert_eq!(sibling_actual, sibling_expected, "{sibling}");

        // 5. Invalid layout values fail closed, and the schema change stays additive.
        let (err, invalid) = tool_json(
            "waylode_worktree_create",
            json!({
                "repo_path": repo,
                "branch": "feat/invalid-layout",
                "layout": "elsewhere",
                "share_cache": false
            }),
        );
        assert!(err, "invalid layout must be rejected: {invalid}");
        let schema = tools()
            .into_iter()
            .find(|t| t["name"] == "waylode_worktree_create")
            .unwrap();
        assert_eq!(
            schema["inputSchema"]["required"],
            json!(["repo_path", "branch"])
        );
    }

    #[test]
    fn worktree_create_default_lane_is_writable_under_default_manvi_gate() {
        let (_sandbox, repo) = honesty_repo();
        let (err, created_lane) = tool_json(
            "waylode_worktree_create",
            json!({
                "repo_path": repo,
                "branch": "feat/gate-lane",
                "share_cache": false
            }),
        );
        assert!(!err, "lane create failed: {created_lane}");
        let lane_file = std::path::Path::new(created_lane["worktree_path"].as_str().unwrap())
            .join("gate_probe.txt");

        let (err, created_sibling) = tool_json(
            "waylode_worktree_create",
            json!({
                "repo_path": repo,
                "branch": "feat/gate-sibling",
                "layout": "sibling",
                "share_cache": false
            }),
        );
        assert!(!err, "sibling create failed: {created_sibling}");
        let sibling_file = std::path::Path::new(created_sibling["worktree_path"].as_str().unwrap())
            .join("gate_probe.txt");

        let lane_verdict =
            crate::harness::policy::check_file(&repo, lane_file.to_str().unwrap(), "write", None);
        assert!(
            lane_verdict.checked,
            "manvi gate did not run: {lane_verdict:?}"
        );
        assert!(
            !lane_verdict.status.blocks(),
            "default lane must be writable under default gate: {lane_verdict:?}"
        );
        std::fs::write(&lane_file, "allowed\n").unwrap();
        assert_eq!(std::fs::read_to_string(&lane_file).unwrap(), "allowed\n");

        let sibling_verdict = crate::harness::policy::check_file(
            &repo,
            sibling_file.to_str().unwrap(),
            "write",
            None,
        );
        assert!(
            sibling_verdict.checked,
            "manvi gate did not run for sibling: {sibling_verdict:?}"
        );
        assert!(
            sibling_verdict.status.blocks(),
            "sibling layout must be blocked by default gate: {sibling_verdict:?}"
        );
        assert_eq!(
            sibling_verdict.rule, "path.outside_root",
            "{sibling_verdict:?}"
        );
    }

    #[test]
    fn test_task_subtask_decomposition_and_inbox_mcp_lifecycle() {
        let (dir, _profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());

        // 1. Test task decomposition into subtasks via waylode_add_task
        let (err, parent_task) = tool_json(
            "waylode_add_task",
            json!({
                "repo_path": repo,
                "task_id": "parent-epic",
                "title": "Build Agent Inbox and Task Rollup",
                "status": "in_progress",
                "subtasks": [
                    "Design UI components",
                    "Wire agent bus ring buffer",
                    "Add Linear board rollup"
                ]
            }),
        );
        assert!(!err, "failed to add parent task: {parent_task}");
        assert_eq!(parent_task["outcome"], "created");
        let subtasks = parent_task["subtasks"].as_array().expect("subtasks array");
        assert_eq!(subtasks.len(), 3);
        assert_eq!(subtasks[0]["task_id"], "parent-epic-sub-1");
        assert_eq!(subtasks[0]["title"], "Design UI components");
        assert_eq!(subtasks[1]["task_id"], "parent-epic-sub-2");
        assert_eq!(subtasks[2]["task_id"], "parent-epic-sub-3");

        // 2. Test posting an inbox ask via waylode_inbox_post
        let (err, posted) = tool_json(
            "waylode_inbox_post",
            json!({
                "repo_path": repo,
                "from_agent": "claude-subagent",
                "thread_key": "thread-spec-review",
                "kind": "ask",
                "body": serde_json::json!({
                    "ask_type": "decide",
                    "question": "Choose database engine",
                    "options": ["SQLite", "JSON Lines"]
                }).to_string()
            }),
        );
        assert!(!err, "failed to post inbox ask: {posted}");
        assert_eq!(posted["thread_key"], "thread-spec-review");
        assert_eq!(posted["message"]["thread_key"], "thread-spec-review");

        // 3. Test reading inbox threads via waylode_inbox_read
        let (err, inbox) = tool_json(
            "waylode_inbox_read",
            json!({
                "repo_path": repo,
                "status": "open"
            }),
        );
        assert!(!err, "failed to read inbox: {inbox}");
        let threads = inbox["threads"].as_array().expect("threads array");
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0]["thread_key"], "thread-spec-review");
        assert_eq!(threads[0]["status"], "open");
        assert_eq!(threads[0]["ask_type"], "decide");

        // 4. Test withdrawing ask via waylode_inbox_withdraw
        let (err, withdrawn) = tool_json(
            "waylode_inbox_withdraw",
            json!({
                "repo_path": repo,
                "from_agent": "claude-subagent",
                "thread_key": "thread-spec-review",
                "reason": "Specification updated by architect"
            }),
        );
        assert!(!err, "failed to withdraw ask: {withdrawn}");
        assert_eq!(withdrawn["thread_key"], "thread-spec-review");
        assert_eq!(withdrawn["message"]["kind"], "withdraw");

        // 5. Verify thread status transitioned to withdrawn
        let (err, inbox_withdrawn) = tool_json(
            "waylode_inbox_read",
            json!({
                "repo_path": repo,
                "status": "withdrawn"
            }),
        );
        assert!(!err, "failed to read withdrawn inbox: {inbox_withdrawn}");
        let withdrawn_threads = inbox_withdrawn["threads"]
            .as_array()
            .expect("withdrawn threads");
        assert_eq!(withdrawn_threads.len(), 1);
        assert_eq!(withdrawn_threads[0]["status"], "withdrawn");
    }

    #[test]
    fn test_kickoff_agent_decomposes_claims_lane_and_posts_handoff() {
        let (dir, _profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());

        let (err, parent) = tool_json(
            "waylode_add_task",
            json!({
                "repo_path": repo,
                "task_id": "agy-managed-epic",
                "title": "Implement ACP managed session adapter",
                "description": "Wire JSON-RPC 2.0 ACP v1 handshake, permission modes, and resumption.",
                "subtasks": [
                    "Add executable wrapper bypass check",
                    "Implement ACP session/new and session/load",
                    "Add adversarial callback and refusal tests"
                ]
            }),
        );
        assert!(!err, "waylode_add_task failed: {parent}");
        let subs = parent["subtasks"].as_array().expect("subtasks array");
        assert_eq!(subs.len(), 3);
        let sub_key = subs[0]["task_id"].as_str().expect("subtask key");

        let (err, kickoff) = tool_json(
            "waylode_kickoff_agent",
            json!({
                "repo_path": repo,
                "from_agent": "claude-coordinator",
                "to_agent": "agy-worker-1",
                "task_id": sub_key,
                "provider": "agy",
                "branch": "feat/agy-managed",
                "instructions": "Implement wrapper bypass check and verify with unit tests.",
                "claimed_files": ["manvi/codingagent/agy.go", "manvi/codingagent/executable.go"]
            }),
        );
        assert!(!err, "waylode_kickoff_agent failed: {kickoff}");
        assert_eq!(kickoff["ok"], true);
        assert_eq!(kickoff["task_id"], sub_key);
        assert_eq!(kickoff["task_updated"], true);
        assert_eq!(kickoff["provider"], "agy");
        assert_eq!(kickoff["to_agent"], "agy-worker-1");
        assert_eq!(kickoff["claim"]["agent_id"], "agy-worker-1");
        assert_eq!(kickoff["claim"]["branch"], "feat/agy-managed");

        let thread_key = kickoff["thread_key"].as_str().expect("thread_key");
        let (err, inbox) = tool_json(
            "waylode_inbox_read",
            json!({
                "repo_path": repo,
                "agent_id": "agy-worker-1",
                "status": "open"
            }),
        );
        assert!(!err, "waylode_inbox_read failed: {inbox}");
        let threads = inbox["threads"].as_array().expect("threads");
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0]["thread_key"], thread_key);
        assert_eq!(threads[0]["ask_type"], "do");
        assert_eq!(threads[0]["from_agent"], "claude-coordinator");
        assert_eq!(threads[0]["to_agent"], "agy-worker-1");

        let lanes = crate::engine::agent_bus::list_lanes(&repo).expect("list_lanes");
        assert_eq!(lanes.len(), 1);
        assert_eq!(lanes[0].agent_id, "agy-worker-1");
        assert_eq!(
            lanes[0].claimed_files,
            vec![
                "manvi/codingagent/agy.go",
                "manvi/codingagent/executable.go"
            ]
        );
    }

    fn handoff_head(dir: &std::path::Path) -> String {
        crate::engine::git_cli::git_text(dir, &["rev-parse", "HEAD"])
            .expect("rev-parse HEAD")
            .trim()
            .to_string()
    }

    fn handoff_branch(dir: &std::path::Path) -> String {
        crate::engine::git_cli::git_text(dir, &["rev-parse", "--abbrev-ref", "HEAD"])
            .expect("current branch")
            .trim()
            .to_string()
    }

    fn thread_rows(repo: &str, thread_key: &str) -> Vec<crate::engine::agent_bus::AgentBusMessage> {
        crate::engine::agent_bus::read_thread_messages(repo, Some(thread_key), None, 0)
            .expect("read thread")
            .messages
    }

    #[test]
    fn kickoff_body_carries_a_base_oid_and_keeps_its_legacy_keys() {
        let (dir, _profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        crate::test_support::git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "base"]);
        let head = handoff_head(dir.path());
        let (err, kickoff) = tool_json(
            "waylode_kickoff_agent",
            json!({
                "repo_path": repo,
                "from_agent": "claude-coordinator",
                "to_agent": "worker-1",
                "task_id": "handoff-envelope-1",
                "branch": handoff_branch(dir.path()),
                "isolate_worktree": false,
                "instructions": "Do the thing.",
                "claimed_files": ["src/lib.rs"],
                "claimed_symbols": ["lib::run"],
            }),
        );
        assert!(!err, "{kickoff}");
        let rows = thread_rows(&repo, kickoff["thread_key"].as_str().unwrap());
        let body: serde_json::Value = serde_json::from_str(&rows[0].body).expect("json body");
        for key in [
            "task_id",
            "branch",
            "worktree_path",
            "steps",
            "claimed_files",
            "claimed_symbols",
        ] {
            assert!(body.get(key).is_some(), "legacy key {key} missing: {body}");
        }
        assert_eq!(body["base_oid"], head, "{body}");
        assert_eq!(body["claimed_files"], json!(["src/lib.rs"]), "{body}");
        assert!(
            body.get("files").is_none(),
            "claimed_files already carries the list: {body}"
        );
        assert_eq!(kickoff["base_oid"], head);
    }

    #[test]
    fn kickoff_on_an_unborn_branch_has_no_envelope_and_says_so() {
        let (dir, _profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        let (err, kickoff) = tool_json(
            "waylode_kickoff_agent",
            json!({
                "repo_path": repo,
                "from_agent": "claude-coordinator",
                "to_agent": "worker-1",
                "task_id": "handoff-unborn-1",
                "isolate_worktree": false,
            }),
        );
        assert!(!err, "{kickoff}");
        assert!(kickoff["base_oid"].is_null(), "{kickoff}");
        assert!(
            kickoff["warnings"][0]
                .as_str()
                .unwrap()
                .contains("no commit"),
            "{kickoff}"
        );
        let rows = thread_rows(&repo, kickoff["thread_key"].as_str().unwrap());
        let body: serde_json::Value = serde_json::from_str(&rows[0].body).expect("json body");
        assert!(
            body.get("task_id").is_some() && body.get("base_oid").is_none(),
            "{body}"
        );
    }

    #[test]
    fn complete_task_tells_the_delegator_even_when_named_by_another_id_form() {
        let (dir, _profile, repo) = task_fixture();
        crate::test_support::trust_repo(dir.path());
        crate::test_support::git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "base"]);
        let head = handoff_head(dir.path());
        let (err, added) = tool_json(
            "waylode_add_task",
            json!({"repo_path": repo, "task_id": "handoff-complete-1", "title": "Delegated work"}),
        );
        assert!(!err, "{added}");
        // Delegated by the filed key ...
        let (err, kickoff) = tool_json(
            "waylode_kickoff_agent",
            json!({
                "repo_path": repo,
                "from_agent": "claude-coordinator",
                "to_agent": "worker-1",
                "task_id": "handoff-complete-1",
                "branch": handoff_branch(dir.path()),
                "isolate_worktree": false,
            }),
        );
        assert!(!err, "{kickoff}");
        let thread = kickoff["thread_key"].as_str().unwrap().to_string();
        // ... completed by the board item id a launched worker reads off its brief.
        let (err, got) = tool_json(
            "waylode_get_task",
            json!({"repo_path": repo, "task_id": "handoff-complete-1"}),
        );
        assert!(!err, "{got}");
        let item_id = got["item_id"].as_str().unwrap().to_string();
        let (err, done) = tool_json(
            "waylode_complete_task",
            json!({"repo_path": repo, "task_id": item_id, "summary": "Implemented and tested."}),
        );
        assert!(!err, "{done}");
        assert_eq!(done["delegator"]["notified"], true, "{done}");

        let rows = thread_rows(&repo, &thread);
        let result = rows.last().unwrap();
        assert_eq!(result.kind, "result", "{rows:?}");
        assert_eq!(result.to_agent.as_deref(), Some("claude-coordinator"));
        assert_eq!(result.from_agent, "worker-1");
        let body: serde_json::Value = serde_json::from_str(&result.body).unwrap();
        assert_eq!(body["head_oid"], head, "{body}");
        assert!(
            ["done", "blocked"].contains(&body["status"].as_str().unwrap()),
            "{body}"
        );
        assert_eq!(done["held_for_review"] == true, body["status"] == "blocked");

        // A retried call that changes nothing does not tell the delegator twice.
        let before = thread_rows(&repo, &thread).len();
        let (err, again) = tool_json(
            "waylode_complete_task",
            json!({"repo_path": repo, "task_id": item_id, "summary": "Implemented and tested."}),
        );
        assert!(!err, "{again}");
        assert_eq!(thread_rows(&repo, &thread).len(), before, "{again}");
    }
}

#[cfg(test)]
mod deferral_retry_tests {
    use super::*;

    /// A retry harness with no real clock, sleep or randomness: `jitter` is
    /// what the injected RNG returns, `deadline_in` how far away the request's
    /// deadline is, and `sleeps` records every delay it was asked to wait.
    struct Harness {
        sleeps: std::cell::RefCell<Vec<std::time::Duration>>,
        jitter: u64,
        origin: std::time::Instant,
        deadline_in: std::time::Duration,
    }

    impl Harness {
        fn new(jitter: u64, deadline_in: std::time::Duration) -> Self {
            Self {
                sleeps: Default::default(),
                jitter,
                origin: std::time::Instant::now(),
                deadline_in,
            }
        }

        fn run<T>(&self, body: impl FnOnce(&DeferralRetry<'_>) -> T) -> T {
            let sleep = |delay: std::time::Duration| self.sleeps.borrow_mut().push(delay);
            let jitter = |bound: u64| self.jitter.min(bound - 1);
            let now = || self.origin;
            body(&DeferralRetry {
                sleep: &sleep,
                jitter: &jitter,
                now: &now,
                deadline: self.origin + self.deadline_in,
            })
        }
    }

    const ROOMY: std::time::Duration = std::time::Duration::from_secs(5);

    fn deferred_payload() -> Value {
        json!({ "ok": false, "error": "git status deferred under load after 0.000s: background \
                  work is shed while the git spawn rate budget is low" })
    }

    fn ran_payload() -> Value {
        json!({ "ok": true, "error": "" })
    }

    /// A deferral is asked once more, after the refill interval plus the
    /// injected jitter; when the second ask succeeds the caller sees success
    /// and no trace of a deferral.
    #[test]
    fn a_deferred_read_is_retried_once_with_jitter_and_a_success_carries_no_deferral() {
        let harness = Harness::new(7, ROOMY);
        let reads = std::cell::Cell::new(0);
        let answer = harness.run(|retry| {
            read_insights(
                || {
                    reads.set(reads.get() + 1);
                    if reads.get() == 1 {
                        deferred_payload()
                    } else {
                        ran_payload()
                    }
                },
                retry,
            )
        });
        assert_eq!(reads.get(), 2);
        assert_eq!(answer, ran_payload(), "{answer}");
        let base = insights::deferral_retry_after_ms();
        assert_eq!(
            *harness.sleeps.borrow(),
            vec![std::time::Duration::from_millis(base + 7)]
        );
    }

    /// A retry that is also deferred is reported as deferred, after exactly
    /// one retry: never a loop.
    #[test]
    fn a_retry_that_also_defers_is_reported_deferred_after_exactly_one_retry() {
        let harness = Harness::new(0, ROOMY);
        let reads = std::cell::Cell::new(0);
        let answer = harness.run(|retry| {
            read_insights(
                || {
                    reads.set(reads.get() + 1);
                    deferred_payload()
                },
                retry,
            )
        });
        assert_eq!(reads.get(), 2, "one read and one retry");
        assert_eq!(harness.sleeps.borrow().len(), 1);
        assert_eq!(answer["deferred"], json!(true), "{answer}");
        assert_eq!(
            answer["retry_after_ms"],
            json!(insights::deferral_retry_after_ms())
        );
    }

    /// A read that ran, or failed for a real reason, is never retried.
    #[test]
    fn a_read_that_did_not_defer_is_never_retried() {
        for payload in [
            ran_payload(),
            json!({ "ok": false, "error": "fatal: not a git repository" }),
        ] {
            let harness = Harness::new(0, ROOMY);
            let reads = std::cell::Cell::new(0);
            let answer = harness.run(|retry| {
                read_insights(
                    || {
                        reads.set(reads.get() + 1);
                        payload.clone()
                    },
                    retry,
                )
            });
            assert_eq!(reads.get(), 1, "{payload}");
            assert!(harness.sleeps.borrow().is_empty());
            assert_eq!(answer, payload);
        }
    }

    /// The retry is bounded: the delay stays under 250 ms at the largest
    /// jitter, and a deadline that would pass before the retry could finish
    /// (or already has) skips it and reports the first, deferred answer.
    #[test]
    fn the_retry_is_bounded_and_respects_the_deadline() {
        let base = insights::deferral_retry_after_ms();
        let widest = Harness::new(u64::MAX, ROOMY);
        widest.run(|retry| {
            read_insights(deferred_payload, retry);
        });
        let delay = widest.sleeps.borrow()[0];
        assert!(delay < std::time::Duration::from_millis(250), "{delay:?}");
        assert!(delay >= std::time::Duration::from_millis(base));

        for deadline_in in [
            std::time::Duration::ZERO,
            std::time::Duration::from_millis(base),
        ] {
            let harness = Harness::new(0, deadline_in);
            let reads = std::cell::Cell::new(0);
            let answer = harness.run(|retry| {
                read_insights(
                    || {
                        reads.set(reads.get() + 1);
                        deferred_payload()
                    },
                    retry,
                )
            });
            assert_eq!(reads.get(), 1, "{deadline_in:?}");
            assert!(harness.sleeps.borrow().is_empty(), "{deadline_in:?}");
            assert_eq!(answer["deferred"], json!(true), "{answer}");
        }
    }

    /// End to end through the real snapshot and the tool dispatcher: a spawn
    /// gate that sheds every read answers with `deferred`/`retry_after_ms` on
    /// each failed facet (after the one real retry, at most 250 ms) and says
    /// invalid_worktree nowhere; a repository that is genuinely not one still
    /// says so and carries no deferral.
    #[test]
    fn collision_risk_and_insights_under_a_shed_gate_report_deferral_not_invalid() {
        let repo = crate::test_support::git_repo();
        let path = repo.path().to_str().unwrap();
        for tool in ["waylode_collision_risk", "waylode_insights"] {
            let answer = crate::engine::process::with_forced_deferral(|| {
                handle_tool_call(tool, &json!({ "repo_path": path })).expect(tool)
            });
            assert!(!answer["ok"].as_bool().unwrap_or(false), "{tool}");
            let text = answer.to_string();
            assert!(!text.contains("invalid_worktree"), "{tool}: {text}");
            let marked = if tool == "waylode_insights" {
                &answer["worktrees"]
            } else {
                &answer
            };
            assert_eq!(marked["deferred"], json!(true), "{tool}: {text}");
            assert!(marked["retry_after_ms"].as_u64().unwrap() > 0, "{tool}");
        }

        let plain = tempfile::tempdir().unwrap();
        let answer = handle_tool_call(
            "waylode_insights",
            &json!({ "repo_path": plain.path().to_str().unwrap() }),
        )
        .unwrap();
        assert!(answer["ledger"].get("deferred").is_none(), "{answer}");
    }

    /// A trusted repository with one linked worktree that holds `held.txt`
    /// dirty, and the asking checkout (the repository itself) clean.
    fn repo_with_a_holder() -> (tempfile::TempDir, std::path::PathBuf) {
        let repo = crate::test_support::git_repo();
        let holder = repo.path().join(".claude/worktrees/holder");
        std::fs::create_dir_all(holder.parent().unwrap()).unwrap();
        crate::engine::worktree::add_worktree(
            repo.path().to_str().unwrap(),
            holder.to_str().unwrap(),
            Some("agent/holder"),
            None,
            false,
        )
        .expect("add worktree");
        crate::test_support::trust_repo(&holder);
        std::fs::write(holder.join("held.txt"), "theirs").unwrap();
        (repo, holder)
    }

    /// S3-09. `path` is additive: a call without it answers exactly as it did,
    /// and one with it returns only that file's row plus the coverage counts.
    #[test]
    fn collision_risk_with_a_path_answers_for_that_file_and_without_one_is_unchanged() {
        let (repo, _holder) = repo_with_a_holder();
        let repo_path = repo.path().to_str().unwrap();

        let wide = handle_tool_call("waylode_collision_risk", &json!({ "repo_path": repo_path }))
            .expect("repo-wide");
        assert_eq!(wide, json!(insights::collision_risk(repo_path)));
        assert_eq!(wide["items"], json!([]), "no overlap: {wide}");

        let held = handle_tool_call(
            "waylode_collision_risk",
            &json!({ "repo_path": repo_path, "path": "held.txt" }),
        )
        .expect("held");
        assert_eq!(held["ok"], true, "{held}");
        assert_eq!(held["items"].as_array().map(Vec::len), Some(1), "{held}");
        assert_eq!(held["items"][0]["path"], "held.txt");
        assert_eq!(
            held["items"][0]["worktrees"].as_array().map(Vec::len),
            Some(1)
        );
        assert_eq!(
            held["scanned_worktrees"], 2,
            "coverage counts ride along: {held}"
        );
        assert_eq!(held["shared_worktrees"], json!([]));

        let free = handle_tool_call(
            "waylode_collision_risk",
            &json!({ "repo_path": repo_path, "path": "nobody-has-this.txt" }),
        )
        .expect("free");
        assert_eq!(free["items"], json!([]));
        assert_eq!(free["ok"], true, "{free}");

        for bad in [
            json!({ "repo_path": repo_path, "path": "" }),
            json!({ "repo_path": repo_path, "paths": "x" }),
        ] {
            assert!(
                handle_tool_call("waylode_collision_risk", &bad).is_err(),
                "{bad}"
            );
        }
    }

    /// S3-01. Preflight from a clean worktree lists the other worktrees' dirty
    /// files, and its description says what it can establish.
    #[test]
    fn preflight_from_a_clean_worktree_lists_what_other_worktrees_hold() {
        let (repo, _holder) = repo_with_a_holder();
        let repo_path = repo.path().to_str().unwrap();
        let prompt = prompts::get("waylode_preflight", &json!({ "repo_path": repo_path }))
            .expect("preflight");
        let text = prompt.to_string();
        assert!(text.contains("held.txt"), "{text}");
        assert!(text.contains("cannot know which file"), "{text}");
        assert!(text.contains("waylode_collision_risk"), "{text}");
    }

    /// The ledger read resolves its address through the same retry: a shed
    /// read is asked again once, and its error says deferred, not invalid.
    #[test]
    fn a_ledger_read_that_stays_shed_names_the_deferral_after_one_retry() {
        let repo = crate::test_support::git_repo();
        let harness = Harness::new(0, ROOMY);
        let error = crate::engine::process::with_forced_deferral(|| {
            harness.run(|retry| read_address(repo.path().to_str().unwrap(), retry))
        })
        .expect_err("a shed read cannot resolve");
        assert!(error.contains("[deferred_worktree]"), "{error}");
        assert_eq!(harness.sleeps.borrow().len(), 1);
    }

    #[test]
    fn kickoff_agent_provisions_isolated_worktree_and_records_worktree_path() {
        let dir = crate::test_support::git_repo();
        let repo_p = dir.path();
        crate::engine::git_cli::git_text(repo_p, &["config", "user.name", "Kickoff Test"]).unwrap();
        crate::engine::git_cli::git_text(repo_p, &["config", "user.email", "kickoff@example.com"])
            .unwrap();
        std::fs::write(repo_p.join("README.md"), "init\n").unwrap();
        crate::engine::git_cli::git_text(repo_p, &["add", "README.md"]).unwrap();
        crate::engine::git_cli::git_text(repo_p, &["commit", "-m", "init"]).unwrap();
        let profile = tempfile::tempdir().expect("profile dir");
        PROFILE_OVERRIDE
            .with(|cell| *cell.borrow_mut() = Some(profile.path().join("workbench.sqlite")));
        let repo = dir.path().to_str().unwrap().to_string();

        let res = handle_tool_call(
            "waylode_kickoff_agent",
            &json!({
                "repo_path": repo,
                "from_agent": "claude:lead",
                "to_agent": "worker-isolated",
                "task_id": "gp-iso-1",
                "provider": "claude",
                "branch": "feat/isolated-lane",
                "instructions": "Work in isolated lane",
                "claimed_files": ["README.md"],
            }),
        )
        .expect("kickoff succeeds");
        PROFILE_OVERRIDE.with(|cell| *cell.borrow_mut() = None);
        let wt_path = res["worktree_path"]
            .as_str()
            .expect("isolated worktree_path provisioned");
        assert_ne!(wt_path, repo, "must isolate away from main checkout");
        assert!(std::path::Path::new(wt_path).is_dir());
        assert_eq!(res["claim"]["worktree_path"], json!(wt_path));
    }

    #[test]
    fn task_view_reconciles_profile_board_tasks_alongside_dc_store() {
        let dir = crate::test_support::git_repo();
        let profile = tempfile::tempdir().expect("profile dir");
        PROFILE_OVERRIDE
            .with(|cell| *cell.borrow_mut() = Some(profile.path().join("workbench.sqlite")));
        let repo = dir.path().to_str().unwrap().to_string();

        let added = handle_tool_call(
            "waylode_add_task",
            &json!({
                "repo_path": repo,
                "task_id": "gp-reconcile-1",
                "title": "Reconcile board and dc-store",
                "status": "ready",
                "priority": 1
            }),
        )
        .expect("add_task");
        assert_eq!(added["ok"], true);

        let view = handle_tool_call("waylode_task_view", &json!({ "repo_path": repo }))
            .expect("task_view");
        PROFILE_OVERRIDE.with(|cell| *cell.borrow_mut() = None);
        assert_eq!(view["board"]["available"], true, "{view}");
        assert_eq!(view["board"]["total"], 1, "{view}");
        let tasks = view["board"]["tasks"]
            .as_array()
            .expect("board tasks array");
        assert_eq!(tasks.len(), 1);
    }

    #[test]
    fn a2a_broadcast_fanout_peek_inbox_answer_and_deregister_work_end_to_end() {
        let repo = crate::test_support::git_repo();
        let repo_path = repo.path().to_str().unwrap();

        for (role, sid) in [
            ("worker-a", "11111111-1111-4111-8111-111111111111"),
            ("worker-b", "22222222-2222-4222-8222-222222222222"),
        ] {
            handle_tool_call(
                "waylode_agent_register",
                &json!({
                    "repo_path": repo_path,
                    "provider": "claude",
                    "surface": "terminal",
                    "provider_session_id": sid,
                    "role": role,
                    "pid": std::process::id(),
                    "claimed_files": ["src/main.rs"],
                }),
            )
            .expect("register peer");
        }

        // Broadcast via to_peer: "all"
        let bcast = handle_tool_call(
            "waylode_agent_send",
            &json!({
                "repo_path": repo_path,
                "from_peer": "claude:lead",
                "to_peer": "all",
                "body": "Sync point reached",
            }),
        )
        .expect("broadcast");
        assert_eq!(bcast["broadcast"], true, "{bcast}");
        assert_eq!(bcast["delivered_count"], 2, "{bcast}");

        // Explicit multi-peer fan-out via to_peers
        let fanout = handle_tool_call(
            "waylode_agent_send",
            &json!({
                "repo_path": repo_path,
                "from_peer": "claude:lead",
                "to_peers": ["worker-a", "worker-b"],
                "body": "Targeted fanout",
            }),
        )
        .expect("fanout");
        assert_eq!(fanout["broadcast"], false, "{fanout}");
        assert_eq!(fanout["delivered_count"], 2, "{fanout}");

        // Read-only peek never acknowledges messages
        let peek = handle_tool_call(
            "waylode_agent_peek",
            &json!({ "repo_path": repo_path, "for_peer": "worker-a" }),
        )
        .expect("peek");
        assert_eq!(peek["acked"], false);
        assert_eq!(peek["acked_count"], 0);
        assert!(peek["messages"].as_array().unwrap().len() >= 2);

        // Inbox ask + answer + read includes lanes
        handle_tool_call(
            "waylode_inbox_post",
            &json!({
                "repo_path": repo_path,
                "from_agent": "worker-a",
                "thread_key": "ask-1",
                "kind": "ask",
                "body": "Approve API?"
            }),
        )
        .expect("inbox_post");
        let ans = handle_tool_call(
            "waylode_inbox_answer",
            &json!({
                "repo_path": repo_path,
                "from_agent": "claude:lead",
                "thread_key": "ask-1",
                "body": "Approved!"
            }),
        )
        .expect("inbox_answer");
        assert_eq!(ans["ok"], true);
        let read = handle_tool_call("waylode_inbox_read", &json!({ "repo_path": repo_path }))
            .expect("inbox_read");
        assert!(!read["lanes"].as_array().unwrap().is_empty(), "{read}");

        // Deregister cleanly removes peer + releases lane
        let dereg = handle_tool_call(
            "waylode_agent_deregister",
            &json!({
                "repo_path": repo_path,
                "peer_id": "11111111-1111-4111-8111-111111111111",
                "release_lane": true,
            }),
        )
        .expect("deregister");
        assert_eq!(dereg["removed"], true, "{dereg}");
        assert_eq!(dereg["lane_released"], true, "{dereg}");
    }

    #[test]
    fn worktree_merge_protects_locked_and_archived_branches_and_writes_backup_ref() {
        let repo = crate::test_support::git_repo();
        let repo_p = repo.path();
        let repo_path = repo_p.to_str().unwrap();
        crate::engine::git_cli::git_text(repo_p, &["config", "user.name", "Merge Test"]).unwrap();
        crate::engine::git_cli::git_text(repo_p, &["config", "user.email", "merge@example.com"])
            .unwrap();
        crate::engine::git_cli::git_text(repo_p, &["symbolic-ref", "HEAD", "refs/heads/main"])
            .unwrap();
        std::fs::write(repo_p.join("README.md"), "base\n").unwrap();
        crate::engine::git_cli::git_text(repo_p, &["add", "README.md"]).unwrap();
        crate::engine::git_cli::git_text(repo_p, &["commit", "-m", "base"]).unwrap();

        // Create archive/keep branch with a commit
        crate::engine::git_cli::git_text(repo_p, &["checkout", "-b", "archive/keep"]).unwrap();
        std::fs::write(repo_p.join("arch.txt"), "archive\n").unwrap();
        crate::engine::git_cli::git_text(repo_p, &["add", "arch.txt"]).unwrap();
        crate::engine::git_cli::git_text(repo_p, &["commit", "-m", "archive commit"]).unwrap();
        crate::engine::git_cli::git_text(repo_p, &["checkout", "main"]).unwrap();

        let locked_merge = handle_tool_call(
            "waylode_worktree_merge",
            &json!({
                "repo_path": repo_path,
                "source_branch": "archive/keep",
                "target_branch": "main",
                "squash": true,
                "remove_worktree": true,
            }),
        )
        .expect("merge returns structured response");
        assert_eq!(locked_merge["ok"], true, "{locked_merge}");
        assert_eq!(locked_merge["worktree_removed"], false, "{locked_merge}");
        assert!(
            locked_merge["worktree_kept_reason"]
                .as_str()
                .unwrap_or("")
                .contains("locked"),
            "{locked_merge}"
        );
        // archive/keep branch MUST still exist
        assert!(crate::engine::git_cli::git_text(
            repo_p,
            &["rev-parse", "--verify", "refs/heads/archive/keep"]
        )
        .is_ok());

        // Normal feature branch with remove_worktree: true gets a backup ref before branch deletion
        crate::engine::git_cli::git_text(repo_p, &["checkout", "-b", "feat/backup-check"]).unwrap();
        std::fs::write(repo_p.join("backup.txt"), "ok\n").unwrap();
        crate::engine::git_cli::git_text(repo_p, &["add", "backup.txt"]).unwrap();
        crate::engine::git_cli::git_text(repo_p, &["commit", "-m", "backup check"]).unwrap();
        crate::engine::git_cli::git_text(repo_p, &["checkout", "main"]).unwrap();

        let normal_merge = handle_tool_call(
            "waylode_worktree_merge",
            &json!({
                "repo_path": repo_path,
                "source_branch": "feat/backup-check",
                "target_branch": "main",
                "squash": true,
                "remove_worktree": true,
            }),
        )
        .expect("normal merge");
        assert_eq!(normal_merge["ok"], true, "{normal_merge}");
        let backup_refs = crate::engine::git_cli::git_text(
            repo_p,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "refs/gitpulse/backups/",
            ],
        )
        .expect("list backup refs");
        assert!(
            backup_refs.contains("refs/gitpulse/backups/feat-backup-check-"),
            "expected backup ref in {backup_refs:?}"
        );
    }

    #[test]
    fn worktree_commit_refuses_mcp_secret_override_and_land_proposals_decide_gates_models() {
        let repo = crate::test_support::git_repo();
        let repo_path = repo.path().to_str().unwrap();

        let err = handle_tool_call(
            "waylode_worktree_commit",
            &json!({
                "repo_path": repo_path,
                "message": "should refuse override",
                "allow_secrets": true,
            }),
        )
        .expect_err("MCP must refuse secret override");
        assert!(err.contains("secret_override_refused"), "{err}");

        let oid = "a".repeat(40);
        let unverified = handle_tool_call(
            "waylode_land_proposals",
            &json!({
                "repo_path": repo_path,
                "action": "decide",
                "candidate_tree_oid": oid,
                "origin": "model",
            }),
        )
        .expect("decide unverified");
        assert_eq!(unverified["decision"]["allowed"], false, "{unverified}");

        let verified = handle_tool_call(
            "waylode_land_proposals",
            &json!({
                "repo_path": repo_path,
                "action": "decide",
                "candidate_tree_oid": oid,
                "verified_tree_oid": oid,
                "origin": "model",
            }),
        )
        .expect("decide verified");
        assert_eq!(verified["decision"]["allowed"], true, "{verified}");

        let held = handle_tool_call(
            "waylode_land_proposals",
            &json!({
                "repo_path": repo_path,
                "action": "decide",
                "candidate_tree_oid": oid,
                "verified_tree_oid": oid,
                "origin": "model",
                "held": true,
            }),
        )
        .expect("decide held");
        assert_eq!(held["decision"]["allowed"], false, "{held}");
    }

    #[test]
    fn waylode_land_proposals_action_land_handles_blocked_and_passing_cases() {
        use crate::engine::land_proposals::{
            create_proposal, CreateProposalRequest, ProposedFileInput,
        };

        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[[step]]\nname = \"check\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
        )
        .unwrap();
        std::fs::write(repo.join("shared.txt"), "line1\nbase\nline3\n").unwrap();
        crate::test_support::git_in(repo, &["add", ".waylode/ci.toml", "shared.txt"]);
        crate::test_support::git_in(repo, &["commit", "-m", "base"]);

        crate::test_support::git_in(repo, &["checkout", "-b", "feat/mcp-land"]);
        std::fs::write(repo.join("shared.txt"), "line1\ntheirs\nline3\n").unwrap();
        crate::test_support::git_in(repo, &["add", "shared.txt"]);
        crate::test_support::git_in(repo, &["commit", "-m", "feat"]);
        let feat_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(repo, &["checkout", "main"]);
        std::fs::write(repo.join("shared.txt"), "line1\nours\nline3\n").unwrap();
        crate::test_support::git_in(repo, &["add", "shared.txt"]);
        crate::test_support::git_in(repo, &["commit", "-m", "main"]);
        let main_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        crate::test_support::trust_repo(repo);

        // Markers in a file nobody can decode, where `git diff --check` is silent.
        std::fs::write(repo.join(".git/info/attributes"), "shared.txt -diff\n").unwrap();
        let unresolved = create_proposal(
            repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: main_oid.clone(),
                source_commit_oid: feat_oid.clone(),
                resolver: "marker-model".to_string(),
                requested_by: "mcp-agent".to_string(),
                files: vec![ProposedFileInput {
                    path: "shared.txt".to_string(),
                    mode: "100644".to_string(),
                    bytes: b"caf\xe9\n<<<<<<< ours\n".to_vec(),
                }],
                expected_old_oid: None,
            },
        )
        .expect("create_proposal");
        let refused = handle_tool_call(
            "waylode_land_proposals",
            &json!({
                "repo_path": repo.to_str().unwrap(),
                "action": "land",
                "ref_name": unresolved.ref_name,
                "target_branch": "main",
                "resolutions": [{ "file_path": "shared.txt", "choice": "accept_proposal" }],
            }),
        );
        assert!(
            format!("{refused:?}").contains("conflict markers"),
            "{refused:?}"
        );
        assert_eq!(
            crate::engine::git_cli::git_text(repo, &["rev-parse", "refs/heads/main"])
                .unwrap()
                .trim(),
            main_oid
        );

        let summary = create_proposal(
            repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: main_oid.clone(),
                source_commit_oid: feat_oid,
                resolver: "mcp-model".to_string(),
                requested_by: "mcp-agent".to_string(),
                files: vec![ProposedFileInput {
                    path: "shared.txt".to_string(),
                    mode: "100644".to_string(),
                    bytes: b"line1\nmerged-by-mcp\nline3\n".to_vec(),
                }],
                expected_old_oid: None,
            },
        )
        .expect("create_proposal");

        let repo_path = repo.to_str().unwrap();

        // 1. Blocked case: held file verdict refuses landing and preserves branch + proposal ref.
        let blocked = handle_tool_call(
            "waylode_land_proposals",
            &json!({
                "repo_path": repo_path,
                "action": "land",
                "ref_name": summary.ref_name,
                "target_branch": "main",
                "expected_proposal_commit_oid": summary.proposal_commit_oid,
                "expected_target_tip_oid": main_oid,
                "resolutions": [{
                    "file_path": "shared.txt",
                    "choice": "accept_proposal",
                    "hold_reason": "dual-model disagreement"
                }],
            }),
        )
        .expect("blocked land returns structured status");
        assert_eq!(blocked["ok"], false, "{blocked}");
        assert_eq!(blocked["decision"]["allowed"], false, "{blocked}");
        assert!(
            blocked["error"]
                .as_str()
                .unwrap_or_default()
                .contains("dual-model disagreement"),
            "{blocked}"
        );
        assert_eq!(
            crate::engine::git_cli::git_text(repo, &["rev-parse", "refs/heads/main"])
                .unwrap()
                .trim(),
            main_oid
        );
        assert!(
            crate::engine::git_cli::git_text(repo, &["rev-parse", "--verify", &summary.ref_name])
                .is_ok(),
            "proposal ref must stay intact when blocked"
        );

        // A tree is only a claim about what the resolutions build: main's own
        // tree is refused with a mismatching choice, and without any choice.
        let main_tree = crate::engine::git_cli::git_text(repo, &["rev-parse", "main^{tree}"])
            .unwrap()
            .trim()
            .to_string();
        for resolutions in [
            json!([{ "file_path": "shared.txt", "choice": "accept_proposal" }]),
            Value::Null,
        ] {
            let mut args = json!({
                "repo_path": repo_path,
                "action": "land",
                "ref_name": summary.ref_name,
                "target_branch": "main",
                "tree_oid": main_tree,
            });
            if !resolutions.is_null() {
                args["resolutions"] = resolutions;
            }
            let refused = handle_tool_call("waylode_land_proposals", &args);
            assert!(refused.is_err(), "{refused:?}");
            assert_eq!(
                crate::engine::git_cli::git_text(repo, &["rev-parse", "refs/heads/main"])
                    .unwrap()
                    .trim(),
                main_oid
            );
        }

        // 2. Passing case: verifies in scratch, passes decide_land, lands via CAS, drops proposal.
        let landed = handle_tool_call(
            "waylode_land_proposals",
            &json!({
                "repo_path": repo_path,
                "action": "land",
                "ref_name": summary.ref_name,
                "target_branch": "main",
                "expected_proposal_commit_oid": summary.proposal_commit_oid,
                "expected_target_tip_oid": main_oid,
                "resolutions": [{
                    "file_path": "shared.txt",
                    "choice": "accept_proposal"
                }],
            }),
        )
        .expect("passing land");
        assert_eq!(landed["ok"], true, "{landed}");
        assert_eq!(landed["decision"]["allowed"], true, "{landed}");
        let landed_oid = landed["landed"]["landed_oid"].as_str().expect("landed_oid");
        assert_eq!(landed["landed"]["green_ref_advanced"], true, "{landed}");
        assert_eq!(landed["landed"]["proposal_dropped"], true, "{landed}");
        assert_eq!(
            crate::engine::git_cli::git_text(repo, &["rev-parse", "refs/heads/main"])
                .unwrap()
                .trim(),
            landed_oid
        );
        assert_eq!(
            crate::engine::git_cli::git_text(repo, &["rev-parse", "refs/gitpulse/green/main"])
                .unwrap()
                .trim(),
            landed_oid
        );
        assert!(
            crate::engine::git_cli::git_text(repo, &["rev-parse", "--verify", &summary.ref_name])
                .is_err(),
            "proposal ref must be dropped after CAS land"
        );
    }

    #[test]
    fn waylode_change_context_respects_include_blast_flag() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        crate::test_support::git_in(dir.path(), &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(dir.path());

        let default_res = handle_tool_call("waylode_change_context", &json!({ "repo_path": root }))
            .expect("default change_context");
        assert!(default_res.get("blast").is_none(), "{default_res}");
        assert!(default_res.get("blast_ok").is_none(), "{default_res}");
        assert!(default_res.get("blast_error").is_none(), "{default_res}");

        let explicit_false = handle_tool_call(
            "waylode_change_context",
            &json!({ "repo_path": root, "include_blast": false }),
        )
        .expect("explicit false change_context");
        assert!(explicit_false.get("blast").is_none(), "{explicit_false}");
        assert!(explicit_false.get("blast_ok").is_none(), "{explicit_false}");

        let with_blast = handle_tool_call(
            "waylode_change_context",
            &json!({ "repo_path": root, "include_blast": true }),
        )
        .expect("include_blast true change_context");
        assert_eq!(with_blast["blast_ok"], json!(false), "{with_blast}");
        assert!(
            with_blast["blast_error"]
                .as_str()
                .is_some_and(|e| !e.is_empty()),
            "{with_blast}"
        );
        assert!(with_blast.get("blast").is_none(), "{with_blast}");
    }

    #[test]
    fn mcp_worktree_merge_batch_defaults_verify_in_scratch_true_and_honors_false_opt_out() {
        let dir = tempfile::tempdir().expect("temp repo");
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        crate::test_support::git_in(repo, &["add", "base.txt"]);
        crate::test_support::git_in(repo, &["commit", "-m", "init"]);
        let base_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(repo, &["branch", "scratch/opt-out", &base_oid]);
        crate::test_support::git_in(
            repo,
            &["checkout", "-q", "-b", "lane/mcp-verify", &base_oid],
        );
        std::fs::write(repo.join("mcp.txt"), "mcp\n").unwrap();
        crate::test_support::git_in(repo, &["add", "mcp.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "mcp feat"]);
        crate::test_support::git_in(repo, &["checkout", "-q", "main"]);
        crate::test_support::trust_repo(repo);
        let repo_path = repo.to_string_lossy().to_string();

        // Omitting verify_in_scratch must default to true and fail closed without CI manifests.
        let default_res = handle_tool_call(
            "waylode_worktree_merge_batch",
            &json!({
                "repo_path": repo_path,
                "target_branch": "main",
                "lanes": [{
                    "branch": "lane/mcp-verify",
                    "squash": true,
                }],
            }),
        )
        .expect("mcp merge batch returns per-lane outcome");
        assert_eq!(
            default_res["outcomes"][0]["status"], "failed",
            "default verify_in_scratch=true must fail closed without CI manifests: {default_res}"
        );
        assert_eq!(
            crate::engine::git_cli::git_text(repo, &["rev-parse", "refs/heads/main"])
                .unwrap()
                .trim(),
            base_oid
        );

        // Explicit verify_in_scratch: false on protected `main` must be rejected.
        let refused_res = handle_tool_call(
            "waylode_worktree_merge_batch",
            &json!({
                "repo_path": repo_path,
                "target_branch": "main",
                "lanes": [{
                    "branch": "lane/mcp-verify",
                    "squash": true,
                    "verify_in_scratch": false,
                }],
            }),
        )
        .expect("refusal returns per-lane outcome");
        assert_eq!(
            refused_res["outcomes"][0]["status"], "rejected",
            "explicit verify_in_scratch=false on protected main must be rejected: {refused_res}"
        );
        assert_eq!(
            crate::engine::git_cli::git_text(repo, &["rev-parse", "refs/heads/main"])
                .unwrap()
                .trim(),
            base_oid
        );

        // Explicit verify_in_scratch: false on a non-protected branch must opt out and land cleanly.
        let opt_out_res = handle_tool_call(
            "waylode_worktree_merge_batch",
            &json!({
                "repo_path": repo_path,
                "target_branch": "scratch/opt-out",
                "lanes": [{
                    "branch": "lane/mcp-verify",
                    "squash": true,
                    "verify_in_scratch": false,
                }],
            }),
        )
        .expect("explicit opt-out on non-protected branch lands");
        assert_eq!(
            opt_out_res["outcomes"][0]["status"], "landed",
            "explicit verify_in_scratch=false on non-protected branch must land: {opt_out_res}"
        );
    }

    #[test]
    fn kickoff_agent_and_terminal_spawn_enforce_preflight_conflict_gate() {
        let repo = crate::test_support::git_repo();
        let repo_path = repo.path().to_str().unwrap();

        // Register an active lane claiming src/main.rs.
        crate::engine::agent_bus::register_or_update_lane(
            repo_path,
            "agent-other",
            "feat/other",
            None,
            &[],
            &["src/main.rs".to_string()],
            &[],
        )
        .unwrap();

        // 1. waylode_kickoff_agent refuses before creating any worktree when force is false.
        let kickoff_refused = handle_tool_call(
            "waylode_kickoff_agent",
            &json!({
                "repo_path": repo_path,
                "from_agent": "claude:lead",
                "to_agent": "codex:worker",
                "task_id": "task-1",
                "branch": "feat/new",
                "claimed_files": ["src/main.rs"],
            }),
        )
        .expect("kickoff preflight refusal returns structured JSON");
        assert_eq!(kickoff_refused["ok"], false, "{kickoff_refused}");
        assert_eq!(kickoff_refused["refused"], true, "{kickoff_refused}");
        assert_eq!(
            kickoff_refused["code"], "preflight_conflict",
            "{kickoff_refused}"
        );
        assert_eq!(
            kickoff_refused["preflight"]["blocked"], true,
            "{kickoff_refused}"
        );
        assert!(
            !repo.path().join(".git").join("worktrees").exists(),
            "kickoff refusal must not create a worktree"
        );

        // 2. waylode_terminal_spawn refuses before orchestrate dispatch when force is false.
        let spawn_refused = handle_tool_call(
            "waylode_terminal_spawn",
            &json!({
                "repo_path": repo_path,
                "claimed_files": ["src/main.rs"],
            }),
        )
        .expect("terminal_spawn preflight refusal returns structured JSON");
        assert_eq!(spawn_refused["ok"], false, "{spawn_refused}");
        assert_eq!(spawn_refused["refused"], true, "{spawn_refused}");
        assert_eq!(
            spawn_refused["code"], "preflight_conflict",
            "{spawn_refused}"
        );
        assert_eq!(
            spawn_refused["preflight"]["blocked"], true,
            "{spawn_refused}"
        );

        // 3. waylode_kickoff_agent with force: true bypasses preflight and creates the worktree.
        let kickoff_forced = handle_tool_call(
            "waylode_kickoff_agent",
            &json!({
                "repo_path": repo_path,
                "from_agent": "claude:lead",
                "to_agent": "codex:worker",
                "task_id": "task-1",
                "branch": "feat/new",
                "claimed_files": ["src/main.rs"],
                "force": true,
            }),
        )
        .expect("kickoff with force=true proceeds");
        assert!(
            kickoff_forced.get("refused").is_none(),
            "forced kickoff must not be refused: {kickoff_forced}"
        );
    }

    /// Kicks `to_agent` off on src/main.rs after that file's claim was moved
    /// from `claude:lead` to `claimant` by the real transfer.
    fn kickoff_after_transfer(to_agent: &str, claimant: &str) -> Value {
        let repo = crate::test_support::git_repo();
        let repo_path = repo.path().to_str().unwrap();
        crate::engine::agent_bus::register_or_update_lane(
            repo_path,
            "claude:lead",
            "feat/lead",
            None,
            &[],
            &["src/main.rs".to_string()],
            &[],
        )
        .unwrap();
        let moved = handle_tool_call(
            "waylode_claim_transfer",
            &json!({
                "repo_path": repo_path,
                "from_peer": "claude:lead",
                "to_peer": claimant,
                "files": ["src/main.rs"],
            }),
        )
        .expect("the claim transfer succeeds");
        assert_eq!(moved["file_claims_updated"], 1, "{moved}");
        handle_tool_call(
            "waylode_kickoff_agent",
            &json!({
                "repo_path": repo_path,
                "from_agent": "claude:lead",
                "to_agent": to_agent,
                "task_id": "task-1",
                "branch": "feat/new",
                "claimed_files": ["src/main.rs"],
            }),
        )
        .expect("the kickoff answers")
    }

    /// The claim moved to the target is for this launch, not against it, with or
    /// without a session id in the target's name.
    #[test]
    fn a_claim_transferred_to_the_kickoff_target_does_not_hold_its_launch() {
        for target in [
            "claude:other",
            "claude:3f2b8c1e-5a4d-4c6b-9e7f-0a1b2c3d4e5f",
        ] {
            let answer = kickoff_after_transfer(target, target);
            assert!(answer.get("refused").is_none(), "{target}: {answer}");
        }
    }

    /// A kickoff that names no files keeps the claims handed to its target, and is still held
    /// by another agent's claim on a file its instructions name.
    #[test]
    fn a_kickoff_that_keeps_claims_is_held_by_a_file_its_instructions_name() {
        let repo = crate::test_support::git_repo();
        let repo_path = repo.path().to_str().unwrap();
        std::fs::create_dir_all(repo.path().join("src")).unwrap();
        for file in ["src/mine.rs", "src/shared.rs"] {
            std::fs::write(repo.path().join(file), "").unwrap();
            crate::test_support::git_in(repo.path(), &["add", file]);
        }
        crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "seed"]);
        for (agent, file) in [
            ("claude:other", "src/mine.rs"),
            ("claude:sibling", "src/shared.rs"),
        ] {
            crate::engine::agent_bus::register_or_update_lane(
                repo_path,
                agent,
                "main",
                None,
                &[],
                &[file.to_string()],
                &[],
            )
            .unwrap();
        }
        let kickoff = |instructions: &str| {
            handle_tool_call(
                "waylode_kickoff_agent",
                &json!({
                    "repo_path": repo_path,
                    "from_agent": "claude:lead",
                    "to_agent": "claude:other",
                    "task_id": "task-1",
                    "branch": "feat/new",
                    "instructions": instructions,
                    "isolate_worktree": false,
                }),
            )
            .expect("the kickoff answers")
        };
        let held = kickoff("Update `src/shared.rs` to handle timeouts");
        assert_eq!(held["code"], "preflight_conflict", "{held}");
        let launched = kickoff("Finish what you were given");
        assert_eq!(launched["ok"], true, "{launched}");
        assert_eq!(
            launched["claim"]["claimed_files"],
            json!(["src/mine.rs"]),
            "{launched}"
        );
    }

    /// Another agent's claim still holds the launch, however alike the names.
    #[test]
    fn a_claim_transferred_to_another_agent_still_holds_the_launch() {
        for claimant in [
            "codex:worker",
            "claude:other-2",
            "claude:othe",
            "codex:other",
            "lane:claude:other",
        ] {
            let answer = kickoff_after_transfer("claude:other", claimant);
            assert_eq!(answer["refused"], true, "{claimant}: {answer}");
            assert_eq!(answer["code"], "preflight_conflict", "{claimant}: {answer}");
        }
    }

    #[test]
    fn mcp_preflight_infers_scope_from_prompt_and_blocks_unscoped_isolated_kickoff() {
        let repo = crate::test_support::git_repo();
        let repo_path = repo.path().to_str().unwrap();
        std::fs::create_dir_all(repo.path().join("src")).unwrap();
        std::fs::write(repo.path().join("src/shared.rs"), "pub fn shared() {}\n").unwrap();
        crate::test_support::git_in(repo.path(), &["add", "src/shared.rs"]);
        crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "seed shared.rs"]);

        crate::engine::agent_bus::register_or_update_lane(
            repo_path,
            "agent-sibling",
            "feat/sibling",
            None,
            &[],
            &["src/shared.rs".to_string()],
            &[],
        )
        .unwrap();

        // 1. waylode_terminal_spawn without claimed_files infers `src/shared.rs` from prompt.
        let inferred_spawn = handle_tool_call(
            "waylode_terminal_spawn",
            &json!({
                "repo_path": repo_path,
                "prompt": "Update `src/shared.rs` to handle timeouts",
                "isolate_worktree": true,
            }),
        )
        .expect("inferred spawn preflight refusal");
        assert_eq!(inferred_spawn["code"], "preflight_conflict");
        assert_eq!(inferred_spawn["preflight"]["blocked"], true);
        assert_eq!(inferred_spawn["preflight"]["scope_source"], "inferred");

        // 2. waylode_kickoff_agent without claimed_files or file mentions hits strict unscoped block.
        let unscoped_kickoff = handle_tool_call(
            "waylode_kickoff_agent",
            &json!({
                "repo_path": repo_path,
                "from_agent": "claude:lead",
                "to_agent": "codex:worker",
                "task_id": "task-unscoped",
                "branch": "feat/unscoped",
                "instructions": "Explore options for improving startup latency.",
            }),
        )
        .expect("unscoped kickoff preflight refusal");
        assert_eq!(unscoped_kickoff["code"], "preflight_conflict");
        assert_eq!(unscoped_kickoff["preflight"]["blocked"], true);
        assert_eq!(unscoped_kickoff["preflight"]["scope_source"], "empty");
        assert!(
            unscoped_kickoff["preflight"]["holding_lanes"]
                .as_array()
                .is_some_and(|lanes| lanes.iter().any(|l| l == "agent-sibling")),
            "expected agent-sibling in holding_lanes: {unscoped_kickoff}"
        );
    }

    #[test]
    fn waylode_pr_triage_is_read_only_enforces_trust_and_returns_triage_report() {
        let listed = tools()
            .into_iter()
            .find(|t| t["name"] == "waylode_pr_triage")
            .expect("waylode_pr_triage is listed in tools/list");
        assert_eq!(listed["annotations"]["readOnlyHint"], json!(true));
        assert_eq!(listed["annotations"]["destructiveHint"], json!(false));

        let repo = crate::test_support::git_repo();
        let repo_path = repo.path().to_str().unwrap();

        let report = handle_tool_call(
            "waylode_pr_triage",
            &json!({
                "repo_path": repo_path,
                "pr_number": 999,
                "base_ref": "main",
                "head_ref": "feat/unfetched",
            }),
        )
        .expect("waylode_pr_triage returns PrTriageReport on trusted repo");
        assert_eq!(report["deterministic_risk"], "unknown", "{report}");
        assert_eq!(report["diff"]["source"], "empty", "{report}");
        assert!(report["collisions"].is_object());
        assert!(report["impact"].is_object());
        assert!(report["advisor"].is_object());
        assert!(report["generated_at"].is_string());

        let with_paths = handle_tool_call(
            "waylode_pr_triage",
            &json!({
                "repo_path": repo_path,
                "paths": ["src/main.rs"],
            }),
        )
        .expect("waylode_pr_triage accepts caller paths");
        assert_eq!(with_paths["diff"]["source"], "pr_paths", "{with_paths}");
        assert_eq!(with_paths["diff"]["file_count"], 1, "{with_paths}");
        assert_eq!(with_paths["deterministic_risk"], "low", "{with_paths}");
    }

    /// Single mode reads an unapproved inert repository; batch discovery walks
    /// every local PR ref and still demands a person's approval. Once the
    /// repository names a program, both modes refuse it. Only Unix can tell that a
    /// repository is inert (`repository_trust::inert`), so elsewhere single mode asks too.
    #[test]
    fn waylode_pr_triage_batch_discovery_requires_approval() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Not `git_in(.., ["init", ..])`, which approves the fixture: this one
        // must stay unapproved, so only its inertness can admit it.
        crate::test_support::git_in(dir.path(), &["--no-pager", "init", "-q", "-b", "main"]);
        let repo_path = dir.path().to_str().unwrap();
        let single = json!({ "repo_path": repo_path, "paths": ["src/main.rs"] });
        let batch = json!({ "repo_path": repo_path, "batch": true });

        let read = handle_tool_call("waylode_pr_triage", &single);
        if cfg!(unix) {
            let read = read.expect("single mode reads an inert repository");
            assert_eq!(read["mode"], "single", "{read}");
        } else {
            let refused = read.expect_err("no repository is inert on this platform");
            assert!(
                refused.contains("REPOSITORY_TRUST_REQUIRED"),
                "single: {refused}"
            );
        }
        let refused = handle_tool_call("waylode_pr_triage", &batch)
            .expect_err("batch discovery refuses an unapproved repository");
        assert!(
            refused.contains("REPOSITORY_TRUST_REQUIRED"),
            "batch: {refused}"
        );

        crate::test_support::name_a_program(dir.path());
        for (mode, args) in [("single", &single), ("batch", &batch)] {
            let refused = handle_tool_call("waylode_pr_triage", args)
                .expect_err("an unapproved repository that names a program is refused");
            assert!(
                refused.contains("REPOSITORY_TRUST_REQUIRED"),
                "{mode}: {refused}"
            );
        }
    }

    #[test]
    fn waylode_set_task_symbols_writes_dc_store_and_fails_cleanly_without_store() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        crate::engine::git_cli::git_global(&["init", repo.to_str().unwrap()]).unwrap();
        crate::test_support::trust_repo(&repo);
        let repo_str = repo.to_str().unwrap();

        // Without .devcouncil/state.sqlite, returns a clear error and does not create a DB.
        let missing = handle_tool_call(
            "waylode_set_task_symbols",
            &json!({
                "repo_path": repo_str,
                "task_id": "TASK-MCP-SYM",
                "planned_symbols": ["auth::verify"]
            }),
        )
        .expect_err("missing dc-store must fail cleanly");
        assert!(
            missing.contains("No initialized DevCouncil store"),
            "unexpected error: {missing}"
        );
        assert!(!crate::tasks::store_path(repo_str).exists());

        // With initialized dc-store, updates planned_symbols and preserves agent_appended_symbols.
        let db = crate::tasks::store_path(repo_str);
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let store = dc_store::Store::open(&db).unwrap();
        crate::tasks::plant_task::plant(
            &store,
            "TASK-MCP-SYM",
            "ready",
            r#"{"planned_files":[{"path":"src/auth.rs","allowed_change":"modify"}]}"#,
        );
        let lease = store
            .acquire(&dc_store::AcquireRequest {
                task_id: "TASK-MCP-SYM".into(),
                owner: "worker-mcp".into(),
                ttl_seconds: Some(60),
                ..Default::default()
            })
            .unwrap();
        store
            .set_agent_appended_symbols("TASK-MCP-SYM", &lease.token, "[]", r#"["worker::keep"]"#)
            .unwrap();
        drop(store);

        let result = handle_tool_call(
            "waylode_set_task_symbols",
            &json!({
                "repo_path": repo_str,
                "task_id": "TASK-MCP-SYM",
                "planned_symbols": ["auth::verify", "session::refresh"]
            }),
        )
        .expect("waylode_set_task_symbols succeeds");
        assert_eq!(result["ok"], true);
        assert_eq!(result["persisted"], true);
        assert_eq!(
            result["planned_symbols"],
            json!(["auth::verify", "session::refresh"])
        );
        assert_eq!(result["agent_appended_symbols"], json!(["worker::keep"]));

        let declared = crate::workbench::intake::declared_symbols(repo_str, "TASK-MCP-SYM");
        assert_eq!(
            declared,
            vec!["auth::verify", "session::refresh", "worker::keep"]
        );
    }

    /// The policy allows adding a file that holds a credential, so the scan of the
    /// staged content is what stops the commit, whichever judged chunk staged it.
    ///
    /// The refused files stay staged, so the test unstages the one with the credential
    /// before it retries. That is current behaviour, not a goal.
    #[cfg(unix)]
    #[test]
    fn worktree_commit_refuses_a_secret_staged_by_a_later_chunk() {
        use std::os::unix::fs::PermissionsExt;

        let serial = crate::harness::sidecar::test_serial();
        let gate_dir = tempfile::tempdir().expect("gate tempdir");
        let log_path = gate_dir.path().join("requests.log");
        let script_path = gate_dir.path().join("fake-manvi");
        let script = format!(
            r#"#!/bin/sh
reply() {{
  id=$(printf '%s' "$1" | sed -n 's/^{{"id":"\([0-9]*\)".*/\1/p')
  printf '{{"id":"%s","ok":true,"result":%s}}\n' "$id" "$2"
}}
IFS= read -r line || exit 1
reply "$line" '{{"protocol":1,"ops":["hello","policy.check.command","policy.check.file"],"posture":"host"}}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> '{}'
  reply "$line" '{{"action":"allow","rule":"","severity":"","reason":"","target":"","task_id":"","demoted":"","degraded":[]}}'
done
"#,
            log_path.display()
        );
        std::fs::write(&script_path, script).expect("write fake manvi");
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700))
            .expect("chmod fake manvi");
        let _binding = crate::harness::sidecar::bind_test_binary(
            &serial,
            script_path.to_string_lossy().into_owned(),
        );

        let repo = crate::test_support::git_repo();
        let git = |args: &[&str]| crate::engine::git_cli::git_text(repo.path(), args).expect("git");
        std::fs::write(repo.path().join("seed.txt"), "seed\n").unwrap();
        git(&["add", "seed.txt"]);
        git(&["commit", "-q", "-m", "seed"]);
        let head_before = git(&["rev-parse", "HEAD"]);

        let secret = format!("ghp_{}", "aB3dE5gH7jK9mN1pQ3sT5vW7yZ9bC1dE3fG5");
        let clean: Vec<String> = (0..199).map(|i| format!("f{i:03}.txt")).collect();
        for name in &clean {
            std::fs::write(repo.path().join(name), "plain\n").unwrap();
        }
        std::fs::write(
            repo.path().join("zz-config.txt"),
            format!("token = {secret}\n"),
        )
        .unwrap();
        let mut paths = clean.clone();
        paths.push("zz-config.txt".into());
        let commit = |paths: &[String]| {
            handle_tool_call(
                "waylode_worktree_commit",
                &json!({
                    "repo_path": repo.path().to_str().unwrap(),
                    "paths": paths,
                    "message": "many files",
                }),
            )
        };

        let err = commit(&paths).expect_err("the staged credential must stop the commit");
        let log = std::fs::read_to_string(&log_path)
            .unwrap_or_else(|e| panic!("no command was judged ({e}): {err}"));
        let adds: Vec<&str> = log.lines().filter(|l| l.contains(":(literal)")).collect();
        assert!(adds.len() > 1, "one judged chunk: {}", adds.len());
        assert!(!adds[0].contains("zz-config.txt"), "in the first chunk");
        assert!(adds[1..].iter().any(|l| l.contains("zz-config.txt")));
        assert!(err.contains("zz-config.txt"), "{err}");
        assert!(!err.contains(&secret), "the refusal repeats the secret");
        assert_eq!(git(&["rev-parse", "HEAD"]), head_before);

        assert!(
            err.contains("still staged") && err.contains("git restore --staged -- <path>"),
            "the refusal must say how to get out: {err}"
        );

        // Leaving the file out is not enough while it is staged.
        let again = commit(&clean).expect_err("the credential is still staged");
        assert!(again.contains("zz-config.txt"), "{again}");
        assert!(!again.contains(&secret), "the refusal repeats the secret");
        assert_eq!(git(&["rev-parse", "HEAD"]), head_before);

        git(&["restore", "--staged", "--", "zz-config.txt"]);
        let ok = commit(&clean).expect("without that file it commits");
        assert_eq!(ok["ok"], true, "{ok}");
        let committed = git(&["show", "--name-only", "--format=", "HEAD"]);
        assert_eq!(committed.lines().count(), clean.len());
        assert!(!committed.contains("zz-config.txt"), "{committed}");
    }

    #[cfg(unix)]
    #[test]
    fn worktree_commit_passes_explicit_paths_through_harness_command_gate() {
        use std::os::unix::fs::PermissionsExt;

        let serial = crate::harness::sidecar::test_serial();
        let gate_dir = tempfile::tempdir().expect("gate tempdir");
        let log_path = gate_dir.path().join("requests.log");
        let script_path = gate_dir.path().join("fake-manvi");
        let script = format!(
            r#"#!/bin/sh
reply() {{
  id=$(printf '%s' "$1" | sed -n 's/^{{"id":"\([0-9]*\)".*/\1/p')
  printf '{{"id":"%s","ok":true,"result":%s}}\n' "$id" "$2"
}}
IFS= read -r line || exit 1
reply "$line" '{{"protocol":1,"ops":["hello","policy.check.command","policy.check.file"],"posture":"host"}}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> '{}'
  case "$line" in
    *restricted.txt*)
      reply "$line" '{{"action":"deny","rule":"path.restricted","severity":"hard","reason":"restricted.txt is blocked by policy","target":"","task_id":"","demoted":"","degraded":[]}}'
      ;;
    *)
      reply "$line" '{{"action":"allow","rule":"","severity":"","reason":"","target":"","task_id":"","demoted":"","degraded":[]}}'
      ;;
  esac
done
"#,
            log_path.display()
        );
        std::fs::write(&script_path, script).expect("write fake manvi");
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700))
            .expect("chmod fake manvi");
        let _binding = crate::harness::sidecar::bind_test_binary(
            &serial,
            script_path.to_string_lossy().into_owned(),
        );

        let repo = crate::test_support::git_repo();
        let repo_path = repo.path().to_str().unwrap();
        std::fs::write(repo.path().join("seed.txt"), "seed\n").unwrap();
        crate::engine::git_cli::git_text(repo.path(), &["add", "seed.txt"]).expect("add seed");
        crate::engine::git_cli::git_text(repo.path(), &["commit", "-m", "initial seed"])
            .expect("commit seed");
        std::fs::write(repo.path().join("restricted.txt"), "blocked\n").unwrap();
        std::fs::write(repo.path().join("allowed.txt"), "permitted\n").unwrap();

        let head_before = crate::engine::git_cli::git_text(repo.path(), &["rev-parse", "HEAD"])
            .expect("rev-parse HEAD before")
            .trim()
            .to_string();

        // 1. Single restricted path must be denied before staging or committing.
        let err = handle_tool_call(
            "waylode_worktree_commit",
            &json!({
                "repo_path": repo_path,
                "paths": ["restricted.txt"],
                "message": "commit restricted marker",
            }),
        )
        .expect_err("policy gate must deny staging restricted.txt");
        assert!(
            err.contains("restricted.txt is blocked by policy"),
            "expected policy denial reason, got: {err}"
        );

        let log = std::fs::read_to_string(&log_path).expect("read sidecar request log");
        assert!(
            log.lines().any(|line| {
                line.contains("policy.check.command") && line.contains("restricted.txt")
            }),
            "expected policy.check.command containing restricted.txt in log:\n{log}"
        );

        let staged_after_single =
            crate::engine::git_cli::git_text(repo.path(), &["diff", "--cached", "--name-only"])
                .expect("diff cached");
        assert!(
            staged_after_single.trim().is_empty(),
            "nothing should be staged after denial: {staged_after_single:?}"
        );
        let head_after_single =
            crate::engine::git_cli::git_text(repo.path(), &["rev-parse", "HEAD"])
                .expect("rev-parse HEAD after single")
                .trim()
                .to_string();
        assert_eq!(head_after_single, head_before, "HEAD must not advance");

        // 2. Mixed batch must fail closed without staging or committing allowed.txt.
        let mixed_err = handle_tool_call(
            "waylode_worktree_commit",
            &json!({
                "repo_path": repo_path,
                "paths": ["allowed.txt", "restricted.txt"],
                "message": "commit mixed batch",
            }),
        )
        .expect_err("mixed batch containing restricted.txt must fail closed");
        assert!(
            mixed_err.contains("restricted.txt is blocked by policy"),
            "expected policy denial reason for mixed batch, got: {mixed_err}"
        );

        let staged_after_mixed =
            crate::engine::git_cli::git_text(repo.path(), &["diff", "--cached", "--name-only"])
                .expect("diff cached after mixed");
        assert!(
            staged_after_mixed.trim().is_empty(),
            "mixed batch denial must not stage allowed.txt: {staged_after_mixed:?}"
        );
        let head_after_mixed =
            crate::engine::git_cli::git_text(repo.path(), &["rev-parse", "HEAD"])
                .expect("rev-parse HEAD after mixed")
                .trim()
                .to_string();
        assert_eq!(head_after_mixed, head_before, "HEAD must not advance");

        // 3. Allowed path alone still stages and commits cleanly.
        let ok = handle_tool_call(
            "waylode_worktree_commit",
            &json!({
                "repo_path": repo_path,
                "paths": ["allowed.txt"],
                "message": "commit allowed marker",
            }),
        )
        .expect("allowed path should commit");
        assert_eq!(ok["ok"], true, "{ok}");
        let committed_files = crate::engine::git_cli::git_text(
            repo.path(),
            &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"],
        )
        .expect("diff-tree HEAD");
        assert!(
            committed_files.lines().any(|l| l.trim() == "allowed.txt"),
            "expected allowed.txt in HEAD: {committed_files:?}"
        );
        assert!(
            !committed_files
                .lines()
                .any(|l| l.trim() == "restricted.txt"),
            "restricted.txt must not be in HEAD: {committed_files:?}"
        );
    }
}

#[cfg(test)]
mod ledger_honesty_tests;

#[cfg(test)]
mod adv_l5_tests;

#[cfg(test)]
mod ledger_wire_golden_tests;

#[cfg(test)]
mod ledger_wire_adv_tests;

#[cfg(test)]
mod ledger_brief_adv_tests;

#[cfg(test)]
mod a2a_tests;

#[cfg(test)]
mod orchestrate_identity_tests;
