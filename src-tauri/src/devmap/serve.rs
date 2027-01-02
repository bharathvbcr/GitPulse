// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Talk to `devmap serve`, the kernel's own index daemon.
//!
//! ## Why this exists
//!
//! GitPulse's live gate is a poll loop: a watcher event debounces, then
//! `devmap status --json` is spawned to ask whether the store is stale, then
//! `devmap build` is spawned if it is. Three processes per burst of edits, and
//! the index is only ever as fresh as the last time something asked.
//!
//! `devmap serve` does that job properly. It watches the tree itself, enqueues
//! the paths that changed, and a drain loop inside the daemon rebuilds and
//! persists a new generation. Where a daemon is serving, the poll loop is not
//! merely redundant — it is a *second writer*. Both take the same
//! `<db>.writer.lock`, so a GitPulse build launched while the daemon is
//! draining waits on the lock rather than doing anything useful.
//!
//! ## What this module does and does not replace
//!
//! It stands the gate down from *incremental* rebuilds while a daemon is
//! confirmed live. It deliberately does not stand down the rest, because the
//! daemon's `status` reply is not the CLI's:
//!
//! * it carries `is_fresh`, `degraded_reason` and generation counts, but **not**
//!   `schema_outdated`, `rebuild_required` or `schema_relation` — so schema
//!   migration decisions must still come from `devmap status --json`, or the
//!   gate would be blind to exactly the state it was recently taught to see;
//! * it persists *generations to the store*, not the consumer artifacts. There
//!   is a separate `devmap manifest` for `repo_map.json` and `code_graph.json`,
//!   so a missing artifact still needs `build --manifest` from here.
//!
//! ## Protocol
//!
//! One request per connection, JSON-lines: write one object and a newline,
//! read one object and a newline, server closes. No handshake — `version` is a
//! field on every request, and a mismatch comes back as an error envelope
//! rather than a distinct code. The endpoint is a unix socket whose path the
//! binary itself computes; this module asks for it with
//! `serve --print-socket-path` rather than re-deriving the hash, because the
//! kernel warns that two implementations of that formula which disagree each
//! start a daemon against the same store, and neither side can see it.

use super::cli::resolve_binary;
use crate::engine::git_cli::validate_repo;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// The protocol version every request carries. The daemon rejects anything
/// else outright, so a bump here is a wire break, not a negotiation.
const PROTOCOL_VERSION: u32 = 1;

/// The smallest request that proves a daemon is answering.
///
/// This and the two budgets below are read only by the `#[cfg(unix)]`
/// `probe_socket`; the `not(unix)` arm reports that the daemon speaks a named
/// pipe here and connects to nothing. Ungated, each one is dead code on
/// Windows, which `-D warnings` promotes to an error.
#[cfg(unix)]
const STATUS_FRAME: &str = "{\"version\":1,\"cmd\":\"status\"}\n";

/// How long to wait for that answer. The daemon's own per-read budget is 5s;
/// a kernel that cannot answer `status` inside this is not usefully serving
/// this repository right now, and is reported as unconfirmed rather than dead.
#[cfg(unix)]
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// A status envelope is a few hundred bytes. This is a ceiling on a reply from
/// a process we do not control, not a size we expect to approach.
#[cfg(unix)]
const MAX_REPLY_BYTES: usize = 256 * 1024;

/// Resolving the socket path opens nothing and creates nothing, so it gets a
/// far tighter budget than a command that does real work.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);

/// Upper wall-clock bound for one `merge_queue_plan` daemon request.
pub const MERGE_QUEUE_PLAN_MAX_TIMEOUT: Duration = Duration::from_secs(30);

/// Hard ceiling on a single `merge_queue_plan` reply frame from the daemon.
/// Matches `STDOUT_CAP` (8 MiB): a 32-target conflict matrix can exceed the
/// 256 KiB status-envelope ceiling.
#[cfg(unix)]
const MERGE_QUEUE_PLAN_MAX_REPLY_BYTES: usize = 8 * 1024 * 1024;

/// Parameters for delegating merge-queue planning to `devmap serve` or `devmap` CLI.
#[derive(Debug, Clone)]
pub struct MergeQueuePlanRequest {
    pub targets: Vec<String>,
    pub base_ref: Option<String>,
    pub limit: Option<usize>,
    pub max_targets: Option<usize>,
    pub include_merge_tree: bool,
    pub external_conflicts: Vec<devmap_query::ExternalConflictPair>,
    pub hot_files: BTreeMap<String, Vec<String>>,
    pub budget_ms: Option<u64>,
}

impl Default for MergeQueuePlanRequest {
    fn default() -> Self {
        Self {
            targets: Vec::new(),
            base_ref: None,
            limit: None,
            max_targets: None,
            include_merge_tree: true,
            external_conflicts: Vec::new(),
            hot_files: BTreeMap::new(),
            budget_ms: None,
        }
    }
}

/// A relative name is looked up in `repo` and never in the directory this
/// process was started in: a folder there says nothing about a branch here.
fn is_unconfined_merge_queue_path(repo: &Path, trimmed: &str) -> bool {
    if Path::new(trimmed).is_absolute()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with(".\\")
        || trimmed.starts_with("..\\")
        || trimmed.starts_with('~')
        || trimmed.contains("..")
        || trimmed.contains('\\')
    {
        return true;
    }
    let joined = repo.join(trimmed);
    if let Ok(meta) = std::fs::symlink_metadata(&joined) {
        if meta.file_type().is_symlink() {
            return true;
        }
        if meta.is_dir() && std::fs::symlink_metadata(joined.join(".git")).is_ok() {
            return true;
        }
    }
    false
}

/// Validates a single merge-queue target against `repo`:
/// - Returns `Ok(true)` when `target` resolves to `repo` or a registered
///   linked worktree of `repo` via [`crate::repository_trust::resolve_registered_worktree`].
/// - Rejects unconfined external directories, sibling repositories, parent
///   directories, external symlinks, symlinked `.git` entries, and forged
///   `.git` files before any delegation to `devmap serve` or the `devmap` CLI.
/// - Returns `Ok(false)` when `target` passes Git ref validation via
///   [`crate::engine::git_writer::validate_ref_name`].
pub(crate) fn validate_merge_queue_target(repo: &Path, target: &str) -> Result<bool, CommandError> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("merge-queue planning target must not be empty".into());
    }
    if trimmed.contains('\0') {
        return Err("merge-queue planning target must not contain NUL bytes".into());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("merge-queue planning target must not contain control characters".into());
    }
    if crate::repository_trust::resolve_registered_worktree(repo, trimmed).is_some() {
        return Ok(true);
    }
    if is_unconfined_merge_queue_path(repo, trimmed) {
        return Err(
            "merge-queue planning target is outside the repository's registered worktrees".into(),
        );
    }
    crate::engine::git_writer::validate_ref_name(trimmed)?;
    Ok(false)
}

/// Validates merge-queue request arguments against `repo`, enforcing registered
/// worktree confinement for path targets and Git ref validation for revision
/// targets before delegating to `devmap serve` or the `devmap` CLI.
pub(crate) fn validate_merge_queue_plan_request_for_repo(
    repo: &Path,
    req: &MergeQueuePlanRequest,
) -> Result<(), CommandError> {
    validate_merge_queue_plan_request(req)?;
    for target in &req.targets {
        validate_merge_queue_target(repo, target)?;
    }
    Ok(())
}

/// Validates merge-queue request arguments before passing them to `devmap serve`
/// or the `devmap` CLI so git-safe ref and argument boundaries are preserved.
pub(super) fn validate_merge_queue_plan_request(
    req: &MergeQueuePlanRequest,
) -> Result<(), CommandError> {
    if req.targets.is_empty() {
        return Err("At least one target is required for merge-queue planning".into());
    }
    if req.targets.len() > 32 {
        return Err("At most 32 targets may be planned at once".into());
    }
    for target in &req.targets {
        if target.trim().is_empty() {
            return Err("merge-queue planning target must not be empty".into());
        }
        if target.contains('\0') {
            return Err("merge-queue planning target must not contain NUL bytes".into());
        }
    }
    if let Some(base_ref) = req.base_ref.as_deref() {
        let trimmed = base_ref.trim();
        if trimmed.is_empty() {
            return Err("merge-queue planning base_ref must not be empty".into());
        }
        crate::engine::git_writer::validate_ref_name(trimmed)?;
    }
    Ok(())
}

/// Whether a daemon is serving one repository, and what it said.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonState {
    /// A daemon answered a `status` request on this repository's endpoint.
    pub serving: bool,
    /// The endpoint, when it could be resolved — useful in a bug report even
    /// when nothing is listening on it.
    pub socket: Option<String>,
    /// Why `serving` is false. Always set when it is false, never when true:
    /// "no daemon" and "could not ask" must not render alike.
    pub reason: Option<String>,
    /// Paths the daemon has queued and not yet folded into a generation. A
    /// non-zero count means the index is behind the tree *and* something is
    /// already working on it.
    pub pending: Option<u64>,
}

impl DaemonState {
    fn absent(socket: Option<String>, reason: impl Into<String>) -> Self {
        Self {
            serving: false,
            socket,
            reason: Some(reason.into()),
            pending: None,
        }
    }
}

/// Endpoints already resolved, by canonical repository root.
///
/// The path is a pure function of that root and the temp directory, so it
/// cannot change under a running process. Caching it is not a micro-optimism:
/// the whole point of the probe is to replace a process spawn with a socket
/// round trip, and paying a spawn to *find* the socket would give most of that
/// back. Measured at ~14ms per resolve against this host's binary.
static SOCKETS: std::sync::LazyLock<std::sync::Mutex<HashMap<PathBuf, String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// Test seam: an endpoint answered without asking the binary, and a count of how
/// many times the uncached resolution actually ran.
///
/// [`socket_path`]'s contract is that it asks *once* per repository. Proving that
/// by counting a stub's invocations also made the assertion depend on that stub
/// reaching `main` inside [`RESOLVE_TIMEOUT`]: when it did not, the first resolve
/// failed, `socket_path` returned an error, and the test failed having learned
/// nothing about the cache it exists to check. The question worth asking is "how
/// many times did the uncached path run", so it is counted here and the process
/// is dropped. Installed only through [`bind_test_endpoint`], which owns the
/// serial that makes the override exclusive.
// The only caller is a `#[cfg(unix)]` test. Leaving these as `#[cfg(test)]`
// makes them dead on Windows, and clippy `-D warnings` fails that CI leg.
#[cfg(all(test, unix))]
static TEST_ENDPOINT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// [`TEST_ENDPOINT`] for the Land Queue's threads. A slot of its own, because
/// the two bindings take different locks: sharing one, each overwrote and
/// cleared the other's endpoint in a test running alongside.
#[cfg(all(test, unix))]
static TEST_WORKER_ENDPOINT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[cfg(all(test, unix))]
thread_local! {
    /// Set on a thread that holds a [`TestEndpointOverrideGuard`]: a test may
    /// call the planner itself as well as through the queue.
    static HOLDS_WORKER_ENDPOINT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };

    /// Per thread, so a probe another test makes meanwhile is not counted.
    static TEST_ENDPOINT_RESOLVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times the uncached resolution has run on this thread since it took
/// the binding.
#[cfg(all(test, unix))]
pub(crate) fn test_endpoint_resolves() -> usize {
    TEST_ENDPOINT_RESOLVES.get()
}

/// Whether [`TEST_WORKER_ENDPOINT`], and not [`TEST_ENDPOINT`], applies to the
/// calling thread.
#[cfg(all(test, unix))]
fn uses_worker_endpoint() -> bool {
    HOLDS_WORKER_ENDPOINT.get() || super::cli::on_land_queue_thread()
}

/// The override that applies to the calling thread.
#[cfg(all(test, unix))]
fn test_endpoint() -> Option<String> {
    let slot = if uses_worker_endpoint() {
        &TEST_WORKER_ENDPOINT
    } else {
        &TEST_ENDPOINT
    };
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

#[cfg(all(test, unix))]
pub(crate) struct TestEndpointBinding(
    /// Held, never read: the serial's whole job is to be released on drop.
    #[allow(dead_code)]
    crate::test_support::env::EnvGuard,
);

#[cfg(all(test, unix))]
impl Drop for TestEndpointBinding {
    fn drop(&mut self) {
        *TEST_ENDPOINT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        clear_socket_cache();
    }
}

/// Answer every uncached endpoint resolution with `endpoint`, counting each one,
/// until the returned binding is dropped. The cache is cleared at both ends,
/// under the serial, so one binding cannot clear it during another.
#[cfg(all(test, unix))]
pub(crate) fn bind_test_endpoint(endpoint: impl Into<String>) -> TestEndpointBinding {
    let serial = crate::test_support::env::env_serial();
    TEST_ENDPOINT_RESOLVES.set(0);
    clear_socket_cache();
    *TEST_ENDPOINT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(endpoint.into());
    TestEndpointBinding(serial)
}

/// Guard that installs a test `devmap serve` socket override without holding
/// `env_serial()`, for tests that dispatch to background worker threads (such
/// as the Land Queue worker).
#[cfg(all(test, unix))]
pub(crate) struct TestEndpointOverrideGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(all(test, unix))]
impl Drop for TestEndpointOverrideGuard {
    fn drop(&mut self) {
        *TEST_WORKER_ENDPOINT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        HOLDS_WORKER_ENDPOINT.set(false);
    }
}

/// A test that also binds [`super::cli::bind_test_binary_for_worker`] takes this
/// one first, as every test that binds both does.
#[cfg(all(test, unix))]
pub(crate) fn bind_test_endpoint_for_worker(
    endpoint: impl Into<String>,
) -> TestEndpointOverrideGuard {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let lock = LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *TEST_WORKER_ENDPOINT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(endpoint.into());
    HOLDS_WORKER_ENDPOINT.set(true);
    TestEndpointOverrideGuard { _lock: lock }
}

/// Ask the binary where this repository's endpoint is.
///
/// `--print-socket-path` is documented to return before opening a store or
/// creating any file, which is what makes it safe to call on a path that has
/// never been indexed.
pub fn socket_path(repo: &Path) -> Result<String, CommandError> {
    // Ahead of the cache and never in it, so this binding has nothing to clear.
    #[cfg(all(test, unix))]
    if uses_worker_endpoint() {
        if let Some(canned) = test_endpoint() {
            return Ok(canned);
        }
    }
    if let Some(hit) = SOCKETS
        .lock()
        .ok()
        .and_then(|cache| cache.get(repo).cloned())
    {
        return Ok(hit);
    }
    let resolved = resolve_socket_path_uncached(repo)?;
    if let Ok(mut cache) = SOCKETS.lock() {
        cache.insert(repo.to_path_buf(), resolved.clone());
    }
    Ok(resolved)
}

/// Forget every cached endpoint. Only the tests need this — a running app
/// cannot change either input. Its callers bind a unix socket path and are
/// `#[cfg(unix)]`, so off unix this is dead and `-D warnings` says so.
#[cfg(all(test, unix))]
fn clear_socket_cache() {
    if let Ok(mut cache) = SOCKETS.lock() {
        cache.clear();
    }
}

fn resolve_socket_path_uncached(repo: &Path) -> Result<String, CommandError> {
    #[cfg(all(test, unix))]
    {
        if let Some(canned) = test_endpoint() {
            TEST_ENDPOINT_RESOLVES.set(TEST_ENDPOINT_RESOLVES.get() + 1);
            return Ok(canned);
        }
    }
    let binary = resolve_binary()?;
    let run = super::cli::run_devmap_public(
        &binary,
        repo,
        &[
            "serve",
            "--print-socket-path",
            "--root",
            &repo.to_string_lossy(),
        ],
        RESOLVE_TIMEOUT,
    )?;
    let path = String::from_utf8_lossy(&run.stdout).trim().to_string();
    if path.is_empty() {
        return Err(format!(
            "devmap serve --print-socket-path printed nothing (exit {:?})",
            run.status_code
        )
        .into());
    }
    Ok(path)
}

/// Connect, send one `status`, and read the envelope back.
///
/// Unix only, and honestly so: the daemon speaks a named pipe on Windows, and
/// a pipe client written here could be neither compiled nor exercised from this
/// host. Reporting "not supported on this platform" is the truthful answer; a
/// silent `serving: false` would make Windows look like a machine that simply
/// never has a daemon, which is a different claim.
#[cfg(unix)]
fn probe_socket(socket: &str) -> DaemonState {
    use crate::deadline::DeadlineStream;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    let owned = Some(socket.to_string());
    if !Path::new(socket).exists() {
        return DaemonState::absent(
            owned,
            "no daemon is listening on this repository's endpoint",
        );
    }
    let stream = match UnixStream::connect(socket) {
        Ok(stream) => stream,
        // A socket file with nothing behind it is the normal residue of a
        // daemon that exited; it is an absence, not a fault.
        Err(e) => return DaemonState::absent(owned, format!("cannot connect: {e}")),
    };
    // One deadline for the whole probe: the read loop below stops only on a
    // newline, EOF or the reply cap, so a per-read timeout lets a daemon that
    // answers a byte at a time keep this thread for as long as it likes.
    let mut stream = DeadlineStream::new(stream, std::time::Instant::now() + PROBE_TIMEOUT);
    if let Err(e) = stream.write_all(STATUS_FRAME.as_bytes()) {
        return DaemonState::absent(owned, format!("cannot send a status request: {e}"));
    }
    // The server answers one frame and shuts its write side, so a bounded
    // read-to-end terminates on its own.
    let mut reply = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                reply.extend_from_slice(&buf[..n]);
                if reply.len() > MAX_REPLY_BYTES {
                    return DaemonState::absent(owned, "the daemon's reply exceeded its cap");
                }
                if reply.contains(&b'\n') {
                    break;
                }
            }
            Err(e) => return DaemonState::absent(owned, format!("cannot read the reply: {e}")),
        }
    }
    interpret_reply(&reply, owned)
}

#[cfg(not(unix))]
fn probe_socket(socket: &str) -> DaemonState {
    DaemonState::absent(
        Some(socket.to_string()),
        "querying the devmap daemon is not supported on this platform yet; \
         it speaks a named pipe here and Waylode has no client for it",
    )
}

/// Read one envelope.
///
/// Separated from the socket so the wire contract is testable without a
/// daemon: every shape below is one the kernel can actually produce.
pub fn interpret_reply(reply: &[u8], socket: Option<String>) -> DaemonState {
    let line = match std::str::from_utf8(reply) {
        Ok(text) => text.trim(),
        Err(_) => return DaemonState::absent(socket, "the daemon replied with invalid UTF-8"),
    };
    if line.is_empty() {
        return DaemonState::absent(socket, "the daemon closed without replying");
    }
    let value: serde_json::Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(e) => return DaemonState::absent(socket, format!("unreadable reply: {e}")),
    };
    // A version the daemon refuses comes back as an ordinary error envelope,
    // so the mismatch has to be recognized by reading `protocol_version` — not
    // by waiting for a code that does not exist.
    if let Some(version) = value
        .get("protocol_version")
        .and_then(serde_json::Value::as_u64)
    {
        if version != u64::from(PROTOCOL_VERSION) {
            return DaemonState::absent(
                socket,
                format!(
                    "the daemon speaks protocol {version}; this build speaks {PROTOCOL_VERSION}"
                ),
            );
        }
    }
    if value.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        let message = value
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("the daemon refused the request");
        return DaemonState::absent(socket, message.to_string());
    }
    DaemonState {
        serving: true,
        socket,
        reason: None,
        pending: value
            .get("result")
            .and_then(|result| result.get("pending_count"))
            .and_then(serde_json::Value::as_u64),
    }
}

/// MCP protocol revision spoken by `devmap mcp` over stdio.
const MCP_PROTOCOL_VERSION: &str = "2025-11-25";

/// Hard ceiling on stdout bytes captured from a single `devmap mcp` delegation call.
const MCP_MAX_STDOUT_BYTES: usize = 8 * 1024 * 1024;

/// JSON-RPC request ID used for the `tools/call` frame in one-shot MCP delegation.
const MCP_TOOL_CALL_ID: u64 = 2;

/// Idle time after which an unused pooled `devmap mcp` client is evicted and reaped.
const MCP_POOL_IDLE_TTL: Duration = Duration::from_secs(120);

/// Maximum number of concurrent pooled `devmap mcp` clients across repositories.
const MCP_POOL_MAX_CLIENTS: usize = 8;

/// Pool key: canonical repository root plus resolved `devmap` binary path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct McpPoolKey {
    repo_root: PathBuf,
    binary_path: String,
}

enum StdoutFrame {
    Line(Vec<u8>),
    Eof,
    CapExceeded,
    IoError(String),
}

enum McpCallFailure {
    /// Broken pipe or immediate EOF on a warm client: safe to respawn once.
    TransportRetryable(CommandError),
    /// Timeout, cap exceeded, or framing/ID desync: kill & evict client without retrying.
    Poisoned(CommandError),
    /// Well-framed JSON-RPC or MCP tool error: client framing remains healthy.
    ToolError(CommandError),
}

impl McpCallFailure {
    fn into_error(self) -> CommandError {
        match self {
            Self::TransportRetryable(e) | Self::Poisoned(e) | Self::ToolError(e) => e,
        }
    }
}

fn read_line_bounded<R: std::io::BufRead>(reader: &mut R, max_bytes: usize) -> StdoutFrame {
    let mut out = Vec::new();
    loop {
        let buf = match reader.fill_buf() {
            Ok(b) => b,
            Err(e) => {
                return StdoutFrame::IoError(format!("failed reading devmap mcp stdout: {e}"))
            }
        };
        if buf.is_empty() {
            if out.is_empty() {
                return StdoutFrame::Eof;
            }
            return StdoutFrame::Line(out);
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if out.len() + take > max_bytes {
                reader.consume(take);
                return StdoutFrame::CapExceeded;
            }
            out.extend_from_slice(&buf[..take]);
            reader.consume(take);
            return StdoutFrame::Line(out);
        }
        let n = buf.len();
        if out.len() + n > max_bytes {
            reader.consume(n);
            return StdoutFrame::CapExceeded;
        }
        out.extend_from_slice(buf);
        reader.consume(n);
    }
}

fn parse_mcp_tool_call_value(msg: &serde_json::Value) -> Result<serde_json::Value, McpCallFailure> {
    if let Some(err) = msg.get("error") {
        let detail = err
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown JSON-RPC error");
        return Err(McpCallFailure::ToolError(
            format!("devmap-serve MCP error: {detail}").into(),
        ));
    }
    let result = msg.get("result").ok_or_else(|| {
        McpCallFailure::Poisoned(CommandError::from(
            "devmap-serve MCP response missing result",
        ))
    })?;
    if result
        .get("isError")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
    {
        let detail = result
            .get("content")
            .and_then(serde_json::Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|item| item.get("text"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("MCP tool returned isError=true");
        return Err(McpCallFailure::ToolError(
            format!("devmap-serve MCP tool error: {detail}").into(),
        ));
    }
    if let Some(structured) = result.get("structuredContent") {
        if !structured.is_null() {
            return Ok(structured.clone());
        }
    }
    if let Some(text_payload) = result
        .get("content")
        .and_then(serde_json::Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("text"))
        .and_then(serde_json::Value::as_str)
    {
        let parsed: serde_json::Value = serde_json::from_str(text_payload).map_err(|e| {
            McpCallFailure::ToolError(CommandError::from(format!(
                "devmap-serve MCP text content is not valid JSON: {e}"
            )))
        })?;
        return Ok(parsed);
    }
    Err(McpCallFailure::ToolError(
        "devmap-serve MCP response contained neither structuredContent nor JSON content".into(),
    ))
}

struct PooledMcpClient {
    child: std::process::Child,
    registration: crate::procguard::Registration,
    stdin: Option<std::process::ChildStdin>,
    stdout_rx: std::sync::mpsc::Receiver<StdoutFrame>,
    next_id: u64,
}

impl Drop for PooledMcpClient {
    fn drop(&mut self) {
        let _ = self.stdin.take();
        let _ = self
            .registration
            .stop_and_reap(&mut self.child, Duration::ZERO);
    }
}

impl PooledMcpClient {
    fn spawn(repo_root: &Path, binary_path: &str, timeout: Duration) -> Result<Self, CommandError> {
        use std::io::{BufReader, Write};
        use std::process::Stdio;

        let mut cmd = super::cli::devmap_command(binary_path);
        cmd.current_dir(repo_root)
            .args([
                "--root",
                &repo_root.to_string_lossy(),
                "mcp",
                "--tools",
                "all",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let (mut child, registration) =
            crate::procguard::spawn(&mut cmd, "devmap mcp", crate::procguard::Ownership::Owned)
                .map_err(|e| CommandError::from(format!("failed to spawn devmap mcp: {e}")))?;

        let stdin = match child.stdin.take() {
            Some(s) => s,
            None => {
                let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
                return Err(CommandError::from("devmap mcp stdin pipe unavailable"));
            }
        };
        let stdout_pipe = match child.stdout.take() {
            Some(s) => s,
            None => {
                drop(stdin);
                let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
                return Err(CommandError::from("devmap mcp stdout pipe unavailable"));
            }
        };

        let (tx, stdout_rx) = std::sync::mpsc::channel::<StdoutFrame>();
        let reading =
            crate::supervisor::spawn_one_of_many("devmap-mcp-stdout", "devmap mcp", move || {
                let mut reader = BufReader::new(stdout_pipe);
                loop {
                    let frame = read_line_bounded(&mut reader, MCP_MAX_STDOUT_BYTES);
                    let done = !matches!(frame, StdoutFrame::Line(_));
                    if tx.send(frame).is_err() || done {
                        break;
                    }
                }
            });
        if let Err(e) = reading {
            drop(stdin);
            let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
            return Err(format!("devmap mcp output could not be read: {e}").into());
        }

        let mut client = Self {
            child,
            registration,
            stdin: Some(stdin),
            stdout_rx,
            next_id: MCP_TOOL_CALL_ID,
        };

        // Perform the one-time `initialize` -> `notifications/initialized` handshake.
        let init = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {
                    "name": "waylode",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }
        });
        let initialized = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {}
        });

        let init_frame = encode_mcp_frame(&init)?;
        let initialized_frame = encode_mcp_frame(&initialized)?;

        {
            let stdin = client
                .stdin
                .as_mut()
                .ok_or_else(|| CommandError::from("devmap mcp stdin pipe unavailable"))?;
            stdin
                .write_all(&init_frame)
                .and_then(|()| stdin.flush())
                .map_err(|e| {
                    CommandError::from(format!("failed to write devmap mcp initialize: {e}"))
                })?;
        }

        let effective_timeout = timeout.max(Duration::from_millis(50));
        let init_reply = client
            .read_response_for_id(1, "initialize", effective_timeout)
            .map_err(McpCallFailure::into_error)?;
        if let Some(err) = init_reply.get("error") {
            let detail = err
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown JSON-RPC error");
            return Err(format!("devmap-serve MCP initialize error: {detail}").into());
        }

        {
            let stdin = client
                .stdin
                .as_mut()
                .ok_or_else(|| CommandError::from("devmap mcp stdin pipe unavailable"))?;
            stdin
                .write_all(&initialized_frame)
                .and_then(|()| stdin.flush())
                .map_err(|e| {
                    CommandError::from(format!(
                        "failed to write devmap mcp notifications/initialized: {e}"
                    ))
                })?;
        }

        Ok(client)
    }

    fn call_tool(
        &mut self,
        tool_name: &str,
        arguments: &serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, McpCallFailure> {
        use std::io::Write;

        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);

        let call = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": arguments,
            }
        });
        let frame = encode_mcp_frame(&call).map_err(McpCallFailure::ToolError)?;

        let stdin = self.stdin.as_mut().ok_or_else(|| {
            McpCallFailure::TransportRetryable(CommandError::from(
                "devmap mcp stdin pipe unavailable",
            ))
        })?;
        if let Err(e) = stdin.write_all(&frame).and_then(|()| stdin.flush()) {
            return Err(McpCallFailure::TransportRetryable(CommandError::from(
                format!("failed to write to devmap mcp stdin: {e}"),
            )));
        }

        let effective_timeout = timeout.max(Duration::from_millis(50));
        let msg = self.read_response_for_id(id, tool_name, effective_timeout)?;
        parse_mcp_tool_call_value(&msg)
    }

    fn read_response_for_id(
        &self,
        expected_id: u64,
        label: &str,
        timeout: Duration,
    ) -> Result<serde_json::Value, McpCallFailure> {
        let deadline = Instant::now() + timeout;
        let mut total_bytes: usize = 0;
        let mut lines_read: usize = 0;

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(McpCallFailure::Poisoned(
                    format!(
                        "devmap mcp call '{label}' timed out after {}ms",
                        timeout.as_millis()
                    )
                    .into(),
                ));
            }

            let frame = match self.stdout_rx.recv_timeout(remaining) {
                Ok(frame) => frame,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    return Err(McpCallFailure::Poisoned(
                        format!(
                            "devmap mcp call '{label}' timed out after {}ms",
                            timeout.as_millis()
                        )
                        .into(),
                    ));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => StdoutFrame::Eof,
            };

            match frame {
                StdoutFrame::Eof => {
                    let err = CommandError::from(format!(
                        "devmap-serve MCP closed without a response for request id {expected_id}"
                    ));
                    if lines_read == 0 {
                        return Err(McpCallFailure::TransportRetryable(err));
                    }
                    return Err(McpCallFailure::Poisoned(err));
                }
                StdoutFrame::CapExceeded => {
                    return Err(McpCallFailure::Poisoned(
                        format!(
                            "devmap mcp call '{label}' exceeded {MCP_MAX_STDOUT_BYTES}-byte stdout cap"
                        )
                        .into(),
                    ));
                }
                StdoutFrame::IoError(msg) => {
                    return Err(McpCallFailure::Poisoned(msg.into()));
                }
                StdoutFrame::Line(raw_line) => {
                    total_bytes = total_bytes.saturating_add(raw_line.len());
                    if total_bytes > MCP_MAX_STDOUT_BYTES {
                        return Err(McpCallFailure::Poisoned(
                            format!(
                                "devmap mcp call '{label}' exceeded {MCP_MAX_STDOUT_BYTES}-byte stdout cap"
                            )
                            .into(),
                        ));
                    }
                    lines_read += 1;
                    let text = std::str::from_utf8(&raw_line).map_err(|_| {
                        McpCallFailure::Poisoned(CommandError::from(
                            "devmap-serve MCP replied with invalid UTF-8",
                        ))
                    })?;
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let msg: serde_json::Value = serde_json::from_str(trimmed).map_err(|e| {
                        McpCallFailure::Poisoned(CommandError::from(format!(
                            "devmap-serve MCP replied with malformed JSON: {e}"
                        )))
                    })?;
                    match msg.get("id") {
                        // Server-initiated notification: ignore and keep reading.
                        None | Some(serde_json::Value::Null) => continue,
                        Some(id_val) if id_val.as_u64() == Some(expected_id) => return Ok(msg),
                        Some(other) => {
                            return Err(McpCallFailure::Poisoned(CommandError::from(format!(
                                "devmap-serve MCP response id mismatch: expected {expected_id}, got {other}"
                            ))));
                        }
                    }
                }
            }
        }
    }
}

fn encode_mcp_frame(frame: &serde_json::Value) -> Result<Vec<u8>, CommandError> {
    let mut buf = Vec::with_capacity(256);
    serde_json::to_writer(&mut buf, frame)
        .map_err(|e| CommandError::from(format!("failed to encode MCP frame: {e}")))?;
    buf.push(b'\n');
    Ok(buf)
}

struct McpPoolEntry {
    slot: Arc<Mutex<Option<PooledMcpClient>>>,
    last_used: Instant,
    access_seq: u64,
}

struct McpClientPool {
    entries: HashMap<McpPoolKey, McpPoolEntry>,
    next_seq: u64,
}

impl McpClientPool {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            next_seq: 0,
        }
    }

    fn evict_idle(&mut self, ttl: Duration) -> Vec<PooledMcpClient> {
        let now = Instant::now();
        let mut evicted = Vec::new();
        let expired_keys: Vec<McpPoolKey> = self
            .entries
            .iter()
            .filter_map(|(k, entry)| {
                if now.saturating_duration_since(entry.last_used) >= ttl {
                    Some(k.clone())
                } else {
                    None
                }
            })
            .collect();
        for key in expired_keys {
            let should_remove = if let Some(entry) = self.entries.get(&key) {
                if let Ok(mut guard) = entry.slot.try_lock() {
                    if let Some(client) = guard.take() {
                        evicted.push(client);
                    }
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if should_remove {
                self.entries.remove(&key);
            }
        }
        evicted
    }

    fn acquire(
        &mut self,
        key: McpPoolKey,
    ) -> (Arc<Mutex<Option<PooledMcpClient>>>, Vec<PooledMcpClient>) {
        let mut evicted = self.evict_idle(MCP_POOL_IDLE_TTL);
        let now = Instant::now();
        self.next_seq = self.next_seq.saturating_add(1);
        let seq = self.next_seq;

        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_used = now;
            entry.access_seq = seq;
            return (Arc::clone(&entry.slot), evicted);
        }

        while self.entries.len() >= MCP_POOL_MAX_CLIENTS {
            // Prefer evicting the least-recently-used idle entry; fall back to
            // the overall LRU entry if all slots are currently busy.
            let candidate = self
                .entries
                .iter()
                .filter(|(_, e)| e.slot.try_lock().is_ok())
                .min_by_key(|(_, e)| e.access_seq)
                .map(|(k, _)| k.clone())
                .or_else(|| {
                    self.entries
                        .iter()
                        .min_by_key(|(_, e)| e.access_seq)
                        .map(|(k, _)| k.clone())
                });
            let Some(victim_key) = candidate else {
                break;
            };
            if let Some(victim) = self.entries.remove(&victim_key) {
                if let Ok(mut guard) = victim.slot.try_lock() {
                    if let Some(client) = guard.take() {
                        evicted.push(client);
                    }
                }
            }
        }

        let slot = Arc::new(Mutex::new(None));
        self.entries.insert(
            key,
            McpPoolEntry {
                slot: Arc::clone(&slot),
                last_used: now,
                access_seq: seq,
            },
        );
        (slot, evicted)
    }

    fn touch(&mut self, key: &McpPoolKey) {
        if let Some(entry) = self.entries.get_mut(key) {
            self.next_seq = self.next_seq.saturating_add(1);
            entry.last_used = Instant::now();
            entry.access_seq = self.next_seq;
        }
    }

    fn remove_if_empty(&mut self, key: &McpPoolKey) {
        let should_remove = self
            .entries
            .get(key)
            .and_then(|entry| entry.slot.try_lock().ok().map(|g| g.is_none()))
            .unwrap_or(false);
        if should_remove {
            self.entries.remove(key);
        }
    }

    fn clear(&mut self) -> Vec<PooledMcpClient> {
        let mut evicted = Vec::new();
        for (_, entry) in self.entries.drain() {
            if let Ok(mut guard) = entry.slot.lock() {
                if let Some(client) = guard.take() {
                    evicted.push(client);
                }
            }
        }
        evicted
    }
}

static MCP_CLIENT_POOL: LazyLock<Mutex<McpClientPool>> =
    LazyLock::new(|| Mutex::new(McpClientPool::new()));

/// Evicts and reaps pooled `devmap mcp` clients that have been idle longer than
/// `MCP_POOL_IDLE_TTL`. Returns the number of clients reaped.
pub fn evict_idle_mcp_clients() -> usize {
    evict_idle_mcp_clients_with_ttl(MCP_POOL_IDLE_TTL)
}

/// Evicts and reaps pooled `devmap mcp` clients idle for at least `ttl`.
/// Exposed for deterministic tests and idle-trim hooks.
pub fn evict_idle_mcp_clients_with_ttl(ttl: Duration) -> usize {
    let evicted = MCP_CLIENT_POOL
        .lock()
        .map(|mut pool| pool.evict_idle(ttl))
        .unwrap_or_default();
    let count = evicted.len();
    drop(evicted);
    count
}

/// Terminates and reaps every pooled `devmap mcp` client immediately.
/// Exposed for tests, benchmarks, and shutdown hooks.
pub fn clear_mcp_client_pool() -> usize {
    let evicted = MCP_CLIENT_POOL
        .lock()
        .map(|mut pool| pool.clear())
        .unwrap_or_default();
    let count = evicted.len();
    drop(evicted);
    count
}

/// Build the newline-delimited JSON-RPC 2.0 stdin payload for a one-shot
/// `devmap mcp` tool invocation (`initialize` -> `notifications/initialized` -> `tools/call`).
pub fn build_mcp_tool_call_stdin(
    tool_name: &str,
    arguments: &serde_json::Value,
) -> Result<Vec<u8>, CommandError> {
    let init = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "waylode",
                "version": env!("CARGO_PKG_VERSION"),
            }
        }
    });
    let initialized = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
        "params": {}
    });
    let call = serde_json::json!({
        "jsonrpc": "2.0",
        "id": MCP_TOOL_CALL_ID,
        "method": "tools/call",
        "params": {
            "name": tool_name,
            "arguments": arguments,
        }
    });
    let mut buf = Vec::with_capacity(512);
    for frame in [&init, &initialized, &call] {
        serde_json::to_writer(&mut buf, frame)
            .map_err(|e| CommandError::from(format!("failed to encode MCP frame: {e}")))?;
        buf.push(b'\n');
    }
    Ok(buf)
}

/// Extract the structured JSON payload for `expected_id` from newline-delimited
/// `devmap mcp` JSON-RPC 2.0 stdout. Fails closed on protocol errors, `isError`,
/// or missing/unparseable payloads.
pub fn parse_mcp_tool_call_response(
    stdout: &[u8],
    expected_id: u64,
) -> Result<serde_json::Value, CommandError> {
    let text = std::str::from_utf8(stdout)
        .map_err(|_| CommandError::from("devmap-serve MCP replied with invalid UTF-8"))?;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if msg.get("id").and_then(serde_json::Value::as_u64) != Some(expected_id) {
            continue;
        }
        if let Some(err) = msg.get("error") {
            let detail = err
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown JSON-RPC error");
            return Err(format!("devmap-serve MCP error: {detail}").into());
        }
        let result = msg
            .get("result")
            .ok_or_else(|| CommandError::from("devmap-serve MCP response missing result"))?;
        if result
            .get("isError")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            let detail = result
                .get("content")
                .and_then(serde_json::Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|item| item.get("text"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("MCP tool returned isError=true");
            return Err(format!("devmap-serve MCP tool error: {detail}").into());
        }
        if let Some(structured) = result.get("structuredContent") {
            if !structured.is_null() {
                return Ok(structured.clone());
            }
        }
        if let Some(text_payload) = result
            .get("content")
            .and_then(serde_json::Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|item| item.get("text"))
            .and_then(serde_json::Value::as_str)
        {
            let parsed: serde_json::Value = serde_json::from_str(text_payload).map_err(|e| {
                CommandError::from(format!(
                    "devmap-serve MCP text content is not valid JSON: {e}"
                ))
            })?;
            return Ok(parsed);
        }
        return Err(
            "devmap-serve MCP response contained neither structuredContent nor JSON content".into(),
        );
    }
    Err(format!("devmap-serve MCP closed without a response for request id {expected_id}").into())
}

/// Delegate an AST-backed analysis tool (`devmap_merge_queue_plan`,
/// `devmap_semantic_conflicts`, `devmap_diff_check`, `devmap_breaking_check`,
/// etc.) to the external `devmap` binary over stdio MCP JSON-RPC 2.0 using a
/// persistent per-repository client pool.
///
/// Waylode links `devmap-*` with `default-features = false` so the desktop
/// binary never embeds the 32 tree-sitter C grammars; when full AST analysis
/// is required, callers delegate through this bounded helper.
pub fn call_mcp_tool(
    repo: &Path,
    tool_name: &str,
    arguments: serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value, CommandError> {
    let resolved = resolve_binary()?;
    let canonical_repo = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    let key = McpPoolKey {
        repo_root: canonical_repo.clone(),
        binary_path: resolved.path.clone(),
    };

    let (slot, evicted) = MCP_CLIENT_POOL
        .lock()
        .map_err(|_| CommandError::from("devmap mcp client pool lock poisoned"))?
        .acquire(key.clone());
    // Reap evicted idle/LRU clients outside the pool mutex.
    drop(evicted);

    let mut guard = slot
        .lock()
        .map_err(|_| CommandError::from("devmap mcp client slot lock poisoned"))?;

    let mut was_warm = guard.is_some();
    if guard.is_none() {
        *guard = Some(PooledMcpClient::spawn(
            &canonical_repo,
            &resolved.path,
            timeout,
        )?);
    }

    let first_attempt = guard
        .as_mut()
        .expect("pooled client initialized")
        .call_tool(tool_name, &arguments, timeout);

    let result = match first_attempt {
        Ok(value) => Ok(value),
        Err(McpCallFailure::ToolError(err)) => Err(err),
        Err(McpCallFailure::Poisoned(err)) => {
            // Kill & evict the poisoned client immediately so subsequent calls
            // never see desynchronized request IDs or partial stdout frames.
            let _ = guard.take();
            Err(err)
        }
        Err(McpCallFailure::TransportRetryable(err)) => {
            // Drop the dead client before attempting a single transparent respawn
            // when the failure occurred on a previously warm pooled child.
            let _ = guard.take();
            if !was_warm {
                Err(err)
            } else {
                was_warm = false;
                let _ = was_warm;
                let mut respawned =
                    PooledMcpClient::spawn(&canonical_repo, &resolved.path, timeout)?;
                let retry = respawned.call_tool(tool_name, &arguments, timeout);
                match retry {
                    Ok(value) => {
                        *guard = Some(respawned);
                        Ok(value)
                    }
                    Err(McpCallFailure::ToolError(e)) => {
                        *guard = Some(respawned);
                        Err(e)
                    }
                    Err(other) => {
                        drop(respawned);
                        Err(other.into_error())
                    }
                }
            }
        }
    };

    let still_alive = guard.is_some();
    drop(guard);

    if let Ok(mut pool) = MCP_CLIENT_POOL.lock() {
        if still_alive {
            pool.touch(&key);
        } else {
            pool.remove_if_empty(&key);
        }
    }

    result
}

/// Stateless spawn-per-call MCP tool delegation (legacy baseline).
///
/// Exposed for interleaved A/B benchmarks comparing against the pooled
/// [`call_mcp_tool`] implementation.
pub fn call_mcp_tool_uncached(
    repo: &Path,
    tool_name: &str,
    arguments: serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value, CommandError> {
    let resolved = resolve_binary()?;
    let stdin_bytes = build_mcp_tool_call_stdin(tool_name, &arguments)?;

    let mut cmd = super::cli::devmap_command(&resolved.path);
    cmd.current_dir(repo)
        .args(["--root", &repo.to_string_lossy(), "mcp", "--tools", "all"]);
    let label = format!("devmap mcp call '{tool_name}'");
    let run = crate::engine::process::run_bounded_capped(
        cmd,
        &label,
        timeout.max(Duration::from_millis(50)),
        Some(&stdin_bytes),
        MCP_MAX_STDOUT_BYTES,
    )?
    .require_complete(&label)?;

    parse_mcp_tool_call_response(&run.stdout, MCP_TOOL_CALL_ID)
}

/// Is a daemon maintaining this repository's index right now?
///
/// Trust-gated like every other path that runs a tool against a repository.
pub fn probe(repo_path: &str) -> Result<DaemonState, CommandError> {
    let repo = validate_repo(repo_path)?;
    match socket_path(&repo) {
        Ok(socket) => Ok(probe_socket(&socket)),
        Err(reason) => Ok(DaemonState::absent(None, reason.into_message())),
    }
}

/// Encodes one `merge_queue_plan` JSON-lines request frame for `devmap serve`.
///
/// When `include_extended_fields` is true, forwards optional `hot_files` (when
/// non-empty) and `budget_ms` (when `Some`) for daemons that support them;
/// setting it to false omits them cleanly for older daemons.
pub fn build_merge_queue_plan_frame(
    req: &MergeQueuePlanRequest,
    include_extended_fields: bool,
) -> Result<Vec<u8>, CommandError> {
    validate_merge_queue_plan_request(req)?;
    let mut obj = serde_json::Map::new();
    obj.insert("version".to_string(), serde_json::json!(PROTOCOL_VERSION));
    obj.insert("cmd".to_string(), serde_json::json!("merge_queue_plan"));
    obj.insert("targets".to_string(), serde_json::json!(req.targets));
    if let Some(base_ref) = req
        .base_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        obj.insert("base_ref".to_string(), serde_json::json!(base_ref));
    }
    if let Some(limit) = req.limit {
        obj.insert("limit".to_string(), serde_json::json!(limit));
    }
    if let Some(max_targets) = req.max_targets {
        obj.insert("max_targets".to_string(), serde_json::json!(max_targets));
    }
    obj.insert(
        "include_merge_tree".to_string(),
        serde_json::json!(req.include_merge_tree),
    );
    if !req.external_conflicts.is_empty() {
        obj.insert(
            "external_conflicts".to_string(),
            serde_json::to_value(&req.external_conflicts).map_err(|e| {
                CommandError::from(format!("failed to serialize external_conflicts: {e}"))
            })?,
        );
    }
    if include_extended_fields {
        if !req.hot_files.is_empty() {
            obj.insert(
                "hot_files".to_string(),
                serde_json::to_value(&req.hot_files).map_err(|e| {
                    CommandError::from(format!("failed to serialize hot_files: {e}"))
                })?,
            );
        }
        if let Some(budget_ms) = req.budget_ms {
            obj.insert("budget_ms".to_string(), serde_json::json!(budget_ms));
        }
    }
    let mut buf = Vec::with_capacity(256);
    serde_json::to_writer(&mut buf, &serde_json::Value::Object(obj))
        .map_err(|e| CommandError::from(format!("failed to encode merge_queue_plan frame: {e}")))?;
    buf.push(b'\n');
    Ok(buf)
}

/// Parses one JSON-lines reply envelope from `devmap serve` for `merge_queue_plan`.
pub fn interpret_merge_queue_plan_reply(
    reply: &[u8],
) -> Result<devmap_query::MergeQueuePlanReport, CommandError> {
    let line = std::str::from_utf8(reply)
        .map_err(|_| CommandError::from("devmap serve replied with invalid UTF-8"))?
        .trim();
    if line.is_empty() {
        return Err("devmap serve closed without replying to merge_queue_plan".into());
    }
    let value: serde_json::Value = serde_json::from_str(line)
        .map_err(|e| CommandError::from(format!("devmap serve unreadable reply: {e}")))?;
    if let Some(version) = value
        .get("protocol_version")
        .and_then(serde_json::Value::as_u64)
    {
        if version != u64::from(PROTOCOL_VERSION) {
            return Err(format!(
                "devmap serve speaks protocol {version}; this build speaks {PROTOCOL_VERSION}"
            )
            .into());
        }
    }
    if value.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        let message = value
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("devmap serve refused merge_queue_plan");
        return Err(message.to_string().into());
    }
    let result = value
        .get("result")
        .ok_or_else(|| CommandError::from("devmap serve merge_queue_plan reply missing result"))?;
    serde_json::from_value(result.clone()).map_err(|e| {
        CommandError::from(format!(
            "devmap serve merge_queue_plan result did not match MergeQueuePlanReport: {e}"
        ))
    })
}

#[cfg(unix)]
fn send_merge_queue_plan_once(
    socket: &str,
    frame: &[u8],
    timeout: Duration,
) -> Result<devmap_query::MergeQueuePlanReport, CommandError> {
    use crate::deadline::DeadlineStream;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    if !Path::new(socket).exists() {
        return Err("no devmap daemon is listening on this repository's endpoint".into());
    }
    let stream = UnixStream::connect(socket)
        .map_err(|e| CommandError::from(format!("cannot connect to devmap serve: {e}")))?;
    let bounded_timeout = timeout.clamp(Duration::from_millis(50), MERGE_QUEUE_PLAN_MAX_TIMEOUT);
    let mut stream = DeadlineStream::new(stream, Instant::now() + bounded_timeout);
    stream
        .write_all(frame)
        .map_err(|e| CommandError::from(format!("cannot send merge_queue_plan request: {e}")))?;

    let mut reply = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                reply.extend_from_slice(&buf[..n]);
                if reply.len() > MERGE_QUEUE_PLAN_MAX_REPLY_BYTES {
                    return Err(format!(
                        "devmap serve merge_queue_plan reply exceeded {MERGE_QUEUE_PLAN_MAX_REPLY_BYTES}-byte cap"
                    )
                    .into());
                }
                if reply.contains(&b'\n') {
                    break;
                }
            }
            Err(e) => {
                return Err(format!("cannot read merge_queue_plan reply: {e}").into());
            }
        }
    }
    interpret_merge_queue_plan_reply(&reply)
}

/// Requests an AST-backed merge-queue plan from a running `devmap serve` daemon
/// over its per-repository Unix socket with a bounded wall-clock timeout.
#[cfg(unix)]
pub fn merge_queue_plan(
    repo: &Path,
    req: &MergeQueuePlanRequest,
    timeout: Duration,
) -> Result<devmap_query::MergeQueuePlanReport, CommandError> {
    validate_merge_queue_plan_request_for_repo(repo, req)?;
    let socket = socket_path(repo)?;
    let has_extended = !req.hot_files.is_empty() || req.budget_ms.is_some();
    let frame = build_merge_queue_plan_frame(req, has_extended)?;
    match send_merge_queue_plan_once(&socket, &frame, timeout) {
        Ok(report) => Ok(report),
        Err(err) if has_extended && err.message().contains("unknown field") => {
            let fallback_frame = build_merge_queue_plan_frame(req, false)?;
            send_merge_queue_plan_once(&socket, &fallback_frame, timeout)
        }
        Err(err) => Err(err),
    }
}

/// Requests an AST-backed merge-queue plan from a running `devmap serve` daemon.
///
/// Unsupported on non-Unix platforms where the daemon speaks a named pipe.
#[cfg(not(unix))]
pub fn merge_queue_plan(
    repo: &Path,
    req: &MergeQueuePlanRequest,
    _timeout: Duration,
) -> Result<devmap_query::MergeQueuePlanReport, CommandError> {
    validate_merge_queue_plan_request_for_repo(repo, req)?;
    Err(
        "querying the devmap daemon is not supported on this platform yet; \
         it speaks a named pipe here and Waylode has no client for it"
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_tool_call_stdin_contains_handshake_and_call_frames() {
        let stdin = build_mcp_tool_call_stdin(
            "devmap_merge_queue_plan",
            &serde_json::json!({ "targets": ["a", "b"] }),
        )
        .expect("stdin");
        let text = String::from_utf8(stdin).expect("utf8");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        let init: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(init["method"], "initialize");
        assert_eq!(init["id"], 1);
        let notif: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(notif["method"], "notifications/initialized");
        let call: serde_json::Value = serde_json::from_str(lines[2]).unwrap();
        assert_eq!(call["method"], "tools/call");
        assert_eq!(call["id"], MCP_TOOL_CALL_ID);
        assert_eq!(call["params"]["name"], "devmap_merge_queue_plan");
    }

    #[test]
    fn parse_mcp_tool_call_response_extracts_structured_content_and_rejects_errors() {
        let ok_stdout = concat!(
            r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"result":{"structuredContent":{"status":"clean","verified":true},"content":[{"type":"text","text":"{}"}]}}"#,
            "\n"
        );
        let parsed =
            parse_mcp_tool_call_response(ok_stdout.as_bytes(), 2).expect("structuredContent");
        assert_eq!(parsed["status"], "clean");
        assert_eq!(parsed["verified"], true);

        let err_stdout = r#"{"jsonrpc":"2.0","id":2,"result":{"isError":true,"content":[{"type":"text","text":"store missing"}]}}"#;
        let err = parse_mcp_tool_call_response(err_stdout.as_bytes(), 2).unwrap_err();
        assert!(err.into_message().contains("store missing"));

        let rpc_err_stdout =
            r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32602,"message":"invalid params"}}"#;
        let rpc_err = parse_mcp_tool_call_response(rpc_err_stdout.as_bytes(), 2).unwrap_err();
        assert!(rpc_err.into_message().contains("invalid params"));

        let missing_stdout = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        let missing = parse_mcp_tool_call_response(missing_stdout.as_bytes(), 2).unwrap_err();
        assert!(missing.into_message().contains("without a response"));
    }

    fn state(reply: &str) -> DaemonState {
        interpret_reply(reply.as_bytes(), Some("/tmp/x/ipc.sock".into()))
    }

    #[test]
    fn a_status_envelope_means_the_daemon_is_serving() {
        let serving = state(
            r#"{"ok":true,"protocol_version":1,"result":{"pending_count":3,"is_fresh":false}}"#,
        );
        assert!(serving.serving);
        assert_eq!(serving.pending, Some(3));
        assert_eq!(serving.reason, None);
    }

    #[test]
    fn a_serving_daemon_never_carries_a_reason() {
        // The invariant the renderer leans on: `reason` is the explanation for
        // an absence, so a present daemon with an explanation would be a
        // contradiction the UI has no branch for.
        let serving = state(r#"{"ok":true,"protocol_version":1,"result":{"pending_count":0}}"#);
        assert!(serving.serving && serving.reason.is_none());
    }

    #[test]
    fn an_error_envelope_carries_the_daemon_s_own_message() {
        let refused = state(
            r#"{"ok":false,"protocol_version":1,"error":{"code":"request_failed","message":"unsupported protocol version 9"}}"#,
        );
        assert!(!refused.serving);
        assert_eq!(
            refused.reason.as_deref(),
            Some("unsupported protocol version 9")
        );
    }

    #[test]
    fn a_future_protocol_is_named_rather_than_read_as_absent() {
        // A daemon from a newer kernel is running and healthy; calling it "no
        // daemon" would send the gate off to spawn builds that contend with it.
        let newer = state(r#"{"ok":true,"protocol_version":2,"result":{}}"#);
        assert!(!newer.serving);
        let reason = newer.reason.unwrap_or_default();
        assert!(reason.contains("protocol 2"), "{reason}");
        assert!(reason.contains("speaks 1"), "{reason}");
    }

    #[test]
    fn garbage_is_not_a_daemon() {
        for reply in ["", "   ", "not json", "{\"ok\":true", "[]"] {
            let parsed = state(reply);
            assert!(!parsed.serving, "{reply:?} was read as a serving daemon");
            assert!(parsed.reason.is_some(), "{reply:?} gave no reason");
        }
    }

    #[test]
    fn an_ok_envelope_without_a_pending_count_still_serves() {
        // `pending_count` is a detail; its absence must not demote the fact
        // that a daemon answered.
        let serving = state(r#"{"ok":true,"protocol_version":1,"result":{}}"#);
        assert!(serving.serving);
        assert_eq!(serving.pending, None);
    }

    #[test]
    fn an_envelope_missing_ok_is_refused_rather_than_assumed() {
        let parsed = state(r#"{"protocol_version":1,"result":{"pending_count":0}}"#);
        assert!(!parsed.serving);
    }

    #[test]
    fn invalid_utf8_is_reported_not_lossily_accepted() {
        let parsed = interpret_reply(&[0xff, 0xfe, b'\n'], None);
        assert!(!parsed.serving);
        assert!(parsed.reason.unwrap_or_default().contains("UTF-8"));
    }

    /// The endpoint is asked for once per repository, not once per probe.
    ///
    /// Without this the probe costs a process spawn, which is the very thing it
    /// exists to avoid — a liveness check as expensive as the build it is
    /// deciding against would be no saving at all.
    #[test]
    #[cfg(unix)]
    fn the_endpoint_is_resolved_once_per_repository() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let endpoint = dir.path().join("ipc.sock").to_string_lossy().into_owned();

        let _bound = bind_test_endpoint(endpoint.clone());

        let first = socket_path(dir.path()).expect("first");
        let second = socket_path(dir.path()).expect("second");
        assert_eq!(first, endpoint);
        assert_eq!(first, second);
        assert_eq!(
            test_endpoint_resolves(),
            1,
            "the binary was asked more than once for a path it cannot change"
        );
    }

    // The frame exists only where the unix probe that sends it does.
    #[cfg(unix)]
    #[test]
    fn the_status_frame_is_one_line_and_carries_the_version() {
        // The daemon reads until the first newline and rejects a frame with no
        // `version`, so both properties are wire requirements, not style.
        assert!(STATUS_FRAME.ends_with('\n'));
        assert_eq!(STATUS_FRAME.matches('\n').count(), 1);
        let parsed: serde_json::Value = serde_json::from_str(STATUS_FRAME.trim()).expect("json");
        assert_eq!(
            parsed.get("version").and_then(serde_json::Value::as_u64),
            Some(1)
        );
        assert_eq!(
            parsed.get("cmd").and_then(serde_json::Value::as_str),
            Some("status")
        );
    }

    /// The probe reads until a newline, EOF or the reply cap. With a timeout
    /// per read, a daemon that answers one byte inside each timeout is never
    /// cut off, so the probe — and the thread running it — outlived
    /// `PROBE_TIMEOUT` by as long as the peer cared to keep going.
    #[cfg(unix)]
    #[test]
    fn a_daemon_dripping_its_reply_cannot_hold_the_probe_past_its_deadline() {
        use std::io::{Read, Write};
        let dir = tempfile::tempdir().expect("temp dir");
        let socket = dir.path().join("ipc.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
        let daemon = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().expect("accept");
            let mut request = [0u8; 256];
            let _ = peer.read(&mut request);
            // One byte, no newline, well inside the timeout, for twice the
            // deadline. A write error means the probe hung up.
            for _ in 0..(2 * PROBE_TIMEOUT.as_millis() / 400) {
                if peer.write_all(b" ").is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(400));
            }
        });
        let started = std::time::Instant::now();
        let state = probe_socket(&socket.to_string_lossy());
        let held = started.elapsed();
        daemon.join().expect("daemon thread");
        assert!(!state.serving);
        assert!(
            held < PROBE_TIMEOUT + Duration::from_secs(2),
            "the probe ran {held:?} against a {PROBE_TIMEOUT:?} deadline"
        );
    }

    #[cfg(unix)]
    #[test]
    fn call_mcp_tool_pools_per_repo_increments_ids_respawns_on_death_and_evicts_idle() {
        use std::os::unix::fs::PermissionsExt;

        let serial = crate::test_support::env::env_serial();
        clear_mcp_client_pool();

        let dir = tempfile::TempDir::new().expect("tempdir");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        let spawn_log = dir.path().join("spawns.log");
        let mock_bin = dir.path().join("mock-devmap");

        // Mock MCP stdio server using sh + awk/sed-free line parsing:
        // handles initialize (id=1), ignores notifications/initialized, and
        // responds to tools/call with structuredContent containing pid + id.
        // Only `mcp` runs are counted: a test beside this one that resolves
        // devmap from the environment runs this binary too, for a build.
        let script = format!(
            r#"#!/bin/sh
case " $* " in *" mcp "*) pwd -P >> "{log}" ;; esac
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2025-11-25"}}}}\n'
      ;;
    *'"method":"notifications/initialized"'*)
      ;;
    *'"method":"tools/call"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"structuredContent":{{"pid":%s,"request_id":%s}}}}}}\n' "$id" "$$" "$id"
      ;;
  esac
done
"#,
            log = spawn_log.display()
        );
        std::fs::write(&mock_bin, script).expect("write mock devmap");
        let mut perms = std::fs::metadata(&mock_bin).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock_bin, perms).expect("chmod");

        let mock_str = mock_bin.to_str().expect("utf8").to_string();
        let _bind =
            crate::test_support::env::bind_env(&serial).set("WAYLODE_DEVMAP_BIN", &mock_str);

        // The binding is process-wide, so a landing in another test can start
        // this server too, in its own repository: only the starts in this one
        // are counted.
        let own_repo = std::fs::canonicalize(&repo).expect("canonical repo");
        let read_spawns = || -> usize {
            std::fs::read_to_string(&spawn_log)
                .map(|s| s.lines().filter(|cwd| Path::new(cwd) == own_repo).count())
                .unwrap_or(0)
        };

        // Two consecutive calls on the same repo must share 1 process and increment request IDs.
        let first = call_mcp_tool(
            &repo,
            "devmap_merge_queue_plan",
            serde_json::json!({ "step": 1 }),
            Duration::from_secs(5),
        )
        .expect("first pooled call");
        let second = call_mcp_tool(
            &repo,
            "devmap_merge_queue_plan",
            serde_json::json!({ "step": 2 }),
            Duration::from_secs(5),
        )
        .expect("second pooled call");

        assert_eq!(
            read_spawns(),
            1,
            "consecutive calls on the same repo must reuse one pooled devmap mcp process"
        );
        assert_eq!(first["request_id"], 2);
        assert_eq!(second["request_id"], 3);
        let first_pid = first["pid"].as_u64().expect("pid");
        assert_eq!(second["pid"].as_u64(), Some(first_pid));

        // Kill the pooled child directly (leaving the dead handle in the pool)
        // and verify transparent single respawn on broken pipe / EOF.
        {
            let pool = MCP_CLIENT_POOL.lock().expect("pool lock");
            let canonical_repo = std::fs::canonicalize(&repo).unwrap_or_else(|_| repo.clone());
            let key = McpPoolKey {
                repo_root: canonical_repo,
                binary_path: mock_str.clone(),
            };
            let entry = pool.entries.get(&key).expect("pooled entry");
            let mut slot = entry.slot.lock().expect("slot lock");
            let client = slot.as_mut().expect("live client");
            let _ = client.child.kill();
            let _ = client.child.wait();
        }
        let third = call_mcp_tool(
            &repo,
            "devmap_merge_queue_plan",
            serde_json::json!({ "step": 3 }),
            Duration::from_secs(5),
        )
        .expect("respawned call after kill");
        assert_eq!(
            read_spawns(),
            2,
            "dead pooled child must trigger one transparent respawn"
        );
        let respawned_pid = third["pid"].as_u64().expect("respawned pid");
        assert_ne!(respawned_pid, first_pid);
        assert_eq!(third["request_id"], 2);

        // Idle expiry evicts and reaps the pooled client cleanly.
        let evicted = evict_idle_mcp_clients_with_ttl(Duration::ZERO);
        assert_eq!(evicted, 1, "idle expiry must evict the pooled client");

        // Subsequent call after eviction spawns a fresh client.
        let fourth = call_mcp_tool(
            &repo,
            "devmap_merge_queue_plan",
            serde_json::json!({ "step": 4 }),
            Duration::from_secs(5),
        )
        .expect("call after idle eviction");
        assert_eq!(read_spawns(), 3);
        assert_eq!(fourth["request_id"], 2);

        clear_mcp_client_pool();
    }

    #[test]
    fn merge_queue_plan_frame_encodes_required_and_optional_fields() {
        let mut hot_files = BTreeMap::new();
        hot_files.insert("lane-a".to_string(), vec!["src/lib.rs".to_string()]);
        let req = MergeQueuePlanRequest {
            targets: vec!["lane-a".to_string(), "lane-b".to_string()],
            base_ref: Some("main".to_string()),
            limit: Some(16),
            max_targets: Some(8),
            include_merge_tree: true,
            external_conflicts: vec![devmap_query::ExternalConflictPair {
                target_a: "lane-a".to_string(),
                target_b: "lane-b".to_string(),
                source: "git_merge_tree".to_string(),
                paths: vec!["notes.txt".to_string()],
            }],
            hot_files,
            budget_ms: Some(1500),
        };

        let full = build_merge_queue_plan_frame(&req, true).expect("full frame");
        let full_str = std::str::from_utf8(&full).expect("utf8");
        assert!(full_str.ends_with('\n'));
        assert_eq!(full_str.matches('\n').count(), 1);
        let parsed: serde_json::Value = serde_json::from_str(full_str.trim()).expect("json");
        assert_eq!(parsed["version"], 1);
        assert_eq!(parsed["cmd"], "merge_queue_plan");
        assert_eq!(parsed["targets"], serde_json::json!(["lane-a", "lane-b"]));
        assert_eq!(parsed["base_ref"], "main");
        assert_eq!(parsed["limit"], 16);
        assert_eq!(parsed["max_targets"], 8);
        assert_eq!(parsed["include_merge_tree"], true);
        assert_eq!(parsed["budget_ms"], 1500);
        assert_eq!(
            parsed["hot_files"]["lane-a"],
            serde_json::json!(["src/lib.rs"])
        );
        assert_eq!(parsed["external_conflicts"].as_array().unwrap().len(), 1);

        let compat = build_merge_queue_plan_frame(&req, false).expect("compat frame");
        let compat_val: serde_json::Value =
            serde_json::from_str(std::str::from_utf8(&compat).unwrap().trim()).expect("json");
        assert!(compat_val.get("budget_ms").is_none());
        assert!(compat_val.get("hot_files").is_none());
    }

    #[test]
    fn interpret_merge_queue_plan_reply_handles_ok_errors_and_protocol_mismatch() {
        let report = devmap_query::MergeQueuePlanReport::degraded(
            &["a".to_string(), "b".to_string()],
            Some("deadbeef".to_string()),
            "missing store",
        );
        let ok_line = serde_json::json!({
            "ok": true,
            "protocol_version": 1,
            "result": report,
        })
        .to_string();
        let parsed = interpret_merge_queue_plan_reply(format!("{ok_line}\n").as_bytes())
            .expect("valid reply");
        assert_eq!(parsed.status, "degraded");
        assert_eq!(parsed.targets_requested, 2);

        let mismatch = r#"{"ok":true,"protocol_version":2,"result":{}}"#;
        let err = interpret_merge_queue_plan_reply(mismatch.as_bytes()).unwrap_err();
        assert!(err.message().contains("protocol 2"));

        let refused =
            r#"{"ok":false,"protocol_version":1,"error":{"code":"bad_req","message":"boom"}}"#;
        let err = interpret_merge_queue_plan_reply(refused.as_bytes()).unwrap_err();
        assert!(err.message().contains("boom"));
    }

    #[cfg(unix)]
    #[test]
    fn merge_queue_plan_round_trips_over_unix_socket_and_retries_unknown_field() {
        use std::io::{BufRead, BufReader, Write};
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("ipc.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");

        let server = std::thread::spawn(move || {
            // Connection 1: simulate an older daemon that rejects `budget_ms`.
            let (peer1, _) = listener.accept().expect("accept 1");
            let mut reader1 = BufReader::new(peer1.try_clone().expect("clone"));
            let mut line1 = String::new();
            reader1.read_line(&mut line1).expect("read 1");
            let req1: serde_json::Value = serde_json::from_str(line1.trim()).expect("json 1");
            assert_eq!(req1["cmd"], "merge_queue_plan");
            assert!(req1.get("budget_ms").is_some());
            let mut w1 = peer1;
            let _ = w1.write_all(
                br#"{"ok":false,"protocol_version":1,"error":{"code":"bad_request","message":"unknown field `budget_ms`"}}"#,
            );
            let _ = w1.write_all(b"\n");
            drop(w1);

            // Connection 2: retry omits `budget_ms` / `hot_files` and returns verified report.
            let (peer2, _) = listener.accept().expect("accept 2");
            let mut reader2 = BufReader::new(peer2.try_clone().expect("clone"));
            let mut line2 = String::new();
            reader2.read_line(&mut line2).expect("read 2");
            let req2: serde_json::Value = serde_json::from_str(line2.trim()).expect("json 2");
            assert!(req2.get("budget_ms").is_none());
            assert!(req2.get("hot_files").is_none());

            let mut report = devmap_query::MergeQueuePlanReport::degraded(
                &["lane-a".to_string(), "lane-b".to_string()],
                Some("0123456789abcdef".to_string()),
                "",
            );
            report.status = "clean".to_string();
            report.verified = true;
            report.degraded_reason = None;
            report.has_conflicts = Some(false);
            report.compatible_batches = vec![devmap_query::CompatibleBatch {
                batch_index: 0,
                targets: vec!["lane-a".to_string(), "lane-b".to_string()],
                max_risk_score: 1,
                total_risk_score: 2,
            }];
            let reply = serde_json::json!({
                "ok": true,
                "protocol_version": 1,
                "result": report,
            });
            let mut w2 = peer2;
            let _ = w2.write_all(reply.to_string().as_bytes());
            let _ = w2.write_all(b"\n");
        });

        let _bound = bind_test_endpoint(socket.to_string_lossy().into_owned());

        let mut hot_files = BTreeMap::new();
        hot_files.insert("lane-a".to_string(), vec!["src/a.rs".to_string()]);
        let req = MergeQueuePlanRequest {
            targets: vec!["lane-a".to_string(), "lane-b".to_string()],
            base_ref: Some("main".to_string()),
            budget_ms: Some(1200),
            hot_files,
            ..Default::default()
        };
        let report = merge_queue_plan(dir.path(), &req, Duration::from_secs(5))
            .expect("merge_queue_plan over socket");
        server.join().expect("server thread");
        assert!(report.verified);
        assert_eq!(report.status, "clean");
        assert_eq!(report.compatible_batches.len(), 1);
    }

    /// The folder a process starts in must not decide which branches it can
    /// plan. Cargo runs the tests in the package folder, which holds `src`.
    #[test]
    fn a_branch_named_like_a_folder_of_the_working_directory_is_a_valid_target() {
        let dir = tempfile::tempdir().unwrap();
        let name = "src";
        assert!(Path::new(name).is_dir(), "the working directory has {name}");
        assert!(!dir.path().join(name).exists());

        assert!(!is_unconfined_merge_queue_path(dir.path(), name));
        assert!(!validate_merge_queue_target(dir.path(), name).unwrap());
    }

    #[test]
    fn validate_merge_queue_plan_request_for_repo_enforces_registered_worktree_confinement() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let sibling_repo = dir.path().join("sibling-repo");
        let external_dir = dir.path().join("external-dir");
        let linked_wt = dir.path().join("linked-wt");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&sibling_repo).unwrap();
        std::fs::create_dir_all(&external_dir).unwrap();

        let run_git = |cwd: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .output()
                .expect("spawn git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
        run_git(&repo, &["init", "-b", "main"]);
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "init"]);
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat/wt",
                linked_wt.to_str().unwrap(),
                "main",
            ],
        );

        std::fs::write(sibling_repo.join("secret.txt"), "secret\n").unwrap();
        run_git(&sibling_repo, &["init", "-b", "main"]);
        run_git(&sibling_repo, &["add", "."]);
        run_git(&sibling_repo, &["commit", "-m", "sibling"]);

        let forged = repo.join("forged-wt");
        std::fs::create_dir_all(&forged).unwrap();
        std::fs::write(
            forged.join(".git"),
            format!("gitdir: {}\n", repo.join(".git").display()),
        )
        .unwrap();

        #[cfg(unix)]
        let (ext_link, sym_dotgit) = {
            let link = repo.join("ext-link");
            std::os::unix::fs::symlink(&sibling_repo, &link).unwrap();
            let sym = repo.join("sym-dotgit");
            std::fs::create_dir_all(&sym).unwrap();
            std::os::unix::fs::symlink(repo.join(".git"), sym.join(".git")).unwrap();
            (link, sym)
        };

        // Valid targets: main checkout, registered linked worktree, relative registered worktree, and Git refs.
        let valid_req = MergeQueuePlanRequest {
            targets: vec![
                repo.to_string_lossy().into_owned(),
                linked_wt.to_string_lossy().into_owned(),
                "../linked-wt".to_string(),
                "main".to_string(),
                "feat/wt".to_string(),
            ],
            base_ref: Some("main".to_string()),
            ..Default::default()
        };
        assert!(
            validate_merge_queue_plan_request_for_repo(&repo, &valid_req).is_ok(),
            "valid worktrees and branches must pass"
        );
        // Vendored devmap-query enforces the same registered-worktree confinement.
        assert_eq!(
            devmap_query::resolve_conflict_target(&repo, repo.to_str().unwrap()).unwrap(),
            devmap_query::ResolvedConflictTarget::Worktree(repo.canonicalize().unwrap())
        );
        assert_eq!(
            devmap_query::resolve_conflict_target(&repo, linked_wt.to_str().unwrap()).unwrap(),
            devmap_query::ResolvedConflictTarget::Worktree(linked_wt.canonicalize().unwrap())
        );
        assert_eq!(
            devmap_query::resolve_conflict_target(&repo, "../linked-wt").unwrap(),
            devmap_query::ResolvedConflictTarget::Worktree(linked_wt.canonicalize().unwrap())
        );
        assert_eq!(
            devmap_query::resolve_conflict_target(&repo, "feat/wt").unwrap(),
            devmap_query::ResolvedConflictTarget::Revision
        );

        let mut bad_targets = vec![
            external_dir.to_string_lossy().into_owned(),
            sibling_repo.to_string_lossy().into_owned(),
            dir.path().to_string_lossy().into_owned(),
            "../sibling-repo".to_string(),
            forged.to_string_lossy().into_owned(),
            "forged-wt".to_string(),
            "-flag-injection".to_string(),
        ];
        #[cfg(unix)]
        {
            bad_targets.push(ext_link.to_string_lossy().into_owned());
            bad_targets.push("ext-link".to_string());
            bad_targets.push(sym_dotgit.to_string_lossy().into_owned());
            bad_targets.push("sym-dotgit".to_string());
        }

        for bad in bad_targets {
            let req = MergeQueuePlanRequest {
                targets: vec![bad.clone(), "main".to_string()],
                base_ref: Some("main".to_string()),
                ..Default::default()
            };
            assert!(
                validate_merge_queue_plan_request_for_repo(&repo, &req).is_err(),
                "expected validate_merge_queue_plan_request_for_repo to reject {bad}"
            );
            if bad != "-flag-injection" {
                assert!(
                    devmap_query::resolve_conflict_target(&repo, &bad).is_err(),
                    "expected vendored devmap_query::resolve_conflict_target to reject {bad}"
                );
            }
        }
    }
}
