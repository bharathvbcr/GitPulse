#![cfg(unix)]

mod common;

use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use waylode_lib::mcp::access::{CallerRole, McpAccessPolicy, ProfileScope};
use waylode_lib::mcp::{self, Accepted, Era, JsonRpcRequest};
use waylode_lib::terminal::host::auth;
use waylode_lib::terminal::host::proto::{
    self, ClientRole, Envelope, Hello, HostFrame, Request as PtydRequest, PROTOCOL,
};
use waylode_lib::terminal::host::server::{serve, ServeConfig};
use waylode_lib::terminal::{Place, SpawnRequest};

fn short_tempdir(prefix: &str) -> tempfile::TempDir {
    let base = std::env::temp_dir().canonicalize().unwrap();
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(base)
        .unwrap()
}

fn call_ptyd(
    stream: &mut UnixStream,
    id: u64,
    request: PtydRequest,
    payload: &[u8],
) -> Result<serde_json::Value, String> {
    let env = Envelope { id, request };
    proto::write_frame(stream, &env, payload).expect("write ptyd request");
    loop {
        let Some((header, _)) = proto::read_frame(stream).expect("read ptyd reply") else {
            return Err("unexpected EOF from ptyd".into());
        };
        let frame: HostFrame = proto::decode(&header).expect("decode ptyd frame");
        if let HostFrame::Reply {
            id: reply_id,
            ok,
            error,
        } = frame
        {
            if reply_id == id {
                return match (ok, error) {
                    (Some(val), _) => Ok(val),
                    (None, Some(err)) => Err(err),
                    (None, None) => Ok(serde_json::Value::Null),
                };
            }
        }
    }
}

fn wait_for_file(path: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for {}", path.display());
}

fn sample_spawn_request(session_id: &str, cwd: &Path) -> SpawnRequest {
    SpawnRequest {
        session_id: session_id.to_string(),
        place: Place::Task {
            cwd: cwd.to_string_lossy().into_owned(),
        },
        rows: 24,
        cols: 80,
        program: Some("/bin/sh".into()),
        args: Some(vec!["-c".into(), "cat".into()]),
        env: None,
        run_id: None,
        parent_session_id: None,
        child_launcher: None,
        child_title: None,
        token_hash_hex: None,
        isolation: None,
    }
}

#[test]
fn ptyd_enforces_capability_tokens_and_observer_confinement() {
    let dir = short_tempdir("gp-ptyd");
    let repo_dir = short_tempdir("gp-repo");
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(repo_dir.path())
        .status()
        .expect("git init")
        .success());
    let repo_str = repo_dir.path().to_str().unwrap();
    let preview = waylode_lib::repository_trust::inspect(repo_str).unwrap();
    waylode_lib::repository_trust::grant(repo_str, &preview.identity, false).unwrap();
    let sock = dir.path().join(format!("ptyd-v{PROTOCOL}.sock"));
    let ctrl_token_path = auth::controller_token_path(dir.path(), PROTOCOL);

    let serve_dir = dir.path().to_path_buf();
    let server_thread = std::thread::spawn(move || {
        serve(ServeConfig {
            dir: serve_dir,
            idle_exit: Duration::from_secs(10),
            wakeups: None,
        })
    });

    wait_for_file(&sock, Duration::from_secs(5));
    wait_for_file(&ctrl_token_path, Duration::from_secs(5));

    let ctrl_mode = std::fs::metadata(&ctrl_token_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(ctrl_mode, 0o600);

    let ctrl_token = auth::read_token_file(&ctrl_token_path).expect("controller token");
    assert!(auth::is_well_formed_token(&ctrl_token));

    // 1. Unauthenticated direct socket client is assigned Observer and refused on mutating ops.
    {
        let mut unauth = UnixStream::connect(&sock).expect("connect unauth");
        unauth
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let hello_val = call_ptyd(
            &mut unauth,
            1,
            PtydRequest::HelloPeer {
                protocol: PROTOCOL,
                build: "test".into(),
                role: ClientRole::Controller,
                token: None,
            },
            b"",
        )
        .expect("hello peer succeeds as observer");
        let _hello: Hello = serde_json::from_value(hello_val).expect("parse hello");

        let denied_ops: Vec<(&str, PtydRequest, &[u8])> = vec![
            (
                "set_role_no_token",
                PtydRequest::SetRole {
                    role: ClientRole::Controller,
                    token: None,
                },
                b"",
            ),
            (
                "set_role_forged",
                PtydRequest::SetRole {
                    role: ClientRole::Controller,
                    token: Some(format!("gpst_{}", "f".repeat(64))),
                },
                b"",
            ),
            (
                "write",
                PtydRequest::Write {
                    session: "s1".into(),
                },
                b"hi\n",
            ),
            (
                "resize",
                PtydRequest::Resize {
                    session: "s1".into(),
                    rows: 30,
                    cols: 100,
                },
                b"",
            ),
            (
                "spawn",
                PtydRequest::Spawn {
                    request: sample_spawn_request("s-unauth", dir.path()),
                },
                b"",
            ),
            (
                "kill",
                PtydRequest::Kill {
                    session: "s1".into(),
                },
                b"",
            ),
            ("stop_all", PtydRequest::StopAll, b""),
            ("limit", PtydRequest::Limit { limit: 10 }, b""),
            ("stall", PtydRequest::Stall { ms: 10 }, b""),
        ];

        for (idx, (label, req, payload)) in denied_ops.into_iter().enumerate() {
            let err = call_ptyd(&mut unauth, (idx + 10) as u64, req, payload)
                .expect_err(&format!("observer op '{label}' must fail"));
            assert!(
                err.starts_with("PERMISSION_DENIED:"),
                "observer op '{label}' expected PERMISSION_DENIED, got: {err}"
            );
        }
    }

    // 2. Authorized controller completes Spawn, Write, Resize, Kill.
    let mut ctrl = UnixStream::connect(&sock).expect("connect controller");
    ctrl.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    call_ptyd(
        &mut ctrl,
        1,
        PtydRequest::Hello {
            protocol: PROTOCOL,
            build: "test".into(),
            token: Some(ctrl_token.as_str().to_owned()),
        },
        b"",
    )
    .expect("controller hello");

    call_ptyd(
        &mut ctrl,
        2,
        PtydRequest::Spawn {
            request: sample_spawn_request("term-1-1", repo_dir.path()),
        },
        b"",
    )
    .expect("controller spawn");

    call_ptyd(
        &mut ctrl,
        3,
        PtydRequest::Write {
            session: "term-1-1".into(),
        },
        b"hello\n",
    )
    .expect("controller write");

    call_ptyd(
        &mut ctrl,
        4,
        PtydRequest::Resize {
            session: "term-1-1".into(),
            rows: 28,
            cols: 90,
        },
        b"",
    )
    .expect("controller resize");

    call_ptyd(
        &mut ctrl,
        5,
        PtydRequest::Kill {
            session: "term-1-1".into(),
        },
        b"",
    )
    .expect("controller kill");
    drop(ctrl);

    // Retire the idle host cleanly.
    let mut retire = UnixStream::connect(&sock).expect("connect retire");
    let _ = call_ptyd(&mut retire, 1, PtydRequest::Retire, b"");
    drop(retire);
    let exit_code = server_thread.join().expect("server thread joined");
    assert_eq!(exit_code, 0);
}

#[test]
fn mcp_tools_call_enforces_profile_caller_role_and_repo_allowlist() {
    let allowed_dir = short_tempdir("gp-mcp-ok");
    let outside_dir = short_tempdir("gp-mcp-out");
    let allowed_canon = allowed_dir.path().canonicalize().unwrap();

    let core_policy = McpAccessPolicy {
        profile: ProfileScope::Core,
        caller_role: CallerRole::Standard,
        allowed_repos: vec![allowed_canon.clone()],
        repo_allowlist_enforced: true,
    };

    let mut era = Era::Legacy;
    let req = JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(1)),
        method: "tools/call".into(),
        params: json!({
            "name": "waylode_terminal_spawn",
            "arguments": {
                "repo_path": allowed_canon.to_string_lossy(),
                "command": "echo hi"
            }
        }),
    };
    let Accepted::Ready(ready) = mcp::accept(req, &mut era) else {
        panic!("expected Ready");
    };
    let resp = mcp::run_with_policy(ready, &core_policy);
    let resp_str = serde_json::to_value(&resp).unwrap().to_string();
    assert!(
        resp_str.contains("PERMISSION_DENIED"),
        "out-of-profile tool must return PERMISSION_DENIED, got: {resp_str}"
    );

    let outside_req = JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(2)),
        method: "tools/call".into(),
        params: json!({
            "name": "waylode_status",
            "arguments": {
                "repo_path": outside_dir.path().to_string_lossy()
            }
        }),
    };
    let Accepted::Ready(ready) = mcp::accept(outside_req, &mut era) else {
        panic!("expected Ready");
    };
    let resp = mcp::run_with_policy(ready, &core_policy);
    let resp_str = serde_json::to_value(&resp).unwrap().to_string();
    assert!(
        resp_str.contains("PERMISSION_DENIED"),
        "out-of-allowlist repo_path must return PERMISSION_DENIED, got: {resp_str}"
    );

    let readonly_policy = McpAccessPolicy {
        profile: ProfileScope::Full,
        caller_role: CallerRole::ReadOnly,
        allowed_repos: vec![allowed_canon.clone()],
        repo_allowlist_enforced: true,
    };
    let write_req = JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(3)),
        method: "tools/call".into(),
        params: json!({
            "name": "waylode_add_task",
            "arguments": {
                "repo_path": allowed_canon.to_string_lossy(),
                "title": "blocked"
            }
        }),
    };
    let Accepted::Ready(ready) = mcp::accept(write_req, &mut era) else {
        panic!("expected Ready");
    };
    let resp = mcp::run_with_policy(ready, &readonly_policy);
    let resp_str = serde_json::to_value(&resp).unwrap().to_string();
    assert!(
        resp_str.contains("PERMISSION_DENIED"),
        "ReadOnly role must block mutating tool, got: {resp_str}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn desktop_ipc_requires_minted_or_session_capability_token_for_agent_deliver_and_browse() {
    use std::sync::Arc;
    use waylode_lib::desktop::instance::{
        claim, read_ipc_token, Claim, Paths, Request as IpcRequest, Secondary,
    };
    let dir = short_tempdir("gp-ipc");
    let owner = match claim(dir.path(), Duration::from_secs(5)) {
        Claim::Primary(p) => p,
        other => panic!("expected primary claim, got: {other:?}"),
    };
    let socket = Paths::in_dir(&dir.path().canonicalize().unwrap()).socket;
    let ipc_token = read_ipc_token(dir.path()).expect("owner minted desktop IPC token");
    assert!(auth::is_well_formed_token(&ipc_token));

    owner.attach_agent_deliver(Arc::new(|_req| Ok(json!({ "delivered": true }))));
    let session_tok = auth::mint_capability_token().unwrap();
    let session_digest = auth::hash_capability_token(&session_tok).unwrap();
    owner.attach_session_token_verifier(Arc::new(move |candidate| {
        auth::verify_token_digest(Some(candidate), &session_digest)
    }));

    let unauth_deliver = IpcRequest::AgentDeliver {
        id: "req-1".into(),
        repo: "/repo".into(),
        peer_id: "peer-1".into(),
        msg_id: "msg-1".into(),
        spawn: None,
        provider: None,
        branch: None,
        prompt: None,
        task_id: None,
        caller_token: None,
    };
    let err = Secondary::connect(&socket)
        .ok()
        .expect("connect secondary")
        .agent_deliver(&unauth_deliver, Duration::from_secs(5))
        .expect_err("unauthenticated AgentDeliver must fail");
    assert!(err.starts_with("PERMISSION_DENIED:"), "{err}");

    let forged_browse = IpcRequest::Browse {
        repo: "/repo".into(),
        url: "http://localhost:5173/".into(),
        caller_token: Some(format!("gpst_{}", "e".repeat(64))),
    };
    let err = Secondary::connect(&socket)
        .ok()
        .expect("connect secondary")
        .forward(&forged_browse)
        .expect_err("forged Browse must fail");
    assert!(err.starts_with("PERMISSION_DENIED:"), "{err}");

    let valid_browse = IpcRequest::Browse {
        repo: "/repo".into(),
        url: "http://localhost:5173/".into(),
        caller_token: Some(ipc_token.clone()),
    };
    Secondary::connect(&socket)
        .ok()
        .expect("connect secondary")
        .forward(&valid_browse)
        .expect("authenticated Browse must succeed");

    let valid_deliver = IpcRequest::AgentDeliver {
        id: "req-2".into(),
        repo: "/repo".into(),
        peer_id: "peer-1".into(),
        msg_id: "msg-2".into(),
        spawn: None,
        provider: None,
        branch: None,
        prompt: None,
        task_id: None,
        caller_token: Some(ipc_token),
    };
    let ans = Secondary::connect(&socket)
        .ok()
        .expect("connect secondary")
        .agent_deliver(&valid_deliver, Duration::from_secs(5))
        .expect("authenticated AgentDeliver must succeed");
    assert_eq!(ans["delivered"], true);

    let session_deliver = IpcRequest::AgentDeliver {
        id: "req-3".into(),
        repo: "/repo".into(),
        peer_id: "peer-1".into(),
        msg_id: "msg-3".into(),
        spawn: None,
        provider: None,
        branch: None,
        prompt: None,
        task_id: None,
        caller_token: Some(session_tok.as_str().to_owned()),
    };
    let ans = Secondary::connect(&socket)
        .ok()
        .expect("connect secondary")
        .agent_deliver(&session_deliver, Duration::from_secs(5))
        .expect("session-token AgentDeliver must succeed");
    assert_eq!(ans["delivered"], true);

    owner.shutdown();
}
