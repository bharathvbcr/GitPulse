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
use crate::procguard::LockedSpawn;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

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

#[cfg(all(test, unix))]
static TEST_ENDPOINT_RESOLVES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// How many times the uncached resolution has run since the binding was taken.
#[cfg(all(test, unix))]
pub(crate) fn test_endpoint_resolves() -> usize {
    TEST_ENDPOINT_RESOLVES.load(std::sync::atomic::Ordering::Relaxed)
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
        TEST_ENDPOINT_RESOLVES.store(0, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Answer every uncached endpoint resolution with `endpoint`, counting each one,
/// until the returned binding is dropped.
#[cfg(all(test, unix))]
pub(crate) fn bind_test_endpoint(endpoint: impl Into<String>) -> TestEndpointBinding {
    let serial = crate::test_support::env::env_serial();
    TEST_ENDPOINT_RESOLVES.store(0, std::sync::atomic::Ordering::Relaxed);
    *TEST_ENDPOINT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(endpoint.into());
    TestEndpointBinding(serial)
}

/// Ask the binary where this repository's endpoint is.
///
/// `--print-socket-path` is documented to return before opening a store or
/// creating any file, which is what makes it safe to call on a path that has
/// never been indexed.
pub fn socket_path(repo: &Path) -> Result<String, CommandError> {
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
/// cannot change either input. Its one caller resolves a unix socket path and
/// is `#[cfg(unix)]`, so off unix this is dead and `-D warnings` says so.
#[cfg(all(test, unix))]
pub(crate) fn clear_socket_cache() {
    if let Ok(mut cache) = SOCKETS.lock() {
        cache.clear();
    }
}

fn resolve_socket_path_uncached(repo: &Path) -> Result<String, CommandError> {
    #[cfg(all(test, unix))]
    {
        if let Some(canned) = TEST_ENDPOINT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            TEST_ENDPOINT_RESOLVES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
/// etc.) to the external `devmap` binary over stdio MCP JSON-RPC 2.0.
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
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};

    let resolved = resolve_binary()?;
    let stdin_bytes = build_mcp_tool_call_stdin(tool_name, &arguments)?;

    let mut child = Command::new(&resolved.path)
        .current_dir(repo)
        .args(["--root", &repo.to_string_lossy(), "mcp", "--tools", "all"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn_locked()
        .map_err(|e| CommandError::from(format!("failed to spawn devmap mcp: {e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        if let Err(e) = stdin.write_all(&stdin_bytes) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("failed to write to devmap mcp stdin: {e}").into());
        }
        let _ = stdin.flush();
        // Drop stdin so `devmap mcp` sees EOF after completing the request.
    }

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| CommandError::from("devmap mcp stdout pipe unavailable"))?;

    let (tx, rx) = std::sync::mpsc::channel::<Result<Vec<u8>, String>>();
    std::thread::spawn(move || {
        let mut reader = stdout_pipe.take(MCP_MAX_STDOUT_BYTES as u64 + 1);
        let mut out = Vec::new();
        let res = reader
            .read_to_end(&mut out)
            .map(|_| out)
            .map_err(|e| format!("failed reading devmap mcp stdout: {e}"));
        let _ = tx.send(res);
    });

    let effective_timeout = timeout.max(Duration::from_millis(50));
    let raw_stdout = match rx.recv_timeout(effective_timeout) {
        Ok(Ok(bytes)) => {
            let _ = child.wait();
            bytes
        }
        Ok(Err(err)) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err.into());
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "devmap mcp call '{tool_name}' timed out after {}ms",
                effective_timeout.as_millis()
            )
            .into());
        }
    };

    if raw_stdout.len() > MCP_MAX_STDOUT_BYTES {
        return Err(format!(
            "devmap mcp call '{tool_name}' exceeded {MCP_MAX_STDOUT_BYTES}-byte stdout cap"
        )
        .into());
    }

    parse_mcp_tool_call_response(&raw_stdout, MCP_TOOL_CALL_ID)
}

/// Delegate `devmap_merge_queue_plan` to `devmap-serve` over MCP when the
/// in-process `devmap-query` build lacks tree-sitter AST grammars.
pub fn plan_merge_queue_via_mcp(
    repo: &Path,
    targets: &[String],
    base_ref: Option<&str>,
    limit: usize,
    max_targets: usize,
    timeout: Duration,
) -> Result<devmap_query::MergeQueuePlanReport, CommandError> {
    let mut args = serde_json::json!({
        "repo_path": repo.to_string_lossy(),
        "targets": targets,
        "limit": limit.clamp(1, 128),
        "max_targets": max_targets.clamp(1, 32),
    });
    if let Some(base) = base_ref.map(str::trim).filter(|s| !s.is_empty()) {
        args["base_ref"] = serde_json::Value::String(base.to_string());
    }
    let payload = call_mcp_tool(repo, "devmap_merge_queue_plan", args, timeout)?;
    serde_json::from_value(payload).map_err(|e| {
        CommandError::from(format!(
            "failed to deserialize devmap_merge_queue_plan MCP report: {e}"
        ))
    })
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

        clear_socket_cache();
        let _bound = bind_test_endpoint(endpoint.clone());
        let _reset = std::mem::DropGuard::new((), |()| {
            clear_socket_cache();
        });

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
}
