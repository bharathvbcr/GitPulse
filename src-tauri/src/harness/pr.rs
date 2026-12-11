//! Thin NDJSON client for the `manvi serve` PR orchestration daemon (`pr.*`).
//!
//! Connects to a running hosted `manvi serve` unix socket when available
//! (`MANVI_SERVE_SOCKET` or the app's `manvi-host/serve.sock`) so `waylode-mcp`,
//! `waylode-worktree`, and Manvi agents query the exact same durable PR backlog,
//! cluster, and approval state; falls back to spawning a local `manvi serve`
//! sidecar when no hosted socket is active.

use std::time::Duration;

use serde_json::{json, Value};

use super::protocol::{
    Request, Response, OP_HELLO, OP_PR_CLUSTER, OP_PR_EXECUTE, OP_PR_LIST, OP_PR_PLAN,
    OP_PR_STATUS, OP_PR_SYNC, PROTOCOL_VERSION,
};
use super::sidecar;

/// Bounded timeout for PR orchestration RPCs (sync/cluster/plan/execute).
pub const PR_CALL_TIMEOUT: Duration = Duration::from_secs(180);

/// Calls one `pr.*` operation on the hosted `manvi serve` socket if reachable,
/// otherwise via the local `manvi serve` stdio sidecar.
pub fn call_pr(op: &str, params: Value) -> Result<Value, String> {
    #[cfg(unix)]
    if let Some(sock_path) = resolve_hosted_socket() {
        match call_over_unix_socket(&sock_path, op, &params, PR_CALL_TIMEOUT) {
            Ok(val) => return Ok(val),
            Err(SocketCallError::WireRefusal { code, message }) => {
                return Err(format!("{code}: {message}"));
            }
            Err(SocketCallError::Transport(_)) => {
                // Socket was stale or unreachable; fall through to stdio sidecar.
            }
        }
    }

    sidecar::call(op, Some(params), PR_CALL_TIMEOUT).map_err(|e| format!("{}: {}", e.code(), e.message()))
}

pub fn sync(
    repo_root: &str,
    remote: Option<&str>,
    limit: Option<u32>,
    fetch_refs: Option<bool>,
) -> Result<Value, String> {
    let mut params = serde_json::Map::new();
    params.insert("repo_root".into(), json!(repo_root));
    if let Some(r) = remote {
        params.insert("remote".into(), json!(r));
    }
    if let Some(l) = limit {
        params.insert("limit".into(), json!(l));
    }
    if let Some(f) = fetch_refs {
        params.insert("fetch_refs".into(), json!(f));
    }
    call_pr(OP_PR_SYNC, Value::Object(params))
}

pub fn list(
    repo_root: &str,
    state: Option<&str>,
    bucket: Option<&str>,
) -> Result<Value, String> {
    let mut params = serde_json::Map::new();
    params.insert("repo_root".into(), json!(repo_root));
    if let Some(s) = state {
        params.insert("state".into(), json!(s));
    }
    if let Some(b) = bucket {
        params.insert("bucket".into(), json!(b));
    }
    call_pr(OP_PR_LIST, Value::Object(params))
}

pub fn cluster(
    repo_root: &str,
    base_ref: Option<&str>,
    pr_numbers: Option<&[u64]>,
) -> Result<Value, String> {
    let mut params = serde_json::Map::new();
    params.insert("repo_root".into(), json!(repo_root));
    if let Some(b) = base_ref {
        params.insert("base_ref".into(), json!(b));
    }
    if let Some(nums) = pr_numbers {
        params.insert("pr_numbers".into(), json!(nums));
    }
    call_pr(OP_PR_CLUSTER, Value::Object(params))
}

pub fn plan(
    repo_root: &str,
    base_ref: Option<&str>,
    method: Option<&str>,
    actions: Option<Value>,
) -> Result<Value, String> {
    let mut params = serde_json::Map::new();
    params.insert("repo_root".into(), json!(repo_root));
    if let Some(b) = base_ref {
        params.insert("base_ref".into(), json!(b));
    }
    if let Some(m) = method {
        params.insert("method".into(), json!(m));
    }
    if let Some(a) = actions {
        params.insert("actions".into(), a);
    }
    call_pr(OP_PR_PLAN, Value::Object(params))
}

pub fn execute(
    repo_root: &str,
    plan_id: &str,
    plan_digest: &str,
    decision_id: &str,
    rate_limit_ms: Option<u64>,
) -> Result<Value, String> {
    let mut params = serde_json::Map::new();
    params.insert("repo_root".into(), json!(repo_root));
    params.insert("plan_id".into(), json!(plan_id));
    params.insert("plan_digest".into(), json!(plan_digest));
    params.insert("decision_id".into(), json!(decision_id));
    if let Some(ms) = rate_limit_ms {
        params.insert("rate_limit_ms".into(), json!(ms));
    }
    call_pr(OP_PR_EXECUTE, Value::Object(params))
}

pub fn status(
    repo_root: &str,
    job_id: Option<&str>,
    plan_id: Option<&str>,
) -> Result<Value, String> {
    let mut params = serde_json::Map::new();
    params.insert("repo_root".into(), json!(repo_root));
    if let Some(j) = job_id {
        params.insert("job_id".into(), json!(j));
    }
    if let Some(p) = plan_id {
        params.insert("plan_id".into(), json!(p));
    }
    call_pr(OP_PR_STATUS, Value::Object(params))
}

#[cfg(unix)]
#[derive(Debug)]
enum SocketCallError {
    WireRefusal { code: String, message: String },
    Transport(#[allow(dead_code)] String),
}

#[cfg(unix)]
fn resolve_hosted_socket() -> Option<std::path::PathBuf> {
    if let Ok(explicit) = std::env::var("MANVI_SERVE_SOCKET") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let p = std::path::PathBuf::from(trimmed);
            if p.exists() {
                return Some(p);
            }
        }
    }
    super::hosted::HostPaths::for_app()
        .ok()
        .map(|paths| paths.socket)
        .filter(|p| p.exists())
}

#[cfg(unix)]
fn call_over_unix_socket(
    socket_path: &std::path::Path,
    op: &str,
    params: &Value,
    timeout: Duration,
) -> Result<Value, SocketCallError> {
    use std::io::BufReader;
    use std::os::unix::net::UnixStream;

    let stream = UnixStream::connect(socket_path)
        .map_err(|e| SocketCallError::Transport(format!("connect {}: {e}", socket_path.display())))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let mut writer = stream
        .try_clone()
        .map_err(|e| SocketCallError::Transport(format!("clone socket: {e}")))?;
    let mut reader = BufReader::new(stream);

    // 1. Protocol v1 hello handshake.
    let hello_req = Request {
        id: "pr-hello".into(),
        op: OP_HELLO.into(),
        params: Some(json!({ "protocol": PROTOCOL_VERSION, "host": "waylode-pr-client" })),
    };
    send_ndjson(&mut writer, &hello_req)?;
    let hello_resp = read_ndjson(&mut reader)?;
    if !hello_resp.ok {
        let err = hello_resp.error.unwrap_or(super::protocol::WireError {
            code: "E_HELLO".into(),
            message: "manvi serve hello failed".into(),
            retryable: false,
        });
        return Err(SocketCallError::WireRefusal {
            code: err.code,
            message: err.message,
        });
    }

    // 2. Send the actual PR op.
    let req = Request {
        id: "pr-call".into(),
        op: op.to_string(),
        params: Some(params.clone()),
    };
    send_ndjson(&mut writer, &req)?;
    let resp = read_ndjson(&mut reader)?;
    if !resp.ok {
        let err = resp.error.unwrap_or(super::protocol::WireError {
            code: "E_PR_ERROR".into(),
            message: format!("{op} failed without error details"),
            retryable: false,
        });
        return Err(SocketCallError::WireRefusal {
            code: err.code,
            message: err.message,
        });
    }
    Ok(resp.result.unwrap_or_else(|| json!({})))
}

#[cfg(unix)]
fn send_ndjson(writer: &mut impl std::io::Write, req: &Request) -> Result<(), SocketCallError> {
    let mut line = serde_json::to_string(req)
        .map_err(|e| SocketCallError::Transport(format!("encode request: {e}")))?;
    line.push('\n');
    writer
        .write_all(line.as_bytes())
        .and_then(|_| writer.flush())
        .map_err(|e| SocketCallError::Transport(format!("write socket: {e}")))
}

#[cfg(unix)]
fn read_ndjson(reader: &mut impl std::io::BufRead) -> Result<Response, SocketCallError> {
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| SocketCallError::Transport(format!("read socket: {e}")))?;
    if n == 0 {
        return Err(SocketCallError::Transport(
            "manvi serve closed socket before answering".into(),
        ));
    }
    serde_json::from_str::<Response>(line.trim())
        .map_err(|e| SocketCallError::Transport(format!("decode response: {e}")))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    #[test]
    fn unix_socket_round_trip_handles_result_and_typed_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("serve.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                let mut writer = stream.try_clone().unwrap();
                let mut reader = BufReader::new(stream);

                // Read hello
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                writeln!(
                    writer,
                    r#"{{"id":"pr-hello","ok":true,"result":{{"protocol":1,"ops":["pr.cluster","pr.execute"]}}}}"#
                )
                .unwrap();

                // Read op
                line.clear();
                reader.read_line(&mut line).unwrap();
                let v: Value = serde_json::from_str(&line).unwrap();
                if v["op"] == OP_PR_CLUSTER {
                    writeln!(
                        writer,
                        r#"{{"id":"pr-call","ok":true,"result":{{"cluster_id":"prc-1","duplicate_groups":1}}}}"#
                    )
                    .unwrap();
                } else {
                    writeln!(
                        writer,
                        r#"{{"id":"pr-call","ok":false,"error":{{"code":"E_PR_APPROVAL_REQUIRED","message":"pending approval"}}}}"#
                    )
                    .unwrap();
                }
            }
        });

        let ok = call_over_unix_socket(
            &sock_path,
            OP_PR_CLUSTER,
            &json!({ "repo_root": "/tmp/repo" }),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(ok["cluster_id"], "prc-1");
        assert_eq!(ok["duplicate_groups"], 1);

        let err = call_over_unix_socket(
            &sock_path,
            OP_PR_EXECUTE,
            &json!({ "repo_root": "/tmp/repo", "plan_id": "p1", "plan_digest": "d", "decision_id": "dec1" }),
            Duration::from_secs(5),
        )
        .unwrap_err();
        match err {
            SocketCallError::WireRefusal { code, .. } => {
                assert_eq!(code, "E_PR_APPROVAL_REQUIRED");
            }
            SocketCallError::Transport(msg) => panic!("unexpected transport error: {msg}"),
        }

        server.join().unwrap();
    }
}
